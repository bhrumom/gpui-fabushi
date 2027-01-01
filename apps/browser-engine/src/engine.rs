//! Multi-tab CEF OSR manager inside the sidecar process.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::{
    Browser, BrowserHost, CefString, ImplBrowser, ImplBrowserHost, ImplFrame,
    MouseEvent, PaintElementType, Registration, RequestContext, WindowInfo, sys,
};
use serde_json::{Value, json};

pub use crate::cef_runtime::CefRuntime;
use crate::handlers::{
    CdpPending, FrameRing, PendingClear, PendingPick, TabCdpObserver, TabDisplayHandler,
    TabExtPolicy, TabLoadHandler, TabRenderHandler, TabRequestHandler, ViewRectState, cef_mods,
};
use crate::keys::send_key;
use crate::preview::{PreviewGrant, PreviewRegistry};
use crate::tab_client::SidecarTabClient;
use crate::wire::{
    CursorKind, EngineMsg, HostMsg, PreviewSpec, TabSnapshot,
};

/// Opaque page background (ARGB) for pages that specify none: standard CSS canvas white across all
/// platforms so light-only pages that omit `html`/`body` `background-color` (e.g. Google Cloud
/// OAuth code pages) remain legible even when dark `prefers-color-scheme` is emulated.
pub(crate) const BASE_COLOR: u32 = 0xFFFF_FFFF;

pub(crate) struct ManagedTab {
    pub(crate) browser: Browser,
    pub(crate) host: BrowserHost,
    file_roots: Arc<Mutex<Vec<String>>>,
    allowed_ext_ids: Arc<Mutex<Vec<String>>>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    allow_extension_pages: bool,
    pub(crate) isolated: bool,
    pub(crate) is_popup: bool,
    pub(crate) preview: Option<Arc<PreviewGrant>>,
    #[cfg(target_os = "linux")]
    preview_spec: Option<PreviewSpec>,
    view_state: Arc<Mutex<ViewRectState>>,
    pub(crate) fingerprint: Option<browser_policy::FingerprintProfileSpec>,
    pub(crate) fingerprint_screen: Arc<Mutex<Option<browser_policy::ScreenGeometrySpec>>>,
    pub(crate) snap: Arc<Mutex<TabSnapshot>>,
    pub(crate) cdp_id_map: Arc<Mutex<HashMap<i32, CdpPending>>>,
    pub(crate) cdp_ledger: Arc<Mutex<crate::cdp_ledger::EngineCdpLedger>>,
    pub(crate) passkeys: Arc<crate::passkeys::TabPasskeyGate>,
    pub(crate) media_gate: Arc<crate::media_gate::TabMediaGate>,
    pub(crate) notification_gate: Arc<crate::notification_gate::TabNotificationGate>,
    pub(crate) clipboard_gate: Arc<crate::clipboard_gate::TabClipboardGate>,
    pub(crate) input_guard: Arc<Mutex<crate::input_guard::InputGuard>>,
    pub(crate) emulation_scale: Arc<std::sync::atomic::AtomicU32>,
    internal_picked: Arc<Mutex<Vec<PendingPick>>>,
    pending_clears: Arc<Mutex<Vec<PendingClear>>>,
    pub(crate) prompts: Arc<crate::prompts::TabPrompts>,
    menu: Arc<crate::menu::TabMenuState>,
    download_gen: u64,
    /// Download generations carried over from prior hibernation cycles so real `CloseTab` cleans them up.
    prior_download_gens: Vec<u64>,
    download_alive: Arc<AtomicBool>,
    context: crate::wire::ContextKind,
    /// Last seen `loading`, so a finished load marks its side of the cookie mirror dirty.
    last_loading: bool,
    generation: u64,
    deferred_initial: Arc<AtomicBool>,
    _cdp_reg: Option<Registration>,
    held_buttons: u32,
    pub(crate) render_mode: lifecycle::TabRenderMode,
    pub(crate) awake: Arc<AtomicBool>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) dropped_frame: Arc<AtomicBool>,
    pub(crate) last_painted_px: Arc<AtomicU64>,
    pub(crate) resize_while_hidden: bool,
    /// Linux: whether it's currently visible in a desktop pane, to reopen it so on transport reset.
    #[cfg(target_os = "linux")]
    shown: bool,
    #[cfg(any(windows, target_os = "linux"))]
    frames: FrameRing,
}

pub struct EngineManager {
    tabs: HashMap<u64, ManagedTab>,
    /// Preserved download generations for hibernated tabs until woken or permanently closed.
    hibernated_downloads: HashMap<u64, Vec<u64>>,
    visible_tabs: HashSet<u64>,
    unthrottled_tabs: HashSet<u64>,
    focused_tab: Option<u64>,
    lifecycle_mode: lifecycle::LifecycleMode,
    mach_port: Arc<AtomicU32>,
    out_tx: crate::output::Output,
    events: std::sync::mpsc::Sender<crate::Event>,
    extensions: Option<crate::extensions::ExtensionHost>,
    rejected_exts: Vec<String>,
    app_handles_ext_tabs: bool,
    next_ext_open_req: u64,
    pending_ext_opens: HashMap<u64, (String, i64, String)>,
    unmanaged_ext_tabs: usize,
    seed_probe: Option<BrowserHost>,
    next_ext_tab_id: u64,
    pub(super) next_cdp_id: Arc<AtomicI32>,
    next_eref: u64,
    /// Agent commands waiting, in arrival order, for their tab's `WebAuthn.enable` reply.
    passkey_held: Vec<HostMsg>,
    default_locked: bool, // `context::lock_chrome_services` held on `Default`
    pub(super) ext_clipboard_write_ids: Arc<Mutex<std::collections::HashSet<String>>>,
    pub(super) registered_ext_ids: Arc<Mutex<std::collections::HashSet<String>>>,
    /// The app's scheme, once it said (`HostMsg::SetColorScheme`).
    dark: Option<bool>,
    /// Whether the connected desktop app can fulfill macOS WebAuthn / Passkey ceremonies natively.
    pub(super) host_passkeys: bool,
    /// CLI/env opt-in for daily-driver mode (`--daily-driver` / `FABUSHI_BROWSER_DAILY_DRIVER=1`).
    cli_daily_driver: bool,
    /// Live opt-in daily-driver toggle (`cli_daily_driver || Hello.daily_driver`), shared with
    /// `TabCommandHandler` and `TabLifeSpanHandler` so non-agent, non-preview human tabs can use
    /// bookmarks/DevTools/print/save/view-source/autofill while agent/preview tabs stay hardened.
    daily_driver: Arc<AtomicBool>,
    /// Discovered custom/egress CA trust store (fail-closed fallback for `ERR_CERT_AUTHORITY_INVALID`).
    custom_ca: Arc<crate::custom_ca::CustomCaStore>,
    /// Shared factory for managed windowless OSR popups preserving `window.opener`.
    pub(super) popup_factory: Arc<popups::PopupFactory>,
    /// The user's home directory, for filtering overly broad workspace `file_roots`.
    home: Option<String>,
    /// The pages' downloads, in the profile's `opencode-page-downloads` folder.
    downloads: Arc<crate::downloads::Downloads>,
    /// Engine profile directory holding `opencode-page-downloads` and `opencode-page-uploads`.
    profile_dir: std::path::PathBuf,
    /// True when the engine fell back to an ephemeral `<profile>-throwaway/pid-<pid>` profile.
    temporary_profile: bool,
    /// Shared prompt-handling toggle (`Hello.prompts`) and monotonic ID counter.
    prompt_shared: crate::prompts::PromptShared,
    /// Tracks persistent `"Always"` and per-tab `"Allow this time"` site permissions.
    permissions: Arc<crate::permissions::PermissionTracker>,
    /// Isolated `oc-preview://` grant & async remote/artifact proxy registry.
    previews: Arc<PreviewRegistry>,
    /// Shared pool of isolated `CefRequestContext`s for previews and remote servers.
    contexts: crate::context::ContextPool,
    /// `CefCookieManager` list/import/delete/probe/clear and the two-way remote cookie mirror.
    cookies: crate::cookies::CookieController,
    /// The `Default` profile's cache path, where the startup probe cookie is verified on disk.
    profile_cache: String,
    /// Diagnostic reason when `temporary_profile == true`.
    profile_fallback_reason: Option<String>,
    /// Windows: the D3D11 device frames are copied on; None renders on the CPU instead.
    #[cfg(windows)]
    gpu: Option<Arc<crate::d3d_frames::Gpu>>,
    /// Linux: dmabufs, read-back or CPU paints once they can't work, and where tabs report a
    /// failed frame (`crate::Event::FramesFailed`).
    #[cfg(target_os = "linux")]
    transport: crate::dmabuf_frames::Transport,
}

impl EngineManager {
    /// Windows: `gpu` is the D3D11 device frames are copied on (None renders on the CPU).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        out_tx: crate::output::Output,
        downloads: crate::downloads::DownloadRoots,
        events: std::sync::mpsc::Sender<crate::Event>,
        previews: Arc<PreviewRegistry>,
        #[cfg(windows)] gpu: Option<Arc<crate::d3d_frames::Gpu>>,
        #[cfg(target_os = "linux")] transport: crate::dmabuf_frames::Transport,
        extensions: Option<crate::extensions::ExtensionHost>,
        rejected_exts: Vec<String>,
        cli_daily_driver: bool,
        custom_ca: Arc<crate::custom_ca::CustomCaStore>,
        profile_fallback_reason: Option<String>,
    ) -> Self {
        if let Some(global) = cef::request_context_get_global_context() {
            crate::permissions::block_device_permission_guards(&global);
            crate::permissions::scrub_legacy_content_settings(&global);
            crate::context::disable_non_proxied_udp(&global);
        }
        // Chrome services official lacks, off on `Default` too; else `Default` tabs are refused (N9).
        let default_locked = cef::request_context_get_global_context().is_some_and(|g| {
            let locked = crate::context::lock_chrome_services(&g);
            if locked && cli_daily_driver {
                crate::context::set_default_local_autofill(&g, true);
            }
            locked
        });
        let daily_driver = Arc::new(AtomicBool::new(cli_daily_driver));
        let ext_clipboard_write_ids = Arc::new(Mutex::new(extensions.as_ref().map(|e| e.clipboard_write_ext_ids()).unwrap_or_default()));
        let registered_ext_ids = Arc::new(Mutex::new(extensions.as_ref().map(|e| e.registered_ext_ids()).unwrap_or_default()));
        let mach_port = Arc::new(AtomicU32::new(0));
        let next_cdp_id = Arc::new(AtomicI32::new(100));
        let downloads_mgr = crate::downloads::Downloads::open(&downloads);
        let prompt_shared = crate::prompts::PromptShared::default();
        let permissions = Arc::new(crate::permissions::PermissionTracker::default());
        let has_custom_ca = !custom_ca.is_empty();
        let popup_factory = popups::PopupFactory::new(
            mach_port.clone(),
            out_tx.clone(),
            events.clone(),
            prompt_shared.clone(),
            permissions.clone(),
            downloads_mgr.clone(),
            next_cdp_id.clone(),
            daily_driver.clone(),
            custom_ca.clone(),
            #[cfg(windows)]
            gpu.clone(),
        );
        Self {
            tabs: HashMap::new(),
            hibernated_downloads: HashMap::new(),
            visible_tabs: HashSet::new(),
            unthrottled_tabs: HashSet::new(),
            focused_tab: None,
            lifecycle_mode: lifecycle::LifecycleMode::Legacy,
            mach_port,
            out_tx,
            events: events.clone(),
            extensions,
            rejected_exts,
            app_handles_ext_tabs: false,
            next_ext_open_req: 1,
            pending_ext_opens: HashMap::new(),
            unmanaged_ext_tabs: 0,
            seed_probe: None,
            next_ext_tab_id: 1_000_000,
            next_cdp_id,
            next_eref: 1,
            passkey_held: Vec::new(),
            default_locked,
            ext_clipboard_write_ids,
            registered_ext_ids,
            dark: None,
            host_passkeys: false,
            cli_daily_driver,
            daily_driver,
            custom_ca,
            popup_factory,
            home: crate::profile::home_dir(),
            downloads: downloads_mgr,
            profile_dir: downloads.profile.clone(),
            temporary_profile: downloads.temporary_profile,
            prompt_shared,
            permissions,
            previews,
            contexts: crate::context::ContextPool::new(events.clone(), downloads.profile.clone(), has_custom_ca),
            cookies: crate::cookies::CookieController::new(events),
            profile_cache: downloads.profile.join("Default").to_string_lossy().into_owned(),
            profile_fallback_reason,
            #[cfg(windows)]
            gpu,
            #[cfg(target_os = "linux")]
            transport,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty() && self.hibernated_downloads.is_empty()
    }

    fn sync_default_proxy_if_changed(&mut self) {
        if let Some(auth_proxy) = self.contexts.refresh_default_proxy() {
            for t in self.tabs.values() {
                let inherits = t.context.is_default()
                    || matches!(
                        t.context,
                        crate::wire::ContextKind::Private
                            | crate::wire::ContextKind::FingerprintProfile { proxy: None, .. }
                    );
                if inherits {
                    *t.prompts.proxy.lock().unwrap() = auth_proxy.clone();
                }
            }
        }
    }

    pub fn on_host_disconnected(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let prev = self.mach_port.swap(0, Ordering::AcqRel);
            crate::handlers::deallocate_mach_port(prev);
        }
        self.prompt_shared.host_file_dialogs.store(false, Ordering::Release);
        for tab in self.tabs.values() {
            tab.prompts.cancel_file_dialogs();
        }
        self.previews.cancel_all_proxies();
        self.downloads.cancel_all_pending_saves();
        self.on_disconnect_lifecycle();
    }

    pub fn handle(&mut self, msg: HostMsg) -> bool {
        if self.refuse_if_controlled_tab_blocked(&msg) {
            return true;
        }
        let Some(msg) = self.wait_for_passkey_refusal(msg) else {
            return true;
        };
        self.handle_msg(msg)
    }

    fn handle_msg(&mut self, msg: HostMsg) -> bool {
        match msg {
            HostMsg::Hello {
                mach_service,
                prompts,
                extensions,
                download_save,
                tab_lifecycle,
                host_passkeys,
                daily_driver,
                host_file_dialogs,
                ..
            } => {
                self.prompt_shared.enabled.store(prompts, Ordering::Relaxed);
                self.prompt_shared
                    .host_file_dialogs
                    .store(host_file_dialogs, Ordering::Release);
                self.app_handles_ext_tabs = extensions;
                self.host_passkeys = host_passkeys;
                let effective_daily_driver = self.cli_daily_driver || daily_driver;
                let prev_daily_driver = self.daily_driver.swap(effective_daily_driver, Ordering::AcqRel);
                if prev_daily_driver != effective_daily_driver
                    && let Some(global) = cef::request_context_get_global_context()
                {
                    crate::context::set_default_local_autofill(&global, effective_daily_driver);
                }
                self.downloads.set_download_save_enabled(download_save);
                self.on_hello_lifecycle(tab_lifecycle);
                #[cfg(not(target_os = "macos"))]
                let _ = mach_service;
                #[cfg(target_os = "macos")]
                {
                    let next_port = mach_service
                        .as_deref()
                        .map(crate::handlers::lookup_mach_port)
                        .unwrap_or(0);
                    let prev_port = self.mach_port.swap(next_port, Ordering::AcqRel);
                    if prev_port != 0 && prev_port != next_port {
                        crate::handlers::deallocate_mach_port(prev_port);
                    }
                }
                let _ = self.out_tx.send(EngineMsg::Ready {
                    chromium_major: sys::CHROME_VERSION_MAJOR as u32,
                    pid: std::process::id(),
                    downloads: true,
                    policy: true,
                    prompts,
                    popups: true,
                    find: true,
                    context_menu: prompts,
                    partitions: true,
                    remote_proxy: true,
                    agent_tools: true,
                    preview: true,
                    permission_sync: true,
                    preview_credit: true,
                    frame_authority: true,
                    extensions: true,
                    cookies: true,
                    agent_files: true,
                    passkeys: true,
                    trace_isolation: true,
                    menu_extras: true,
                    tab_lifecycle: true,
                    tab_hibernation: true,
                    host_clipboard: true,
                    #[cfg(target_os = "linux")]
                    x11_clipboard: crate::linux_gpu::is_x11(),
                    #[cfg(not(target_os = "linux"))]
                    x11_clipboard: false,
                    daily_driver: true,
                    fingerprint_profiles: true,
                    host_file_dialogs: true,
                    profile_dir: Some(self.profile_dir.to_string_lossy().into_owned()),
                    temporary_profile: self.temporary_profile,
                    profile_fallback_reason: self.profile_fallback_reason.clone(),
                });
                for (&tab_id, t) in &self.tabs {
                    t.menu.cancel_all();
                    if prompts {
                        t.prompts.replay_pending(tab_id, &self.out_tx);
                    } else {
                        t.prompts.dismiss_user_prompts();
                        t.prompts.replay_agent_js_dialogs(tab_id, &self.out_tx);
                    }
                }
                for ext_id in &self.rejected_exts {
                    let _ = self.out_tx.send(EngineMsg::ExtensionIntegrityFailed {
                        ext_id: ext_id.clone(),
                    });
                }
                if self.extensions.as_ref().is_none_or(|e| e.filters_ready()) {
                    let _ = self.out_tx.send(EngineMsg::ExtensionFiltersReady);
                }
                if !self.tabs.is_empty() {
                    let list: Vec<TabSnapshot> = self
                        .tabs
                        .values()
                        .map(|t| t.snap.lock().unwrap().clone())
                        .collect();
                    let _ = self.out_tx.send(EngineMsg::TabList { tabs: list });
                    for t in self.tabs.values() {
                        #[cfg(windows)]
                        if let Some(ring) = &t.frames {
                            ring.lock().unwrap().forget_reads();
                        }
                        #[cfg(target_os = "linux")]
                        if let Some(ring) = &t.frames {
                            let _ = ring.lock().unwrap().step(crate::dmabuf_frames::Event::Released);
                        }
                        if !tab_lifecycle && t.render_mode.is_awake() {
                            t.host.invalidate(PaintElementType::default());
                        }
                    }
                }
            }
            HostMsg::OpenTab {
                tab_id,
                url,
                width_pt,
                height_pt,
                scale,
                focused,
                file_roots: _,
                context,
                preview,
                agent_driven,
                isolated,
                allow_extension_pages,
                is_popup,
                ext_open_request_id,
                fingerprint,
            } => {
                // Raw `file://` is banned unconditionally engine-wide; local workspace previews use
                // isolated `oc-preview://` grants instead of `file_roots`.
                self.open_tab(
                    tab_id,
                    &url,
                    width_pt,
                    height_pt,
                    scale,
                    focused,
                    Vec::new(),
                    context,
                    preview,
                    agent_driven,
                    isolated,
                    allow_extension_pages,
                    is_popup,
                    ext_open_request_id,
                    fingerprint,
                );
            }
            HostMsg::ClickExtension { ext_id } => self.cmd_click_extension(&ext_id),
            HostMsg::ListExtensions { request_id } => self.cmd_list_extensions(request_id),
            HostMsg::UninstallExtension { ext_id } => self.cmd_uninstall_extension(&ext_id),
            HostMsg::ReloadExtension { ext_id } => self.cmd_reload_extension(&ext_id),
            HostMsg::CancelExtensionOpenTab { request_id } => self.cmd_cancel_extension_open_tab(request_id),
            HostMsg::ExtensionMetrics { request_id } => self.cmd_extension_metrics(request_id),
            HostMsg::SetTabPolicy { tab_id, file_roots: _ } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.file_roots.lock().unwrap().clear();
                }
            }
            HostMsg::CloseTab { tab_id } => self.close_managed_tab(tab_id),
            HostMsg::FocusTab { tab_id } => self.handle_focus_tab(tab_id),
            HostMsg::SetVisibleTabs { tab_ids } => self.handle_set_visible_tabs(tab_ids),
            HostMsg::SetTabUnthrottled { tab_id, active } => self.handle_set_tab_unthrottled(tab_id, active),
            HostMsg::FreezeTab { tab_id, frozen } => self.handle_freeze_tab(tab_id, frozen),
            HostMsg::HibernateTab { tab_id } => self.handle_hibernate_tab(tab_id),
            HostMsg::Navigate { tab_id, url } => {
                self.sync_default_proxy_if_changed();
                if let Some((is_preview, is_popup, snap_url, is_agent, isolated, ext_allowed, roots)) =
                    self.tabs.get(&tab_id).map(|t| {
                        let snap_url = t.snap.lock().unwrap().url.clone();
                        let is_agent = t.prompts.agent_driven.load(Ordering::Relaxed);
                        let ext_allowed = crate::extensions::manifest::extension_id_from_url(&url)
                            .is_some_and(|id| t.allowed_ext_ids.lock().unwrap().iter().any(|a| a == id));
                        (
                            t.preview.is_some(),
                            t.is_popup,
                            snap_url,
                            is_agent,
                            t.isolated,
                            ext_allowed,
                            t.file_roots.lock().unwrap().clone(),
                        )
                    })
                {
                    if is_preview {
                        // A preview tab stays inside its isolated context; web navigations open in a normal context.
                        let _ = self.out_tx.send(EngineMsg::Refused {
                            tab_id,
                            reason: browser_policy::Refusal::Workspace.code().to_owned(),
                        });
                        return true;
                    }
                    // Popups stay strictly on their own `chrome-extension://<id>/` origin.
                    if is_popup {
                        let own = crate::extensions::manifest::extension_id_from_url(&snap_url);
                        let target = crate::extensions::manifest::extension_id_from_url(&url);
                        if own != target || target.is_none() {
                            let _ = self.out_tx.send(EngineMsg::Refused {
                                tab_id,
                                reason: browser_policy::Refusal::Blocked.code().to_owned(),
                            });
                            return true;
                        }
                    }
                    let ext_ok = !is_agent && !isolated && ext_allowed;
                    if !ext_ok && let Some(why) = browser_policy::frame_guard(&url, true, &roots) {
                        let _ = self.out_tx.send(EngineMsg::Refused {
                            tab_id,
                            reason: why.code().to_owned(),
                        });
                    } else if is_agent
                        && !isolated
                        && self.tabs.get(&tab_id).is_some_and(|t| t.preview.is_none())
                        && self.permissions.has_inherited_default_grant(&url)
                    {
                        let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused {
                            tab_id,
                            url: Some(url),
                        });
                    } else {
                        match self.contexts.gate_navigation(tab_id, &url) {
                            Ok(true) => {
                                self.ensure_tab_awake_for_interaction(tab_id);
                                self.reset_tab_interaction_state(tab_id);
                                if self.gate_remote_sign_in_nav(tab_id, &url) {
                                    self.mark_tab_waiting_sign_in(tab_id);
                                } else if let Some(t) = self.tabs.get(&tab_id) {
                                    let non_blank = !url.trim().eq_ignore_ascii_case("about:blank");
                                    if t.clipboard_gate.replace_held_first_load(&url) {
                                        t.deferred_initial.store(non_blank, Ordering::Release);
                                        let mut s = t.snap.lock().unwrap();
                                        s.url = url.clone();
                                        s.loading = non_blank;
                                        let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                                    } else if let Some(frame) = t.browser.main_frame() {
                                        t.deferred_initial.store(false, Ordering::Release);
                                        t.prompts.set_pending_top_url(Some(url.clone()));
                                        frame.load_url(Some(&CefString::from(url.as_str())));
                                    } else if non_blank && t.clipboard_gate.hold_until_root_armed(true, &url) {
                                        t.deferred_initial.store(true, Ordering::Release);
                                        let mut s = t.snap.lock().unwrap();
                                        s.url = url.clone();
                                        s.loading = true;
                                        let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                                    }
                                }
                            }
                            Ok(false) => {
                                self.cookies.cancel_tab_gate(tab_id);
                                if let Some(t) = self.tabs.get(&tab_id) {
                                    t.deferred_initial.store(
                                        !url.trim().eq_ignore_ascii_case("about:blank"),
                                        Ordering::Release,
                                    );
                                }
                            }
                            Err("browser.proxy.required") => {
                                // Transient proxy suspension: hold navigation & report refusal
                                // without destroying the user's open page.
                                let _ = self.out_tx.send(EngineMsg::Refused {
                                    tab_id,
                                    reason: "browser.proxy.required".to_owned(),
                                });
                            }
                            Err(reason) => self.close_and_refuse_tab(tab_id, reason),
                        }
                    }
                }
            }
            HostMsg::Back { tab_id } => {
                self.ensure_tab_awake_for_interaction(tab_id);
                self.reset_tab_interaction_state(tab_id);
                self.cancel_tab_sign_in_gate(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    if self.contexts.is_tab_ready(tab_id) {
                        if !self.refuse_history_nav_if_inherited(tab_id, t, -1) { t.browser.go_back(); }
                    } else if self.contexts.is_tab_suspended(tab_id) {
                        let _ = self.out_tx.send(EngineMsg::Refused { tab_id, reason: "browser.proxy.required".to_owned() });
                    }
                }
            }
            HostMsg::Forward { tab_id } => {
                self.ensure_tab_awake_for_interaction(tab_id);
                self.reset_tab_interaction_state(tab_id);
                self.cancel_tab_sign_in_gate(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    if self.contexts.is_tab_ready(tab_id) {
                        if !self.refuse_history_nav_if_inherited(tab_id, t, 1) { t.browser.go_forward(); }
                    } else if self.contexts.is_tab_suspended(tab_id) {
                        let _ = self.out_tx.send(EngineMsg::Refused { tab_id, reason: "browser.proxy.required".to_owned() });
                    }
                }
            }
            HostMsg::Reload { tab_id, ignore_cache } => {
                self.ensure_tab_awake_for_interaction(tab_id);
                self.reset_tab_interaction_state(tab_id);
                // A reload while waiting on the initial sign-in copy lets the held URL satisfy it (`navigation-turn.ts:51`).
                if self.cookies.is_tab_gated(tab_id) { return true; }
                if let Some(t) = self.tabs.get(&tab_id) {
                    if self.contexts.is_tab_ready(tab_id) {
                        let frame_url = t
                            .browser
                            .main_frame()
                            .map(|f| CefString::from(&f.url()).to_string())
                            .unwrap_or_default();
                        let held_first_load = t.clipboard_gate.take_held_first_load_for_reload();
                        let snap_url = t.snap.lock().unwrap().url.clone();
                        let frame_blank = frame_url.trim().is_empty()
                            || frame_url.eq_ignore_ascii_case("about:blank");
                        let recover_url = held_first_load.or_else(|| {
                            let snap_valid_web = !snap_url.trim().is_empty()
                                && !snap_url.eq_ignore_ascii_case("about:blank")
                                && (snap_url.starts_with("http://") || snap_url.starts_with("https://"));
                            snap_valid_web.then_some(snap_url)
                        });
                        if frame_blank && let Some(url) = recover_url {
                            t.deferred_initial.store(false, Ordering::Release);
                            if let Some(f) = t.browser.main_frame() {
                                t.prompts.set_pending_top_url(Some(url.clone()));
                                f.load_url(Some(&CefString::from(url.as_str())));
                            }
                        } else if ignore_cache {
                            t.browser.reload_ignore_cache();
                        } else {
                            t.browser.reload();
                        }
                        // Force a fresh Viz LocalSurfaceId + repaint (plain `was_resized()` +
                        // `invalidate()` is a no-op in `CefRenderWidgetHostViewOSR` at same rect).
                        lifecycle::force_cef_relayout_and_repaint(t);
                    } else if self.contexts.is_tab_suspended(tab_id) {
                        let _ = self.out_tx.send(EngineMsg::Refused { tab_id, reason: "browser.proxy.required".to_owned() });
                    }
                }
            }
            HostMsg::Stop { tab_id } => {
                self.cancel_tab_sign_in_gate(tab_id, true);
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.browser.stop_load();
                    t.prompts.clear_auth_on_nav(tab_id, &self.out_tx);
                }
            }
            HostMsg::SetZoom { tab_id, factor } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    let level = factor.max(0.25).ln() / 1.2f64.ln();
                    t.host.set_zoom_level(level);
                    let mut s = t.snap.lock().unwrap();
                    s.zoom = factor;
                    let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                }
            }
            // The pages' `prefers-color-scheme` follows the app's scheme, not the system's: the
            // context's Chrome colour scheme doesn't reach windowless pages, DevTools emulation does.
            HostMsg::SetColorScheme { dark } => {
                self.dark = Some(dark);
                for t in self.tabs.values() { self.send_color_scheme(&t.host, dark); }
            }
            HostMsg::SetFrameRate { fps } => self.set_frame_rate(fps),
            HostMsg::Emulate { tab_id, device, scale } => {
                if let Some(t) = self.tabs.get(&tab_id)
                    && self.contexts.is_tab_ready(tab_id)
                {
                    let applied = if device.is_some() && scale.is_finite() { scale.clamp(0.25, 4.0) } else { 1.0 };
                    t.emulation_scale.store(applied.to_bits(), Ordering::Release);
                    emulation::apply(
                        device.as_ref(),
                        scale,
                        t.fingerprint.as_ref(),
                        |method, params| self.send_internal_cdp(&t.host, method, params),
                    );
                }
            }
            HostMsg::Resize { tab_id, width_pt, height_pt, scale } => {
                self.handle_resize_tab(tab_id, width_pt, height_pt, scale);
            }
            HostMsg::MouseMove { tab_id, x, y, mods, leave } => {
                if let Some(t) = self.tabs.get_mut(&tab_id) {
                    if leave {
                        t.held_buttons = 0;
                    }
                    let ev = MouseEvent {
                        x: x.round() as i32,
                        y: y.round() as i32,
                        modifiers: cef_mods(mods) | t.held_buttons,
                    };
                    t.host.send_mouse_move_event(Some(&ev), i32::from(leave));
                }
            }
            HostMsg::MouseButton { tab_id, x, y, button, up, clicks, mods } => {
                self.handle_mouse_button_event(tab_id, x, y, button, up, clicks, mods);
            }
            HostMsg::Wheel { tab_id, x, y, dx, dy, mods } => {
                self.ensure_tab_awake_for_interaction(tab_id);
                if let Some(t) = self.tabs.get(&tab_id) {
                    let ev = MouseEvent {
                        x: x.round() as i32,
                        y: y.round() as i32,
                        modifiers: cef_mods(mods) | t.held_buttons,
                    };
                    let (dx, dy) = crate::handlers::wheel_delta(dx, dy);
                    t.host.send_mouse_wheel_event(Some(&ev), dx.round() as i32, dy.round() as i32);
                }
            }
            HostMsg::Key { tab_id, down, text, named, mods } => {
                if down {
                    self.focused_tab = Some(tab_id);
                    self.ensure_tab_awake_for_interaction(tab_id);
                    self.set_user_reclaimed(tab_id, true);
                }
                if let Some(t) = self.tabs.get(&tab_id) {
                    if down {
                        t.host.set_focus(1);
                        if named.as_deref() == Some("Escape") {
                            t.menu.cancel_all();
                        }
                        t.prompts.popup_credit.store(true, Ordering::Release);
                        t.prompts.menu_suppressed.store(false, Ordering::Release);
                    }
                    send_key(&t.host, down, text.as_deref(), named.as_deref(), cef_mods(mods));
                }
            }
            HostMsg::EditCmd { tab_id, cmd } => if let Some(t) = self.tabs.get(&tab_id) { crate::menu_extras::run_edit_cmd(t, &cmd); },
            HostMsg::CopySelection { tab_id, cut } => if let Some(t) = self.tabs.get(&tab_id) { crate::menu_extras::start_copy_selection(t, &self.next_cdp_id, cut); },
            HostMsg::PasteText { tab_id, text } => {
                if !text.is_empty() {
                    self.focused_tab = Some(tab_id);
                    self.ensure_tab_awake_for_interaction(tab_id);
                    self.set_user_reclaimed(tab_id, true);
                    if let Some(t) = self.tabs.get(&tab_id) {
                        t.host.set_focus(1);
                        t.prompts.popup_credit.store(true, Ordering::Release);
                        t.prompts.menu_suppressed.store(false, Ordering::Release);
                        crate::menu_extras::paste_host_text(t, &text);
                    }
                }
            }
            HostMsg::Ime { tab_id, commit, preedit, selection_start, selection_end } => {
                let is_active_input = commit.is_some()
                    || preedit.as_deref().is_some_and(|p| !p.is_empty());
                if is_active_input {
                    self.focused_tab = Some(tab_id);
                    self.ensure_tab_awake_for_interaction(tab_id);
                    self.set_user_reclaimed(tab_id, true);
                }
                if let Some(t) = self.tabs.get(&tab_id) {
                    if is_active_input {
                        t.host.set_focus(1);
                        t.prompts.popup_credit.store(true, Ordering::Release);
                        t.prompts.menu_suppressed.store(false, Ordering::Release);
                    }
                    if let Some(c) = commit {
                        crate::keys::send_ime_commit(&t.host, &c);
                    } else if let Some(p) = preedit {
                        let sel = match (selection_start, selection_end) {
                            (Some(s), Some(e)) => Some((s, e)),
                            (Some(s), None) => Some((s, s)),
                            _ => None,
                        };
                        crate::keys::send_ime_composition(&t.host, &p, sel);
                    }
                }
            }
            HostMsg::SetInspect { tab_id, enabled } => self.handle_set_inspect(tab_id, enabled),
            HostMsg::HighlightNode { tab_id, backend_node_id } => self.handle_highlight_node(tab_id, backend_node_id),
            HostMsg::CdpCall { tab_id, request_id, method, params, session_id } => {
                self.ensure_tab_unfrozen(tab_id);
                if method == "Page.handleJavaScriptDialog"
                    && self
                        .tabs
                        .get(&tab_id)
                        .is_some_and(|t| !t.prompts.can_agent_handle_js_dialog())
                {
                    let _ = self.out_tx.send(EngineMsg::CdpResponse {
                        tab_id,
                        request_id,
                        ok: false,
                        result: json!({ "message": "The user is answering a prompt over this page. Wait for them, or use another tab." }),
                    });
                    return true;
                }
                self.set_user_reclaimed(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    if is_readonly_cdp_inspection_method(&method) {
                        t.prompts.agent_readonly_inspection_command();
                    } else {
                        t.prompts.agent_command(method.starts_with("Input."));
                    }
                }
                if method == "Page.handleJavaScriptDialog"
                    && self.try_handle_raw_js_dialog(tab_id, request_id, &params)
                {
                    return true;
                }
                self.handle_cdp_call(tab_id, request_id, method, params, session_id);
            }
            HostMsg::SiteCookies { tab_id, request_id } => {
                self.ensure_tab_unfrozen(tab_id);
                if let Some(t) = self.tabs.get(&tab_id) {
                    let not_ready = (!self.contexts.is_tab_ready(tab_id)).then(|| self.contexts.not_ready_reason(tab_id));
                    crate::cdp_ledger::handle_site_cookies(tab_id, request_id, not_ready, t, &self.next_cdp_id, &self.out_tx);
                } else {
                    self.reply_tab_not_found(tab_id, request_id);
                }
            }
            HostMsg::ClearSite { tab_id, request_id } => {
                self.ensure_tab_unfrozen(tab_id);
                self.handle_clear_site(tab_id, request_id);
            }
            #[cfg(target_os = "linux")]
            HostMsg::FrameRead { tab_id, pool, frame_id } => {
                if let Some(ring) = self.tabs.get(&tab_id).and_then(|t| t.frames.as_ref()) {
                    self.run_frames(tab_id, ring.lock().unwrap().step(crate::dmabuf_frames::Event::Read { pool, frame_id }));
                }
            }
            #[cfg(target_os = "linux")]
            HostMsg::DmabufFailed { reason } => self.frames_failed(crate::dmabuf_frames::Failure::Share(format!("the app: {reason}"))),
            #[cfg(not(target_os = "linux"))]
            HostMsg::FrameRead { .. } | HostMsg::DmabufFailed { .. } => {}
            HostMsg::AnswerDialog { tab_id, id, accept, text } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.answer_dialog(id, accept, &text);
                }
            }
            HostMsg::AnswerPermission { tab_id, id, allow, dismiss, persist } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    let ctx_scope = crate::permissions::context_scope_id(&t.context, tab_id);
                    let ctx = t.host.request_context().or_else(|| {
                        t.context
                            .is_default()
                            .then(cef::request_context_get_global_context)
                            .flatten()
                    });
                    t.prompts.answer_permission(
                        tab_id,
                        id,
                        allow,
                        dismiss,
                        persist,
                        ctx_scope.as_deref(),
                        ctx.as_ref(),
                        &self.permissions,
                    );
                    for raw in t.prompts.take_gate_answers() {
                        t.host.send_dev_tools_message(Some(raw.as_bytes()));
                    }
                    if allow && ctx_scope.is_none() {
                        self.flush_bfcache_for_default_tabs();
                    }
                }
            }
            HostMsg::ResetPermission { origin, kind } => {
                self.permissions.reset_profile_permission(&origin, kind);
                // No unused media-gate Allow outlives a change to the site's permissions.
                self.tabs.values().for_each(|t| t.prompts.clear_media_gate_allows());
            }
            HostMsg::SyncSitePermissions { entries } => {
                self.permissions.sync_profile_permissions(&entries);
                self.tabs.values().for_each(|t| t.prompts.clear_media_gate_allows());
                if entries.iter().any(|e| e.allow) {
                    self.flush_bfcache_for_default_tabs();
                }
            }
            HostMsg::AnswerAuth { tab_id, id, username, password } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.answer_auth(id, username.as_deref(), password.as_deref());
                }
            }
            HostMsg::AnswerDownloadSave { tab_id, id, path } => {
                let ready = self.tabs.contains_key(&tab_id) && self.contexts.is_tab_ready(tab_id);
                // A tab whose first navigation became this download has nothing to show once the
                // download has its place or was cancelled (official `chromium.ts:1076-1083`); the app
                // closes it if a page opened it (`closesUnshown`, `window-open.ts`).
                if self.downloads.answer_save(tab_id, id, path.as_deref(), ready, &self.out_tx)
                    && let Some(t) = self.tabs.get(&tab_id)
                    && !t.is_popup
                    && t.snap.lock().unwrap().document == 0
                    && t.browser.can_go_back() == 0 && !t.prompts.agent_owns_dialogs()
                {
                    let _ = self.out_tx.send(EngineMsg::DownloadOnlyTab { tab_id });
                }
            }
            HostMsg::AnswerFileDialog { tab_id, id, paths } => {
                if let Some(t) = self.tabs.get_mut(&tab_id) {
                    t.held_buttons = 0;
                    t.prompts.answer_file_dialog(id, paths.as_deref());
                }
            }
            HostMsg::StartDownload { tab_id, url, filename, auto_open, agent_download } => {
                if let Some(t) = self.tabs.get(&tab_id)
                    && self.contexts.is_tab_ready(tab_id)
                {
                    let block_downloads = t.is_popup
                        || t.preview.is_some()
                        || matches!(
                            t.context,
                            crate::wire::ContextKind::Preview { .. }
                                | crate::wire::ContextKind::Artifact { .. }
                        );
                    let trimmed = url.trim();
                    if !block_downloads
                        && browser_policy::download_url_allowed(trimmed)
                        && !browser_policy::extension_origin(trimmed)
                    {
                        let default_name = if agent_download { "download" } else { "video.mp4" };
                        let clean_hint = filename
                            .as_deref()
                            .map(browser_policy::sanitize_download_name)
                            .filter(|n| !n.is_empty() && n != "file");
                        let fallback_name = clean_hint
                            .clone()
                            .unwrap_or_else(|| default_name.to_owned());
                        let effective_auto_open = !agent_download && auto_open;
                        self.downloads.mark_pending_video_download(
                            tab_id,
                            t.download_gen,
                            Some(trimmed),
                            if agent_download {
                                clean_hint
                            } else {
                                Some(fallback_name.clone())
                            },
                            effective_auto_open,
                            agent_download,
                        );
                        let lower = trimmed.to_ascii_lowercase();
                        if lower.starts_with("blob:") || lower.starts_with("data:") {
                            let cdp = t.media_gate.trigger_blob_download_msg(trimmed, &fallback_name);
                            let _ = t.host.send_dev_tools_message(Some(cdp.as_bytes()));
                        } else {
                            let page_url = t
                                .browser
                                .main_frame()
                                .map(|f| CefString::from(&f.url()).to_string())
                                .filter(|u| !u.trim().is_empty())
                                .unwrap_or_else(|| t.snap.lock().unwrap().url.clone());
                            if !page_url.trim().is_empty() {
                                self.downloads.mark_pending_download_referer(tab_id, trimmed, &page_url);
                            }
                            t.host.start_download(Some(&CefString::from(trimmed)));
                        }
                    }
                }
            }
            HostMsg::SetAgentDriven { tab_id, agent_driven } => {
                let prev_runtime_sessions: Vec<Option<String>> = if !agent_driven {
                    self.tabs
                        .get(&tab_id)
                        .map(|t| {
                            let l = t.cdp_ledger.lock().unwrap();
                            std::iter::once(None)
                                .chain(l.web_session_ids().into_iter().map(Some))
                                .filter(|s| l.is_runtime_enabled(s.as_deref()))
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                self.handle_set_agent_driven(tab_id, agent_driven);
                if !agent_driven
                    && let Some(t) = self.tabs.get(&tab_id)
                {
                    // If human takeover disabled an active Runtime domain, re-install per-tab gate
                    // bindings (`V8RuntimeAgentImpl::disable` drops globalBindings).
                    for sid in &prev_runtime_sessions {
                        if !t.cdp_ledger.lock().unwrap().is_runtime_enabled(sid.as_deref()) {
                            for binding in [
                                Some(t.passkeys.binding_msg(sid.as_deref())),
                                Some(t.media_gate.binding_msg(sid.as_deref())),
                                Some(t.notification_gate.binding_msg(sid.as_deref())),
                                t.clipboard_gate.binding_msg(sid.as_deref()),
                            ]
                            .into_iter()
                            .flatten()
                            {
                                t.host.send_dev_tools_message(Some(binding.as_bytes()));
                            }
                        }
                    }
                    let prompts_enabled = self.prompt_shared.enabled.load(Ordering::Relaxed);
                    t.prompts.promote_agent_dialogs_to_user(tab_id, prompts_enabled, &self.out_tx);
                }
            }
            HostMsg::TypedCdpCall { tab_id, request_id, method, params, session_id, frame_id } => {
                self.ensure_tab_unfrozen(tab_id);
                if method == "Page.handleJavaScriptDialog"
                    && self
                        .tabs
                        .get(&tab_id)
                        .is_some_and(|t| !t.prompts.can_agent_handle_js_dialog())
                {
                    let _ = self.out_tx.send(EngineMsg::CdpResponse {
                        tab_id,
                        request_id,
                        ok: false,
                        result: json!({ "message": "The user is answering a prompt over this page. Wait for them, or use another tab." }),
                    });
                    return true;
                }
                self.set_user_reclaimed(tab_id, false);
                if let Some(t) = self.tabs.get(&tab_id) {
                    if is_readonly_cdp_inspection_method(&method) {
                        t.prompts.agent_readonly_inspection_command();
                    } else {
                        t.prompts.agent_command(method.starts_with("Input."));
                    }
                    let not_ready = (!self.contexts.is_tab_ready(tab_id)).then(|| self.contexts.not_ready_reason(tab_id));
                    crate::cdp_ledger::handle_typed_cdp_call(
                        tab_id, request_id, not_ready, t, &self.prompt_shared, &self.permissions, &self.next_cdp_id,
                        &self.out_tx, self.extensions.is_some(), method, params, session_id, frame_id,
                    );
                } else {
                    self.reply_tab_not_found(tab_id, request_id);
                }
            }
            HostMsg::UploadFiles { tab_id, request_id, backend_node_id, files, session_id, frame_id } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_command(false);
                    let not_ready = (!self.contexts.is_tab_ready(tab_id)).then(|| self.contexts.not_ready_reason(tab_id));
                    crate::agent::handle_upload_files(t, &self.permissions, &self.profile_dir, tab_id, request_id, not_ready, backend_node_id, &files, session_id, frame_id, &self.next_cdp_id, &self.out_tx);
                } else {
                    self.reply_tab_not_found(tab_id, request_id);
                }
            }
            HostMsg::DropFiles { tab_id, request_id, x, y, files } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.prompts.agent_input();
                    let not_ready = (!self.contexts.is_tab_ready(tab_id))
                        .then(|| self.contexts.not_ready_reason(tab_id))
                        .or_else(|| self.whole_tab_granted(t));
                    crate::agent::handle_drop_files(t, &self.permissions, &self.profile_dir, tab_id, request_id, not_ready, x, y, &files, &self.next_cdp_id, &self.out_tx);
                } else {
                    self.reply_tab_not_found(tab_id, request_id);
                }
            }
            HostMsg::ClearSiteCache { tab_id, request_id } => {
                self.ensure_tab_unfrozen(tab_id);
                if let Some(t) = self.tabs.get(&tab_id) {
                    if !self.contexts.is_tab_ready(tab_id) {
                        let reason = self.contexts.not_ready_reason(tab_id);
                        let _ = self.out_tx.send(EngineMsg::CdpResponse {
                            tab_id,
                            request_id,
                            ok: false,
                            result: json!({ "message": reason }),
                        });
                        return true;
                    }
                    let url = t.snap.lock().unwrap().url.clone();
                    if let Some(origin) = browser_policy::destination_origin(&url) {
                        self.send_internal_cdp(
                            &t.host,
                            "Storage.clearDataForOrigin",
                            json!({
                                "origin": origin,
                                "storageTypes": "cache_storage,service_workers,shader_cache",
                            }),
                        );
                        self.send_internal_cdp(&t.host, "Network.clearBrowserCache", json!({}));
                        t.browser.reload_ignore_cache();
                    }
                    let _ = self.out_tx.send(EngineMsg::CdpResponse {
                        tab_id,
                        request_id,
                        ok: true,
                        result: json!({ "cleared": true }),
                    });
                } else {
                    self.reply_tab_not_found(tab_id, request_id);
                }
            }
            HostMsg::Find { tab_id, query, forward, match_case, find_next, user_initiated } => {
                self.handle_find(tab_id, &query, forward, match_case, find_next, user_initiated);
            }
            HostMsg::StopFind { tab_id, clear_selection } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    t.host.stop_finding(i32::from(clear_selection));
                }
            }
            HostMsg::ContextMenuAction { tab_id, id, action } => {
                if let Some(t) = self.tabs.get(&tab_id) {
                    if !self.contexts.is_tab_ready(tab_id) {
                        t.menu.cancel_all();
                        return true;
                    }
                    let roots = t.file_roots.lock().unwrap().clone();
                    let block_downloads = t.preview.is_some()
                        || matches!(
                            t.context,
                            crate::wire::ContextKind::Preview { .. }
                                | crate::wire::ContextKind::Artifact { .. }
                        );
                    let follow_up = t.menu.execute(tab_id, t.download_gen, id, action, &t.browser, &t.host, &roots, block_downloads, &self.downloads);
                    match follow_up {
                        Some(crate::menu::MenuFollowUp::Extension { ext_id, item_id, target }) => {
                            if !t.isolated
                                && !t.is_popup
                                && t.preview.is_none()
                                && let Some(ext) = self.extensions.as_mut()
                            {
                                let effects = ext.on_context_menu_clicked(tab_id, &ext_id, &item_id, &target);
                                self.run_ext_effects(effects);
                            }
                        }
                        Some(crate::menu::MenuFollowUp::CopyImage { url, frame_id }) => {
                            crate::menu_extras::start_copy_image(t, &self.next_cdp_id, &url, frame_id);
                        }
                        Some(crate::menu::MenuFollowUp::CopyText { text }) => {
                            let _ = self.out_tx.send(EngineMsg::CopiedText { tab_id, text });
                        }
                        Some(crate::menu::MenuFollowUp::CopySelection { cut }) => {
                            crate::menu_extras::start_copy_selection(t, &self.next_cdp_id, cut);
                        }
                        None => {}
                    }
                }
            }
            HostMsg::SetPartitionProxy { server_id, proxy } => {
                let sid = server_id.trim();
                match self.contexts.set_partition_proxy(sid, proxy) {
                    Ok(crate::context::ProxyUpdate::Applied { config, activate_ready }) => {
                        for t in self.tabs.values_mut() {
                            if let crate::wire::ContextKind::RemoteServer { server_id: id, proxy: cur } = &mut t.context
                                && id.trim() == sid
                            {
                                *cur = Some(config.clone());
                                *t.prompts.proxy.lock().unwrap() = Some(config.clone());
                            }
                        }
                        if let Some(ready) = activate_ready {
                            ready.store(true, Ordering::Release);
                        }
                    }
                    Ok(crate::context::ProxyUpdate::Suspended(tabs)) => {
                        // Transient proxy loss: keep live tabs & unsaved state intact while blocking
                        // every request/CDP/menu/navigation fail-closed until a new proxy arrives.
                        for tid in tabs {
                            self.cookies.cancel_tab_gate(tid);
                            self.downloads.cancel_pending_saves_for_tab(tid);
                            if let Some(t) = self.tabs.get_mut(&tid) {
                                if let crate::wire::ContextKind::RemoteServer { proxy: cur, .. } = &mut t.context {
                                    *cur = None;
                                }
                                *t.prompts.proxy.lock().unwrap() = None;
                                t.deferred_initial.store(false, Ordering::Release);
                                let mut s = t.snap.lock().unwrap();
                                if s.loading {
                                    s.loading = false;
                                    let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                                }
                            }
                            let _ = self.out_tx.send(EngineMsg::Refused {
                                tab_id: tid,
                                reason: "browser.proxy.required".to_owned(),
                            });
                        }
                    }
                    Err(fatal) => {
                        for tid in fatal.close_tabs {
                            self.close_and_refuse_tab(tid, fatal.reason);
                        }
                    }
                }
            }
            HostMsg::SetProfileProxy { profile_id, proxy } => {
                let pid = profile_id.trim();
                match self.contexts.set_profile_proxy(pid, proxy) {
                    Ok(crate::context::ProxyUpdate::Applied { config, activate_ready }) => {
                        for t in self.tabs.values_mut() {
                            if let crate::wire::ContextKind::FingerprintProfile { profile_id: id, proxy: cur, .. } = &mut t.context
                                && id.trim() == pid
                            {
                                *cur = Some(config.clone());
                                *t.prompts.proxy.lock().unwrap() = Some(config.clone());
                            }
                        }
                        if let Some(ready) = activate_ready {
                            ready.store(true, Ordering::Release);
                        }
                    }
                    Ok(crate::context::ProxyUpdate::Suspended(tabs)) => {
                        // Fail-closed proxy bridge loss: keep live profile tabs intact while blocking
                        // every request/CDP/menu/navigation until a fresh proxy bridge attaches.
                        for tid in tabs {
                            self.downloads.cancel_pending_saves_for_tab(tid);
                            if let Some(t) = self.tabs.get_mut(&tid) {
                                if let crate::wire::ContextKind::FingerprintProfile { proxy: cur, .. } = &mut t.context {
                                    *cur = None;
                                }
                                *t.prompts.proxy.lock().unwrap() = None;
                                t.deferred_initial.store(false, Ordering::Release);
                                let mut s = t.snap.lock().unwrap();
                                if s.loading {
                                    s.loading = false;
                                    let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                                }
                            }
                            let _ = self.out_tx.send(EngineMsg::Refused {
                                tab_id: tid,
                                reason: "browser.proxy.required".to_owned(),
                            });
                        }
                    }
                    Err(fatal) => {
                        for tid in fatal.close_tabs {
                            self.close_and_refuse_tab(tid, fatal.reason);
                        }
                    }
                }
            }
            HostMsg::UpdateTabFingerprint { tab_id, mut fingerprint } => {
                fingerprint.sync_chromium_major(sys::CHROME_VERSION_MAJOR as u32);
                if let Some(t) = self.tabs.get_mut(&tab_id) {
                    t.fingerprint = Some(fingerprint.clone());
                    *t.fingerprint_screen.lock().unwrap() = Some(fingerprint.screen.clone());
                    t.host.notify_screen_info_changed();
                    t.host.was_resized();
                    Self::apply_tab_fingerprint_cdp(&self.next_cdp_id, &t.host, &fingerprint);
                    if let Some(frame) = t.browser.main_frame()
                        && let Ok(fp_json) = serde_json::to_string(&fingerprint)
                    {
                        crate::tab_client::send_update_fingerprint(&frame, &fp_json);
                    }
                }
            }
            HostMsg::DropContext { context } => {
                let live_tabs = self.contexts.tabs_for_context(&context);
                for tid in live_tabs {
                    self.close_managed_tab(tid);
                }
                if let crate::wire::ContextKind::RemoteServer { server_id, .. } = &context {
                    self.cookies.on_partition_dropped(server_id);
                }
                self.contexts.drop_context(&context);
            }
            msg @ (HostMsg::ProfileCookiesList { .. }
            | HostMsg::ProfileCookiesSet { .. }
            | HostMsg::ProfileCookieDelete { .. }
            | HostMsg::ProfileProbeCookies { .. }
            | HostMsg::ClearProfileData { .. }
            | HostMsg::SetShareSignIns { .. }
            | HostMsg::SyncRemoteCookies { .. }) => self.handle_profile_cookies(msg),
            HostMsg::PreviewResponseHead { req_id, ok, status, mime, content_length, content_range } => {
                self.previews.deliver_head(req_id, ok, status, &mime, content_length, content_range);
            }
            HostMsg::PreviewResponseChunk { req_id, data_b64 } => {
                self.previews.deliver_chunk(req_id, &data_b64);
            }
            HostMsg::PreviewResponseEnd { req_id, ok } => {
                self.previews.deliver_end(req_id, ok);
            }
            HostMsg::ExtensionNotificationEvent { ext_id, notif_id, clicked, by_user } => self.notification_event(&ext_id, &notif_id, clicked, by_user),
            HostMsg::SetNotificationsEnabled { enabled } => {
                if let Some(ext) = &mut self.extensions {
                    ext.set_notifications_enabled(enabled);
                }
            }
            HostMsg::AnswerPasskey { tab_id, request_id, ok, credential_json, error_name, error_message } => {
                if let Some(t) = self.tabs.get(&tab_id)
                    && let Some(raw) = t.passkeys.answer_host_request(
                        request_id,
                        ok,
                        credential_json.as_deref(),
                        error_name.as_deref(),
                        error_message.as_deref(),
                    )
                {
                    t.host.send_dev_tools_message(Some(raw.as_bytes()));
                }
            }
            HostMsg::Ping { request_id } => {
                let awake_tabs = self.tabs.values().filter(|t| t.render_mode.is_awake()).count();
                let _ = self.out_tx.send(EngineMsg::Pong {
                    request_id,
                    awake_tabs,
                    total_tabs: self.tabs.len(),
                });
            }
            HostMsg::Shutdown => {
                self.close_tabs_for_shutdown();
                return false;
            }
        }
        true
    }

    fn close_tabs_for_shutdown(&mut self) {
        self.permissions.shutdown();
        let drained: Vec<_> = self.tabs.drain().collect();
        for (tab_id, t) in drained {
            self.fail_pending_tab_rpcs(tab_id, &t, "Browser engine shutting down.");
            self.release_preview(tab_id, t.preview.as_ref());
            t.menu.cancel_all();
            t.prompts.dismiss_all();
            t.download_alive.store(false, Ordering::Release);
            t.host.close_browser(1);
        }
        self.downloads.close_all();
        self.previews.cancel_all_proxies();
    }

    /// Runs on every clean engine exit (`HostMsg::Shutdown`, `EMPTY_GRACE`, `RECONNECT_GRACE`):
    /// closes any remaining tabs, flushes all persistent `CefCookieManager` stores (global +
    /// fingerprint profiles) synchronously to SQLite before releasing contexts and `cef::shutdown`.
    pub fn flush_and_shutdown(&mut self) {
        self.close_tabs_for_shutdown();
        self.cookies.flush_all_persistent_stores_blocking(
            &self.contexts,
            std::time::Duration::from_millis(1500),
        );
        self.contexts.release_all();
        for _ in 0..5 {
            cef::do_message_loop_work();
            #[cfg(target_os = "macos")]
            crate::mac_app::pump_run_loop(0.0);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub(super) fn reply_tab_not_found(&self, tab_id: u64, request_id: u64) {
        let _ = self.out_tx.send(EngineMsg::CdpResponse {
            tab_id,
            request_id,
            ok: false,
            result: json!({
                "error": "tab_not_found",
                "message": format!("Browser tab {tab_id} not found (closed or hibernated)."),
            }),
        });
    }

    pub(super) fn fail_pending_tab_rpcs(&self, tab_id: u64, tab: &ManagedTab, reason: &str) {
        tab.input_guard.lock().unwrap().reset_all(tab_id, &self.out_tx, reason);
        let drained: Vec<_> = tab.cdp_id_map.lock().unwrap().drain().collect();
        for (_, pending) in drained {
            let req_id = match pending {
                CdpPending::Raw { request_id, .. }
                | CdpPending::CookieCount(request_id)
                | CdpPending::ClearSite { request_id, .. } => Some(request_id),
                _ => None,
            };
            if let Some(request_id) = req_id {
                let _ = self.out_tx.send(EngineMsg::CdpResponse {
                    tab_id,
                    request_id,
                    ok: false,
                    result: json!({
                        "error": "tab_closed",
                        "message": reason,
                    }),
                });
            }
        }
    }

    fn release_preview(&self, tab_id: u64, grant: Option<&Arc<PreviewGrant>>) {
        if let Some(g) = grant {
            g.revoke();
        }
        self.previews.cancel_tab_proxies(tab_id);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_tab(
        &mut self,
        tab_id: u64,
        url: &str,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        focused: bool,
        file_roots: Vec<String>,
        context: crate::wire::ContextKind,
        preview_spec: Option<PreviewSpec>,
        agent_driven: bool,
        isolated_flag: bool,
        allow_extension_pages: bool,
        is_popup: bool,
        ext_open_request_id: Option<u64>,
        mut fingerprint: Option<browser_policy::FingerprintProfileSpec>,
    ) {
        self.sync_default_proxy_if_changed();
        if let Some(fp) = fingerprint.as_mut() {
            fp.sync_chromium_major(sys::CHROME_VERSION_MAJOR as u32);
        }
        // Cleanly release any prior browser/grant/context on duplicate `tab_id` before opening.
        if let Some(prev) = self.tabs.remove(&tab_id) {
            prev.awake.store(false, Ordering::Release);
            self.fail_pending_tab_rpcs(tab_id, &prev, "Browser tab was reopened in a fresh renderer.");
            self.permissions.on_tab_closed(tab_id);
            self.release_preview(tab_id, prev.preview.as_ref());
            prev.menu.cancel_all();
            prev.prompts.dismiss_all();
            prev.download_alive.store(false, Ordering::Release);
            prev.host.close_browser(1);
            self.downloads.close_tab(tab_id, prev.download_gen);
            for old_gen in prev.prior_download_gens {
                self.downloads.close_tab(tab_id, old_gen);
            }
            self.release_tab_context(tab_id);
            if !prev.isolated && !prev.is_popup
                && let Some(ext) = &mut self.extensions
            {
                ext.on_tab_closed(tab_id);
            }
        }
        // Normalize legacy `isolated: true` into a dedicated per-tab `ContextKind::Private`.
        let mut effective_context = if isolated_flag && context.is_default() && preview_spec.is_none() {
            crate::wire::ContextKind::Private
        } else {
            context
        };
        let mut preview_grant: Option<Arc<PreviewGrant>> = None;
        let mut refused_reason: Option<String> = None;
        let (mut refused_inherited_url, mut first_load_url): (Option<String>, Option<String>) = (None, None);
        let mut req_ctx: Option<RequestContext>;
        let context_ready;
        let deferred_initial;
        let tab_generation;
        let mut proxy_cfg = None;
        let mut is_allowed_ext_url: Option<String> = None;
        let mut allowed_ext_list: Vec<String> = Vec::new();
        let (initial_url, display_url, isolated, allow_extension_pages, is_popup) = if let Some(spec) = preview_spec.clone() {
            let (grant, internal, display) = match self.previews.create_grant(tab_id, spec, self.home.as_deref()) {
                Ok(v) => v,
                Err(code) => {
                    // Fail closed immediately — never fall through to `Default` context!
                    let _ = self.out_tx.send(EngineMsg::Refused {
                        tab_id,
                        reason: code.to_owned(),
                    });
                    return;
                }
            };
            let ctx_kind = grant.context_kind();
            let hooks = crate::preview::context::preview_context_hooks(
                grant.clone(),
                self.previews.clone(),
                self.out_tx.clone(),
            );
            let resolved_ctx = match self.contexts.resolve_with_hooks(&ctx_kind, tab_id, &internal, hooks) {
                Ok(r) => r,
                Err(fatal) => {
                    self.release_preview(tab_id, Some(&grant));
                    for tid in fatal.close_tabs {
                        self.close_and_refuse_tab(tid, fatal.reason);
                    }
                    let _ = self.out_tx.send(EngineMsg::Refused {
                        tab_id,
                        reason: fatal.reason.to_owned(),
                    });
                    return;
                }
            };
            effective_context = ctx_kind;
            preview_grant = Some(grant);
            req_ctx = resolved_ctx.request_context;
            context_ready = resolved_ctx.ready;
            deferred_initial = resolved_ctx.deferred_initial;
            tab_generation = resolved_ctx.generation;
            let init = if resolved_ctx.defer_initial_load {
                "about:blank".to_owned()
            } else {
                internal
            };
            (init, display, true, false, false)
        } else {
            let isolated = effective_context.is_isolated();
            let allow_ext = allow_extension_pages && !isolated && !agent_driven;
            let is_popup_valid = is_popup && allow_ext;
            let loaded_ext_list: Vec<String> = if allow_ext {
                self.extensions
                    .as_ref()
                    .map(|e| e.list_actions().into_iter().map(|a| a.ext_id).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let matched_ext = crate::extensions::manifest::extension_id_from_url(url)
                .filter(|id| loaded_ext_list.iter().any(|allowed| allowed == id))
                .map(str::to_owned);
            if is_popup && (!is_popup_valid || matched_ext.is_none()) {
                let _ = self.out_tx.send(EngineMsg::Refused {
                    tab_id,
                    reason: browser_policy::Refusal::Blocked.code().to_owned(),
                });
                return;
            }
            // Only tabs opened directly on an extension URL may navigate main frames inside that
            // extension's origin; regular web tabs keep `allowed_ext_list` empty.
            allowed_ext_list = matched_ext.clone().into_iter().collect();
            is_allowed_ext_url = matched_ext;
            let target_url = if is_allowed_ext_url.is_some() {
                url
            } else if let Some(why) = browser_policy::frame_guard(url, true, &file_roots) {
                refused_reason = Some(why.code().to_owned());
                "about:blank"
            } else if agent_driven
                && !isolated
                && self.permissions.has_inherited_default_grant(url)
            {
                refused_inherited_url = Some(url.to_owned());
                "about:blank"
            } else {
                url
            };
            let resolved_ctx = match self.contexts.resolve(&effective_context, tab_id, target_url) {
                Ok(r) => r,
                Err(fatal) => {
                    for tid in fatal.close_tabs {
                        self.close_and_refuse_tab(tid, fatal.reason);
                    }
                    let _ = self.out_tx.send(EngineMsg::Refused {
                        tab_id,
                        reason: fatal.reason.to_owned(),
                    });
                    return;
                }
            };
            if let Some((updated_key, applied, activate_ready)) = resolved_ctx.proxy_updated {
                for t in self.tabs.values_mut() {
                    match (&updated_key, &mut t.context) {
                        (
                            crate::context::ContextKey::RemoteServer(sid),
                            crate::wire::ContextKind::RemoteServer { server_id: id, proxy: cur },
                        ) if id.trim() == sid => {
                            *cur = Some(applied.clone());
                            *t.prompts.proxy.lock().unwrap() = Some(applied.clone());
                        }
                        (
                            crate::context::ContextKey::FingerprintProfile(pid),
                            crate::wire::ContextKind::FingerprintProfile { profile_id: id, proxy: cur, .. },
                        ) if id.trim() == pid => {
                            *cur = Some(applied.clone());
                            *t.prompts.proxy.lock().unwrap() = Some(applied.clone());
                        }
                        _ => {}
                    }
                }
                if let Some(ready) = activate_ready {
                    ready.store(true, Ordering::Release);
                }
            }
            proxy_cfg = resolved_ctx.proxy;
            req_ctx = resolved_ctx.request_context;
            context_ready = resolved_ctx.ready;
            deferred_initial = resolved_ctx.deferred_initial;
            tab_generation = resolved_ctx.generation;
            self.seed_remote_partition(&effective_context);
            let sign_in_defers = !resolved_ctx.defer_initial_load
                && self.gate_remote_open(&effective_context, tab_id, tab_generation, target_url);
            if sign_in_defers {
                deferred_initial.store(true, Ordering::Release);
            }
            let (init, display) = crate::clipboard_gate::first_load_urls(agent_driven, resolved_ctx.defer_initial_load || sign_in_defers, is_allowed_ext_url.is_some(), target_url, &mut first_load_url);
            if first_load_url.is_some() {
                deferred_initial.store(true, Ordering::Release);
            }
            (init, display, isolated, allow_ext, is_popup_valid)
        };
        let is_preview = preview_grant.is_some();
        let effective_fp = (!is_preview && !is_popup).then_some(fingerprint).flatten();
        let file_roots = Arc::new(Mutex::new(if is_preview { Vec::new() } else { file_roots }));
        let allowed_ext_ids = Arc::new(Mutex::new(allowed_ext_list));
        let view_state = Arc::new(Mutex::new(ViewRectState {
            width_pt: width_pt.max(1.0),
            height_pt: height_pt.max(1.0),
            scale: scale.max(1.0),
        }));
        let fingerprint_screen = Arc::new(Mutex::new(
            effective_fp.as_ref().map(|fp| fp.screen.clone()),
        ));
        let snap = Arc::new(Mutex::new(TabSnapshot {
            tab_id,
            url: display_url,
            title: "New tab".into(),
            loading: refused_reason.is_none(),
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            cursor: CursorKind::Default,
            load_error: None,
            favicon: None,
            context: effective_context.redacted(),
            preview: preview_grant.as_ref().map(|g| g.kind.tag()),
            agent_driven,
            document: 0,
            audible: false,
        }));
        #[cfg(windows)]
        let frames: FrameRing = self
            .gpu
            .clone()
            .map(|gpu| Arc::new(Mutex::new(crate::d3d_frames::TabFrames::new(gpu, tab_id))));
        #[cfg(target_os = "linux")]
        let frames: FrameRing = self.transport.frames().map(|f| Arc::new(Mutex::new(f)));
        #[cfg(target_os = "macos")]
        let frames: FrameRing = ();
        #[cfg(any(windows, target_os = "linux"))]
        let shared_texture = frames.is_some();
        #[cfg(target_os = "macos")]
        let shared_texture = self.mach_port.load(Ordering::Acquire) != 0;
        let awake = Arc::new(AtomicBool::new(true));
        let dropped_frame = Arc::new(AtomicBool::new(false));
        let last_painted_px = Arc::new(AtomicU64::new(0));
        let render = TabRenderHandler::new(
            tab_id,
            view_state.clone(),
            fingerprint_screen.clone(),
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
        prompts.open_as(agent_driven, preview_grant.is_some());
        *prompts.proxy.lock().unwrap() = proxy_cfg;
        let favicon = Arc::new(crate::favicon::TabFavicon::default());
        let diagnostics = Arc::new(crate::diagnostics::TabDiagnostics::default());
        let menu_state = Arc::new(crate::menu::TabMenuState::default());
        let scope_id = crate::permissions::context_scope_id(&effective_context, tab_id);
        if scope_id.is_some()
            && let Some(ctx) = req_ctx.as_ref()
        {
            crate::permissions::block_device_permission_guards_for_origin(ctx, &initial_url);
        }
        let media_gate = Arc::new(crate::media_gate::TabMediaGate::new());
        let display = TabDisplayHandler::new(
            tab_id,
            preview_grant.clone(),
            snap.clone(),
            prompts.clone(),
            media_gate.clone(),
            self.permissions.clone(),
            scope_id.clone(),
            favicon,
            deferred_initial.clone(),
            self.out_tx.clone(),
            self.events.clone(),
        );
        let load = TabLoadHandler::new(
            tab_id,
            file_roots.clone(),
            preview_grant.clone(),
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
        let emulation_scale = Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
        let request = TabRequestHandler::new(
            tab_id,
            file_roots.clone(),
            TabExtPolicy {
                allowed_ext_ids: allowed_ext_ids.clone(),
                popup_ext_id: is_popup.then(|| is_allowed_ext_url.clone()).flatten(),
                isolated,
            },
            preview_grant.clone(),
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
            scope_id,
            diagnostics,
            self.custom_ca.clone(),
            self.out_tx.clone(),
            self.events.clone(),
        );
        let download_gen = self.downloads.alloc_tab_gen();
        let download_alive = Arc::new(AtomicBool::new(true));
        let block_downloads = is_popup
            || is_preview
            || matches!(
                effective_context,
                crate::wire::ContextKind::Preview { .. } | crate::wire::ContextKind::Artifact { .. }
            );
        let download = crate::downloads::TabDownloadHandler::new(
            tab_id,
            download_gen,
            download_alive.clone(),
            block_downloads,
            effective_context.is_isolated(),
            context_ready.clone(),
            prompts.clone(),
            self.downloads.clone(),
            self.out_tx.clone(),
        );
        let allow_adopted_popups = !is_preview
            && !is_popup
            && matches!(
                effective_context,
                crate::wire::ContextKind::Default
                    | crate::wire::ContextKind::FingerprintProfile { .. }
            );
        let life_span = crate::prompts::TabLifeSpanHandler::new(
            tab_id,
            is_preview,
            self.daily_driver.clone(),
            context_ready.clone(),
            prompts.clone(),
            self.out_tx.clone(),
            self.events.clone(),
            None,
            allow_adopted_popups.then(|| self.popup_factory.clone()),
            allow_adopted_popups.then(|| view_state.clone()),
        );
        let jsdialog = crate::prompts::TabDialogHandler::new(
            tab_id,
            self.prompt_shared.clone(),
            prompts.clone(),
            preview_grant.clone(),
            self.out_tx.clone(),
        );
        let permission = crate::prompts::TabPermissionHandler::new(
            tab_id,
            is_preview,
            context_ready.clone(),
            self.prompt_shared.clone(),
            prompts.clone(),
            self.out_tx.clone(),
        );
        let dialog = crate::prompts::TabFileDialogHandler::new(
            tab_id,
            is_preview,
            self.prompt_shared.clone(),
            prompts.clone(),
            self.out_tx.clone(),
        );
        let find = crate::find::TabFindHandler::new(
            tab_id,
            self.out_tx.clone(),
            std::sync::Arc::new(crate::find::FindState::default()),
        );
        let ext_menus = (!isolated && !is_popup && preview_grant.is_none())
            .then(|| self.extensions.as_ref().map(|e| e.context_menu_catalog()))
            .flatten();
        let context_menu = crate::menu::TabContextMenuHandler::new(
            tab_id,
            self.prompt_shared.clone(),
            prompts.clone(),
            file_roots.clone(),
            preview_grant.clone(),
            ext_menus,
            menu_state.clone(),
            self.out_tx.clone(),
        );
        let mut client = SidecarTabClient::new(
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
            crate::tab_client::TabFrameHandler::new(tab_id, prompts.clone(), self.events.clone()),
            prompts.clone(),
            self.daily_driver.clone(),
            is_preview,
            Some(crate::tab_client::TabClipboardMirrorPolicy {
                tab_id,
                isolated,
                context_ready: context_ready.clone(),
                allowed_ext_ids: allowed_ext_ids.clone(),
                ext_clipboard_write_ids: self.ext_clipboard_write_ids.clone(),
                out_tx: self.out_tx.clone(),
            }),
        );

        let mut win_info = WindowInfo::default().set_as_windowless(Default::default());
        win_info.shared_texture_enabled = i32::from(shared_texture);
        win_info.external_begin_frame_enabled = 0;

        let browser_settings = crate::clipboard_gate::browser_settings(BASE_COLOR, is_preview);

        // Hard fail-closed invariant: an isolated or preview tab must NEVER open without a
        // dedicated `CefRequestContext` (falling back to `None` would open it inside `Default`).
        if ((effective_context.is_isolated() || is_preview) && req_ctx.is_none())
            || (req_ctx.is_none() && (!self.default_locked || !self.contexts.default_proxy_ok()))
        {
            self.release_preview(tab_id, preview_grant.as_ref());
            self.release_tab_context(tab_id);
            let _ = self.out_tx.send(EngineMsg::Refused {
                tab_id,
                reason: if req_ctx.is_none() && !self.contexts.default_proxy_ok() {
                    "browser.proxy.invalid".to_owned()
                } else {
                    "browser.context.unavailable".to_owned()
                },
            });
            return;
        }

        // Tell ExtensionHost what kind of OSR target CEF is about to create synchronously.
        self.expect_ext_tab_target(isolated, is_preview, is_popup, is_allowed_ext_url.as_deref());

        let fingerprint_json = effective_fp
            .as_ref()
            .and_then(|fp| serde_json::to_string(fp).ok());
        let Some(browser) = cef::browser_host_create_browser_sync(
            Some(&win_info),
            Some(&mut client),
            Some(&CefString::from(initial_url.as_str())),
            Some(&browser_settings),
            crate::tab_client::browser_extra_info(
                agent_driven || is_preview,
                fingerprint_json.as_deref(),
            )
            .as_mut(),
            req_ctx.as_mut(),
        ) else {
            self.release_preview(tab_id, preview_grant.as_ref());
            self.release_tab_context(tab_id);
            if let Some(ext) = &mut self.extensions {
                ext.cancel_expected_target();
            }
            if let Some(req_id) = ext_open_request_id
                && let Some((sid, rpc_id, _)) = self.pending_ext_opens.remove(&req_id)
                && let Some(ext) = &mut self.extensions
            {
                ext.fail_tab_create(&sid, rpc_id, "Could not create browser tab.");
            }
            let _ = self.out_tx.send(EngineMsg::Refused {
                tab_id,
                reason: "browser.context.unavailable".to_owned(),
            });
            return;
        };
        let Some(host) = browser.host() else {
            self.release_preview(tab_id, preview_grant.as_ref());
            self.release_tab_context(tab_id);
            if let Some(ext) = &mut self.extensions {
                ext.cancel_expected_target();
            }
            let _ = self.out_tx.send(EngineMsg::Refused {
                tab_id,
                reason: "browser.context.unavailable".to_owned(),
            });
            return;
        };
        // Initial visibility, FPS throttling, and GPU frame ring release are applied
        // uniformly via `self.on_tab_opened` right after insertion into `self.tabs`.

        let cdp_ledger = Arc::new(Mutex::new(crate::cdp_ledger::EngineCdpLedger::with_registered_exts(self.registered_ext_ids.clone())));
        let passkeys = Arc::new(crate::passkeys::TabPasskeyGate::new(tab_id, agent_driven, self.host_passkeys));
        let notification_gate = Arc::new(crate::notification_gate::TabNotificationGate::new());
        let ext_cw = is_allowed_ext_url.as_deref().is_some_and(|id| self.ext_clipboard_write_ids.lock().unwrap().contains(id));
        let clipboard_gate = Arc::new(crate::clipboard_gate::TabClipboardGate::new(is_popup, is_preview, agent_driven, ext_cw, self.ext_clipboard_write_ids.clone(), first_load_url));
        let internal_picked = Arc::new(Mutex::new(Vec::new()));
        let pending_clears = Arc::new(Mutex::new(Vec::new()));
        let mut observer = TabCdpObserver::new(
            tab_id, is_popup, isolated, is_preview, preview_grant.clone(), snap.clone(), cdp_id_map.clone(),
            internal_picked.clone(), pending_clears.clone(), cdp_ledger.clone(), passkeys.clone(),
            media_gate.clone(), notification_gate.clone(), clipboard_gate.clone(), allowed_ext_ids.clone(), context_ready, self.prompt_shared.clone(), input_guard.clone(), emulation_scale.clone(),
            self.next_cdp_id.clone(), prompts.clone(), self.permissions.clone(),
            self.downloads.clone(), download_gen, deferred_initial.clone(),
            self.extensions.is_some(), self.events.clone(), self.out_tx.clone(),
        );
        let cdp_reg = host.add_dev_tools_message_observer(Some(&mut observer));
        // Extension tabs/popups use `arm_extension_tab` (`ExtensionDeferred`, #695-B1) so gates keep `Page`/`Runtime` while `Target.setAutoAttach` waits for any web commit.
        let mut arm = if is_popup || is_allowed_ext_url.is_some() { cdp_ledger.lock().unwrap().arm_extension_tab() } else { cdp_ledger.lock().unwrap().arm() };
        arm.extend(passkeys.attach_messages(None));
        arm.extend(media_gate.attach_messages(None));
        arm.extend(notification_gate.attach_messages(None));
        if agent_driven || is_preview {
            arm.push(passkeys.file_chooser_intercept_msg(true, None));
        }
        for raw in arm {
            host.send_dev_tools_message(Some(raw.as_bytes()));
        }
        for raw in clipboard_gate.attach_messages(None) {
            if host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                clipboard_gate.on_root_attach_send_failed();
            }
        }
        if (!passkeys.native() && !passkeys.host_bridge()) || agent_driven {
            for raw in passkeys.enforce_messages() {
                if host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                    passkeys.on_enforce_send_failed();
                }
            }
        }
        if let Some(fp) = effective_fp.as_ref() {
            Self::apply_tab_fingerprint_cdp(&self.next_cdp_id, &host, fp);
        }
        if let Some(dark) = self.dark {
            self.send_color_scheme(&host, dark);
        }
        // Only consume preserved hibernated download generations after browser creation succeeds.
        let prior_download_gens = self.hibernated_downloads.remove(&tab_id).unwrap_or_default();
        self.tabs.insert(
            tab_id,
            ManagedTab {
                browser,
                host,
                file_roots,
                allowed_ext_ids,
                allow_extension_pages,
                isolated,
                is_popup,
                preview: preview_grant,
                #[cfg(target_os = "linux")]
                preview_spec,
                view_state,
                fingerprint: effective_fp,
                fingerprint_screen,
                snap,
                cdp_id_map,
                cdp_ledger,
                passkeys,
                media_gate,
                notification_gate,
                clipboard_gate,
                input_guard,
                emulation_scale,
                internal_picked,
                pending_clears,
                prompts,
                menu: menu_state,
                download_gen,
                prior_download_gens,
                download_alive,
                context: effective_context,
                last_loading: false,
                generation: tab_generation,
                deferred_initial,
                _cdp_reg: cdp_reg,
                held_buttons: 0,
                render_mode: lifecycle::TabRenderMode::AwakeBackground,
                awake,
                dropped_frame,
                last_painted_px,
                resize_while_hidden: false,
                #[cfg(target_os = "linux")]
                shown: focused,
                #[cfg(any(windows, target_os = "linux"))]
                frames,
            },
        );
        // Keep agent-driven tabs awake immediately on open so `on_tab_opened` never bounces
        // `AwakeBackground -> Sleep (was_hidden(1)) -> Wake (was_hidden(0))` before the host's
        // accompanying `SetTabUnthrottled { active: true }` message arrives.
        if agent_driven {
            self.unthrottled_tabs.insert(tab_id);
        }
        self.on_tab_opened(tab_id, focused, is_popup);
        if !isolated && !is_preview && !is_popup {
            self.notify_ext_tab_opened(tab_id, &initial_url, width_pt, height_pt, focused, ext_open_request_id, agent_driven);
        }
        if let Some(reason) = refused_reason {
            let _ = self.out_tx.send(EngineMsg::Refused { tab_id, reason });
        }
        if let Some(refused_url) = refused_inherited_url {
            let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused {
                tab_id,
                url: Some(refused_url),
            });
        }
    }

    fn try_handle_raw_js_dialog(&self, tab_id: u64, request_id: u64, params: &Value) -> bool {
        let Some(t) = self.tabs.get(&tab_id) else {
            return false;
        };
        if !t.prompts.has_agent_js_dialog() {
            return false;
        }
        let reply_err = |msg: &str| {
            let _ = self.out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": msg }),
            });
        };
        if !self.contexts.is_tab_ready(tab_id) {
            reply_err(self.contexts.not_ready_reason(tab_id));
            return true;
        }
        if classify_surface(Some(&t.browser), t.is_popup, &t.snap, &t.prompts, &t.cdp_ledger)
            != Surface::Clean
        {
            reply_err("Agent browser tools cannot read or act on extension pages or tabs with extension frames.");
            return true;
        }
        let reach = crate::cdp_ledger::grant_gated(t).then(|| {
            t.cdp_ledger
                .lock()
                .unwrap()
                .reach("Page.handleJavaScriptDialog", None, None, params)
        });
        if reach
            .as_ref()
            .is_some_and(|r| crate::cdp_ledger::granted_origin(t, &self.permissions, r).is_some())
        {
            reply_err(crate::permissions::INHERITED_PERMISSION_MSG);
            return true;
        }
        if !t.prompts.can_agent_handle_js_dialog() {
            reply_err("The user is answering a prompt over this page. Wait for them, or use another tab.");
            return true;
        }
        if let Err(err) = browser_policy::check_cdp("Page.handleJavaScriptDialog", params, true) {
            reply_err(&err);
            return true;
        }
        t.cdp_ledger.lock().unwrap().app_attached = true;
        crate::cdp_ledger::resolve_agent_js_dialog(tab_id, request_id, t, params, &self.out_tx);
        true
    }

    fn close_and_refuse_tab(&mut self, tab_id: u64, reason: &str) {
        let _ = self.out_tx.send(EngineMsg::Refused {
            tab_id,
            reason: reason.to_owned(),
        });
        self.close_managed_tab(tab_id);
    }

    fn send_color_scheme(&self, host: &BrowserHost, dark: bool) {
        let value = if dark { "dark" } else { "light" };
        self.send_internal_cdp(host, "Emulation.setEmulatedMedia", json!({ "features": [{ "name": "prefers-color-scheme", "value": value }] }));
    }

    fn apply_tab_fingerprint_cdp(
        next_cdp_id: &AtomicI32,
        host: &BrowserHost,
        spec: &browser_policy::FingerprintProfileSpec,
    ) {
        for cmd in browser_policy::build_fingerprint_cdp_commands(spec) {
            Self::send_internal_cdp_with(next_cdp_id, host, cmd.method, cmd.params);
        }
        let stealth_js = browser_policy::build_fingerprint_stealth_js(spec);
        Self::send_internal_cdp_with(
            next_cdp_id,
            host,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": stealth_js }),
        );
    }

    pub(super) fn send_internal_cdp_with(next_cdp_id: &AtomicI32, host: &BrowserHost, method: &str, params: Value) {
        let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
        let raw = json!({ "id": id, "method": method, "params": params }).to_string();
        let _ = host.send_dev_tools_message(Some(raw.as_bytes()));
    }

    pub(super) fn send_internal_cdp(&self, host: &BrowserHost, method: &str, params: Value) {
        Self::send_internal_cdp_with(&self.next_cdp_id, host, method, params);
    }
}

impl Drop for EngineManager {
    fn drop(&mut self) {
        self.permissions.shutdown();
        self.downloads.close_all();
    }
}

fn is_readonly_cdp_inspection_method(method: &str) -> bool {
    matches!(
        method,
        "Page.getFrameTree"
            | "Page.getLayoutMetrics"
            | "Page.getNavigationHistory"
            | "Page.captureScreenshot"
            | "DOM.getDocument"
            | "DOM.describeNode"
            | "DOM.getBoxModel"
            | "DOM.getNodeForLocation"
            | "DOM.querySelector"
            | "DOM.querySelectorAll"
            | "DOM.getAttributes"
            | "DOM.getOuterHTML"
            | "Accessibility.getFullAXTree"
            | "Accessibility.getPartialAXTree"
            | "Accessibility.queryAXTree"
            | "Target.getTargets"
    )
}

pub(crate) use extensions::{Surface, classify_surface};
pub(crate) use popups::{PopupFactory, push_adopted_popup_browser};
mod emulation;
mod extensions;
mod frames;
mod lifecycle;
pub(crate) mod picks;
mod popups;
mod profile_cookies;
pub(crate) mod sign_in_gate;
