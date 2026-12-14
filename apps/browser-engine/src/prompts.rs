//! CEF prompt, permission, pop-up, HTTP auth, and file-chooser handlers for one managed tab
//! (`packages/gui-plugins/src/browser/{page-prompts,dialog-machine,site-permissions,site-auth,file-choosers}.ts`).
//!
//! Security invariants:
//! - Pop-ups never spawn unmanaged CEF windows: `on_before_popup` always returns `1`. Disallowed
//!   schemes, `file://`, and credentialed URLs emit `EngineMsg::Refused`; user-activated `http(s)` /
//!   `about:blank` pop-ups emit `EngineMsg::PopupOpen`; non-user-gesture pop-ups emit
//!   `EngineMsg::PopupBlocked`.
//! - Permissions outside `{Camera, Microphone, Location, Notifications, ClipboardRead}`, or from
//!   cross-origin frames or insecure origins, or when connected to an older app (`!enabled`), are
//!   denied immediately (never left hanging on `"prompt"`).
//! - HTTP auth only accepts same-origin/top-level `http(s)` challenges with Basic/Digest/NTLM/
//!   Negotiate; agent-driven tabs cancel immediately and emit `AuthAgentRequired` (`sign_in_required`).
//! - Native file choosers on agent-driven tabs are cancelled immediately (`FileChooserBlocked`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    AuthCallback, Browser, BrowserSettings, CefString, CefStringList, Client, DialogHandler,
    DictionaryValue, FileDialogCallback, FileDialogMode, Frame, ImplAuthCallback, ImplBrowser, ImplDialogHandler,
    ImplFileDialogCallback, ImplFrame, ImplJsdialogCallback, ImplJsdialogHandler,
    ImplLifeSpanHandler, ImplMediaAccessCallback, ImplPermissionHandler,
    ImplPermissionPromptCallback, JsdialogCallback, JsdialogHandler, JsdialogType, LifeSpanHandler,
    MediaAccessCallback, PermissionHandler, PermissionPromptCallback, PermissionRequestResult,
    PopupFeatures, RequestContext, WindowInfo, WindowOpenDisposition, WrapDialogHandler,
    WrapJsdialogHandler, WrapLifeSpanHandler, WrapPermissionHandler, sys, wrap_dialog_handler,
    wrap_jsdialog_handler, wrap_life_span_handler, wrap_permission_handler,
};

use crate::output::Output;
use crate::wire::{
    AuthChallenge, DialogKind, EngineMsg, FileDialogKind, PageDialog, PermissionKind,
    PermissionPrompt, RemoteProxyConfig, TabSnapshot,
};

/// Shared across all tabs in the engine: whether the connected app handles prompts (`Hello.prompts`),
/// whether the host app presents native OS file dialogs (`Hello.host_file_dialogs`), a monotonic
/// prompt ID generator, and the engine-wide single active trace owner (`0` = idle; Chromium's
/// `TracingController` is browser-wide, matching official `shared.trace`).
#[derive(Clone, Default)]
pub struct PromptShared {
    pub enabled: Arc<AtomicBool>,
    pub host_file_dialogs: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
    active_trace_tab: Arc<AtomicU64>,
}

impl PromptShared {
    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn try_claim_trace(&self, tab_id: u64) -> Result<(), u64> {
        self.active_trace_tab
            .compare_exchange(0, tab_id, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
    }

    pub fn is_trace_owner(&self, tab_id: u64) -> bool {
        self.active_trace_tab.load(Ordering::Acquire) == tab_id
    }

    pub fn release_trace(&self, tab_id: u64) -> bool {
        self.active_trace_tab
            .compare_exchange(tab_id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

enum HeldPermission {
    Media {
        prompt: PermissionPrompt,
        requested_bits: u32,
        callback: MediaAccessCallback,
    },
    Prompt {
        prompt: PermissionPrompt,
        cef_prompt_id: u64,
        callback: PermissionPromptCallback,
    },
    /// A page's `getUserMedia` held by the media gate (`media_gate.rs`) until the bar's answer.
    Gate {
        prompt: PermissionPrompt,
        allow_msg: String,
        deny_msg: String,
    },
}

impl HeldPermission {
    fn prompt(&self) -> &PermissionPrompt {
        match self {
            Self::Media { prompt, .. } | Self::Prompt { prompt, .. } | Self::Gate { prompt, .. } => prompt,
        }
    }
}

/// How long the gate's Allow lets the same origin's following CEF media request through.
const MEDIA_GATE_ALLOW_TTL: std::time::Duration = std::time::Duration::from_secs(10);
/// Held media-gate requests, and unused Allows, one tab keeps at most.
const MAX_HELD_MEDIA_GATES: usize = 16;
/// Page-authored JS dialogs held for agent handling (`Page.handleJavaScriptDialog`) per tab.
const MAX_HELD_AGENT_DIALOGS: usize = 16;
/// Host-bridged native file dialogs held concurrently per tab (oldest stale callback is cancelled).
const MAX_HELD_FILE_DIALOGS: usize = 4;
/// Upper bound on file paths accepted in a single `AnswerFileDialog` reply.
const MAX_FILE_DIALOG_PATHS: usize = 1024;
/// Upper bound on filter/extension/description entries forwarded in `EngineMsg::FileDialogRequest`.
const MAX_FILE_DIALOG_FILTER_ENTRIES: usize = 64;

enum AgentDialogContinuation {
    Cef(JsdialogCallback),
    #[cfg(test)]
    Test(Arc<Mutex<Option<(bool, Option<String>)>>>),
}

impl AgentDialogContinuation {
    fn cont(self, accept: bool, prompt_text: Option<&str>) {
        match self {
            Self::Cef(cb) => {
                let text = prompt_text.map(CefString::from);
                cb.cont(i32::from(accept), text.as_ref());
            }
            #[cfg(test)]
            Self::Test(slot) => {
                *slot.lock().unwrap() = Some((accept, prompt_text.map(str::to_owned)));
            }
        }
    }
}

enum FileDialogContinuation {
    Cef(FileDialogCallback),
    #[cfg(test)]
    Test(Arc<Mutex<Option<Option<Vec<String>>>>>),
}

impl FileDialogContinuation {
    fn finish(self, paths: Option<&[String]>) {
        let filtered: Vec<&str> = paths
            .unwrap_or(&[])
            .iter()
            .map(String::as_str)
            .filter(|p| !p.trim().is_empty())
            .take(MAX_FILE_DIALOG_PATHS)
            .collect();
        match self {
            Self::Cef(cb) => {
                if filtered.is_empty() {
                    cb.cancel();
                } else {
                    let mut list = CefStringList::new();
                    for path in filtered {
                        list.append(path);
                    }
                    cb.cont(Some(&mut list));
                }
            }
            #[cfg(test)]
            Self::Test(slot) => {
                let out = (!filtered.is_empty())
                    .then(|| filtered.into_iter().map(str::to_owned).collect());
                *slot.lock().unwrap() = Some(out);
            }
        }
    }

    fn cancel(self) {
        self.finish(None);
    }
}

/// Per-tab held CEF prompt callbacks and agent-driven isolation flag.
#[derive(Default)]
pub struct TabPrompts {
    pub agent_driven: AtomicBool,
    /// Born agent-driven or preview, or agent-driven since: a page's `window.print()` and the
    /// browser's print command do nothing here, for the life of the tab (`clipboard_gate` has the
    /// page side). Their native dialog stops the whole engine until a person closes it, and on these
    /// tabs nobody may be there.
    pub print_gated: AtomicBool,
    /// One pop-up per input event, as Chromium's blocker allows per user activation (it is off:
    /// `--disable-popup-blocking`). Set only by the person's click/key; the agent's `Input.*` clears
    /// it, so a page cannot open a tab off the agent's input (official `window-open.ts:78-80,106`).
    pub popup_credit: AtomicBool,
    /// Dedicated one-shot pop-up credit armed strictly on trusted host CDP mouse clicks
    /// (`Input.dispatchMouseEvent` `mousePressed`/`mouseReleased`, NEVER `Runtime.evaluate`) so
    /// Bot clicks on `<a target="_blank">` / `window.open` download links emit `PopupOpen` while
    /// keeping `frame_guard`, `MAX_POPUP_URL_BYTES`, and host origin policy fully enforced.
    pub agent_popup_credit: AtomicBool,
    /// Set by the agent's `Input.*`, cleared by the person's next press or key: until then the page
    /// gets no native context menu (official `chromium.ts:2500-2501`, `nativeMenu`).
    pub menu_suppressed: AtomicBool,
    /// The person's own click or key on a controlled tab hands its downloads back to them until
    /// the agent acts again (official `policy.ts:121-125, 175-177` `control: "reclaimed"`).
    pub user_reclaimed: AtomicBool,
    /// Authoritative OS PID of this tab's current committed main-frame renderer process (`0` until
    /// reported for the committed main frame by `opencode-browser-engine-helper`).
    pub renderer_pid: AtomicU32,
    /// Renderer OS PID locked when `Tracing.start` succeeded on this tab (`0` when not tracing).
    pub trace_pid: AtomicU32,
    /// Current committed primary main frame identifier (`TabFrameHandler::on_main_frame_changed`).
    main_frame_id: Mutex<Option<String>>,
    /// Per-frame renderer OS PID map (keeps BFCache frames warm and isolates speculative navs).
    frame_pids: Mutex<HashMap<String, u32>>,
    pub proxy: Mutex<Option<RemoteProxyConfig>>,
    dialogs: Mutex<Vec<(PageDialog, JsdialogCallback)>>,
    /// Page-authored `Alert` / `Confirm` / `Prompt` dialogs held on `agent_driven` tabs
    /// (never `DialogKind::Leave`, HTTP auth, or OS/browser permission prompts) so agents can
    /// answer them via `Page.handleJavaScriptDialog` without flipping user-control ownership.
    agent_dialogs: Mutex<Vec<(PageDialog, AgentDialogContinuation)>>,
    permissions: Mutex<Vec<HeldPermission>>,
    auth: Mutex<Vec<(AuthChallenge, AuthCallback)>>,
    /// Held human `FileDialogCallback`s awaiting `HostMsg::AnswerFileDialog`.
    file_dialogs: Mutex<Vec<(u64, FileDialogContinuation)>>,
    pending_top_url: Mutex<Option<String>>,
    /// Tracks in-flight (pre-commit) `chrome-extension://` sub-frame navigations keyed by CEF
    /// frame identifier until commit, cancel/error, main-frame nav, or renderer crash — NO
    /// time-out that fails open (`review-rd274.md` Round-4 ruling).
    pending_ext_subframes: Mutex<HashSet<String>>,
    /// `(origin, CEF media bits, when)` the media gate allowed: the next CEF media request for that
    /// origin within `MEDIA_GATE_ALLOW_TTL` continues without a second bar.
    media_gate_allows: Mutex<Vec<(String, u32, std::time::Instant)>>,
    /// Gate answers (`Runtime.evaluate`) waiting to be sent on the tab's DevTools host.
    gate_answers: Mutex<Vec<String>>,
}

fn media_bits(kinds: &[PermissionKind]) -> u32 {
    let audio = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE as u32;
    let video = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE as u32;
    kinds.iter().fold(0, |bits, k| match k {
        PermissionKind::Camera => bits | video,
        PermissionKind::Microphone => bits | audio,
        _ => bits,
    })
}

impl TabPrompts {
    /// The tab's driver as it opens; a preview or agent-driven tab is print-gated from birth.
    pub fn open_as(&self, agent_driven: bool, preview: bool) {
        self.agent_driven.store(agent_driven, Ordering::Release);
        self.print_gated.store(agent_driven || preview, Ordering::Release);
    }

    /// Holds a gated `getUserMedia` for the bar and asks the app (`EngineMsg::PermissionRequest`).
    /// Returns the deny answer instead once the tab already holds `MAX_HELD_MEDIA_GATES`, so a
    /// page's loop cannot flood the app with requests.
    pub fn hold_media_gate(
        &self,
        tab_id: u64,
        prompt: PermissionPrompt,
        allow_msg: String,
        deny_msg: String,
        out_tx: &Output,
    ) -> Option<String> {
        {
            let mut held = self.permissions.lock().unwrap();
            if held.iter().filter(|p| matches!(p, HeldPermission::Gate { .. })).count() >= MAX_HELD_MEDIA_GATES {
                return Some(deny_msg);
            }
            held.push(HeldPermission::Gate { prompt: prompt.clone(), allow_msg, deny_msg });
        }
        let _ = out_tx.send(EngineMsg::PermissionRequest { tab_id, request: prompt });
        None
    }

    /// Drops every unused Allow of the media gate: a takeover by the agent or a change to the
    /// site's permissions must not leave one behind for the next 10 s.
    pub fn clear_media_gate_allows(&self) {
        self.media_gate_allows.lock().unwrap().clear();
    }

    /// Answers queued for the tab's DevTools host (sent by the engine outside any observer callback).
    pub fn take_gate_answers(&self) -> Vec<String> {
        std::mem::take(&mut *self.gate_answers.lock().unwrap())
    }

    pub fn queue_gate_answer(&self, msg: String) {
        self.gate_answers.lock().unwrap().push(msg);
    }

    /// Consumes the gate's Allow for `origin` when it covers every requested media bit.
    fn take_media_gate_allow(&self, origin: &str, requested_bits: u32) -> bool {
        let now = std::time::Instant::now();
        let mut list = self.media_gate_allows.lock().unwrap();
        list.retain(|(_, _, at)| now.duration_since(*at) < MEDIA_GATE_ALLOW_TTL);
        let Some(pos) = list.iter().position(|(o, bits, _)| o == origin && bits & requested_bits == requested_bits) else {
            return false;
        };
        list.remove(pos);
        true
    }

    /// The agent sent non-click input (`mouseMoved`, `mouseWheel`, keys, drag/drop): clears both
    /// human and agent pop-up credits and suppresses native menus until the person's next input.
    pub fn agent_input(&self) {
        self.popup_credit.store(false, Ordering::Release);
        self.agent_popup_credit.store(false, Ordering::Release);
        self.menu_suppressed.store(true, Ordering::Release);
    }

    /// Trusted host CDP mouse click (`Input.dispatchMouseEvent` `mousePressed`/`mouseReleased`):
    /// clears human `popup_credit`, suppresses native menus, and arms the one-shot
    /// `agent_popup_credit` so `<a target="_blank">` / `window.open` download links can proceed
    /// through `frame_guard` + host origin policy.
    pub fn agent_mouse_click_input(&self) {
        self.popup_credit.store(false, Ordering::Release);
        self.agent_popup_credit.store(true, Ordering::Release);
        self.menu_suppressed.store(true, Ordering::Release);
    }

    /// Consumes either the person's one-shot `popup_credit` or a trusted agent click's one-shot
    /// `agent_popup_credit`, draining both atomically so one gesture never yields two popups.
    pub fn consume_popup_credit(&self) -> bool {
        let human = self.popup_credit.swap(false, Ordering::AcqRel);
        let agent = self.agent_popup_credit.swap(false, Ordering::AcqRel);
        human || agent
    }

    /// Any agent command on the page: a person's earlier click (or prior agent click) no longer
    /// opens a pop-up off what the agent's script or upload makes the page do; `input` also
    /// suppresses the native menu.
    pub fn agent_command(&self, input: bool) {
        if input {
            self.agent_input();
        } else {
            self.popup_credit.store(false, Ordering::Release);
            self.agent_popup_credit.store(false, Ordering::Release);
        }
    }

    /// Read-only CDP inspection command (e.g. `Page.getFrameTree`, `DOM.getDocument`,
    /// `Accessibility.getFullAXTree`, `Page.captureScreenshot`): clears any stale human
    /// `popup_credit`, while preserving an armed one-shot `agent_popup_credit` so post-click
    /// origin/frame probes cannot race-wipe an async click handler's `window.open(...)`.
    pub fn agent_readonly_inspection_command(&self) {
        self.popup_credit.store(false, Ordering::Release);
    }

    /// Whether the agent owns the tab's native dialogs now: driven by the agent and not taken back
    /// by the person's own input since its last command (official `policy.ts:175-177`
    /// `activityOwner`; `control: "reclaimed"` is `user_reclaimed`). File pickers follow this, not
    /// `agent_driven`, which stays set for the restrictions that outlive a takeover (passkeys,
    /// inherited permissions: `policy.ts:132-135`).
    pub fn agent_owns_dialogs(&self) -> bool {
        self.agent_driven.load(Ordering::Acquire) && !self.user_reclaimed.load(Ordering::Acquire)
    }

    pub fn set_pending_top_url(&self, url: Option<String>) {
        *self.pending_top_url.lock().unwrap() = url;
    }

    pub fn pending_top_url(&self) -> Option<String> {
        self.pending_top_url.lock().unwrap().clone()
    }

    pub fn mark_pending_ext_subframe(&self, frame_id: String) {
        if !frame_id.is_empty() {
            self.pending_ext_subframes.lock().unwrap().insert(frame_id);
        }
    }

    pub fn clear_pending_ext_subframe(&self, frame_id: &str) {
        if !frame_id.is_empty() {
            self.pending_ext_subframes.lock().unwrap().remove(frame_id);
        }
    }

    pub fn clear_all_ext_frame_tracking(&self) {
        self.pending_ext_subframes.lock().unwrap().clear();
    }

    /// Retains only pending extension sub-frames whose `RenderFrameHost` is still alive and has
    /// not yet committed as an extension scheme (zero fail-open TTL). Returns `true` if any
    /// pre-commit extension sub-frame navigation is still in flight.
    pub fn has_pending_ext_subframes(&self, live_frames: &HashMap<String, String>) -> bool {
        let mut set = self.pending_ext_subframes.lock().unwrap();
        set.retain(|id| {
            live_frames
                .get(id)
                .is_some_and(|url| !crate::extensions::manifest::is_extension_scheme(url))
        });
        !set.is_empty()
    }


    /// Whether a user-facing prompt (user JS dialog, `beforeunload` leave dialog, HTTP auth
    /// challenge, OS/browser permission prompt, or host-bridged native file dialog) is currently
    /// covering the tab.
    /// Page-authored JS dialogs held for agent handling (`agent_dialogs`) do NOT count as user
    /// cover, so `Page.handleJavaScriptDialog` remains permitted while they are open.
    pub fn is_covered(&self) -> bool {
        !self.dialogs.lock().unwrap().is_empty()
            || !self.auth.lock().unwrap().is_empty()
            || !self.permissions.lock().unwrap().is_empty()
            || !self.file_dialogs.lock().unwrap().is_empty()
    }

    /// Returns `true` when `Page.handleJavaScriptDialog` is permitted (no leave dialog, user JS
    /// dialog, HTTP auth prompt, or OS/browser permission prompt is covering the tab).
    pub fn can_agent_handle_js_dialog(&self) -> bool {
        !self.has_leave_dialog() && !self.is_covered()
    }

    pub fn has_agent_js_dialog(&self) -> bool {
        !self.agent_dialogs.lock().unwrap().is_empty()
    }

    #[cfg(test)]
    pub fn active_agent_js_dialog(&self) -> Option<PageDialog> {
        self.agent_dialogs.lock().unwrap().first().map(|(d, _)| d.clone())
    }

    fn hold_agent_js_dialog_inner(&self, dialog: PageDialog, cont: AgentDialogContinuation) -> bool {
        // Fail closed: `beforeunload` leave dialogs can NEVER enter agent dialog control.
        if dialog.kind == DialogKind::Leave {
            cont.cont(false, None);
            return false;
        }
        let mut list = self.agent_dialogs.lock().unwrap();
        if list.len() >= MAX_HELD_AGENT_DIALOGS {
            drop(list);
            cont.cont(false, None);
            return false;
        }
        list.push((dialog, cont));
        true
    }

    pub fn hold_agent_js_dialog(&self, dialog: PageDialog, callback: JsdialogCallback) -> bool {
        self.hold_agent_js_dialog_inner(dialog, AgentDialogContinuation::Cef(callback))
    }

    /// Answers the oldest held page-authored JS dialog on an `agent_driven` tab (from CDP
    /// `Page.handleJavaScriptDialog`) without flipping `agent_driven` or `user_reclaimed`.
    pub fn answer_agent_js_dialog(&self, accept: bool, prompt_text: Option<&str>) -> Option<PageDialog> {
        let (dialog, cont) = {
            let mut list = self.agent_dialogs.lock().unwrap();
            if list.is_empty() {
                return None;
            }
            list.remove(0)
        };
        let effective_text = if accept {
            match prompt_text {
                Some(text) => Some(text),
                None if dialog.kind == DialogKind::Prompt => Some(dialog.default_text.as_str()),
                None => None,
            }
        } else {
            None
        };
        cont.cont(accept, effective_text);
        Some(dialog)
    }

    pub fn take_agent_js_dialogs(&self) -> Vec<u64> {
        std::mem::take(&mut *self.agent_dialogs.lock().unwrap())
            .into_iter()
            .map(|(d, _)| d.id)
            .collect()
    }

    /// Moves any pending agent-held JS dialogs into user-owned dialogs when a tab leaves
    /// `agent_driven` mode so a human taking over is never stuck on an invisible modal.
    pub fn promote_agent_dialogs_to_user(&self, tab_id: u64, prompts_enabled: bool, out_tx: &Output) {
        let pending = std::mem::take(&mut *self.agent_dialogs.lock().unwrap());
        if pending.is_empty() {
            return;
        }
        if !prompts_enabled {
            for (_, cont) in pending {
                cont.cont(false, None);
            }
            return;
        }
        let mut to_emit = Vec::with_capacity(pending.len());
        {
            let mut user_dialogs = self.dialogs.lock().unwrap();
            for (dialog, cont) in pending {
                match cont {
                    AgentDialogContinuation::Cef(cb) => {
                        to_emit.push(dialog.clone());
                        user_dialogs.push((dialog, cb));
                    }
                    #[cfg(test)]
                    AgentDialogContinuation::Test(slot) => {
                        *slot.lock().unwrap() = Some((false, None));
                    }
                }
            }
        }
        for dialog in to_emit {
            let _ = out_tx.send(EngineMsg::Dialog { tab_id, dialog });
        }
    }

    pub fn has_any_pending_ext_subframe(&self) -> bool {
        !self.pending_ext_subframes.lock().unwrap().is_empty()
    }

    pub fn has_leave_dialog(&self) -> bool {
        self.dialogs
            .lock()
            .unwrap()
            .iter()
            .any(|(d, _)| d.kind == DialogKind::Leave)
    }

    pub fn answer_dialog(&self, id: u64, accept: bool, text: &str) -> bool {
        let cb = {
            let mut list = self.dialogs.lock().unwrap();
            let Some(pos) = list.iter().position(|(d, _)| d.id == id) else { return false };
            list.remove(pos).1
        };
        cb.cont(i32::from(accept), Some(&CefString::from(text)));
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn answer_permission(
        &self,
        tab_id: u64,
        id: u64,
        allow: bool,
        dismiss: bool,
        persist: bool,
        ctx_scope: Option<&str>,
        req_ctx: Option<&RequestContext>,
        tracker: &crate::permissions::PermissionTracker,
    ) -> bool {
        let entry = {
            let mut list = self.permissions.lock().unwrap();
            let Some(pos) = list.iter().position(|p| p.prompt().id == id) else {
                return false;
            };
            list.remove(pos)
        };
        let is_default = ctx_scope.is_none();
        let effective_persist = persist && is_default;
        match entry {
            HeldPermission::Gate { prompt, allow_msg, deny_msg } => {
                if allow {
                    {
                        let mut allows = self.media_gate_allows.lock().unwrap();
                        if allows.len() >= MAX_HELD_MEDIA_GATES {
                            allows.remove(0);
                        }
                        allows.push((prompt.origin.clone(), media_bits(&prompt.kinds), std::time::Instant::now()));
                    }
                    if let Some(ctx) = req_ctx {
                        for &kind in &prompt.kinds {
                            if effective_persist {
                                crate::permissions::set_content_setting(ctx, &prompt.origin, kind, true);
                                tracker.record_persistent(&prompt.origin, kind, true);
                            } else {
                                crate::permissions::set_content_setting(ctx, &prompt.origin, kind, true);
                                tracker.record_visit(ctx_scope.map(str::to_owned), tab_id, &prompt.origin, kind, ctx.clone());
                            }
                        }
                    }
                } else if effective_persist
                    && !dismiss
                    && let Some(ctx) = req_ctx
                {
                    for &kind in &prompt.kinds {
                        crate::permissions::set_content_setting(ctx, &prompt.origin, kind, false);
                        tracker.record_persistent(&prompt.origin, kind, false);
                    }
                }
                self.queue_gate_answer(if allow { allow_msg } else { deny_msg });
            }
            HeldPermission::Media { prompt, requested_bits, callback } => {
                if allow {
                    callback.cont(requested_bits);
                } else {
                    callback.cancel();
                }
                if let Some(ctx) = req_ctx {
                    for &kind in &prompt.kinds {
                        if effective_persist {
                            crate::permissions::set_content_setting(ctx, &prompt.origin, kind, allow);
                            tracker.record_persistent(&prompt.origin, kind, allow);
                        } else if allow {
                            crate::permissions::set_content_setting(ctx, &prompt.origin, kind, true);
                            tracker.record_visit(
                                ctx_scope.map(str::to_owned),
                                tab_id,
                                &prompt.origin,
                                kind,
                                ctx.clone(),
                            );
                        }
                    }
                }
            }
            HeldPermission::Prompt { prompt, callback, .. } => {
                let res = if allow {
                    sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_ACCEPT
                } else if effective_persist && !dismiss {
                    sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_DENY
                } else {
                    sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_DISMISS
                };
                if let Some(ctx) = req_ctx {
                    for &kind in &prompt.kinds {
                        if effective_persist && (allow || !dismiss) {
                            tracker.record_persistent(&prompt.origin, kind, allow);
                        } else if allow {
                            tracker.record_visit(
                                ctx_scope.map(str::to_owned),
                                tab_id,
                                &prompt.origin,
                                kind,
                                ctx.clone(),
                            );
                        }
                    }
                }
                callback.cont(res.into());
            }
        }
        true
    }

    pub fn answer_auth(&self, id: u64, username: Option<&str>, password: Option<&str>) -> bool {
        let cb = {
            let mut list = self.auth.lock().unwrap();
            let Some(pos) = list.iter().position(|(c, _)| c.id == id) else { return false };
            list.remove(pos).1
        };
        match (username, password) {
            (Some(u), Some(p)) => cb.cont(Some(&CefString::from(u)), Some(&CefString::from(p))),
            _ => cb.cancel(),
        }
        true
    }

    pub fn clear_auth_on_nav(&self, tab_id: u64, out_tx: &Output) {
        let old = std::mem::take(&mut *self.auth.lock().unwrap());
        let had = !old.is_empty();
        for (_, cb) in old {
            cb.cancel();
        }
        if had {
            let _ = out_tx.send(EngineMsg::AuthReset { tab_id });
        }
    }

    pub fn clear_permissions_on_origin_change(&self, tab_id: u64, new_origin: Option<&str>, out_tx: &Output) {
        let mut removed = Vec::new();
        {
            let mut list = self.permissions.lock().unwrap();
            let mut idx = 0;
            while idx < list.len() {
                let origin_matches = new_origin == Some(list[idx].prompt().origin.as_str());
                if origin_matches {
                    idx += 1;
                } else {
                    removed.push(list.remove(idx));
                }
            }
        }
        for p in removed {
            let id = match p {
                HeldPermission::Media { prompt, callback, .. } => {
                    callback.cancel();
                    prompt.id
                }
                HeldPermission::Prompt { prompt, callback, .. } => {
                    callback.cont(sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_DISMISS.into());
                    prompt.id
                }
                // The asking document is gone with the origin change; its held promise goes with it.
                HeldPermission::Gate { prompt, .. } => prompt.id,
            };
            let _ = out_tx.send(EngineMsg::PermissionDismissed { tab_id, id });
        }
        self.media_gate_allows
            .lock()
            .unwrap()
            .retain(|(o, _, _)| new_origin == Some(o.as_str()));
    }

    pub fn record_frame_pid(&self, frame_id: String, pid: u32, browser_main_id: Option<&str>) {
        if frame_id.is_empty() || pid == 0 {
            return;
        }
        let mut main = self.main_frame_id.lock().unwrap();
        let mut pids = self.frame_pids.lock().unwrap();
        if pids.len() >= 64 && !pids.contains_key(&frame_id) {
            if let Some(evict) = pids.keys().find(|k| main.as_deref() != Some(k.as_str())).cloned() {
                pids.remove(&evict);
            }
        }
        pids.insert(frame_id.clone(), pid);
        if main.is_none() && browser_main_id == Some(frame_id.as_str()) {
            *main = Some(frame_id.clone());
        }
        if main.as_deref() == Some(frame_id.as_str()) {
            self.renderer_pid.store(pid, Ordering::Release);
        }
    }

    /// Updates the committed main frame on `on_main_frame_changed`; returns `true` when the new
    /// frame's PID is not cached yet and needs a `opencode.renderer_pid_ping`.
    pub fn on_main_frame_changed(&self, new_frame_id: Option<String>) -> bool {
        let mut main = self.main_frame_id.lock().unwrap();
        let pids = self.frame_pids.lock().unwrap();
        *main = new_frame_id;
        match main.as_deref().and_then(|fid| pids.get(fid).copied()) {
            Some(pid) if pid > 0 => {
                self.renderer_pid.store(pid, Ordering::Release);
                false
            }
            _ => {
                self.renderer_pid.store(0, Ordering::Release);
                main.is_some()
            }
        }
    }

    pub fn needs_frame_pid(&self, frame_id: &str) -> bool {
        !frame_id.is_empty() && !self.frame_pids.lock().unwrap().contains_key(frame_id)
    }

    pub fn on_frame_destroyed(&self, frame_id: &str) {
        if frame_id.is_empty() {
            return;
        }
        let mut main = self.main_frame_id.lock().unwrap();
        self.frame_pids.lock().unwrap().remove(frame_id);
        if main.as_deref() == Some(frame_id) {
            *main = None;
            self.renderer_pid.store(0, Ordering::Release);
        }
    }

    /// Returns the OS PID of `browser`'s current committed primary main frame (never a stale
    /// previous-origin or aborted-speculative PID), syncing `renderer_pid` from `frame_pids`.
    pub fn committed_main_renderer_pid(&self, browser: Option<&Browser>) -> u32 {
        let Some(fid) = browser
            .and_then(|b| b.main_frame())
            .map(|f| CefString::from(&f.identifier()).to_string())
            .filter(|id| !id.is_empty())
        else {
            return 0;
        };
        let mut main = self.main_frame_id.lock().unwrap();
        let pids = self.frame_pids.lock().unwrap();
        *main = Some(fid.clone());
        let pid = pids.get(&fid).copied().unwrap_or(0);
        self.renderer_pid.store(pid, Ordering::Release);
        pid
    }

    pub fn reset_on_crash(&self, tab_id: u64, out_tx: &Output) {
        self.renderer_pid.store(0, Ordering::Release);
        self.trace_pid.store(0, Ordering::Release);
        *self.main_frame_id.lock().unwrap() = None;
        self.frame_pids.lock().unwrap().clear();
        self.set_pending_top_url(None);
        self.clear_all_ext_frame_tracking();
        let dialogs = std::mem::take(&mut *self.dialogs.lock().unwrap());
        let agent_dialogs = std::mem::take(&mut *self.agent_dialogs.lock().unwrap());
        let had_dialogs = !dialogs.is_empty() || !agent_dialogs.is_empty();
        for (_, cb) in dialogs {
            cb.cont(0, None);
        }
        for (_, cont) in agent_dialogs {
            cont.cont(false, None);
        }
        if had_dialogs {
            let _ = out_tx.send(EngineMsg::DialogsReset { tab_id });
        }
        self.clear_permissions_on_origin_change(tab_id, None, out_tx);
        self.clear_auth_on_nav(tab_id, out_tx);
        self.cancel_file_dialogs();
    }

    fn hold_file_dialog_inner(&self, id: u64, cont: FileDialogContinuation) {
        let evicted = {
            let mut list = self.file_dialogs.lock().unwrap();
            let mut dropped = Vec::new();
            while list.len() >= MAX_HELD_FILE_DIALOGS {
                dropped.push(list.remove(0).1);
            }
            list.push((id, cont));
            dropped
        };
        for old in evicted {
            old.cancel();
        }
    }

    pub fn hold_file_dialog(&self, id: u64, callback: FileDialogCallback) {
        self.hold_file_dialog_inner(id, FileDialogContinuation::Cef(callback));
    }

    pub fn answer_file_dialog(&self, id: u64, paths: Option<&[String]>) -> bool {
        let cont = {
            let mut list = self.file_dialogs.lock().unwrap();
            let Some(pos) = list.iter().position(|(held_id, _)| *held_id == id) else {
                return false;
            };
            list.remove(pos).1
        };
        cont.finish(paths);
        true
    }

    pub fn cancel_file_dialogs(&self) {
        for (_, cont) in std::mem::take(&mut *self.file_dialogs.lock().unwrap()) {
            cont.cancel();
        }
    }

    /// Dismisses user-owned modals (`dialogs`, `permissions`, `auth`, `file_dialogs`) without
    /// disturbing held `agent_dialogs`, so reconnecting headless/CLI clients (`Hello { prompts: false }`)
    /// never silently kill a live agent-owned JS dialog.
    pub fn dismiss_user_prompts(&self) {
        for (_, cb) in std::mem::take(&mut *self.dialogs.lock().unwrap()) {
            cb.cont(0, None);
        }
        for p in std::mem::take(&mut *self.permissions.lock().unwrap()) {
            match p {
                HeldPermission::Media { callback, .. } => callback.cancel(),
                HeldPermission::Prompt { callback, .. } => {
                    callback.cont(sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_DISMISS.into());
                }
                HeldPermission::Gate { .. } => {}
            }
        }
        for (_, cb) in std::mem::take(&mut *self.auth.lock().unwrap()) {
            cb.cancel();
        }
        self.cancel_file_dialogs();
    }

    pub fn dismiss_all(&self) {
        self.trace_pid.store(0, Ordering::Release);
        self.dismiss_user_prompts();
        for (_, cont) in std::mem::take(&mut *self.agent_dialogs.lock().unwrap()) {
            cont.cont(false, None);
        }
    }

    /// Re-emits `Page.javascriptDialogOpening` for every currently held agent-owned JS dialog
    /// without consuming or altering ownership, so reconnecting hosts and newly attached CDP
    /// sessions (`Page.enable`) discover live dialogs immediately instead of timing out.
    pub fn replay_agent_js_dialogs(&self, tab_id: u64, out_tx: &Output) -> usize {
        let dialogs: Vec<PageDialog> = self
            .agent_dialogs
            .lock()
            .unwrap()
            .iter()
            .map(|(d, _)| d.clone())
            .collect();
        let count = dialogs.len();
        for dialog in dialogs {
            let kind_cdp = match dialog.kind {
                DialogKind::Alert => "alert",
                DialogKind::Confirm => "confirm",
                DialogKind::Prompt => "prompt",
                DialogKind::Leave => "beforeunload",
            };
            let _ = out_tx.send(EngineMsg::CdpEvent {
                tab_id,
                method: "Page.javascriptDialogOpening".into(),
                params: serde_json::json!({
                    "id": dialog.id,
                    "url": dialog.origin,
                    "message": dialog.message,
                    "type": kind_cdp,
                    "defaultPrompt": dialog.default_text,
                    "hasBrowserHandler": true,
                    "replayed": true,
                }),
                session_id: None,
            });
        }
        count
    }

    pub fn replay_pending(&self, tab_id: u64, out_tx: &Output) {
        for (dialog, _) in self.dialogs.lock().unwrap().iter() {
            let _ = out_tx.send(EngineMsg::Dialog { tab_id, dialog: dialog.clone() });
        }
        for p in self.permissions.lock().unwrap().iter() {
            let _ = out_tx.send(EngineMsg::PermissionRequest { tab_id, request: p.prompt().clone() });
        }
        for (challenge, _) in self.auth.lock().unwrap().iter() {
            let _ = out_tx.send(EngineMsg::AuthRequest { tab_id, challenge: challenge.clone() });
        }
        self.replay_agent_js_dialogs(tab_id, out_tx);
    }
}

/// Evaluates an HTTP authentication challenge from `TabRequestHandler::auth_credentials`
/// (`site-auth.ts`). Always returns `1` for site challenges so CEF never falls back to a native
/// system dialog; returns `0` for proxy auth.
#[allow(clippy::too_many_arguments)]
pub fn handle_auth_credentials(
    tab_id: u64,
    shared: &PromptShared,
    prompts: &TabPrompts,
    snap: &Arc<Mutex<TabSnapshot>>,
    out_tx: &Output,
    origin_url: Option<&CefString>,
    is_proxy: i32,
    host: Option<&CefString>,
    port: i32,
    realm: Option<&CefString>,
    scheme: Option<&CefString>,
    callback: Option<&mut AuthCallback>,
) -> i32 {
    if is_proxy != 0 {
        let Some(callback) = callback else { return 1 };
        let scheme_str = scheme.map(CefString::to_string).unwrap_or_default();
        let host_str = host.map(CefString::to_string).unwrap_or_default();
        let realm_str = realm.map(CefString::to_string).unwrap_or_default();
        if let Some(cfg) = prompts.proxy.lock().unwrap().as_ref()
            && crate::context::proxy_matches_challenge(cfg, &scheme_str, &host_str, port, &realm_str)
            && let (Some(u), Some(p)) = (&cfg.username, &cfg.password)
        {
            callback.cont(Some(&CefString::from(u.as_str())), Some(&CefString::from(p.as_str())));
            return 1;
        }
        callback.cancel();
        return 1;
    }
    let Some(callback) = callback else { return 1 };
    let scheme_str = scheme.map(CefString::to_string).unwrap_or_default();
    let scheme_lower = scheme_str.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "basic" | "digest" | "ntlm" | "negotiate") {
        callback.cancel();
        return 1;
    }
    let raw_origin = origin_url.map(CefString::to_string).unwrap_or_default();
    let Some(req_origin) = browser_policy::destination_origin(&raw_origin) else {
        callback.cancel();
        return 1;
    };
    let top_url = snap.lock().unwrap().url.clone();
    let top_origin = browser_policy::destination_origin(&top_url);
    let pending_origin = prompts
        .pending_top_url
        .lock()
        .unwrap()
        .as_deref()
        .and_then(browser_policy::destination_origin);
    let same_origin = top_origin.as_deref() == Some(req_origin.as_str())
        || pending_origin.as_deref() == Some(req_origin.as_str());
    if !same_origin {
        callback.cancel();
        return 1;
    }
    if prompts.agent_driven.load(Ordering::Relaxed) {
        callback.cancel();
        let _ = out_tx.send(EngineMsg::AuthAgentRequired { tab_id, origin: req_origin });
        return 1;
    }
    if !shared.enabled.load(Ordering::Relaxed) {
        callback.cancel();
        return 1;
    }
    let id = shared.next_id();
    let challenge = AuthChallenge {
        id,
        origin: req_origin,
        host: sanitize_wire_line(&host.map(CefString::to_string).unwrap_or_default(), 256),
        port: u16::try_from(port).unwrap_or(0),
        realm: sanitize_wire_line(&realm.map(CefString::to_string).unwrap_or_default(), 256),
        scheme: scheme_lower,
    };
    prompts.auth.lock().unwrap().push((challenge.clone(), callback.clone()));
    let _ = out_tx.send(EngineMsg::AuthRequest { tab_id, challenge });
    1
}

/// Whether `origin` is a trustworthy context for browser permissions (`site-permissions.ts`).
pub fn is_secure_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if trimmed.len() >= 8 && trimmed.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
        return browser_policy::destination_origin(trimmed).is_some();
    }
    if trimmed.len() >= 13 && trimmed.as_bytes()[..13].eq_ignore_ascii_case(b"oc-preview://") {
        return true;
    }
    if trimmed.len() >= 7 && trimmed.as_bytes()[..7].eq_ignore_ascii_case(b"http://") {
        let Some(orig) = browser_policy::destination_origin(trimmed) else { return false };
        let authority = &orig[7..];
        let host = if let Some(rest) = authority.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        return browser_policy::loopback_host(host);
    }
    false
}

pub fn origin_of(url: &str) -> Option<String> {
    if let Some(orig) = browser_policy::destination_origin(url) {
        return Some(orig);
    }
    let trimmed = url.trim();
    if trimmed.len() >= 13 && trimmed.as_bytes()[..13].eq_ignore_ascii_case(b"oc-preview://") {
        let host = trimmed[13..].split(['/', '?', '#']).next().unwrap_or("");
        if !host.is_empty() {
            return Some(format!("oc-preview://{}", host.to_ascii_lowercase()));
        }
    }
    None
}

/// Bounds untrusted text before sending it over the engine IPC socket.
pub(crate) fn cap_wire_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Sanitizes a single-line header/origin/realm field before sending over IPC: strips newlines,
/// control characters, and Unicode bidi overrides/isolates, and bounds character length.
pub(crate) fn sanitize_wire_line(s: &str, max: usize) -> String {
    s.chars()
        .filter(|&c| {
            let n = c as u32;
            !matches!(
                n,
                0x00..=0x1f
                    | 0x7f..=0x9f
                    | 0x061c
                    | 0x200e
                    | 0x200f
                    | 0x202a..=0x202e
                    | 0x2066..=0x2069
                    | 0xfeff
            )
        })
        .take(max)
        .collect()
}

/// Classifies a CEF `on_show_permission_prompt` bitmask (`cef_permission_request_types_t`)
/// into the canonical 18-value [`browser_policy::BrowserPermissionPromptReason`].
pub fn classify_cef_permission_prompt_reason(
    requested_permissions: u32,
) -> browser_policy::BrowserPermissionPromptReason {
    use browser_policy::BrowserPermissionPromptReason as R;
    use sys::cef_permission_request_types_t as P;
    // CEF 136..156 local/loopback network permission bits (`cef_types.h`: 1<<25, 1<<26, 1<<27).
    const LOCAL_NETWORK_BITS: u32 = (1 << 25) | (1 << 26) | (1 << 27);

    if requested_permissions & (P::CEF_PERMISSION_TYPE_CAMERA_PAN_TILT_ZOOM as u32) != 0 {
        R::PanTiltZoomMicrophone
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_CAMERA_STREAM as u32) != 0 {
        R::Camera
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_MIC_STREAM as u32) != 0 {
        R::Microphone
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_GEOLOCATION as u32) != 0 {
        R::Location
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_NOTIFICATIONS as u32) != 0 {
        R::Notifications
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_CLIPBOARD as u32) != 0 {
        R::Clipboard
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_MIDI_SYSEX as u32) != 0 {
        R::Midi
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_REGISTER_PROTOCOL_HANDLER as u32) != 0 {
        R::ProtocolHandler
    } else if requested_permissions & LOCAL_NETWORK_BITS != 0 {
        R::LocalNetworkAccess
    } else if requested_permissions
        & ((P::CEF_PERMISSION_TYPE_STORAGE_ACCESS as u32)
            | (P::CEF_PERMISSION_TYPE_TOP_LEVEL_STORAGE_ACCESS as u32))
        != 0
    {
        R::StorageAccess
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_WINDOW_MANAGEMENT as u32) != 0 {
        R::WindowManagement
    } else if requested_permissions & (P::CEF_PERMISSION_TYPE_LOCAL_FONTS as u32) != 0 {
        R::LocalFonts
    } else {
        R::PermissionPrompt
    }
}

/// Classifies media or allowlisted `PermissionKind` slices into the canonical 18-value reason.
pub fn classify_media_permission_reason(
    kinds: &[PermissionKind],
) -> browser_policy::BrowserPermissionPromptReason {
    use browser_policy::BrowserPermissionPromptReason as R;
    if kinds.contains(&PermissionKind::Camera) {
        R::Camera
    } else if kinds.contains(&PermissionKind::Microphone) {
        R::Microphone
    } else if kinds.contains(&PermissionKind::Location) {
        R::Location
    } else if kinds.contains(&PermissionKind::Notifications) {
        R::Notifications
    } else if kinds.contains(&PermissionKind::ClipboardRead) {
        R::Clipboard
    } else {
        R::PermissionPrompt
    }
}

/// Classifies any named browser permission or hardware device chooser (`bluetooth`, `usb`,
/// `serial`, `hid`, `midi`, `manual_takeover`, etc.) into [`browser_policy::BrowserPermissionPromptReason`].
#[cfg(test)]
pub fn classify_permission_or_chooser_name(
    name: &str,
) -> browser_policy::BrowserPermissionPromptReason {
    browser_policy::BrowserPermissionPromptReason::from_alias(name)
        .unwrap_or(browser_policy::BrowserPermissionPromptReason::PermissionPrompt)
}

/// Maximum URL byte length emitted in `EngineMsg::PopupBlocked` (prevents multi-MiB query
/// exfiltration behind a truncated `short_host` popup notice).
pub const MAX_POPUP_URL_BYTES: usize = 16_384;

wrap_life_span_handler! {
    pub struct TabLifeSpanHandler {
        tab_id: u64,
        is_preview: bool,
        daily_driver: Arc<AtomicBool>,
        context_ready: Arc<AtomicBool>,
        prompts: Arc<TabPrompts>,
        out_tx: Output,
        events: std::sync::mpsc::Sender<crate::Event>,
        adopted_opener_tab_id: Option<u64>,
        popup_factory: Option<Arc<crate::engine::PopupFactory>>,
        view_state: Option<Arc<Mutex<crate::handlers::ViewRectState>>>,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if !self.context_ready.load(Ordering::Acquire) {
                return 1;
            }
            let raw = target_url.map(CefString::to_string).unwrap_or_default();
            let url = if raw.len() > MAX_POPUP_URL_BYTES {
                let _ = self.out_tx.send(EngineMsg::Refused {
                    tab_id: self.tab_id,
                    reason: browser_policy::Refusal::Web.code().to_owned(),
                });
                return 1;
            } else if raw.trim().is_empty() {
                "about:blank".to_owned()
            } else {
                raw
            };
            // Pop-ups are never permitted to open `file://` or non-HTTP(S) schemes (`chromium.ts:448-468`).
            if let Some(why) = browser_policy::frame_guard(&url, true, &[]) {
                let _ = self.out_tx.send(EngineMsg::Refused {
                    tab_id: self.tab_id,
                    reason: why.code().to_owned(),
                });
                return 1;
            }
            // Preview tabs never auto-spawn pop-ups (even with user gesture); user-gesture http(s)
            // links within the URL size cap surface as a blocked-popup notice, while non-gesture
            // or oversized attempts emit `Refused`.
            if self.is_preview {
                if user_gesture != 0
                    && url.len() <= MAX_POPUP_URL_BYTES
                    && browser_policy::destination_origin(&url).is_some()
                {
                    let _ = self.out_tx.send(EngineMsg::PopupBlocked { tab_id: self.tab_id, url });
                } else {
                    let _ = self.out_tx.send(EngineMsg::Refused {
                        tab_id: self.tab_id,
                        reason: browser_policy::Refusal::Web.code().to_owned(),
                    });
                }
                return 1;
            }
            // A gesture (or trusted agent mouse click / Enter activation) opens one pop-up; a page
            // that opens more from the same gesture gets the "Pop-up blocked" notice for the rest.
            let _ = no_javascript_access;
            if user_gesture != 0 && self.prompts.consume_popup_credit() {
                let disp = *target_disposition.as_ref();
                let background = disp == sys::cef_window_open_disposition_t::CEF_WOD_NEW_BACKGROUND_TAB;
                let opener_agent_driven = self.prompts.agent_driven.load(Ordering::Acquire);
                if let (Some(factory), Some(view_state)) = (&self.popup_factory, &self.view_state)
                    && factory.prepare_osr_popup(
                        self.tab_id,
                        view_state,
                        url.clone(),
                        background,
                        opener_agent_driven,
                        window_info,
                        client,
                        settings,
                    )
                {
                    // Allow CEF to create a managed windowless OSR popup tab immediately (preserving
                    // `window.opener` when allowed and honoring CEF's `no_javascript_access` when
                    // `rel="noopener"` is set) so both human users and Bots get a live adopted tab.
                    return 0;
                }
                let _ = self.out_tx.send(EngineMsg::PopupOpen {
                    tab_id: self.tab_id,
                    url,
                    background,
                    adopted_tab_id: None,
                });
            } else {
                let _ = self.out_tx.send(EngineMsg::PopupBlocked {
                    tab_id: self.tab_id,
                    url,
                });
            }
            // Cancel CEF's native popup window; the app opens a managed tab instead.
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let (Some(opener_tab_id), Some(b)) = (self.adopted_opener_tab_id, browser) {
                crate::engine::push_adopted_popup_browser(self.tab_id, opener_tab_id, b.clone());
                let _ = self.events.send(crate::Event::PopupAdopted {
                    tab_id: self.tab_id,
                    opener_tab_id,
                });
            }
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            0
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            let _ = self.events.send(crate::Event::BrowserClosed { tab_id: self.tab_id });
        }

        fn on_before_dev_tools_popup(
            &self,
            _browser: Option<&mut Browser>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            use_default_window: Option<&mut ::std::os::raw::c_int>,
        ) {
            if let Some(flag) = use_default_window {
                *flag = i32::from(
                    self.daily_driver.load(Ordering::Acquire)
                        && !self.is_preview
                        && !self.prompts.agent_driven.load(Ordering::Acquire),
                );
            }
        }
    }
}

wrap_jsdialog_handler! {
    pub struct TabDialogHandler {
        tab_id: u64,
        shared: PromptShared,
        prompts: Arc<TabPrompts>,
        preview: Option<Arc<crate::preview::PreviewGrant>>,
        out_tx: Output,
    }

    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            dialog_type: JsdialogType,
            message_text: Option<&CefString>,
            default_prompt_text: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            _suppress_message: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            use sys::cef_jsdialog_type_t as T;
            let kind = match *dialog_type.as_ref() {
                T::JSDIALOGTYPE_CONFIRM => DialogKind::Confirm,
                T::JSDIALOGTYPE_PROMPT => DialogKind::Prompt,
                _ => DialogKind::Alert,
            };
            let s = |v: Option<&CefString>| v.map(CefString::to_string).unwrap_or_default();
            let origin_str = s(origin_url);
            let msg_str = s(message_text);
            let default_str = s(default_prompt_text);
            if self.prompts.agent_owns_dialogs() {
                let Some(cb) = callback else { return 1 };
                let sanitized_origin = sanitize_wire_line(
                    &self
                        .preview
                        .as_ref()
                        .map_or(origin_str.clone(), |g| g.sanitize_reported_url(&origin_str)),
                    512,
                );
                let id = self.shared.next_id();
                let dialog = PageDialog {
                    id,
                    kind,
                    origin: sanitized_origin.clone(),
                    message: cap_wire_chars(&msg_str, 4096),
                    default_text: cap_wire_chars(&default_str, 4096),
                };
                let dialog_msg = dialog.message.clone();
                let dialog_default = dialog.default_text.clone();
                let kind_cdp = match kind {
                    DialogKind::Alert => "alert",
                    DialogKind::Confirm => "confirm",
                    DialogKind::Prompt => "prompt",
                    DialogKind::Leave => "beforeunload",
                };
                let held = self.prompts.hold_agent_js_dialog(dialog, cb.clone());
                if held {
                    let _ = self.out_tx.send(EngineMsg::CdpEvent {
                        tab_id: self.tab_id,
                        method: "Page.javascriptDialogOpening".into(),
                        params: serde_json::json!({
                            "id": id,
                            "url": sanitized_origin,
                            "message": dialog_msg,
                            "type": kind_cdp,
                            "defaultPrompt": dialog_default,
                            "hasBrowserHandler": true,
                        }),
                        session_id: None,
                    });
                }
                let _ = self.out_tx.send(EngineMsg::PageDiagnostic {
                    tab_id: self.tab_id,
                    level: if held { "info" } else { "warn" }.into(),
                    event: if held {
                        "js dialog held for agent"
                    } else {
                        "js dialog auto-dismissed"
                    }
                    .into(),
                    fields: serde_json::json!({
                        "id": id,
                        "kind": format!("{kind:?}").to_ascii_lowercase(),
                        "origin": crate::diagnostics::log_origin(&origin_str),
                        "message_len": msg_str.chars().count(),
                    }),
                });
                return 1;
            }
            self.hold(kind, origin_str, msg_str, default_str, callback)
        }

        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _message_text: Option<&CefString>,
            _is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else { return 0 };
            // `beforeunload` leave dialogs NEVER enter agent dialog control: they stay strictly
            // user-owned (on headless/non-prompt agent sessions `self.hold` lets navigation
            // proceed cleanly without hanging).
            if self.prompts.agent_owns_dialogs() && !self.shared.enabled.load(Ordering::Relaxed) {
                callback.cont(1, None);
                return 1;
            }
            self.hold(DialogKind::Leave, String::new(), String::new(), String::new(), Some(callback))
        }

        fn on_reset_dialog_state(&self, _browser: Option<&mut Browser>) {
            self.forget();
        }

        fn on_dialog_closed(&self, _browser: Option<&mut Browser>) {
            self.forget();
        }
    }
}

impl TabDialogHandler {
    fn forget(&self) {
        let had = !std::mem::take(&mut *self.prompts.dialogs.lock().unwrap()).is_empty();
        for id in self.prompts.take_agent_js_dialogs() {
            let _ = self.out_tx.send(EngineMsg::CdpEvent {
                tab_id: self.tab_id,
                method: "Page.javascriptDialogClosed".into(),
                params: serde_json::json!({
                    "id": id,
                    "result": false,
                    "userInput": "",
                }),
                session_id: None,
            });
        }
        if had {
            let _ = self.out_tx.send(EngineMsg::DialogsReset { tab_id: self.tab_id });
        }
    }

    fn hold(
        &self,
        kind: DialogKind,
        origin: String,
        message: String,
        default_text: String,
        callback: Option<&mut JsdialogCallback>,
    ) -> ::std::os::raw::c_int {
        let Some(callback) = callback else { return 0 };
        if !self.shared.enabled.load(Ordering::Relaxed) {
            // Suppress scripted dialogs and let `beforeunload` proceed when connected to an older
            // app so CEF never pops an unmanaged native OS dialog box.
            callback.cont(i32::from(kind == DialogKind::Leave), None);
            return 1;
        }
        let origin = sanitize_wire_line(
            &self.preview.as_ref().map_or(origin.clone(), |g| g.sanitize_reported_url(&origin)),
            512,
        );
        let id = self.shared.next_id();
        let dialog = PageDialog {
            id,
            kind,
            origin,
            message: cap_wire_chars(&message, 4096),
            default_text: cap_wire_chars(&default_text, 4096),
        };
        self.prompts.dialogs.lock().unwrap().push((dialog.clone(), callback.clone()));
        let _ = self.out_tx.send(EngineMsg::Dialog { tab_id: self.tab_id, dialog });
        1
    }
}

wrap_permission_handler! {
    pub struct TabPermissionHandler {
        tab_id: u64,
        is_preview: bool,
        context_ready: Arc<AtomicBool>,
        shared: PromptShared,
        prompts: Arc<TabPrompts>,
        out_tx: Output,
    }

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else { return 1 };
            if self.is_preview || !self.context_ready.load(Ordering::Acquire) {
                callback.cancel();
                return 1;
            }
            let audio = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE as u32;
            let video = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE as u32;
            let allowed_mask = audio | video;
            if requested_permissions == 0 || (requested_permissions & !allowed_mask) != 0 {
                callback.cancel();
                return 1;
            }
            let raw_origin = requesting_origin.map(CefString::to_string).unwrap_or_default();
            let top_url = browser
                .as_ref()
                .and_then(|b| b.main_frame())
                .map(|f| CefString::from(&f.url()).to_string())
                .unwrap_or_default();
            let frame_ok = frame
                .as_ref()
                .is_some_and(|f| origin_of(&CefString::from(&f.url()).to_string()) == origin_of(&raw_origin));
            let (Some(req_orig), Some(top_orig)) = (origin_of(&raw_origin), origin_of(&top_url)) else {
                callback.cancel();
                return 1;
            };
            if !frame_ok
                || !self.shared.enabled.load(Ordering::Relaxed)
                || !is_secure_origin(&req_orig)
                || req_orig != top_orig
            {
                callback.cancel();
                return 1;
            }
            // The page's call already passed the media gate's bar: no second bar for the same request.
            if self.prompts.take_media_gate_allow(&req_orig, requested_permissions) {
                callback.cont(requested_permissions);
                return 1;
            }
            let mut kinds = Vec::new();
            if requested_permissions & video != 0 {
                kinds.push(PermissionKind::Camera);
            }
            if requested_permissions & audio != 0 {
                kinds.push(PermissionKind::Microphone);
            }
            let reason = Some(classify_media_permission_reason(&kinds));
            let id = self.shared.next_id();
            let prompt = PermissionPrompt {
                id,
                origin: req_orig,
                top_origin: top_orig,
                kinds,
                is_media: true,
                reason,
            };
            self.prompts.permissions.lock().unwrap().push(HeldPermission::Media {
                prompt: prompt.clone(),
                requested_bits: requested_permissions,
                callback: callback.clone(),
            });
            let _ = self.out_tx.send(EngineMsg::PermissionRequest { tab_id: self.tab_id, request: prompt });
            1
        }

        fn on_show_permission_prompt(
            &self,
            browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else { return 1 };
            let deny = || {
                // `DISMISS` rejects the JS request cleanly without writing a permanent `setting: 2`
                // entry into `Default/Preferences`.
                callback.cont(sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_DISMISS.into());
                1
            };
            if self.is_preview || !self.context_ready.load(Ordering::Acquire) {
                return deny();
            }
            use sys::cef_permission_request_types_t as P;
            let cam = P::CEF_PERMISSION_TYPE_CAMERA_STREAM as u32;
            let mic = P::CEF_PERMISSION_TYPE_MIC_STREAM as u32;
            let geo = P::CEF_PERMISSION_TYPE_GEOLOCATION as u32;
            let notif = P::CEF_PERMISSION_TYPE_NOTIFICATIONS as u32;
            let clip = P::CEF_PERMISSION_TYPE_CLIPBOARD as u32;
            let known_mask = cam | mic | geo | notif | clip;
            let reason = classify_cef_permission_prompt_reason(requested_permissions);
            let raw_origin = requesting_origin.map(CefString::to_string).unwrap_or_default();
            if requested_permissions == 0 || (requested_permissions & !known_mask) != 0 {
                if requested_permissions != 0 {
                    let clean_origin = origin_of(&raw_origin)
                        .unwrap_or_else(|| sanitize_wire_line(&raw_origin, 512));
                    let _ = self.out_tx.send(EngineMsg::PermissionPromptBlocked {
                        tab_id: self.tab_id,
                        origin: clean_origin.clone(),
                        reason,
                    });
                    let _ = self.out_tx.send(EngineMsg::PageDiagnostic {
                        tab_id: self.tab_id,
                        level: "warn".into(),
                        event: "permission prompt blocked".into(),
                        fields: serde_json::json!({
                            "reason": reason.as_key(),
                            "origin": crate::diagnostics::log_origin(&clean_origin),
                            "bits": requested_permissions,
                        }),
                    });
                }
                return deny();
            }
            let top_url = browser
                .as_ref()
                .and_then(|b| b.main_frame())
                .map(|f| CefString::from(&f.url()).to_string())
                .unwrap_or_default();
            let (Some(req_orig), Some(top_orig)) = (origin_of(&raw_origin), origin_of(&top_url)) else {
                return deny();
            };
            if !self.shared.enabled.load(Ordering::Relaxed)
                || !is_secure_origin(&req_orig)
                || req_orig != top_orig
            {
                if self.prompts.agent_driven.load(Ordering::Acquire) {
                    let _ = self.out_tx.send(EngineMsg::PermissionPromptBlocked {
                        tab_id: self.tab_id,
                        origin: req_orig,
                        reason,
                    });
                }
                return deny();
            }
            let mut kinds = Vec::new();
            if requested_permissions & cam != 0 {
                kinds.push(PermissionKind::Camera);
            }
            if requested_permissions & mic != 0 {
                kinds.push(PermissionKind::Microphone);
            }
            if requested_permissions & geo != 0 {
                kinds.push(PermissionKind::Location);
            }
            if requested_permissions & notif != 0 {
                kinds.push(PermissionKind::Notifications);
            }
            if requested_permissions & clip != 0 {
                kinds.push(PermissionKind::ClipboardRead);
            }
            let id = self.shared.next_id();
            let prompt = PermissionPrompt {
                id,
                origin: req_orig,
                top_origin: top_orig,
                kinds,
                is_media: false,
                reason: Some(reason),
            };
            self.prompts.permissions.lock().unwrap().push(HeldPermission::Prompt {
                prompt: prompt.clone(),
                cef_prompt_id: prompt_id,
                callback: callback.clone(),
            });
            let _ = self.out_tx.send(EngineMsg::PermissionRequest { tab_id: self.tab_id, request: prompt });
            1
        }

        fn on_dismiss_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult,
        ) {
            let removed_id = {
                let mut list = self.prompts.permissions.lock().unwrap();
                list.iter()
                    .position(|p| matches!(p, HeldPermission::Prompt { cef_prompt_id, .. } if *cef_prompt_id == prompt_id))
                    .map(|idx| list.remove(idx).prompt().id)
            };
            if let Some(id) = removed_id {
                let _ = self.out_tx.send(EngineMsg::PermissionDismissed { tab_id: self.tab_id, id });
            }
        }
    }
}

fn map_cef_file_dialog_mode(mode: sys::cef_file_dialog_mode_t) -> FileDialogKind {
    use sys::cef_file_dialog_mode_t as M;
    match mode {
        M::FILE_DIALOG_OPEN_MULTIPLE => FileDialogKind::OpenMultiple,
        M::FILE_DIALOG_OPEN_FOLDER => FileDialogKind::OpenFolder,
        M::FILE_DIALOG_SAVE => FileDialogKind::Save,
        _ => FileDialogKind::Open,
    }
}

fn sanitize_file_dialog_list(list: Option<&mut CefStringList>) -> Vec<String> {
    list.map(|l| crate::menu::read_cef_string_list(l))
        .unwrap_or_default()
        .into_iter()
        .take(MAX_FILE_DIALOG_FILTER_ENTRIES)
        .map(|s| sanitize_wire_line(&s, 128))
        .filter(|s| !s.is_empty())
        .collect()
}

wrap_dialog_handler! {
    pub struct TabFileDialogHandler {
        tab_id: u64,
        is_preview: bool,
        shared: PromptShared,
        prompts: Arc<TabPrompts>,
        out_tx: Output,
    }

    impl DialogHandler {
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            mode: FileDialogMode,
            title: Option<&CefString>,
            default_file_path: Option<&CefString>,
            accept_filters: Option<&mut CefStringList>,
            accept_extensions: Option<&mut CefStringList>,
            accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>,
        ) -> ::std::os::raw::c_int {
            if self.is_preview || self.prompts.agent_owns_dialogs() {
                if let Some(cb) = callback {
                    cb.cancel();
                }
                let _ = self.out_tx.send(EngineMsg::FileChooserBlocked { tab_id: self.tab_id });
                return 1;
            }
            if self.shared.host_file_dialogs.load(Ordering::Acquire) {
                let Some(cb) = callback else { return 1 };
                let id = self.shared.next_id();
                let kind = map_cef_file_dialog_mode(*mode.as_ref());
                let clean_title = sanitize_wire_line(
                    &title.map(CefString::to_string).unwrap_or_default(),
                    256,
                );
                let clean_default = sanitize_wire_line(
                    &default_file_path.map(CefString::to_string).unwrap_or_default(),
                    1024,
                );
                let filters = sanitize_file_dialog_list(accept_filters);
                let extensions = sanitize_file_dialog_list(accept_extensions);
                let descriptions = sanitize_file_dialog_list(accept_descriptions);
                self.prompts.hold_file_dialog(id, cb.clone());
                let _ = self.out_tx.send(EngineMsg::FileDialogRequest {
                    tab_id: self.tab_id,
                    id,
                    mode: kind,
                    title: clean_title,
                    default_file_path: clean_default,
                    accept_filters: filters,
                    accept_extensions: extensions,
                    accept_descriptions: descriptions,
                });
                return 1;
            }
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_policy::BrowserPermissionPromptReason;

    fn sample_dialog(id: u64, kind: DialogKind, message: &str, default_text: &str) -> PageDialog {
        PageDialog {
            id,
            kind,
            origin: "https://example.com".to_owned(),
            message: message.to_owned(),
            default_text: default_text.to_owned(),
        }
    }

    #[test]
    fn agent_js_dialogs_are_tracked_and_answerable_without_flipping_ownership() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);
        assert!(prompts.agent_owns_dialogs());
        assert!(prompts.can_agent_handle_js_dialog());

        let confirm_slot = Arc::new(Mutex::new(None));
        assert!(prompts.hold_agent_js_dialog_inner(
            sample_dialog(1, DialogKind::Confirm, "Proceed?", ""),
            AgentDialogContinuation::Test(confirm_slot.clone()),
        ));
        let prompt_slot = Arc::new(Mutex::new(None));
        assert!(prompts.hold_agent_js_dialog_inner(
            sample_dialog(2, DialogKind::Prompt, "Enter name", "Alice"),
            AgentDialogContinuation::Test(prompt_slot.clone()),
        ));

        // Agent-held JS dialogs must NOT flip ownership or mark the tab user-covered.
        assert!(prompts.agent_driven.load(Ordering::Acquire));
        assert!(!prompts.user_reclaimed.load(Ordering::Acquire));
        assert!(prompts.agent_owns_dialogs());
        assert!(!prompts.is_covered());
        assert!(!prompts.has_leave_dialog());
        assert!(prompts.can_agent_handle_js_dialog());
        assert!(prompts.has_agent_js_dialog());
        assert_eq!(prompts.active_agent_js_dialog().unwrap().id, 1);

        // Answer confirm(true)
        let answered1 = prompts.answer_agent_js_dialog(true, None).expect("confirm answered");
        assert_eq!(answered1.id, 1);
        assert_eq!(*confirm_slot.lock().unwrap(), Some((true, None)));

        // Answer prompt(true, Some("Bob"))
        let answered2 = prompts
            .answer_agent_js_dialog(true, Some("Bob"))
            .expect("prompt answered");
        assert_eq!(answered2.id, 2);
        assert_eq!(*prompt_slot.lock().unwrap(), Some((true, Some("Bob".to_owned()))));
        assert!(!prompts.has_agent_js_dialog());
        assert!(prompts.answer_agent_js_dialog(true, None).is_none());
    }

    #[test]
    fn agent_js_dialogs_survive_user_prompt_dismiss_and_replay_across_cdp_reattach() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);
        let (out_tx, mut out_rx) = crate::output::Output::channel();

        let confirm_slot = Arc::new(Mutex::new(None));
        assert!(prompts.hold_agent_js_dialog_inner(
            sample_dialog(42, DialogKind::Confirm, "Keep open?", ""),
            AgentDialogContinuation::Test(confirm_slot.clone()),
        ));

        // Reconnecting with prompts disabled dismisses user modals only; agent dialog stays alive!
        prompts.dismiss_user_prompts();
        assert!(prompts.has_agent_js_dialog());
        assert!(confirm_slot.lock().unwrap().is_none());

        // Re-attaching CDP (Page.enable) / Hello replays Page.javascriptDialogOpening without consuming.
        let replayed = prompts.replay_agent_js_dialogs(7, &out_tx);
        assert_eq!(replayed, 1);
        assert!(prompts.has_agent_js_dialog());
        let (msg, _) = out_rx.next().expect("replayed event emitted");
        match msg {
            EngineMsg::CdpEvent { tab_id, method, params, session_id } => {
                assert_eq!(tab_id, 7);
                assert_eq!(method, "Page.javascriptDialogOpening");
                assert_eq!(session_id, None);
                assert_eq!(params["id"], 42);
                assert_eq!(params["type"], "confirm");
                assert_eq!(params["message"], "Keep open?");
                assert_eq!(params["replayed"], true);
            }
            other => panic!("expected CdpEvent Page.javascriptDialogOpening, got {other:?}"),
        }

        // Next session can still resolve the live dialog cleanly.
        let answered = prompts.answer_agent_js_dialog(true, None).expect("answered after reattach");
        assert_eq!(answered.id, 42);
        assert_eq!(*confirm_slot.lock().unwrap(), Some((true, None)));
    }

    #[test]
    fn agent_prompt_uses_default_text_when_accepted_without_override_and_none_when_cancelled() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);

        let default_slot = Arc::new(Mutex::new(None));
        assert!(prompts.hold_agent_js_dialog_inner(
            sample_dialog(10, DialogKind::Prompt, "Project?", "fabushi"),
            AgentDialogContinuation::Test(default_slot.clone()),
        ));
        prompts.answer_agent_js_dialog(true, None).expect("accepted with default");
        assert_eq!(
            *default_slot.lock().unwrap(),
            Some((true, Some("fabushi".to_owned())))
        );

        let cancel_slot = Arc::new(Mutex::new(None));
        assert!(prompts.hold_agent_js_dialog_inner(
            sample_dialog(11, DialogKind::Prompt, "Secret?", "fallback"),
            AgentDialogContinuation::Test(cancel_slot.clone()),
        ));
        prompts
            .answer_agent_js_dialog(false, Some("ignored"))
            .expect("cancelled prompt");
        assert_eq!(*cancel_slot.lock().unwrap(), Some((false, None)));
    }

    #[test]
    fn leave_dialog_never_enters_agent_dialog_queue() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);

        let slot = Arc::new(Mutex::new(None));
        assert!(!prompts.hold_agent_js_dialog_inner(
            sample_dialog(99, DialogKind::Leave, "", ""),
            AgentDialogContinuation::Test(slot.clone()),
        ));
        assert!(!prompts.has_agent_js_dialog());
        assert_eq!(*slot.lock().unwrap(), Some((false, None)));
    }

    #[test]
    fn permission_prompt_covers_tab_and_blocks_agent_js_dialog_handling() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);
        let out_tx = Output::null();

        let dialog_slot = Arc::new(Mutex::new(None));
        assert!(prompts.hold_agent_js_dialog_inner(
            sample_dialog(1, DialogKind::Alert, "Hello", ""),
            AgentDialogContinuation::Test(dialog_slot.clone()),
        ));
        assert!(prompts.can_agent_handle_js_dialog());

        let perm = PermissionPrompt {
            id: 7,
            origin: "https://example.com".to_owned(),
            top_origin: "https://example.com".to_owned(),
            kinds: vec![PermissionKind::Camera],
            is_media: true,
            reason: Some(BrowserPermissionPromptReason::Camera),
        };
        assert!(
            prompts
                .hold_media_gate(1, perm, "allow".into(), "deny".into(), &out_tx)
                .is_none()
        );
        assert!(prompts.is_covered());
        assert!(!prompts.can_agent_handle_js_dialog());

        // Clearing permissions on origin change unblocks the tab again.
        prompts.clear_permissions_on_origin_change(1, Some("https://other.example"), &out_tx);
        assert!(!prompts.is_covered());
        assert!(prompts.can_agent_handle_js_dialog());

        // Crash/dismiss safely cancels any remaining agent dialogs.
        prompts.dismiss_all();
        assert!(!prompts.has_agent_js_dialog());
        assert_eq!(*dialog_slot.lock().unwrap(), Some((false, None)));
    }

    #[test]
    fn classify_permission_and_chooser_reasons_covers_all_18_canonical_keys() {
        use sys::cef_permission_request_types_t as P;

        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_NOTIFICATIONS as u32),
            BrowserPermissionPromptReason::Notifications
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_GEOLOCATION as u32),
            BrowserPermissionPromptReason::Location
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_CAMERA_STREAM as u32),
            BrowserPermissionPromptReason::Camera
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_MIC_STREAM as u32),
            BrowserPermissionPromptReason::Microphone
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(
                (P::CEF_PERMISSION_TYPE_CAMERA_PAN_TILT_ZOOM as u32)
                    | (P::CEF_PERMISSION_TYPE_MIC_STREAM as u32)
            ),
            BrowserPermissionPromptReason::PanTiltZoomMicrophone
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_MIDI_SYSEX as u32),
            BrowserPermissionPromptReason::Midi
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_REGISTER_PROTOCOL_HANDLER as u32),
            BrowserPermissionPromptReason::ProtocolHandler
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_CLIPBOARD as u32),
            BrowserPermissionPromptReason::Clipboard
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(1 << 26),
            BrowserPermissionPromptReason::LocalNetworkAccess
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_STORAGE_ACCESS as u32),
            BrowserPermissionPromptReason::StorageAccess
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_WINDOW_MANAGEMENT as u32),
            BrowserPermissionPromptReason::WindowManagement
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(P::CEF_PERMISSION_TYPE_LOCAL_FONTS as u32),
            BrowserPermissionPromptReason::LocalFonts
        );
        assert_eq!(
            classify_cef_permission_prompt_reason(0),
            BrowserPermissionPromptReason::PermissionPrompt
        );

        assert_eq!(
            classify_permission_or_chooser_name("bluetooth"),
            BrowserPermissionPromptReason::Bluetooth
        );
        assert_eq!(
            classify_permission_or_chooser_name("usb"),
            BrowserPermissionPromptReason::Usb
        );
        assert_eq!(
            classify_permission_or_chooser_name("serial"),
            BrowserPermissionPromptReason::Serial
        );
        assert_eq!(
            classify_permission_or_chooser_name("hid"),
            BrowserPermissionPromptReason::Hid
        );
        assert_eq!(
            classify_permission_or_chooser_name("manual_takeover"),
            BrowserPermissionPromptReason::ManualTakeover
        );
        assert_eq!(
            classify_permission_or_chooser_name("unknown_future_prompt"),
            BrowserPermissionPromptReason::PermissionPrompt
        );
    }

    #[test]
    fn user_reclaimed_tab_does_not_delegate_dialogs_to_agent() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);
        assert!(prompts.agent_owns_dialogs());
        prompts.user_reclaimed.store(true, Ordering::Release);
        assert!(!prompts.agent_owns_dialogs());
    }

    #[test]
    fn agent_popup_credit_is_one_shot_and_cleared_by_non_click_commands() {
        let prompts = TabPrompts::default();
        prompts.open_as(true, false);
        assert!(!prompts.consume_popup_credit());

        // Trusted agent mouse click arms exactly one credit.
        prompts.agent_mouse_click_input();
        assert!(prompts.consume_popup_credit());
        assert!(!prompts.consume_popup_credit());

        // Non-click agent command (`Runtime.evaluate`) MUST clear any unused agent click credit.
        prompts.agent_mouse_click_input();
        prompts.agent_command(false);
        assert!(!prompts.consume_popup_credit());

        // Non-click input (`mouseMoved`/`mouseWheel`/keys) MUST also clear agent click credit.
        prompts.agent_mouse_click_input();
        prompts.agent_input();
        assert!(!prompts.consume_popup_credit());

        // Read-only CDP inspection (`Page.getFrameTree`, `DOM.getDocument`) MUST NOT wipe an armed
        // one-shot agent click credit, while still clearing any stale human popup credit.
        prompts.popup_credit.store(true, Ordering::Release);
        prompts.agent_readonly_inspection_command();
        assert!(!prompts.consume_popup_credit());

        prompts.agent_mouse_click_input();
        prompts.agent_readonly_inspection_command();
        assert!(prompts.consume_popup_credit());
        assert!(!prompts.consume_popup_credit());

        // Human click credit still works independently and consumes once.
        prompts.popup_credit.store(true, Ordering::Release);
        assert!(prompts.consume_popup_credit());
        assert!(!prompts.consume_popup_credit());
    }

    #[test]
    fn host_bridged_file_dialog_lifecycle_and_mode_mapping() {
        use sys::cef_file_dialog_mode_t as M;
        assert_eq!(map_cef_file_dialog_mode(M::FILE_DIALOG_OPEN), FileDialogKind::Open);
        assert_eq!(
            map_cef_file_dialog_mode(M::FILE_DIALOG_OPEN_MULTIPLE),
            FileDialogKind::OpenMultiple
        );
        assert_eq!(
            map_cef_file_dialog_mode(M::FILE_DIALOG_OPEN_FOLDER),
            FileDialogKind::OpenFolder
        );
        assert_eq!(map_cef_file_dialog_mode(M::FILE_DIALOG_SAVE), FileDialogKind::Save);

        let prompts = TabPrompts::default();
        assert!(!prompts.is_covered());

        let slot1 = Arc::new(Mutex::new(None));
        prompts.hold_file_dialog_inner(10, FileDialogContinuation::Test(slot1.clone()));
        assert!(prompts.is_covered());

        // Answering with valid paths resolves the callback and clears `is_covered`.
        let chosen = vec!["/tmp/a.png".to_owned(), "  ".to_owned(), "/tmp/b.pdf".to_owned()];
        assert!(prompts.answer_file_dialog(10, Some(&chosen)));
        assert!(!prompts.is_covered());
        assert_eq!(
            *slot1.lock().unwrap(),
            Some(Some(vec!["/tmp/a.png".to_owned(), "/tmp/b.pdf".to_owned()]))
        );
        // Duplicate answer is a clean no-op.
        assert!(!prompts.answer_file_dialog(10, None));

        // Exceeding MAX_HELD_FILE_DIALOGS cancels the oldest stale dialog cleanly.
        let mut slots = Vec::new();
        for id in 1..=(MAX_HELD_FILE_DIALOGS as u64 + 1) {
            let s = Arc::new(Mutex::new(None));
            prompts.hold_file_dialog_inner(id, FileDialogContinuation::Test(s.clone()));
            slots.push(s);
        }
        assert_eq!(*slots[0].lock().unwrap(), Some(None));
        assert!(slots[1].lock().unwrap().is_none());

        // `dismiss_user_prompts` cancels all remaining held file dialogs.
        prompts.dismiss_user_prompts();
        assert!(!prompts.is_covered());
        for s in &slots[1..] {
            assert_eq!(*s.lock().unwrap(), Some(None));
        }
    }
}
