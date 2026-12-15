use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::{extract_api_error, percent_encode_rfc3986};
use base64::Engine as _;
use fabushi_remote_engine::accessibility::AccessibilityEngine;
use fabushi_remote_engine::audio::{AudioPipeline, RemoteSpeakerMuteGuard};
use fabushi_remote_engine::capture::{AdaptiveCaptureRequest, CaptureFormat, ScreenCaptureEngine};
use fabushi_remote_engine::clipboard::ClipboardSyncEngine;
use fabushi_remote_engine::control_lease::{
    ControlHubEvent, PreemptionToken, RemoteControlHub, is_local_in_process_session,
};
use fabushi_remote_engine::cua_runtime::{
    FabushiCuaRuntime, HumanTakeoverInputRequest, HumanTakeoverInputResult,
    TargetedActionRequest, WindowStateRequest,
};
use fabushi_remote_engine::display_privacy::DisplayPrivacyManager;
use fabushi_remote_engine::draw_overlay_bridge::{
    NativeDrawKind, NativeDrawOverlayState, NativeDrawPrimitive,
};
use fabushi_remote_engine::error::RemoteEngineError;
use fabushi_remote_engine::file_transfer::{
    DEFAULT_CHUNK_SIZE, FileChunkFrame, FileTransferManager, MAX_TRANSFER_BYTES,
};
use fabushi_remote_engine::input::{
    KeyboardActionParams, MouseActionParams, NativeInputEngine, effective_logical_dimensions,
    map_normalized_to_display,
};
use fabushi_remote_engine::input_arbiter::{
    ArbiterMode, HumanInputArbiterSnapshot, PointerTolerance,
};
use fabushi_remote_engine::power::PowerManager;
use fabushi_remote_engine::terminal::PtyMuxServer;
use fabushi_remote_engine::verify_state::VerifyStateRequest;
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, AppInfoDto, ApproveComputerCommandRequest, BotComputerProfileDto,
    ComputerListResponse, ComputerNodeDto, CuaDrawItemDto, CuaDrawRequestDto, CuaFusionStateDto,
    CuaInstantRequestDto, CuaInstantResponseDto, CuaInteractionModeDto, CuaModeUpdateRequestDto,
    HostCapabilitiesDto, PendingComputerCommandDto, PointerToleranceDto,
    RegisterLocalComputerRequest, RemoteComputerCommandRequest, RemoteComputerCommandResult,
    RemoteComputerOp, UpdateBotComputerRequest, UpdateComputerPolicyRequest,
    UpsertCloudComputerRequest, VerifyStateResultDto, WindowInfoDto, WindowStateSnapshotDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    AssistAllowRequest, AssistSetCodeRequest, AssistStartRequest, AssistStartResponse,
    ClipboardPayloadDto, FileConflictPolicy, McpOAuthGrantsResponse, RemoteAssistConfigDto,
    RemoteAssistRespondRequest, RemoteAuditListResponse, RemoteSessionDisconnectRequest,
    RemoteSessionTelemetryDto, RemoteSessionsResponse,
};
use gpui_telegram_proto::tailnet_contracts::{
    TailnetNetMap, TailnetRegisterRequest, TailnetStunResponse,
};
use parking_lot::Mutex;
use reqwest::Method;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{broadcast, watch};

const MAX_LOCAL_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_SHELL_TIMEOUT_MS: u64 = 20_000;
const MAX_SHELL_TIMEOUT_MS: u64 = 300_000;
const CUA_READ_OP_TIMEOUT: Duration = Duration::from_secs(12);
const CUA_WINDOW_STATE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_LIST_DIR_ENTRIES: usize = 5_000;
const MAX_FILE_CHUNK_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILE_OFFSET_BYTES: u64 = MAX_TRANSFER_BYTES;

/// Identifies whether a computer operation originates from the local Desktop machine itself
/// (in-process local AI bot or local CLI) or from an external remote-control caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalOpOrigin {
    /// Local Desktop AI bot running in-process on this machine.
    LocalAi,
    /// Local `fabushi` CLI invoking this machine via local Unix IPC.
    LocalCli,
    /// External/inbound remote control (another device via Tailnet P2P/DERP, Remote Assist guest,
    /// server-relayed command, or external Official MCP client).
    RemoteInbound,
}

/// Wire payload for `POST /api/v1/fabushi/remote/webrtc/signal` (and legacy `/api/v1/remote/webrtc/signal`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RemoteWebRtcSignalRequest {
    pub sender_device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub frame: serde_json::Value,
}

fn resolve_transfers_state_dir() -> PathBuf {
    if let Ok(home) = std::env::var("FABUSHI_HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("transfers");
        }
    }
    if let Some(home) = gpui_telegram_core::shell_env::user_home_dir() {
        return home.join(".fabushi").join("transfers");
    }
    std::env::temp_dir().join("fabushi-transfers")
}

/// Shared local computer & remote-control engine instances powered by `fabushi_remote_engine`.
///
/// Maintains strictly separated policy/kill-switch planes for:
/// 1. **Local AI control** (`local_ai_control_enabled`, `local_ai_cancel_epoch`) — never locked out
///    by remote-control switches, remote disconnect-all, or account boundary teardown.
/// 2. **Inbound remote control** (`remote_control_enabled`, `kill_switch_engaged`, `kill_switch_epoch`)
///    — gates all external devices, Remote Assist guests, and external MCP/server-relayed commands.
pub struct LocalRemoteEngine {
    pub hub: Arc<RemoteControlHub>,
    pub pty_mux: Arc<PtyMuxServer>,
    pub capture: Arc<ScreenCaptureEngine>,
    pub input: Arc<NativeInputEngine>,
    pub clipboard: Arc<ClipboardSyncEngine>,
    pub display_privacy: Arc<DisplayPrivacyManager>,
    pub accessibility: Arc<AccessibilityEngine>,
    pub cua_runtime: Arc<FabushiCuaRuntime>,
    pub audio: Arc<AudioPipeline>,
    pub file_transfers: Arc<FileTransferManager>,
    relative_mouse_active: AtomicBool,
    local_ai_control_enabled: AtomicBool,
    local_ai_cancel_epoch: AtomicU64,
    local_ai_cancel_tx: watch::Sender<u64>,
    remote_control_enabled: AtomicBool,
    kill_switch_engaged: AtomicBool,
    kill_switch_epoch: AtomicU64,
    hub_events_rx: Mutex<broadcast::Receiver<ControlHubEvent>>,
    ephemeral_lease_refs: Mutex<HashMap<String, usize>>,
    speaker_mute_guard: Mutex<Option<RemoteSpeakerMuteGuard>>,
}

impl LocalRemoteEngine {
    fn new_shared() -> Self {
        let hub = RemoteControlHub::shared();
        let hub_events_rx = Mutex::new(hub.subscribe_events());
        let initial_ks_epoch = hub.last_kill_switch_epoch();
        let (local_ai_cancel_tx, _) = watch::channel(0u64);
        let transfers_dir = resolve_transfers_state_dir();
        let file_transfers = FileTransferManager::new(transfers_dir.clone()).unwrap_or_else(|_| {
            let fallback = std::env::temp_dir().join("fabushi-transfers-fallback");
            FileTransferManager::new(fallback)
                .expect("Failed to initialize fallback FileTransferManager")
        });
        let capture = Arc::new(ScreenCaptureEngine::new());
        let input = Arc::new(NativeInputEngine::new());
        let accessibility = Arc::new(AccessibilityEngine);
        let cua_runtime = Arc::new(FabushiCuaRuntime::new(
            Arc::clone(&hub),
            Arc::clone(&accessibility),
            Arc::clone(&capture),
            Arc::clone(&input),
        ));
        Self {
            hub,
            pty_mux: Arc::new(PtyMuxServer::new()),
            capture,
            input,
            clipboard: Arc::new(ClipboardSyncEngine::new(format!(
                "host-{}",
                std::process::id()
            ))),
            display_privacy: Arc::new(DisplayPrivacyManager::new()),
            accessibility,
            cua_runtime,
            audio: Arc::new(AudioPipeline::new()),
            file_transfers: Arc::new(file_transfers),
            relative_mouse_active: AtomicBool::new(false),
            local_ai_control_enabled: AtomicBool::new(true),
            local_ai_cancel_epoch: AtomicU64::new(0),
            local_ai_cancel_tx,
            remote_control_enabled: AtomicBool::new(true),
            kill_switch_engaged: AtomicBool::new(false),
            kill_switch_epoch: AtomicU64::new(initial_ks_epoch),
            hub_events_rx,
            ephemeral_lease_refs: Mutex::new(HashMap::new()),
            speaker_mute_guard: Mutex::new(None),
        }
    }

    /// Returns whether local in-process Desktop AI bots are permitted to control this computer.
    pub fn is_local_ai_control_enabled(&self) -> bool {
        self.local_ai_control_enabled.load(Ordering::Acquire)
    }

    /// Enables or pauses local in-process Desktop AI computer control independently of remote control.
    pub fn set_local_ai_control_enabled(&self, enabled: bool) {
        self.local_ai_control_enabled
            .store(enabled, Ordering::Release);
        if !enabled {
            let next = self.local_ai_cancel_epoch.fetch_add(1, Ordering::SeqCst) + 1;
            self.local_ai_cancel_tx.send_replace(next);
            let _ = self.input.release_all_modifiers();
        }
    }

    /// Aborts any currently running local AI desktop commands without permanently disabling local AI.
    pub fn stop_local_ai_actions(&self) {
        let next = self.local_ai_cancel_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.local_ai_cancel_tx.send_replace(next);
        let _ = self.input.release_all_modifiers();
    }

    fn subscribe_local_ai_cancel(&self) -> (u64, watch::Receiver<u64>) {
        let rx = self.local_ai_cancel_tx.subscribe();
        let epoch = *rx.borrow();
        (epoch, rx)
    }

    /// Drains any pending `RemoteControlHub` lifecycle events so remote kill-switch invocations
    /// (`hub.disconnect_all()`) immediately halt all P2P, DERP, WebRTC, MCP, and HTTP remote commands.
    pub fn poll_kill_switch_events(&self) {
        let mut need_release_modifiers = false;
        let mut need_clear_cua = false;
        let mut sessions_to_leave: Vec<String> = Vec::new();
        {
            let mut rx = self.hub_events_rx.lock();
            loop {
                match rx.try_recv() {
                    Ok(ControlHubEvent::AllDisconnected { override_epoch, .. }) => {
                        self.kill_switch_epoch
                            .store(override_epoch, Ordering::Release);
                        self.kill_switch_engaged.store(true, Ordering::Release);
                        need_release_modifiers = true;
                        need_clear_cua = true;
                    }
                    Ok(ControlHubEvent::SessionStarted(dto)) => {
                        // Only genuine external remote sessions while remote control is enabled may
                        // clear a prior remote kill-switch latch; local CLI/AI ops must NEVER
                        // silently unlatch the remote kill switch.
                        if !is_local_in_process_session(&dto) && self.is_remote_control_enabled() {
                            self.kill_switch_engaged.store(false, Ordering::Release);
                        }
                    }
                    Ok(ControlHubEvent::SessionDisconnected { session_id }) => {
                        if !session_id.contains("-ipc-") {
                            need_release_modifiers = true;
                        }
                        sessions_to_leave.push(session_id);
                    }
                    Ok(ControlHubEvent::SessionUpdated(_)) => {}
                    Ok(ControlHubEvent::HumanInputYielded { .. }) => {
                        let next = self.local_ai_cancel_epoch.fetch_add(1, Ordering::SeqCst) + 1;
                        self.local_ai_cancel_tx.send_replace(next);
                        need_release_modifiers = true;
                    }
                    Err(broadcast::error::TryRecvError::Lagged(_)) => {
                        // Only engage kill switch on lag if an explicit `disconnect_all()` epoch
                        // bump occurred since our last observed kill-switch epoch.
                        let ks_epoch = self.hub.last_kill_switch_epoch();
                        if ks_epoch > self.kill_switch_epoch.load(Ordering::Acquire) {
                            self.kill_switch_epoch.store(ks_epoch, Ordering::Release);
                            self.kill_switch_engaged.store(true, Ordering::Release);
                            need_release_modifiers = true;
                            need_clear_cua = true;
                        }
                    }
                    Err(broadcast::error::TryRecvError::Empty)
                    | Err(broadcast::error::TryRecvError::Closed) => break,
                }
            }
        }
        if need_clear_cua {
            self.cua_runtime.clear_all_sessions();
            self.speaker_mute_guard.lock().take();
        } else {
            for sid in sessions_to_leave {
                self.cua_runtime.leave_session(&sid);
            }
        }
        if need_release_modifiers {
            let _ = self.input.release_all_modifiers();
        }
    }

    pub fn set_remote_control_enabled(&self, enabled: bool) {
        self.remote_control_enabled.store(enabled, Ordering::Release);
        if !enabled {
            let _ = self.hub.disconnect_all();
            self.poll_kill_switch_events();
            self.kill_switch_epoch
                .store(self.hub.last_kill_switch_epoch(), Ordering::Release);
            self.kill_switch_engaged.store(true, Ordering::Release);
            let _ = self.input.release_all_modifiers();
            self.speaker_mute_guard.lock().take();
        } else {
            // Drain any stale `AllDisconnected` events BEFORE clearing the latch.
            self.poll_kill_switch_events();
            self.kill_switch_epoch
                .store(self.hub.last_kill_switch_epoch(), Ordering::Release);
            self.kill_switch_engaged.store(false, Ordering::Release);
        }
    }

    pub fn is_remote_control_enabled(&self) -> bool {
        self.remote_control_enabled.load(Ordering::Acquire)
    }

    pub fn is_kill_switch_engaged(&self) -> bool {
        self.poll_kill_switch_events();
        self.kill_switch_engaged.load(Ordering::Acquire)
    }

    pub fn engage_kill_switch(&self) {
        let _ = self.hub.disconnect_all();
        self.poll_kill_switch_events();
        self.kill_switch_epoch
            .store(self.hub.last_kill_switch_epoch(), Ordering::Release);
        self.kill_switch_engaged.store(true, Ordering::Release);
        let _ = self.input.release_all_modifiers();
        self.speaker_mute_guard.lock().take();
    }

    pub fn reset_kill_switch(&self) {
        self.poll_kill_switch_events();
        self.kill_switch_epoch
            .store(self.hub.last_kill_switch_epoch(), Ordering::Release);
        self.kill_switch_engaged.store(false, Ordering::Release);
        self.remote_control_enabled.store(true, Ordering::Release);
    }

    /// Transitions relative-mouse mode ONLY when state actually changes, avoiding unnecessary
    /// `CGAssociateMouseAndMouseCursorPosition` calls on normal absolute pointer events.
    fn sync_relative_mouse_mode(&self, desired_relative: bool) -> Result<(), String> {
        let current = self.relative_mouse_active.load(Ordering::Acquire);
        if current == desired_relative {
            return Ok(());
        }
        self.input
            .set_relative_mouse(desired_relative)
            .map_err(|e| e.to_string())?;
        self.relative_mouse_active
            .store(desired_relative, Ordering::Release);
        Ok(())
    }
}

/// Returns the process-wide `LocalRemoteEngine` singleton shared across `gpui_telegram_client`
/// and `gpui_telegram_desktop` IPC / UI runtime.
pub fn shared_remote_engine() -> &'static LocalRemoteEngine {
    static ENGINE: OnceLock<LocalRemoteEngine> = OnceLock::new();
    ENGINE.get_or_init(LocalRemoteEngine::new_shared)
}

fn sanitize_hostname_candidate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    Some(trimmed.to_string())
}

/// Detects the current host's hostname cleanly via macOS `scutil`, `gethostname`, or env fallback,
/// rejecting raw IP strings as hostnames. Cached for the lifetime of the process via `OnceLock`
/// on macOS to eliminate periodic `scutil` subprocess forks from background heartbeats.
pub fn detect_local_hostname() -> String {
    #[cfg(target_os = "macos")]
    if std::env::var_os("GPUI_OFFLINE_TEST").is_none() && !cfg!(test) {
        static HOSTNAME_CACHE: OnceLock<Option<String>> = OnceLock::new();
        if let Some(cached) = HOSTNAME_CACHE.get_or_init(|| {
            for key in ["ComputerName", "LocalHostName"] {
                if let Ok(output) = std::process::Command::new("scutil")
                    .args(["--get", key])
                    .output()
                {
                    if output.status.success() {
                        if let Ok(raw) = std::str::from_utf8(&output.stdout) {
                            if let Some(clean) = sanitize_hostname_candidate(raw) {
                                return Some(clean);
                            }
                        }
                    }
                }
            }
            None
        }) {
            return cached.clone();
        }
    }

    #[allow(unused_mut)]
    let mut saw_ip_hostname = false;
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(name) = std::str::from_utf8(&buf[..end]) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    if trimmed.parse::<std::net::IpAddr>().is_ok() {
                        saw_ip_hostname = true;
                    } else {
                        return trimmed.to_string();
                    }
                }
            }
        }
    }

    for var in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(var) {
            if let Some(clean) = sanitize_hostname_candidate(&val) {
                return clean;
            }
        }
    }

    if cfg!(target_os = "macos") && saw_ip_hostname {
        return format!("Mac ({})", std::env::consts::ARCH);
    }

    "localhost".to_string()
}

fn is_ignored_interface_name(if_name: &str) -> bool {
    let lower = if_name.to_ascii_lowercase();
    const IGNORED_PREFIXES: &[&str] = &[
        "lo", "utun", "tun", "tap", "docker", "br-", "veth", "bridge", "awdl", "llw", "vmnet",
        "vboxnet",
    ];
    IGNORED_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_invalid_or_virtual_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_unspecified()
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 224
}

fn is_docker_bridge_172(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 172 && (o[1] == 17 || o[1] == 18)
}

fn is_cgnat_100(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

fn is_preferred_lan_rfc1918(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    (o[0] == 192 && o[1] == 168) || o[0] == 10
}

fn is_clean_rfc1918(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    is_preferred_lan_rfc1918(ip)
        || (o[0] == 172 && (16..=31).contains(&o[1]) && o[1] != 17 && o[1] != 18)
}

fn is_primary_physical_iface(if_name: &str) -> bool {
    let lower = if_name.to_ascii_lowercase();
    lower.starts_with("en")
        || lower.starts_with("eth")
        || lower.starts_with("wlan")
        || lower.starts_with("wl")
}

/// Detects real LAN IPv4 addresses sorted by physical NIC & RFC1918 priority,
/// filtering out down/loopback/tunnel/bridge interfaces and fake-IP/link-local ranges.
pub fn detect_real_lan_ips() -> Vec<String> {
    #[allow(unused_mut)]
    let mut candidates: Vec<(u8, String, std::net::Ipv4Addr)> = Vec::new();

    #[cfg(unix)]
    {
        struct IfAddrsGuard(*mut libc::ifaddrs);
        impl Drop for IfAddrsGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { libc::freeifaddrs(self.0) };
                }
            }
        }

        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        let rc = unsafe { libc::getifaddrs(&mut ifap) };
        if rc == 0 && !ifap.is_null() {
            let _guard = IfAddrsGuard(ifap);
            let mut cur = ifap;
            while !cur.is_null() {
                let ifa = unsafe { &*cur };
                cur = ifa.ifa_next;

                let is_up = (ifa.ifa_flags as u64) & (libc::IFF_UP as u64) != 0;
                let is_loopback = (ifa.ifa_flags as u64) & (libc::IFF_LOOPBACK as u64) != 0;
                if !is_up || is_loopback || ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                    continue;
                }

                let if_name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }
                    .to_string_lossy()
                    .into_owned();
                if is_ignored_interface_name(&if_name) {
                    continue;
                }

                let sa = unsafe { std::ptr::read_unaligned(ifa.ifa_addr) };
                if sa.sa_family as i32 != libc::AF_INET {
                    continue;
                }

                let sin =
                    unsafe { std::ptr::read_unaligned(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ipv4 = std::net::Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
                if is_invalid_or_virtual_lan_ipv4(ipv4) {
                    continue;
                }

                let primary_nic = is_primary_physical_iface(&if_name);
                let tier = if primary_nic && is_preferred_lan_rfc1918(ipv4) {
                    0
                } else if primary_nic && is_clean_rfc1918(ipv4) {
                    1
                } else if is_clean_rfc1918(ipv4) {
                    2
                } else if primary_nic && !is_docker_bridge_172(ipv4) && !is_cgnat_100(ipv4) {
                    3
                } else if !is_docker_bridge_172(ipv4) && !is_cgnat_100(ipv4) {
                    4
                } else if is_cgnat_100(ipv4) {
                    5
                } else {
                    6
                };

                candidates.push((tier, if_name, ipv4));
            }
        }
    }

    if candidates
        .iter()
        .any(|(_, _, ip)| is_preferred_lan_rfc1918(*ip))
    {
        candidates.retain(|(_, _, ip)| !is_docker_bridge_172(*ip));
    }

    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut out = Vec::new();
    for (_, _, ip) in candidates {
        let s = ip.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }

    if out.is_empty() {
        if let Ok(addr) = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|sock| {
            sock.connect("8.8.8.8:80")?;
            sock.local_addr()
        }) {
            if let std::net::IpAddr::V4(ipv4) = addr.ip() {
                if !is_invalid_or_virtual_lan_ipv4(ipv4) {
                    out.push(ipv4.to_string());
                }
            }
        }
    }

    out
}

const DISPLAY_RESOLUTION_CACHE_TTL: Duration = Duration::from_secs(300);

fn primary_display_resolution_cache() -> &'static Mutex<Option<(Instant, String)>> {
    static RES_CACHE: OnceLock<Mutex<Option<(Instant, String)>>> = OnceLock::new();
    RES_CACHE.get_or_init(|| Mutex::new(None))
}

/// Invalidates the cached primary display resolution so the next host-info probe queries `list_displays()`.
pub fn invalidate_cached_primary_display_resolution() {
    *primary_display_resolution_cache().lock() = None;
}

fn detect_real_primary_display_resolution() -> String {
    for var in ["FABUSHI_SCREEN_RESOLUTION", "GPUI_SCREEN_RESOLUTION"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    let cache = primary_display_resolution_cache();
    if !cfg!(test) {
        let guard = cache.lock();
        if let Some((ts, ref cached)) = *guard {
            if ts.elapsed() < DISPLAY_RESOLUTION_CACHE_TTL && !cached.is_empty() {
                return cached.clone();
            }
        }
    }

    let detected = shared_remote_engine()
        .capture
        .list_displays()
        .ok()
        .and_then(|displays| {
            let primary = displays
                .iter()
                .find(|d| d.is_primary)
                .or_else(|| displays.first())?;
            if primary.width > 0 && primary.height > 0 {
                Some(format!("{}x{}", primary.width, primary.height))
            } else {
                let (lw, lh) = effective_logical_dimensions(primary);
                (lw > 0 && lh > 0).then(|| format!("{lw}x{lh}"))
            }
        })
        .unwrap_or_else(|| "unknown".to_string());

    if !cfg!(test) && detected != "unknown" {
        *cache.lock() = Some((Instant::now(), detected.clone()));
    }
    detected
}

/// Detects `(ip_address, os_name, resolution)` for the local host machine using real display
/// enumeration from `ScreenCaptureEngine::list_displays()`.
pub fn detect_local_host_info() -> (String, String, String) {
    let real_ips = detect_real_lan_ips();
    let has_non_bridge_lan = real_ips.iter().any(|ip| {
        ip.parse::<std::net::Ipv4Addr>()
            .map(|v4| !is_docker_bridge_172(v4) && !is_invalid_or_virtual_lan_ipv4(v4))
            .unwrap_or(false)
    });
    let ip = if has_non_bridge_lan {
        real_ips
            .into_iter()
            .find(|s| {
                s.parse::<std::net::Ipv4Addr>()
                    .map(|v4| !is_docker_bridge_172(v4) && !is_invalid_or_virtual_lan_ipv4(v4))
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| "127.0.0.1".to_string())
    } else {
        real_ips
            .into_iter()
            .find(|s| {
                s.parse::<std::net::Ipv4Addr>()
                    .map(|v4| !is_invalid_or_virtual_lan_ipv4(v4))
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| "127.0.0.1".to_string())
    };

    let os_pretty = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    let hostname = detect_local_hostname();
    let os_name = format!("{} {} ({})", os_pretty, std::env::consts::ARCH, hostname);
    let resolution = detect_real_primary_display_resolution();

    (ip, os_name, resolution)
}

pub(crate) fn build_local_register_request(device_id: String) -> RegisterLocalComputerRequest {
    let (ip_address, os_name, resolution) = detect_local_host_info();
    let display_name = detect_local_hostname();
    RegisterLocalComputerRequest {
        device_id,
        display_name,
        ip_address,
        os_name,
        resolution,
    }
}

fn truncate_bytes_lossy(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let lossy = String::from_utf8_lossy(&bytes[..max_bytes]);
    format!("{}\n...[truncated]", lossy)
}

fn hex_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Validates and normalizes a host file path (rejects empty/NUL paths, expands leading `~`,
/// and canonicalizes the existing path or parent directory to prevent symlink confusion).
fn resolve_safe_host_path(raw: &str, must_exist: bool) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("File path must not be empty".to_string());
    }
    if trimmed.bytes().any(|b| b == 0) {
        return Err("File path contains forbidden NUL byte".to_string());
    }
    let expanded = gpui_telegram_core::shell_env::expand_leading_tilde(trimmed);
    let path = PathBuf::from(&expanded);

    if must_exist {
        return std::fs::canonicalize(&path)
            .map_err(|e| format!("Failed to resolve path '{}': {e}", path.display()));
    }

    if path.exists() {
        return std::fs::canonicalize(&path)
            .map_err(|e| format!("Failed to resolve path '{}': {e}", path.display()));
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && parent.exists() {
            let canon_parent = std::fs::canonicalize(parent)
                .map_err(|e| format!("Failed to resolve parent '{}': {e}", parent.display()))?;
            if let Some(file_name) = path.file_name() {
                return Ok(canon_parent.join(file_name));
            }
        }
    }

    Ok(path)
}

/// Reads from an async stream up to `max_bytes + 1` bytes in RAM while draining any excess
/// into a tiny scratch buffer so noisy subprocesses cannot OOM the host or block on full pipes.
async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    let cap = max_bytes.saturating_add(1);
    let mut kept = Vec::with_capacity(cap.min(8192));
    let mut scratch = [0u8; 4096];
    let mut truncated = false;
    loop {
        match reader.read(&mut scratch).await {
            Ok(0) => break,
            Ok(n) => {
                if kept.len() < cap {
                    let take = (cap - kept.len()).min(n);
                    kept.extend_from_slice(&scratch[..take]);
                    if take < n || kept.len() > max_bytes {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    if kept.len() > max_bytes {
        kept.truncate(max_bytes);
        truncated = true;
    }
    (kept, truncated)
}

#[cfg(unix)]
fn kill_process_group(pid: Option<u32>) {
    if let Some(p) = pid {
        if let Ok(pgid) = libc::pid_t::try_from(p) {
            if pgid > 0 {
                unsafe {
                    let _ = libc::killpg(pgid, libc::SIGKILL);
                }
            }
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: Option<u32>) {}

fn remap_single_key_for_host(key: &str, client_os: &str, host_os: &str, enabled: bool) -> String {
    if !enabled || client_os.eq_ignore_ascii_case(host_os) {
        return key.to_string();
    }
    let low = key.trim().to_ascii_lowercase();
    if host_os.eq_ignore_ascii_case("macos") && matches!(low.as_str(), "ctrl" | "control") {
        "cmd".to_string()
    } else if !host_os.eq_ignore_ascii_case("macos")
        && matches!(low.as_str(), "cmd" | "command" | "meta")
    {
        "ctrl".to_string()
    } else {
        key.to_string()
    }
}

fn apply_cua_engine_error(result: &mut RemoteComputerCommandResult, err: RemoteEngineError) {
    result.ok = false;
    result.exit_code = match &err {
        RemoteEngineError::Preempted(_) => 499,
        RemoteEngineError::Timeout(_) => 124,
        RemoteEngineError::NotFound(_) => 404,
        RemoteEngineError::PermissionDenied(_) => 403,
        _ => 1,
    };
    result.stderr = format!("{}: {err}", err.error_code());
}

const COMPLETED_COMMAND_DEDUP_TTL: Duration = Duration::from_secs(60);
const COMPLETED_COMMAND_DEDUP_MAX_ENTRIES: usize = 1_024;

#[derive(Default)]
struct LocalCommandDedupState {
    in_flight: std::collections::HashSet<String>,
    recently_completed: std::collections::HashMap<String, Instant>,
}

impl LocalCommandDedupState {
    fn prune_expired(&mut self, now: Instant) {
        self.recently_completed
            .retain(|_, completed_at| now.saturating_duration_since(*completed_at) < COMPLETED_COMMAND_DEDUP_TTL);
        if self.recently_completed.len() > COMPLETED_COMMAND_DEDUP_MAX_ENTRIES {
            let overflow = self.recently_completed.len() - COMPLETED_COMMAND_DEDUP_MAX_ENTRIES;
            let mut by_age: Vec<(String, Instant)> = self
                .recently_completed
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            by_age.sort_by_key(|(_, ts)| *ts);
            for (k, _) in by_age.into_iter().take(overflow) {
                self.recently_completed.remove(&k);
            }
        }
    }
}

static IN_FLIGHT_COMMAND_IDS: std::sync::LazyLock<Mutex<LocalCommandDedupState>> =
    std::sync::LazyLock::new(|| Mutex::new(LocalCommandDedupState::default()));

/// RAII guard guaranteeing at-most-once local execution per `command_id` across concurrent
/// WebSocket push, Tailnet DERP push, Approve-click fast-path, and HTTP polling fallback.
pub struct InFlightCommandGuard {
    command_id: Option<String>,
}

impl Drop for InFlightCommandGuard {
    fn drop(&mut self) {
        if let Some(id) = self.command_id.take() {
            let now = Instant::now();
            let mut state = IN_FLIGHT_COMMAND_IDS.lock();
            state.in_flight.remove(&id);
            state.recently_completed.insert(id, now);
            state.prune_expired(now);
        }
    }
}

/// Attempts to claim exclusive execution ownership for `command_id`.
/// Returns `None` if `command_id` is currently running or recently completed.
pub fn try_claim_local_command_execution(command_id: &str) -> Option<InFlightCommandGuard> {
    let trimmed = command_id.trim();
    if trimmed.is_empty() {
        return Some(InFlightCommandGuard { command_id: None });
    }
    let now = Instant::now();
    let mut state = IN_FLIGHT_COMMAND_IDS.lock();
    state.prune_expired(now);
    if state.in_flight.contains(trimmed) || state.recently_completed.contains_key(trimmed) {
        return None;
    }
    state.in_flight.insert(trimmed.to_string());
    Some(InFlightCommandGuard {
        command_id: Some(trimmed.to_string()),
    })
}

/// Executes an already-approved [`PendingComputerCommandDto`] locally strictly **at-most-once**.
/// Returns `None` if the command still requires approval or was already claimed/completed by
/// another delivery channel (WS, DERP, Approve-click, or HTTP poll).
pub async fn execute_approved_local_computer_command_once(
    cmd: &PendingComputerCommandDto,
) -> Option<RemoteComputerCommandResult> {
    if cmd.requires_user_approval && !cmd.approved {
        return None;
    }
    let _guard = try_claim_local_command_execution(&cmd.command_id)?;
    let caller = if cmd.caller_label.trim().is_empty() {
        "Fabushi Bot".to_string()
    } else {
        cmd.caller_label.clone()
    };
    Some(
        execute_local_computer_op_with_ai_lease(
            &cmd.node_id,
            &cmd.command_id,
            &caller,
            &cmd.operation,
        )
        .await,
    )
}

fn is_interactive_hid_op(op: &RemoteComputerOp) -> bool {
    matches!(
        op,
        RemoteComputerOp::TargetedAction { .. }
            | RemoteComputerOp::InvokeMenu { .. }
            | RemoteComputerOp::WindowManage { .. }
            | RemoteComputerOp::LaunchApp { .. }
            | RemoteComputerOp::KillApp { .. }
            | RemoteComputerOp::ClipboardWrite { .. }
            | RemoteComputerOp::GuiInput { .. }
            | RemoteComputerOp::MouseAction { .. }
            | RemoteComputerOp::PointerEvent { .. }
            | RemoteComputerOp::KeyboardAction { .. }
            | RemoteComputerOp::KeyEvent { .. }
            | RemoteComputerOp::SemanticAction { .. }
    )
}

async fn wait_local_ai_cancelled(rx: &mut watch::Receiver<u64>, initial_epoch: u64) {
    if *rx.borrow() != initial_epoch {
        return;
    }
    loop {
        if rx.changed().await.is_err() || *rx.borrow() != initial_epoch {
            return;
        }
    }
}

enum BoundedBlockingOutcome<T> {
    Completed(T),
    TimedOut,
    Preempted,
    JoinFailed(String),
}

async fn run_blocking_cua_op_bounded<T, F>(
    origin: LocalOpOrigin,
    timeout: Duration,
    preemption: &mut PreemptionToken,
    local_ai_cancel_rx: &mut watch::Receiver<u64>,
    local_ai_cancel_epoch: u64,
    op: F,
) -> BoundedBlockingOutcome<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let mut handle = tokio::task::spawn_blocking(op);
    match origin {
        LocalOpOrigin::RemoteInbound => tokio::select! {
            res = &mut handle => match res {
                Ok(val) => BoundedBlockingOutcome::Completed(val),
                Err(err) => BoundedBlockingOutcome::JoinFailed(err.to_string()),
            },
            _ = tokio::time::sleep(timeout) => BoundedBlockingOutcome::TimedOut,
            _ = preemption.cancelled() => BoundedBlockingOutcome::Preempted,
        },
        LocalOpOrigin::LocalAi => tokio::select! {
            res = &mut handle => match res {
                Ok(val) => BoundedBlockingOutcome::Completed(val),
                Err(err) => BoundedBlockingOutcome::JoinFailed(err.to_string()),
            },
            _ = tokio::time::sleep(timeout) => BoundedBlockingOutcome::TimedOut,
            _ = wait_local_ai_cancelled(local_ai_cancel_rx, local_ai_cancel_epoch) => {
                BoundedBlockingOutcome::Preempted
            }
        },
        LocalOpOrigin::LocalCli => tokio::select! {
            res = &mut handle => match res {
                Ok(val) => BoundedBlockingOutcome::Completed(val),
                Err(err) => BoundedBlockingOutcome::JoinFailed(err.to_string()),
            },
            _ = tokio::time::sleep(timeout) => BoundedBlockingOutcome::TimedOut,
        },
    }
}

struct EphemeralAiLeaseGuard {
    engine: &'static LocalRemoteEngine,
    session_id: String,
}

impl Drop for EphemeralAiLeaseGuard {
    fn drop(&mut self) {
        let should_release = {
            let mut refs = self.engine.ephemeral_lease_refs.lock();
            if let Some(count) = refs.get_mut(&self.session_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    refs.remove(&self.session_id);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if should_release {
            self.engine
                .hub
                .release_ephemeral_lease_without_disconnect(&self.session_id);
        }
    }
}

fn acquire_ephemeral_ai_lease(
    engine: &'static LocalRemoteEngine,
    node_id: &str,
    command_id: &str,
    caller_label: &str,
    session_id: &Option<String>,
    controller_id_prefix: &str,
) -> Result<(String, Option<EphemeralAiLeaseGuard>), String> {
    let effective_sid = session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();

    let current_epoch = engine.hub.override_epoch();
    let existing_fresh = engine
        .hub
        .get_session_with_epoch(&effective_sid)
        .is_some_and(|(_, acquired_epoch)| acquired_epoch == current_epoch);

    if existing_fresh {
        let mut refs = engine.ephemeral_lease_refs.lock();
        if let Some(count) = refs.get_mut(&effective_sid) {
            *count += 1;
            return Ok((
                effective_sid.clone(),
                Some(EphemeralAiLeaseGuard {
                    engine,
                    session_id: effective_sid,
                }),
            ));
        }
        return Ok((effective_sid, None));
    }

    use gpui_telegram_proto::remote_control_contracts::{
        RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    };
    use gpui_telegram_proto::tailnet_contracts::TailnetRelayMode;

    let dto = RemoteSessionDto {
        session_id: effective_sid.clone(),
        controller_kind: RemoteControllerKind::AiMcp,
        controller_name: if caller_label.trim().is_empty() {
            "Fabushi AI".to_string()
        } else {
            caller_label.trim().to_string()
        },
        controller_platform: std::env::consts::OS.to_string(),
        controller_id: format!("{controller_id_prefix}:{command_id}"),
        target_node_id: node_id.to_string(),
        target_device_id: node_id.to_string(),
        mode: RemoteControlMode::AiControl,
        started_at_ms: 0,
        last_activity_ms: 0,
        active_tool: Some("computer_use".to_string()),
        relay_mode: TailnetRelayMode::DirectUdp,
        rtt_ms: Some(1),
        fps: None,
        bitrate_kbps: None,
        packet_loss_pct: None,
        codec: None,
        consent_status: Some("authorized".to_string()),
        permissions: None,
    };
    // `allow_preempt_ai = false`: NEVER evicts an active human Desktop session.
    engine
        .hub
        .acquire_exclusive_lease(dto, false)
        .map_err(|err| err.to_string())?;
    {
        let mut refs = engine.ephemeral_lease_refs.lock();
        *refs.entry(effective_sid.clone()).or_insert(0) += 1;
    }
    Ok((
        effective_sid.clone(),
        Some(EphemeralAiLeaseGuard {
            engine,
            session_id: effective_sid,
        }),
    ))
}

/// Executes a computer operation on THIS local desktop machine on behalf of an in-process
/// local Desktop AI bot (`LocalOpOrigin::LocalAi`).
///
/// Completely decoupled from the inbound remote-control plane (`remote_control_enabled` /
/// remote `kill_switch_engaged`), gated instead by `local_ai_control_enabled` while still
/// politely yielding to any active remote human operator holding an exclusive Desktop lease.
pub async fn execute_desktop_local_ai_op(
    node_id: &str,
    command_id: &str,
    caller_label: &str,
    op: &RemoteComputerOp,
) -> RemoteComputerCommandResult {
    let engine = shared_remote_engine();
    if !engine.is_local_ai_control_enabled() {
        return RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 403,
            stdout: String::new(),
            stderr: "local_ai_control_disabled: 本机 AI 电脑控制已关闭，请在 Fabushi「设置 → 电脑控制」中开启「允许本机 AI 控制本机」".to_string(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: format!("local-host:{}", detect_local_hostname()),
            duration_ms: 0,
        };
    }

    if is_interactive_hid_op(op) {
        if let Some(human_sid) = engine.hub.has_active_remote_human_desktop_session() {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node_id.to_string(),
                ok: false,
                exit_code: 499,
                stdout: String::new(),
                stderr: format!(
                    "preempted: local desktop is currently controlled by an active remote human session ({human_sid}); local AI will not steal input"
                ),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: format!("local-host:{}", detect_local_hostname()),
                duration_ms: 0,
            };
        }
        if let Some(human_sid) = engine.hub.has_active_local_human_takeover() {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node_id.to_string(),
                ok: false,
                exit_code: 499,
                stdout: String::new(),
                stderr: format!(
                    "preempted: local floating-window human takeover ({human_sid}) holds control; click Hand Back in the floating window to resume AI"
                ),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: format!("local-host:{}", detect_local_hostname()),
                duration_ms: 0,
            };
        }
    }

    let mut ephemeral_guard: Option<EphemeralAiLeaseGuard> = None;
    let mut patched_op: Option<RemoteComputerOp> = None;

    if let Some(session_id) = op_lease_session_id(op) {
        match acquire_ephemeral_ai_lease(
            engine,
            node_id,
            command_id,
            caller_label,
            session_id,
            "desktop-local-ai",
        ) {
            Ok((effective_sid, guard)) => {
                ephemeral_guard = guard;
                if session_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    let mut cloned = op.clone();
                    set_op_lease_session_id(&mut cloned, effective_sid);
                    patched_op = Some(cloned);
                }
            }
            Err(err) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 499,
                    stdout: String::new(),
                    stderr: format!("preempted: {err}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: format!("local-host:{}", detect_local_hostname()),
                    duration_ms: 0,
                };
            }
        }
    }

    let op_ref = patched_op.as_ref().unwrap_or(op);
    let res = execute_local_computer_op_with_origin(
        node_id,
        command_id,
        op_ref,
        LocalOpOrigin::LocalAi,
    )
    .await;
    drop(ephemeral_guard);
    res
}

/// Executes a local interactive operation explicitly initiated by the local human operator
/// during Floating CUA / System PiP Take Over, validating the active `human_lease_session_id`
/// on `RemoteControlHub` instead of self-preempting against `has_active_remote_human_desktop_session()`.
pub async fn execute_desktop_local_human_takeover_op(
    op: &RemoteComputerOp,
    human_lease_session_id: &str,
) -> RemoteComputerCommandResult {
    let trimmed_sid = human_lease_session_id.trim();
    let command_id = format!("cmd-human-takeover-{}", uuid::Uuid::new_v4().simple());
    if trimmed_sid.is_empty() {
        return RemoteComputerCommandResult {
            command_id,
            node_id: "local".to_string(),
            ok: false,
            exit_code: 400,
            stdout: String::new(),
            stderr: "invalid_session: human takeover requires a non-empty human_lease_session_id"
                .to_string(),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: format!("local-host:{}", detect_local_hostname()),
            duration_ms: 0,
        };
    }

    let engine = shared_remote_engine();
    if engine.hub.get_session(trimmed_sid).is_none() {
        return RemoteComputerCommandResult {
            command_id,
            node_id: "local".to_string(),
            ok: false,
            exit_code: 499,
            stdout: String::new(),
            stderr: format!(
                "preempted: human takeover lease '{trimmed_sid}' is not active on this host"
            ),
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: format!("local-host:{}", detect_local_hostname()),
            duration_ms: 0,
        };
    }

    let mut patched = op.clone();
    set_op_lease_session_id(&mut patched, trimmed_sid.to_string());
    // Use LocalCli origin so human takeover continues working even when Local AI is paused or
    // inbound remote control is toggled off, while FabushiCuaRuntime still validates the lease.
    execute_local_computer_op_with_origin("local", &command_id, &patched, LocalOpOrigin::LocalCli)
        .await
}

/// Zero-overhead local human takeover input fast path calling directly into
/// `FabushiCuaRuntime::execute_human_takeover_input` (zero `RemoteComputerOp` wrapping and
/// zero JSON serialization).
pub async fn execute_desktop_local_human_takeover_input(
    req: &HumanTakeoverInputRequest,
) -> Result<HumanTakeoverInputResult, String> {
    shared_remote_engine()
        .cua_runtime
        .execute_human_takeover_input(req)
        .await
        .map_err(|e| e.to_string())
}

/// Brings a local target application window to the foreground for 1-click "Focus App".
pub fn focus_desktop_local_target_window(pid: u32, window_id: u64) -> Result<(), String> {
    shared_remote_engine()
        .cua_runtime
        .focus_target_window(pid, window_id)
        .map_err(|e| e.to_string())
}

/// Immediately hides the native OS CUA cursor overlay (on human takeover enter, pause, stop, or close).
pub fn hide_desktop_local_cursor_overlay() {
    shared_remote_engine().cua_runtime.cursor_overlay().hide();
}

/// Removes an Agent cursor presence entry (when `session_id` is non-empty) and hides the native
/// OS cursor overlay so stale cursors never remain stuck after a CUA turn finishes or fails.
pub fn clear_desktop_local_agent_cursor(session_id: Option<&str>) {
    let runtime = &shared_remote_engine().cua_runtime;
    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = runtime.presence().leave(sid);
    }
    runtime.cursor_overlay().hide();
}

/// Returns the monotonic trajectory revision counter so live stream pumps avoid cloning full
/// trajectory histories unless a new step was actually recorded.
pub fn local_cua_trajectory_revision() -> u64 {
    shared_remote_engine().cua_runtime.trajectory_revision()
}

/// Configures the local `HumanInputArbiter` interaction mode and pointer tolerance preset on
/// `shared_remote_engine()`, returning the synchronized arbiter snapshot.
pub fn configure_local_human_input_arbiter(
    mode: CuaInteractionModeDto,
    tolerance: PointerToleranceDto,
) -> HumanInputArbiterSnapshot {
    let arbiter_mode = match mode {
        CuaInteractionModeDto::DryRun => ArbiterMode::DryRun,
        CuaInteractionModeDto::Background => ArbiterMode::Background,
        CuaInteractionModeDto::Drive => ArbiterMode::Drive,
        CuaInteractionModeDto::Guide => ArbiterMode::Guide,
    };
    let arbiter_tolerance = match tolerance {
        PointerToleranceDto::Sensitive => PointerTolerance::Sensitive,
        PointerToleranceDto::Standard => PointerTolerance::Standard,
        PointerToleranceDto::Assistive => PointerTolerance::Assistive,
    };
    let arbiter = shared_remote_engine().cua_runtime.input_arbiter();
    arbiter.set_mode(arbiter_mode);
    arbiter.set_pointer_tolerance(arbiter_tolerance);
    arbiter.snapshot()
}

fn parse_draw_color_hex_to_argb(raw: &str) -> u32 {
    let trimmed = raw.trim().to_ascii_lowercase();
    let named = match trimmed.as_str() {
        "red" => Some(0xFFFF_3B30),
        "orange" => Some(0xFFFF_9500),
        "yellow" => Some(0xFFFF_CC00),
        "green" => Some(0xFF34_C759),
        "mint" => Some(0xFF00_C7BE),
        "teal" => Some(0xFF30_B0C7),
        "cyan" => Some(0xFF32_ADE6),
        "blue" => Some(0xFF00_7AFF),
        "indigo" => Some(0xFF58_56D6),
        "purple" => Some(0xFFAF_52DE),
        "pink" => Some(0xFFFF_2D55),
        "brown" => Some(0xFFA2_845E),
        "gray" => Some(0xFF8E_8E93),
        "white" => Some(0xFFFF_FFFF),
        "black" => Some(0xFF00_0000),
        _ => None,
    };
    if let Some(argb) = named {
        return argb;
    }
    if let Some(hex) = trimmed.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Ok(rgb) = u32::from_str_radix(hex, 16) {
                return 0xFF00_0000 | rgb;
            }
        } else if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            // Wire color_hex uses CSS #RRGGBBAA; NativeDrawPrimitive uses 0xAARRGGBB.
            if let (Ok(rgb), Ok(alpha)) = (
                u32::from_str_radix(&hex[0..6], 16),
                u32::from_str_radix(&hex[6..8], 16),
            ) {
                return (alpha << 24) | rgb;
            }
        }
    }
    0xFFFF_7A1A
}

fn draw_item_dto_to_native_primitive(dto: &CuaDrawItemDto) -> NativeDrawPrimitive {
    let kind = match dto.verb.trim().to_ascii_lowercase().as_str() {
        "box" | "highlight" | "rect" | "rectangle" => NativeDrawKind::Box,
        "circle" => NativeDrawKind::Circle,
        "ellipse" | "oval" => NativeDrawKind::Ellipse,
        "line" => NativeDrawKind::Line,
        "arrow" => NativeDrawKind::Arrow,
        "stroke" | "polyline" | "pen" | "marker" | "highlighter" => NativeDrawKind::Stroke,
        "step" | "badge" => NativeDrawKind::StepBadge,
        "label" | "text" => NativeDrawKind::Label,
        "card" | "callout" => NativeDrawKind::Card,
        "answer" => NativeDrawKind::AnswerCard,
        _ => NativeDrawKind::Box,
    };
    let rect = [
        dto.x.round() as i32,
        dto.y.round() as i32,
        dto.width.round().max(0.0) as i32,
        dto.height.round().max(0.0) as i32,
    ];
    let mut prim = NativeDrawPrimitive::new(dto.id.clone(), kind, rect);
    prim.label = dto.label.clone();
    prim.body = dto.text.clone();
    prim.color_argb = parse_draw_color_hex_to_argb(&dto.color_hex);
    prim.keep = dto.keep;
    prim.sanitized()
}

/// Synchronizes active Guide / Draw overlay items and `visible_to_capture` flag onto
/// `shared_remote_engine()`'s `NativeDrawOverlayManager`.
pub fn sync_local_draw_overlay(
    items: &[CuaDrawItemDto],
    visible_to_capture: bool,
) -> Result<NativeDrawOverlayState, String> {
    let overlay = shared_remote_engine().cua_runtime.draw_overlay();
    overlay
        .set_visible_to_capture(visible_to_capture)
        .map_err(|e| e.to_string())?;
    let primitives: Vec<NativeDrawPrimitive> = items
        .iter()
        .map(draw_item_dto_to_native_primitive)
        .collect();
    overlay
        .sync_primitives(primitives)
        .map_err(|e| e.to_string())
}

/// Clears all active Guide / Draw overlay primitives from `shared_remote_engine()`.
pub fn clear_local_draw_overlay() -> Result<(), String> {
    shared_remote_engine()
        .cua_runtime
        .clear_draw_overlay()
        .map_err(|e| e.to_string())
}

fn op_lease_session_id(op: &RemoteComputerOp) -> Option<&Option<String>> {
    match op {
        RemoteComputerOp::TargetedAction { session_id, .. }
        | RemoteComputerOp::InvokeMenu { session_id, .. }
        | RemoteComputerOp::WindowManage { session_id, .. } => Some(session_id),
        _ => None,
    }
}

fn set_op_lease_session_id(op: &mut RemoteComputerOp, sid: String) {
    match op {
        RemoteComputerOp::TargetedAction {
            session_id: slot, ..
        }
        | RemoteComputerOp::InvokeMenu {
            session_id: slot, ..
        }
        | RemoteComputerOp::WindowManage {
            session_id: slot, ..
        } => {
            *slot = Some(sid);
        }
        _ => {}
    }
}

/// Executes a computer operation on THIS local desktop machine on behalf of the local `fabushi`
/// CLI over Unix IPC (`LocalOpOrigin::LocalCli`), decoupled from inbound remote-control locks.
pub async fn execute_desktop_local_cli_op(
    node_id: &str,
    command_id: &str,
    op: &RemoteComputerOp,
) -> RemoteComputerCommandResult {
    execute_local_computer_op_with_origin(node_id, command_id, op, LocalOpOrigin::LocalCli).await
}

/// Executes an inbound remote-relayed computer operation on behalf of an authorized remote AI /
/// server-dispatched command, automatically acquiring an ephemeral `AiMcp` control lease in
/// `RemoteControlHub` for `TargetedAction` / `InvokeMenu` / `WindowManage` operations (strictly
/// enforcing remote-control enabled, human desktop control priority, and `USER_OVERRIDE_EPOCH`
/// Kill-Switch preemption).
pub async fn execute_local_computer_op_with_ai_lease(
    node_id: &str,
    command_id: &str,
    caller_label: &str,
    op: &RemoteComputerOp,
) -> RemoteComputerCommandResult {
    let engine = shared_remote_engine();
    engine.poll_kill_switch_events();

    if !engine.is_remote_control_enabled() || engine.is_kill_switch_engaged() {
        return RemoteComputerCommandResult {
            command_id: command_id.to_string(),
            node_id: node_id.to_string(),
            ok: false,
            exit_code: 499,
            stdout: String::new(),
            stderr: if !engine.is_remote_control_enabled() {
                "preempted: remote control is disabled on this computer".to_string()
            } else {
                format!(
                    "preempted: remote control halted by local user kill switch (override_epoch={})",
                    engine.hub.override_epoch()
                )
            },
            entries: Vec::new(),
            frame_data_url: None,
            executed_by: format!("local-host:{}", detect_local_hostname()),
            duration_ms: 0,
        };
    }

    if is_interactive_hid_op(op) {
        if let Some(human_sid) = engine.hub.has_active_remote_human_desktop_session() {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node_id.to_string(),
                ok: false,
                exit_code: 499,
                stdout: String::new(),
                stderr: format!(
                    "preempted: device already exclusively controlled by human session '{human_sid}'"
                ),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: format!("local-host:{}", detect_local_hostname()),
                duration_ms: 0,
            };
        }
        if let Some(human_sid) = engine.hub.has_active_local_human_takeover() {
            return RemoteComputerCommandResult {
                command_id: command_id.to_string(),
                node_id: node_id.to_string(),
                ok: false,
                exit_code: 499,
                stdout: String::new(),
                stderr: format!(
                    "preempted: local floating-window human takeover ({human_sid}) holds control; click Hand Back in the floating window to resume AI"
                ),
                entries: Vec::new(),
                frame_data_url: None,
                executed_by: format!("local-host:{}", detect_local_hostname()),
                duration_ms: 0,
            };
        }
    }

    let mut ephemeral_guard: Option<EphemeralAiLeaseGuard> = None;
    let mut patched_op: Option<RemoteComputerOp> = None;

    if let Some(session_id) = op_lease_session_id(op) {
        match acquire_ephemeral_ai_lease(
            engine,
            node_id,
            command_id,
            caller_label,
            session_id,
            "remote-ai",
        ) {
            Ok((effective_sid, guard)) => {
                ephemeral_guard = guard;
                if session_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    let mut cloned = op.clone();
                    set_op_lease_session_id(&mut cloned, effective_sid);
                    patched_op = Some(cloned);
                }
            }
            Err(err) => {
                return RemoteComputerCommandResult {
                    command_id: command_id.to_string(),
                    node_id: node_id.to_string(),
                    ok: false,
                    exit_code: 499,
                    stdout: String::new(),
                    stderr: format!("preempted: {err}"),
                    entries: Vec::new(),
                    frame_data_url: None,
                    executed_by: format!("local-host:{}", detect_local_hostname()),
                    duration_ms: 0,
                };
            }
        }
    }

    let op_ref = patched_op.as_ref().unwrap_or(op);
    let res = execute_local_computer_op_with_origin(
        node_id,
        command_id,
        op_ref,
        LocalOpOrigin::RemoteInbound,
    )
    .await;
    drop(ephemeral_guard);
    res
}

/// Executes an inbound remote `RemoteComputerOp` directly on the local host machine via
/// `fabushi_remote_engine`, enforcing remote-control enablement and `RemoteControlHub`
/// kill-switch / `USER_OVERRIDE_EPOCH` preemption before and during execution.
pub async fn execute_local_computer_op(
    node_id: &str,
    command_id: &str,
    op: &RemoteComputerOp,
) -> RemoteComputerCommandResult {
    execute_local_computer_op_with_origin(node_id, command_id, op, LocalOpOrigin::RemoteInbound)
        .await
}

async fn execute_local_computer_op_with_origin(
    node_id: &str,
    command_id: &str,
    op: &RemoteComputerOp,
    origin: LocalOpOrigin,
) -> RemoteComputerCommandResult {
    let started = Instant::now();
    let executed_by = format!("local-host:{}", detect_local_hostname());
    let engine = shared_remote_engine();

    let mut result = RemoteComputerCommandResult {
        command_id: command_id.to_string(),
        node_id: node_id.to_string(),
        ok: false,
        exit_code: -1,
        stdout: String::new(),
        stderr: String::new(),
        entries: Vec::new(),
        frame_data_url: None,
        executed_by,
        duration_ms: 0,
    };

    match origin {
        LocalOpOrigin::RemoteInbound => {
            // Enforce RemoteControlHub kill-switch and USER_OVERRIDE_EPOCH lease checks BEFORE executing any op.
            engine.poll_kill_switch_events();
            if !engine.is_remote_control_enabled() || engine.is_kill_switch_engaged() {
                result.exit_code = 499;
                result.stderr = if !engine.is_remote_control_enabled() {
                    "preempted: remote control is disabled on this computer".to_string()
                } else {
                    format!(
                        "preempted: remote control halted by local user kill switch (override_epoch={})",
                        engine.hub.override_epoch()
                    )
                };
                result.duration_ms = started.elapsed().as_millis() as u64;
                return result;
            }
            let current_epoch = engine.hub.override_epoch();
            if let Err(err) = engine
                .hub
                .verify_control_lease_if_any_active(Some(current_epoch))
            {
                let _ = engine.input.release_all_modifiers();
                result.exit_code = 499;
                result.stderr = format!("preempted: {err}");
                result.duration_ms = started.elapsed().as_millis() as u64;
                return result;
            }
        }
        LocalOpOrigin::LocalAi => {
            if !engine.is_local_ai_control_enabled() {
                result.exit_code = 403;
                result.stderr = "local_ai_control_disabled: 本机 AI 电脑控制已关闭，请在 Fabushi「设置 → 电脑控制」中开启「允许本机 AI 控制本机」".to_string();
                result.duration_ms = started.elapsed().as_millis() as u64;
                return result;
            }
        }
        LocalOpOrigin::LocalCli => {}
    }

    let current_epoch = engine.hub.override_epoch();
    let mut preemption = engine.hub.preemption_token();
    let (local_ai_cancel_epoch, mut local_ai_cancel_rx) = engine.subscribe_local_ai_cancel();

    match op {
        RemoteComputerOp::ShellExec {
            command,
            cwd,
            timeout_ms,
        } => {
            let shell = gpui_telegram_core::shell_env::resolve_local_exec_shell();
            let mut cmd = tokio::process::Command::new(&shell.program);
            cmd.args(shell.args_for_command(command));
            for (k, v) in gpui_telegram_core::shell_env::launch_env_pairs(None, &[]) {
                cmd.env(k, v);
            }
            if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let expanded = gpui_telegram_core::shell_env::expand_leading_tilde(dir);
                cmd.current_dir(expanded);
            } else if let Some(home) = gpui_telegram_core::shell_env::user_home_dir() {
                if home.is_dir() {
                    cmd.current_dir(home);
                }
            }
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
            cmd.kill_on_drop(true);
            #[cfg(unix)]
            {
                cmd.process_group(0);
            }

            let wait_ms = timeout_ms
                .unwrap_or(DEFAULT_SHELL_TIMEOUT_MS)
                .clamp(100, MAX_SHELL_TIMEOUT_MS);

            match cmd.spawn() {
                Ok(mut child) => {
                    let child_pid = child.id();
                    let stdout_pipe = child.stdout.take();
                    let stderr_pipe = child.stderr.take();

                    let stdout_task = tokio::spawn(async move {
                        match stdout_pipe {
                            Some(p) => read_bounded_stream(p, MAX_LOCAL_OUTPUT_BYTES).await,
                            None => (Vec::new(), false),
                        }
                    });
                    let stderr_task = tokio::spawn(async move {
                        match stderr_pipe {
                            Some(p) => read_bounded_stream(p, MAX_LOCAL_OUTPUT_BYTES).await,
                            None => (Vec::new(), false),
                        }
                    });

                    enum WaitOutcome {
                        Exited(std::io::Result<std::process::ExitStatus>),
                        TimedOut,
                        Preempted,
                    }

                    let outcome = match origin {
                        LocalOpOrigin::RemoteInbound => tokio::select! {
                            status = child.wait() => WaitOutcome::Exited(status),
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => WaitOutcome::TimedOut,
                            _ = preemption.cancelled() => WaitOutcome::Preempted,
                        },
                        LocalOpOrigin::LocalAi => tokio::select! {
                            status = child.wait() => WaitOutcome::Exited(status),
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => WaitOutcome::TimedOut,
                            _ = wait_local_ai_cancelled(&mut local_ai_cancel_rx, local_ai_cancel_epoch) => WaitOutcome::Preempted,
                        },
                        LocalOpOrigin::LocalCli => tokio::select! {
                            status = child.wait() => WaitOutcome::Exited(status),
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => WaitOutcome::TimedOut,
                        },
                    };

                    match outcome {
                        WaitOutcome::Exited(Ok(status)) => {
                            let (out_bytes, out_trunc) = stdout_task.await.unwrap_or_default();
                            let (err_bytes, err_trunc) = stderr_task.await.unwrap_or_default();
                            result.exit_code = status.code().unwrap_or(-1);
                            result.ok = status.success();
                            result.stdout = String::from_utf8_lossy(&out_bytes).into_owned();
                            if out_trunc {
                                result.stdout.push_str("\n...[truncated]");
                            }
                            result.stderr = String::from_utf8_lossy(&err_bytes).into_owned();
                            if err_trunc {
                                result.stderr.push_str("\n...[truncated]");
                            }
                        }
                        WaitOutcome::Exited(Err(err)) => {
                            kill_process_group(child_pid);
                            let _ = child.kill().await;
                            stdout_task.abort();
                            stderr_task.abort();
                            result.stderr = format!("Failed waiting on command: {err}");
                        }
                        WaitOutcome::TimedOut => {
                            kill_process_group(child_pid);
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            stdout_task.abort();
                            stderr_task.abort();
                            result.exit_code = 124;
                            result.stderr = format!("Command timed out after {} ms", wait_ms);
                        }
                        WaitOutcome::Preempted => {
                            kill_process_group(child_pid);
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            stdout_task.abort();
                            stderr_task.abort();
                            result.exit_code = 499;
                            result.stderr = if origin == LocalOpOrigin::LocalAi {
                                "preempted: local AI command halted by user".to_string()
                            } else {
                                "preempted: command terminated by local user kill switch"
                                    .to_string()
                            };
                        }
                    }
                }
                Err(err) => {
                    result.stderr = format!("Failed to spawn command: {}", err);
                }
            }
        }
        RemoteComputerOp::ReadFile { path, max_bytes } => {
            let limit = max_bytes
                .unwrap_or(MAX_LOCAL_OUTPUT_BYTES)
                .clamp(1, 1024 * 1024);
            match resolve_safe_host_path(path, true) {
                Ok(resolved) => match tokio::fs::File::open(&resolved).await {
                    Ok(file) => {
                        let mut buf = Vec::with_capacity((limit + 1).min(64 * 1024));
                        let mut limited = file.take((limit + 1) as u64);
                        match limited.read_to_end(&mut buf).await {
                            Ok(_) => {
                                result.ok = true;
                                result.exit_code = 0;
                                result.stdout = truncate_bytes_lossy(&buf, limit);
                            }
                            Err(err) => {
                                result.exit_code = 1;
                                result.stderr = format!("Failed to read '{}': {}", path, err);
                            }
                        }
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = format!("Failed to open '{}': {}", path, err);
                    }
                },
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err;
                }
            }
        }
        RemoteComputerOp::WriteFile {
            path,
            content,
            create_dirs,
        } => match resolve_safe_host_path(path, false) {
            Ok(resolved) => {
                if *create_dirs {
                    if let Some(parent) = resolved.parent() {
                        if !parent.as_os_str().is_empty() {
                            if let Err(err) = tokio::fs::create_dir_all(parent).await {
                                result.exit_code = 1;
                                result.stderr = format!(
                                    "Failed to create parent directories for '{}': {}",
                                    path, err
                                );
                                result.duration_ms = started.elapsed().as_millis() as u64;
                                return result;
                            }
                        }
                    }
                }
                match tokio::fs::write(&resolved, content.as_bytes()).await {
                    Ok(()) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = format!("Wrote {} bytes to {}", content.len(), path);
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = format!("Failed to write '{}': {}", path, err);
                    }
                }
            }
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err;
            }
        },
        RemoteComputerOp::ListDir { path } => match resolve_safe_host_path(path, true) {
            Ok(resolved) => match tokio::fs::read_dir(&resolved).await {
                Ok(mut reader) => {
                    let mut entries = Vec::new();
                    while let Ok(Some(entry)) = reader.next_entry().await {
                        if entries.len() >= MAX_LIST_DIR_ENTRIES {
                            break;
                        }
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let is_dir = entry
                            .file_type()
                            .await
                            .map(|ft| ft.is_dir())
                            .unwrap_or(false);
                        let tag = if is_dir { "[dir]" } else { "[file]" };
                        entries.push(format!("{} {}", tag, name));
                    }
                    entries.sort();
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = entries.join("\n");
                    result.entries = entries;
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = format!("Failed to list directory '{}': {}", path, err);
                }
            },
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err;
            }
        },
        RemoteComputerOp::CaptureScreen => {
            let display_idx = engine.display_privacy.active_display_index();
            let capture = Arc::clone(&engine.capture);
            let capture_res = tokio::task::spawn_blocking(move || {
                let displays = capture.list_displays().unwrap_or_default();
                let disp = displays
                    .iter()
                    .find(|d| d.display_id == display_idx)
                    .or_else(|| displays.first())
                    .cloned();
                let frame = capture.capture_screen_scaled(
                    display_idx,
                    CaptureFormat::Jpeg { quality: 84 },
                    Some(1600),
                    Some(1000),
                )?;
                Ok::<_, RemoteEngineError>((frame, disp))
            })
            .await;

            match capture_res {
                Ok(Ok((frame, disp)))
                    if frame.data.len() > 8
                        && (frame.data.starts_with(b"\x89PNG\r\n\x1a\n")
                            || frame.data.starts_with(b"\xff\xd8\xff")) =>
                {
                    result.ok = true;
                    result.exit_code = 0;
                    let (logical_w, logical_h, origin_x, origin_y, scale_x100) = match disp {
                        Some(d) => {
                            let (lw, lh) = effective_logical_dimensions(&d);
                            (lw, lh, d.origin_x, d.origin_y, d.scale_factor_x100.max(100))
                        }
                        None => (frame.width, frame.height, 0, 0, 100),
                    };
                    let scale_f = f32::from(scale_x100.min(u32::from(u16::MAX)) as u16) / 100.0;
                    let cap = engine.cua_runtime.capture_scales().register_capture(
                        fabushi_remote_engine::desktop_capture_scale::RegisterCaptureRequest {
                            session_id: "default".to_string(),
                            target: fabushi_remote_engine::desktop_capture_scale::CaptureTargetKey::Desktop {
                                display_id: "primary".to_string(),
                            },
                            logical_width: logical_w.max(1),
                            logical_height: logical_h.max(1),
                            image_width: frame.width.max(1),
                            image_height: frame.height.max(1),
                            scale_factor: scale_f,
                            window_bounds: None,
                            crop_bounds: None,
                        },
                    );
                    result.stdout = serde_json::json!({
                        "summary": format!(
                            "Captured screen frame ({}x{}, {}, logical={}x{}, origin=({}, {}))",
                            frame.width, frame.height, frame.mime_type, logical_w, logical_h, origin_x, origin_y
                        ),
                        "capture_id": cap.capture_id,
                        "display_id": frame.display_id,
                        "image_width": frame.width,
                        "image_height": frame.height,
                        "logical_width": logical_w,
                        "logical_height": logical_h,
                        "origin_x": origin_x,
                        "origin_y": origin_y,
                        "scale_factor_x100": scale_x100,
                        "scale_factor": scale_f,
                        "mime_type": frame.mime_type,
                    })
                    .to_string();
                    result.frame_data_url = Some(frame.to_data_url());
                }
                Ok(Ok(_)) => {
                    result.ok = false;
                    result.exit_code = 1;
                    result.stderr =
                        "capture_failed: screen capture returned an empty or invalid image frame"
                            .to_string();
                }
                Ok(Err(fabushi_remote_engine::RemoteEngineError::PermissionDenied(msg))) => {
                    result.ok = false;
                    result.exit_code = 403;
                    result.stderr = format!("permission_denied: {msg}");
                }
                Ok(Err(err)) => {
                    result.ok = false;
                    result.exit_code = 1;
                    result.stderr = format!("capture_failed: {err}");
                }
                Err(join_err) => {
                    result.ok = false;
                    result.exit_code = 1;
                    result.stderr = format!("capture_failed: worker join error: {join_err}");
                }
            }
        }
        RemoteComputerOp::CaptureFrame {
            display_id,
            quality,
            max_width,
            max_height,
            include_cursor,
            last_frame_hash,
            format,
        } => {
            let req = AdaptiveCaptureRequest {
                display_id: (*display_id).or_else(|| Some(engine.display_privacy.active_display_index())),
                quality: *quality,
                max_width: *max_width,
                max_height: *max_height,
                include_cursor: include_cursor.unwrap_or(true),
                last_frame_hash: *last_frame_hash,
                format: format.clone(),
            };
            let capture = Arc::clone(&engine.capture);
            let capture_res =
                tokio::task::spawn_blocking(move || capture.capture_adaptive_frame(&req)).await;
            match capture_res {
                Ok(Ok(stream_frame)) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&stream_frame).unwrap_or_default();
                }
                Ok(Err(fabushi_remote_engine::RemoteEngineError::PermissionDenied(msg))) => {
                    result.ok = false;
                    result.exit_code = 403;
                    result.stderr = format!("permission_denied: {msg}");
                }
                Ok(Err(err)) => {
                    result.ok = false;
                    result.exit_code = 1;
                    result.stderr = format!("capture_failed: {err}");
                }
                Err(join_err) => {
                    result.ok = false;
                    result.exit_code = 1;
                    result.stderr = format!("capture_failed: worker join error: {join_err}");
                }
            }
        }
        RemoteComputerOp::GuiInput {
            action,
            x,
            y,
            text,
            key,
        } => {
            let raw_lc = action.trim().to_ascii_lowercase();
            let action_lc = if raw_lc == "gui_input" || raw_lc.is_empty() {
                if text.as_deref().is_some_and(|t| !t.is_empty()) {
                    "type".to_string()
                } else if key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
                    "press".to_string()
                } else {
                    "click".to_string()
                }
            } else {
                raw_lc
            };

            // Apply transparent DesktopCaptureScale if a downscaled desktop screenshot was
            // recently registered for this session and caller passed image-space coordinates.
            let desktop_target = gpui_telegram_proto::ActionTarget::Desktop {
                display_id: "primary".to_string(),
            };
            let (scaled_x, scaled_y) = match (*x, *y) {
                (Some(px), Some(py)) => {
                    if let Some(geom) = engine
                        .cua_runtime
                        .capture_scales()
                        .latest_geometry("default", &desktop_target)
                    {
                        if geom.image_width != geom.logical_width
                            || geom.image_height != geom.logical_height
                        {
                            let (lx, ly) = geom.map_to_logical(
                                fabushi_remote_engine::desktop_capture_scale::CoordinateSpace::Image,
                                px,
                                py,
                            );
                            (Some(lx), Some(ly))
                        } else {
                            (Some(px), Some(py))
                        }
                    } else {
                        (Some(px), Some(py))
                    }
                }
                other => other,
            };

            let engine_res = if matches!(
                action_lc.as_str(),
                "click"
                    | "left_click"
                    | "move"
                    | "move_cursor"
                    | "double_click"
                    | "right_click"
                    | "middle_click"
                    | "down"
                    | "up"
                    | "scroll"
                    | "scroll_wheel"
            ) {
                let is_scroll = action_lc == "scroll" || action_lc == "scroll_wheel";
                let button = match action_lc.as_str() {
                    "right_click" => Some("right".to_string()),
                    "middle_click" => Some("middle".to_string()),
                    _ => Some("left".to_string()),
                };
                let clicks = if action_lc == "double_click" {
                    Some(2)
                } else {
                    Some(1)
                };
                let normalized_mouse = match action_lc.as_str() {
                    "left_click" => "click",
                    "move_cursor" => "move",
                    "scroll_wheel" => "scroll",
                    other => other,
                };
                let scroll_y = if is_scroll {
                    text.as_deref()
                        .and_then(|t| t.trim().parse::<i32>().ok())
                        .or(*y)
                        .or(Some(-3))
                } else {
                    None
                };
                let (move_x, move_y) = if is_scroll && y.is_some_and(|v| v < 0) && text.is_none() {
                    (None, None)
                } else {
                    (scaled_x, scaled_y)
                };
                engine
                    .sync_relative_mouse_mode(false)
                    .and_then(|()| {
                        engine
                            .input
                            .execute_mouse_action(&MouseActionParams {
                                action: normalized_mouse.to_string(),
                                x: move_x,
                                y: move_y,
                                dx: None,
                                dy: None,
                                button,
                                clicks,
                                scroll_x: None,
                                scroll_y,
                                relative: false,
                            })
                            .map_err(|e| e.to_string())
                    })
            } else {
                let normalized_kb = match action_lc.as_str() {
                    "key" | "key_press" => "press",
                    "type_string" | "text" => "type",
                    other => other,
                };
                engine
                    .input
                    .execute_keyboard_action(&KeyboardActionParams {
                        action: normalized_kb.to_string(),
                        text: text.clone(),
                        key: key.clone(),
                        modifiers: Vec::new(),
                    })
                    .map_err(|e| e.to_string())
            };

            match engine_res {
                Ok(()) => {
                    // Synchronize live AI cursor presence & native overlay on v1 GuiInput too!
                    let (lw, lh) = engine
                        .capture
                        .list_displays()
                        .ok()
                        .and_then(|list| {
                            list.iter()
                                .find(|d| d.is_primary)
                                .or_else(|| list.first())
                                .map(effective_logical_dimensions)
                        })
                        .map(|(w, h)| (w.max(1), h.max(1)))
                        .unwrap_or((1920, 1080));
                    let cx = scaled_x.unwrap_or((lw / 2) as i32);
                    let cy = scaled_y.unwrap_or((lh / 2) as i32);
                    let shape = match action_lc.as_str() {
                        "click" | "left_click" | "right_click" | "middle_click"
                        | "double_click" => gpui_telegram_proto::CursorShape::Pointer,
                        "type" | "type_string" | "text" => gpui_telegram_proto::CursorShape::IBeam,
                        "down" => gpui_telegram_proto::CursorShape::Grabbing,
                        "up" => gpui_telegram_proto::CursorShape::Grab,
                        "scroll" | "scroll_wheel" => gpui_telegram_proto::CursorShape::Move,
                        _ => gpui_telegram_proto::CursorShape::Arrow,
                    };
                    let key_chip = key
                        .as_deref()
                        .filter(|k| !k.trim().is_empty())
                        .map(|k| fabushi_remote_engine::cursor_motion::format_key_combo_chip(k, &[]));
                    engine
                        .cua_runtime
                        .cursor_overlay()
                        .set_active_target_window(None);
                    let _ = engine.cua_runtime.update_presence(AgentCursorPresenceDto {
                        session_id: "default".to_string(),
                        label: "AI Agent".to_string(),
                        x: cx,
                        y: cy,
                        nx: (cx as f32 / lw as f32).clamp(0.0, 1.0),
                        ny: (cy as f32 / lh as f32).clamp(0.0, 1.0),
                        shape: shape.as_str().to_string(),
                        badge: Some("AI".to_string()),
                        active_action: Some(action_lc.clone()),
                        is_human: false,
                        updated_at_ms: chrono::Utc::now().timestamp_millis(),
                        cursor_shape: Some(shape),
                        motion_style: Some(
                            engine
                                .cua_runtime
                                .cursor_overlay()
                                .config()
                                .style
                                .to_motion_style(),
                        ),
                        key_combo_chip: key_chip,
                        delivery_chip: Some("fg".to_string()),
                        target_chip: Some("desktop".to_string()),
                        target_window_bounds: None,
                    });

                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = format!(
                        "gui_input delivered: action={} x={:?} y={:?} text_len={} key={:?}",
                        action,
                        scaled_x,
                        scaled_y,
                        text.as_ref().map(|t| t.len()).unwrap_or(0),
                        key
                    );
                }
                Err(err) => {
                    result.ok = false;
                    result.exit_code = 1;
                    result.stderr = err;
                }
            }
        }
        RemoteComputerOp::MouseAction {
            action,
            x,
            y,
            dx,
            dy,
            button,
            clicks,
            scroll_x,
            scroll_y,
            relative,
        } => {
            if let Err(err) = engine.sync_relative_mouse_mode(*relative) {
                result.exit_code = 1;
                result.stderr = err;
            } else if let Err(err) = engine.input.execute_mouse_action(&MouseActionParams {
                action: action.clone(),
                x: *x,
                y: *y,
                dx: *dx,
                dy: *dy,
                button: button.clone(),
                clicks: *clicks,
                scroll_x: *scroll_x,
                scroll_y: *scroll_y,
                relative: *relative,
            }) {
                result.exit_code = 1;
                result.stderr = err.to_string();
            } else {
                result.ok = true;
                result.exit_code = 0;
                result.stdout = format!(
                    "mouse_action delivered: action={} x={:?} y={:?} relative={}",
                    action, x, y, relative
                );
            }
        }
        RemoteComputerOp::PointerEvent {
            action,
            button,
            nx,
            ny,
            display_id,
            dx,
            dy,
            modifiers: _,
        } => {
            let action_lc = action.trim().to_ascii_lowercase();
            let is_relative = matches!(action_lc.as_str(), "relative_move" | "relative_delta");
            if let Err(err) = engine.sync_relative_mouse_mode(is_relative) {
                result.exit_code = 1;
                result.stderr = err;
            } else if is_relative {
                let params = MouseActionParams {
                    action: "move".to_string(),
                    x: None,
                    y: None,
                    dx: dx.map(|v| v.round() as i32),
                    dy: dy.map(|v| v.round() as i32),
                    button: button.clone(),
                    clicks: None,
                    scroll_x: None,
                    scroll_y: None,
                    relative: true,
                };
                match engine.input.execute_mouse_action(&params) {
                    Ok(()) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = format!(
                            "pointer_event delivered (relative): dx={:?} dy={:?}",
                            params.dx, params.dy
                        );
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            } else {
                let target_display_id =
                    (*display_id).unwrap_or_else(|| engine.display_privacy.active_display_index());
                let display_opt = engine.capture.list_displays().ok().and_then(|displays| {
                    displays
                        .iter()
                        .find(|d| {
                            d.display_id == target_display_id
                                || (d.native_display_id > 0
                                    && d.native_display_id == target_display_id)
                        })
                        .or_else(|| displays.iter().find(|d| d.is_primary))
                        .or_else(|| displays.first())
                        .cloned()
                });
                let Some(disp) = display_opt else {
                    result.exit_code = 1;
                    result.stderr = "pointer_event failed: no host display available for coordinate mapping".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                let (abs_x, abs_y) = map_normalized_to_display(&disp, *nx, *ny);
                let is_scroll = matches!(action_lc.as_str(), "scroll" | "wheel" | "scroll_wheel");
                let normalized_action = if is_scroll {
                    "scroll".to_string()
                } else {
                    action_lc.clone()
                };
                let effective_button = button.clone().or_else(|| match action_lc.as_str() {
                    "right_click" => Some("right".to_string()),
                    "middle_click" => Some("middle".to_string()),
                    _ => Some("left".to_string()),
                });
                let clicks = if action_lc == "double_click" {
                    Some(2)
                } else {
                    Some(1)
                };
                let params = MouseActionParams {
                    action: normalized_action,
                    x: Some(abs_x),
                    y: Some(abs_y),
                    dx: None,
                    dy: None,
                    button: effective_button,
                    clicks,
                    scroll_x: if is_scroll {
                        dx.map(|v| v.round() as i32)
                    } else {
                        None
                    },
                    scroll_y: if is_scroll {
                        dy.map(|v| v.round() as i32)
                    } else {
                        None
                    },
                    relative: false,
                };
                match engine.input.execute_mouse_action(&params) {
                    Ok(()) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = format!(
                            "pointer_event delivered: action={} display={} abs=({},{})",
                            action_lc, disp.display_id, abs_x, abs_y
                        );
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
        }
        RemoteComputerOp::KeyboardAction {
            action,
            text,
            key,
            modifiers,
        } => match engine.input.execute_keyboard_action(&KeyboardActionParams {
            action: action.clone(),
            text: text.clone(),
            key: key.clone(),
            modifiers: modifiers.clone(),
        }) {
            Ok(()) => {
                result.ok = true;
                result.exit_code = 0;
                result.stdout = format!(
                    "keyboard_action delivered: action={} key={:?} modifiers={:?}",
                    action, key, modifiers
                );
            }
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err.to_string();
            }
        },
        RemoteComputerOp::KeyEvent {
            action,
            key,
            scancode,
            text,
            modifiers,
            macos_remap,
        } => {
            let action_lc = action.trim().to_ascii_lowercase();
            if action_lc == "release_all" {
                match engine.input.release_all_modifiers() {
                    Ok(()) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = "key_event delivered: release_all".to_string();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            } else {
                let remap_enabled = macos_remap.unwrap_or_else(|| {
                    origin == LocalOpOrigin::RemoteInbound
                        && engine.capture.stream_settings().macos_hotkey_mapping
                });
                let host_os = std::env::consts::OS;
                let client_os = if host_os.eq_ignore_ascii_case("macos") {
                    "other"
                } else {
                    "macos"
                };
                let remapped_mods =
                    NativeInputEngine::remap_modifiers(modifiers, client_os, host_os, remap_enabled);
                let mapped_action = if matches!(action_lc.as_str(), "type" | "text")
                    || (key.is_none() && scancode.is_none() && text.is_some())
                {
                    "type".to_string()
                } else {
                    action_lc.clone()
                };
                let effective_key = key
                    .as_deref()
                    .map(|k| remap_single_key_for_host(k, client_os, host_os, remap_enabled))
                    .or_else(|| scancode.map(|sc| sc.to_string()));
                match engine.input.execute_keyboard_action(&KeyboardActionParams {
                    action: mapped_action.clone(),
                    text: text.clone(),
                    key: effective_key.clone(),
                    modifiers: remapped_mods.clone(),
                }) {
                    Ok(()) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = format!(
                            "key_event delivered: action={} key={:?} modifiers={:?}",
                            mapped_action, effective_key, remapped_mods
                        );
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
        }
        RemoteComputerOp::SetStreamConfig { settings } => {
            let decision = engine.capture.set_stream_settings(settings.clone());
            let _ = engine.display_privacy.switch_display(settings.display_index);
            let mut warnings = Vec::new();
            if settings.mute_remote_speaker {
                let mut guard = engine.speaker_mute_guard.lock();
                if guard.is_none() {
                    match engine.audio.mute_remote_speaker() {
                        Ok(g) => *guard = Some(g),
                        Err(e) => warnings.push(format!("mute_remote_speaker: {e}")),
                    }
                }
            } else {
                engine.speaker_mute_guard.lock().take();
            }
            if settings.mic_passthrough != engine.audio.is_mic_passthrough_enabled() {
                if let Err(e) = engine.audio.set_mic_passthrough(settings.mic_passthrough) {
                    warnings.push(format!("mic_passthrough: {e}"));
                }
            }
            if settings.privacy_screen != engine.display_privacy.is_privacy_screen_enabled() {
                if let Err(e) = engine
                    .display_privacy
                    .set_privacy_screen(settings.privacy_screen, None)
                {
                    warnings.push(format!("privacy_screen: {e}"));
                }
            }
            if let Err(e) = engine.sync_relative_mouse_mode(settings.relative_mouse) {
                warnings.push(format!("relative_mouse: {e}"));
            }
            result.ok = true;
            result.exit_code = 0;
            result.stdout = serde_json::json!({
                "settings": settings,
                "abr": {
                    "target_fps": decision.target_fps,
                    "bitrate_kbps": decision.bitrate_kbps,
                    "downgraded": decision.downgraded,
                },
                "warnings": warnings,
            })
            .to_string();
        }
        RemoteComputerOp::ClipboardGet => match engine.clipboard.get_local() {
            Ok(payload) => {
                result.ok = true;
                result.exit_code = 0;
                result.stdout = serde_json::to_string(&payload).unwrap_or_default();
            }
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err.to_string();
            }
        },
        RemoteComputerOp::ClipboardSet {
            text,
            image_b64,
            mime_type,
        } => {
            let payload = ClipboardPayloadDto {
                mime_type: mime_type
                    .clone()
                    .unwrap_or_else(|| "text/plain".to_string()),
                text: text.clone(),
                image_b64: image_b64.clone(),
                origin_id: format!("remote-op:{}", command_id),
                seq: chrono::Utc::now().timestamp_millis().max(1) as u64,
            };
            match engine.clipboard.apply_remote(&payload) {
                Ok(applied) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::json!({ "applied": applied }).to_string();
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            }
        }
        RemoteComputerOp::SyncClipboard {
            op: clip_op,
            text,
            seq,
            origin,
        } => match clip_op.trim().to_ascii_lowercase().as_str() {
            "get" => match engine.clipboard.get_local() {
                Ok(payload) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&payload).unwrap_or_default();
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            },
            "poll" => match engine.clipboard.poll_local_change() {
                Ok(maybe_payload) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::json!({
                        "changed": maybe_payload.is_some(),
                        "payload": maybe_payload,
                    })
                    .to_string();
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            },
            "set" | "push" => {
                let payload = ClipboardPayloadDto {
                    mime_type: "text/plain".to_string(),
                    text: text.clone(),
                    image_b64: None,
                    origin_id: origin
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("remote-sync:{command_id}")),
                    seq: seq.unwrap_or_else(|| chrono::Utc::now().timestamp_millis().max(1) as u64),
                };
                match engine.clipboard.apply_remote(&payload) {
                    Ok(applied) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::json!({ "applied": applied }).to_string();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
            "status" => {
                result.ok = true;
                result.exit_code = 0;
                result.stdout = serde_json::json!({
                    "origin_id": engine.clipboard.origin_id(),
                    "change_count": engine.clipboard.change_count(),
                })
                .to_string();
            }
            other => {
                result.exit_code = 1;
                result.stderr = format!("Unsupported sync_clipboard op '{other}'");
            }
        },
        RemoteComputerOp::PowerAction { action } => match PowerManager::execute_power_action(action)
        {
            Ok(msg) => {
                result.ok = true;
                result.exit_code = 0;
                result.stdout = msg;
            }
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err.to_string();
            }
        },
        RemoteComputerOp::DisplayList => match engine.capture.list_displays() {
            Ok(mut displays) => {
                if !cfg!(test) {
                    if let Some(primary) = displays
                        .iter()
                        .find(|d| d.is_primary)
                        .or_else(|| displays.first())
                    {
                        let res = if primary.width > 0 && primary.height > 0 {
                            Some(format!("{}x{}", primary.width, primary.height))
                        } else {
                            let (lw, lh) = effective_logical_dimensions(primary);
                            (lw > 0 && lh > 0).then(|| format!("{lw}x{lh}"))
                        };
                        if let Some(res_str) = res {
                            *primary_display_resolution_cache().lock() =
                                Some((Instant::now(), res_str));
                        }
                    }
                }
                displays.extend(engine.display_privacy.virtual_displays());
                result.ok = true;
                result.exit_code = 0;
                result.entries = displays
                    .iter()
                    .map(|d| format!("{}:{} ({}x{})", d.display_id, d.name, d.width, d.height))
                    .collect();
                result.stdout = serde_json::to_string(&displays).unwrap_or_default();
            }
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err.to_string();
            }
        },
        RemoteComputerOp::DisplaySwitch { display_index } => {
            match engine.display_privacy.switch_display(*display_index) {
                Ok(idx) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = format!("Switched active display to {idx}");
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            }
        }
        RemoteComputerOp::PrivacyScreenToggle { enabled, message } => {
            match engine
                .display_privacy
                .set_privacy_screen(*enabled, message.clone())
            {
                Ok(state) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = format!("Privacy screen enabled={state}");
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            }
        }
        RemoteComputerOp::TerminalOp {
            op: sub_op,
            session_name,
            shell,
            input,
            command,
            cols,
            rows,
            timeout_ms,
            new_name,
        } => {
            let target = session_name.as_deref().unwrap_or("default");
            match sub_op.as_str() {
                "ls" => {
                    let list = engine.pty_mux.list_sessions();
                    result.ok = true;
                    result.exit_code = 0;
                    result.entries = list.iter().map(|s| s.name.clone()).collect();
                    result.stdout = serde_json::to_string(&list).unwrap_or_default();
                }
                "has" => {
                    let exists = engine.pty_mux.has_session(target);
                    result.ok = exists;
                    result.exit_code = if exists { 0 } else { 1 };
                    result.stdout = serde_json::json!({ "exists": exists }).to_string();
                }
                "new" | "open" => match engine.pty_mux.new_session(
                    session_name.as_deref(),
                    shell.as_deref(),
                    cols.unwrap_or(100),
                    rows.unwrap_or(28),
                    None,
                ) {
                    Ok(dto) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::to_string(&dto).unwrap_or_default();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                },
                "kill" => match engine.pty_mux.kill_session(target) {
                    Ok(killed) => {
                        result.ok = killed;
                        result.exit_code = if killed { 0 } else { 1 };
                        result.stdout = serde_json::json!({ "killed": killed }).to_string();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                },
                "rename" => {
                    let next = new_name.as_deref().unwrap_or("");
                    match engine.pty_mux.rename_session(target, next) {
                        Ok(dto) => {
                            result.ok = true;
                            result.exit_code = 0;
                            result.stdout = serde_json::to_string(&dto).unwrap_or_default();
                        }
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err.to_string();
                        }
                    }
                }
                "resize" => match engine.pty_mux.resize_session(
                    target,
                    cols.unwrap_or(100),
                    rows.unwrap_or(28),
                    true,
                    false,
                ) {
                    Ok(()) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = "resized".to_string();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                },
                "write" | "send" => {
                    let data = input.as_deref().unwrap_or("");
                    match engine.pty_mux.write_input(target, data.as_bytes()) {
                        Ok(()) => {
                            result.ok = true;
                            result.exit_code = 0;
                            result.stdout = format!("wrote {} bytes", data.len());
                        }
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err.to_string();
                        }
                    }
                }
                "read" => match engine.pty_mux.read_scrollback(target, Some(400)) {
                    Ok(txt) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = txt;
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                },
                "exec" => {
                    let cmd_str = command.as_deref().unwrap_or("");
                    let needs_spawn = match engine.pty_mux.get_session(target) {
                        Some(dto) if !dto.alive && session_name.is_none() => {
                            let _ = engine.pty_mux.kill_session(target);
                            true
                        }
                        None => true,
                        Some(_) => false,
                    };
                    let init_res = if needs_spawn {
                        engine
                            .pty_mux
                            .new_session(
                                Some(target),
                                shell.as_deref(),
                                cols.unwrap_or(100),
                                rows.unwrap_or(28),
                                None,
                            )
                            .map(|_| ())
                    } else {
                        Ok(())
                    };
                    if let Err(err) = init_res {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    } else {
                        let exec_outcome = tokio::select! {
                            res = engine.pty_mux.exec_command(target, cmd_str, timeout_ms.unwrap_or(15_000)) => Some(res),
                            _ = preemption.cancelled() => None,
                        };
                        match exec_outcome {
                            Some(Ok(exec_res)) => {
                                result.ok = !exec_res.timed_out && exec_res.exit_code == 0;
                                result.exit_code = exec_res.exit_code;
                                result.stdout =
                                    serde_json::to_string(&exec_res).unwrap_or_default();
                            }
                            Some(Err(err)) => {
                                result.exit_code = 1;
                                result.stderr = err.to_string();
                            }
                            None => {
                                result.exit_code = 499;
                                result.stderr =
                                    "preempted: terminal exec halted by local user kill switch"
                                        .to_string();
                            }
                        }
                    }
                }
                other => {
                    result.exit_code = 1;
                    result.stderr = format!("Unsupported terminal_op '{other}'");
                }
            }
        }
        RemoteComputerOp::TerminalStreamRead {
            session_id,
            since_seq,
            max_bytes,
        } => {
            let capped_bytes = max_bytes.unwrap_or(MAX_LOCAL_OUTPUT_BYTES).clamp(1024, 512 * 1024);
            match engine.pty_mux.read_output_since_bounded(
                session_id,
                since_seq.unwrap_or(0),
                Some(capped_bytes),
            ) {
                Ok((bytes, next_seq, alive)) => {
                    let data_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::json!({
                        "session_id": session_id,
                        "next_seq": next_seq,
                        "alive": alive,
                        "bytes": bytes.len(),
                        "data_b64": data_b64,
                        "text": text,
                    })
                    .to_string();
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            }
        }
        RemoteComputerOp::AccessibilityTree { max_depth } => {
            match engine.accessibility.capture_tree(*max_depth) {
                Ok(tree) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&tree).unwrap_or_default();
                }
                Err(err) => {
                    result.exit_code = 1;
                    result.stderr = err.to_string();
                }
            }
        }
        RemoteComputerOp::SemanticAction {
            element_id,
            action,
            value,
        } => match engine
            .accessibility
            .perform_semantic_action(element_id, action, value.as_deref())
        {
            Ok(()) => {
                result.ok = true;
                result.exit_code = 0;
                result.stdout = format!("semantic_action {action} on {element_id}");
            }
            Err(err) => {
                result.exit_code = 1;
                result.stderr = err.to_string();
            }
        },
        RemoteComputerOp::FileChunkOp {
            op: chunk_op,
            transfer_id,
            path,
            offset,
            data_b64,
            sha256,
            total_size: _,
        } => {
            if *offset > MAX_FILE_OFFSET_BYTES {
                result.exit_code = 1;
                result.stderr = format!(
                    "File chunk offset {offset} exceeds maximum permitted offset {MAX_FILE_OFFSET_BYTES}"
                );
                result.duration_ms = started.elapsed().as_millis() as u64;
                return result;
            }
            match chunk_op.as_str() {
                "read_chunk" => {
                    use tokio::io::AsyncSeekExt;
                    match resolve_safe_host_path(path, true) {
                        Ok(resolved) => match tokio::fs::File::open(&resolved).await {
                            Ok(mut file) => {
                                let meta_len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
                                if let Err(err) = file.seek(std::io::SeekFrom::Start(*offset)).await
                                {
                                    result.exit_code = 1;
                                    result.stderr = err.to_string();
                                } else {
                                    let mut buf = vec![0u8; DEFAULT_CHUNK_SIZE];
                                    match file.read(&mut buf).await {
                                        Ok(n) => {
                                            buf.truncate(n);
                                            let digest = hex_sha256(&buf);
                                            let b64 = base64::engine::general_purpose::STANDARD
                                                .encode(&buf);
                                            result.ok = true;
                                            result.exit_code = 0;
                                            result.stdout = serde_json::json!({
                                                "transfer_id": transfer_id,
                                                "path": path,
                                                "offset": offset,
                                                "size": n,
                                                "total_size": meta_len,
                                                "sha256": digest,
                                                "data_b64": b64,
                                            })
                                            .to_string();
                                        }
                                        Err(err) => {
                                            result.exit_code = 1;
                                            result.stderr = err.to_string();
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                result.exit_code = 1;
                                result.stderr = err.to_string();
                            }
                        },
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err;
                        }
                    }
                }
                "write_chunk" | "append" | "resume" => {
                    use tokio::io::{AsyncSeekExt, AsyncWriteExt};
                    let b64 = data_b64.as_deref().unwrap_or("").trim();
                    let max_b64_len = (MAX_FILE_CHUNK_BYTES * 4 / 3) + 16;
                    if b64.len() > max_b64_len {
                        result.exit_code = 1;
                        result.stderr = format!(
                            "Encoded chunk exceeds maximum permitted chunk size ({MAX_FILE_CHUNK_BYTES} bytes)"
                        );
                        result.duration_ms = started.elapsed().as_millis() as u64;
                        return result;
                    }
                    match resolve_safe_host_path(path, false) {
                        Ok(resolved) => {
                            match base64::engine::general_purpose::STANDARD.decode(b64) {
                                Ok(bytes) => {
                                    if bytes.len() > MAX_FILE_CHUNK_BYTES {
                                        result.exit_code = 1;
                                        result.stderr = format!(
                                            "Decoded chunk size {} exceeds limit {}",
                                            bytes.len(),
                                            MAX_FILE_CHUNK_BYTES
                                        );
                                        result.duration_ms = started.elapsed().as_millis() as u64;
                                        return result;
                                    }
                                    let actual_sha = hex_sha256(&bytes);
                                    if let Some(expected) =
                                        sha256.as_deref().filter(|s| !s.is_empty())
                                    {
                                        if !actual_sha.eq_ignore_ascii_case(expected) {
                                            result.exit_code = 1;
                                            result.stderr = format!(
                                                "SHA-256 mismatch at offset {offset}: expected {expected}, got {actual_sha}"
                                            );
                                            result.duration_ms =
                                                started.elapsed().as_millis() as u64;
                                            return result;
                                        }
                                    }
                                    if let Some(parent) = resolved.parent() {
                                        if !parent.as_os_str().is_empty() {
                                            let _ = tokio::fs::create_dir_all(parent).await;
                                        }
                                    }
                                    match tokio::fs::OpenOptions::new()
                                        .create(true)
                                        .write(true)
                                        .read(true)
                                        .open(&resolved)
                                        .await
                                    {
                                        Ok(mut file) => {
                                            if let Err(err) =
                                                file.seek(std::io::SeekFrom::Start(*offset)).await
                                            {
                                                result.exit_code = 1;
                                                result.stderr = err.to_string();
                                            } else if let Err(err) = file.write_all(&bytes).await {
                                                result.exit_code = 1;
                                                result.stderr = err.to_string();
                                            } else {
                                                let _ = file.flush().await;
                                                result.ok = true;
                                                result.exit_code = 0;
                                                result.stdout = serde_json::json!({
                                                    "transfer_id": transfer_id,
                                                    "path": path,
                                                    "offset": offset,
                                                    "bytes_written": bytes.len(),
                                                    "sha256": actual_sha,
                                                })
                                                .to_string();
                                            }
                                        }
                                        Err(err) => {
                                            result.exit_code = 1;
                                            result.stderr = err.to_string();
                                        }
                                    }
                                }
                                Err(err) => {
                                    result.exit_code = 1;
                                    result.stderr = format!("Invalid chunk base64: {err}");
                                }
                            }
                        }
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err;
                        }
                    }
                }
                "stat" => match resolve_safe_host_path(path, true) {
                    Ok(resolved) => match tokio::fs::metadata(&resolved).await {
                        Ok(meta) => {
                            result.ok = true;
                            result.exit_code = 0;
                            result.stdout = serde_json::json!({
                                "transfer_id": transfer_id,
                                "path": path,
                                "total_size": meta.len(),
                                "is_file": meta.is_file(),
                            })
                            .to_string();
                        }
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err.to_string();
                        }
                    },
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err;
                    }
                },
                other => {
                    result.exit_code = 1;
                    result.stderr = format!("Unsupported file chunk_op '{other}'");
                }
            }
        }
        RemoteComputerOp::FileTransferOp {
            op: transfer_op,
            transfer_id,
            local_path,
            remote_path,
            chunk_index,
            chunk_b64,
            total_size,
            sha256_hex,
        } => match transfer_op.trim().to_ascii_lowercase().as_str() {
            "list" => {
                let tasks = engine.file_transfers.list_tasks();
                result.ok = true;
                result.exit_code = 0;
                result.stdout = serde_json::to_string(&tasks).unwrap_or_default();
            }
            "status" | "get" => {
                let Some(tid) = transfer_id.as_deref().filter(|s| !s.trim().is_empty()) else {
                    result.exit_code = 1;
                    result.stderr = "transfer_id is required".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                match engine.file_transfers.get_task(tid) {
                    Some(task) => {
                        let missing = engine
                            .file_transfers
                            .missing_offsets(tid)
                            .unwrap_or_default();
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::json!({
                            "task": task,
                            "missing_offsets": missing,
                        })
                        .to_string();
                    }
                    None => {
                        result.exit_code = 404;
                        result.stderr = format!("Transfer '{tid}' not found");
                    }
                }
            }
            "init_upload" | "start_upload" => {
                // Controller is uploading a file TO this host -> create local receiver (Download) task.
                let dest_raw = remote_path
                    .as_deref()
                    .or(local_path.as_deref())
                    .unwrap_or("");
                let total = total_size.unwrap_or(0);
                if total > MAX_TRANSFER_BYTES {
                    result.exit_code = 1;
                    result.stderr =
                        format!("total_size {total} exceeds maximum {MAX_TRANSFER_BYTES}");
                } else {
                    match resolve_safe_host_path(dest_raw, false) {
                        Ok(dest_path) => {
                            let src_label = local_path.as_deref().unwrap_or(dest_raw);
                            match engine.file_transfers.create_download(
                                src_label,
                                &dest_path,
                                total,
                                sha256_hex.clone(),
                                FileConflictPolicy::Overwrite,
                            ) {
                                Ok(dto) => {
                                    result.ok = true;
                                    result.exit_code = 0;
                                    result.stdout =
                                        serde_json::to_string(&dto).unwrap_or_default();
                                }
                                Err(err) => {
                                    result.exit_code = 1;
                                    result.stderr = err.to_string();
                                }
                            }
                        }
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err;
                        }
                    }
                }
            }
            "init_download" | "start_download" => {
                // Controller is downloading a file FROM this host -> create local sender (Upload) task.
                let src_raw = remote_path
                    .as_deref()
                    .or(local_path.as_deref())
                    .unwrap_or("");
                match resolve_safe_host_path(src_raw, true) {
                    Ok(src_path) => {
                        let dst_label = local_path.as_deref().unwrap_or(src_raw);
                        match engine.file_transfers.create_upload(
                            &src_path,
                            dst_label,
                            FileConflictPolicy::Overwrite,
                        ) {
                            Ok(dto) => {
                                result.ok = true;
                                result.exit_code = 0;
                                result.stdout = serde_json::to_string(&dto).unwrap_or_default();
                            }
                            Err(err) => {
                                result.exit_code = 1;
                                result.stderr = err.to_string();
                            }
                        }
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err;
                    }
                }
            }
            "write_chunk" | "push_chunk" => {
                let Some(tid) = transfer_id.as_deref().filter(|s| !s.trim().is_empty()) else {
                    result.exit_code = 1;
                    result.stderr = "transfer_id is required".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                let Some(task) = engine.file_transfers.get_task(tid) else {
                    result.exit_code = 404;
                    result.stderr = format!("Transfer '{tid}' not found");
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                let b64 = chunk_b64.as_deref().unwrap_or("").trim();
                let max_b64_len = (MAX_FILE_CHUNK_BYTES * 4 / 3) + 16;
                if b64.len() > max_b64_len {
                    result.exit_code = 1;
                    result.stderr = "Encoded chunk exceeds maximum permitted size".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                }
                match base64::engine::general_purpose::STANDARD.decode(b64) {
                    Ok(bytes) => {
                        if bytes.len() > MAX_FILE_CHUNK_BYTES {
                            result.exit_code = 1;
                            result.stderr = "Decoded chunk exceeds maximum permitted size".to_string();
                        } else {
                            let idx = chunk_index.unwrap_or(0) as u64;
                            let offset = idx.saturating_mul(task.chunk_size.max(1) as u64);
                            let actual_sha = hex_sha256(&bytes);
                            if let Some(expected) =
                                sha256_hex.as_deref().filter(|s| !s.is_empty())
                            {
                                if !actual_sha.eq_ignore_ascii_case(expected) {
                                    result.exit_code = 1;
                                    result.stderr = format!(
                                        "Chunk SHA-256 mismatch: expected {expected}, got {actual_sha}"
                                    );
                                    result.duration_ms = started.elapsed().as_millis() as u64;
                                    return result;
                                }
                            }
                            let is_last =
                                offset.saturating_add(bytes.len() as u64) >= task.total_bytes;
                            let frame = FileChunkFrame {
                                transfer_id: tid.to_string(),
                                offset,
                                data: bytes,
                                sha256_hex: actual_sha,
                                is_last,
                            };
                            match engine.file_transfers.write_chunk(&frame) {
                                Ok(updated) => {
                                    result.ok = true;
                                    result.exit_code = 0;
                                    result.stdout =
                                        serde_json::to_string(&updated).unwrap_or_default();
                                }
                                Err(err) => {
                                    result.exit_code = 1;
                                    result.stderr = err.to_string();
                                }
                            }
                        }
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = format!("Invalid chunk_b64: {err}");
                    }
                }
            }
            "read_chunk" | "pull_chunk" => {
                let Some(tid) = transfer_id.as_deref().filter(|s| !s.trim().is_empty()) else {
                    result.exit_code = 1;
                    result.stderr = "transfer_id is required".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                let chunk_res = if let Some(idx) = chunk_index {
                    engine.file_transfers.read_chunk_at(tid, *idx as usize).map(Some)
                } else {
                    engine.file_transfers.read_next_chunk(tid)
                };
                let task_meta = engine.file_transfers.get_task(tid);
                match chunk_res {
                    Ok(Some(chunk)) => {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&chunk.data);
                        let (total_bytes, transferred_bytes) = task_meta
                            .as_ref()
                            .map(|t| (t.total_bytes, t.transferred_bytes))
                            .unwrap_or((chunk.offset.saturating_add(chunk.data.len() as u64), chunk.offset.saturating_add(chunk.data.len() as u64)));
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::json!({
                            "transfer_id": chunk.transfer_id,
                            "offset": chunk.offset,
                            "size": chunk.data.len(),
                            "total_bytes": total_bytes,
                            "transferred_bytes": transferred_bytes,
                            "sha256_hex": chunk.sha256_hex,
                            "is_last": chunk.is_last,
                            "chunk_b64": b64,
                        })
                        .to_string();
                    }
                    Ok(None) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::json!({
                            "transfer_id": tid,
                            "eof": true,
                        })
                        .to_string();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
            "pause" => {
                let Some(tid) = transfer_id.as_deref().filter(|s| !s.trim().is_empty()) else {
                    result.exit_code = 1;
                    result.stderr = "transfer_id is required".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                match engine.file_transfers.pause_task(tid) {
                    Ok(dto) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::to_string(&dto).unwrap_or_default();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
            "resume" => {
                let Some(tid) = transfer_id.as_deref().filter(|s| !s.trim().is_empty()) else {
                    result.exit_code = 1;
                    result.stderr = "transfer_id is required".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                match engine.file_transfers.resume_task(tid) {
                    Ok(dto) => {
                        let missing = engine
                            .file_transfers
                            .missing_offsets(tid)
                            .unwrap_or_default();
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::json!({
                            "task": dto,
                            "missing_offsets": missing,
                        })
                        .to_string();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
            "cancel" => {
                let Some(tid) = transfer_id.as_deref().filter(|s| !s.trim().is_empty()) else {
                    result.exit_code = 1;
                    result.stderr = "transfer_id is required".to_string();
                    result.duration_ms = started.elapsed().as_millis() as u64;
                    return result;
                };
                match engine.file_transfers.cancel_task(tid) {
                    Ok(dto) => {
                        result.ok = true;
                        result.exit_code = 0;
                        result.stdout = serde_json::to_string(&dto).unwrap_or_default();
                    }
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err.to_string();
                    }
                }
            }
            "stat" => {
                let raw = remote_path
                    .as_deref()
                    .or(local_path.as_deref())
                    .unwrap_or("");
                match resolve_safe_host_path(raw, true) {
                    Ok(resolved) => match tokio::fs::metadata(&resolved).await {
                        Ok(meta) => {
                            result.ok = true;
                            result.exit_code = 0;
                            result.stdout = serde_json::json!({
                                "path": raw,
                                "total_size": meta.len(),
                                "is_file": meta.is_file(),
                                "is_dir": meta.is_dir(),
                            })
                            .to_string();
                        }
                        Err(err) => {
                            result.exit_code = 1;
                            result.stderr = err.to_string();
                        }
                    },
                    Err(err) => {
                        result.exit_code = 1;
                        result.stderr = err;
                    }
                }
            }
            other => {
                result.exit_code = 1;
                result.stderr = format!("Unsupported file_transfer_op '{other}'");
            }
        },
        RemoteComputerOp::GetSessionTelemetry => {
            let active_sessions = engine.hub.list_sessions();
            let (session_id, rtt_ms, relay_mode) = active_sessions
                .first()
                .map(|s| {
                    (
                        s.session_id.clone(),
                        s.rtt_ms.unwrap_or(0),
                        format!("{:?}", s.relay_mode),
                    )
                })
                .unwrap_or_else(|| (command_id.to_string(), 0, "LocalHost".to_string()));
            let snapshot: RemoteSessionTelemetryDto = engine.capture.telemetry_snapshot(
                &session_id,
                rtt_ms,
                0.0,
                0,
                &relay_mode,
            );
            result.ok = true;
            result.exit_code = 0;
            result.stdout = serde_json::to_string(&snapshot).unwrap_or_default();
        }
        RemoteComputerOp::GetCapabilities => {
            let caps = engine.cua_runtime.get_capabilities();
            result.ok = true;
            result.exit_code = 0;
            result.stdout = serde_json::to_string(&caps).unwrap_or_default();
        }
        RemoteComputerOp::ListApps => {
            match run_blocking_cua_op_bounded(
                origin,
                CUA_READ_OP_TIMEOUT,
                &mut preemption,
                &mut local_ai_cancel_rx,
                local_ai_cancel_epoch,
                move || engine.cua_runtime.list_apps(),
            )
            .await
            {
                BoundedBlockingOutcome::Completed(Ok(apps)) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&apps).unwrap_or_default();
                }
                BoundedBlockingOutcome::Completed(Err(err)) => {
                    apply_cua_engine_error(&mut result, err)
                }
                BoundedBlockingOutcome::TimedOut => {
                    result.exit_code = 124;
                    result.stderr = format!(
                        "[timeout] list_apps timed out after {}s while querying desktop apps",
                        CUA_READ_OP_TIMEOUT.as_secs()
                    );
                }
                BoundedBlockingOutcome::Preempted => {
                    result.exit_code = 499;
                    result.stderr = "preempted: list_apps cancelled by user".to_string();
                }
                BoundedBlockingOutcome::JoinFailed(err) => {
                    result.stderr = format!("list_apps worker failed: {err}");
                }
            }
        }
        RemoteComputerOp::ListWindows { pid } => {
            let pid_copy = *pid;
            match run_blocking_cua_op_bounded(
                origin,
                CUA_READ_OP_TIMEOUT,
                &mut preemption,
                &mut local_ai_cancel_rx,
                local_ai_cancel_epoch,
                move || engine.cua_runtime.list_windows(pid_copy),
            )
            .await
            {
                BoundedBlockingOutcome::Completed(Ok(windows)) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&windows).unwrap_or_default();
                }
                BoundedBlockingOutcome::Completed(Err(err)) => {
                    apply_cua_engine_error(&mut result, err)
                }
                BoundedBlockingOutcome::TimedOut => {
                    result.exit_code = 124;
                    result.stderr = format!(
                        "[timeout] list_windows timed out after {}s while enumerating desktop windows",
                        CUA_READ_OP_TIMEOUT.as_secs()
                    );
                }
                BoundedBlockingOutcome::Preempted => {
                    result.exit_code = 499;
                    result.stderr = "preempted: list_windows cancelled by user".to_string();
                }
                BoundedBlockingOutcome::JoinFailed(err) => {
                    result.stderr = format!("list_windows worker failed: {err}");
                }
            }
        }
        RemoteComputerOp::GetWindowState {
            session_id,
            pid,
            window_id,
            max_depth,
            include_screenshot,
            capture_mode,
            crop_bounds,
            since,
            query,
            tree_format,
            include_accessibility_tree,
            max_image_dimension,
        } => {
            let effective_session = session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default")
                .to_string();
            let effective_include_screenshot = match (include_screenshot, capture_mode) {
                (Some(explicit), _) => *explicit,
                (None, Some(gpui_telegram_proto::WindowCaptureMode::Ax)) => false,
                (None, _) => true,
            };
            let req = WindowStateRequest {
                session_id: effective_session,
                pid: *pid,
                window_id: *window_id,
                max_depth: *max_depth,
                include_screenshot: effective_include_screenshot,
                capture_mode: *capture_mode,
                crop_bounds: *crop_bounds,
                since: since.clone(),
                query: query.clone(),
                tree_format: tree_format.clone(),
                include_accessibility_tree: *include_accessibility_tree,
                max_image_dimension: *max_image_dimension,
            };
            match run_blocking_cua_op_bounded(
                origin,
                CUA_WINDOW_STATE_TIMEOUT,
                &mut preemption,
                &mut local_ai_cancel_rx,
                local_ai_cancel_epoch,
                move || engine.cua_runtime.get_window_state(&req),
            )
            .await
            {
                BoundedBlockingOutcome::Completed(Ok(snapshot)) => {
                    result.frame_data_url = snapshot.frame_data_url.clone();
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&snapshot).unwrap_or_default();
                }
                BoundedBlockingOutcome::Completed(Err(err)) => {
                    apply_cua_engine_error(&mut result, err)
                }
                BoundedBlockingOutcome::TimedOut => {
                    result.exit_code = 124;
                    result.stderr = format!(
                        "[timeout] computer_window_state timed out after {}s (target window pid={} window_id={:?} may be busy or unresponsive; retry with capture_mode='vision' or include_accessibility_tree=false, or use built-in browser_* tools for websites)",
                        CUA_WINDOW_STATE_TIMEOUT.as_secs(),
                        pid,
                        window_id
                    );
                }
                BoundedBlockingOutcome::Preempted => {
                    result.exit_code = 499;
                    result.stderr =
                        "preempted: computer_window_state cancelled by user".to_string();
                }
                BoundedBlockingOutcome::JoinFailed(err) => {
                    result.stderr = format!("computer_window_state worker failed: {err}");
                }
            }
        }
        RemoteComputerOp::TargetedAction {
            session_id,
            target,
            delivery,
            action,
            element_token,
            x,
            y,
            end_x,
            end_y,
            scroll_x,
            scroll_y,
            text,
            key,
            modifiers,
            expected_frame_id,
            som_id,
            capture_id,
            coord_space,
            include_post_screenshot,
            rich_action,
        } => {
            let req = TargetedActionRequest {
                session_id: session_id.clone(),
                expected_override_epoch: Some(current_epoch),
                target: target.clone(),
                delivery: *delivery,
                action: action.clone(),
                element_token: element_token.clone(),
                x: *x,
                y: *y,
                end_x: *end_x,
                end_y: *end_y,
                scroll_x: *scroll_x,
                scroll_y: *scroll_y,
                text: text.clone(),
                key: key.clone(),
                modifiers: modifiers.clone(),
                expected_frame_id: *expected_frame_id,
                som_id: *som_id,
                capture_id: capture_id.clone(),
                coord_space: coord_space.clone(),
                include_post_screenshot: *include_post_screenshot,
                rich_action: rich_action.clone(),
            };
            let outcome = match origin {
                LocalOpOrigin::LocalAi => tokio::select! {
                    res = engine.cua_runtime.execute_targeted_action(&req) => Some(res),
                    _ = wait_local_ai_cancelled(&mut local_ai_cancel_rx, local_ai_cancel_epoch) => None,
                },
                _ => tokio::select! {
                    res = engine.cua_runtime.execute_targeted_action(&req) => Some(res),
                    _ = preemption.cancelled() => None,
                },
            };
            match outcome {
                Some(Ok(action_res)) => {
                    if action_res.post_frame_data_url.is_some() {
                        result.frame_data_url = action_res.post_frame_data_url.clone();
                    }
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&action_res).unwrap_or_default();
                }
                Some(Err(err)) => apply_cua_engine_error(&mut result, err),
                None => {
                    let _ = engine.input.release_all_modifiers();
                    result.exit_code = 499;
                    result.stderr = format!(
                        "preempted: targeted action interrupted by kill switch (override_epoch={})",
                        engine.hub.override_epoch()
                    );
                }
            }
        }
        RemoteComputerOp::InvokeMenu {
            session_id,
            pid,
            window_id,
            path,
            delivery,
        } => {
            let req = TargetedActionRequest {
                session_id: session_id.clone(),
                expected_override_epoch: Some(current_epoch),
                target: gpui_telegram_proto::ActionTarget::Window {
                    pid: *pid,
                    window_id: window_id.unwrap_or(0),
                },
                delivery: *delivery,
                action: "invoke_menu".to_string(),
                rich_action: Some(gpui_telegram_proto::RichCuaAction::InvokeMenu {
                    path: path.clone(),
                }),
                ..TargetedActionRequest::default()
            };
            match engine.cua_runtime.execute_targeted_action(&req).await {
                Ok(action_res) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&action_res).unwrap_or_default();
                }
                Err(err) => apply_cua_engine_error(&mut result, err),
            }
        }
        RemoteComputerOp::WindowManage {
            session_id,
            pid,
            window_id,
            op: win_op,
            x,
            y,
            width,
            height,
        } => {
            let req = TargetedActionRequest {
                session_id: session_id.clone(),
                expected_override_epoch: Some(current_epoch),
                target: gpui_telegram_proto::ActionTarget::Window {
                    pid: *pid,
                    window_id: *window_id,
                },
                delivery: gpui_telegram_proto::InputDeliveryMode::Auto,
                action: "window_manage".to_string(),
                rich_action: Some(gpui_telegram_proto::RichCuaAction::WindowManage {
                    op: win_op.clone(),
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                }),
                ..TargetedActionRequest::default()
            };
            match engine.cua_runtime.execute_targeted_action(&req).await {
                Ok(action_res) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&action_res).unwrap_or_default();
                }
                Err(err) => apply_cua_engine_error(&mut result, err),
            }
        }
        RemoteComputerOp::LaunchApp { target, args, urls } => {
            match fabushi_remote_engine::cua_rich_actions::execute_launch_app(target, args, urls) {
                Ok(out) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&out).unwrap_or_default();
                }
                Err(err) => apply_cua_engine_error(&mut result, err),
            }
        }
        RemoteComputerOp::KillApp { pid, bundle_id } => {
            match fabushi_remote_engine::cua_rich_actions::execute_kill_app(
                *pid,
                bundle_id.as_deref(),
            ) {
                Ok(out) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&out).unwrap_or_default();
                }
                Err(err) => apply_cua_engine_error(&mut result, err),
            }
        }
        RemoteComputerOp::ClipboardRead { include_text } => {
            match fabushi_remote_engine::cua_rich_actions::execute_clipboard_read(
                engine.cua_runtime.clipboard(),
                *include_text,
            ) {
                Ok(out) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = out.detail;
                }
                Err(err) => apply_cua_engine_error(&mut result, err),
            }
        }
        RemoteComputerOp::ClipboardWrite {
            text,
            image_path,
            file_path,
        } => {
            match fabushi_remote_engine::cua_rich_actions::execute_clipboard_write(
                engine.cua_runtime.clipboard(),
                text.as_deref(),
                image_path.as_deref(),
                file_path.as_deref(),
            ) {
                Ok(out) => {
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&out).unwrap_or_default();
                }
                Err(err) => apply_cua_engine_error(&mut result, err),
            }
        }
        RemoteComputerOp::VerifyState {
            session_id,
            pid,
            window_id,
            predicates,
            timeout_ms,
            stable_samples,
            include_screenshot,
        } => {
            let req = VerifyStateRequest {
                session_id: session_id.clone(),
                pid: *pid,
                window_id: *window_id,
                predicates: predicates.clone(),
                timeout_ms: *timeout_ms,
                stable_samples: *stable_samples,
                include_screenshot: include_screenshot.unwrap_or(false),
            };
            let outcome = tokio::select! {
                res = engine.cua_runtime.verify_state(&req) => Some(res),
                _ = preemption.cancelled() => None,
            };
            match outcome {
                Some(Ok(verify_res)) => {
                    result.frame_data_url = verify_res.frame_data_url.clone();
                    result.ok = true;
                    result.exit_code = 0;
                    result.stdout = serde_json::to_string(&verify_res).unwrap_or_default();
                }
                Some(Err(err)) => apply_cua_engine_error(&mut result, err),
                None => {
                    result.exit_code = 499;
                    result.stderr = format!(
                        "preempted: state verification interrupted by kill switch (override_epoch={})",
                        engine.hub.override_epoch()
                    );
                }
            }
        }
        RemoteComputerOp::ListPresence => {
            let presence = engine.cua_runtime.list_presence();
            result.ok = true;
            result.exit_code = 0;
            result.stdout = serde_json::to_string(&presence).unwrap_or_default();
        }
        RemoteComputerOp::TestConnection => {
            let (ip, os, res) = detect_local_host_info();
            result.ok = true;
            result.exit_code = 0;
            result.stdout = format!("Local device reachable: {} ({}, {})", ip, os, res);
        }
    }

    result.duration_ms = started.elapsed().as_millis() as u64;
    result
}

impl HttpClient {
    pub async fn list_computers(
        &self,
        token: &str,
    ) -> Result<ComputerListResponse, HttpClientError> {
        self.request_json(Method::GET, "/api/v1/computers", Some(token), None::<&()>)
            .await
    }

    pub async fn register_local_computer(
        &self,
        token: &str,
        req: &RegisterLocalComputerRequest,
    ) -> Result<ComputerNodeDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/computers/local/register",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn poll_local_computer_commands(
        &self,
        token: &str,
    ) -> Result<Vec<PendingComputerCommandDto>, HttpClientError> {
        self.request_vec_or_field(
            Method::GET,
            "/api/v1/computers/local/poll",
            Some(token),
            &["commands", "pending_commands", "items"],
        )
        .await
    }

    pub async fn approve_computer_command(
        &self,
        token: &str,
        command_id: &str,
        approved: bool,
    ) -> Result<PendingComputerCommandDto, HttpClientError> {
        let path = format!(
            "/api/v1/computers/commands/{}/approve",
            percent_encode_rfc3986(command_id)
        );
        let body = ApproveComputerCommandRequest { approved };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    pub async fn complete_computer_command(
        &self,
        token: &str,
        command_id: &str,
        result: &RemoteComputerCommandResult,
    ) -> Result<(), HttpClientError> {
        let path = format!(
            "/api/v1/computers/commands/{}/complete",
            percent_encode_rfc3986(command_id)
        );
        self.request_empty(Method::POST, &path, Some(token), Some(result))
            .await
    }

    pub async fn upsert_cloud_computer(
        &self,
        token: &str,
        req: &UpsertCloudComputerRequest,
    ) -> Result<ComputerNodeDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/computers/cloud",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn update_computer_policy(
        &self,
        token: &str,
        node_id: &str,
        req: &UpdateComputerPolicyRequest,
    ) -> Result<ComputerNodeDto, HttpClientError> {
        let path = format!(
            "/api/v1/computers/{}/policy",
            percent_encode_rfc3986(node_id)
        );
        self.request_json(Method::PATCH, &path, Some(token), Some(req))
            .await
    }

    pub async fn delete_computer(&self, token: &str, node_id: &str) -> Result<(), HttpClientError> {
        let path = format!("/api/v1/computers/{}", percent_encode_rfc3986(node_id));
        self.request_empty(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn test_computer_connection(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<RemoteComputerCommandResult, HttpClientError> {
        let path = format!("/api/v1/computers/{}/test", percent_encode_rfc3986(node_id));
        self.request_json(
            Method::POST,
            &path,
            Some(token),
            Some(&serde_json::json!({})),
        )
        .await
    }

    pub async fn execute_remote_computer_op(
        &self,
        token: &str,
        req: &RemoteComputerCommandRequest,
    ) -> Result<RemoteComputerCommandResult, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/computers/exec",
            Some(token),
            Some(req),
        )
        .await
    }

    fn parse_remote_op_json<T: serde::de::DeserializeOwned>(
        res: RemoteComputerCommandResult,
    ) -> Result<T, HttpClientError> {
        if !res.ok {
            let status = match res.exit_code {
                400..=599 => res.exit_code as u16,
                _ => 500,
            };
            let message = if res.stderr.trim().is_empty() {
                format!(
                    "Remote computer operation failed with exit_code={}",
                    res.exit_code
                )
            } else {
                res.stderr
            };
            return Err(HttpClientError::Api { status, message });
        }
        serde_json::from_str(&res.stdout).map_err(HttpClientError::Serialization)
    }

    async fn execute_node_computer_op(
        &self,
        token: &str,
        node_id: &str,
        operation: RemoteComputerOp,
    ) -> Result<RemoteComputerCommandResult, HttpClientError> {
        let device_id = self.device_id();
        let req = RemoteComputerCommandRequest {
            node_id: node_id.to_string(),
            caller_device_id: Some(device_id.clone()),
            caller_bot_id: None,
            caller_label: format!("Device {device_id}"),
            operation,
        };
        self.execute_remote_computer_op(token, &req).await
    }

    pub async fn get_computer_capabilities(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<HostCapabilitiesDto, HttpClientError> {
        let res = self
            .execute_node_computer_op(token, node_id, RemoteComputerOp::GetCapabilities)
            .await?;
        Self::parse_remote_op_json(res)
    }

    pub async fn list_computer_apps(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<Vec<AppInfoDto>, HttpClientError> {
        let res = self
            .execute_node_computer_op(token, node_id, RemoteComputerOp::ListApps)
            .await?;
        Self::parse_remote_op_json(res)
    }

    pub async fn list_computer_windows(
        &self,
        token: &str,
        node_id: &str,
        pid: Option<u32>,
    ) -> Result<Vec<WindowInfoDto>, HttpClientError> {
        let res = self
            .execute_node_computer_op(token, node_id, RemoteComputerOp::ListWindows { pid })
            .await?;
        Self::parse_remote_op_json(res)
    }

    pub async fn get_computer_window_state(
        &self,
        token: &str,
        node_id: &str,
        req: &WindowStateRequest,
    ) -> Result<WindowStateSnapshotDto, HttpClientError> {
        let session_id = (!req.session_id.trim().is_empty()).then(|| req.session_id.clone());
        let res = self
            .execute_node_computer_op(
                token,
                node_id,
                RemoteComputerOp::GetWindowState {
                    session_id,
                    pid: req.pid,
                    window_id: req.window_id,
                    max_depth: req.max_depth,
                    include_screenshot: Some(req.include_screenshot),
                    capture_mode: req.capture_mode,
                    crop_bounds: req.crop_bounds,
                    since: req.since.clone(),
                    query: req.query.clone(),
                    tree_format: req.tree_format.clone(),
                    include_accessibility_tree: req.include_accessibility_tree,
                    max_image_dimension: req.max_image_dimension,
                },
            )
            .await?;
        Self::parse_remote_op_json(res)
    }

    pub async fn execute_targeted_computer_action(
        &self,
        token: &str,
        node_id: &str,
        req: &TargetedActionRequest,
    ) -> Result<RemoteComputerCommandResult, HttpClientError> {
        self.execute_node_computer_op(
            token,
            node_id,
            RemoteComputerOp::TargetedAction {
                session_id: req.session_id.clone(),
                target: req.target.clone(),
                delivery: req.delivery,
                action: req.action.clone(),
                element_token: req.element_token.clone(),
                x: req.x,
                y: req.y,
                end_x: req.end_x,
                end_y: req.end_y,
                scroll_x: req.scroll_x,
                scroll_y: req.scroll_y,
                text: req.text.clone(),
                key: req.key.clone(),
                modifiers: req.modifiers.clone(),
                expected_frame_id: req.expected_frame_id,
                som_id: req.som_id,
                capture_id: req.capture_id.clone(),
                coord_space: req.coord_space.clone(),
                include_post_screenshot: req.include_post_screenshot,
                rich_action: req.rich_action.clone(),
            },
        )
        .await
    }

    pub async fn verify_computer_state(
        &self,
        token: &str,
        node_id: &str,
        req: &VerifyStateRequest,
    ) -> Result<VerifyStateResultDto, HttpClientError> {
        let res = self
            .execute_node_computer_op(
                token,
                node_id,
                RemoteComputerOp::VerifyState {
                    session_id: req.session_id.clone(),
                    pid: req.pid,
                    window_id: req.window_id,
                    predicates: req.predicates.clone(),
                    timeout_ms: req.timeout_ms,
                    stable_samples: req.stable_samples,
                    include_screenshot: Some(req.include_screenshot),
                },
            )
            .await?;
        Self::parse_remote_op_json(res)
    }

    pub async fn list_computer_presence(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<Vec<AgentCursorPresenceDto>, HttpClientError> {
        let res = self
            .execute_node_computer_op(token, node_id, RemoteComputerOp::ListPresence)
            .await?;
        Self::parse_remote_op_json(res)
    }

    pub async fn get_bot_computer_profile(
        &self,
        token: &str,
        bot_id: u64,
    ) -> Result<BotComputerProfileDto, HttpClientError> {
        let path = format!("/api/v1/bots/{}/computer", bot_id);
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn update_bot_computer_profile(
        &self,
        token: &str,
        bot_id: u64,
        req: &UpdateBotComputerRequest,
    ) -> Result<BotComputerProfileDto, HttpClientError> {
        let path = format!("/api/v1/bots/{}/computer", bot_id);
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn register_tailnet(
        &self,
        token: &str,
        req: &TailnetRegisterRequest,
    ) -> Result<TailnetNetMap, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/tailnet/register",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn get_tailnet_netmap(&self, token: &str) -> Result<TailnetNetMap, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/tailnet/netmap",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn get_tailnet_stun(
        &self,
        token: &str,
    ) -> Result<TailnetStunResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/tailnet/stun",
            Some(token),
            None::<&()>,
        )
        .await
    }

    /// Registers or refreshes the current local host machine using `self.device_id()`.
    pub async fn register_current_host_computer(
        &self,
        token: &str,
    ) -> Result<ComputerNodeDto, HttpClientError> {
        let req = build_local_register_request(self.device_id());
        self.register_local_computer(token, &req).await
    }

    /// Polls pending local computer commands, executes those not blocked on approval,
    /// and posts their results back to `/api/v1/computers/commands/{command_id}/complete`.
    pub async fn process_ready_local_computer_commands(
        &self,
        token: &str,
    ) -> Result<Vec<PendingComputerCommandDto>, HttpClientError> {
        let pending = self.poll_local_computer_commands(token).await?;
        let mut processed = Vec::new();
        for cmd in pending {
            if cmd.requires_user_approval && !cmd.approved {
                continue;
            }
            let Some(exec_res) = execute_approved_local_computer_command_once(&cmd).await else {
                continue;
            };
            self.complete_computer_command(token, &cmd.command_id, &exec_res)
                .await?;
            processed.push(cmd);
        }
        Ok(processed)
    }

    pub async fn get_remote_assist_info(
        &self,
        token: &str,
    ) -> Result<RemoteAssistConfigDto, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/remote/assist/info",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn reset_remote_assist_code(
        &self,
        token: &str,
    ) -> Result<RemoteAssistConfigDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/remote/assist/reset-code",
            Some(token),
            Some(&serde_json::json!({})),
        )
        .await
    }

    pub async fn set_remote_assist_code(
        &self,
        token: &str,
        code: &str,
    ) -> Result<RemoteAssistConfigDto, HttpClientError> {
        let req = AssistSetCodeRequest {
            code: code.to_string(),
        };
        self.request_json(
            Method::POST,
            "/api/v1/remote/assist/set-code",
            Some(token),
            Some(&req),
        )
        .await
    }

    pub async fn set_remote_assist_allow(
        &self,
        token: &str,
        allow_assist: bool,
    ) -> Result<RemoteAssistConfigDto, HttpClientError> {
        let req = AssistAllowRequest { allow_assist };
        self.request_json(
            Method::POST,
            "/api/v1/remote/assist/allow",
            Some(token),
            Some(&req),
        )
        .await
    }

    pub async fn start_remote_assist(
        &self,
        token: &str,
        req: &AssistStartRequest,
    ) -> Result<AssistStartResponse, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/remote/assist/start",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn list_remote_sessions(
        &self,
        token: &str,
    ) -> Result<RemoteSessionsResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/remote/sessions",
            Some(token),
            None::<&()>,
        )
        .await
    }

    pub async fn disconnect_remote_session(
        &self,
        token: &str,
        session_id: &str,
    ) -> Result<(), HttpClientError> {
        let req = RemoteSessionDisconnectRequest {
            session_id: session_id.to_string(),
        };
        self.request_empty(
            Method::POST,
            "/api/v1/remote/sessions/disconnect",
            Some(token),
            Some(&req),
        )
        .await
    }

    pub async fn disconnect_all_remote_sessions(
        &self,
        token: &str,
    ) -> Result<serde_json::Value, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/remote/sessions/disconnect-all",
            Some(token),
            Some(&serde_json::json!({})),
        )
        .await
    }

    pub async fn list_mcp_grants(
        &self,
        token: &str,
    ) -> Result<McpOAuthGrantsResponse, HttpClientError> {
        self.request_json(Method::GET, "/api/v1/mcp/grants", Some(token), None::<&()>)
            .await
    }

    pub async fn revoke_mcp_grant(
        &self,
        token: &str,
        family_id: &str,
    ) -> Result<(), HttpClientError> {
        let path = format!("/api/v1/mcp/grants/{}", percent_encode_rfc3986(family_id));
        self.request_empty(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    /// Explicitly marks a local device offline during graceful shutdown or when remote control is toggled off.
    pub async fn notify_device_offline(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<(), HttpClientError> {
        let path = format!(
            "/api/v1/fabushi/remote/devices/{}/offline",
            percent_encode_rfc3986(node_id)
        );
        self.request_empty(
            Method::POST,
            &path,
            Some(token),
            Some(&serde_json::json!({})),
        )
        .await
    }

    /// Host responds (accept/reject + granular permissions) to an incoming Remote Assist session request.
    pub async fn respond_remote_assist(
        &self,
        token: &str,
        session_id: &str,
        req: &RemoteAssistRespondRequest,
    ) -> Result<serde_json::Value, HttpClientError> {
        let path = format!(
            "/api/v1/fabushi/remote/assist/sessions/{}/respond",
            percent_encode_rfc3986(session_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Reports live remote-session telemetry (RTT, FPS, bitrate, encode/decode ms, codec, relay mode).
    pub async fn report_remote_session_telemetry(
        &self,
        token: &str,
        session_id: &str,
        telemetry: &RemoteSessionTelemetryDto,
    ) -> Result<(), HttpClientError> {
        let path = format!(
            "/api/v1/fabushi/remote/sessions/{}/telemetry",
            percent_encode_rfc3986(session_id)
        );
        self.request_empty(Method::POST, &path, Some(token), Some(telemetry))
            .await
    }

    /// Sends a WebRTC signaling frame for a remote-control or Remote Assist session
    /// (supports both account Bearer tokens and `fbrelay_*` temporary assist relay tokens).
    pub async fn send_remote_webrtc_signal(
        &self,
        token: &str,
        req: &RemoteWebRtcSignalRequest,
    ) -> Result<serde_json::Value, HttpClientError> {
        match self
            .request_json(
                Method::POST,
                "/api/v1/fabushi/remote/webrtc/signal",
                Some(token),
                Some(req),
            )
            .await
        {
            Err(HttpClientError::Api {
                status: 404 | 405, ..
            }) => {
                self.request_json(
                    Method::POST,
                    "/api/v1/remote/webrtc/signal",
                    Some(token),
                    Some(req),
                )
                .await
            }
            other => other,
        }
    }

    /// Fetches ephemeral WebRTC ICE / TURN server credentials for remote-desktop P2P sessions.
    pub async fn get_webrtc_ice_servers(
        &self,
        token: &str,
    ) -> Result<serde_json::Value, HttpClientError> {
        match self
            .request_json(
                Method::GET,
                "/api/v1/fabushi/remote/ice-servers",
                Some(token),
                None::<&()>,
            )
            .await
        {
            Err(HttpClientError::Api {
                status: 404 | 405, ..
            }) => {
                self.request_json(
                    Method::GET,
                    "/api/v1/webrtc/turn_credentials",
                    Some(token),
                    None::<&()>,
                )
                .await
            }
            other => other,
        }
    }

    /// Fetches the remote-control command/session audit log for the current user.
    pub async fn list_remote_audit(
        &self,
        token: &str,
        limit: Option<usize>,
    ) -> Result<RemoteAuditListResponse, HttpClientError> {
        let path = match limit {
            Some(n) => format!("/api/v1/fabushi/remote/audit?limit={}", n.clamp(1, 500)),
            None => "/api/v1/fabushi/remote/audit".to_string(),
        };
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Fetches the latest device desktop preview thumbnail as a `data:image/...;base64,...` URL
    /// (returns `Ok(None)` on HTTP 204/404 or empty thumbnail).
    pub async fn fetch_device_thumbnail(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<Option<String>, HttpClientError> {
        let client = self.client.clone();
        let path = format!(
            "/api/v1/fabushi/remote/devices/{}/thumbnail",
            percent_encode_rfc3986(node_id)
        );
        let url = self.endpoint_url(&path);
        let bearer = token.to_string();
        self.run_on_tokio(async move {
            let resp = client.get(&url).bearer_auth(&bearer).send().await?;
            let status = resp.status();
            if status == reqwest::StatusCode::NOT_FOUND
                || status == reqwest::StatusCode::NO_CONTENT
            {
                return Ok(None);
            }
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(extract_api_error(status, &text));
            }
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if content_type.starts_with("image/") {
                let mime = content_type
                    .split(';')
                    .next()
                    .unwrap_or("image/jpeg")
                    .trim();
                let bytes = resp.bytes().await?;
                if bytes.is_empty() {
                    return Ok(None);
                }
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                return Ok(Some(format!("data:{mime};base64,{b64}")));
            }
            let text = resp.text().await?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.starts_with("data:image/") {
                return Ok(Some(trimmed.to_string()));
            }
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                let extracted = val
                    .get("thumbnail_data_url")
                    .or_else(|| val.get("frame_data_url"))
                    .or_else(|| val.get("data_url"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                if extracted.is_some() {
                    return Ok(extracted);
                }
                if let Some(b64) = val
                    .get("data_b64")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let mime = val
                        .get("mime_type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("image/jpeg");
                    return Ok(Some(format!("data:{mime};base64,{b64}")));
                }
            }
            Ok(None)
        })
        .await
    }

    /// Fetches the active Fabushi Computer-Use 3.0 fusion session state (mode, privacy scope,
    /// active drawings, recent six-clock latency waterfall, and guard status).
    pub async fn get_cua_fusion_state(
        &self,
        token: &str,
        session_id: &str,
    ) -> Result<CuaFusionStateDto, HttpClientError> {
        let path = format!(
            "/api/v1/fabushi/computers/fusion/state?session_id={}",
            percent_encode_rfc3986(session_id)
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Updates Fabushi Computer-Use 3.0 session interaction mode, `drive_consent`, capture privacy
    /// scope, pointer tolerance, `draw_visible`, or per-vendor disclosure consent.
    pub async fn update_cua_fusion_mode(
        &self,
        token: &str,
        req: &CuaModeUpdateRequestDto,
    ) -> Result<CuaFusionStateDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/computers/fusion/mode",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Applies a Guide / Draw overlay command (or clears active drawings) on a CUA 3.0 session.
    pub async fn apply_cua_fusion_draw(
        &self,
        token: &str,
        req: &CuaDrawRequestDto,
    ) -> Result<CuaFusionStateDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/computers/fusion/draw",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Evaluates a zero-model deterministic instant command through Fabushi's safety & mode preflight.
    pub async fn evaluate_cua_fusion_instant(
        &self,
        token: &str,
        req: &CuaInstantRequestDto,
    ) -> Result<CuaInstantResponseDto, HttpClientError> {
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/computers/fusion/instant",
            Some(token),
            Some(req),
        )
        .await
    }
}

/// Hard ceiling on incoming `fabushi-guestd` HTTP JSON responses (16 MiB).
const MAX_GUESTD_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling on incoming `fabushi-guestd` `/media` WebSocket JSON messages (6 MiB).
const MAX_GUESTD_WS_MSG_BYTES: usize = 6 * 1024 * 1024;
/// Hard ceiling on Teleport tar archive payload bytes built on the client (16 MiB).
const MAX_CLIENT_TELEPORT_TAR_BYTES: usize = 16 * 1024 * 1024;

/// Validates that a `fabushi-guestd` HTTP or WebSocket URL resolves strictly to loopback
/// (`127.0.0.1`, `localhost`, or `::1`), refusing remote/SSRF targets fail-closed.
pub fn validate_loopback_guestd_url(raw_url: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("empty guestd endpoint URL".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid guestd URL '{trimmed}': {e}"))?;
    match parsed.scheme() {
        "http" | "https" | "ws" | "wss" => {}
        other => {
            return Err(format!("unsupported guestd URL scheme '{other}'"));
        }
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "guestd URL missing host".to_string())?;
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]";
    if !is_loopback {
        return Err(format!(
            "refused non-loopback guestd host '{host}' (loopback-only invariant)"
        ));
    }
    Ok(parsed)
}

fn build_loopback_guestd_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("failed to build loopback HTTP client: {e}"))
}

async fn read_bounded_http_body(resp: reqwest::Response) -> Result<Vec<u8>, String> {
    use futures::StreamExt as _;
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("failed reading guestd response body: {e}"))?;
        if buf.len().saturating_add(bytes.len()) > MAX_GUESTD_HTTP_BODY_BYTES {
            return Err("guestd HTTP response exceeded 16 MiB safety limit".to_string());
        }
        buf.extend_from_slice(&bytes);
    }
    Ok(buf)
}

/// Opens a ticketed media stream session on a loopback `fabushi-guestd` sandbox daemon.
pub async fn guestd_open_window_stream(
    endpoint_loopback: &str,
    bearer_token: Option<&str>,
    req: &gpui_telegram_proto::remote_control_contracts::OpenWindowStreamRequest,
) -> Result<gpui_telegram_proto::remote_control_contracts::WindowStreamTicketDto, String> {
    let base = validate_loopback_guestd_url(endpoint_loopback)?;
    let url = format!(
        "{}/api/v1/guest/media/open",
        base.as_str().trim_end_matches('/')
    );
    let client = build_loopback_guestd_http_client()?;
    let mut rb = client.post(&url).json(req);
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        rb = rb.bearer_auth(tok);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| format!("guestd media/open request failed: {e}"))?;
    let status = resp.status();
    let bytes = read_bounded_http_body(resp).await?;
    if !status.is_success() {
        return Err(format!(
            "guestd media/open rejected ({}): {}",
            status.as_u16(),
            String::from_utf8_lossy(&bytes)
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid WindowStreamTicketDto JSON from guestd: {e}"))
}

/// Closes an active media stream session on a loopback `fabushi-guestd` daemon.
pub async fn guestd_close_window_stream(
    endpoint_loopback: &str,
    bearer_token: Option<&str>,
    session_id: &str,
) -> Result<(), String> {
    let base = validate_loopback_guestd_url(endpoint_loopback)?;
    let sid = percent_encode_rfc3986(session_id.trim());
    let url = format!(
        "{}/api/v1/guest/media/{sid}",
        base.as_str().trim_end_matches('/')
    );
    let client = build_loopback_guestd_http_client()?;
    let mut rb = client.delete(&url);
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        rb = rb.bearer_auth(tok);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| format!("guestd media close failed: {e}"))?;
    if resp.status().is_success() || resp.status().as_u16() == 404 || resp.status().as_u16() == 410 {
        Ok(())
    } else {
        Err(format!("guestd media close returned HTTP {}", resp.status().as_u16()))
    }
}

/// Lists recent structured action trajectories recorded inside a loopback `fabushi-guestd` sandbox.
pub async fn guestd_list_trajectories(
    endpoint_loopback: &str,
    bearer_token: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<gpui_telegram_proto::computer_contracts::CuaTrajectoryDto>, String> {
    let base = validate_loopback_guestd_url(endpoint_loopback)?;
    let mut url = format!(
        "{}/api/v1/guest/trajectories",
        base.as_str().trim_end_matches('/')
    );
    if let Some(lim) = limit {
        url.push_str(&format!("?limit={}", lim.clamp(1, 64)));
    }
    let client = build_loopback_guestd_http_client()?;
    let mut rb = client.get(&url);
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        rb = rb.bearer_auth(tok);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| format!("guestd trajectories request failed: {e}"))?;
    let status = resp.status();
    let bytes = read_bounded_http_body(resp).await?;
    if !status.is_success() {
        return Err(format!(
            "guestd trajectories rejected ({}): {}",
            status.as_u16(),
            String::from_utf8_lossy(&bytes)
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid Vec<CuaTrajectoryDto> JSON from guestd: {e}"))
}

/// Calls `POST /api/v1/guest/teleport/import` on a loopback `fabushi-guestd` sandbox daemon
/// with a user-confirmed [`TeleportApprovalDto`] and SHA-256 verified POSIX tar archive.
pub async fn guestd_import_teleport(
    endpoint_loopback: &str,
    bearer_token: Option<&str>,
    manifest: &gpui_telegram_proto::computer_contracts::TeleportManifestDto,
    approval: &gpui_telegram_proto::computer_contracts::TeleportApprovalDto,
    archive_bytes: &[u8],
) -> Result<gpui_telegram_proto::computer_contracts::TeleportTransferResultDto, String> {
    let base = validate_loopback_guestd_url(endpoint_loopback)?;
    if archive_bytes.len() > MAX_CLIENT_TELEPORT_TAR_BYTES {
        return Err("Teleport archive exceeds 16 MiB client safety cap".to_string());
    }
    manifest.validate_approval(approval)?;
    let url = format!(
        "{}/api/v1/guest/teleport/import",
        base.as_str().trim_end_matches('/')
    );
    let archive_b64 = base64::engine::general_purpose::STANDARD.encode(archive_bytes);
    let body = serde_json::json!({
        "approval": approval,
        "manifest": manifest,
        "archive_b64": archive_b64,
    });
    let client = build_loopback_guestd_http_client()?;
    let mut rb = client.post(&url).json(&body);
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        rb = rb.bearer_auth(tok);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| format!("guestd teleport/import request failed: {e}"))?;
    let bytes = read_bounded_http_body(resp).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid TeleportTransferResultDto from guestd: {e}"))
}

/// Builds a strictly confined POSIX ustar tar archive from `(relative_path, content_bytes)` pairs
/// compatible with `fabushi-guestd`'s `/api/v1/guest/teleport/import` extractor.
///
/// Rejects absolute paths, `..` traversal segments, backslashes, NUL bytes, and archives > 16 MiB.
pub fn build_posix_ustar_teleport_archive(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for (raw_name, data) in entries {
        let clean = raw_name.trim().trim_start_matches("./");
        if clean.is_empty()
            || clean.starts_with('/')
            || clean.contains('\\')
            || clean.contains('\0')
            || clean.split('/').any(|seg| seg == ".." || seg.is_empty())
        {
            return Err(format!(
                "refused unsafe Teleport archive entry path '{raw_name}'"
            ));
        }
        let name_bytes = clean.as_bytes();
        if name_bytes.len() > 100 {
            return Err(format!(
                "Teleport entry filename exceeds 100-byte ustar limit: '{clean}'"
            ));
        }
        let padded_data_len = (data.len() + 511) & !511;
        if out
            .len()
            .saturating_add(512)
            .saturating_add(padded_data_len)
            .saturating_add(1024)
            > MAX_CLIENT_TELEPORT_TAR_BYTES
        {
            return Err("Teleport tar archive exceeds 16 MiB client safety cap".to_string());
        }

        let mut header = [0u8; 512];
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        // mode: 0000644\0
        header[100..108].copy_from_slice(b"0000644\0");
        // uid / gid: 0000000\0
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        // size in 11 octal digits + NUL
        let size_oct = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        // mtime
        let mtime = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mtime_oct = format!("{mtime:011o}\0");
        header[136..148].copy_from_slice(mtime_oct.as_bytes());
        // checksum field filled with spaces during checksum calculation
        header[148..156].fill(b' ');
        // typeflag '0' (regular file)
        header[156] = b'0';
        // ustar magic + version
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");

        let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let chk_oct = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(chk_oct.as_bytes());

        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let pad = padded_data_len - data.len();
        if pad > 0 {
            out.resize(out.len() + pad, 0u8);
        }
    }
    // Standard POSIX tar two 512-byte zero blocks trailer.
    out.resize(out.len() + 1024, 0u8);
    Ok(out)
}

/// Incoming events parsed from a ticketed `fabushi-guestd` `/media` WebSocket session.
#[derive(Debug, Clone)]
pub enum GuestdMediaEvent {
    Frame(gpui_telegram_proto::remote_control_contracts::WindowStreamFrameDto),
    Presence(Vec<AgentCursorPresenceDto>),
    TakeoverState(gpui_telegram_proto::computer_contracts::TakeoverController),
    Error { code: String, message: String },
    Closed(String),
}

/// Outbound interactive commands forwarded over a live `fabushi-guestd` `/media` WebSocket.
#[derive(Debug, Clone)]
pub enum GuestdMediaClientCmd {
    Pointer {
        action: String,
        nx: f32,
        ny: f32,
        scroll_x: Option<i32>,
        scroll_y: Option<i32>,
    },
    Keyboard {
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
    },
    Takeover,
    Handback,
    RequestKeyframe,
    Close,
}

/// Connects to a ticketed `fabushi-guestd` `/media` WebSocket stream, enforcing loopback-only
/// validation when `ticket.policy.loopback_only` is set and capping inbound frame sizes.
pub async fn spawn_guestd_media_ws_stream(
    ticket: &gpui_telegram_proto::remote_control_contracts::WindowStreamTicketDto,
) -> Result<
    (
        tokio::sync::mpsc::UnboundedSender<GuestdMediaClientCmd>,
        tokio::sync::mpsc::UnboundedReceiver<GuestdMediaEvent>,
    ),
    String,
> {
    use futures::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    use tokio_tungstenite::tungstenite::Message;

    if ticket.policy.loopback_only {
        validate_loopback_guestd_url(&ticket.media_ws_url)?;
    }
    let mut req = ticket
        .media_ws_url
        .as_str()
        .into_client_request()
        .map_err(|e| format!("invalid guestd media WS URL: {e}"))?;
    if let Some(tok) = ticket
        .ticket_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(val) =
            tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&format!(
                "fabushi.media.v1, fabushi.ticket.{tok}"
            ))
        {
            req.headers_mut().insert("Sec-WebSocket-Protocol", val);
        }
    }

    let (ws_stream, _resp) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(req),
    )
    .await
    .map_err(|_| "guestd media WebSocket connection timed out".to_string())?
    .map_err(|e| format!("guestd media WebSocket connect failed: {e}"))?;

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<GuestdMediaClientCmd>();
    let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel::<GuestdMediaEvent>();

    tokio::spawn(async move {
        let mut close_reason = "disconnected".to_string();
        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        GuestdMediaClientCmd::Close => {
                            let _ = ws_sink.send(Message::Text(r#"{"type":"close"}"#.into())).await;
                            let _ = ws_sink.close().await;
                            close_reason = "client_closed".to_string();
                            break;
                        }
                        other => {
                            let payload = match other {
                                GuestdMediaClientCmd::Pointer { action, nx, ny, scroll_x, scroll_y } => serde_json::json!({
                                    "type": "pointer",
                                    "action": action,
                                    "nx": nx,
                                    "ny": ny,
                                    "scroll_x": scroll_x,
                                    "scroll_y": scroll_y,
                                }),
                                GuestdMediaClientCmd::Keyboard { action, key, text, modifiers } => serde_json::json!({
                                    "type": "keyboard",
                                    "action": action,
                                    "key": key,
                                    "text": text,
                                    "modifiers": modifiers,
                                }),
                                GuestdMediaClientCmd::Takeover => serde_json::json!({ "type": "takeover" }),
                                GuestdMediaClientCmd::Handback => serde_json::json!({ "type": "handback" }),
                                GuestdMediaClientCmd::RequestKeyframe => serde_json::json!({ "type": "request_keyframe" }),
                                GuestdMediaClientCmd::Close => unreachable!(),
                            };
                            if ws_sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                                close_reason = "write_failed".to_string();
                                break;
                            }
                        }
                    }
                }
                msg_opt = ws_source.next() => {
                    let Some(msg_res) = msg_opt else {
                        break;
                    };
                    match msg_res {
                        Ok(Message::Text(txt)) => {
                            if txt.len() > MAX_GUESTD_WS_MSG_BYTES {
                                let _ = ev_tx.send(GuestdMediaEvent::Error {
                                    code: "frame_too_large".to_string(),
                                    message: "Incoming media WS message exceeded 6 MiB safety cap".to_string(),
                                });
                                continue;
                            }
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
                                match val.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                                    "frame" => {
                                        if let Some(f_val) = val.get("frame") {
                                            if let Ok(frame) = serde_json::from_value(f_val.clone()) {
                                                let _ = ev_tx.send(GuestdMediaEvent::Frame(frame));
                                            }
                                        }
                                    }
                                    "presence" => {
                                        if let Some(c_val) = val.get("cursors") {
                                            if let Ok(cursors) = serde_json::from_value(c_val.clone()) {
                                                let _ = ev_tx.send(GuestdMediaEvent::Presence(cursors));
                                            }
                                        }
                                    }
                                    "takeover_state" => {
                                        if let Some(c_val) = val.get("controller") {
                                            if let Ok(ctrl) = serde_json::from_value(c_val.clone()) {
                                                let _ = ev_tx.send(GuestdMediaEvent::TakeoverState(ctrl));
                                            }
                                        }
                                    }
                                    "error" => {
                                        let code = val.get("code").and_then(|v| v.as_str()).unwrap_or("error").to_string();
                                        let message = val.get("message").and_then(|v| v.as_str()).unwrap_or("media stream error").to_string();
                                        let _ = ev_tx.send(GuestdMediaEvent::Error { code, message });
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(Message::Close(frame)) => {
                            close_reason = frame
                                .map(|f| f.reason.to_string())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "remote_closed".to_string());
                            break;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            close_reason = format!("ws_error: {e}");
                            break;
                        }
                    }
                }
            }
        }
        let _ = ev_tx.send(GuestdMediaEvent::Closed(close_reason));
    });

    Ok((cmd_tx, ev_rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_proto::remote_control_contracts::{
        FileTransferTaskDto, RemoteStreamFrameDto, RemoteStreamSettingsDto, StreamQuality,
    };

    fn test_engine_guard() -> parking_lot::MutexGuard<'static, ()> {
        static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let guard = TEST_LOCK.get_or_init(|| Mutex::new(())).lock();
        fabushi_remote_engine::set_headless_test_mode(true);
        shared_remote_engine().reset_kill_switch();
        guard
    }

    #[tokio::test]
    async fn kill_switch_blocks_subsequent_and_preempts_inflight_ops() {
        let _guard = test_engine_guard();
        let engine = shared_remote_engine();

        // Engage kill switch via hub.disconnect_all() -> subsequent op MUST be rejected with 499.
        let _ = engine.hub.disconnect_all();
        let blocked = execute_local_computer_op(
            "local:1:dev",
            "cmd-blocked",
            &RemoteComputerOp::TestConnection,
        )
        .await;
        assert!(!blocked.ok);
        assert_eq!(blocked.exit_code, 499);
        assert!(
            blocked.stderr.contains("kill switch") || blocked.stderr.contains("preempted"),
            "unexpected stderr: {}",
            blocked.stderr
        );

        // Reset and test mid-flight ShellExec preemption via USER_OVERRIDE_EPOCH bump.
        engine.reset_kill_switch();
        let task = tokio::spawn(async {
            execute_local_computer_op(
                "local:1:dev",
                "cmd-inflight",
                &RemoteComputerOp::ShellExec {
                    command: "sleep 10".to_string(),
                    cwd: None,
                    timeout_ms: Some(15_000),
                },
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        let _ = engine.hub.disconnect_all();
        let res = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("kill switch must preempt inflight ShellExec quickly")
            .expect("join");
        assert!(!res.ok);
        assert_eq!(res.exit_code, 499);

        engine.reset_kill_switch();
    }

    #[tokio::test]
    async fn read_file_is_bounded_and_shell_exec_enforces_timeout() {
        let _guard = test_engine_guard();
        let tmp = tempfile::tempdir().expect("tempdir");
        let file_path = tmp.path().join("big.txt");
        let payload = "A".repeat(4096);
        std::fs::write(&file_path, &payload).expect("write");

        let read_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-read",
            &RemoteComputerOp::ReadFile {
                path: file_path.to_string_lossy().to_string(),
                max_bytes: Some(128),
            },
        )
        .await;
        assert!(read_res.ok, "read failed: {}", read_res.stderr);
        assert!(read_res.stdout.starts_with(&"A".repeat(128)));
        assert!(read_res.stdout.contains("[truncated]"));

        // Timeout test with process group cleanup.
        let to_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-timeout",
            &RemoteComputerOp::ShellExec {
                command: "sleep 5".to_string(),
                cwd: None,
                timeout_ms: Some(150),
            },
        )
        .await;
        assert!(!to_res.ok);
        assert_eq!(to_res.exit_code, 124);
        assert!(to_res.stderr.contains("timed out"));
    }

    #[tokio::test]
    async fn capture_frame_dirty_skip_stream_config_clipboard_terminal_and_file_transfer() {
        let _guard = test_engine_guard();
        let engine = shared_remote_engine();
        engine.reset_kill_switch();

        // 1. SetStreamConfig wires directly into ScreenCaptureEngine ABR/settings.
        let mut settings = RemoteStreamSettingsDto::default();
        settings.quality = StreamQuality::Smooth;
        settings.target_fps = 30;
        let cfg_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cfg",
            &RemoteComputerOp::SetStreamConfig {
                settings: settings.clone(),
            },
        )
        .await;
        assert!(cfg_res.ok, "SetStreamConfig failed: {}", cfg_res.stderr);
        assert_eq!(engine.capture.stream_settings().target_fps, 30);

        // 2. CaptureFrame (in test env backed by HeadlessMockCaptureBackend) returns valid RemoteStreamFrameDto
        //    and skips payload when last_frame_hash matches.
        let f1_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cap-1",
            &RemoteComputerOp::CaptureFrame {
                display_id: Some(0),
                quality: Some(70),
                max_width: Some(640),
                max_height: Some(360),
                include_cursor: Some(true),
                last_frame_hash: None,
                format: Some("jpeg".into()),
            },
        )
        .await;
        assert!(f1_res.ok, "CaptureFrame failed: {}", f1_res.stderr);
        let f1: RemoteStreamFrameDto =
            serde_json::from_str(&f1_res.stdout).expect("parse RemoteStreamFrameDto");
        assert!(!f1.unchanged);
        assert!(!f1.data_b64.is_empty());
        assert!(f1.frame_hash != 0);

        // Passing the returned frame_hash back on an unchanged screen skips re-encoding & payload!
        let f2_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cap-2",
            &RemoteComputerOp::CaptureFrame {
                display_id: Some(0),
                quality: Some(70),
                max_width: Some(640),
                max_height: Some(360),
                include_cursor: Some(true),
                last_frame_hash: Some(f1.frame_hash),
                format: Some("jpeg".into()),
            },
        )
        .await;
        assert!(f2_res.ok, "CaptureFrame(skip) failed: {}", f2_res.stderr);
        let f2: RemoteStreamFrameDto =
            serde_json::from_str(&f2_res.stdout).expect("parse skipped RemoteStreamFrameDto");
        assert!(f2.unchanged, "matching last_frame_hash must skip unchanged frame");
        assert!(f2.data_b64.is_empty(), "unchanged frame must send empty data_b64");
        assert_eq!(f2.frame_hash, f1.frame_hash);

        // 3. GetSessionTelemetry returns real RemoteSessionTelemetryDto.
        let tel_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-tel",
            &RemoteComputerOp::GetSessionTelemetry,
        )
        .await;
        assert!(tel_res.ok);
        let tel: RemoteSessionTelemetryDto =
            serde_json::from_str(&tel_res.stdout).expect("parse telemetry");
        assert_eq!(tel.width, f1.width);
        assert_eq!(tel.height, f1.height);

        // 4. PointerEvent + KeyEvent + GuiInput right_click work cleanly.
        let ptr_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-ptr",
            &RemoteComputerOp::PointerEvent {
                action: "right_click".into(),
                button: None,
                nx: 0.5,
                ny: 0.5,
                display_id: Some(0),
                dx: None,
                dy: None,
                modifiers: vec![],
            },
        )
        .await;
        assert!(ptr_res.ok, "PointerEvent failed: {}", ptr_res.stderr);
        assert!(ptr_res.stdout.contains("pointer_event delivered"));

        let key_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-key",
            &RemoteComputerOp::KeyEvent {
                action: "release_all".into(),
                key: None,
                scancode: None,
                text: None,
                modifiers: vec![],
                macos_remap: Some(true),
            },
        )
        .await;
        assert!(key_res.ok, "KeyEvent release_all failed: {}", key_res.stderr);

        // 5. SyncClipboard push & get roundtrip.
        let clip_set = execute_local_computer_op(
            "local:1:dev",
            "cmd-clip-set",
            &RemoteComputerOp::SyncClipboard {
                op: "set".into(),
                text: Some("fabushi-clipboard-sync-ok".into()),
                seq: Some(10),
                origin: Some("remote-peer-1".into()),
            },
        )
        .await;
        assert!(clip_set.ok, "SyncClipboard set failed: {}", clip_set.stderr);
        let clip_get = execute_local_computer_op(
            "local:1:dev",
            "cmd-clip-get",
            &RemoteComputerOp::SyncClipboard {
                op: "get".into(),
                text: None,
                seq: None,
                origin: None,
            },
        )
        .await;
        assert!(clip_get.ok);
        assert!(clip_get.stdout.contains("fabushi-clipboard-sync-ok"));

        // 6. TerminalOp "open" alias + TerminalStreamRead.
        let term_name = format!("t-open-{}", uuid::Uuid::new_v4().simple());
        let term_open = execute_local_computer_op(
            "local:1:dev",
            "cmd-term-open",
            &RemoteComputerOp::TerminalOp {
                op: "open".into(),
                session_name: Some(term_name.clone()),
                shell: None,
                input: None,
                command: None,
                cols: Some(80),
                rows: Some(24),
                timeout_ms: None,
                new_name: None,
            },
        )
        .await;
        assert!(term_open.ok, "TerminalOp open failed: {}", term_open.stderr);

        let stream_read = execute_local_computer_op(
            "local:1:dev",
            "cmd-term-read",
            &RemoteComputerOp::TerminalStreamRead {
                session_id: term_name.clone(),
                since_seq: Some(0),
                max_bytes: Some(8192),
            },
        )
        .await;
        assert!(
            stream_read.ok,
            "TerminalStreamRead failed: {}",
            stream_read.stderr
        );
        let sr_json: serde_json::Value = serde_json::from_str(&stream_read.stdout).unwrap();
        assert_eq!(sr_json["session_id"], term_name);
        assert!(sr_json["next_seq"].is_u64());

        let _ = execute_local_computer_op(
            "local:1:dev",
            "cmd-term-kill",
            &RemoteComputerOp::TerminalOp {
                op: "kill".into(),
                session_name: Some(term_name),
                shell: None,
                input: None,
                command: None,
                cols: None,
                rows: None,
                timeout_ms: None,
                new_name: None,
            },
        )
        .await;

        // 7. FileTransferOp chunked upload + download roundtrip via FileTransferManager.
        let tmp = tempfile::tempdir().expect("tempdir");
        let dest = tmp.path().join("uploaded.bin");
        let body = b"hello fabushi chunked transfer payload!";
        let sha = hex_sha256(body);

        let init_up = execute_local_computer_op(
            "local:1:dev",
            "cmd-ft-init",
            &RemoteComputerOp::FileTransferOp {
                op: "init_upload".into(),
                transfer_id: None,
                local_path: Some("client.bin".into()),
                remote_path: Some(dest.to_string_lossy().to_string()),
                chunk_index: None,
                chunk_b64: None,
                total_size: Some(body.len() as u64),
                sha256_hex: Some(sha.clone()),
            },
        )
        .await;
        assert!(init_up.ok, "init_upload failed: {}", init_up.stderr);
        let task: FileTransferTaskDto = serde_json::from_str(&init_up.stdout).expect("task dto");

        let push_chunk = execute_local_computer_op(
            "local:1:dev",
            "cmd-ft-chunk",
            &RemoteComputerOp::FileTransferOp {
                op: "write_chunk".into(),
                transfer_id: Some(task.transfer_id.clone()),
                local_path: None,
                remote_path: None,
                chunk_index: Some(0),
                chunk_b64: Some(base64::engine::general_purpose::STANDARD.encode(body)),
                total_size: None,
                sha256_hex: Some(sha),
            },
        )
        .await;
        assert!(push_chunk.ok, "write_chunk failed: {}", push_chunk.stderr);
        assert_eq!(std::fs::read(&dest).expect("read dest"), body);

        // 8. detect_local_host_info must report real display resolution (not hardcoded 1440x900).
        let (_ip, _os, res) = detect_local_host_info();
        assert_ne!(res, "1440x900");
        assert!(res.contains('x') || res == "unknown", "unexpected resolution: {res}");
    }

    #[tokio::test]
    async fn cua_v2_local_ops_dispatch_capabilities_windows_targeted_action_verify_and_presence() {
        use gpui_telegram_proto::computer_contracts::{
            ActionTarget, InputDeliveryMode, StatePredicateDto, StatePredicateKind, VerifyOutcome,
        };
        use gpui_telegram_proto::remote_control_contracts::{
            RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
        };

        let _guard = test_engine_guard();
        fabushi_remote_engine::accessibility::reset_headless_fixture_state();
        let engine = shared_remote_engine();
        engine.reset_kill_switch();

        let caps_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-caps",
            &RemoteComputerOp::GetCapabilities,
        )
        .await;
        assert!(caps_res.ok, "GetCapabilities failed: {}", caps_res.stderr);
        let caps: HostCapabilitiesDto =
            serde_json::from_str(&caps_res.stdout).expect("parse HostCapabilitiesDto");
        assert!(!caps.os.is_empty());

        let apps_res =
            execute_local_computer_op("local:1:dev", "cmd-cua-apps", &RemoteComputerOp::ListApps)
                .await;
        assert!(apps_res.ok, "ListApps failed: {}", apps_res.stderr);
        let apps: Vec<AppInfoDto> =
            serde_json::from_str(&apps_res.stdout).expect("parse Vec<AppInfoDto>");
        assert!(!apps.is_empty());

        let wins_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-wins",
            &RemoteComputerOp::ListWindows { pid: None },
        )
        .await;
        assert!(wins_res.ok, "ListWindows failed: {}", wins_res.stderr);
        let wins: Vec<WindowInfoDto> =
            serde_json::from_str(&wins_res.stdout).expect("parse Vec<WindowInfoDto>");
        assert!(!wins.is_empty());
        let win = &wins[0];

        let sid = format!("cua-client-{}", uuid::Uuid::new_v4().simple());
        let state_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-state",
            &RemoteComputerOp::GetWindowState {
                session_id: Some(sid.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                max_depth: Some(6),
                include_screenshot: Some(true),
                capture_mode: None,
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
        )
        .await;
        assert!(state_res.ok, "GetWindowState failed: {}", state_res.stderr);
        assert!(state_res.frame_data_url.is_some());
        let snap: WindowStateSnapshotDto =
            serde_json::from_str(&state_res.stdout).expect("parse WindowStateSnapshotDto");
        let tf_token = snap
            .tree
            .as_ref()
            .and_then(|t| t.children.iter().find(|n| n.role == "AXTextField"))
            .and_then(|n| n.element_token.clone())
            .expect("headless fixture includes AXTextField with minted token");

        // TargetedAction without registered session lease must be blocked with 499 / preempted.
        let unleased = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-unleased",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sid.clone()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "set_value".into(),
                element_token: Some(tf_token.clone()),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: Some("blocked".into()),
                key: None,
                modifiers: vec![],
                expected_frame_id: Some(snap.frame_id),
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(!unleased.ok);
        assert_eq!(unleased.exit_code, 499);
        assert!(unleased.stderr.starts_with("preempted:"));

        // Register an active control lease for this session.
        engine.hub.register_session(RemoteSessionDto {
            session_id: sid.clone(),
            controller_kind: RemoteControllerKind::AiMcp,
            controller_name: "Client CUA Test".into(),
            controller_platform: "test".into(),
            controller_id: "client-test".into(),
            target_node_id: "local:1:dev".into(),
            target_device_id: "dev".into(),
            mode: RemoteControlMode::AiControl,
            ..Default::default()
        });

        // Raw pixel action under Background delivery must refuse honestly.
        let bg_refused = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-bg-refuse",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sid.clone()),
                target: ActionTarget::Desktop {
                    display_id: "primary".into(),
                },
                delivery: InputDeliveryMode::Background,
                action: "click".into(),
                element_token: None,
                x: Some(100),
                y: Some(200),
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: vec![],
                expected_frame_id: None,
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(!bg_refused.ok);
        assert!(bg_refused.stderr.starts_with("unsupported_delivery:"));

        // Semantic TargetedAction succeeds and updates presence.
        let act_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-act",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sid.clone()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "set_value".into(),
                element_token: Some(tf_token.clone()),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: Some("client-wired-ok".into()),
                key: None,
                modifiers: vec![],
                expected_frame_id: Some(snap.frame_id),
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(act_res.ok, "TargetedAction failed: {}", act_res.stderr);

        let verify_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-verify",
            &RemoteComputerOp::VerifyState {
                session_id: Some(sid.clone()),
                pid: win.pid,
                window_id: win.window_id,
                predicates: vec![
                    StatePredicateDto {
                        kind: StatePredicateKind::WindowExists,
                        ..Default::default()
                    },
                    StatePredicateDto {
                        kind: StatePredicateKind::ElementValueEquals,
                        element_token: Some(tf_token),
                        expected_value: Some("client-wired-ok".into()),
                        ..Default::default()
                    },
                ],
                timeout_ms: Some(500),
                stable_samples: Some(2),
                include_screenshot: Some(false),
            },
        )
        .await;
        assert!(verify_res.ok, "VerifyState failed: {}", verify_res.stderr);
        let parsed_verify: VerifyStateResultDto =
            serde_json::from_str(&verify_res.stdout).expect("parse VerifyStateResultDto");
        assert_eq!(parsed_verify.outcome, VerifyOutcome::Satisfied);

        let presence_res = execute_local_computer_op(
            "local:1:dev",
            "cmd-cua-presence",
            &RemoteComputerOp::ListPresence,
        )
        .await;
        assert!(
            presence_res.ok,
            "ListPresence failed: {}",
            presence_res.stderr
        );
        let cursors: Vec<AgentCursorPresenceDto> =
            serde_json::from_str(&presence_res.stdout).expect("parse Vec<AgentCursorPresenceDto>");
        assert!(cursors.iter().any(|c| c.session_id == sid));

        // Clean up session state so subsequent tests see an empty hub.
        engine.hub.disconnect_session(&sid);
        engine.poll_kill_switch_events();
        engine.reset_kill_switch();
    }

    #[tokio::test]
    async fn test_in_flight_command_ids_at_most_once_dedup() {
        // 1. Concurrent claim on identical command_id must reject the second caller.
        let unique_id = format!("cmd-dedup-guard-{}", uuid::Uuid::new_v4());
        {
            let first = try_claim_local_command_execution(&unique_id);
            assert!(first.is_some(), "first claim must succeed");
            let second = try_claim_local_command_execution(&unique_id);
            assert!(
                second.is_none(),
                "concurrent duplicate claim while in-flight must be rejected"
            );
        }
        // After Drop, recently_completed TTL still suppresses immediate duplicate replay.
        assert!(
            try_claim_local_command_execution(&unique_id).is_none(),
            "post-completion duplicate replay within TTL must be rejected"
        );

        // 2. Unapproved command requiring user approval is strictly refused without consuming dedup slot.
        let approval_cmd_id = format!("cmd-dedup-approval-{}", uuid::Uuid::new_v4());
        let mut dto = PendingComputerCommandDto {
            command_id: approval_cmd_id.clone(),
            node_id: "local:1:test".to_string(),
            target_device_id: "dev-1".to_string(),
            caller_device_id: None,
            caller_bot_id: Some(777_000),
            caller_label: "Fabushi".to_string(),
            requires_user_approval: true,
            approved: false,
            operation: RemoteComputerOp::TestConnection,
            created_at_ms: 0,
        };
        assert!(
            execute_approved_local_computer_command_once(&dto)
                .await
                .is_none(),
            "unapproved command must not execute"
        );

        // 3. Once approved, first execution succeeds and second execution (e.g. duplicate WS/DERP) is skipped.
        dto.approved = true;
        let first_res = execute_approved_local_computer_command_once(&dto).await;
        assert!(
            first_res.as_ref().is_some_and(|r| r.ok),
            "first approved execution must succeed"
        );
        let duplicate_res = execute_approved_local_computer_command_once(&dto).await;
        assert!(
            duplicate_res.is_none(),
            "duplicate execution of same command_id must be deduplicated"
        );
    }

    #[tokio::test]
    async fn execute_local_computer_op_with_ai_lease_preserves_snapshots_and_respects_human_and_kill_switch() {
        use gpui_telegram_proto::computer_contracts::{ActionTarget, InputDeliveryMode};
        use gpui_telegram_proto::remote_control_contracts::{
            RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
        };

        let _guard = test_engine_guard();
        fabushi_remote_engine::accessibility::reset_headless_fixture_state();
        let engine = shared_remote_engine();
        engine.reset_kill_switch();

        // 1. CaptureScreen returns structured logical-display JSON metadata + valid JPEG data URL.
        let cap = execute_local_computer_op_with_ai_lease(
            "local:1:dev",
            "cmd-cap-meta",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::CaptureScreen,
        )
        .await;
        assert!(cap.ok, "CaptureScreen failed: {}", cap.stderr);
        let cap_meta: serde_json::Value =
            serde_json::from_str(&cap.stdout).expect("CaptureScreen stdout must be JSON");
        assert!(cap_meta.get("logical_width").and_then(|v| v.as_u64()).unwrap_or(0) > 0);
        assert!(cap_meta.get("image_width").and_then(|v| v.as_u64()).unwrap_or(0) > 0);
        assert!(cap
            .frame_data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/jpeg;base64,")));

        // 2. Discover headless window & take snapshot under caller session "agent-cua-sess".
        let wins_res = execute_local_computer_op_with_ai_lease(
            "local:1:dev",
            "cmd-ai-wins",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::ListWindows { pid: None },
        )
        .await;
        assert!(wins_res.ok);
        let wins: Vec<WindowInfoDto> = serde_json::from_str(&wins_res.stdout).unwrap();
        let win = &wins[0];

        let sess = "agent-cua-sess".to_string();
        let snap_res = execute_local_computer_op_with_ai_lease(
            "local:1:dev",
            "cmd-ai-snap",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::GetWindowState {
                session_id: Some(sess.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                max_depth: Some(6),
                include_screenshot: Some(true),
                capture_mode: None,
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
        )
        .await;
        assert!(snap_res.ok, "GetWindowState failed: {}", snap_res.stderr);
        let snap: WindowStateSnapshotDto = serde_json::from_str(&snap_res.stdout).unwrap();
        let tree = snap.tree.expect("snapshot tree");
        let text_field_token = tree
            .children
            .iter()
            .find(|c| c.role == "AXTextField")
            .and_then(|c| c.element_token.clone())
            .expect("AXTextField token");

        // 3. Two consecutive TargetedActions WITHOUT pre-registering a hub session MUST both
        //    succeed — proving ephemeral AI lease acquires cleanly AND does not wipe SnapshotStore!
        for (idx, val) in ["first-step", "second-step"].iter().enumerate() {
            let act = execute_local_computer_op_with_ai_lease(
                "local:1:dev",
                &format!("cmd-ai-act-{idx}"),
                "Desktop Local Fabushi Bot #1",
                &RemoteComputerOp::TargetedAction {
                    session_id: Some(sess.clone()),
                    target: ActionTarget::Window {
                        pid: win.pid,
                        window_id: win.window_id,
                    },
                    delivery: InputDeliveryMode::Background,
                    action: "set_value".to_string(),
                    element_token: Some(text_field_token.clone()),
                    x: None,
                    y: None,
                    end_x: None,
                    end_y: None,
                    scroll_x: None,
                    scroll_y: None,
                    text: Some((*val).to_string()),
                    key: None,
                    modifiers: Vec::new(),
                    expected_frame_id: Some(snap.frame_id),
                    som_id: None,
                    capture_id: None,
                    coord_space: None,
                    include_post_screenshot: None,
                    rich_action: None,
                },
            )
            .await;
            assert!(
                act.ok,
                "TargetedAction #{idx} with ephemeral AI lease failed: {}",
                act.stderr
            );
        }

        // 4. While a human Desktop session holds the exclusive lease, AI ephemeral lease MUST NOT evict it (499).
        let human_sid = format!("human-desktop-{}", uuid::Uuid::new_v4().simple());
        engine
            .hub
            .acquire_exclusive_lease(
                RemoteSessionDto {
                    session_id: human_sid.clone(),
                    controller_kind: RemoteControllerKind::OwnDevice,
                    controller_name: "Human Operator".to_string(),
                    controller_platform: "macos".to_string(),
                    controller_id: "human-1".to_string(),
                    target_node_id: "local:1:dev".to_string(),
                    target_device_id: "dev".to_string(),
                    mode: RemoteControlMode::Desktop,
                    ..Default::default()
                },
                true,
            )
            .expect("human lease");
        let blocked_by_human = execute_local_computer_op_with_ai_lease(
            "local:1:dev",
            "cmd-ai-blocked-human",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sess.clone()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "press".to_string(),
                element_token: Some(text_field_token.clone()),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(!blocked_by_human.ok);
        assert_eq!(blocked_by_human.exit_code, 499);
        engine.hub.disconnect_session(&human_sid);

        // 5. When Kill-Switch is engaged, AI ephemeral lease MUST immediately fail closed (499).
        engine.hub.disconnect_all();
        let blocked_by_ks = execute_local_computer_op_with_ai_lease(
            "local:1:dev",
            "cmd-ai-blocked-ks",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sess),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "press".to_string(),
                element_token: Some(text_field_token),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(!blocked_by_ks.ok);
        assert_eq!(blocked_by_ks.exit_code, 499);

        engine.poll_kill_switch_events();
        engine.reset_kill_switch();
    }

    #[tokio::test]
    async fn local_ai_plane_is_isolated_from_remote_disable_kill_switch_and_account_teardown() {
        use gpui_telegram_proto::computer_contracts::{ActionTarget, InputDeliveryMode};
        use gpui_telegram_proto::remote_control_contracts::{
            RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
        };
        let _guard = test_engine_guard();
        let engine = shared_remote_engine();
        engine.set_local_ai_control_enabled(true);
        engine.reset_kill_switch();

        // 1. Account teardown (e.g. startup/logout/account switch) MUST NOT latch remote kill switch.
        let _ = engine.hub.clear_sessions_for_account_teardown();
        assert!(
            !engine.is_kill_switch_engaged(),
            "account teardown must never engage persistent kill switch"
        );

        // 2. Disabling remote control AND engaging remote kill switch MUST block RemoteInbound ops,
        //    yet MUST NOT block LocalAi or LocalCli ops!
        engine.set_remote_control_enabled(false);
        assert!(!engine.is_remote_control_enabled());
        assert!(engine.is_kill_switch_engaged());

        let remote_blocked = execute_local_computer_op(
            "local:1:dev",
            "cmd-remote-blocked",
            &RemoteComputerOp::TestConnection,
        )
        .await;
        assert!(!remote_blocked.ok);
        assert_eq!(remote_blocked.exit_code, 499);

        let local_cli_ok = execute_desktop_local_cli_op(
            "local:1:dev",
            "cmd-local-cli-ok",
            &RemoteComputerOp::TestConnection,
        )
        .await;
        assert!(
            local_cli_ok.ok,
            "local CLI op must succeed while remote control is disabled: {}",
            local_cli_ok.stderr
        );

        let local_ai_cap = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-local-ai-cap",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::CaptureScreen,
        )
        .await;
        assert!(
            local_ai_cap.ok,
            "local AI CaptureScreen must succeed while remote control is disabled: {}",
            local_ai_cap.stderr
        );

        let wins_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-local-ai-wins",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::ListWindows { pid: None },
        )
        .await;
        assert!(wins_res.ok, "local AI ListWindows failed: {}", wins_res.stderr);
        let wins: Vec<WindowInfoDto> = serde_json::from_str(&wins_res.stdout).unwrap();
        let win = wins.first().expect("expected synthetic/host window");
        let sess = format!("local-ai-isolated-{}", uuid::Uuid::new_v4().simple());
        let snap_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-local-ai-snap",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::GetWindowState {
                session_id: Some(sess.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                max_depth: Some(4),
                include_screenshot: Some(false),
                capture_mode: None,
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
        )
        .await;
        assert!(snap_res.ok, "local AI GetWindowState failed: {}", snap_res.stderr);
        let snap: WindowStateSnapshotDto = serde_json::from_str(&snap_res.stdout).unwrap();
        let field_token = snap
            .tree
            .as_ref()
            .expect("tree")
            .children
            .iter()
            .find(|c| c.role == "AXTextField")
            .and_then(|c| c.element_token.clone())
            .expect("AXTextField token");

        let local_ai_act = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-local-ai-act",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sess.clone()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "set_value".to_string(),
                element_token: Some(field_token.clone()),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: Some("hello-local".to_string()),
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: Some(snap.frame_id),
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(
            local_ai_act.ok,
            "local AI TargetedAction must succeed even when remote control is OFF/kill-switched: {}",
            local_ai_act.stderr
        );
        // Local AI ephemeral session MUST NOT have unlatched remote kill switch or leaked into active_remote_sessions!
        assert!(
            engine.is_kill_switch_engaged(),
            "local AI TargetedAction must NEVER silently unlatch remote kill switch"
        );
        assert_eq!(engine.hub.active_remote_count(), 0);

        // 3. Re-enabling remote control drains stale AllDisconnected events cleanly and unblocks RemoteInbound!
        engine.set_remote_control_enabled(true);
        assert!(engine.is_remote_control_enabled());
        assert!(!engine.is_kill_switch_engaged());
        let remote_resumed = execute_local_computer_op(
            "local:1:dev",
            "cmd-remote-resumed",
            &RemoteComputerOp::TestConnection,
        )
        .await;
        assert!(
            remote_resumed.ok,
            "remote op must succeed after set_remote_control_enabled(true): {}",
            remote_resumed.stderr
        );

        // 4. Disabling Local AI plane blocks LocalAi with explicit 403 local_ai_control_disabled
        //    WITHOUT blocking RemoteInbound!
        engine.set_local_ai_control_enabled(false);
        let local_ai_disabled = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-local-ai-off",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::CaptureScreen,
        )
        .await;
        assert!(!local_ai_disabled.ok);
        assert_eq!(local_ai_disabled.exit_code, 403);
        assert!(local_ai_disabled.stderr.contains("local_ai_control_disabled"));

        let remote_still_ok = execute_local_computer_op(
            "local:1:dev",
            "cmd-remote-still-ok",
            &RemoteComputerOp::TestConnection,
        )
        .await;
        assert!(
            remote_still_ok.ok,
            "remote control must remain unaffected when local AI control is paused"
        );
        engine.set_local_ai_control_enabled(true);

        // 5. While an external remote human holds an exclusive Desktop lease, local AI politely yields (499).
        let human_sid = format!("remote-human-{}", uuid::Uuid::new_v4().simple());
        engine
            .hub
            .acquire_exclusive_lease(
                RemoteSessionDto {
                    session_id: human_sid.clone(),
                    controller_kind: RemoteControllerKind::OwnDevice,
                    controller_name: "Remote MacBook".to_string(),
                    controller_platform: "macos".to_string(),
                    controller_id: "remote-device-2".to_string(),
                    target_node_id: "local:1:dev".to_string(),
                    target_device_id: "dev".to_string(),
                    mode: RemoteControlMode::Desktop,
                    ..Default::default()
                },
                true,
            )
            .expect("human lease");
        let yielded = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-local-ai-yield",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sess),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "press".to_string(),
                element_token: Some(field_token),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(!yielded.ok);
        assert_eq!(yielded.exit_code, 499);
        engine.hub.disconnect_session(&human_sid);

        engine.set_local_ai_control_enabled(true);
        engine.reset_kill_switch();
    }

    #[tokio::test]
    async fn window_background_raw_actions_and_capture_modes_forward_end_to_end() {
        use gpui_telegram_proto::computer_contracts::{
            ActionTarget, InputDeliveryMode, WindowCaptureMode,
        };
        let _guard = test_engine_guard();
        fabushi_remote_engine::accessibility::reset_headless_fixture_state();
        let engine = shared_remote_engine();
        engine.set_local_ai_control_enabled(true);
        engine.reset_kill_switch();

        let wins_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-bg-wins",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::ListWindows { pid: None },
        )
        .await;
        assert!(wins_res.ok, "ListWindows failed: {}", wins_res.stderr);
        let wins: Vec<WindowInfoDto> = serde_json::from_str(&wins_res.stdout).unwrap();
        let win = wins.first().expect("expected headless window");
        let sess = format!("cua-bg-forward-{}", uuid::Uuid::new_v4().simple());

        // 0. capture_mode = None defaults to SoM (annotated screenshot + AX tree + capture_id).
        let default_som = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-cap-default-som",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::GetWindowState {
                session_id: Some(sess.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                max_depth: Some(6),
                include_screenshot: None,
                capture_mode: None,
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
        )
        .await;
        assert!(default_som.ok, "default SoM failed: {}", default_som.stderr);
        let default_snap: WindowStateSnapshotDto =
            serde_json::from_str(&default_som.stdout).unwrap();
        assert!(default_snap.tree.is_some());
        assert!(default_snap.frame_data_url.is_some() && default_som.frame_data_url.is_some());
        assert!(default_snap.capture_id.is_some());

        // 1. capture_mode = Ax returns AX tree without screenshot.
        let ax_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-cap-ax",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::GetWindowState {
                session_id: Some(sess.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                max_depth: Some(6),
                include_screenshot: Some(true),
                capture_mode: Some(WindowCaptureMode::Ax),
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
        )
        .await;
        assert!(ax_res.ok, "Ax capture_mode failed: {}", ax_res.stderr);
        let ax_snap: WindowStateSnapshotDto = serde_json::from_str(&ax_res.stdout).unwrap();
        assert!(ax_snap.tree.is_some(), "Ax mode must include AX tree");
        assert!(
            ax_snap.frame_data_url.is_none() && ax_res.frame_data_url.is_none(),
            "Ax mode must skip screenshot capture"
        );

        // 2. capture_mode = Vision with crop_bounds returns screenshot without AX tree.
        let vision_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-cap-vision",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::GetWindowState {
                session_id: Some(sess.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                max_depth: Some(6),
                include_screenshot: Some(false),
                capture_mode: Some(WindowCaptureMode::Vision),
                crop_bounds: Some([0, 0, 120, 80]),
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
        )
        .await;
        assert!(
            vision_res.ok,
            "Vision capture_mode failed: {}",
            vision_res.stderr
        );
        let vision_snap: WindowStateSnapshotDto =
            serde_json::from_str(&vision_res.stdout).unwrap();
        assert!(vision_snap.tree.is_none(), "Vision mode must skip AX tree");
        assert!(
            vision_snap.frame_data_url.is_some() && vision_res.frame_data_url.is_some(),
            "Vision mode must include cropped window screenshot"
        );

        // 3. ActionTarget::Window + InputDeliveryMode::Background raw drag & scroll succeed!
        let drag_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-bg-drag",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sess.clone()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "drag".to_string(),
                element_token: None,
                x: Some(20),
                y: Some(30),
                end_x: Some(120),
                end_y: Some(130),
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
        )
        .await;
        assert!(
            drag_res.ok,
            "Window + Background drag must succeed: {}",
            drag_res.stderr
        );

        let scroll_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-bg-scroll",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::TargetedAction {
                session_id: Some(sess.clone()),
                target: ActionTarget::Window {
                    pid: win.pid,
                    window_id: win.window_id,
                },
                delivery: InputDeliveryMode::Background,
                action: "scroll".to_string(),
                element_token: None,
                x: Some(50),
                y: Some(60),
                end_x: None,
                end_y: None,
                scroll_x: Some(0),
                scroll_y: Some(-3),
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: Some(true),
                rich_action: None,
            },
        )
        .await;
        assert!(
            scroll_res.ok,
            "Window + Background scroll must succeed: {}",
            scroll_res.stderr
        );
        assert!(
            scroll_res.frame_data_url.is_some(),
            "include_post_screenshot=true must populate frame_data_url"
        );

        // 4. Rich CUA ops (ClipboardWrite, ClipboardRead, InvokeMenu, WindowManage) forward cleanly.
        let cw = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-rich-cw",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::ClipboardWrite {
                text: Some("你好 Fabushi Client".to_string()),
                image_path: None,
                file_path: None,
            },
        )
        .await;
        assert!(cw.ok, "ClipboardWrite failed: {}", cw.stderr);

        let cr = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-rich-cr",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::ClipboardRead { include_text: true },
        )
        .await;
        assert!(cr.ok && cr.stdout.contains("你好 Fabushi Client"));

        let menu = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-rich-menu",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::InvokeMenu {
                session_id: Some(sess.clone()),
                pid: win.pid,
                window_id: Some(win.window_id),
                path: vec!["File".to_string(), "Save".to_string()],
                delivery: InputDeliveryMode::Auto,
            },
        )
        .await;
        assert!(menu.ok, "InvokeMenu failed: {}", menu.stderr);

        let wm = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-rich-wm",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::WindowManage {
                session_id: Some(sess),
                pid: win.pid,
                window_id: win.window_id,
                op: "restore".to_string(),
                x: None,
                y: None,
                width: None,
                height: None,
            },
        )
        .await;
        assert!(wm.ok, "WindowManage failed: {}", wm.stderr);

        engine.reset_kill_switch();
    }

    #[test]
    fn guestd_loopback_url_validation_rejects_remote_hosts() {
        assert!(validate_loopback_guestd_url("http://127.0.0.1:3211").is_ok());
        assert!(validate_loopback_guestd_url("ws://localhost:3211/media?ticket=abc").is_ok());
        assert!(validate_loopback_guestd_url("http://[::1]:3211").is_ok());
        assert!(validate_loopback_guestd_url("http://169.254.169.254/latest").is_err());
        assert!(validate_loopback_guestd_url("ws://192.168.1.20:3211/media").is_err());
        assert!(validate_loopback_guestd_url("https://example.com").is_err());
        assert!(validate_loopback_guestd_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn posix_ustar_teleport_archive_builds_valid_tar_and_rejects_traversal() {
        let tar_bytes = build_posix_ustar_teleport_archive(&[
            ("notes.txt", b"hello sandbox"),
            ("src/app.rs", b"fn main() {}"),
        ])
        .expect("valid tar archive");
        assert_eq!(tar_bytes.len() % 512, 0);
        assert!(tar_bytes.len() >= 512 * 6);
        assert_eq!(&tar_bytes[..9], b"notes.txt");
        assert_eq!(&tar_bytes[257..263], b"ustar\0");

        assert!(build_posix_ustar_teleport_archive(&[("../escape.txt", b"x")]).is_err());
        assert!(build_posix_ustar_teleport_archive(&[("/etc/passwd", b"x")]).is_err());
        assert!(build_posix_ustar_teleport_archive(&[("bad\\path.txt", b"x")]).is_err());
    }

    #[tokio::test]
    async fn human_takeover_op_honors_active_human_lease_and_invoke_menu_acquires_ephemeral_lease() {
        use gpui_telegram_proto::computer_contracts::{ActionTarget, InputDeliveryMode};
        use gpui_telegram_proto::remote_control_contracts::{
            RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
        };

        let _guard = test_engine_guard();
        fabushi_remote_engine::accessibility::reset_headless_fixture_state();
        let engine = shared_remote_engine();
        engine.set_local_ai_control_enabled(true);
        engine.reset_kill_switch();

        let wins_res = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-ht-wins",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::ListWindows { pid: None },
        )
        .await;
        assert!(wins_res.ok);
        let wins: Vec<WindowInfoDto> = serde_json::from_str(&wins_res.stdout).unwrap();
        let win = wins.first().expect("expected headless window");

        // 1. With ZERO pre-registered hub sessions, InvokeMenu & WindowManage must succeed via ephemeral AI lease.
        assert!(engine.hub.list_sessions().is_empty());
        let menu_ok = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-ephem-menu",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::InvokeMenu {
                session_id: None,
                pid: win.pid,
                window_id: Some(win.window_id),
                path: vec!["File".to_string(), "Save".to_string()],
                delivery: InputDeliveryMode::Auto,
            },
        )
        .await;
        assert!(menu_ok.ok, "ephemeral InvokeMenu failed: {}", menu_ok.stderr);

        let wm_ok = execute_desktop_local_ai_op(
            "local:1:dev",
            "cmd-ephem-wm",
            "Desktop Local Fabushi Bot #1",
            &RemoteComputerOp::WindowManage {
                session_id: None,
                pid: win.pid,
                window_id: win.window_id,
                op: "restore".to_string(),
                x: None,
                y: None,
                width: None,
                height: None,
            },
        )
        .await;
        assert!(wm_ok.ok, "ephemeral WindowManage failed: {}", wm_ok.stderr);

        // 2. Human takeover op rejects unregistered session IDs with 499.
        let click_op = RemoteComputerOp::TargetedAction {
            session_id: None,
            target: ActionTarget::Window {
                pid: win.pid,
                window_id: win.window_id,
            },
            delivery: InputDeliveryMode::Foreground,
            action: "click".to_string(),
            element_token: None,
            x: Some(40),
            y: Some(40),
            end_x: None,
            end_y: None,
            scroll_x: None,
            scroll_y: None,
            text: None,
            key: None,
            modifiers: Vec::new(),
            expected_frame_id: None,
            som_id: None,
            capture_id: None,
            coord_space: Some("logical".to_string()),
            include_post_screenshot: None,
            rich_action: None,
        };
        let stale = execute_desktop_local_human_takeover_op(&click_op, "non-existent-human").await;
        assert!(!stale.ok && stale.exit_code == 499);

        // 3. When human holds an exclusive OwnDevice/Desktop takeover lease (even with Local AI paused!),
        //    execute_desktop_local_human_takeover_op succeeds without self-preempting!
        let human_sid = format!("cua-float-human-{}", uuid::Uuid::new_v4().simple());
        engine
            .hub
            .acquire_exclusive_lease(
                RemoteSessionDto {
                    session_id: human_sid.clone(),
                    controller_kind: RemoteControllerKind::OwnDevice,
                    controller_name: "Local Human Takeover".to_string(),
                    controller_platform: std::env::consts::OS.to_string(),
                    controller_id: "local-human".to_string(),
                    target_node_id: "local".to_string(),
                    target_device_id: "local".to_string(),
                    mode: RemoteControlMode::Desktop,
                    ..Default::default()
                },
                true,
            )
            .expect("human takeover lease");
        engine.set_local_ai_control_enabled(false);
        let human_click = execute_desktop_local_human_takeover_op(&click_op, &human_sid).await;
        assert!(
            human_click.ok,
            "human takeover click must succeed under its own active lease: {}",
            human_click.stderr
        );

        engine.hub.disconnect_session(&human_sid);
        engine.set_local_ai_control_enabled(true);
        engine.reset_kill_switch();
    }

    #[tokio::test]
    async fn bounded_blocking_cua_op_times_out_and_respects_local_ai_cancellation() {
        let engine = shared_remote_engine();
        let mut preemption = engine.hub.preemption_token();
        let (tx, mut rx) = watch::channel(0u64);

        let timed = run_blocking_cua_op_bounded(
            LocalOpOrigin::LocalAi,
            Duration::from_millis(40),
            &mut preemption,
            &mut rx,
            0,
            || {
                std::thread::sleep(Duration::from_millis(250));
                42u32
            },
        )
        .await;
        assert!(
            matches!(timed, BoundedBlockingOutcome::TimedOut),
            "slow blocking CUA call must time out promptly"
        );

        let tx_cancel = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = tx_cancel.send(1);
        });
        let cancelled = run_blocking_cua_op_bounded(
            LocalOpOrigin::LocalAi,
            Duration::from_secs(2),
            &mut preemption,
            &mut rx,
            0,
            || {
                std::thread::sleep(Duration::from_millis(250));
                99u32
            },
        )
        .await;
        assert!(
            matches!(cancelled, BoundedBlockingOutcome::Preempted),
            "blocking CUA call must yield immediately on LocalAi cancellation"
        );
    }

    #[test]
    fn local_human_input_arbiter_and_draw_overlay_helpers_sync_shared_engine() {
        let snap = configure_local_human_input_arbiter(
            CuaInteractionModeDto::Drive,
            PointerToleranceDto::Assistive,
        );
        assert_eq!(snap.mode, ArbiterMode::Drive);
        assert_eq!(snap.tolerance, PointerTolerance::Assistive);

        let items = vec![
            CuaDrawItemDto {
                id: "hl-1".to_string(),
                verb: "box".to_string(),
                label: Some("Settings".to_string()),
                text: None,
                color_hex: "#FF9500FF".to_string(),
                keep: true,
                element_index: Some(4),
                x: 40.0,
                y: 50.0,
                width: 200.0,
                height: 60.0,
                brand_header: "Spoofed".to_string(),
                brand_mark: "X".to_string(),
                expires_at_ms: None,
            },
            CuaDrawItemDto {
                id: "ans-1".to_string(),
                verb: "answer".to_string(),
                label: None,
                text: Some("Done!".to_string()),
                color_hex: "blue".to_string(),
                keep: true,
                element_index: None,
                x: 300.0,
                y: 120.0,
                width: 260.0,
                height: 90.0,
                brand_header: "Fabushi".to_string(),
                brand_mark: "F".to_string(),
                expires_at_ms: None,
            },
        ];

        let state = sync_local_draw_overlay(&items, true).expect("sync draw overlay");
        assert!(state.visible_to_capture);
        assert_eq!(state.primitives.len(), 2);
        assert_eq!(state.primitives[0].brand_header, "Fabushi");
        assert_eq!(state.primitives[0].brand_mark, "F");
        assert_eq!(state.own_click_through_rects.len(), 1);
        assert_eq!(state.own_taking_clicks_rects.len(), 1);

        clear_local_draw_overlay().expect("clear draw overlay");
        let after_clear = shared_remote_engine().cua_runtime.draw_overlay().snapshot();
        assert!(after_clear.primitives.is_empty());

        // Restore defaults on shared singleton.
        let _ = sync_local_draw_overlay(&[], false);
        let restored = configure_local_human_input_arbiter(
            CuaInteractionModeDto::Background,
            PointerToleranceDto::Standard,
        );
        assert_eq!(restored.mode, ArbiterMode::Background);
        assert_eq!(restored.tolerance, PointerTolerance::Standard);
    }
}
