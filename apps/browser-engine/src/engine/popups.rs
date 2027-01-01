//! Managed windowless OSR popup adoption (`window.open` with preserved `window.opener` and
//! `window.close()`).
//!
//! OAuth / SSO sign-in flows (Google Identity Services `accounts.google.com/gsi/transform` used
//! by X.com, Apple Sign-In, Stripe, etc.) open a popup window via `window.open(...)`, complete
//! login in that popup, send the token back via `window.opener.postMessage(...)`, and close the
//! popup via `window.close()`. Cancelling `on_before_popup` and opening a separate `CefBrowser`
//! severs `window.opener`, leaving the popup permanently blank on `/gsi/transform` and preventing
//! the opener site from ever logging in.
//!
//! This module allows user-gesture, non-preview, non-isolated `Default`-context popups that
//! request JS opener access to be created by CEF as genuine windowless OSR child browsers in the
//! same BrowsingInstance, then adopts them immediately on `on_after_created` into `EngineManager`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::{
    Browser, BrowserSettings, Client, ImplBrowser, ImplBrowserHost, WindowInfo,
};

use super::{BASE_COLOR, EngineManager, ManagedTab, lifecycle};
use crate::handlers::{
    CdpPending, FrameRing, TabCdpObserver, TabDisplayHandler, TabExtPolicy, TabLoadHandler,
    TabRenderHandler, TabRequestHandler, ViewRectState,
};
use crate::output::Output;
use crate::tab_client::SidecarTabClient;
use crate::wire::{ContextKind, CursorKind, EngineMsg, TabSnapshot};

/// Adopted popup tab IDs start at `2_000_000`, strictly disjoint from host tab IDs (`1..`) and
/// extension-opened tab IDs (`1_000_000..`).
const POPUP_TAB_ID_BASE: u64 = 2_000_000;

thread_local! {
    static ADOPTED_POPUPS: RefCell<Vec<(u64, u64, Browser)>> = const { RefCell::new(Vec::new()) };
}

/// Queues a CEF-created OSR popup `Browser` on the CEF UI / main thread for immediate adoption.
pub(crate) fn push_adopted_popup_browser(tab_id: u64, opener_tab_id: u64, browser: Browser) {
    ADOPTED_POPUPS.with(|cell| {
        cell.borrow_mut().push((tab_id, opener_tab_id, browser));
    });
}

fn drain_adopted_popup_browsers() -> Vec<(u64, u64, Browser)> {
    ADOPTED_POPUPS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

pub(crate) struct PendingAdoptedPopup {
    pub(crate) opener_tab_id: u64,
    pub(crate) url: String,
    pub(crate) background: bool,
    pub(crate) opener_agent_driven: bool,
    pub(crate) view_state: Arc<Mutex<ViewRectState>>,
    pub(crate) snap: Arc<Mutex<TabSnapshot>>,
    pub(crate) file_roots: Arc<Mutex<Vec<String>>>,
    pub(crate) allowed_ext_ids: Arc<Mutex<Vec<String>>>,
    pub(crate) cdp_id_map: Arc<Mutex<HashMap<i32, CdpPending>>>,
    pub(crate) input_guard: Arc<Mutex<crate::input_guard::InputGuard>>,
    pub(crate) emulation_scale: Arc<AtomicU32>,
    pub(crate) prompts: Arc<crate::prompts::TabPrompts>,
    pub(crate) media_gate: Arc<crate::media_gate::TabMediaGate>,
    pub(crate) menu: Arc<crate::menu::TabMenuState>,
    pub(crate) download_gen: u64,
    pub(crate) download_alive: Arc<AtomicBool>,
    pub(crate) deferred_initial: Arc<AtomicBool>,
    pub(crate) awake: Arc<AtomicBool>,
    pub(crate) dropped_frame: Arc<AtomicBool>,
    pub(crate) last_painted_px: Arc<AtomicU64>,
    pub(crate) context_ready: Arc<AtomicBool>,
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) frames: FrameRing,
}

/// Shared factory allowing `TabLifeSpanHandler::on_before_popup` to build a full windowless OSR
/// `SidecarTabClient` for user-gesture popups while preserving `window.opener`.
pub struct PopupFactory {
    next_tab_id: AtomicU64,
    mach_port: Arc<AtomicU32>,
    out_tx: Output,
    events: std::sync::mpsc::Sender<crate::Event>,
    prompt_shared: crate::prompts::PromptShared,
    permissions: Arc<crate::permissions::PermissionTracker>,
    downloads: Arc<crate::downloads::Downloads>,
    next_cdp_id: Arc<AtomicI32>,
    daily_driver: Arc<AtomicBool>,
    custom_ca: Arc<crate::custom_ca::CustomCaStore>,
    pending: Mutex<HashMap<u64, PendingAdoptedPopup>>,
    #[cfg(windows)]
    gpu: Option<Arc<crate::d3d_frames::Gpu>>,
}

impl PopupFactory {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        mach_port: Arc<AtomicU32>,
        out_tx: Output,
        events: std::sync::mpsc::Sender<crate::Event>,
        prompt_shared: crate::prompts::PromptShared,
        permissions: Arc<crate::permissions::PermissionTracker>,
        downloads: Arc<crate::downloads::Downloads>,
        next_cdp_id: Arc<AtomicI32>,
        daily_driver: Arc<AtomicBool>,
        custom_ca: Arc<crate::custom_ca::CustomCaStore>,
        #[cfg(windows)] gpu: Option<Arc<crate::d3d_frames::Gpu>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            next_tab_id: AtomicU64::new(POPUP_TAB_ID_BASE),
            mach_port,
            out_tx,
            events,
            prompt_shared,
            permissions,
            downloads,
            next_cdp_id,
            daily_driver,
            custom_ca,
            pending: Mutex::new(HashMap::new()),
            #[cfg(windows)]
            gpu,
        })
    }

    /// Configures `window_info`, `client`, and `settings` for a managed windowless OSR popup that
    /// preserves `window.opener`. Returns `true` when prepared (caller should return `0` from
    /// `on_before_popup`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_osr_popup(
        self: &Arc<Self>,
        opener_tab_id: u64,
        opener_view_state: &Arc<Mutex<ViewRectState>>,
        url: String,
        background: bool,
        opener_agent_driven: bool,
        window_info: Option<&mut WindowInfo>,
        client: Option<&mut Option<Client>>,
        settings: Option<&mut BrowserSettings>,
    ) -> bool {
        let (Some(win_slot), Some(client_slot), Some(settings_slot)) =
            (window_info, client, settings)
        else {
            return false;
        };

        let popup_tab_id = self.next_tab_id.fetch_add(1, Ordering::Relaxed);
        let initial_view = opener_view_state.lock().unwrap().clone();
        let view_state = Arc::new(Mutex::new(initial_view));
        let file_roots = Arc::new(Mutex::new(Vec::new()));
        let allowed_ext_ids = Arc::new(Mutex::new(Vec::new()));
        let context_ready = Arc::new(AtomicBool::new(true));
        let deferred_initial = Arc::new(AtomicBool::new(false));
        let snap = Arc::new(Mutex::new(TabSnapshot {
            tab_id: popup_tab_id,
            url: url.clone(),
            title: "New tab".into(),
            loading: !url.eq_ignore_ascii_case("about:blank"),
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            cursor: CursorKind::Default,
            load_error: None,
            favicon: None,
            context: ContextKind::Default,
            preview: None,
            agent_driven: opener_agent_driven,
            document: 0,
            audible: false,
        }));

        #[cfg(windows)]
        let frames: FrameRing = self
            .gpu
            .clone()
            .map(|gpu| Arc::new(Mutex::new(crate::d3d_frames::TabFrames::new(gpu, popup_tab_id))));
        #[cfg(target_os = "linux")]
        let frames: FrameRing = None;
        #[cfg(target_os = "macos")]
        let frames: FrameRing = ();
        #[cfg(windows)]
        let shared_texture = frames.is_some();
        #[cfg(target_os = "linux")]
        let shared_texture = false;
        #[cfg(target_os = "macos")]
        let shared_texture = self.mach_port.load(Ordering::Acquire) != 0;

        let awake = Arc::new(AtomicBool::new(true));
        let dropped_frame = Arc::new(AtomicBool::new(false));
        let last_painted_px = Arc::new(AtomicU64::new(0));
        let render = TabRenderHandler::new(
            popup_tab_id,
            view_state.clone(),
            Arc::new(Mutex::new(None)),
            self.mach_port.clone(),
            self.out_tx.clone(),
            Arc::new(AtomicU64::new(0)),
            awake.clone(),
            dropped_frame.clone(),
            last_painted_px.clone(),
            frames.clone(),
            #[cfg(target_os = "linux")]
            self.events.clone(),
            #[cfg(not(target_os = "linux"))]
            (),
        );
        let prompts = Arc::new(crate::prompts::TabPrompts::default());
        prompts.open_as(opener_agent_driven, false);
        let favicon = Arc::new(crate::favicon::TabFavicon::default());
        let diagnostics = Arc::new(crate::diagnostics::TabDiagnostics::default());
        let menu_state = Arc::new(crate::menu::TabMenuState::default());
        let media_gate = Arc::new(crate::media_gate::TabMediaGate::new());

        let display = TabDisplayHandler::new(
            popup_tab_id,
            None,
            snap.clone(),
            prompts.clone(),
            media_gate.clone(),
            self.permissions.clone(),
            None,
            favicon,
            deferred_initial.clone(),
            self.out_tx.clone(),
            self.events.clone(),
        );
        let load = TabLoadHandler::new(
            popup_tab_id,
            file_roots.clone(),
            None,
            snap.clone(),
            prompts.clone(),
            media_gate.clone(),
            diagnostics.clone(),
            deferred_initial.clone(),
            self.out_tx.clone(),
            self.events.clone(),
        );
        let input_guard = Arc::new(Mutex::new(crate::input_guard::InputGuard::default()));
        let cdp_id_map = Arc::new(Mutex::new(HashMap::new()));
        let emulation_scale = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let request = TabRequestHandler::new(
            popup_tab_id,
            file_roots.clone(),
            TabExtPolicy {
                allowed_ext_ids: allowed_ext_ids.clone(),
                popup_ext_id: None,
                isolated: false,
            },
            None,
            context_ready.clone(),
            snap.clone(),
            self.prompt_shared.clone(),
            prompts.clone(),
            media_gate.clone(),
            input_guard.clone(),
            cdp_id_map.clone(),
            emulation_scale.clone(),
            self.next_cdp_id.clone(),
            self.permissions.clone(),
            self.downloads.clone(),
            None,
            diagnostics,
            self.custom_ca.clone(),
            self.out_tx.clone(),
            self.events.clone(),
        );
        let download_gen = self.downloads.alloc_tab_gen();
        let download_alive = Arc::new(AtomicBool::new(true));
        let download = crate::downloads::TabDownloadHandler::new(
            popup_tab_id,
            download_gen,
            download_alive.clone(),
            false,
            false,
            context_ready.clone(),
            prompts.clone(),
            self.downloads.clone(),
            self.out_tx.clone(),
        );
        let life_span = crate::prompts::TabLifeSpanHandler::new(
            popup_tab_id,
            false,
            self.daily_driver.clone(),
            context_ready.clone(),
            prompts.clone(),
            self.out_tx.clone(),
            self.events.clone(),
            Some(opener_tab_id),
            Some(Arc::clone(self)),
            Some(view_state.clone()),
        );
        let jsdialog = crate::prompts::TabDialogHandler::new(
            popup_tab_id,
            self.prompt_shared.clone(),
            prompts.clone(),
            None,
            self.out_tx.clone(),
        );
        let permission = crate::prompts::TabPermissionHandler::new(
            popup_tab_id,
            false,
            context_ready.clone(),
            self.prompt_shared.clone(),
            prompts.clone(),
            self.out_tx.clone(),
        );
        let dialog = crate::prompts::TabFileDialogHandler::new(
            popup_tab_id,
            false,
            self.prompt_shared.clone(),
            prompts.clone(),
            self.out_tx.clone(),
        );
        let find = crate::find::TabFindHandler::new(
            popup_tab_id,
            self.out_tx.clone(),
            Arc::new(crate::find::FindState::default()),
        );
        let context_menu = crate::menu::TabContextMenuHandler::new(
            popup_tab_id,
            self.prompt_shared.clone(),
            prompts.clone(),
            file_roots.clone(),
            None,
            None,
            menu_state.clone(),
            self.out_tx.clone(),
        );
        let popup_client = SidecarTabClient::new(
            render,
            display,
            load,
            request,
            download,
            life_span,
            jsdialog,
            permission,
            dialog,
            find,
            context_menu,
            crate::tab_client::TabFrameHandler::new(
                popup_tab_id,
                prompts.clone(),
                self.events.clone(),
            ),
            prompts.clone(),
            self.daily_driver.clone(),
            false,
            Some(crate::tab_client::TabClipboardMirrorPolicy {
                tab_id: popup_tab_id,
                isolated: false,
                context_ready: context_ready.clone(),
                allowed_ext_ids: allowed_ext_ids.clone(),
                ext_clipboard_write_ids: Arc::new(Mutex::new(std::collections::HashSet::new())),
                out_tx: self.out_tx.clone(),
            }),
        );

        let mut win_info = WindowInfo::default().set_as_windowless(Default::default());
        win_info.shared_texture_enabled = i32::from(shared_texture);
        win_info.external_begin_frame_enabled = 0;

        *win_slot = win_info;
        *settings_slot = crate::clipboard_gate::browser_settings(BASE_COLOR, false);
        *client_slot = Some(popup_client);

        self.pending.lock().unwrap().insert(
            popup_tab_id,
            PendingAdoptedPopup {
                opener_tab_id,
                url,
                background,
                opener_agent_driven,
                view_state,
                snap,
                file_roots,
                allowed_ext_ids,
                cdp_id_map,
                input_guard,
                emulation_scale,
                prompts,
                media_gate,
                menu: menu_state,
                download_gen,
                download_alive,
                deferred_initial,
                awake,
                dropped_frame,
                last_painted_px,
                context_ready,
                #[cfg(any(windows, target_os = "linux"))]
                frames,
            },
        );
        true
    }
}

impl EngineManager {
    /// Adopts any CEF OSR popup browsers created via `on_before_popup` -> `on_after_created` on
    /// the CEF UI / main thread, wiring their CDP observers, passkey/media gates, and notifying
    /// the host app with `EngineMsg::PopupOpen { adopted_tab_id: Some(tab_id), .. }`.
    pub fn poll_adopted_popups(&mut self) {
        let created = drain_adopted_popup_browsers();
        for (tab_id, opener_tab_id, browser) in created {
            let Some(pending) = self.popup_factory.pending.lock().unwrap().remove(&tab_id) else {
                continue;
            };
            let Some(host) = browser.host() else {
                self.downloads.close_tab(tab_id, pending.download_gen);
                continue;
            };
            let (opener_agent_driven, opener_fingerprint, opener_context, opener_isolated) = self
                .tabs
                .get(&opener_tab_id)
                .map(|opener| {
                    (
                        opener.prompts.agent_driven.load(Ordering::Acquire),
                        opener.fingerprint.clone(),
                        opener.context.clone(),
                        opener.isolated,
                    )
                })
                .unwrap_or((pending.opener_agent_driven, None, ContextKind::Default, false));
            pending.prompts.open_as(opener_agent_driven, false);
            {
                let mut snap = pending.snap.lock().unwrap();
                snap.agent_driven = opener_agent_driven;
                snap.context = opener_context.clone();
            }
            let cdp_ledger = Arc::new(Mutex::new(
                crate::cdp_ledger::EngineCdpLedger::with_registered_exts(
                    self.registered_ext_ids.clone(),
                ),
            ));
            let passkeys = Arc::new(crate::passkeys::TabPasskeyGate::new(
                tab_id,
                opener_agent_driven,
                self.host_passkeys,
            ));
            let notification_gate = Arc::new(crate::notification_gate::TabNotificationGate::new());
            let clipboard_gate = Arc::new(crate::clipboard_gate::TabClipboardGate::new(
                false,
                false,
                opener_agent_driven,
                false,
                self.ext_clipboard_write_ids.clone(),
                None,
            ));
            let internal_picked = Arc::new(Mutex::new(Vec::new()));
            let pending_clears = Arc::new(Mutex::new(Vec::new()));
            let mut observer = TabCdpObserver::new(
                tab_id,
                false,
                opener_isolated,
                false,
                None,
                pending.snap.clone(),
                pending.cdp_id_map.clone(),
                internal_picked.clone(),
                pending_clears.clone(),
                cdp_ledger.clone(),
                passkeys.clone(),
                pending.media_gate.clone(),
                notification_gate.clone(),
                clipboard_gate.clone(),
                pending.allowed_ext_ids.clone(),
                pending.context_ready,
                self.prompt_shared.clone(),
                pending.input_guard.clone(),
                pending.emulation_scale.clone(),
                self.next_cdp_id.clone(),
                pending.prompts.clone(),
                self.permissions.clone(),
                self.downloads.clone(),
                pending.download_gen,
                pending.deferred_initial.clone(),
                self.extensions.is_some(),
                self.events.clone(),
                self.out_tx.clone(),
            );
            let cdp_reg = host.add_dev_tools_message_observer(Some(&mut observer));
            let mut arm = cdp_ledger.lock().unwrap().arm();
            arm.extend(passkeys.attach_messages(None));
            arm.extend(pending.media_gate.attach_messages(None));
            arm.extend(notification_gate.attach_messages(None));
            arm.extend(clipboard_gate.attach_messages(None));
            if opener_agent_driven {
                arm.push(passkeys.file_chooser_intercept_msg(true, None));
            }
            for raw in arm {
                host.send_dev_tools_message(Some(raw.as_bytes()));
            }
            if (!passkeys.native() && !passkeys.host_bridge()) || opener_agent_driven {
                for raw in passkeys.enforce_messages() {
                    if host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                        passkeys.on_enforce_send_failed();
                    }
                }
            }
            if let Some(ref fp) = opener_fingerprint {
                Self::apply_tab_fingerprint_cdp(&self.next_cdp_id, &host, fp);
            }
            if let Some(dark) = self.dark {
                self.send_color_scheme(&host, dark);
            }
            let focused = !pending.background;
            let url = pending.url.clone();
            let background = pending.background;
            self.contexts.register_adopted_popup_tab(opener_tab_id, tab_id);
            self.tabs.insert(
                tab_id,
                ManagedTab {
                    browser,
                    host,
                    file_roots: pending.file_roots,
                    allowed_ext_ids: pending.allowed_ext_ids,
                    allow_extension_pages: false,
                    isolated: opener_isolated,
                    is_popup: false,
                    preview: None,
                    #[cfg(target_os = "linux")]
                    preview_spec: None,
                    view_state: pending.view_state,
                    fingerprint: opener_fingerprint,
                    fingerprint_screen: Arc::new(Mutex::new(None)),
                    snap: pending.snap,
                    cdp_id_map: pending.cdp_id_map,
                    cdp_ledger,
                    passkeys,
                    media_gate: pending.media_gate,
                    notification_gate,
                    clipboard_gate,
                    input_guard: pending.input_guard,
                    emulation_scale: pending.emulation_scale,
                    internal_picked,
                    pending_clears,
                    prompts: pending.prompts,
                    menu: pending.menu,
                    download_gen: pending.download_gen,
                    prior_download_gens: Vec::new(),
                    download_alive: pending.download_alive,
                    context: opener_context,
                    last_loading: false,
                    generation: 0,
                    deferred_initial: pending.deferred_initial,
                    _cdp_reg: cdp_reg,
                    held_buttons: 0,
                    render_mode: lifecycle::TabRenderMode::AwakeBackground,
                    awake: pending.awake,
                    dropped_frame: pending.dropped_frame,
                    last_painted_px: pending.last_painted_px,
                    resize_while_hidden: false,
                    #[cfg(target_os = "linux")]
                    shown: focused,
                    #[cfg(any(windows, target_os = "linux"))]
                    frames: pending.frames,
                },
            );
            if opener_agent_driven {
                self.unthrottled_tabs.insert(tab_id);
            }
            // Keep the opener tab visible alongside the popup so `window.opener.postMessage`
            // delivers immediately without background throttling.
            if self.tabs.contains_key(&opener_tab_id) {
                self.visible_tabs.insert(opener_tab_id);
            }
            self.on_tab_opened(tab_id, focused, false);
            let _ = self.out_tx.send(EngineMsg::PopupOpen {
                tab_id: opener_tab_id,
                url,
                background,
                adopted_tab_id: Some(tab_id),
            });
        }
    }
}
