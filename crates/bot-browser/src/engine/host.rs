//! Out-of-process CEF 156 sidecar host (`CefEngineHost`), Unix domain socket transport
//! (`AF_UNIX` on Unix, `uds_windows` on Windows), NDJSON wire dispatch, tab state store,
//! CDP async request correlation, and reactive UI change notifications matching OpenCode (`client/`, `transport.rs`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::Value;
use tokio::sync::oneshot;
#[cfg(windows)]
use uds_windows::UnixStream;

use crate::engine::address::resolve_address;
use crate::engine::device::Device;
use crate::engine::find::{FindEvent, FindState};
use crate::engine::frame::{FrameWaker, SurfaceMap, TabSurfaceFrame};
use crate::engine::history::HistoryStore;
use crate::engine::installer::{
    ENV_ENGINE_PROFILE, ENV_ENGINE_SOCKET, EngineFailure, EngineStatus, Fault, InstalledEngine,
    current_target_key, download_and_install_engine, locate_installed_engine,
    resolve_engine_source_url,
};
use crate::engine::prompts::{
    MAX_SIGN_IN_ATTEMPTS, PermissionDecision, PermissionScope, RefusalNotice, SitePermissions,
    SiteSetting, TabPromptState,
};
use crate::engine::protocol::{
    ContextKind, ContextMenuCommand, CursorKind, DownloadFile, EngineCapabilities, EngineMsg,
    HostMsg, PageContextMenu, PermissionKind, PickedElement, PointerBtn, TabSnapshot, WireCookie,
};
use crate::engine::residency::{ResidencyEvent, TabResidency, step_residency};
use crate::engine::site::{SiteInfoEffect, SiteInfoEvent, SiteInfoState};
use crate::engine::site_zoom::{SiteZoomStore, clamp_zoom, zoom_step_in, zoom_step_out};

const CONNECT_DEADLINE: Duration = Duration::from_secs(30);

/// Pending async responses keyed by `request_id`.
enum PendingRequest {
    Cdp(oneshot::Sender<Result<Value, String>>),
    SiteCookies(oneshot::Sender<Result<usize, String>>),
    ProfileCookies(oneshot::Sender<Result<Vec<WireCookie>, String>>),
    ProfileAction(oneshot::Sender<Result<bool, String>>),
    ProfileCookiesImported(oneshot::Sender<Result<u32, String>>),
}

/// Complete OpenCode-aligned state for one CEF browser tab.
#[derive(Clone, Debug)]
pub struct CefTabState {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub audible: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom: f64,
    pub cursor: CursorKind,
    pub load_error: Option<String>,
    pub favicon: Option<String>,
    pub context: ContextKind,
    pub inspecting: bool,
    pub picked_element: Option<PickedElement>,
    pub device: Option<Device>,
    pub viewport_pt: (f32, f32),
    pub scale: f32,
    pub find: FindState,
    pub site_info: SiteInfoState,
    pub prompts: TabPromptState,
    pub context_menu: Option<PageContextMenu>,
    pub downloads: Vec<DownloadFile>,
    pub residency: TabResidency,
    pub surface: Arc<TabSurfaceFrame>,
    pub has_engine_tab: bool,
}

impl CefTabState {
    pub fn is_blank(&self) -> bool {
        self.url.is_empty() || self.url.eq_ignore_ascii_case("about:blank")
    }
}

/// Event emitted to host UI listeners when clipboard or navigation actions come back from CEF.
#[derive(Clone, Debug)]
pub enum CefHostUiEvent {
    CopiedText { tab_id: u64, text: String },
    CopiedImage { tab_id: u64, png_bytes: Vec<u8> },
    PopupOpened { opener_tab_id: u64, url: String, background: bool },
    PickedElement { tab_id: u64, element: PickedElement },
    DownloadSaveRequested { tab_id: u64, id: u64, name: String, mime: String, executable: bool },
}

struct ConnectionHandle {
    outbox: mpsc::Sender<HostMsg>,
    child: Option<Child>,
    sock_path: PathBuf,
    _writer_thread: Option<JoinHandle<()>>,
    _reader_thread: Option<JoinHandle<()>>,
    #[cfg(target_os = "macos")]
    _mach_receiver: Option<crate::engine::frame::mach_pipe::MachReceiver>,
}

struct InnerState {
    data_dir: PathBuf,
    profile_dir: PathBuf,
    status: EngineStatus,
    caps: EngineCapabilities,
    tabs: Vec<CefTabState>,
    focused_tab: Option<u64>,
    last_viewport: ((f32, f32), f32),
    dark_mode: bool,
    pending_opens: Vec<(u64, String)>,
    pending_requests: HashMap<u64, PendingRequest>,
    ui_events: Vec<CefHostUiEvent>,
    history: Option<HistoryStore>,
    site_zoom: SiteZoomStore,
    site_permissions: SitePermissions,
    conn: Option<ConnectionHandle>,
    waker: Option<FrameWaker>,
    download_in_flight: bool,
}

/// Thread-safe pure-Rust controller for the standalone CEF 156 Browser Engine sidecar.
pub struct CefEngineHost {
    inner: Arc<Mutex<InnerState>>,
    surfaces: SurfaceMap,
    next_tab_id: AtomicU64,
    next_req_id: AtomicU64,
    next_notice_token: AtomicU64,
    shutting_down: Arc<AtomicBool>,
}

impl std::fmt::Debug for CefEngineHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CefEngineHost")
            .field("status", &self.status())
            .finish()
    }
}

impl CefEngineHost {
    pub fn new(data_dir: impl AsRef<Path>) -> Arc<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let profile_dir = std::env::var_os(ENV_ENGINE_PROFILE)
            .or_else(|| std::env::var_os("OPENCODE_BROWSER_PROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("browser-profile"));
        let initial_status = if current_target_key().is_none() {
            EngineStatus::Unsupported
        } else if locate_installed_engine(&data_dir).is_some()
            || std::env::var_os(ENV_ENGINE_SOCKET)
                .filter(|v| !v.is_empty())
                .is_some()
        {
            EngineStatus::Installed
        } else {
            EngineStatus::NotInstalled
        };

        let history = HistoryStore::open(data_dir.join("browser-history.sqlite"))
            .ok()
            .or_else(|| HistoryStore::open_in_memory().ok());
        let site_zoom = SiteZoomStore::open(data_dir.join("browser-site-zoom.json"));
        let site_permissions = SitePermissions::open(data_dir.join("browser-site-permissions.json"));

        Arc::new(Self {
            inner: Arc::new(Mutex::new(InnerState {
                data_dir,
                profile_dir,
                status: initial_status,
                caps: EngineCapabilities::default(),
                tabs: Vec::new(),
                focused_tab: None,
                last_viewport: ((1280.0, 800.0), 2.0),
                dark_mode: true,
                pending_opens: Vec::new(),
                pending_requests: HashMap::new(),
                ui_events: Vec::new(),
                history,
                site_zoom,
                site_permissions,
                conn: None,
                waker: None,
                download_in_flight: false,
            })),
            surfaces: Arc::new(Mutex::new(HashMap::new())),
            next_tab_id: AtomicU64::new(1),
            next_req_id: AtomicU64::new(1),
            next_notice_token: AtomicU64::new(1),
            shutting_down: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn set_waker(&self, waker: FrameWaker) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.waker = Some(waker.clone());
            for tab in &guard.tabs {
                tab.surface.set_waker(waker.clone());
            }
        }
        if let Ok(map) = self.surfaces.lock() {
            for surface in map.values() {
                surface.set_waker(waker.clone());
            }
        }
    }

    fn wake(&self) {
        let waker = self.inner.lock().ok().and_then(|g| g.waker.clone());
        if let Some(w) = waker {
            w();
        }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.inner
            .lock()
            .map(|g| g.data_dir.clone())
            .unwrap_or_default()
    }

    pub fn status(&self) -> EngineStatus {
        self.inner
            .lock()
            .map(|g| g.status.clone())
            .unwrap_or(EngineStatus::Unsupported)
    }

    pub fn capabilities(&self) -> EngineCapabilities {
        self.inner
            .lock()
            .map(|g| g.caps.clone())
            .unwrap_or_default()
    }

    pub fn is_connected(&self) -> bool {
        self.inner.lock().map(|g| g.conn.is_some()).unwrap_or(false)
    }

    pub fn is_installed(&self) -> bool {
        let data_dir = self.data_dir();
        locate_installed_engine(&data_dir).is_some()
            || std::env::var_os(ENV_ENGINE_SOCKET)
                .filter(|v| !v.is_empty())
                .is_some()
    }

    pub fn set_mock_status(&self, status: EngineStatus) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.status = status;
        }
        self.wake();
    }

    pub fn set_color_scheme(&self, dark: bool) {
        let outbox = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.dark_mode == dark {
                return;
            }
            guard.dark_mode = dark;
            guard.conn.as_ref().map(|c| c.outbox.clone())
        };
        if let Some(tx) = outbox {
            let _ = tx.send(HostMsg::SetColorScheme { dark });
        }
    }

    pub fn drain_ui_events(&self) -> Vec<CefHostUiEvent> {
        self.inner
            .lock()
            .map(|mut g| std::mem::take(&mut g.ui_events))
            .unwrap_or_default()
    }

    /// Re-checks installed engine on disk and connects if installed.
    pub fn refresh_installed_status(&self) -> EngineStatus {
        let data_dir = self.data_dir();
        let next = if current_target_key().is_none() {
            EngineStatus::Unsupported
        } else if locate_installed_engine(&data_dir).is_some()
            || std::env::var_os(ENV_ENGINE_SOCKET)
                .filter(|v| !v.is_empty())
                .is_some()
        {
            EngineStatus::Installed
        } else {
            EngineStatus::NotInstalled
        };
        if let Ok(mut guard) = self.inner.lock() {
            if !guard.download_in_flight && guard.conn.is_none() {
                guard.status = next.clone();
            }
            return guard.status.clone();
        }
        next
    }

    /// Starts downloading & installing the CEF 156 engine asynchronously, updating `EngineStatus`
    /// and automatically connecting upon completion.
    pub fn start_install(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.download_in_flight {
                return;
            }
            if matches!(guard.status, EngineStatus::Ready | EngineStatus::Connecting) {
                return;
            }
            if locate_installed_engine(&guard.data_dir).is_some() {
                guard.status = EngineStatus::Installed;
                drop(guard);
                let _ = self.ensure_connected();
                return;
            }
            guard.download_in_flight = true;
            guard.status = EngineStatus::Downloading {
                downloaded_bytes: 0,
                total_bytes: None,
            };
        }
        self.wake();

        let host = Arc::clone(self);
        let data_dir = self.data_dir();
        let source_url = resolve_engine_source_url();
        handle.spawn(async move {
            let host_for_cb = Arc::clone(&host);
            let res = download_and_install_engine(&data_dir, &source_url, move |st| {
                if let Ok(mut g) = host_for_cb.inner.lock() {
                    g.status = st;
                }
                host_for_cb.wake();
            })
            .await;

            match res {
                Ok(_installed) => {
                    if let Ok(mut g) = host.inner.lock() {
                        g.download_in_flight = false;
                        g.status = EngineStatus::Installed;
                    }
                    host.wake();
                    let _ = host.ensure_connected();
                }
                Err(fault) => {
                    if let Ok(mut g) = host.inner.lock() {
                        g.download_in_flight = false;
                        g.status = EngineStatus::Failed(EngineFailure::from(fault));
                    }
                    host.wake();
                }
            }
        });
    }

    /// Connects to an existing sidecar socket (env override) or spawns the installed CEF 156 sidecar.
    pub fn ensure_connected(self: &Arc<Self>) -> Result<(), Fault> {
        let (data_dir, profile_dir, dark_mode) = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| Fault::Launch("engine mutex poisoned".into()))?;
            if guard.conn.is_some() {
                return Ok(());
            }
            if guard.download_in_flight {
                return Ok(());
            }
            guard.status = EngineStatus::Connecting;
            (
                guard.data_dir.clone(),
                guard.profile_dir.clone(),
                guard.dark_mode,
            )
        };
        self.wake();

        if let Some(ext_sock) = std::env::var_os(ENV_ENGINE_SOCKET)
            .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
            .filter(|v| !v.is_empty())
        {
            let sock_path = PathBuf::from(ext_sock);
            return self.attach_socket(sock_path, None, dark_mode);
        }

        let Some(installed) = locate_installed_engine(&data_dir) else {
            if let Ok(mut g) = self.inner.lock() {
                g.status = EngineStatus::NotInstalled;
            }
            self.wake();
            return Err(Fault::NotPublished);
        };

        let _ = std::fs::create_dir_all(&profile_dir);
        let sock_dir = data_dir.join("run");
        let _ = std::fs::create_dir_all(&sock_dir);
        let sock_path = sock_dir.join(format!("browser-engine-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);

        let child = spawn_engine_process(&installed, &sock_path, &profile_dir)?;
        self.attach_socket(sock_path, Some(child), dark_mode)
    }

    fn attach_socket(
        self: &Arc<Self>,
        sock_path: PathBuf,
        mut child: Option<Child>,
        dark_mode: bool,
    ) -> Result<(), Fault> {
        // Wait for "listening\n" on child stdout if we spawned it.
        if let Some(ref mut proc_child) = child {
            if let Some(stdout) = proc_child.stdout.take() {
                let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
                thread::Builder::new()
                    .name("fabushi-browser-handshake".into())
                    .spawn(move || {
                        let mut reader = BufReader::new(stdout);
                        let mut line = String::new();
                        loop {
                            line.clear();
                            match reader.read_line(&mut line) {
                                Ok(0) => {
                                    let _ = ready_tx
                                        .send(Err("browser engine exited before listening".into()));
                                    break;
                                }
                                Ok(_) => {
                                    if line.trim() == "listening" {
                                        let _ = ready_tx.send(Ok(()));
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = ready_tx.send(Err(e.to_string()));
                                    break;
                                }
                            }
                        }
                    })
                    .map_err(|e| Fault::Launch(e.to_string()))?;

                match ready_rx.recv_timeout(CONNECT_DEADLINE) {
                    Ok(Ok(())) => {}
                    Ok(Err(msg)) => {
                        let _ = proc_child.kill();
                        let fault = Fault::Launch(msg);
                        self.set_failed(fault.clone());
                        return Err(fault);
                    }
                    Err(_) => {
                        let _ = proc_child.kill();
                        self.set_failed(Fault::Hung);
                        return Err(Fault::Hung);
                    }
                }
            }
        }

        let stream = connect_unix_socket_with_retry(&sock_path, Duration::from_secs(5))
            .map_err(|e| {
                if let Some(ref mut c) = child {
                    let _ = c.kill();
                }
                let fault = Fault::Launch(e);
                self.set_failed(fault.clone());
                fault
            })?;

        let reader_stream = stream.try_clone().map_err(|e| Fault::Launch(e.to_string()))?;

        #[cfg(target_os = "macos")]
        let (mach_service, mach_receiver) = {
            let tag = self.next_req_id.fetch_add(1, Ordering::Relaxed);
            match crate::engine::frame::mach_pipe::MachReceiver::start(
                Arc::clone(&self.surfaces),
                tag,
            ) {
                Ok(recv) => (Some(recv.service_name.clone()), Some(recv)),
                Err(err) => {
                    tracing::warn!(%err, "Mach IOSurface receiver unavailable; falling back to BGRA CpuFrame");
                    (None, None)
                }
            }
        };
        #[cfg(not(target_os = "macos"))]
        let mach_service: Option<String> = None;

        let (outbox_tx, outbox_rx) = mpsc::channel::<HostMsg>();

        // Queue Hello + color scheme immediately.
        let _ = outbox_tx.send(HostMsg::Hello {
            mach_service,
            pid: std::process::id(),
            prompts: true,
            extensions: false,
            download_save: true,
            tab_lifecycle: true,
        });
        let _ = outbox_tx.send(HostMsg::SetColorScheme { dark: dark_mode });

        // Writer thread
        let writer_thread = thread::Builder::new()
            .name("fabushi-browser-writer".into())
            .spawn(move || {
                let mut stream = stream;
                while let Ok(msg) = outbox_rx.recv() {
                    if let Ok(mut line) = serde_json::to_string(&msg) {
                        line.push('\n');
                        if stream.write_all(line.as_bytes()).is_err() {
                            break;
                        }
                        let _ = stream.flush();
                    }
                    if matches!(msg, HostMsg::Shutdown) {
                        break;
                    }
                }
            })
            .ok();

        // Reader thread
        let host_for_reader = Arc::clone(self);
        let reader_thread = thread::Builder::new()
            .name("fabushi-browser-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader_stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<EngineMsg>(trimmed) {
                                Ok(msg) => host_for_reader.handle_engine_msg(msg),
                                Err(err) => {
                                    tracing::debug!(%err, "ignored unknown engine wire line");
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                host_for_reader.handle_disconnect();
            })
            .ok();

        {
            let Ok(mut guard) = self.inner.lock() else {
                return Err(Fault::Launch("engine mutex poisoned".into()));
            };
            guard.conn = Some(ConnectionHandle {
                outbox: outbox_tx,
                child,
                sock_path,
                _writer_thread: writer_thread,
                _reader_thread: reader_thread,
                #[cfg(target_os = "macos")]
                _mach_receiver: mach_receiver,
            });
        }
        self.flush_pending_opens();
        self.wake();
        Ok(())
    }

    fn set_failed(&self, fault: Fault) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.status = EngineStatus::Failed(EngineFailure::from(fault));
        }
        self.wake();
    }

    fn handle_disconnect(&self) {
        if self.shutting_down.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.conn = None;
            let pending = std::mem::take(&mut guard.pending_requests);
            for (_, req) in pending {
                match req {
                    PendingRequest::Cdp(tx) => {
                        let _ = tx.send(Err("browser engine disconnected".into()));
                    }
                    PendingRequest::SiteCookies(tx) => {
                        let _ = tx.send(Err("browser engine disconnected".into()));
                    }
                    PendingRequest::ProfileCookies(tx) => {
                        let _ = tx.send(Err("browser engine disconnected".into()));
                    }
                    PendingRequest::ProfileAction(tx) => {
                        let _ = tx.send(Err("browser engine disconnected".into()));
                    }
                    PendingRequest::ProfileCookiesImported(tx) => {
                        let _ = tx.send(Err("browser engine disconnected".into()));
                    }
                }
            }
            for tab in &mut guard.tabs {
                tab.loading = false;
                tab.has_engine_tab = false;
                tab.prompts.reset_for_engine();
            }
            if guard.tabs.is_empty() {
                guard.status = if locate_installed_engine(&guard.data_dir).is_some() {
                    EngineStatus::Installed
                } else {
                    EngineStatus::NotInstalled
                };
            } else {
                guard.status = EngineStatus::Failed(EngineFailure::from(Fault::Stopped));
            }
        }
        self.wake();
    }

    fn send(&self, msg: HostMsg) -> bool {
        let outbox = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.conn.as_ref().map(|c| c.outbox.clone()));
        outbox.is_some_and(|tx| tx.send(msg).is_ok())
    }

    fn flush_pending_opens(&self) {
        let messages: Vec<HostMsg> = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.conn.is_none() {
                return;
            }
            let focused = guard.focused_tab;
            let opens = std::mem::take(&mut guard.pending_opens);
            let mut msgs = Vec::with_capacity(opens.len());
            for (tab_id, url) in opens {
                if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.has_engine_tab = true;
                    msgs.push(HostMsg::OpenTab {
                        tab_id,
                        url,
                        width_pt: tab.viewport_pt.0,
                        height_pt: tab.viewport_pt.1,
                        scale: tab.scale,
                        focused: focused == Some(tab_id),
                        file_roots: Vec::new(),
                        context: tab.context.clone(),
                        preview: None,
                        agent_driven: tab.prompts.agent_driven,
                        isolated: tab.context.is_isolated(),
                        allow_extension_pages: false,
                        is_popup: false,
                        ext_open_request_id: None,
                    });
                }
            }
            msgs
        };
        for msg in messages {
            self.send(msg);
        }
    }

    fn handle_engine_msg(&self, msg: EngineMsg) {
        let mut followups: Vec<HostMsg> = Vec::new();
        {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            match msg {
                EngineMsg::Ready {
                    chromium_major,
                    pid,
                    downloads,
                    policy,
                    prompts,
                    popups,
                    find,
                    context_menu,
                    partitions,
                    remote_proxy,
                    agent_tools,
                    preview,
                    permission_sync,
                    frame_authority,
                    cookies,
                    menu_extras,
                    tab_lifecycle,
                    tab_hibernation,
                    host_clipboard,
                    x11_clipboard,
                    ..
                } => {
                    guard.status = EngineStatus::Ready;
                    guard.caps = EngineCapabilities {
                        chromium_major,
                        pid,
                        downloads,
                        policy,
                        prompts,
                        popups,
                        find,
                        context_menu,
                        partitions,
                        remote_proxy,
                        agent_tools,
                        preview,
                        permission_sync,
                        frame_authority,
                        cookies,
                        menu_extras,
                        tab_lifecycle,
                        tab_hibernation,
                        host_clipboard,
                        x11_clipboard,
                    };
                }
                EngineMsg::TabList { tabs } => {
                    for snap in tabs {
                        Self::apply_tab_snapshot(&mut guard, snap, &mut followups);
                    }
                }
                EngineMsg::TabUpdate { tab } => {
                    Self::apply_tab_snapshot(&mut guard, tab, &mut followups);
                }
                EngineMsg::TabClosed { tab_id } => {
                    guard.tabs.retain(|t| t.id != tab_id);
                    if let Ok(mut map) = self.surfaces.lock() {
                        map.remove(&tab_id);
                    }
                }
                EngineMsg::CpuFrame {
                    tab_id,
                    frame_id,
                    width,
                    height,
                    bgra_b64,
                } => {
                    if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&bgra_b64) {
                        if let Some(surface) = self
                            .surfaces
                            .lock()
                            .ok()
                            .and_then(|m| m.get(&tab_id).cloned())
                        {
                            surface.push_bgra(frame_id, width, height, raw);
                        }
                    }
                    // Surface push already fires its own waker; return early to avoid double-wake.
                    return;
                }
                EngineMsg::FindResult {
                    tab_id,
                    count,
                    active_match,
                    final_update,
                } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.find.step(FindEvent::Result {
                            active: active_match,
                            total: count,
                            final_update,
                        });
                    }
                }
                EngineMsg::Refused { tab_id, reason } => {
                    let token = self.next_notice_token.fetch_add(1, Ordering::Relaxed);
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let origin = tab.url.clone();
                        tab.prompts.refusal = Some(RefusalNotice::new(
                            token,
                            reason,
                            origin,
                            None,
                            Instant::now(),
                        ));
                    }
                }
                EngineMsg::AppLinkBlocked { tab_id, url } => {
                    let token = self.next_notice_token.fetch_add(1, Ordering::Relaxed);
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let origin = tab.url.clone();
                        tab.prompts.refusal = Some(RefusalNotice::new(
                            token,
                            "browser.address.web",
                            origin,
                            Some(url),
                            Instant::now(),
                        ));
                    }
                }
                EngineMsg::Dialog { tab_id, dialog } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        if let Some((id, accept, text)) = tab.prompts.dialog.opened(dialog, Instant::now()) {
                            followups.push(HostMsg::AnswerDialog {
                                tab_id,
                                id,
                                accept,
                                text,
                            });
                        }
                    }
                }
                EngineMsg::DialogsReset { tab_id } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.prompts.dialog.reset();
                    }
                }
                EngineMsg::PermissionRequest { tab_id, request } => {
                    let req_id = request.id;
                    let kept = guard.site_permissions.clone();
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let scope = PermissionScope::from_context(&tab.context);
                        let agent = tab.prompts.agent_driven;
                        if let Some((allow, dismiss, persist)) = tab.prompts.permission.evaluate(
                            request,
                            agent,
                            &scope,
                            &kept,
                            &tab.prompts.visit_permissions,
                            Instant::now(),
                        ) {
                            followups.push(HostMsg::AnswerPermission {
                                tab_id,
                                id: req_id,
                                allow,
                                dismiss,
                                persist,
                            });
                        }
                    }
                }
                EngineMsg::PermissionDismissed { tab_id, id } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.prompts.permission.dismiss_by_id(id, Instant::now());
                    }
                }
                EngineMsg::AuthRequest { tab_id, challenge } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let key = format!("{}\n{}", challenge.origin, challenge.scheme);
                        let attempts = tab.prompts.auth_attempts.entry(key.clone()).or_insert(0);
                        *attempts = attempts.saturating_add(1);
                        let attempt = *attempts;
                        if tab.prompts.agent_driven
                            || attempt > MAX_SIGN_IN_ATTEMPTS
                            || tab.prompts.auth_dismissed.contains(&key)
                        {
                            followups.push(HostMsg::AnswerAuth {
                                tab_id,
                                id: challenge.id,
                                username: None,
                                password: None,
                            });
                        } else {
                            tab.prompts.auth.push(key, challenge, attempt, Instant::now());
                        }
                    }
                }
                EngineMsg::AuthReset { tab_id } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.prompts.auth = Default::default();
                    }
                }
                EngineMsg::PopupBlocked { tab_id, url } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.prompts.popup.record(url, Instant::now());
                    }
                }
                EngineMsg::PopupOpen {
                    tab_id,
                    url,
                    background,
                } => {
                    guard.ui_events.push(CefHostUiEvent::PopupOpened {
                        opener_tab_id: tab_id,
                        url,
                        background,
                    });
                }
                EngineMsg::ContextMenu { tab_id, menu } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.context_menu = Some(menu);
                    }
                }
                EngineMsg::InspectState {
                    tab_id,
                    active,
                    picked,
                } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.inspecting = active;
                        if let Some(el) = picked {
                            tab.picked_element = Some(el.clone());
                            guard
                                .ui_events
                                .push(CefHostUiEvent::PickedElement { tab_id, element: el });
                        }
                    }
                }
                EngineMsg::Download { tab_id, file } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        if let Some(existing) = tab.downloads.iter_mut().find(|d| d.id == file.id) {
                            *existing = file;
                        } else {
                            tab.downloads.push(file);
                        }
                    }
                }
                EngineMsg::DownloadSaveRequest {
                    tab_id,
                    id,
                    name,
                    mime,
                    executable,
                } => {
                    guard.ui_events.push(CefHostUiEvent::DownloadSaveRequested {
                        tab_id,
                        id,
                        name,
                        mime,
                        executable,
                    });
                }
                EngineMsg::CopiedText { tab_id, text } => {
                    guard
                        .ui_events
                        .push(CefHostUiEvent::CopiedText { tab_id, text });
                }
                EngineMsg::CopiedImage { tab_id, png_b64 } => {
                    if let Ok(png_bytes) = base64::engine::general_purpose::STANDARD.decode(&png_b64)
                    {
                        guard
                            .ui_events
                            .push(CefHostUiEvent::CopiedImage { tab_id, png_bytes });
                    }
                }
                EngineMsg::CdpResponse {
                    request_id,
                    ok,
                    result,
                    ..
                } => {
                    if let Some(pending) = guard.pending_requests.remove(&request_id) {
                        match pending {
                            PendingRequest::Cdp(tx) => {
                                let _ = tx.send(if ok {
                                    Ok(result)
                                } else {
                                    Err(result
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| result.to_string()))
                                });
                            }
                            PendingRequest::SiteCookies(tx) => {
                                if ok {
                                    let count = result
                                        .get("count")
                                        .and_then(|v| v.as_u64())
                                        .unwrap_or(0) as usize;
                                    let _ = tx.send(Ok(count));
                                } else {
                                    let _ = tx.send(Err(result.to_string()));
                                }
                            }
                            PendingRequest::ProfileAction(tx) => {
                                let _ = tx.send(Ok(ok));
                            }
                            _ => {}
                        }
                    }
                }
                EngineMsg::ProfileCookies {
                    request_id,
                    cookies,
                } => {
                    if let Some(PendingRequest::ProfileCookies(tx)) =
                        guard.pending_requests.remove(&request_id)
                    {
                        let _ = tx.send(Ok(cookies));
                    }
                }
                EngineMsg::ProfileCookiesImported {
                    request_id,
                    imported,
                    ..
                } => {
                    if let Some(PendingRequest::ProfileCookiesImported(tx)) =
                        guard.pending_requests.remove(&request_id)
                    {
                        let _ = tx.send(Ok(imported));
                    }
                }
                EngineMsg::ProfileActionDone { request_id, ok } => {
                    if let Some(PendingRequest::ProfileAction(tx)) =
                        guard.pending_requests.remove(&request_id)
                    {
                        let _ = tx.send(Ok(ok));
                    }
                }
                _ => {}
            }
        }
        for msg in followups {
            self.send(msg);
        }
        self.flush_pending_opens();
        self.wake();
    }

    fn apply_tab_snapshot(
        guard: &mut InnerState,
        snap: TabSnapshot,
        followups: &mut Vec<HostMsg>,
    ) {
        let should_record = !snap.loading
            && snap.load_error.is_none()
            && !snap.url.is_empty()
            && !snap.url.eq_ignore_ascii_case("about:blank")
            && snap.context.is_default();
        if should_record {
            if let Some(ref hist) = guard.history {
                hist.record(&snap.url, &snap.title, snap.favicon.as_deref());
            }
        }
        let saved_zoom = guard.site_zoom.get(&snap.url);
        if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == snap.tab_id) {
            let url_changed = tab.url != snap.url;
            tab.url = snap.url.clone();
            tab.title = snap.title;
            tab.loading = snap.loading;
            tab.audible = snap.audible;
            tab.can_go_back = snap.can_go_back;
            tab.can_go_forward = snap.can_go_forward;
            tab.zoom = snap.zoom;
            tab.cursor = snap.cursor;
            tab.load_error = snap.load_error;
            if snap.favicon.is_some() {
                tab.favicon = snap.favicon;
            }
            tab.prompts.on_snapshot_document(snap.document);
            if url_changed {
                tab.find.step(FindEvent::DocumentChanged);
                if (saved_zoom - tab.zoom).abs() > 0.005 {
                    followups.push(HostMsg::SetZoom {
                        tab_id: tab.id,
                        factor: saved_zoom,
                    });
                }
            }
            step_residency(
                &mut tab.residency,
                ResidencyEvent::EngineConfirmed {
                    awake: guard.focused_tab == Some(tab.id),
                    now: Instant::now(),
                },
            );
        }
    }

    /// Opens a new browser tab, enforcing `browser_policy::refusal` and starting the CEF engine if needed.
    pub fn open_tab(self: &Arc<Self>, raw_url: &str, from_address: bool, agent_driven: bool) -> u64 {
        let candidate = if from_address {
            resolve_address(raw_url)
        } else {
            browser_policy::with_scheme(raw_url)
        };
        let refusal = browser_policy::refusal(&candidate, &[]).map(|r| r.code().to_owned());
        let target_url = if refusal.is_some() {
            "about:blank".to_owned()
        } else {
            candidate
        };
        let tab_id = self.next_tab_id.fetch_add(1, Ordering::Relaxed);
        let surface = Arc::new(TabSurfaceFrame::new());

        let (connected, width_pt, height_pt, scale, should_try_connect) = {
            let Ok(mut guard) = self.inner.lock() else {
                return tab_id;
            };
            if let Some(ref w) = guard.waker {
                surface.set_waker(w.clone());
            }
            if let Ok(mut map) = self.surfaces.lock() {
                map.insert(tab_id, Arc::clone(&surface));
            }
            let ((w, h), sc) = guard.last_viewport;
            let mut prompts = TabPromptState::default();
            prompts.agent_driven = agent_driven;
            if let Some(ref code) = refusal {
                let token = self.next_notice_token.fetch_add(1, Ordering::Relaxed);
                prompts.refusal = Some(RefusalNotice::new(
                    token,
                    code.clone(),
                    raw_url,
                    Some(raw_url.to_owned()),
                    Instant::now(),
                ));
            }
            let connected = guard.conn.is_some();
            let engine_unavailable = matches!(
                guard.status,
                EngineStatus::Failed(_) | EngineStatus::Unsupported | EngineStatus::NotInstalled
            );
            let initial_zoom = guard.site_zoom.get(&target_url);
            guard.tabs.push(CefTabState {
                id: tab_id,
                url: target_url.clone(),
                title: String::new(),
                loading: refusal.is_none()
                    && !target_url.eq_ignore_ascii_case("about:blank")
                    && !engine_unavailable,
                audible: false,
                can_go_back: false,
                can_go_forward: false,
                zoom: initial_zoom,
                cursor: CursorKind::Default,
                load_error: None,
                favicon: None,
                context: ContextKind::Default,
                inspecting: false,
                picked_element: None,
                device: None,
                viewport_pt: (w, h),
                scale: sc,
                find: FindState::default(),
                site_info: SiteInfoState::default(),
                prompts,
                context_menu: None,
                downloads: Vec::new(),
                residency: TabResidency::Active,
                surface,
                has_engine_tab: connected,
            });
            guard.focused_tab = Some(tab_id);
            if !connected {
                guard.pending_opens.push((tab_id, target_url.clone()));
            }
            let try_connect = !connected
                && matches!(
                    guard.status,
                    EngineStatus::Installed | EngineStatus::Unchecked
                );
            (connected, w, h, sc, try_connect)
        };

        if connected {
            self.send(HostMsg::OpenTab {
                tab_id,
                url: target_url,
                width_pt,
                height_pt,
                scale,
                focused: true,
                file_roots: Vec::new(),
                context: ContextKind::Default,
                preview: None,
                agent_driven,
                isolated: false,
                allow_extension_pages: false,
                is_popup: false,
                ext_open_request_id: None,
            });
            if agent_driven {
                self.send(HostMsg::SetAgentDriven {
                    tab_id,
                    agent_driven: true,
                });
            }
        } else if should_try_connect {
            let _ = self.ensure_connected();
        }
        self.wake();
        tab_id
    }

    pub fn close_tab(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.tabs.retain(|t| t.id != tab_id);
            guard.pending_opens.retain(|(id, _)| *id != tab_id);
            if guard.focused_tab == Some(tab_id) {
                guard.focused_tab = guard.tabs.last().map(|t| t.id);
            }
        }
        if let Ok(mut map) = self.surfaces.lock() {
            map.remove(&tab_id);
        }
        self.send(HostMsg::CloseTab { tab_id });
        self.wake();
    }

    pub fn focus_tab(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.focused_tab = Some(tab_id);
            let now = Instant::now();
            for tab in &mut guard.tabs {
                if tab.id == tab_id {
                    step_residency(&mut tab.residency, ResidencyEvent::BecameAwake);
                } else {
                    step_residency(&mut tab.residency, ResidencyEvent::BecameHidden { now });
                }
            }
        }
        self.send(HostMsg::FocusTab { tab_id });
        self.send(HostMsg::SetVisibleTabs {
            tab_ids: vec![tab_id],
        });
        self.wake();
    }

    pub fn tab(&self, tab_id: u64) -> Option<CefTabState> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.tabs.iter().find(|t| t.id == tab_id).cloned())
    }

    pub fn tab_surface(&self, tab_id: u64) -> Option<Arc<TabSurfaceFrame>> {
        self.surfaces.lock().ok().and_then(|m| m.get(&tab_id).cloned())
    }

    pub fn navigate(&self, tab_id: u64, raw_url: &str, from_address: bool) -> Result<String, String> {
        let candidate = if from_address {
            resolve_address(raw_url)
        } else {
            browser_policy::with_scheme(raw_url)
        };
        if let Some(refusal) = browser_policy::refusal(&candidate, &[]) {
            let token = self.next_notice_token.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                    let origin = tab.url.clone();
                    tab.prompts.refusal = Some(RefusalNotice::new(
                        token,
                        refusal.code(),
                        origin,
                        Some(raw_url.to_owned()),
                        Instant::now(),
                    ));
                }
            }
            self.wake();
            return Err(refusal.code().to_owned());
        }
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.url = candidate.clone();
                tab.loading = !candidate.eq_ignore_ascii_case("about:blank");
                tab.load_error = None;
                tab.prompts.refusal = None;
            }
            if let Some(entry) = guard.pending_opens.iter_mut().find(|(id, _)| *id == tab_id) {
                entry.1 = candidate.clone();
            }
        }
        self.send(HostMsg::Navigate {
            tab_id,
            url: candidate.clone(),
        });
        self.wake();
        Ok(candidate)
    }

    pub fn back(&self, tab_id: u64) {
        self.send(HostMsg::Back { tab_id });
    }

    pub fn forward(&self, tab_id: u64) {
        self.send(HostMsg::Forward { tab_id });
    }

    pub fn reload(&self, tab_id: u64, ignore_cache: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.load_error = None;
                tab.loading = true;
            }
        }
        self.send(HostMsg::Reload {
            tab_id,
            ignore_cache,
        });
        self.wake();
    }

    pub fn stop(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.loading = false;
            }
        }
        self.send(HostMsg::Stop { tab_id });
        self.wake();
    }

    pub fn set_zoom(&self, tab_id: u64, factor: f64) -> f64 {
        let clamped = clamp_zoom(factor);
        if let Ok(mut guard) = self.inner.lock() {
            let url = guard
                .tabs
                .iter_mut()
                .find(|t| t.id == tab_id)
                .map(|t| {
                    t.zoom = clamped;
                    t.url.clone()
                });
            if let Some(u) = url {
                guard.site_zoom.set(&u, clamped);
            }
        }
        self.send(HostMsg::SetZoom {
            tab_id,
            factor: clamped,
        });
        self.wake();
        clamped
    }

    pub fn zoom_in(&self, tab_id: u64) -> f64 {
        let cur = self.tab(tab_id).map(|t| t.zoom).unwrap_or(1.0);
        self.set_zoom(tab_id, zoom_step_in(cur))
    }

    pub fn zoom_out(&self, tab_id: u64) -> f64 {
        let cur = self.tab(tab_id).map(|t| t.zoom).unwrap_or(1.0);
        self.set_zoom(tab_id, zoom_step_out(cur))
    }

    pub fn zoom_reset(&self, tab_id: u64) -> f64 {
        self.set_zoom(tab_id, 1.0)
    }

    pub fn resize(&self, tab_id: u64, width_pt: f32, height_pt: f32, scale: f32) {
        let w = width_pt.max(1.0);
        let h = height_pt.max(1.0);
        let s = scale.clamp(1.0, 4.0);
        let changed = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            guard.last_viewport = ((w, h), s);
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                let diff = (tab.viewport_pt.0 - w).abs() > 0.5
                    || (tab.viewport_pt.1 - h).abs() > 0.5
                    || (tab.scale - s).abs() > 0.01;
                if diff {
                    tab.viewport_pt = (w, h);
                    tab.scale = s;
                }
                diff
            } else {
                false
            }
        };
        if changed {
            self.send(HostMsg::Resize {
                tab_id,
                width_pt: w,
                height_pt: h,
                scale: s,
            });
        }
    }

    pub fn set_device_emulation(&self, tab_id: u64, device: Option<Device>) {
        let scale = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.device = device.clone();
                tab.scale
            } else {
                guard.last_viewport.1
            }
        };
        self.send(HostMsg::Emulate {
            tab_id,
            device,
            scale,
        });
        self.wake();
    }

    pub fn send_mouse_move(&self, tab_id: u64, x: f32, y: f32, mods: u8, leave: bool) {
        self.send(HostMsg::MouseMove {
            tab_id,
            x,
            y,
            mods,
            leave,
        });
    }

    pub fn send_mouse_button(
        &self,
        tab_id: u64,
        x: f32,
        y: f32,
        button: PointerBtn,
        up: bool,
        clicks: u32,
        mods: u8,
    ) {
        self.send(HostMsg::MouseButton {
            tab_id,
            x,
            y,
            button,
            up,
            clicks,
            mods,
        });
    }

    pub fn send_wheel(&self, tab_id: u64, x: f32, y: f32, dx: f32, dy: f32, mods: u8) {
        self.send(HostMsg::Wheel {
            tab_id,
            x,
            y,
            dx,
            dy,
            mods,
        });
    }

    pub fn send_key(
        &self,
        tab_id: u64,
        down: bool,
        text: Option<String>,
        named: Option<String>,
        mods: u8,
    ) {
        self.send(HostMsg::Key {
            tab_id,
            down,
            text,
            named,
            mods,
        });
    }

    pub fn send_ime(&self, tab_id: u64, commit: Option<String>, preedit: Option<String>) {
        self.send(HostMsg::Ime {
            tab_id,
            commit,
            preedit,
        });
    }

    pub fn copy_selection(&self, tab_id: u64, cut: bool) {
        self.send(HostMsg::CopySelection { tab_id, cut });
    }

    pub fn paste_text(&self, tab_id: u64, text: String) {
        self.send(HostMsg::PasteText { tab_id, text });
    }

    pub fn set_inspect(&self, tab_id: u64, enabled: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.inspecting = enabled;
            }
        }
        self.send(HostMsg::SetInspect { tab_id, enabled });
        self.wake();
    }

    pub fn find(&self, tab_id: u64, query: &str, forward: bool, find_next: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.find.step(FindEvent::Open);
                if tab.find.query() != query {
                    tab.find.step(FindEvent::Query(query.to_owned()));
                }
                if !query.is_empty() {
                    tab.find.step(FindEvent::Issued);
                }
            }
        }
        if query.is_empty() {
            self.send(HostMsg::StopFind {
                tab_id,
                clear_selection: true,
            });
        } else {
            self.send(HostMsg::Find {
                tab_id,
                query: query.to_owned(),
                forward,
                match_case: false,
                find_next,
                user_initiated: true,
            });
        }
        self.wake();
    }

    pub fn stop_find(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.find.step(FindEvent::Close);
            }
        }
        self.send(HostMsg::StopFind {
            tab_id,
            clear_selection: true,
        });
        self.wake();
    }

    pub fn step_site_info(&self, tab_id: u64, event: SiteInfoEvent) -> Vec<SiteInfoEffect> {
        let effects = {
            let Ok(mut guard) = self.inner.lock() else {
                return Vec::new();
            };
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return Vec::new();
            };
            tab.site_info.step(event)
        };
        self.wake();
        effects
    }

    pub fn run_context_menu_action(
        &self,
        tab_id: u64,
        menu_id: u64,
        action: Option<ContextMenuCommand>,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.context_menu = None;
            }
        }
        self.send(HostMsg::ContextMenuAction {
            tab_id,
            id: menu_id,
            action,
        });
        self.wake();
    }

    pub fn answer_dialog(&self, tab_id: u64, id: u64, accept: bool, text: String, stop: bool) {
        let replies = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return;
            };
            if !tab.prompts.dialog.armed() {
                return;
            }
            tab.prompts
                .dialog
                .answer(id, accept, text, stop, Instant::now())
        };
        for (did, acc, reply) in replies {
            self.send(HostMsg::AnswerDialog {
                tab_id,
                id: did,
                accept: acc,
                text: reply,
            });
        }
        self.wake();
    }

    pub fn answer_permission(&self, tab_id: u64, id: u64, decision: PermissionDecision) {
        let (ids, allow, dismiss, persist) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let Some(tab_idx) = guard.tabs.iter().position(|t| t.id == tab_id) else {
                return;
            };
            if decision != PermissionDecision::Dismiss && !guard.tabs[tab_idx].prompts.permission.armed() {
                return;
            }
            let Some((item, ids)) = guard.tabs[tab_idx]
                .prompts
                .permission
                .take_active(id, Instant::now())
            else {
                return;
            };
            let scope = PermissionScope::from_context(&guard.tabs[tab_idx].context);
            let is_profile = matches!(scope, PermissionScope::Profile);
            let (allow, dismiss, persist) = match decision {
                PermissionDecision::AllowOnce => {
                    for &k in &item.request.kinds {
                        guard.tabs[tab_idx]
                            .prompts
                            .visit_permissions
                            .insert((item.request.origin.clone(), k), SiteSetting::Allow);
                    }
                    (true, false, false)
                }
                PermissionDecision::AllowAlways => {
                    for &k in &item.request.kinds {
                        guard.site_permissions.set_scoped(
                            &scope,
                            item.request.origin.clone(),
                            k,
                            SiteSetting::Allow,
                        );
                    }
                    (true, false, is_profile)
                }
                PermissionDecision::BlockOnce => {
                    for &k in &item.request.kinds {
                        guard.tabs[tab_idx]
                            .prompts
                            .visit_permissions
                            .insert((item.request.origin.clone(), k), SiteSetting::Block);
                    }
                    (false, true, false)
                }
                PermissionDecision::BlockAlways => {
                    for &k in &item.request.kinds {
                        guard.site_permissions.set_scoped(
                            &scope,
                            item.request.origin.clone(),
                            k,
                            SiteSetting::Block,
                        );
                    }
                    (false, !is_profile, is_profile)
                }
                PermissionDecision::Dismiss => (false, true, false),
            };
            (ids, allow, dismiss, persist)
        };
        for rid in ids {
            self.send(HostMsg::AnswerPermission {
                tab_id,
                id: rid,
                allow,
                dismiss,
                persist,
            });
        }
        self.wake();
    }

    pub fn answer_auth(
        &self,
        tab_id: u64,
        id: u64,
        username: Option<String>,
        password: Option<String>,
    ) {
        let ids = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return;
            };
            if username.is_some() && !tab.prompts.auth.armed() {
                return;
            }
            let Some((item, ids)) = tab.prompts.auth.take_active(id, Instant::now()) else {
                return;
            };
            if username.is_none() {
                tab.prompts.auth_dismissed.insert(item.key);
            }
            ids
        };
        for rid in ids {
            self.send(HostMsg::AnswerAuth {
                tab_id,
                id: rid,
                username: username.clone(),
                password: password.clone(),
            });
        }
        self.wake();
    }

    pub fn take_blocked_popup_url(&self, tab_id: u64) -> Option<String> {
        let out = self.inner.lock().ok().and_then(|mut g| {
            g.tabs
                .iter_mut()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.prompts.popup.take_url_if_armed(Instant::now()))
        });
        if out.is_some() {
            self.wake();
        }
        out
    }

    pub fn dismiss_blocked_popup(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.prompts.popup.dismiss();
            }
        }
        self.wake();
    }

    pub fn dismiss_refusal(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.prompts.refusal = None;
            }
        }
        self.wake();
    }

    pub fn recent_history(&self, limit: usize) -> Vec<crate::engine::history::HistoryVisit> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.history.as_ref().map(|h| h.recent(limit)))
            .unwrap_or_default()
    }

    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
    ) -> Vec<crate::engine::history::HistoryVisit> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.history.as_ref().map(|h| h.search(query, limit)))
            .unwrap_or_default()
    }

    pub fn forget_history(&self, url: &str) -> bool {
        let removed = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.history.as_ref().map(|h| h.forget(url)))
            .unwrap_or(false);
        if removed {
            self.wake();
        }
        removed
    }

    pub fn clear_history(&self) -> bool {
        let cleared = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.history.as_ref().map(|h| h.clear_all()))
            .unwrap_or(false);
        if cleared {
            self.wake();
        }
        cleared
    }

    pub fn site_permissions_for_origin(&self, origin: &str) -> Vec<(PermissionKind, SiteSetting)> {
        self.inner
            .lock()
            .ok()
            .map(|g| {
                g.site_permissions
                    .list_for_origin(origin)
                    .into_iter()
                    .map(|d| (d.permission, d.setting))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn reset_site_permission(&self, origin: &str, kind: PermissionKind) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.site_permissions.remove(origin, kind);
        }
        self.send(HostMsg::ResetPermission {
            origin: origin.to_owned(),
            kind,
        });
        self.wake();
    }

    /// Sends a CDP call over the CEF engine socket and awaits its correlated response.
    pub async fn send_cdp_async(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let use_typed = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            guard
                .pending_requests
                .insert(request_id, PendingRequest::Cdp(tx));
            guard.caps.agent_tools
        };

        let sent = if use_typed {
            self.send(HostMsg::TypedCdpCall {
                tab_id,
                request_id,
                method: method.to_owned(),
                params,
                session_id: None,
                frame_id: None,
            })
        } else {
            self.send(HostMsg::CdpCall {
                tab_id,
                request_id,
                method: method.to_owned(),
                params,
                session_id: None,
            })
        };
        if !sent {
            if let Ok(mut g) = self.inner.lock() {
                g.pending_requests.remove(&request_id);
            }
            return Err("failed sending CDP call to CEF browser engine".to_string());
        }

        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("CDP response channel closed".to_string()),
            Err(_) => {
                if let Ok(mut g) = self.inner.lock() {
                    g.pending_requests.remove(&request_id);
                }
                Err(format!("CDP call '{method}' timed out after 30s"))
            }
        }
    }

    pub async fn query_site_cookies_async(&self, tab_id: u64) -> Result<usize, String> {
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            guard
                .pending_requests
                .insert(request_id, PendingRequest::SiteCookies(tx));
        }
        if !self.send(HostMsg::SiteCookies { tab_id, request_id }) {
            return Err("failed sending SiteCookies".to_string());
        }
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .map_err(|_| "SiteCookies timed out".to_string())?
            .map_err(|_| "SiteCookies channel dropped".to_string())?
    }

    pub async fn clear_site_async(&self, tab_id: u64) -> Result<bool, String> {
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            guard
                .pending_requests
                .insert(request_id, PendingRequest::ProfileAction(tx));
        }
        if !self.send(HostMsg::ClearSite { tab_id, request_id }) {
            return Err("failed sending ClearSite".to_string());
        }
        tokio::time::timeout(Duration::from_secs(35), rx)
            .await
            .map_err(|_| "ClearSite timed out".to_string())?
            .map_err(|_| "ClearSite channel dropped".to_string())?
    }

    pub async fn clear_site_cache_async(&self, tab_id: u64) -> Result<bool, String> {
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            guard
                .pending_requests
                .insert(request_id, PendingRequest::ProfileAction(tx));
        }
        if !self.send(HostMsg::ClearSiteCache { tab_id, request_id }) {
            return Err("failed sending ClearSiteCache".to_string());
        }
        tokio::time::timeout(Duration::from_secs(35), rx)
            .await
            .map_err(|_| "ClearSiteCache timed out".to_string())?
            .map_err(|_| "ClearSiteCache channel dropped".to_string())?
    }

    pub async fn list_profile_cookies_async(&self) -> Result<Vec<WireCookie>, String> {
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            guard
                .pending_requests
                .insert(request_id, PendingRequest::ProfileCookies(tx));
        }
        if !self.send(HostMsg::ProfileCookiesList {
            request_id,
            partition: None,
        }) {
            return Err("failed sending ProfileCookiesList".to_string());
        }
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| "ProfileCookiesList timed out".to_string())?
            .map_err(|_| "ProfileCookiesList channel dropped".to_string())?
    }

    pub async fn import_profile_cookies_async(
        &self,
        cookies: Vec<WireCookie>,
    ) -> Result<u32, String> {
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            guard
                .pending_requests
                .insert(request_id, PendingRequest::ProfileCookiesImported(tx));
        }
        if !self.send(HostMsg::ProfileCookiesSet {
            request_id,
            partition: None,
            cookies,
        }) {
            return Err("failed sending ProfileCookiesSet".to_string());
        }
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| "ProfileCookiesSet timed out".to_string())?
            .map_err(|_| "ProfileCookiesSet channel dropped".to_string())?
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Relaxed);
        let conn = self.inner.lock().ok().and_then(|mut g| g.conn.take());
        if let Some(mut handle) = conn {
            let _ = handle.outbox.send(HostMsg::Shutdown);
            if let Some(ref mut child) = handle.child {
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_file(&handle.sock_path);
        }
    }
}

impl Drop for CefEngineHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_engine_process(
    installed: &InstalledEngine,
    sock_path: &Path,
    profile_dir: &Path,
) -> Result<Child, Fault> {
    let mut cmd = Command::new(&installed.executable);
    cmd.arg("--socket")
        .arg(sock_path)
        .env(ENV_ENGINE_PROFILE, profile_dir)
        .env("OPENCODE_BROWSER_PROFILE", profile_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        if let Some(parent) = installed.executable.parent() {
            let existing = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
            let mut val = parent.as_os_str().to_os_string();
            if !existing.is_empty() {
                val.push(":");
                val.push(existing);
            }
            cmd.env("LD_LIBRARY_PATH", val);
        }
    }
    cmd.spawn()
        .map_err(|e| Fault::Launch(format!("spawn {}: {e}", installed.executable.display())))
}

fn connect_unix_socket_with_retry(
    sock_path: &Path,
    timeout: Duration,
) -> Result<UnixStream, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(sock_path) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "connect browser engine socket '{}': {err}",
                        sock_path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}
