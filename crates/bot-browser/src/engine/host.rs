//! Out-of-process CEF 156 sidecar host (`CefEngineHost`), Unix domain socket transport
//! (`AF_UNIX` on Unix, `uds_windows` on Windows), NDJSON wire dispatch, tab state store,
//! CDP async request correlation, and reactive UI change notifications matching OpenCode (`client/`, `transport.rs`).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::Value;
use tokio::sync::{Notify, oneshot, watch};
#[cfg(windows)]
use uds_windows::UnixStream;

use crate::backend::{BrowserHealthReport, BrowserHealthState};
use crate::cdp::NetworkInflightTracker;
use crate::engine::address::{SearchEngine, resolve_address_with_search_engine};
use crate::types::{BrowserBackendKind, BrowserTransientEvent};
use crate::engine::bookmarks::{BookmarkStore, BrowserBookmark};
use crate::engine::device::Device;
use crate::engine::engine_log::{self, Ended, StderrTail};
use crate::engine::find::{FindEvent, FindState};
use crate::engine::frame::{FrameTransportStats, FrameWaker, SurfaceMap, TabSurfaceFrame};
use crate::engine::history::HistoryStore;
use crate::engine::import_sources::{
    DetectedBrowserProfile, ExternalBrowserEngine, read_history_from_profile,
};
use crate::engine::installer::{
    ENV_ENGINE_PROFILE, ENV_ENGINE_SOCKET, EngineFailure, EngineInstallInfo, EngineStatus, Fault,
    InstalledEngine, current_target_key, discard_engine_version, download_and_install_engine_in_root,
    engine_root_dir, expected_engine_version, fit_socket_path, inspect_engine_install,
    locate_installed_engine, locate_installed_engine_in_root, prepare_spawn_socket,
    resolve_engine_source_url, uninstall_all_engines,
};
use crate::engine::prompts::{
    MAX_SIGN_IN_ATTEMPTS, PermissionDecision, PermissionScope, RefusalNotice, SiteDecision,
    SitePermissions, SiteSetting, TabPromptState,
};
use crate::engine::protocol::{
    ContextKind, ContextMenuCommand, CursorKind, DialogKind, DownloadFile, DownloadState,
    EngineCapabilities, EngineMsg, FileDialogKind, HostMsg, PageContextMenu, PageDialog,
    PermissionKind, PickedElement, PointerBtn, RemoteProxyConfig, SitePermissionEntry,
    TabSnapshot, WireCookie,
};
use sha2::{Digest, Sha256};
use crate::engine::residency::{ResidencyEvent, TabResidency, step_residency};
use crate::engine::site::{SiteInfoEffect, SiteInfoEvent, SiteInfoState};
use crate::engine::site_zoom::{SiteZoomStore, clamp_zoom, zoom_step_in, zoom_step_out};

/// How long a freshly spawned engine may take to bind its socket and print `"listening\n"`.
/// Matches OpenCode's 60s `LISTEN_TIMEOUT` to tolerate cold OS Gatekeeper/Defender first scans.
const LISTEN_TIMEOUT: Duration = Duration::from_secs(60);
/// Default idle delay after the last browser tab closes before automatically shutting down the
/// out-of-process CEF sidecar so Chromium GPU/Renderer processes do not linger forever.
pub const DEFAULT_IDLE_SIDECAR_SHUTDOWN_TTL: Duration = Duration::from_secs(180);
/// Upper bound on a single stdout handshake line from the browser sidecar (prevents OOM on runaway output).
const MAX_HANDSHAKE_LINE_BYTES: usize = 64 * 1024;
/// Upper bound on a single NDJSON engine IPC line (accommodates 4K Retina base64 CpuFrames while capping OOM).
const MAX_ENGINE_WIRE_LINE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum queued `CefHostUiEvent` entries retained when no UI consumer drains them (prevents headless OOM).
const MAX_PENDING_UI_EVENTS: usize = 256;
/// Upper bound on decoded raw BGRA `CpuFrame` size (64 MiB covers 4K+ RGBA/BGRA frames).
const MAX_CPU_FRAME_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound on base64-encoded clipboard image payloads decoded from the sidecar.
const MAX_COPIED_IMAGE_B64_BYTES: usize = 48 * 1024 * 1024;
/// Socket `BufReader` capacity (256 KiB cuts 1080p `CpuFrame` `read()` syscalls ~32x vs 8 KiB default).
const READER_BUF_CAPACITY: usize = 256 * 1024;
/// Bounded pool of reusable raw NDJSON line buffers shared between reader and `CpuFrame` decoder.
const MAX_RAW_LINE_POOL_BUFFERS: usize = 3;
/// Minimum and maximum display-matched offscreen frame rate forwarded via `HostMsg::SetFrameRate`.
const MIN_FRAME_RATE_FPS: u32 = 15;
const MAX_FRAME_RATE_FPS: u32 = 240;

/// Viewport logical width (in pt) below which narrow split-panel pages automatically scale down
/// slightly so desktop pages with `min-width: 400px` (such as `google.com`) fit edge-to-edge
/// without horizontal right-edge clipping, matching Codex's embedded browser adaptation.
pub const RESPONSIVE_NARROW_VIEWPORT_THRESHOLD_PT: f32 = 440.0;

/// Computes an automatic responsive fit zoom factor for narrow split-panel browser panes.
/// Returns `1.0` for standard panes (`>= 440pt`) and smoothly scales down to `0.68..1.0` when
/// the embedded pane is narrower than `440pt`.
pub fn compute_responsive_narrow_zoom(width_pt: f32) -> f64 {
    if !width_pt.is_finite() || width_pt < 120.0 || width_pt >= RESPONSIVE_NARROW_VIEWPORT_THRESHOLD_PT {
        return 1.0;
    }
    let raw = f64::from(width_pt) / f64::from(RESPONSIVE_NARROW_VIEWPORT_THRESHOLD_PT);
    let clamped = raw.clamp(0.68, 1.0);
    (clamped * 100.0).round() / 100.0
}

/// Pending async responses keyed by `request_id`.
enum PendingRequest {
    Cdp(oneshot::Sender<Result<Value, String>>),
    SiteCookies(oneshot::Sender<Result<usize, String>>),
    ProfileCookies(oneshot::Sender<Result<Vec<WireCookie>, String>>),
    ProfileAction(oneshot::Sender<Result<bool, String>>),
    ProfileCookiesImported(oneshot::Sender<Result<u32, String>>),
    Ping(oneshot::Sender<Result<(usize, usize), String>>),
}

/// Snapshot of browser engine installation, live status, and diagnostics for Settings > Browser.
#[derive(Clone, Debug)]
pub struct EngineDiagnosticsSnapshot {
    pub status: EngineStatus,
    pub install_info: EngineInstallInfo,
    pub profile_dir: PathBuf,
    pub socket_path: Option<PathBuf>,
    pub host_log_path: PathBuf,
    pub stderr_log_path: PathBuf,
    pub recent_stderr: Option<String>,
    pub chromium_major: u32,
    pub engine_pid: u32,
    pub tab_count: usize,
    pub history_count: usize,
    pub permission_count: usize,
    pub search_engine: SearchEngine,
    pub profile_temporary: bool,
    pub profile_fallback_reason: Option<String>,
}

/// Pending dangerous/executable download save awaiting explicit user confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDownloadSave {
    pub id: u64,
    pub name: String,
    pub mime: String,
    pub source_url: Option<String>,
    pub total_bytes: Option<u64>,
    pub auto_open: bool,
}

/// Inline `<video>` element reported by the CEF engine as unsupported (H.264/AAC MP4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedVideoInfo {
    pub src: String,
    pub filename: String,
    pub mime: String,
    pub page_url: String,
    pub has_dirty_editable: bool,
}

/// Site WebAuthn / Apple Passkey request refused by the CEF passkey gate (e.g. when the running
/// macOS build lacks Apple's `com.apple.developer.web-browser.public-key-credential` entitlement).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyRefusedInfo {
    pub origin: Option<String>,
    pub kind: String,
    pub page_url: String,
    pub opener_url: Option<String>,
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
    pub pending_download_saves: Vec<PendingDownloadSave>,
    pub unsupported_video: Option<UnsupportedVideoInfo>,
    pub passkey_refused: Option<PasskeyRefusedInfo>,
    /// Opener CEF tab ID when this tab was adopted from a `window.open` popup (preserves
    /// `window.opener` for Google/Apple/OAuth sign-in flows and restores opener on `window.close()`).
    pub opener_tab_id: Option<u64>,
    pub residency: TabResidency,
    pub surface: Arc<TabSurfaceFrame>,
    pub has_engine_tab: bool,
    /// Last `(width_pt, height_pt, scale)` actually transmitted over a live socket.
    pub sent_viewport_pt: Option<(f32, f32, f32)>,
    /// Automatic responsive fit zoom applied when embedded in a narrow split pane (`< 440pt`).
    pub responsive_zoom: f64,
    /// Last effective zoom factor sent to CEF for this tab.
    pub applied_zoom: f64,
    /// Timestamp when `loading` transitioned to `true` (used to detect stuck loads / paint freezes).
    pub loading_since: Option<Instant>,
    /// Recent structured diagnostics (`EngineMsg::PageDiagnostic`) for crash/error self-awareness.
    pub recent_diagnostics: Vec<String>,
    /// Last `(url, title)` written to SQLite history to prevent cursor-hover disk-write storms.
    pub last_recorded_history: Option<(String, String)>,
    /// Last user/agent reload attempt `(timestamp, surface_frame_count)` for automatic
    /// hung-renderer escalation to single-tab respawn when consecutive reloads produce zero frames.
    pub last_reload_attempt: Option<(Instant, u64)>,
    /// Monotonically increasing main-frame document counter reported by CEF (`TabSnapshot.document`),
    /// used to distinguish freshly committed navigations from stale in-flight `TabUpdate` frames.
    pub document: u64,
    /// Page-authored JS `alert`/`confirm`/`prompt` currently held in CEF for agent handling via
    /// `Page.handleJavaScriptDialog` (populated from `Page.javascriptDialogOpening`/`Closed`).
    pub agent_dialog: Option<PageDialog>,
    /// True when this tab runs inside an isolated CEF request context (`ContextKind::Private` or
    /// other non-default context) so cookies/storage are never shared across parallel TaskSpaces.
    pub isolated: bool,
    /// Optional Fabushi TaskSpace identifier owning this tab.
    pub space_id: Option<String>,
    /// Optional named profile identifier associated with this tab.
    pub profile_id: Option<String>,
    /// Optional active fingerprint identity applied to this tab.
    pub fingerprint: Option<browser_policy::FingerprintProfileSpec>,
    /// Whether extension pages are permitted in this tab.
    pub allow_extension_pages: bool,
    /// Most recent blocked permission/device-chooser prompt reported by CEF (`PermissionPromptBlocked`).
    pub last_permission_prompt_blocked:
        Option<(String, browser_policy::BrowserPermissionPromptReason)>,
}

/// Options for opening a CEF tab with optional per-TaskSpace isolation, background pre-warming,
/// and profile binding.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenTabOptions {
    pub from_address: bool,
    pub agent_driven: bool,
    /// When true, opens the tab in the background without stealing `user_visible_tab` or
    /// `focused_tab` (used by 3-slot Swipe Feed recycler pools to pre-warm `N+1` / `N-1`).
    pub background: bool,
    pub context: ContextKind,
    pub isolated: bool,
    pub space_id: Option<String>,
    pub profile_id: Option<String>,
    pub fingerprint: Option<browser_policy::FingerprintProfileSpec>,
    pub allow_extension_pages: bool,
    pub opener_tab_id: Option<u64>,
}

impl OpenTabOptions {
    pub fn with_opener_tab_id(mut self, opener_tab_id: u64) -> Self {
        self.opener_tab_id = Some(opener_tab_id);
        self
    }
    pub fn with_from_address(mut self, from_address: bool) -> Self {
        self.from_address = from_address;
        self
    }

    pub fn with_agent_driven(mut self, agent_driven: bool) -> Self {
        self.agent_driven = agent_driven;
        self
    }

    pub fn with_background(mut self, background: bool) -> Self {
        self.background = background;
        self
    }

    pub fn with_context(mut self, context: ContextKind) -> Self {
        if context.is_isolated() {
            self.isolated = true;
        }
        self.context = context;
        self
    }

    pub fn with_isolated(mut self, isolated: bool) -> Self {
        self.isolated = isolated;
        if isolated && self.context.is_default() {
            self.context = ContextKind::Private;
        }
        self
    }

    pub fn with_space_id(mut self, space_id: impl Into<String>) -> Self {
        let trimmed = space_id.into().trim().to_owned();
        self.space_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn with_profile_id(mut self, profile_id: impl Into<String>) -> Self {
        let trimmed = profile_id.into().trim().to_owned();
        self.profile_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn with_fingerprint(
        mut self,
        fingerprint: browser_policy::FingerprintProfileSpec,
    ) -> Self {
        if self.profile_id.is_none() && !fingerprint.profile_id.trim().is_empty() {
            self.profile_id = Some(fingerprint.profile_id.trim().to_owned());
        }
        self.fingerprint = Some(fingerprint);
        self
    }

    pub fn with_allow_extension_pages(mut self, allow: bool) -> Self {
        self.allow_extension_pages = allow;
        self
    }
}

impl CefTabState {
    pub fn is_blank(&self) -> bool {
        self.url.is_empty() || self.url.eq_ignore_ascii_case("about:blank")
    }

    /// Computes the effective CEF zoom factor combining explicit user/site zoom and narrow-pane
    /// responsive auto-fit zoom (without overriding device emulation or explicit user zoom).
    pub fn effective_zoom(&self) -> f64 {
        if self.device.is_some() {
            return 1.0;
        }
        if (self.zoom - 1.0).abs() > 0.005 {
            return clamp_zoom(self.zoom);
        }
        clamp_zoom(self.responsive_zoom)
    }
}

/// Event emitted to host UI listeners when clipboard, download, video, or navigation actions arrive from CEF.
#[derive(Clone, Debug)]
pub enum CefHostUiEvent {
    CopiedText { tab_id: u64, text: String },
    CopiedImage { tab_id: u64, png_bytes: Vec<u8> },
    PopupOpened {
        opener_tab_id: u64,
        url: String,
        background: bool,
        adopted_tab_id: Option<u64>,
    },
    /// A tab (such as an OAuth popup after `window.opener.postMessage`) closed itself via `window.close()`.
    TabClosedByPage {
        tab_id: u64,
        opener_tab_id: Option<u64>,
    },
    PickedElement { tab_id: u64, element: PickedElement },
    DownloadSaveRequested { tab_id: u64, id: u64, name: String, mime: String, executable: bool },
    DownloadUpdated { tab_id: u64, file: DownloadFile },
    UnsupportedVideoDetected { tab_id: u64, info: UnsupportedVideoInfo },
    PasskeyRefused { tab_id: u64, info: PasskeyRefusedInfo },
    PasskeyRequested {
        tab_id: u64,
        request_id: u64,
        origin: String,
        kind: String,
        options_json: String,
    },
    /// A human-controlled tab requested a native OS file open/save dialog to be presented by the
    /// foreground desktop app (`CefEngineHost::answer_file_dialog`).
    FileDialogRequested {
        tab_id: u64,
        id: u64,
        mode: FileDialogKind,
        title: String,
        default_file_path: String,
        accept_filters: Vec<String>,
        accept_extensions: Vec<String>,
        accept_descriptions: Vec<String>,
    },
}

fn trim_ascii_bytes(mut s: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = s.split_first() {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = s.split_last() {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_cpu_frame_type_in_head(head: &[u8]) -> bool {
    let key = b"\"type\"";
    let mut offset = 0usize;
    while let Some(rel) = find_subslice(&head[offset..], key) {
        let pos = offset + rel;
        let boundary_ok = pos == 0
            || matches!(head[pos - 1], b'{' | b',')
            || head[pos - 1].is_ascii_whitespace();
        if boundary_ok {
            let mut idx = pos + key.len();
            while idx < head.len() && head[idx].is_ascii_whitespace() {
                idx += 1;
            }
            if idx < head.len() && head[idx] == b':' {
                idx += 1;
                while idx < head.len() && head[idx].is_ascii_whitespace() {
                    idx += 1;
                }
                let tag = b"\"cpu_frame\"";
                if head[idx..].starts_with(tag) {
                    let after = idx + tag.len();
                    if after == head.len()
                        || matches!(head[after], b',' | b'}')
                        || head[after].is_ascii_whitespace()
                    {
                        return true;
                    }
                }
            }
        }
        offset = pos + key.len();
    }
    false
}

fn parse_json_u64_field(meta: &[u8], key: &[u8]) -> Option<u64> {
    let mut offset = 0usize;
    while let Some(rel) = find_subslice(&meta[offset..], key) {
        let pos = offset + rel;
        let boundary_ok = pos == 0
            || matches!(meta[pos - 1], b'{' | b',')
            || meta[pos - 1].is_ascii_whitespace();
        if boundary_ok {
            let mut idx = pos + key.len();
            while idx < meta.len() && meta[idx].is_ascii_whitespace() {
                idx += 1;
            }
            if idx < meta.len() && meta[idx] == b':' {
                idx += 1;
                while idx < meta.len() && meta[idx].is_ascii_whitespace() {
                    idx += 1;
                }
                let start = idx;
                let mut val = 0u64;
                while idx < meta.len() && meta[idx].is_ascii_digit() {
                    val = val.checked_mul(10)?.checked_add((meta[idx] - b'0') as u64)?;
                    idx += 1;
                }
                if idx > start
                    && (idx == meta.len()
                        || matches!(meta[idx], b',' | b'}')
                        || meta[idx].is_ascii_whitespace())
                {
                    return Some(val);
                }
            }
        }
        offset = pos + key.len();
    }
    None
}

/// Fast O(1) header check identifying a standard `EngineMsg::CpuFrame` NDJSON line and returning
/// its `tab_id` WITHOUT deserializing or allocating the multi-MB `bgra_b64` string.
/// Returns `None` for non-`cpu_frame` messages or non-standard field orders (which fall back to
/// full `serde_json::from_slice` so wire compatibility stays 100%).
fn fast_peek_cpu_frame_tab_id(line: &[u8]) -> Option<u64> {
    let trimmed = trim_ascii_bytes(line);
    if trimmed.len() < 32 || trimmed[0] != b'{' || trimmed[trimmed.len() - 1] != b'}' {
        return None;
    }
    let head = &trimmed[..trimmed.len().min(512)];
    if !is_cpu_frame_type_in_head(head) {
        return None;
    }
    let b64_key_pos = find_subslice(head, b"\"bgra_b64\"")?;
    parse_json_u64_field(&head[..b64_key_pos], b"\"tab_id\"")
}

/// Zero-copy slice parser for standard `EngineMsg::CpuFrame` NDJSON lines, returning
/// `(tab_id, frame_id, width, height, bgra_b64_bytes)` directly from the raw wire buffer with
/// zero intermediate `String` allocation.
fn fast_parse_cpu_frame_bytes(line: &[u8]) -> Option<(u64, u64, u32, u32, &[u8])> {
    let trimmed = trim_ascii_bytes(line);
    if trimmed.len() < 32 || trimmed[0] != b'{' || trimmed[trimmed.len() - 1] != b'}' {
        return None;
    }
    let head = &trimmed[..trimmed.len().min(512)];
    if !is_cpu_frame_type_in_head(head) {
        return None;
    }
    let b64_key = b"\"bgra_b64\"";
    let b64_key_pos = find_subslice(head, b64_key)?;
    let meta = &head[..b64_key_pos];
    let tab_id = parse_json_u64_field(meta, b"\"tab_id\"")?;
    let frame_id = parse_json_u64_field(meta, b"\"frame_id\"")?;
    let width = u32::try_from(parse_json_u64_field(meta, b"\"width\"")?).ok()?;
    let height = u32::try_from(parse_json_u64_field(meta, b"\"height\"")?).ok()?;

    let mut idx = b64_key_pos + b64_key.len();
    while idx < trimmed.len() && trimmed[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx >= trimmed.len() || trimmed[idx] != b':' {
        return None;
    }
    idx += 1;
    while idx < trimmed.len() && trimmed[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx >= trimmed.len() || trimmed[idx] != b'"' {
        return None;
    }
    let val_start = idx + 1;

    let mut end = trimmed.len() - 1; // points at '}'
    while end > val_start && trimmed[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end <= val_start || trimmed[end - 1] != b'"' {
        return None;
    }
    let val_end = end - 1;
    Some((tab_id, frame_id, width, height, &trimmed[val_start..val_end]))
}

/// Decodes a Base64-encoded BGRA8 `CpuFrame` directly into `TabSurfaceFrame`'s recycled buffer
/// pool (`acquire_buffer`), recording decode duration in microseconds and recycling the buffer
/// on any validation or Base64 error.
fn decode_cpu_frame_into_surface(
    surfaces: &SurfaceMap,
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    bgra_b64: &[u8],
) -> bool {
    let expected_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4));
    let Some(expected) = expected_bytes.filter(|&n| n > 0 && n <= MAX_CPU_FRAME_BYTES) else {
        return false;
    };
    if bgra_b64.len() > expected.saturating_mul(4) / 3 + 16 {
        tracing::warn!(
            tab_id,
            frame_id,
            width,
            height,
            b64_bytes = bgra_b64.len(),
            "dropping oversized CpuFrame base64 payload"
        );
        return false;
    }
    let Some(surface) = surfaces
        .lock()
        .ok()
        .and_then(|m| m.get(&tab_id).cloned())
    else {
        return false;
    };
    let decode_start = Instant::now();
    let decoded_estimate = (bgra_b64.len() / 4).saturating_add(1).saturating_mul(3);
    let min_cap = expected.max(decoded_estimate);
    let mut raw = surface.acquire_buffer(min_cap);
    match base64::engine::general_purpose::STANDARD.decode_vec(bgra_b64, &mut raw) {
        Ok(()) => {
            let decode_us = decode_start.elapsed().as_micros() as u64;
            if raw.len() >= expected {
                surface.push_bgra_with_decode_us(frame_id, width, height, raw, Some(decode_us));
                true
            } else {
                surface.recycle_buffer(raw);
                false
            }
        }
        Err(_) => {
            surface.recycle_buffer(raw);
            false
        }
    }
}

enum PendingCpuFrame {
    RawNdjson(Vec<u8>),
    Parsed {
        frame_id: u64,
        width: u32,
        height: u32,
        bgra_b64: String,
    },
}

struct CpuFrameMailboxState {
    slots: HashMap<u64, PendingCpuFrame>,
    ready_order: VecDeque<u64>,
    raw_line_pool: Vec<Vec<u8>>,
    priority_tab: Option<u64>,
    closed: bool,
}

/// Per-`tab_id` 1-slot pre-decode coalescing mailbox + reusable raw-line buffer pool.
///
/// The IPC reader thread swaps incoming `CpuFrame` NDJSON bytes straight into `slots[tab_id]`
/// without JSON string allocation or Base64 decoding, dropping superseded frames BEFORE decode.
/// A dedicated worker thread decodes ONLY the latest frame per tab into `TabSurfaceFrame`'s
/// recycled pixel buffer pool, prioritizing the focused/active tab ahead of background tabs.
struct CpuFrameCoalescer {
    state: Mutex<CpuFrameMailboxState>,
    wake: Condvar,
    surfaces: SurfaceMap,
    decoded_frames: AtomicU64,
    coalesced_drops: AtomicU64,
}

impl CpuFrameCoalescer {
    fn new(surfaces: SurfaceMap) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(CpuFrameMailboxState {
                slots: HashMap::new(),
                ready_order: VecDeque::new(),
                raw_line_pool: Vec::with_capacity(MAX_RAW_LINE_POOL_BUFFERS),
                priority_tab: None,
                closed: false,
            }),
            wake: Condvar::new(),
            surfaces,
            decoded_frames: AtomicU64::new(0),
            coalesced_drops: AtomicU64::new(0),
        })
    }

    fn acquire_raw_line_buf(&self) -> Vec<u8> {
        if let Ok(mut st) = self.state.lock() {
            if let Some(mut buf) = st.raw_line_pool.pop() {
                buf.clear();
                return buf;
            }
        }
        Vec::with_capacity(4096)
    }

    fn push_raw_line_to_pool(pool: &mut Vec<Vec<u8>>, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        if cap == 0 || cap > MAX_ENGINE_WIRE_LINE_BYTES {
            return;
        }
        buf.clear();
        if pool.len() < MAX_RAW_LINE_POOL_BUFFERS {
            pool.push(buf);
        } else if let Some((min_idx, min_cap)) = pool
            .iter()
            .enumerate()
            .map(|(i, b)| (i, b.capacity()))
            .min_by_key(|&(_, c)| c)
        {
            if cap > min_cap {
                pool[min_idx] = buf;
            }
        }
    }

    fn recycle_raw_line_buf(&self, buf: Vec<u8>) {
        if let Ok(mut st) = self.state.lock() {
            if !st.closed {
                Self::push_raw_line_to_pool(&mut st.raw_line_pool, buf);
            }
        }
    }

    fn set_priority_tab(&self, tab_id: Option<u64>) {
        if let Ok(mut st) = self.state.lock() {
            st.priority_tab = tab_id;
        }
    }

    fn drop_tab(&self, tab_id: u64) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(PendingCpuFrame::RawNdjson(old_buf)) = st.slots.remove(&tab_id) {
                Self::push_raw_line_to_pool(&mut st.raw_line_pool, old_buf);
            }
            st.ready_order.retain(|&id| id != tab_id);
        }
    }

    /// Moves raw NDJSON `CpuFrame` bytes into `tab_id`'s 1-slot overwrite mailbox and returns a
    /// recycled empty buffer for the reader's next line (zero steady-state heap allocations).
    fn submit_raw_ndjson(&self, tab_id: u64, raw_line: Vec<u8>) -> Vec<u8> {
        let (superseded, next_buf) = if let Ok(mut st) = self.state.lock() {
            if st.closed {
                return raw_line;
            }
            let prev = st.slots.insert(tab_id, PendingCpuFrame::RawNdjson(raw_line));
            let res = match prev {
                Some(PendingCpuFrame::RawNdjson(mut old_buf)) => {
                    old_buf.clear();
                    (true, old_buf)
                }
                Some(PendingCpuFrame::Parsed { .. }) => (
                    true,
                    st.raw_line_pool
                        .pop()
                        .unwrap_or_else(|| Vec::with_capacity(4096)),
                ),
                None => {
                    st.ready_order.push_back(tab_id);
                    (
                        false,
                        st.raw_line_pool
                            .pop()
                            .unwrap_or_else(|| Vec::with_capacity(4096)),
                    )
                }
            };
            self.wake.notify_one();
            res
        } else {
            return Vec::with_capacity(4096);
        };
        if superseded {
            self.coalesced_drops.fetch_add(1, Ordering::Relaxed);
            if let Some(surface) = self
                .surfaces
                .lock()
                .ok()
                .and_then(|m| m.get(&tab_id).cloned())
            {
                surface.record_dropped_pre_decode(1);
            }
        }
        next_buf
    }

    fn submit_parsed(
        &self,
        tab_id: u64,
        frame_id: u64,
        width: u32,
        height: u32,
        bgra_b64: String,
    ) {
        let superseded = if let Ok(mut st) = self.state.lock() {
            if st.closed {
                return;
            }
            let prev = st.slots.insert(
                tab_id,
                PendingCpuFrame::Parsed {
                    frame_id,
                    width,
                    height,
                    bgra_b64,
                },
            );
            let was_superseded = match prev {
                Some(PendingCpuFrame::RawNdjson(old_buf)) => {
                    Self::push_raw_line_to_pool(&mut st.raw_line_pool, old_buf);
                    true
                }
                Some(PendingCpuFrame::Parsed { .. }) => true,
                None => {
                    st.ready_order.push_back(tab_id);
                    false
                }
            };
            self.wake.notify_one();
            was_superseded
        } else {
            return;
        };
        if superseded {
            self.coalesced_drops.fetch_add(1, Ordering::Relaxed);
            if let Some(surface) = self
                .surfaces
                .lock()
                .ok()
                .and_then(|m| m.get(&tab_id).cloned())
            {
                surface.record_dropped_pre_decode(1);
            }
        }
    }

    fn pop_next_ready(st: &mut CpuFrameMailboxState) -> Option<(u64, PendingCpuFrame)> {
        if let Some(prio) = st.priority_tab {
            if let Some(entry) = st.slots.remove(&prio) {
                st.ready_order.retain(|&id| id != prio);
                return Some((prio, entry));
            }
        }
        while let Some(tid) = st.ready_order.pop_front() {
            if let Some(entry) = st.slots.remove(&tid) {
                return Some((tid, entry));
            }
        }
        None
    }

    fn decode_pending_entry(&self, tab_id: u64, entry: PendingCpuFrame) -> bool {
        let decoded = match entry {
            PendingCpuFrame::RawNdjson(raw_line) => {
                let mut ok = false;
                if let Some((parsed_tid, frame_id, width, height, b64_slice)) =
                    fast_parse_cpu_frame_bytes(&raw_line)
                {
                    ok = decode_cpu_frame_into_surface(
                        &self.surfaces,
                        parsed_tid,
                        frame_id,
                        width,
                        height,
                        b64_slice,
                    );
                }
                if !ok {
                    // Fallback to full RFC 8259 JSON parse for escaped strings or non-standard field ordering.
                    let trimmed = trim_ascii_bytes(&raw_line);
                    if let Ok(EngineMsg::CpuFrame {
                        tab_id: parsed_tid,
                        frame_id,
                        width,
                        height,
                        bgra_b64,
                    }) = serde_json::from_slice::<EngineMsg>(trimmed)
                    {
                        ok = decode_cpu_frame_into_surface(
                            &self.surfaces,
                            parsed_tid,
                            frame_id,
                            width,
                            height,
                            bgra_b64.as_bytes(),
                        );
                    }
                }
                self.recycle_raw_line_buf(raw_line);
                ok
            }
            PendingCpuFrame::Parsed {
                frame_id,
                width,
                height,
                bgra_b64,
            } => decode_cpu_frame_into_surface(
                &self.surfaces,
                tab_id,
                frame_id,
                width,
                height,
                bgra_b64.as_bytes(),
            ),
        };
        if decoded {
            self.decoded_frames.fetch_add(1, Ordering::Relaxed);
        }
        decoded
    }

    #[cfg(test)]
    fn drain_one_nonblocking(&self) -> Option<u64> {
        let next = {
            let mut st = self.state.lock().ok()?;
            Self::pop_next_ready(&mut st)
        };
        let (tab_id, entry) = next?;
        let _ = self.decode_pending_entry(tab_id, entry);
        Some(tab_id)
    }

    fn decoded_frames(&self) -> u64 {
        self.decoded_frames.load(Ordering::Relaxed)
    }

    fn coalesced_drops(&self) -> u64 {
        self.coalesced_drops.load(Ordering::Relaxed)
    }

    fn run_worker_loop(self: Arc<Self>) {
        loop {
            let next = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                while st.slots.is_empty() && !st.closed {
                    st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                if st.closed {
                    break;
                }
                Self::pop_next_ready(&mut st)
            };
            if let Some((tab_id, entry)) = next {
                let _ = self.decode_pending_entry(tab_id, entry);
            }
        }
    }

    fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            st.slots.clear();
            st.ready_order.clear();
            st.raw_line_pool.clear();
            self.wake.notify_all();
        }
    }
}

struct FrameCoalescerGuard(Arc<CpuFrameCoalescer>);

impl Drop for FrameCoalescerGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct ConnectionHandle {
    _generation: u64,
    outbox: mpsc::Sender<HostMsg>,
    child_pid: Option<u32>,
    child_exited: Option<Arc<(Mutex<bool>, Condvar)>>,
    sock_path: PathBuf,
    stderr_tail: Option<StderrTail>,
    _writer_thread: Option<JoinHandle<()>>,
    _reader_thread: Option<JoinHandle<()>>,
    frame_coalescer: Option<FrameCoalescerGuard>,
    _frame_decode_thread: Option<JoinHandle<()>>,
    #[cfg(target_os = "macos")]
    _mach_receiver: Option<crate::engine::frame::mach_pipe::MachReceiver>,
}

struct InnerState {
    data_dir: PathBuf,
    engine_root: PathBuf,
    profile_dir: PathBuf,
    /// Authoritative runtime profile directory reported by the connected CEF engine in
    /// `EngineMsg::Ready` (or detected `<profile>-throwaway/pid-<pid>` for legacy engines).
    active_profile_dir: Option<PathBuf>,
    /// True when the connected CEF engine opened a throwaway profile.
    active_profile_temporary: bool,
    /// Optional per-profile socket filename disambiguator so concurrent per-profile CEF sidecars
    /// in the same process never collide on `data_dir/run/browser-engine-<pid>.sock`.
    socket_tag: Option<String>,
    downloads_dir: PathBuf,
    tab_sandboxes: HashMap<u64, Arc<crate::sandbox::SessionSandbox>>,
    /// Unredacted wire contexts (carrying ephemeral loopback `RemoteProxyConfig` credentials)
    /// kept strictly internal for `HostMsg::OpenTab` / respawn, while `CefTabState.context` stays redacted.
    tab_wire_contexts: HashMap<u64, ContextKind>,
    recent_downloads: Vec<DownloadFile>,
    locale: String,
    search_engine: SearchEngine,
    status: EngineStatus,
    caps: EngineCapabilities,
    tabs: Vec<CefTabState>,
    focused_tab: Option<u64>,
    /// User's currently viewed browser tab so opening background agent tabs never hides/freezes it.
    user_visible_tab: Option<u64>,
    /// Whether the desktop browser pane is currently visible and unoccluded. When false, no tabs
    /// are reported in `SetVisibleTabs` so Chromium throttles/sleeps hidden tabs (only actively
    /// unthrottled agent tabs stay awake at 15 FPS).
    ui_visible: bool,
    /// Tabs currently attached to the desktop `BrowserWorkspace` tab strip (exempt from idle reap).
    ui_attached_tabs: BTreeSet<u64>,
    /// Last known `(url, agent_driven)` of closed tabs so accidental/unexpected closes can resurrect.
    last_known_tab_urls: HashMap<u64, (String, bool)>,
    unthrottled_tabs: BTreeSet<u64>,
    /// Authoritative viewport `(width_pt, height_pt, scale)` reported by the desktop UI surface
    /// (`CefEngineSurface`). Kept separate from programmatic/headless `last_viewport` so bot
    /// `1280x800` fallbacks never poison newly opened desktop tabs into flashing as a window.
    ui_viewport: Option<((f32, f32), f32)>,
    last_viewport: ((f32, f32), f32),
    /// Requested display-matched offscreen frame rate (15..=240 Hz) forwarded via `HostMsg::SetFrameRate`.
    target_frame_rate_fps: Option<u32>,
    dark_mode: bool,
    host_passkeys: bool,
    host_file_dialogs: bool,
    share_sign_ins: bool,
    /// Configurable MV3 extensions toggle advertised in `HostMsg::Hello`.
    extensions_enabled: bool,
    /// Extension directories passed via `--extension <path>` on sidecar launch.
    extension_paths: Vec<PathBuf>,
    /// Opt-in daily-driver mode advertised in `HostMsg::Hello` for human tabs.
    daily_driver: bool,
    /// Active Linux dmabuf pools `(tab_id, pool_id) -> (width, height, buffers)` for graceful CPU fallback.
    dmabuf_pools: HashMap<(u64, u64), (u32, u32, u32)>,
    dmabuf_fallback_sent: bool,
    shared_frame_count: u64,
    dmabuf_frame_count: u64,
    pending_opens: Vec<(u64, String)>,
    pending_requests: HashMap<u64, PendingRequest>,
    ui_events: VecDeque<CefHostUiEvent>,
    site_zoom: SiteZoomStore,
    site_permissions: SitePermissions,
    conn: Option<ConnectionHandle>,
    connect_generation: u64,
    last_socket_path: Option<PathBuf>,
    last_stderr_tail: Option<StderrTail>,
    waker: Option<FrameWaker>,
    waker_slots: HashMap<u64, FrameWaker>,
    download_in_flight: bool,
    prefetch_started: bool,
    consecutive_cdp_timeouts: u32,
    last_pong_at: Option<Instant>,
    /// Optional CEF cookie partition (`None` for Default context, `Some("profile:<id>")` for
    /// dedicated fingerprint profile sidecars).
    cookie_partition: Option<String>,
    /// Profile namespace key inside `BrowserProfileStore` (`"default"` or `<profile_id>`).
    profile_store_namespace: String,
    /// Base `bot_browser` directory holding `profiles/<namespace>/cookies.json` for additive
    /// startup hydration into live CEF.
    profile_store_base_dir: Option<PathBuf>,
    /// Cloud-synced cookies queued while CEF was not yet connected; injected on `EngineMsg::Ready`
    /// BEFORE `flush_pending_opens()` so tabs open already signed in.
    staged_synced_cookies: Vec<WireCookie>,
}

impl InnerState {
    fn effective_upload_profile_dir(&self) -> PathBuf {
        self.active_profile_dir
            .clone()
            .unwrap_or_else(|| self.profile_dir.clone())
    }

    fn all_upload_profile_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::with_capacity(2);
        if let Some(ref active) = self.active_profile_dir {
            dirs.push(active.clone());
        }
        if !dirs.iter().any(|d| d == &self.profile_dir) {
            dirs.push(self.profile_dir.clone());
        }
        dirs
    }

    fn push_ui_event(&mut self, event: CefHostUiEvent) {
        if self.ui_events.len() >= MAX_PENDING_UI_EVENTS {
            self.ui_events.pop_front();
        }
        self.ui_events.push_back(event);
    }

    fn remember_tab_snapshot(&mut self, tab_id: u64, url: String, agent_driven: bool) {
        if self.last_known_tab_urls.len() >= 64 && !self.last_known_tab_urls.contains_key(&tab_id) {
            if let Some(&oldest_key) = self.last_known_tab_urls.keys().next() {
                self.last_known_tab_urls.remove(&oldest_key);
            }
        }
        self.last_known_tab_urls.insert(tab_id, (url, agent_driven));
    }

    fn resolve_installed(&self) -> Option<InstalledEngine> {
        locate_installed_engine_in_root(&self.engine_root).or_else(|| {
            let legacy = engine_root_dir(&self.data_dir);
            if legacy != self.engine_root {
                locate_installed_engine(&self.data_dir)
            } else {
                None
            }
        })
    }

    fn requeue_tabs(&mut self) {
        for tab in &mut self.tabs {
            if !tab.has_engine_tab {
                tab.sent_viewport_pt = None;
                tab.applied_zoom = 1.0;
                if !self.pending_opens.iter().any(|(id, _)| *id == tab.id) {
                    self.pending_opens.push((tab.id, tab.url.clone()));
                }
            }
        }
    }

    /// Computes the union of visible tabs (`user_visible_tab` + `focused_tab`) that exist on the
    /// engine so background agent tabs never steal visibility and freeze the user's viewed tab.
    fn compute_visible_tab_ids(&self) -> Vec<u64> {
        if !self.ui_visible {
            return Vec::new();
        }
        let mut ids: Vec<u64> = Vec::with_capacity(3);
        for cand in [self.user_visible_tab, self.focused_tab].into_iter().flatten() {
            if self.tabs.iter().any(|t| t.id == cand && t.has_engine_tab) && !ids.contains(&cand) {
                ids.push(cand);
            }
        }
        if ids.is_empty() {
            if let Some(last) = self.tabs.iter().rev().find(|t| t.has_engine_tab) {
                ids.push(last.id);
            }
        }
        // Keep an OAuth popup's opener tab awake while the popup is visible so
        // `window.opener.postMessage(...)` completes immediately without hidden-tab throttling.
        let opener_ids: Vec<u64> = ids
            .iter()
            .filter_map(|id| self.tabs.iter().find(|t| t.id == *id)?.opener_tab_id)
            .collect();
        for opener_id in opener_ids {
            if self.tabs.iter().any(|t| t.id == opener_id && t.has_engine_tab)
                && !ids.contains(&opener_id)
            {
                ids.push(opener_id);
            }
        }
        ids
    }
}

const MAX_CEF_OBSERVER_EVENTS: usize = 48;

fn sanitize_cef_observer_text(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len().min(280));
    let mut prev_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !collapsed.is_empty() {
                collapsed.push(' ');
                prev_ws = true;
            }
        } else if !ch.is_control() {
            collapsed.push(ch);
            prev_ws = false;
        }
        if collapsed.chars().count() >= 280 {
            break;
        }
    }
    let trimmed = collapsed.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("bearer ")
        || lower.contains("sk-")
        || lower.contains("ghp_")
        || lower.contains("gho_")
        || lower.contains("ghu_")
        || lower.contains("ghs_")
        || lower.contains("ghr_")
    {
        return "[REDACTED]".to_owned();
    }
    trimmed.to_owned()
}

/// Per-tab host-side CDP transient event, OOPIF session, popup, file chooser, and in-flight
/// network buffer fed by `EngineMsg::CdpEvent`, `PopupOpen`, `Download`, `AuthAgentRequired`,
/// and `FileChooserBlocked`. Immune to webpage main-world JS tampering.
#[derive(Default)]
struct CefTabObserverBuffer {
    next_seq: u64,
    events: VecDeque<BrowserTransientEvent>,
    network_inflight: NetworkInflightTracker,
    /// Verified non-extension web OOPIF sessions: `session_id -> frame_id`.
    oopif_sessions: HashMap<String, String>,
    recent_popups: VecDeque<crate::types::PopupEvent>,
    recent_file_choosers: VecDeque<crate::types::FileChooserEvent>,
    recent_downloads: VecDeque<crate::types::CdpDownloadEvent>,
}

impl CefTabObserverBuffer {
    fn push(&mut self, kind: &str, level: &str, raw_text: &str, source: &str) {
        let cleaned = sanitize_cef_observer_text(raw_text);
        if cleaned.len() < 2 {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        if let Some(last) = self.events.back() {
            if last.kind == kind
                && last.text == cleaned
                && now_ms.saturating_sub(last.ts_ms) < 1500
            {
                return;
            }
        }
        self.next_seq = self.next_seq.saturating_add(1);
        self.events.push_back(BrowserTransientEvent {
            seq: self.next_seq,
            ts_ms: now_ms,
            age_ms: 0,
            kind: kind.to_owned(),
            level: level.to_owned(),
            text: cleaned,
            source: Some(source.chars().take(80).collect()),
        });
        while self.events.len() > MAX_CEF_OBSERVER_EVENTS {
            self.events.pop_front();
        }
    }

    fn ingest_cdp_event(&mut self, method: &str, params: &Value) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.network_inflight
            .ingest_cdp_event_at(method, params, now_ms);
        match method {
            "Network.loadingFailed" => {
                if params.get("canceled").and_then(Value::as_bool) == Some(true) {
                    return;
                }
                let err_text = params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed");
                if err_text.to_ascii_lowercase().contains("aborted") {
                    return;
                }
                self.push(
                    "network_error",
                    "error",
                    &format!("Network loading failed: {err_text}"),
                    "cdp:Network.loadingFailed",
                );
            }
            "Network.responseReceived" => {
                let Some(resp) = params.get("response") else {
                    return;
                };
                let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0);
                if status >= 400 {
                    let raw_url = resp.get("url").and_then(Value::as_str).unwrap_or("");
                    let redacted = crate::host_facts::redact_sensitive_url(raw_url);
                    let short = url::Url::parse(&redacted)
                        .map(|u| u.path().to_string())
                        .unwrap_or(redacted);
                    self.push(
                        "network_error",
                        "error",
                        &format!("HTTP {status} ({short})"),
                        "cdp:Network.responseReceived",
                    );
                }
            }
            "Log.entryAdded" => {
                let Some(entry) = params.get("entry") else {
                    return;
                };
                let level = entry.get("level").and_then(Value::as_str).unwrap_or("");
                if matches!(level, "error" | "warning") {
                    let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
                    self.push("console_error", level, text, "cdp:Log.entryAdded");
                }
            }
            "Runtime.exceptionThrown" => {
                let details = params.get("exceptionDetails");
                let text = details
                    .and_then(|d| {
                        d.get("exception")
                            .and_then(|e| e.get("description").or_else(|| e.get("value")))
                            .and_then(Value::as_str)
                            .or_else(|| d.get("text").and_then(Value::as_str))
                    })
                    .unwrap_or("");
                if !text.to_ascii_lowercase().contains("resizeobserver") {
                    self.push(
                        "console_error",
                        "error",
                        text,
                        "cdp:Runtime.exceptionThrown",
                    );
                }
            }
            "Runtime.consoleAPICalled" => {
                let call_type = params.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(call_type, "error" | "assert") {
                    let text = params
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|args| {
                            args.iter()
                                .filter_map(|a| {
                                    a.get("value")
                                        .and_then(Value::as_str)
                                        .or_else(|| a.get("description").and_then(Value::as_str))
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    if !text.to_ascii_lowercase().contains("resizeobserver") {
                        self.push(
                            "console_error",
                            "error",
                            &text,
                            "cdp:Runtime.consoleAPICalled",
                        );
                    }
                }
            }
            "Page.javascriptDialogOpening" => {
                let kind = params.get("type").and_then(Value::as_str).unwrap_or("dialog");
                let msg = params.get("message").and_then(Value::as_str).unwrap_or("");
                self.push(
                    "js_dialog",
                    "warning",
                    &format!("JS {kind} dialog opened: {msg}"),
                    "cdp:Page.javascriptDialogOpening",
                );
            }
            "Target.attachedToTarget" => {
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let target_info = params.get("targetInfo");
                let target_type = target_info
                    .and_then(|t| t.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let target_id = target_info
                    .and_then(|t| t.get("targetId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let target_url = target_info
                    .and_then(|t| t.get("url"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let is_restricted = target_url.starts_with("chrome-extension://")
                    || target_url.starts_with("chrome://")
                    || target_url.starts_with("devtools://");
                if !session_id.is_empty()
                    && !target_id.is_empty()
                    && target_type == "iframe"
                    && !is_restricted
                {
                    if self.oopif_sessions.len() >= 64 {
                        if let Some(oldest) = self.oopif_sessions.keys().next().cloned() {
                            self.oopif_sessions.remove(&oldest);
                        }
                    }
                    self.oopif_sessions
                        .insert(session_id.to_owned(), target_id.to_owned());
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(sid) = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.oopif_sessions.remove(sid);
                }
            }
            "Target.targetCreated" => {
                if let Some(info) = params.get("targetInfo") {
                    let target_type = info.get("type").and_then(Value::as_str).unwrap_or("");
                    let opener = info
                        .get("openerId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if target_type == "page" && opener.is_some() {
                        let target_id = info
                            .get("targetId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let url = info
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let title = info
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let opener_frame = info
                            .get("openerFrameId")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        self.push_popup(crate::types::PopupEvent {
                            target_id,
                            url,
                            title,
                            opener_target_id: opener.map(ToOwned::to_owned),
                            opener_frame_id: opener_frame,
                            opened_at_ms: now_ms,
                        });
                    }
                }
            }
            "Page.fileChooserOpened" => {
                let frame_id = params
                    .get("frameId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let mode = params
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("selectSingle")
                    .to_owned();
                let backend_node_id = params.get("backendNodeId").and_then(Value::as_i64);
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                if self.recent_file_choosers.len() >= 16 {
                    self.recent_file_choosers.pop_front();
                }
                self.recent_file_choosers.push_back(crate::types::FileChooserEvent {
                    frame_id,
                    mode,
                    backend_node_id,
                    session_id,
                    opened_at_ms: now_ms,
                });
            }
            "Page.downloadWillBegin" => {
                let guid = params
                    .get("guid")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !guid.is_empty() {
                    let url = params
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let suggested_filename = params
                        .get("suggestedFilename")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    self.upsert_download_event(crate::types::CdpDownloadEvent {
                        guid,
                        url,
                        suggested_filename,
                        state: "inProgress".to_owned(),
                        total_bytes: 0,
                        received_bytes: 0,
                        updated_at_ms: now_ms,
                    });
                }
            }
            "Page.downloadProgress" => {
                let guid = params
                    .get("guid")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !guid.is_empty() {
                    let state = params
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("inProgress")
                        .to_owned();
                    let total_bytes = params
                        .get("totalBytes")
                        .and_then(Value::as_f64)
                        .map(|v| v.max(0.0) as u64)
                        .unwrap_or(0);
                    let received_bytes = params
                        .get("receivedBytes")
                        .and_then(Value::as_f64)
                        .map(|v| v.max(0.0) as u64)
                        .unwrap_or(0);
                    if let Some(existing) = self.recent_downloads.iter_mut().find(|d| d.guid == guid) {
                        existing.state = state;
                        if total_bytes > 0 {
                            existing.total_bytes = total_bytes;
                        }
                        existing.received_bytes = received_bytes;
                        existing.updated_at_ms = now_ms;
                    } else {
                        self.upsert_download_event(crate::types::CdpDownloadEvent {
                            guid: guid.to_owned(),
                            url: String::new(),
                            suggested_filename: String::new(),
                            state,
                            total_bytes,
                            received_bytes,
                            updated_at_ms: now_ms,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn push_popup(&mut self, popup: crate::types::PopupEvent) {
        if self.recent_popups.len() >= 16 {
            self.recent_popups.pop_front();
        }
        self.recent_popups.push_back(popup);
    }

    fn upsert_download_event(&mut self, evt: crate::types::CdpDownloadEvent) {
        if let Some(existing) = self.recent_downloads.iter_mut().find(|d| d.guid == evt.guid) {
            if !evt.url.is_empty() {
                existing.url = evt.url;
            }
            if !evt.suggested_filename.is_empty() {
                existing.suggested_filename = evt.suggested_filename;
            }
            existing.state = evt.state;
            if evt.total_bytes > 0 {
                existing.total_bytes = evt.total_bytes;
            }
            existing.received_bytes = evt.received_bytes;
            existing.updated_at_ms = evt.updated_at_ms;
        } else {
            if self.recent_downloads.len() >= 32 {
                self.recent_downloads.pop_front();
            }
            self.recent_downloads.push_back(evt);
        }
    }

    fn clear_oopif_sessions(&mut self) {
        self.oopif_sessions.clear();
    }

    fn list_oopif_sessions(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .oopif_sessions
            .iter()
            .map(|(sid, fid)| (fid.clone(), sid.clone()))
            .collect();
        out.sort();
        out
    }

    fn take_recent_popups(&mut self) -> Vec<crate::types::PopupEvent> {
        self.recent_popups.drain(..).collect()
    }

    fn take_recent_file_choosers(&mut self) -> Vec<crate::types::FileChooserEvent> {
        self.recent_file_choosers.drain(..).collect()
    }

    fn recent_download_events(&self) -> Vec<crate::types::CdpDownloadEvent> {
        self.recent_downloads.iter().cloned().collect()
    }

    fn events_since(&self, since_seq: u64, limit: usize) -> Vec<BrowserTransientEvent> {
        if limit == 0 || self.events.is_empty() {
            return Vec::new();
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let start = self.events.partition_point(|e| e.seq <= since_seq);
        let available = self.events.len().saturating_sub(start);
        let slice_start = if available > limit {
            self.events.len() - limit
        } else {
            start
        };
        let mut matched = Vec::with_capacity(self.events.len().saturating_sub(slice_start));
        for e in self.events.iter().skip(slice_start) {
            let mut cloned = e.clone();
            cloned.age_ms = now_ms.saturating_sub(cloned.ts_ms).max(0) as u64;
            matched.push(cloned);
        }
        matched
    }

    fn inflight_network_count(&mut self) -> usize {
        self.network_inflight.inflight_count()
    }

    fn last_network_activity_ms(&self) -> i64 {
        self.network_inflight.last_activity_ms()
    }
}

/// Thread-safe pure-Rust controller for the standalone CEF 156 Browser Engine sidecar.
pub struct CefEngineHost {
    self_weak: Weak<Self>,
    inner: Arc<Mutex<InnerState>>,
    surfaces: SurfaceMap,
    /// Per-tab host-side CDP transient event & in-flight network observers (separate lock from `inner`).
    observers: Arc<Mutex<HashMap<u64, CefTabObserverBuffer>>>,
    /// Separate lock for SQLite history writes so disk I/O never stalls `inner` or GPUI UI reads.
    history: Arc<Mutex<Option<HistoryStore>>>,
    /// Separate lock for persistent JSON bookmarks (`browser-bookmarks.json`) with LWW tombstones.
    bookmarks: Arc<Mutex<BookmarkStore>>,
    /// Incremented strictly on tab/engine metadata changes (NOT on raw video frames or CDP replies).
    state_generation: AtomicU64,
    /// Event-driven broadcast of `state_generation` for zero-polling async waiters.
    state_watch: watch::Sender<u64>,
    next_tab_id: AtomicU64,
    next_req_id: AtomicU64,
    next_notice_token: AtomicU64,
    shutting_down: Arc<AtomicBool>,
    poisoned_cookies_healed_gen: AtomicU64,
    hydrated_cookies_gen: AtomicU64,
    tokio_handle: Mutex<Option<tokio::runtime::Handle>>,
    idle_shutdown_generation: Arc<AtomicU64>,
    idle_shutdown_armed: Arc<AtomicBool>,
    idle_shutdown_notify: Arc<Notify>,
    idle_shutdown_cv: Arc<(Mutex<u64>, Condvar)>,
}

impl std::fmt::Debug for CefEngineHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CefEngineHost")
            .field("status", &self.status())
            .finish()
    }
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

impl CefEngineHost {
    pub fn new(data_dir: impl AsRef<Path>) -> Arc<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let engine_root = engine_root_dir(&data_dir);
        Self::new_with_engine_root(data_dir, engine_root)
    }

    /// Creates a `CefEngineHost` with a shared `engine_root` (so the ~300 MB CEF binary is
    /// installed once across accounts) while keeping profile, cookies, history, zoom, and site
    /// permissions strictly isolated inside `data_dir`.
    pub fn new_with_engine_root(
        data_dir: impl AsRef<Path>,
        engine_root: impl AsRef<Path>,
    ) -> Arc<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let engine_root = engine_root.as_ref().to_path_buf();
        let profile_dir = std::env::var_os(ENV_ENGINE_PROFILE)
            .or_else(|| std::env::var_os("OPENCODE_BROWSER_PROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("browser-profile"));
        Self::build_host_instance(data_dir, engine_root, profile_dir, "zh-CN", None, false)
    }

    /// Creates a dedicated `CefEngineHost` bound exclusively to one fingerprint profile directory
    /// and locale, ignoring global `FABUSHI_BROWSER_PROFILE` / `OPENCODE_BROWSER_PROFILE` overrides
    /// so each profile spawns its own isolated CEF sidecar process, cookie jar, NetworkService,
    /// history, zoom, permissions, and Unix domain socket.
    pub fn new_for_profile(
        data_dir: impl AsRef<Path>,
        engine_root: impl AsRef<Path>,
        profile_dir: impl AsRef<Path>,
        locale: &str,
    ) -> Arc<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let engine_root = engine_root.as_ref().to_path_buf();
        let profile_dir = profile_dir.as_ref().to_path_buf();
        let resolved_locale = {
            let trimmed = locale.trim();
            if trimmed.is_empty() {
                "en-US"
            } else {
                trimmed
            }
        };
        let mut hasher = Sha256::new();
        hasher.update(profile_dir.as_os_str().as_encoded_bytes());
        let digest = hasher.finalize();
        let socket_tag: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        Self::build_host_instance(
            data_dir,
            engine_root,
            profile_dir,
            resolved_locale,
            Some(socket_tag),
            true,
        )
    }

    fn build_host_instance(
        data_dir: PathBuf,
        engine_root: PathBuf,
        profile_dir: PathBuf,
        locale: &str,
        socket_tag: Option<String>,
        isolated_profile_meta: bool,
    ) -> Arc<Self> {
        let has_installed = locate_installed_engine_in_root(&engine_root).is_some()
            || (engine_root != engine_root_dir(&data_dir)
                && locate_installed_engine(&data_dir).is_some());
        let has_sock_env = !isolated_profile_meta
            && std::env::var_os(ENV_ENGINE_SOCKET)
                .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
                .filter(|v| !v.is_empty())
                .is_some();

        let initial_status = if current_target_key().is_none() && !has_sock_env {
            EngineStatus::Unsupported
        } else if has_installed || has_sock_env {
            EngineStatus::Installed
        } else {
            EngineStatus::NotInstalled
        };

        let meta_root = if isolated_profile_meta {
            let _ = std::fs::create_dir_all(&profile_dir);
            profile_dir.clone()
        } else {
            data_dir.clone()
        };
        let downloads_dir = resolve_browser_downloads_dir(&data_dir, &profile_dir);
        let history = HistoryStore::open(meta_root.join("browser-history.sqlite"))
            .ok()
            .or_else(|| HistoryStore::open_in_memory().ok());
        let bookmarks = BookmarkStore::open(meta_root.join("browser-bookmarks.json"));
        let site_zoom = SiteZoomStore::open(meta_root.join("browser-site-zoom.json"));
        let site_permissions = SitePermissions::open(meta_root.join("browser-site-permissions.json"));
        let (state_watch, _) = watch::channel(1u64);
        let extensions_enabled = env_flag_enabled("FABUSHI_CEF_EXTENSIONS");
        let daily_driver = env_flag_enabled("FABUSHI_CEF_DAILY_DRIVER");

        Arc::new_cyclic(|self_weak| Self {
            self_weak: self_weak.clone(),
            inner: Arc::new(Mutex::new(InnerState {
                data_dir,
                engine_root,
                profile_dir,
                active_profile_dir: None,
                active_profile_temporary: false,
                socket_tag,
                downloads_dir,
                tab_sandboxes: HashMap::new(),
                tab_wire_contexts: HashMap::new(),
                recent_downloads: Vec::new(),
                locale: locale.to_owned(),
                search_engine: SearchEngine::Google,
                status: initial_status,
                caps: EngineCapabilities::default(),
                tabs: Vec::new(),
                focused_tab: None,
                user_visible_tab: None,
                ui_visible: true,
                ui_attached_tabs: BTreeSet::new(),
                last_known_tab_urls: HashMap::new(),
                unthrottled_tabs: BTreeSet::new(),
                ui_viewport: None,
                last_viewport: ((1280.0, 800.0), 2.0),
                target_frame_rate_fps: None,
                dark_mode: true,
                host_passkeys: false,
                host_file_dialogs: false,
                share_sign_ins: false,
                extensions_enabled,
                extension_paths: Vec::new(),
                daily_driver,
                dmabuf_pools: HashMap::new(),
                dmabuf_fallback_sent: false,
                shared_frame_count: 0,
                dmabuf_frame_count: 0,
                pending_opens: Vec::new(),
                pending_requests: HashMap::new(),
                ui_events: VecDeque::new(),
                site_zoom,
                site_permissions,
                conn: None,
                connect_generation: 0,
                last_socket_path: None,
                last_stderr_tail: None,
                waker: None,
                waker_slots: HashMap::new(),
                download_in_flight: false,
                prefetch_started: false,
                consecutive_cdp_timeouts: 0,
                last_pong_at: None,
                cookie_partition: None,
                profile_store_namespace: "default".to_owned(),
                profile_store_base_dir: None,
                staged_synced_cookies: Vec::new(),
            })),
            surfaces: Arc::new(Mutex::new(HashMap::new())),
            observers: Arc::new(Mutex::new(HashMap::new())),
            history: Arc::new(Mutex::new(history)),
            bookmarks: Arc::new(Mutex::new(bookmarks)),
            state_generation: AtomicU64::new(1),
            state_watch,
            next_tab_id: AtomicU64::new(1),
            next_req_id: AtomicU64::new(1),
            next_notice_token: AtomicU64::new(1),
            shutting_down: Arc::new(AtomicBool::new(false)),
            poisoned_cookies_healed_gen: AtomicU64::new(0),
            hydrated_cookies_gen: AtomicU64::new(0),
            tokio_handle: Mutex::new(tokio::runtime::Handle::try_current().ok()),
            idle_shutdown_generation: Arc::new(AtomicU64::new(0)),
            idle_shutdown_armed: Arc::new(AtomicBool::new(false)),
            idle_shutdown_notify: Arc::new(Notify::new()),
            idle_shutdown_cv: Arc::new((Mutex::new(0), Condvar::new())),
        })
    }

    /// Configures the default CEF cookie partition (`None` for global Default context, or
    /// `Some("profile:<id>")` for a dedicated fingerprint profile host) and matching
    /// `BrowserProfileStore` namespace.
    pub fn set_cookie_partition(
        &self,
        partition: Option<String>,
        profile_namespace: impl Into<String>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.cookie_partition = partition.and_then(|p| {
                let t = p.trim();
                (!t.is_empty()).then(|| t.to_owned())
            });
            let ns = profile_namespace.into();
            let trimmed = ns.trim();
            if !trimmed.is_empty() {
                g.profile_store_namespace = trimmed.to_owned();
            }
        }
    }

    /// Returns the configured CEF cookie partition for this host (`None` for Default context).
    pub fn cookie_partition(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.cookie_partition.clone())
    }

    /// Configures the base `bot_browser` directory holding `profiles/<namespace>/cookies.json` so
    /// CEF can perform additive non-clobbering startup cookie hydration on `EngineMsg::Ready`.
    pub fn set_profile_store_base_dir(&self, dir: Option<PathBuf>) {
        if let Ok(mut g) = self.inner.lock() {
            g.profile_store_base_dir = dir;
        }
    }

    /// Stages cloud-synced cookies while CEF is disconnected so they are flushed into the CEF
    /// cookie store on `EngineMsg::Ready` strictly BEFORE `flush_pending_opens()`.
    pub fn queue_synced_cookies(&self, cookies: Vec<WireCookie>) {
        if cookies.is_empty() {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            let mut merged: HashMap<(String, String, String), WireCookie> =
                HashMap::with_capacity(g.staged_synced_cookies.len() + cookies.len());
            for c in g.staged_synced_cookies.drain(..).chain(cookies) {
                let key = (
                    c.host.trim().to_ascii_lowercase(),
                    if c.path.trim().is_empty() {
                        "/".to_owned()
                    } else {
                        c.path.trim().to_owned()
                    },
                    c.name.clone(),
                );
                merged.insert(key, c);
            }
            g.staged_synced_cookies = merged.into_values().collect();
        }
    }

    /// Number of staged cloud-synced cookies awaiting `EngineMsg::Ready` injection.
    pub fn staged_synced_cookie_count(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.staged_synced_cookies.len())
            .unwrap_or(0)
    }

    pub fn host_observer_events_since(
        &self,
        tab_id: u64,
        since_seq: u64,
        limit: usize,
    ) -> Vec<BrowserTransientEvent> {
        self.observers
            .lock()
            .ok()
            .and_then(|map| map.get(&tab_id).map(|buf| buf.events_since(since_seq, limit)))
            .unwrap_or_default()
    }

    /// Returns verified non-extension web OOPIF `(frame_id, session_id)` pairs tracked for `tab_id`.
    pub fn list_oopif_sessions(&self, tab_id: u64) -> Vec<(String, String)> {
        self.observers
            .lock()
            .ok()
            .and_then(|map| map.get(&tab_id).map(CefTabObserverBuffer::list_oopif_sessions))
            .unwrap_or_default()
    }

    /// Returns the currently open JS dialog on `tab_id` (checking both `prompts.dialog` and
    /// CDP-tracked `agent_dialog`).
    pub fn active_js_dialog(&self, tab_id: u64) -> Option<crate::types::JsDialogState> {
        let guard = self.inner.lock().ok()?;
        let tab = guard.tabs.iter().find(|t| t.id == tab_id)?;
        let (dlg, has_browser_handler) = if let Some(d) = tab.prompts.dialog.open() {
            (d, true)
        } else if let Some(d) = tab.agent_dialog.as_ref() {
            (d, false)
        } else {
            return None;
        };
        let dialog_type = match dlg.kind {
            DialogKind::Alert => "alert",
            DialogKind::Confirm => "confirm",
            DialogKind::Prompt => "prompt",
            DialogKind::Leave => "beforeunload",
        };
        Some(crate::types::JsDialogState {
            dialog_type: dialog_type.to_owned(),
            message: dlg.message.clone(),
            url: (!dlg.origin.is_empty()).then(|| dlg.origin.clone()),
            default_prompt: (!dlg.default_text.is_empty()).then(|| dlg.default_text.clone()),
            has_browser_handler,
            opened_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }

    /// Drains popup events recorded for `tab_id` (from both `EngineMsg::PopupOpen` and CDP
    /// `Target.targetCreated`).
    pub fn take_recent_popups(&self, tab_id: u64) -> Vec<crate::types::PopupEvent> {
        self.observers
            .lock()
            .ok()
            .and_then(|mut map| map.get_mut(&tab_id).map(CefTabObserverBuffer::take_recent_popups))
            .unwrap_or_default()
    }

    /// Drains dynamic file chooser events recorded for `tab_id` (`Page.fileChooserOpened`).
    pub fn take_recent_file_choosers(&self, tab_id: u64) -> Vec<crate::types::FileChooserEvent> {
        self.observers
            .lock()
            .ok()
            .and_then(|mut map| {
                map.get_mut(&tab_id)
                    .map(CefTabObserverBuffer::take_recent_file_choosers)
            })
            .unwrap_or_default()
    }

    /// Returns recent CDP/engine download lifecycle events recorded for `tab_id`.
    pub fn recent_download_events(&self, tab_id: u64) -> Vec<crate::types::CdpDownloadEvent> {
        self.observers
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&tab_id)
                    .map(CefTabObserverBuffer::recent_download_events)
            })
            .unwrap_or_default()
    }

    /// Consumes the most recent blocked permission/device-chooser reason for `tab_id`.
    pub fn take_permission_prompt_blocked(
        &self,
        tab_id: u64,
    ) -> Option<(String, browser_policy::BrowserPermissionPromptReason)> {
        let mut guard = self.inner.lock().ok()?;
        let tab = guard.tabs.iter_mut().find(|t| t.id == tab_id)?;
        tab.last_permission_prompt_blocked.take()
    }

    pub fn set_extensions_enabled(&self, enabled: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.extensions_enabled = enabled;
        }
    }

    pub fn extensions_enabled(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.extensions_enabled || !g.extension_paths.is_empty())
            .unwrap_or(false)
    }

    pub fn set_extension_paths(&self, paths: Vec<PathBuf>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.extension_paths = paths;
            if !guard.extension_paths.is_empty() {
                guard.extensions_enabled = true;
            }
        }
    }

    pub fn extension_paths(&self) -> Vec<PathBuf> {
        self.inner
            .lock()
            .map(|g| g.extension_paths.clone())
            .unwrap_or_default()
    }

    pub fn set_daily_driver(&self, enabled: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.daily_driver = enabled;
        }
    }

    pub fn daily_driver(&self) -> bool {
        self.inner.lock().map(|g| g.daily_driver).unwrap_or(false)
    }

    pub fn shared_frame_count(&self) -> u64 {
        self.inner.lock().map(|g| g.shared_frame_count).unwrap_or(0)
    }

    pub fn dmabuf_frame_count(&self) -> u64 {
        self.inner.lock().map(|g| g.dmabuf_frame_count).unwrap_or(0)
    }

    /// Total `CpuFrame` payloads Base64-decoded by the active connection's background worker.
    pub fn cpu_frame_decoded_count(&self) -> u64 {
        self.inner
            .lock()
            .ok()
            .and_then(|g| {
                g.conn
                    .as_ref()
                    .and_then(|c| c.frame_coalescer.as_ref())
                    .map(|fg| fg.0.decoded_frames())
            })
            .unwrap_or(0)
    }

    /// Total superseded `CpuFrame` payloads dropped BEFORE Base64 decode on the active connection.
    pub fn cpu_frame_coalesced_drop_count(&self) -> u64 {
        self.inner
            .lock()
            .ok()
            .and_then(|g| {
                g.conn
                    .as_ref()
                    .and_then(|c| c.frame_coalescer.as_ref())
                    .map(|fg| fg.0.coalesced_drops())
            })
            .unwrap_or(0)
    }

    /// Returns a point-in-time transport/coalescing/buffer-pool telemetry snapshot for `tab_id`.
    pub fn tab_frame_stats(&self, tab_id: u64) -> Option<FrameTransportStats> {
        self.tab_surface(tab_id).map(|s| s.transport_stats())
    }

    pub fn focused_tab_id(&self) -> Option<u64> {
        self.inner.lock().ok().and_then(|g| g.focused_tab)
    }

    pub fn inflight_network_count(&self, tab_id: u64) -> usize {
        self.observers
            .lock()
            .ok()
            .and_then(|mut map| map.get_mut(&tab_id).map(|buf| buf.inflight_network_count()))
            .unwrap_or(0)
    }

    pub fn last_network_activity_ms(&self, tab_id: u64) -> i64 {
        self.observers
            .lock()
            .ok()
            .and_then(|map| map.get(&tab_id).map(|buf| buf.last_network_activity_ms()))
            .unwrap_or(0)
    }

    pub fn state_generation(&self) -> u64 {
        self.state_generation.load(Ordering::Acquire)
    }

    /// Subscribes to monotonically increasing metadata state generations published on every state change.
    pub fn subscribe_state(&self) -> watch::Receiver<u64> {
        self.state_watch.subscribe()
    }

    fn bump_state_generation(&self) {
        let next = self
            .state_generation
            .fetch_add(1, Ordering::Release)
            .wrapping_add(1);
        let _ = self.state_watch.send(next);
    }

    fn rebuild_combined_waker(slots: &HashMap<u64, FrameWaker>) -> Option<FrameWaker> {
        if slots.is_empty() {
            return None;
        }
        if slots.len() == 1 {
            return slots.values().next().cloned();
        }
        let callbacks: Vec<FrameWaker> = slots.values().cloned().collect();
        Some(Arc::new(move || {
            for cb in &callbacks {
                cb();
            }
        }))
    }

    pub fn set_waker(&self, waker: FrameWaker) {
        self.register_waker(0, waker);
    }

    /// Registers a keyed frame/metadata waker without clobbering other active surfaces sharing
    /// this `CefEngineHost`.
    pub fn register_waker(&self, slot_id: u64, waker: FrameWaker) {
        let combined = if let Ok(mut guard) = self.inner.lock() {
            guard.waker_slots.insert(slot_id, waker);
            let combined = Self::rebuild_combined_waker(&guard.waker_slots);
            guard.waker = combined.clone();
            if let Some(ref w) = combined {
                for tab in &guard.tabs {
                    tab.surface.set_waker(w.clone());
                }
            }
            combined
        } else {
            None
        };
        if let Some(ref w) = combined {
            if let Ok(map) = self.surfaces.lock() {
                for surface in map.values() {
                    surface.set_waker(w.clone());
                }
            }
        }
    }

    /// Removes a previously registered keyed waker slot.
    pub fn unregister_waker(&self, slot_id: u64) {
        let combined = if let Ok(mut guard) = self.inner.lock() {
            guard.waker_slots.remove(&slot_id);
            let combined = Self::rebuild_combined_waker(&guard.waker_slots);
            guard.waker = combined.clone();
            if let Some(ref w) = combined {
                for tab in &guard.tabs {
                    tab.surface.set_waker(w.clone());
                }
            }
            combined
        } else {
            None
        };
        if let Some(ref w) = combined {
            if let Ok(map) = self.surfaces.lock() {
                for surface in map.values() {
                    surface.set_waker(w.clone());
                }
            }
        }
    }

    fn wake(&self) {
        self.bump_state_generation();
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

    pub fn engine_root(&self) -> PathBuf {
        self.inner
            .lock()
            .map(|g| g.engine_root.clone())
            .unwrap_or_default()
    }

    pub fn profile_dir(&self) -> PathBuf {
        self.inner
            .lock()
            .map(|g| g.profile_dir.clone())
            .unwrap_or_default()
    }

    /// Returns the runtime profile directory actively used by the connected CEF engine process
    /// (falling back to [`Self::profile_dir`] when disconnected or using the lasting profile).
    pub fn active_profile_dir(&self) -> PathBuf {
        self.inner
            .lock()
            .map(|g| g.effective_upload_profile_dir())
            .unwrap_or_default()
    }

    /// Returns true when the currently connected CEF engine opened a throwaway profile.
    pub fn is_temporary_profile(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.active_profile_temporary)
            .unwrap_or(false)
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
        let has_sock = std::env::var_os(ENV_ENGINE_SOCKET)
            .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
            .filter(|v| !v.is_empty())
            .is_some();
        if has_sock {
            return true;
        }
        self.inner
            .lock()
            .ok()
            .is_some_and(|g| g.resolve_installed().is_some())
    }

    pub fn set_locale(&self, locale: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.locale = locale.trim().to_owned();
        }
    }

    pub fn set_search_engine(&self, engine: SearchEngine) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.search_engine = engine;
        }
    }

    pub fn search_engine(&self) -> SearchEngine {
        self.inner
            .lock()
            .map(|g| g.search_engine)
            .unwrap_or_default()
    }

    pub fn set_share_sign_ins(&self, enabled: bool) {
        let outbox = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            guard.share_sign_ins = enabled;
            if guard.caps.cookies {
                guard.conn.as_ref().map(|c| c.outbox.clone())
            } else {
                None
            }
        };
        if let Some(tx) = outbox {
            let _ = tx.send(HostMsg::SetShareSignIns { enabled });
        }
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

    /// Updates the display-matched offscreen frame rate (clamped to `15..=240` Hz) for visible
    /// tabs on this engine host via `HostMsg::SetFrameRate`, deduplicating unchanged targets.
    pub fn set_frame_rate(&self, fps: u32) {
        let clamped = fps.clamp(MIN_FRAME_RATE_FPS, MAX_FRAME_RATE_FPS);
        let outbox = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.target_frame_rate_fps == Some(clamped) {
                return;
            }
            guard.target_frame_rate_fps = Some(clamped);
            guard.conn.as_ref().map(|c| c.outbox.clone())
        };
        if let Some(tx) = outbox {
            let _ = tx.send(HostMsg::SetFrameRate { fps: clamped });
        }
    }

    /// Returns the currently requested offscreen frame rate (defaults to `60` Hz).
    pub fn target_frame_rate(&self) -> u32 {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.target_frame_rate_fps)
            .unwrap_or(60)
    }

    pub fn drain_ui_events(&self) -> Vec<CefHostUiEvent> {
        self.inner
            .lock()
            .map(|mut g| g.ui_events.drain(..).collect())
            .unwrap_or_default()
    }

    /// Returns an up-to-date diagnostics & install snapshot for Settings > Browser.
    pub fn engine_diagnostics(&self) -> EngineDiagnosticsSnapshot {
        let (
            status,
            engine_root,
            data_dir,
            profile_dir,
            socket_path,
            recent_stderr,
            caps,
            tab_count,
            permission_count,
            search_engine,
        ) = match self.inner.lock() {
            Ok(g) => {
                let tail = g
                    .conn
                    .as_ref()
                    .and_then(|c| c.stderr_tail.as_ref())
                    .or(g.last_stderr_tail.as_ref())
                    .and_then(StderrTail::brief);
                let sock = g
                    .conn
                    .as_ref()
                    .map(|c| c.sock_path.clone())
                    .or_else(|| g.last_socket_path.clone());
                (
                    g.status.clone(),
                    g.engine_root.clone(),
                    g.data_dir.clone(),
                    g.profile_dir.clone(),
                    sock,
                    tail,
                    g.caps.clone(),
                    g.tabs.len(),
                    g.site_permissions.list().len(),
                    g.search_engine,
                )
            }
            Err(_) => {
                return EngineDiagnosticsSnapshot {
                    status: EngineStatus::Unsupported,
                    install_info: EngineInstallInfo {
                        expected_version: expected_engine_version(),
                        target_key: current_target_key().map(str::to_owned),
                        installed: false,
                        install_dir: None,
                        executable: None,
                        disk_bytes: 0,
                        is_env_override: false,
                    },
                    profile_dir: PathBuf::new(),
                    socket_path: None,
                    host_log_path: PathBuf::new(),
                    stderr_log_path: PathBuf::new(),
                    recent_stderr: None,
                    chromium_major: 0,
                    engine_pid: 0,
                    tab_count: 0,
                    history_count: 0,
                    permission_count: 0,
                    search_engine: SearchEngine::Google,
                    profile_temporary: false,
                    profile_fallback_reason: None,
                };
            }
        };
        let history_count = self
            .history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.count()))
            .unwrap_or(0);
        let mut install_info = inspect_engine_install(&engine_root);
        if !install_info.installed && engine_root != engine_root_dir(&data_dir) {
            install_info = inspect_engine_install(&engine_root_dir(&data_dir));
        }
        EngineDiagnosticsSnapshot {
            status,
            install_info,
            host_log_path: engine_log::host_log_path(&profile_dir),
            stderr_log_path: engine_log::stderr_log_path(&profile_dir),
            profile_dir,
            socket_path,
            recent_stderr,
            chromium_major: caps.chromium_major,
            engine_pid: caps.pid,
            tab_count,
            history_count,
            permission_count,
            search_engine,
            profile_temporary: caps.profile_temporary,
            profile_fallback_reason: caps.profile_fallback_reason,
        }
    }

    /// Re-checks installed engine on disk without blocking UI.
    pub fn refresh_installed_status(&self) -> EngineStatus {
        let has_sock = std::env::var_os(ENV_ENGINE_SOCKET)
            .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
            .filter(|v| !v.is_empty())
            .is_some();
        if let Ok(mut guard) = self.inner.lock() {
            let next = if current_target_key().is_none() && !has_sock {
                EngineStatus::Unsupported
            } else if guard.resolve_installed().is_some() || has_sock {
                EngineStatus::Installed
            } else {
                EngineStatus::NotInstalled
            };
            if !guard.download_in_flight
                && guard.conn.is_none()
                && !matches!(guard.status, EngineStatus::Connecting)
            {
                guard.status = next.clone();
            }
            return guard.status.clone();
        }
        EngineStatus::Unsupported
    }

    /// Quietly downloads and warms the CEF 156 engine in the background if not yet installed
    /// (OpenCode `fetch_in_background` pattern). Never blocks UI or disrupts active connections.
    pub fn prefetch_in_background(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        if let Ok(mut rt) = self.tokio_handle.lock() {
            *rt = Some(handle.clone());
        }
        let engine_root = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.prefetch_started || guard.download_in_flight || guard.conn.is_some() {
                return;
            }
            if current_target_key().is_none() {
                return;
            }
            if guard.resolve_installed().is_some() {
                guard.prefetch_started = true;
                return;
            }
            guard.prefetch_started = true;
            guard.download_in_flight = true;
            guard.engine_root.clone()
        };

        let host = Arc::clone(self);
        let source_url = resolve_engine_source_url();
        handle.spawn(async move {
            let host_for_cb = Arc::clone(&host);
            let res = download_and_install_engine_in_root(&engine_root, &source_url, move |st| {
                if let Ok(mut g) = host_for_cb.inner.lock() {
                    // Only project background progress if a tab is waiting or status was NotInstalled.
                    if !g.tabs.is_empty()
                        || matches!(
                            g.status,
                            EngineStatus::Downloading { .. } | EngineStatus::Verifying
                        )
                    {
                        g.status = st;
                    }
                }
                host_for_cb.wake();
            })
            .await;

            match res {
                Ok(installed) => {
                    let should_connect = {
                        let Ok(mut g) = host.inner.lock() else {
                            return;
                        };
                        g.download_in_flight = false;
                        if g.conn.is_none() {
                            g.status = EngineStatus::Installed;
                        }
                        !g.tabs.is_empty() && g.conn.is_none()
                    };
                    host.wake();
                    if should_connect {
                        host.connect_async();
                    } else {
                        // Warm dynamic libraries once off the UI thread (`--print-cef-dir`),
                        // paying macOS Gatekeeper / Defender first-load cost ahead of first tab.
                        let bin = installed.executable;
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = Command::new(&bin)
                                .arg("--print-cef-dir")
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        })
                        .await;
                    }
                }
                Err(_) => {
                    if let Ok(mut g) = host.inner.lock() {
                        g.download_in_flight = false;
                        if matches!(
                            g.status,
                            EngineStatus::Downloading { .. } | EngineStatus::Verifying
                        ) {
                            g.status = EngineStatus::NotInstalled;
                        }
                    }
                    host.wake();
                }
            }
        });
    }

    /// Starts downloading & installing the CEF 156 engine asynchronously, updating `EngineStatus`
    /// and connecting on a background thread upon completion (NEVER blocks the UI thread).
    pub fn start_install(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        let engine_root = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.download_in_flight {
                return;
            }
            if matches!(guard.status, EngineStatus::Ready | EngineStatus::Connecting) {
                return;
            }
            guard.requeue_tabs();
            if guard.resolve_installed().is_some()
                || std::env::var_os(ENV_ENGINE_SOCKET)
                    .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
                    .filter(|v| !v.is_empty())
                    .is_some()
            {
                guard.status = EngineStatus::Installed;
                drop(guard);
                self.connect_async();
                return;
            }
            guard.download_in_flight = true;
            guard.status = EngineStatus::Downloading {
                downloaded_bytes: 0,
                total_bytes: None,
            };
            guard.engine_root.clone()
        };
        self.wake();

        let host = Arc::clone(self);
        let source_url = resolve_engine_source_url();
        handle.spawn(async move {
            let host_for_cb = Arc::clone(&host);
            let res = download_and_install_engine_in_root(&engine_root, &source_url, move |st| {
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
                        g.requeue_tabs();
                    }
                    host.wake();
                    host.connect_async();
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

    /// Cleanly stops any running engine, discards the installed version directory (including any
    /// legacy non-`ditto` install), and triggers a fresh download & connect.
    pub fn reinstall_engine(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        self.stop_active_connection_only();
        let (engine_root, legacy_root) = match self.inner.lock() {
            Ok(mut g) => {
                g.download_in_flight = false;
                g.requeue_tabs();
                (g.engine_root.clone(), engine_root_dir(&g.data_dir))
            }
            Err(_) => return,
        };
        let ver = expected_engine_version();
        discard_engine_version(&engine_root, &ver);
        if legacy_root != engine_root {
            discard_engine_version(&legacy_root, &ver);
        }
        if let Ok(mut g) = self.inner.lock() {
            g.status = EngineStatus::NotInstalled;
        }
        self.wake();
        self.start_install(handle);
    }

    /// Cleanly stops the running engine and removes installed engine binaries to reclaim disk space.
    /// Preserves user cookies, history, zoom, and site permissions.
    pub fn uninstall_engine(&self) -> Result<(), String> {
        self.stop_active_connection_only();
        let (engine_root, legacy_root) = match self.inner.lock() {
            Ok(mut g) => {
                g.download_in_flight = false;
                g.status = EngineStatus::NotInstalled;
                g.requeue_tabs();
                (g.engine_root.clone(), engine_root_dir(&g.data_dir))
            }
            Err(_) => return Err("engine mutex poisoned".to_owned()),
        };
        let mut res = uninstall_all_engines(&engine_root);
        if legacy_root != engine_root {
            if let Err(e) = uninstall_all_engines(&legacy_root) {
                if res.is_ok() {
                    res = Err(e);
                }
            }
        }
        self.wake();
        res
    }

    /// Gracefully restarts the browser engine process and reopens all current tabs.
    pub fn restart_engine(self: &Arc<Self>) {
        self.stop_active_connection_only();
        if let Ok(mut g) = self.inner.lock() {
            g.requeue_tabs();
            if g.resolve_installed().is_some() {
                g.status = EngineStatus::Installed;
            }
        }
        self.wake();
        self.connect_async();
    }

    fn stop_active_connection_only(&self) {
        let conn = self.inner.lock().ok().and_then(|mut g| {
            g.connect_generation = g.connect_generation.wrapping_add(1);
            for tab in &mut g.tabs {
                tab.has_engine_tab = false;
                tab.loading = false;
                tab.loading_since = None;
                tab.prompts.reset_for_engine();
                tab.agent_dialog = None;
            }
            g.conn.take()
        });
        if let Some(handle) = conn {
            let _ = handle.outbox.send(HostMsg::Shutdown);
            if let Some(pid) = handle.child_pid {
                wait_child_exit_or_kill(
                    pid,
                    handle.child_exited.as_ref(),
                    Duration::from_secs(3),
                );
            }
            let _ = std::fs::remove_file(&handle.sock_path);
        }
    }

    /// Non-blocking connection launcher: spawns `fabushi-browser-connect` off the UI thread.
    pub fn connect_async(self: &Arc<Self>) {
        let host = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("fabushi-browser-connect".into())
            .spawn(move || {
                let _ = host.ensure_connected();
            });
        if let Err(e) = spawned {
            self.set_failed_with_detail(
                Fault::Launch(format!("spawn connect thread: {e}")),
                None,
            );
        }
    }

    /// Connects directly to an existing CEF sidecar Unix/IPC socket without spawning a child
    /// process. Primarily useful for out-of-process harnesses and integration tests.
    pub fn connect_to_existing_socket(
        self: &Arc<Self>,
        sock_path: &Path,
    ) -> Result<(), Fault> {
        let (generation, profile_dir, dark_mode) = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| Fault::Launch("engine mutex poisoned".into()))?;
            guard.connect_generation = guard.connect_generation.wrapping_add(1);
            guard.active_profile_dir = None;
            guard.active_profile_temporary = false;
            guard.status = EngineStatus::Connecting;
            (
                guard.connect_generation,
                guard.profile_dir.clone(),
                guard.dark_mode,
            )
        };
        self.attach_socket(
            generation,
            sock_path.to_path_buf(),
            None,
            None,
            None,
            &profile_dir,
            dark_mode,
        )
    }

    pub fn ensure_connected(self: &Arc<Self>) -> Result<(), Fault> {
        self.cancel_idle_shutdown();
        let (
            generation,
            data_dir,
            engine_root,
            profile_dir,
            socket_tag,
            dark_mode,
            locale,
            installed_opt,
        ) = {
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
            if matches!(guard.status, EngineStatus::Connecting) {
                return Ok(());
            }
            self.shutting_down.store(false, Ordering::Release);
            guard.connect_generation = guard.connect_generation.wrapping_add(1);
            let generation = guard.connect_generation;
            guard.active_profile_dir = None;
            guard.active_profile_temporary = false;
            guard.status = EngineStatus::Connecting;
            guard.requeue_tabs();
            let installed = guard.resolve_installed();
            (
                generation,
                guard.data_dir.clone(),
                guard.engine_root.clone(),
                guard.profile_dir.clone(),
                guard.socket_tag.clone(),
                guard.dark_mode,
                guard.locale.clone(),
                installed,
            )
        };
        self.wake();

        if socket_tag.is_none() {
            if let Some(ext_sock) = std::env::var_os(ENV_ENGINE_SOCKET)
                .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
                .filter(|v| !v.is_empty())
            {
                let sock_path = PathBuf::from(ext_sock);
                engine_log::log(
                    Some(&profile_dir),
                    &format!("gen={generation} attach-env-socket sock={}", sock_path.display()),
                );
                return self.attach_socket(
                    generation,
                    sock_path,
                    None,
                    None,
                    None,
                    &profile_dir,
                    dark_mode,
                );
            }
        }

        let Some(installed) = installed_opt else {
            if let Ok(mut g) = self.inner.lock() {
                if g.connect_generation == generation {
                    g.status = EngineStatus::NotInstalled;
                }
            }
            self.wake();
            return Err(Fault::NotPublished);
        };

        let _ = std::fs::create_dir_all(&profile_dir);
        wait_profile_unlocked(&profile_dir, Duration::from_secs(5));
        if !self.is_current_generation(generation) {
            return Ok(());
        }

        // Compute an OS sun_path-safe socket path (`<= 103` bytes on macOS, `<= 107` on Linux/Windows).
        let sock_name = match socket_tag.as_deref() {
            Some(tag) => format!("browser-engine-{}-p{tag}.sock", std::process::id()),
            None => format!("browser-engine-{}.sock", std::process::id()),
        };
        let preferred_sock = data_dir.join("run").join(sock_name);
        let unique_seed = format!("{}|{}|{generation}", profile_dir.display(), std::process::id());
        let base_sock = match fit_socket_path(preferred_sock, &unique_seed) {
            Ok(p) => p,
            Err(fault) => {
                engine_log::log(
                    Some(&profile_dir),
                    &format!("gen={generation} socket-path-failed fault={fault:?}"),
                );
                self.set_failed_for_gen(generation, fault.clone(), None);
                return Err(fault);
            }
        };
        let sock_path = prepare_spawn_socket(&base_sock);
        if let Ok(mut g) = self.inner.lock() {
            if g.connect_generation == generation {
                g.last_socket_path = Some(sock_path.clone());
            }
        }

        #[cfg(windows)]
        if let Some(bundle_dir) = installed.executable.parent() {
            if let Err(e) = crate::engine::installer::grant_windows_sandbox_rx(bundle_dir) {
                let fault = Fault::Launch(format!("sandbox permissions: {e}"));
                engine_log::log(
                    Some(&profile_dir),
                    &format!("gen={generation} sandbox-acl-failed err={e}"),
                );
                self.set_failed_for_gen(generation, fault.clone(), None);
                return Err(fault);
            }
        }

        engine_log::log(
            Some(&profile_dir),
            &format!(
                "gen={generation} spawn bin={} sock={} (len={}) lang={}",
                installed.executable.display(),
                sock_path.display(),
                sock_path.as_os_str().len(),
                chromium_locale(&locale),
            ),
        );

        let extension_paths = self
            .inner
            .lock()
            .map(|g| g.extension_paths.clone())
            .unwrap_or_default();
        let mut child = match spawn_engine_process(
            &installed,
            &sock_path,
            &profile_dir,
            &locale,
            &extension_paths,
        ) {
            Ok(child) => child,
            Err(e) => {
                let fault = classify_spawn_error(&installed, &e);
                engine_log::log(
                    Some(&profile_dir),
                    &format!("gen={generation} spawn-err fault={fault:?} os_err={e}"),
                );
                if matches!(fault, Fault::Damaged(_)) && !installed.is_env_override {
                    discard_engine_version(&engine_root, &installed.version);
                    let legacy = engine_root_dir(&data_dir);
                    if legacy != engine_root {
                        discard_engine_version(&legacy, &installed.version);
                    }
                }
                self.set_failed_for_gen(generation, fault.clone(), Some(e.to_string()));
                return Err(fault);
            }
        };

        let stderr_tail = child
            .stderr
            .take()
            .map(|stderr| engine_log::capture_stderr(stderr, profile_dir.clone()));
        if let Ok(mut g) = self.inner.lock() {
            if g.connect_generation == generation {
                g.last_stderr_tail = stderr_tail.clone();
            }
        }

        self.attach_socket(
            generation,
            sock_path,
            Some(child),
            stderr_tail,
            Some((installed, engine_root, data_dir)),
            &profile_dir,
            dark_mode,
        )
    }

    fn is_current_generation(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|g| g.connect_generation == generation)
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_socket(
        self: &Arc<Self>,
        generation: u64,
        sock_path: PathBuf,
        mut child: Option<Child>,
        stderr_tail: Option<StderrTail>,
        installed_ctx: Option<(InstalledEngine, PathBuf, PathBuf)>,
        profile_dir: &Path,
        dark_mode: bool,
    ) -> Result<(), Fault> {
        let started = Instant::now();
        // Wait for "listening\n" on child stdout if we spawned it.
        if let Some(ref mut proc_child) = child {
            let pid = proc_child.id();
            if let Some(stdout) = proc_child.stdout.take() {
                let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
                if let Err(e) = thread::Builder::new()
                    .name("fabushi-browser-handshake".into())
                    .spawn(move || {
                        let mut reader = BufReader::new(stdout);
                        let mut buf = Vec::with_capacity(256);
                        loop {
                            match read_line_bounded(&mut reader, &mut buf, MAX_HANDSHAKE_LINE_BYTES)
                            {
                                Ok(None) => {
                                    let _ = ready_tx
                                        .send(Err("browser engine exited before listening".into()));
                                    break;
                                }
                                Ok(Some(line)) => {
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
                {
                    let _ = proc_child.kill();
                    let _ = proc_child.wait();
                    let _ = std::fs::remove_file(&sock_path);
                    let fault = Fault::Launch(e.to_string());
                    self.set_failed_for_gen(generation, fault.clone(), None);
                    return Err(fault);
                }

                match ready_rx.recv_timeout(LISTEN_TIMEOUT) {
                    Ok(Ok(())) => {
                        engine_log::log(
                            Some(profile_dir),
                            &format!(
                                "gen={generation} pid={pid} listening after {}ms",
                                started.elapsed().as_millis()
                            ),
                        );
                    }
                    Ok(Err(_)) => {
                        let fault = classify_early_exit(proc_child);
                        // Give stderr drain thread a short beat to flush final panic/dyld lines.
                        thread::sleep(Duration::from_millis(40));
                        let tail = stderr_tail.as_ref().and_then(StderrTail::brief);
                        engine_log::log(
                            Some(profile_dir),
                            &format!(
                                "gen={generation} pid={pid} exited-before-listen after {}ms fault={fault:?}{}",
                                started.elapsed().as_millis(),
                                tail.as_deref()
                                    .map(|t| format!(" stderr={t}"))
                                    .unwrap_or_default(),
                            ),
                        );
                        let _ = std::fs::remove_file(&sock_path);
                        if should_discard_on_early_exit(&fault, tail.as_deref()) {
                            if let Some((ref inst, ref root, ref ddir)) = installed_ctx {
                                if !inst.is_env_override {
                                    discard_engine_version(root, &inst.version);
                                    let legacy = engine_root_dir(ddir);
                                    if legacy != *root {
                                        discard_engine_version(&legacy, &inst.version);
                                    }
                                }
                            }
                        }
                        self.set_failed_for_gen(generation, fault.clone(), tail);
                        return Err(fault);
                    }
                    Err(_) => {
                        let tail = stderr_tail.as_ref().and_then(StderrTail::brief);
                        engine_log::log(
                            Some(profile_dir),
                            &format!(
                                "gen={generation} pid={pid} listen-timeout ({}s){}",
                                LISTEN_TIMEOUT.as_secs(),
                                tail.as_deref()
                                    .map(|t| format!(" stderr={t}"))
                                    .unwrap_or_default(),
                            ),
                        );
                        let _ = proc_child.kill();
                        let _ = proc_child.wait();
                        let _ = std::fs::remove_file(&sock_path);
                        self.set_failed_for_gen(generation, Fault::Hung, tail);
                        return Err(Fault::Hung);
                    }
                }
            }
        }

        if !self.is_current_generation(generation) {
            if let Some(ref mut c) = child {
                let _ = c.kill();
            }
            return Ok(());
        }

        let stream = connect_unix_socket_with_retry(&sock_path, Duration::from_secs(5))
            .map_err(|e| {
                let tail = stderr_tail.as_ref().and_then(StderrTail::brief);
                engine_log::log(
                    Some(profile_dir),
                    &format!("gen={generation} socket-connect-failed sock={} err={e}", sock_path.display()),
                );
                if let Some(ref mut c) = child {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                let _ = std::fs::remove_file(&sock_path);
                let fault = Fault::Launch(e);
                self.set_failed_for_gen(generation, fault.clone(), tail);
                fault
            })?;

        let reader_stream = match stream.try_clone() {
            Ok(cloned) => cloned,
            Err(e) => {
                if let Some(ref mut c) = child {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                let _ = std::fs::remove_file(&sock_path);
                let fault = Fault::Launch(e.to_string());
                self.set_failed_for_gen(generation, fault.clone(), None);
                return Err(fault);
            }
        };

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

        let (
            host_passkeys,
            host_file_dialogs,
            extensions_enabled,
            daily_driver,
            target_frame_rate_fps,
            initial_priority_tab,
        ) = self
            .inner
            .lock()
            .map(|mut g| {
                g.dmabuf_pools.clear();
                g.dmabuf_fallback_sent = false;
                (
                    g.host_passkeys,
                    g.host_file_dialogs,
                    g.extensions_enabled || !g.extension_paths.is_empty(),
                    g.daily_driver,
                    g.target_frame_rate_fps,
                    g.focused_tab.or(g.user_visible_tab),
                )
            })
            .unwrap_or((false, false, false, false, None, None));

        // Queue Hello + color scheme (+ explicit frame rate if configured) immediately.
        let _ = outbox_tx.send(HostMsg::Hello {
            mach_service,
            pid: std::process::id(),
            prompts: true,
            extensions: extensions_enabled,
            download_save: true,
            tab_lifecycle: true,
            host_passkeys,
            daily_driver,
            host_file_dialogs,
        });
        let _ = outbox_tx.send(HostMsg::SetColorScheme { dark: dark_mode });
        if let Some(fps) = target_frame_rate_fps {
            let _ = outbox_tx.send(HostMsg::SetFrameRate { fps });
        }

        // Dedicated background CpuFrame Base64 decoder backed by a per-tab 1-slot overwrite
        // mailbox + reusable raw-line & pixel buffer pools so multi-MB frames never stall the
        // NDJSON IPC reader or saturate CPU decoding superseded frames.
        let frame_coalescer = CpuFrameCoalescer::new(Arc::clone(&self.surfaces));
        frame_coalescer.set_priority_tab(initial_priority_tab);
        let coalescer_for_worker = Arc::clone(&frame_coalescer);
        let frame_decode_thread = thread::Builder::new()
            .name("fabushi-browser-frame-decode".into())
            .spawn(move || coalescer_for_worker.run_worker_loop())
            .ok();

        // Writer thread: propagate write failures to `handle_disconnect` so in-flight RPCs fail
        // immediately instead of hanging until their 30s timeout expires.
        let host_for_writer = Arc::clone(self);
        let writer_thread = thread::Builder::new()
            .name("fabushi-browser-writer".into())
            .spawn(move || {
                let mut stream = stream;
                let mut write_failed = false;
                while let Ok(msg) = outbox_rx.recv() {
                    if let Ok(mut line) = serde_json::to_string(&msg) {
                        line.push('\n');
                        if let Err(err) = stream.write_all(line.as_bytes()) {
                            tracing::warn!(
                                generation,
                                phase = "engine_ipc_writer",
                                error = %err,
                                "browser engine IPC writer failed; tearing down connection"
                            );
                            write_failed = true;
                            break;
                        }
                        let _ = stream.flush();
                    }
                    if matches!(msg, HostMsg::Shutdown) {
                        break;
                    }
                }
                if write_failed {
                    host_for_writer.handle_disconnect(generation, None);
                }
            })
            .ok();

        // Reader thread (byte-bounded zero-copy NDJSON streaming + pre-decode CpuFrame coalescing)
        let host_for_reader = Arc::clone(self);
        let coalescer_for_reader = Arc::clone(&frame_coalescer);
        let reader_thread = thread::Builder::new()
            .name("fabushi-browser-reader".into())
            .spawn(move || {
                let mut reader = BufReader::with_capacity(READER_BUF_CAPACITY, reader_stream);
                let mut buf = coalescer_for_reader.acquire_raw_line_buf();
                loop {
                    match read_line_bytes_bounded(&mut reader, &mut buf, MAX_ENGINE_WIRE_LINE_BYTES)
                    {
                        Ok(false) => break,
                        Ok(true) => {
                            let trimmed = trim_ascii_bytes(&buf);
                            if trimmed.is_empty() {
                                continue;
                            }
                            // Fast path: move standard `cpu_frame` raw NDJSON straight into the
                            // per-tab 1-slot overwrite mailbox BEFORE JSON parsing & Base64 decode!
                            if let Some(tab_id) = fast_peek_cpu_frame_tab_id(trimmed) {
                                buf = coalescer_for_reader.submit_raw_ndjson(tab_id, buf);
                                continue;
                            }
                            match serde_json::from_slice::<EngineMsg>(trimmed) {
                                Ok(msg) => host_for_reader.handle_engine_msg(msg),
                                Err(err) => {
                                    tracing::debug!(%err, "ignored unknown engine wire line");
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(%err, "browser engine IPC reader terminating");
                            break;
                        }
                    }
                }
                coalescer_for_reader.close();
                host_for_reader.handle_disconnect(generation, None);
            })
            .ok();

        let child_pid = child.as_ref().map(Child::id);
        let child_exited = child
            .as_ref()
            .map(|_| Arc::new((Mutex::new(false), Condvar::new())));

        // Process watcher thread: reaps child cleanly and records exit code/signal + stderr tail on crash.
        if let Some(mut watched_child) = child {
            let host_for_watch = Arc::clone(self);
            let watch_profile = profile_dir.to_path_buf();
            let watch_sock = sock_path.clone();
            let watch_tail = stderr_tail.clone();
            let watch_exited = child_exited.clone();
            let _ = thread::Builder::new()
                .name("fabushi-browser-watch".into())
                .spawn(move || {
                    let ended = wait_child_ended(&mut watched_child);
                    if let Some(ref pair) = watch_exited {
                        let (lock, cvar) = &**pair;
                        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
                        *done = true;
                        cvar.notify_all();
                    }
                    let tail = watch_tail.as_ref().and_then(StderrTail::brief);
                    engine_log::log(
                        Some(&watch_profile),
                        &format!(
                            "gen={generation} pid={} process-exited ended={ended:?}{}",
                            watched_child.id(),
                            tail.as_deref()
                                .map(|t| format!(" stderr={t}"))
                                .unwrap_or_default(),
                        ),
                    );
                    let _ = std::fs::remove_file(&watch_sock);
                    host_for_watch.handle_disconnect(generation, ended);
                });
        }

        {
            let Ok(mut guard) = self.inner.lock() else {
                frame_coalescer.close();
                return Err(Fault::Launch("engine mutex poisoned".into()));
            };
            if guard.connect_generation != generation {
                let _ = outbox_tx.send(HostMsg::Shutdown);
                frame_coalescer.close();
                return Ok(());
            }
            guard.conn = Some(ConnectionHandle {
                _generation: generation,
                outbox: outbox_tx,
                child_pid,
                child_exited,
                sock_path,
                stderr_tail,
                _writer_thread: writer_thread,
                _reader_thread: reader_thread,
                frame_coalescer: Some(FrameCoalescerGuard(frame_coalescer)),
                _frame_decode_thread: frame_decode_thread,
                #[cfg(target_os = "macos")]
                _mach_receiver: mach_receiver,
            });
        }
        self.flush_pending_opens();
        self.wake();
        Ok(())
    }

    fn set_failed_with_detail(&self, fault: Fault, detail: Option<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.status = EngineStatus::Failed(EngineFailure::with_detail(fault, detail));
        }
        self.wake();
    }

    fn set_failed_for_gen(&self, generation: u64, fault: Fault, detail: Option<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.connect_generation == generation {
                guard.status = EngineStatus::Failed(EngineFailure::with_detail(fault, detail));
            }
        }
        self.wake();
    }

    fn handle_disconnect(&self, generation: u64, ended: Option<Ended>) {
        if self.shutting_down.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            if guard.connect_generation != generation {
                return;
            }
            let stderr_brief = guard
                .conn
                .as_ref()
                .and_then(|c| c.stderr_tail.as_ref())
                .or(guard.last_stderr_tail.as_ref())
                .and_then(StderrTail::brief);
            let had_conn = guard.conn.take().is_some();
            if had_conn {
                guard.active_profile_dir = None;
                guard.active_profile_temporary = false;
                let pending = std::mem::take(&mut guard.pending_requests);
                let pending_count = pending.len();
                let tabs_count = guard.tabs.len();
                tracing::warn!(
                    generation,
                    phase = "engine_disconnect",
                    pending_count,
                    tabs_count,
                    ended = ?ended,
                    stderr_brief = ?stderr_brief,
                    "CEF browser engine disconnected; failing pending RPC requests"
                );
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
                        PendingRequest::Ping(tx) => {
                            let _ = tx.send(Err("browser engine disconnected".into()));
                        }
                    }
                }
                for tab in &mut guard.tabs {
                    tab.loading = false;
                    tab.loading_since = None;
                    tab.has_engine_tab = false;
                    tab.prompts.reset_for_engine();
                    tab.agent_dialog = None;
                }
            }
            if guard.tabs.is_empty() {
                if had_conn {
                    guard.status = if guard.resolve_installed().is_some() {
                        EngineStatus::Installed
                    } else {
                        EngineStatus::NotInstalled
                    };
                }
            } else {
                let fault = match ended {
                    Some(Ended::Code(c)) if is_oom_exit_code(c) => Fault::OutOfMemory,
                    Some(end) => Fault::Exited(Some(end)),
                    None => Fault::Stopped,
                };
                // Refine an already-reported generic `Stopped` when the watcher later reports the exact exit code/signal.
                let should_update = had_conn
                    || matches!(
                        guard.status,
                        EngineStatus::Failed(ref f) if matches!(f.fault, Fault::Stopped)
                    );
                if should_update {
                    guard.status =
                        EngineStatus::Failed(EngineFailure::with_detail(fault, stderr_brief));
                }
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
            if guard.conn.is_none() || guard.pending_opens.is_empty() {
                return;
            }
            let focused = guard
                .focused_tab
                .or_else(|| guard.tabs.last().map(|t| t.id));
            guard.focused_tab = focused;
            let opens = std::mem::take(&mut guard.pending_opens);
            let mut msgs = Vec::with_capacity(opens.len().saturating_mul(2) + 4);
            let mut opened_agent_tabs: Vec<u64> = Vec::new();
            let ui_vp = guard.ui_viewport;
            let ui_visible = guard.ui_visible;
            for (tab_id, url) in opens {
                let wire_ctx = guard.tab_wire_contexts.get(&tab_id).cloned();
                if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                    if tab.device.is_none() {
                        if let Some(((uw, uh), usc)) = ui_vp {
                            tab.viewport_pt = (uw, uh);
                            tab.scale = usc;
                            tab.responsive_zoom = compute_responsive_narrow_zoom(uw);
                        }
                    }
                    tab.has_engine_tab = true;
                    tab.sent_viewport_pt = Some((tab.viewport_pt.0, tab.viewport_pt.1, tab.scale));
                    let is_agent = tab.prompts.agent_driven;
                    let eff_zoom = tab.effective_zoom();
                    let open_ctx = wire_ctx.unwrap_or_else(|| tab.context.clone());
                    msgs.push(HostMsg::OpenTab {
                        tab_id,
                        url,
                        width_pt: tab.viewport_pt.0,
                        height_pt: tab.viewport_pt.1,
                        scale: tab.scale,
                        focused: ui_visible && focused == Some(tab_id),
                        file_roots: Vec::new(),
                        context: open_ctx,
                        preview: None,
                        agent_driven: is_agent,
                        isolated: tab.isolated || tab.context.is_isolated(),
                        allow_extension_pages: tab.allow_extension_pages,
                        is_popup: false,
                        ext_open_request_id: None,
                        fingerprint: tab.fingerprint.clone(),
                    });
                    if is_agent {
                        opened_agent_tabs.push(tab_id);
                        msgs.push(HostMsg::SetAgentDriven {
                            tab_id,
                            agent_driven: true,
                        });
                    }
                    if (eff_zoom - 1.0).abs() > 0.005 {
                        tab.applied_zoom = eff_zoom;
                        msgs.push(HostMsg::SetZoom {
                            tab_id,
                            factor: eff_zoom,
                        });
                    }
                }
            }
            for tid in opened_agent_tabs {
                guard.unthrottled_tabs.insert(tid);
            }
            let active_unthrottled: Vec<u64> = guard
                .unthrottled_tabs
                .iter()
                .copied()
                .filter(|tid| guard.tabs.iter().any(|t| t.id == *tid && t.has_engine_tab))
                .collect();
            for tid in active_unthrottled {
                msgs.push(HostMsg::SetTabUnthrottled {
                    tab_id: tid,
                    active: true,
                });
            }
            let visible_ids = guard.compute_visible_tab_ids();
            msgs.push(HostMsg::SetVisibleTabs {
                tab_ids: visible_ids,
            });
            if guard.ui_visible {
                if let Some(fid) = focused {
                    if guard.tabs.iter().any(|t| t.id == fid && t.has_engine_tab) {
                        msgs.push(HostMsg::FocusTab { tab_id: fid });
                    }
                }
            }
            msgs
        };
        for msg in messages {
            self.send(msg);
        }
    }

    pub(crate) fn handle_engine_msg(&self, msg: EngineMsg) {
        // Route CPU video frames completely outside `self.inner` lock through the per-tab
        // pre-decode coalescer (when connected) or directly into `TabSurfaceFrame`'s recycled
        // buffer pool so 10-25 MB base64 payloads never block UI reads, tab ops, or CDP dispatch.
        if let EngineMsg::CpuFrame {
            tab_id,
            frame_id,
            width,
            height,
            bgra_b64,
        } = msg
        {
            let active_coalescer = self.inner.lock().ok().and_then(|g| {
                g.conn
                    .as_ref()
                    .and_then(|c| c.frame_coalescer.as_ref())
                    .map(|fg| Arc::clone(&fg.0))
            });
            if let Some(coalescer) = active_coalescer {
                coalescer.submit_parsed(tab_id, frame_id, width, height, bgra_b64);
            } else {
                let _ = decode_cpu_frame_into_surface(
                    &self.surfaces,
                    tab_id,
                    frame_id,
                    width,
                    height,
                    bgra_b64.as_bytes(),
                );
            }
            // Surface push already fires its own waker; return early without bumping state_generation.
            return;
        }

        // Decode clipboard image payloads outside `self.inner` lock so multi-MB PNGs never stall
        // concurrent tab/CDP calls.
        if let EngineMsg::CopiedImage { tab_id, png_b64 } = msg {
            if png_b64.len() <= MAX_COPIED_IMAGE_B64_BYTES {
                if let Ok(png_bytes) = base64::engine::general_purpose::STANDARD.decode(&png_b64) {
                    if let Ok(mut guard) = self.inner.lock() {
                        guard.push_ui_event(CefHostUiEvent::CopiedImage { tab_id, png_bytes });
                    }
                    self.wake();
                }
            } else {
                tracing::warn!(
                    tab_id,
                    b64_bytes = png_b64.len(),
                    "dropping oversized CopiedImage payload"
                );
            }
            return;
        }

        let mut followups: Vec<HostMsg> = Vec::new();
        let mut history_records: Vec<(String, String, Option<String>)> = Vec::new();
        let mut should_wake = true;
        let mut schedule_idle_shutdown = false;
        let mut cancel_idle_shutdown = false;
        let mut should_heal_cookies = false;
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
                    extensions,
                    cookies,
                    agent_files,
                    menu_extras,
                    tab_lifecycle,
                    tab_hibernation,
                    host_clipboard,
                    x11_clipboard,
                    fingerprint_profiles,
                    host_file_dialogs,
                    profile_dir,
                    temporary_profile,
                    profile_fallback_reason,
                    ..
                } => {
                    should_heal_cookies = cookies;
                    guard.status = EngineStatus::Ready;
                    guard.consecutive_cdp_timeouts = 0;
                    let is_spawned_child = guard
                        .conn
                        .as_ref()
                        .is_some_and(|c| c.child_pid.is_some());
                    let (active_dir, is_temp) = resolve_engine_active_profile_dir(
                        &guard.profile_dir,
                        profile_dir.as_deref(),
                        temporary_profile,
                        pid,
                        is_spawned_child,
                    );
                    if is_temp || active_dir != guard.profile_dir {
                        tracing::warn!(
                            engine_pid = pid,
                            configured_profile = %guard.profile_dir.display(),
                            active_profile = %active_dir.display(),
                            temporary_profile = is_temp,
                            reason = ?profile_fallback_reason,
                            "CEF engine opened a non-default/throwaway profile directory; routing upload staging to active profile and preserving logins via cloud/local hydration"
                        );
                        let reason_note = profile_fallback_reason
                            .as_deref()
                            .unwrap_or("profile_lock_or_key_fallback");
                        engine_log::log(
                            Some(&guard.profile_dir),
                            &format!(
                                "ready pid={pid} active-profile={} temporary={is_temp} reason={reason_note} (configured={})",
                                active_dir.display(),
                                guard.profile_dir.display(),
                            ),
                        );
                    }
                    guard.active_profile_dir = Some(active_dir);
                    guard.active_profile_temporary = is_temp;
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
                        extensions,
                        cookies,
                        agent_files,
                        menu_extras,
                        tab_lifecycle,
                        tab_hibernation,
                        host_clipboard,
                        x11_clipboard,
                        fingerprint_profiles,
                        host_file_dialogs,
                        profile_temporary: is_temp,
                        profile_fallback_reason,
                    };
                    if permission_sync {
                        let entries: Vec<SitePermissionEntry> = guard
                            .site_permissions
                            .list()
                            .iter()
                            .map(|d| SitePermissionEntry {
                                origin: d.origin.clone(),
                                kind: d.permission,
                                allow: d.setting == SiteSetting::Allow,
                            })
                            .collect();
                        followups.push(HostMsg::SyncSitePermissions { entries });
                    }
                    if cookies {
                        followups.push(HostMsg::SetShareSignIns {
                            enabled: guard.share_sign_ins,
                        });
                        if !guard.staged_synced_cookies.is_empty() {
                            let staged = std::mem::take(&mut guard.staged_synced_cookies);
                            let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
                            let partition = guard.cookie_partition.clone();
                            tracing::info!(
                                staged_count = staged.len(),
                                partition = ?partition,
                                "Injecting staged cloud-synced cookies into CEF before pending tab opens"
                            );
                            followups.push(HostMsg::ProfileCookiesSet {
                                request_id: req_id,
                                partition,
                                cookies: staged,
                            });
                        }
                    }
                    // Ensure all live/agent tabs wake immediately under `LifecycleMode::Explicit`
                    // and synchronize any viewport/zoom updates that occurred before Ready.
                    let unthrottled_ids: Vec<u64> = guard
                        .unthrottled_tabs
                        .iter()
                        .copied()
                        .filter(|tid| guard.tabs.iter().any(|t| t.id == *tid && t.has_engine_tab))
                        .collect();
                    for tid in unthrottled_ids {
                        followups.push(HostMsg::SetTabUnthrottled {
                            tab_id: tid,
                            active: true,
                        });
                    }
                    for tab in &mut guard.tabs {
                        if !tab.has_engine_tab {
                            continue;
                        }
                        let desired_vp = (tab.viewport_pt.0, tab.viewport_pt.1, tab.scale);
                        if tab.sent_viewport_pt != Some(desired_vp) {
                            tab.sent_viewport_pt = Some(desired_vp);
                            followups.push(HostMsg::Resize {
                                tab_id: tab.id,
                                width_pt: tab.viewport_pt.0,
                                height_pt: tab.viewport_pt.1,
                                scale: tab.scale,
                            });
                        }
                        let eff_zoom = tab.effective_zoom();
                        if (eff_zoom - tab.applied_zoom).abs() > 0.005 {
                            tab.applied_zoom = eff_zoom;
                            followups.push(HostMsg::SetZoom {
                                tab_id: tab.id,
                                factor: eff_zoom,
                            });
                        }
                    }
                    let visible_ids = guard.compute_visible_tab_ids();
                    followups.push(HostMsg::SetVisibleTabs {
                        tab_ids: visible_ids,
                    });
                    if guard.ui_visible {
                        let focused = guard
                            .focused_tab
                            .or_else(|| guard.tabs.last().map(|t| t.id));
                        if let Some(fid) = focused {
                            if guard.tabs.iter().any(|t| t.id == fid && t.has_engine_tab) {
                                followups.push(HostMsg::FocusTab { tab_id: fid });
                            }
                        }
                    }
                }
                EngineMsg::TabList { tabs } => {
                    let mut any_changed = false;
                    for snap in tabs {
                        if Self::apply_tab_snapshot(
                            &mut guard,
                            snap,
                            &mut followups,
                            &mut history_records,
                        ) {
                            any_changed = true;
                        }
                    }
                    should_wake = any_changed;
                }
                EngineMsg::TabUpdate { tab } => {
                    let prev_doc = guard
                        .tabs
                        .iter()
                        .find(|t| t.id == tab.tab_id)
                        .map(|t| t.document);
                    let doc_changed = prev_doc.is_some_and(|d| d != tab.document);
                    let tid = tab.tab_id;
                    should_wake = Self::apply_tab_snapshot(
                        &mut guard,
                        tab,
                        &mut followups,
                        &mut history_records,
                    );
                    if doc_changed {
                        if let Ok(mut obs) = self.observers.lock() {
                            if let Some(buf) = obs.get_mut(&tid) {
                                buf.clear_oopif_sessions();
                            }
                        }
                    }
                }
                EngineMsg::TabClosed { tab_id } => {
                    let existing_meta = guard.tabs.iter().find(|t| t.id == tab_id).map(|prev| {
                        (prev.url.clone(), prev.prompts.agent_driven, prev.opener_tab_id)
                    });
                    if let Some((url, agent, opener_tab_id)) = existing_meta {
                        guard.remember_tab_snapshot(tab_id, url, agent);
                        guard.tabs.retain(|t| t.id != tab_id);
                        guard.ui_attached_tabs.remove(&tab_id);
                        guard.unthrottled_tabs.remove(&tab_id);
                        guard.tab_sandboxes.remove(&tab_id);
                        guard.tab_wire_contexts.remove(&tab_id);
                        let restored = opener_tab_id
                            .filter(|oid| guard.tabs.iter().any(|t| t.id == *oid))
                            .or_else(|| guard.tabs.last().map(|t| t.id));
                        if guard.user_visible_tab == Some(tab_id) {
                            guard.user_visible_tab = restored;
                        }
                        if guard.focused_tab == Some(tab_id) {
                            guard.focused_tab = restored;
                        }
                        if let Ok(mut map) = self.surfaces.lock() {
                            map.remove(&tab_id);
                        }
                        if let Ok(mut obs) = self.observers.lock() {
                            obs.remove(&tab_id);
                        }
                        guard.push_ui_event(CefHostUiEvent::TabClosedByPage {
                            tab_id,
                            opener_tab_id,
                        });
                        let visible_ids = guard.compute_visible_tab_ids();
                        if !visible_ids.is_empty() {
                            followups.push(HostMsg::SetVisibleTabs {
                                tab_ids: visible_ids,
                            });
                        }
                        if let Some(next_id) = restored {
                            followups.push(HostMsg::FocusTab { tab_id: next_id });
                        }
                    } else {
                        guard.tabs.retain(|t| t.id != tab_id);
                        if guard.user_visible_tab == Some(tab_id) {
                            guard.user_visible_tab = guard.tabs.last().map(|t| t.id);
                        }
                        if guard.focused_tab == Some(tab_id) {
                            guard.focused_tab = guard.tabs.last().map(|t| t.id);
                        }
                        if let Ok(mut map) = self.surfaces.lock() {
                            map.remove(&tab_id);
                        }
                        if let Ok(mut obs) = self.observers.lock() {
                            obs.remove(&tab_id);
                        }
                    }
                    if let Some(fg) = guard.conn.as_ref().and_then(|c| c.frame_coalescer.as_ref()) {
                        fg.0.drop_tab(tab_id);
                        fg.0.set_priority_tab(guard.focused_tab.or(guard.user_visible_tab));
                    }
                    for dir in guard.all_upload_profile_dirs() {
                        remove_cef_tab_uploads(&dir, tab_id);
                    }
                    if guard.tabs.is_empty()
                        && guard.pending_opens.is_empty()
                        && guard.conn.is_some()
                    {
                        schedule_idle_shutdown = true;
                    }
                }
                EngineMsg::CpuFrame { .. } | EngineMsg::CopiedImage { .. } => {
                    should_wake = false;
                }
                EngineMsg::Pong {
                    request_id,
                    awake_tabs,
                    total_tabs,
                } => {
                    guard.consecutive_cdp_timeouts = 0;
                    guard.last_pong_at = Some(Instant::now());
                    if let Some(PendingRequest::Ping(tx)) =
                        guard.pending_requests.remove(&request_id)
                    {
                        let _ = tx.send(Ok((awake_tabs, total_tabs)));
                    }
                    should_wake = false;
                }
                EngineMsg::PageDiagnostic {
                    tab_id,
                    level,
                    event,
                    fields,
                } => {
                    let entry = if fields.is_null()
                        || fields.as_object().is_some_and(|o| o.is_empty())
                    {
                        format!("[{level}] {event}")
                    } else {
                        format!("[{level}] {event}: {fields}")
                    };
                    tracing::warn!(tab_id, %level, %event, "browser engine page diagnostic");
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.recent_diagnostics.push(entry);
                        if tab.recent_diagnostics.len() > 12 {
                            let excess = tab.recent_diagnostics.len() - 12;
                            tab.recent_diagnostics.drain(0..excess);
                        }
                    }
                    should_wake = level.eq_ignore_ascii_case("error")
                        || event.contains("crash")
                        || event.contains("terminated")
                        || event.contains("dialog");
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
                        tab.loading = false;
                        tab.loading_since = None;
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
                        tab.loading = false;
                        tab.loading_since = None;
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
                        tab.agent_dialog = None;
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
                        tab.agent_dialog = None;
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
                    let redacted = crate::host_facts::redact_sensitive_url(&url);
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.prompts.popup.record(url.clone(), Instant::now());
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        let entry = obs.entry(tab_id).or_default();
                        entry.push(
                            "popup_blocked",
                            "warning",
                            &format!("Popup blocked: {redacted}"),
                            "cef:PopupBlocked",
                        );
                        entry.push_popup(crate::types::PopupEvent {
                            target_id: format!("popup-blocked-{tab_id}"),
                            url,
                            title: "[popup_blocked]".to_owned(),
                            opener_target_id: Some(format!("cef-tab-{tab_id}")),
                            opener_frame_id: None,
                            opened_at_ms: chrono::Utc::now().timestamp_millis(),
                        });
                    }
                }
                EngineMsg::PopupOpen {
                    tab_id,
                    url,
                    background,
                    adopted_tab_id,
                } => {
                    let opener_meta = guard.tabs.iter().find(|t| t.id == tab_id).map(|t| {
                        (
                            t.context.redacted(),
                            t.isolated,
                            t.space_id.clone(),
                            t.profile_id.clone(),
                            t.fingerprint.clone(),
                            t.prompts.agent_driven,
                        )
                    });
                    let (
                        opener_ctx,
                        opener_isolated,
                        opener_space,
                        opener_profile,
                        opener_fp,
                        opener_agent_driven,
                    ) = opener_meta.unwrap_or((
                        ContextKind::Default,
                        false,
                        None,
                        None,
                        None,
                        false,
                    ));
                    let opener_wire_ctx = guard.tab_wire_contexts.get(&tab_id).cloned();
                    let opener_sandbox = guard.tab_sandboxes.get(&tab_id).cloned();

                    let effective_adopted_tab_id = if let Some(popup_tid) = adopted_tab_id {
                        let surface = Arc::new(TabSurfaceFrame::new());
                        if let Some(ref waker) = guard.waker {
                            surface.set_waker(waker.clone());
                        }
                        surface.touch_user_activity();
                        if let Ok(mut map) = self.surfaces.lock() {
                            map.insert(popup_tid, Arc::clone(&surface));
                        }
                        let ((w, h), sc) = guard.ui_viewport.unwrap_or(guard.last_viewport);
                        let initial_zoom = guard.site_zoom.get(&url);
                        let responsive_zoom = compute_responsive_narrow_zoom(w);
                        let initial_loading =
                            !url.is_empty() && !url.eq_ignore_ascii_case("about:blank");
                        if let Some(wire_ctx) = opener_wire_ctx {
                            guard.tab_wire_contexts.insert(popup_tid, wire_ctx);
                        }
                        if let Some(sb) = opener_sandbox {
                            guard.tab_sandboxes.insert(popup_tid, sb);
                        }
                        let mut popup_prompts = TabPromptState::default();
                        popup_prompts.agent_driven = opener_agent_driven;
                        let mut popup_tab = CefTabState {
                            id: popup_tid,
                            url: url.clone(),
                            title: String::new(),
                            loading: initial_loading,
                            audible: false,
                            can_go_back: false,
                            can_go_forward: false,
                            zoom: initial_zoom,
                            cursor: CursorKind::Default,
                            load_error: None,
                            favicon: None,
                            context: opener_ctx,
                            inspecting: false,
                            picked_element: None,
                            device: None,
                            viewport_pt: (w, h),
                            scale: sc,
                            find: FindState::default(),
                            site_info: SiteInfoState::default(),
                            prompts: popup_prompts,
                            context_menu: None,
                            downloads: Vec::new(),
                            pending_download_saves: Vec::new(),
                            unsupported_video: None,
                            passkey_refused: None,
                            opener_tab_id: Some(tab_id),
                            residency: TabResidency::Active,
                            surface,
                            has_engine_tab: true,
                            sent_viewport_pt: Some((w, h, sc)),
                            responsive_zoom,
                            applied_zoom: 1.0,
                            loading_since: initial_loading.then(Instant::now),
                            recent_diagnostics: Vec::new(),
                            last_recorded_history: None,
                            last_reload_attempt: None,
                            document: 0,
                            agent_dialog: None,
                            isolated: opener_isolated,
                            space_id: opener_space,
                            profile_id: opener_profile,
                            fingerprint: opener_fp,
                            allow_extension_pages: false,
                            last_permission_prompt_blocked: None,
                        };
                        let eff_zoom = popup_tab.effective_zoom();
                        popup_tab.applied_zoom = eff_zoom;
                        if let Some(slot) = guard.tabs.iter_mut().find(|t| t.id == popup_tid) {
                            *slot = popup_tab;
                        } else {
                            guard.tabs.push(popup_tab);
                        }
                        guard.ui_attached_tabs.insert(popup_tid);
                        if opener_agent_driven {
                            guard.unthrottled_tabs.insert(popup_tid);
                        }
                        if !background {
                            guard.user_visible_tab = Some(popup_tid);
                            guard.focused_tab = Some(popup_tid);
                        }
                        let visible_ids = guard.compute_visible_tab_ids();
                        if !visible_ids.is_empty() {
                            followups.push(HostMsg::SetVisibleTabs {
                                tab_ids: visible_ids,
                            });
                        }
                        followups.push(HostMsg::Resize {
                            tab_id: popup_tid,
                            width_pt: w,
                            height_pt: h,
                            scale: sc,
                        });
                        if opener_agent_driven {
                            followups.push(HostMsg::SetTabUnthrottled {
                                tab_id: popup_tid,
                                active: true,
                            });
                        }
                        if (eff_zoom - 1.0).abs() > 0.005 {
                            followups.push(HostMsg::SetZoom {
                                tab_id: popup_tid,
                                factor: eff_zoom,
                            });
                        }
                        if !background {
                            followups.push(HostMsg::FocusTab { tab_id: popup_tid });
                        }
                        Some(popup_tid)
                    } else {
                        // Sidecar cancelled the native popup (e.g. `rel="noopener"`,
                        // `on_open_urlfrom_tab`, or older engine revision) and asked the host to
                        // open a managed tab. Create it immediately inside `CefEngineHost` so both
                        // Bot automation (even headless/background) and Desktop UI share the exact
                        // same live `popup_tid` with `opener_tab_id = Some(tab_id)`.
                        let candidate = browser_policy::with_scheme(&url);
                        let refused = browser_policy::refusal(&candidate, &[]).is_some()
                            || (opener_agent_driven
                                && agent_hard_origin_refusal(&candidate).is_some());
                        if refused {
                            None
                        } else {
                            let popup_tid = self.next_tab_id.fetch_add(1, Ordering::Relaxed);
                            let surface = Arc::new(TabSurfaceFrame::new());
                            if let Some(ref waker) = guard.waker {
                                surface.set_waker(waker.clone());
                            }
                            surface.touch_user_activity();
                            if let Ok(mut map) = self.surfaces.lock() {
                                map.insert(popup_tid, Arc::clone(&surface));
                            }
                            let ((w, h), sc) = guard.ui_viewport.unwrap_or(guard.last_viewport);
                            let initial_zoom = guard.site_zoom.get(&candidate);
                            let responsive_zoom = compute_responsive_narrow_zoom(w);
                            let connected = guard.conn.is_some();
                            let initial_loading = !candidate.is_empty()
                                && !candidate.eq_ignore_ascii_case("about:blank");
                            let wire_ctx = opener_wire_ctx.unwrap_or(ContextKind::Default);
                            guard.tab_wire_contexts.insert(popup_tid, wire_ctx.clone());
                            if let Some(sb) = opener_sandbox {
                                guard.tab_sandboxes.insert(popup_tid, sb);
                            }
                            let mut popup_prompts = TabPromptState::default();
                            popup_prompts.agent_driven = opener_agent_driven;
                            let mut popup_tab = CefTabState {
                                id: popup_tid,
                                url: candidate.clone(),
                                title: String::new(),
                                loading: initial_loading,
                                audible: false,
                                can_go_back: false,
                                can_go_forward: false,
                                zoom: initial_zoom,
                                cursor: CursorKind::Default,
                                load_error: None,
                                favicon: None,
                                context: opener_ctx,
                                inspecting: false,
                                picked_element: None,
                                device: None,
                                viewport_pt: (w, h),
                                scale: sc,
                                find: FindState::default(),
                                site_info: SiteInfoState::default(),
                                prompts: popup_prompts,
                                context_menu: None,
                                downloads: Vec::new(),
                                pending_download_saves: Vec::new(),
                                unsupported_video: None,
                                passkey_refused: None,
                                opener_tab_id: Some(tab_id),
                                residency: if background {
                                    TabResidency::Hidden {
                                        since: Instant::now(),
                                    }
                                } else {
                                    TabResidency::Active
                                },
                                surface,
                                has_engine_tab: connected,
                                sent_viewport_pt: connected.then_some((w, h, sc)),
                                responsive_zoom,
                                applied_zoom: 1.0,
                                loading_since: initial_loading.then(Instant::now),
                                recent_diagnostics: Vec::new(),
                                last_recorded_history: None,
                                last_reload_attempt: None,
                                document: 0,
                                agent_dialog: None,
                                isolated: opener_isolated,
                                space_id: opener_space,
                                profile_id: opener_profile,
                                fingerprint: opener_fp.clone(),
                                allow_extension_pages: false,
                                last_permission_prompt_blocked: None,
                            };
                            let eff_zoom = popup_tab.effective_zoom();
                            if connected {
                                popup_tab.applied_zoom = eff_zoom;
                            }
                            guard.tabs.push(popup_tab);
                            guard.ui_attached_tabs.insert(popup_tid);
                            if opener_agent_driven {
                                guard.unthrottled_tabs.insert(popup_tid);
                            }
                            if !background {
                                guard.user_visible_tab = Some(popup_tid);
                                guard.focused_tab = Some(popup_tid);
                            }
                            if connected {
                                followups.push(HostMsg::OpenTab {
                                    tab_id: popup_tid,
                                    url: candidate,
                                    width_pt: w,
                                    height_pt: h,
                                    scale: sc,
                                    focused: !background,
                                    file_roots: Vec::new(),
                                    context: wire_ctx,
                                    preview: None,
                                    agent_driven: opener_agent_driven,
                                    isolated: opener_isolated,
                                    allow_extension_pages: false,
                                    is_popup: false,
                                    ext_open_request_id: None,
                                    fingerprint: opener_fp,
                                });
                                if opener_agent_driven {
                                    followups.push(HostMsg::SetAgentDriven {
                                        tab_id: popup_tid,
                                        agent_driven: true,
                                    });
                                    followups.push(HostMsg::SetTabUnthrottled {
                                        tab_id: popup_tid,
                                        active: true,
                                    });
                                }
                                let visible_ids = guard.compute_visible_tab_ids();
                                if !visible_ids.is_empty() {
                                    followups.push(HostMsg::SetVisibleTabs {
                                        tab_ids: visible_ids,
                                    });
                                }
                                if (eff_zoom - 1.0).abs() > 0.005 {
                                    followups.push(HostMsg::SetZoom {
                                        tab_id: popup_tid,
                                        factor: eff_zoom,
                                    });
                                }
                                if !background {
                                    followups.push(HostMsg::FocusTab { tab_id: popup_tid });
                                }
                            } else {
                                guard.pending_opens.push((popup_tid, candidate));
                            }
                            Some(popup_tid)
                        }
                    };
                    if effective_adopted_tab_id.is_some() {
                        cancel_idle_shutdown = true;
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        obs.entry(tab_id).or_default().push_popup(crate::types::PopupEvent {
                            target_id: effective_adopted_tab_id
                                .map(|id| format!("cef-tab-{id}"))
                                .unwrap_or_else(|| format!("popup-{tab_id}")),
                            url: url.clone(),
                            title: String::new(),
                            opener_target_id: Some(format!("cef-tab-{tab_id}")),
                            opener_frame_id: None,
                            opened_at_ms: chrono::Utc::now().timestamp_millis(),
                        });
                    }
                    guard.push_ui_event(CefHostUiEvent::PopupOpened {
                        opener_tab_id: tab_id,
                        url,
                        background,
                        adopted_tab_id: effective_adopted_tab_id,
                    });
                }
                EngineMsg::PasskeyRefused {
                    tab_id,
                    origin,
                    main_frame: _,
                    kind,
                } => {
                    let opener_url = guard
                        .tabs
                        .iter()
                        .find(|t| t.id == tab_id)
                        .and_then(|t| t.opener_tab_id)
                        .and_then(|oid| guard.tabs.iter().find(|t| t.id == oid))
                        .map(|t| t.url.clone())
                        .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"));
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let info = PasskeyRefusedInfo {
                            origin,
                            kind,
                            page_url: tab.url.clone(),
                            opener_url,
                        };
                        tab.passkey_refused = Some(info.clone());
                        guard.push_ui_event(CefHostUiEvent::PasskeyRefused { tab_id, info });
                    }
                }
                EngineMsg::PasskeyRequest {
                    tab_id,
                    request_id,
                    origin,
                    kind,
                    options_json,
                } => {
                    guard.push_ui_event(CefHostUiEvent::PasskeyRequested {
                        tab_id,
                        request_id,
                        origin,
                        kind,
                        options_json,
                    });
                }
                EngineMsg::FileDialogRequest {
                    tab_id,
                    id,
                    mode,
                    title,
                    default_file_path,
                    accept_filters,
                    accept_extensions,
                    accept_descriptions,
                } => {
                    guard.push_ui_event(CefHostUiEvent::FileDialogRequested {
                        tab_id,
                        id,
                        mode,
                        title,
                        default_file_path,
                        accept_filters,
                        accept_extensions,
                        accept_descriptions,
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
                            guard.push_ui_event(CefHostUiEvent::PickedElement {
                                tab_id,
                                element: el,
                            });
                        }
                    }
                }
                EngineMsg::Download { tab_id, mut file } => {
                    if file.state == DownloadState::Completed {
                        let tab_is_agent = guard
                            .tabs
                            .iter()
                            .find(|t| t.id == tab_id)
                            .map(|t| t.prompts.agent_driven)
                            .unwrap_or(true);
                        let sandbox_opt = if file.auto_open {
                            None
                        } else if tab_is_agent || !file.user_save {
                            guard.tab_sandboxes.get(&tab_id).cloned()
                        } else {
                            guard.tab_sandboxes.get(&tab_id).and_then(|sb| {
                                (!file.path.is_empty()
                                    && path_is_inside(Path::new(&file.path), &sb.downloads_dir()))
                                .then(|| Arc::clone(sb))
                            })
                        };
                        if let Some(sandbox) = sandbox_opt {
                            // Always enforce sandbox isolation & SHA-256 recording for sandbox-bound
                            // agent downloads, while never hijacking human `auto_open: true` video
                            // downloads.
                            isolate_agent_download_to_sandbox(&sandbox, &mut file);
                        } else if !file.user_save {
                            mirror_agent_download_to_user_dir(&guard.downloads_dir, &mut file);
                        }
                    }
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        if let Some(existing) = tab.downloads.iter_mut().find(|d| d.id == file.id) {
                            *existing = file.clone();
                        } else {
                            tab.downloads.push(file.clone());
                        }
                        if tab.downloads.len() > 64 {
                            let excess = tab.downloads.len() - 64;
                            tab.downloads.drain(0..excess);
                        }
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        let entry = obs.entry(tab_id).or_default();
                        if file.state == DownloadState::Failed {
                            let err_detail = file
                                .error
                                .as_deref()
                                .unwrap_or("download failed or canceled");
                            entry.push(
                                "download_failed",
                                "error",
                                &format!("Download '{}' failed: {err_detail}", file.name),
                                "cef:Download",
                            );
                        }
                        entry.upsert_download_event(
                            crate::types::CdpDownloadEvent {
                                guid: file.id.clone(),
                                url: file.source_url.clone().unwrap_or_default(),
                                suggested_filename: file.name.clone(),
                                state: match file.state {
                                    DownloadState::Pending => "inProgress".to_owned(),
                                    DownloadState::Completed => "completed".to_owned(),
                                    DownloadState::Failed => "canceled".to_owned(),
                                },
                                total_bytes: file.total_bytes.unwrap_or(file.bytes),
                                received_bytes: file.bytes,
                                updated_at_ms: chrono::Utc::now().timestamp_millis(),
                            },
                        );
                    }
                    upsert_recent_download(&mut guard.recent_downloads, file.clone());
                    guard.push_ui_event(CefHostUiEvent::DownloadUpdated { tab_id, file });
                }
                EngineMsg::DownloadSaveRequest {
                    tab_id,
                    id,
                    name,
                    mime,
                    executable,
                    source_url,
                    total_bytes,
                    auto_open,
                } => {
                    // Never hijack human `auto_open: true` video downloads into an agent sandbox;
                    // for non-auto-open downloads on a sandbox-bound tab, route into the bound
                    // sandbox and enforce `is_dangerous_download`.
                    let bound_sandbox = if auto_open {
                        None
                    } else {
                        guard.tab_sandboxes.get(&tab_id).cloned()
                    };
                    if let Some(sandbox) = bound_sandbox {
                        let is_dangerous = executable
                            || browser_policy::is_dangerous_download(&name, mime.as_str());
                        let dest = if is_dangerous {
                            None
                        } else {
                            allocate_unique_download_path(
                                &sandbox.downloads_dir(),
                                &guard.profile_dir,
                                &name,
                            )
                            .and_then(|p| p.to_str().map(str::to_owned))
                        };
                        followups.push(HostMsg::AnswerDownloadSave {
                            tab_id,
                            id,
                            path: dest,
                        });
                    } else if !executable {
                        let dest = allocate_unique_download_path(
                            &guard.downloads_dir,
                            &guard.profile_dir,
                            &name,
                        )
                        .and_then(|p| p.to_str().map(str::to_owned));
                        followups.push(HostMsg::AnswerDownloadSave {
                            tab_id,
                            id,
                            path: dest,
                        });
                    } else {
                        if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                            if !tab.pending_download_saves.iter().any(|p| p.id == id) {
                                tab.pending_download_saves.push(PendingDownloadSave {
                                    id,
                                    name: name.clone(),
                                    mime: mime.clone(),
                                    source_url,
                                    total_bytes,
                                    auto_open,
                                });
                            }
                        }
                        guard.push_ui_event(CefHostUiEvent::DownloadSaveRequested {
                            tab_id,
                            id,
                            name,
                            mime,
                            executable,
                        });
                    }
                }
                EngineMsg::UnsupportedVideo {
                    tab_id,
                    src,
                    filename,
                    mime,
                    page_url,
                    has_dirty_editable,
                } => {
                    let info = UnsupportedVideoInfo {
                        src,
                        filename,
                        mime,
                        page_url,
                        has_dirty_editable,
                    };
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.unsupported_video = Some(info.clone());
                    }
                    guard.push_ui_event(CefHostUiEvent::UnsupportedVideoDetected { tab_id, info });
                }
                EngineMsg::CopiedText { tab_id, text } => {
                    guard.push_ui_event(CefHostUiEvent::CopiedText { tab_id, text });
                }
                EngineMsg::CdpResponse {
                    request_id,
                    ok,
                    result,
                    ..
                } => {
                    guard.consecutive_cdp_timeouts = 0;
                    if let Some(pending) = guard.pending_requests.remove(&request_id) {
                        match pending {
                            PendingRequest::Cdp(tx) => {
                                let _ = tx.send(if ok {
                                    Ok(result)
                                } else {
                                    Err(result
                                        .get("message")
                                        .or_else(|| result.get("error"))
                                        .and_then(|v| v.as_str())
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| result.to_string()))
                                });
                            }
                            PendingRequest::SiteCookies(tx) => {
                                if ok {
                                    let count = result
                                        .get("cookies")
                                        .or_else(|| result.get("count"))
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
                    should_wake = false;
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
                    should_wake = false;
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
                    should_wake = false;
                }
                EngineMsg::ProfileActionDone { request_id, ok } => {
                    if let Some(PendingRequest::ProfileAction(tx)) =
                        guard.pending_requests.remove(&request_id)
                    {
                        let _ = tx.send(Ok(ok));
                    }
                    should_wake = false;
                }
                EngineMsg::ControlledPermissionRefused { tab_id, url } => {
                    let token = self.next_notice_token.fetch_add(1, Ordering::Relaxed);
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let target = url
                            .clone()
                            .filter(|u| !u.trim().is_empty())
                            .unwrap_or_else(|| tab.url.clone());
                        tab.loading = false;
                        tab.loading_since = None;
                        tab.load_error = Some("controlled_permission_refused".to_owned());
                        tab.prompts.refusal = Some(RefusalNotice::new(
                            token,
                            "controlled_permission_refused".to_owned(),
                            tab.url.clone(),
                            Some(target.clone()),
                            Instant::now(),
                        ));
                        tab.recent_diagnostics.push(format!(
                            "[warn] controlled_permission_refused: {target}"
                        ));
                        if tab.recent_diagnostics.len() > 12 {
                            let excess = tab.recent_diagnostics.len() - 12;
                            tab.recent_diagnostics.drain(0..excess);
                        }
                    }
                    should_wake = true;
                }
                EngineMsg::AuthAgentRequired { tab_id, origin } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.loading = false;
                        tab.loading_since = None;
                        tab.recent_diagnostics.push(format!(
                            "[warn] auth_agent_required (sign_in_required): {origin}"
                        ));
                        if tab.recent_diagnostics.len() > 12 {
                            let excess = tab.recent_diagnostics.len() - 12;
                            tab.recent_diagnostics.drain(0..excess);
                        }
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        obs.entry(tab_id).or_default().push(
                            "auth_required",
                            "warning",
                            &format!("HTTP authentication required for {origin} (sign_in_required)"),
                            "cef:AuthAgentRequired",
                        );
                    }
                    should_wake = true;
                }
                EngineMsg::FileChooserBlocked { tab_id } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.recent_diagnostics.push(
                            "[warn] file_chooser_blocked: native file picker blocked on agent tab; use upload_sandboxed_files"
                                .to_owned(),
                        );
                        if tab.recent_diagnostics.len() > 12 {
                            let excess = tab.recent_diagnostics.len() - 12;
                            tab.recent_diagnostics.drain(0..excess);
                        }
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        obs.entry(tab_id).or_default().push(
                            "file_chooser_blocked",
                            "warning",
                            "Native file chooser blocked on agent tab; use upload_sandboxed_files instead.",
                            "cef:FileChooserBlocked",
                        );
                    }
                    should_wake = true;
                }
                EngineMsg::PermissionPromptBlocked {
                    tab_id,
                    origin,
                    reason,
                } => {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.last_permission_prompt_blocked = Some((origin.clone(), reason));
                        tab.recent_diagnostics.push(format!(
                            "[warn] permission_prompt_blocked ({}): {} — {}",
                            reason.as_key(),
                            origin,
                            reason.agent_guidance()
                        ));
                        if tab.recent_diagnostics.len() > 12 {
                            let excess = tab.recent_diagnostics.len() - 12;
                            tab.recent_diagnostics.drain(0..excess);
                        }
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        obs.entry(tab_id).or_default().push(
                            "permission_prompt_blocked",
                            "warning",
                            &format!(
                                "Permission/device prompt blocked ({}) on {origin}: {}",
                                reason.as_key(),
                                reason.agent_guidance()
                            ),
                            "cef:PermissionPromptBlocked",
                        );
                    }
                    should_wake = true;
                }
                EngineMsg::SharedFrame {
                    tab_id,
                    frame_id,
                    width,
                    height,
                    texture,
                    release_fence,
                } => {
                    guard.shared_frame_count = guard.shared_frame_count.saturating_add(1);
                    if guard.shared_frame_count == 1 {
                        tracing::debug!(
                            tab_id,
                            frame_id,
                            width,
                            height,
                            has_texture = !texture.is_empty(),
                            has_fence = !release_fence.is_empty(),
                            "received D3D11 SharedFrame from CEF sidecar (CPU BGRA fallback remains active when no GPU importer is bound)"
                        );
                    }
                    should_wake = false;
                }
                EngineMsg::DmabufPool {
                    tab_id,
                    pool,
                    buffers,
                    width,
                    height,
                    ..
                } => {
                    guard
                        .dmabuf_pools
                        .insert((tab_id, pool), (width, height, buffers));
                    if !guard.dmabuf_fallback_sent {
                        guard.dmabuf_fallback_sent = true;
                        followups.push(HostMsg::DmabufFailed {
                            reason: "host_gpu_dmabuf_importer_not_attached_using_cpu_fallback"
                                .to_owned(),
                        });
                    }
                    should_wake = false;
                }
                EngineMsg::DmabufFrame {
                    tab_id,
                    frame_id,
                    pool,
                    ..
                } => {
                    guard.dmabuf_frame_count = guard.dmabuf_frame_count.saturating_add(1);
                    // Acknowledge immediately so the engine's dmabuf ring never stalls while
                    // transitioning to CPU readback frames.
                    followups.push(HostMsg::FrameRead {
                        tab_id,
                        pool,
                        frame_id,
                    });
                    if !guard.dmabuf_fallback_sent {
                        guard.dmabuf_fallback_sent = true;
                        followups.push(HostMsg::DmabufFailed {
                            reason: "host_gpu_dmabuf_importer_not_attached_using_cpu_fallback"
                                .to_owned(),
                        });
                    }
                    should_wake = false;
                }
                EngineMsg::CdpEvent {
                    tab_id,
                    method,
                    params,
                    session_id,
                } => {
                    let mut wake_tab = false;
                    if method == "Page.javascriptDialogOpening" {
                        if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                            let kind = match params
                                .get("type")
                                .and_then(Value::as_str)
                                .unwrap_or("alert")
                                .to_ascii_lowercase()
                                .as_str()
                            {
                                "confirm" => DialogKind::Confirm,
                                "prompt" => DialogKind::Prompt,
                                "beforeunload" => DialogKind::Leave,
                                _ => DialogKind::Alert,
                            };
                            tab.agent_dialog = Some(PageDialog {
                                id: params.get("id").and_then(Value::as_u64).unwrap_or(0),
                                kind,
                                origin: params
                                    .get("url")
                                    .and_then(Value::as_str)
                                    .unwrap_or(&tab.url)
                                    .to_owned(),
                                message: params
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                                default_text: params
                                    .get("defaultPrompt")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            });
                            wake_tab = true;
                        }
                    } else if method == "Page.javascriptDialogClosed" {
                        if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                            if tab.agent_dialog.take().is_some() {
                                wake_tab = true;
                            }
                        }
                    }
                    if let Ok(mut obs) = self.observers.lock() {
                        let enriched_params = if method == "Page.fileChooserOpened"
                            && session_id.is_some()
                            && params.get("sessionId").is_none()
                        {
                            let mut obj = params.clone();
                            if let Some(map) = obj.as_object_mut() {
                                map.insert(
                                    "sessionId".to_owned(),
                                    Value::String(session_id.unwrap_or_default()),
                                );
                            }
                            obj
                        } else {
                            params
                        };
                        obs.entry(tab_id)
                            .or_default()
                            .ingest_cdp_event(&method, &enriched_params);
                    }
                    should_wake = wake_tab;
                }
                _ => {
                    should_wake = false;
                }
            }
        }
        if !history_records.is_empty() {
            if let Ok(hist_guard) = self.history.lock() {
                if let Some(ref hist) = *hist_guard {
                    for (url, title, favicon) in history_records {
                        hist.record(&url, &title, favicon.as_deref());
                    }
                }
            }
        }
        for msg in followups {
            self.send(msg);
        }
        self.flush_pending_opens();
        if should_heal_cookies {
            if let Some(host_arc) = self.self_weak.upgrade() {
                let rt_handle = self
                    .tokio_handle
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .or_else(|| tokio::runtime::Handle::try_current().ok());
                if let Some(handle) = rt_handle {
                    handle.spawn(async move {
                        let _ = host_arc.heal_poisoned_profile_cookies_once_async().await;
                        let _ = host_arc
                            .hydrate_missing_cookies_from_profile_store_once_async()
                            .await;
                    });
                }
            }
        }
        if cancel_idle_shutdown {
            self.cancel_idle_shutdown();
        } else if schedule_idle_shutdown {
            self.schedule_idle_shutdown_if_empty();
        }
        if should_wake {
            self.wake();
        }
    }

    fn apply_tab_snapshot(
        guard: &mut InnerState,
        snap: TabSnapshot,
        followups: &mut Vec<HostMsg>,
        history_records: &mut Vec<(String, String, Option<String>)>,
    ) -> bool {
        let should_record = !snap.loading
            && snap.load_error.is_none()
            && !snap.url.is_empty()
            && !snap.url.eq_ignore_ascii_case("about:blank")
            && snap.context.is_default();
        let saved_zoom = guard.site_zoom.get(&snap.url);
        if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == snap.tab_id) {
            let url_changed = tab.url != snap.url;
            let origin_changed = url_changed
                && browser_policy::destination_origin(&tab.url)
                    != browser_policy::destination_origin(&snap.url);
            let was_loading = tab.loading;
            let meta_changed = url_changed
                || tab.title != snap.title
                || tab.loading != snap.loading
                || tab.audible != snap.audible
                || tab.can_go_back != snap.can_go_back
                || tab.can_go_forward != snap.can_go_forward
                || tab.load_error != snap.load_error
                || (snap.favicon.is_some() && tab.favicon != snap.favicon)
                || (tab.applied_zoom - snap.zoom).abs() > 0.005
                || tab.cursor != snap.cursor;

            if should_record {
                let key = (snap.url.clone(), snap.title.clone());
                if tab.last_recorded_history.as_ref() != Some(&key) {
                    tab.last_recorded_history = Some(key);
                    history_records.push((
                        snap.url.clone(),
                        snap.title.clone(),
                        snap.favicon.clone(),
                    ));
                }
            }

            let snap_is_blank =
                snap.url.trim().is_empty() || snap.url.trim().eq_ignore_ascii_case("about:blank");
            tab.url = snap.url.clone();
            tab.title = snap.title;
            tab.loading = snap.loading;
            if snap.loading && !was_loading {
                tab.loading_since = Some(Instant::now());
            } else if !snap.loading {
                tab.loading_since = None;
                // Do not clear reload escalation tracking when a stuck `about:blank` document
                // finishes reloading in ~1ms.
                if !snap_is_blank {
                    tab.last_reload_attempt = None;
                }
            }
            tab.audible = snap.audible;
            tab.can_go_back = snap.can_go_back;
            tab.can_go_forward = snap.can_go_forward;
            tab.applied_zoom = snap.zoom;
            if (snap.zoom - tab.effective_zoom()).abs() > 0.01
                && (tab.responsive_zoom - 1.0).abs() <= 0.005
            {
                tab.zoom = snap.zoom;
            }
            tab.cursor = snap.cursor;
            tab.load_error = snap.load_error;
            if snap.favicon.is_some() {
                tab.favicon = snap.favicon;
            }
            if snap.document != tab.document {
                tab.agent_dialog = None;
            }
            tab.document = snap.document;
            tab.prompts.on_snapshot_document(snap.document);
            let sandbox_origin_sync = if !snap.url.trim().is_empty() {
                guard
                    .tab_sandboxes
                    .get(&snap.tab_id)
                    .cloned()
                    .map(|sandbox| (sandbox, snap.url.clone()))
            } else {
                None
            };
            let mut clear_cef_tab_uploads = origin_changed;
            if url_changed {
                tab.find.step(FindEvent::DocumentChanged);
                tab.zoom = saved_zoom;
                tab.unsupported_video = None;
                if origin_changed {
                    tab.passkey_refused = None;
                }
            }
            if let Some((sandbox, next_url)) = sandbox_origin_sync {
                if !next_url.trim().eq_ignore_ascii_case("about:blank") {
                    if let Some(origin) = browser_policy::destination_origin(&next_url) {
                        if let Ok(cleanup) = sandbox.on_origin_changed(&origin) {
                            if cleanup.origin_changed {
                                clear_cef_tab_uploads = true;
                            }
                        }
                    }
                }
            }
            if clear_cef_tab_uploads {
                remove_cef_tab_uploads(&guard.profile_dir, snap.tab_id);
                if let Some(ref active) = guard.active_profile_dir {
                    if active != &guard.profile_dir {
                        remove_cef_tab_uploads(active, snap.tab_id);
                    }
                }
            }
            let desired_zoom = tab.effective_zoom();
            if (desired_zoom - snap.zoom).abs() > 0.005 {
                tab.applied_zoom = desired_zoom;
                followups.push(HostMsg::SetZoom {
                    tab_id: tab.id,
                    factor: desired_zoom,
                });
            }
            step_residency(
                &mut tab.residency,
                ResidencyEvent::EngineConfirmed {
                    awake: guard.focused_tab == Some(tab.id)
                        || guard.user_visible_tab == Some(tab.id)
                        || guard.unthrottled_tabs.contains(&tab.id),
                    now: Instant::now(),
                },
            );
            let remember_url = (!snap_is_blank).then(|| (tab.id, snap.url.clone(), tab.prompts.agent_driven));
            if let Some((rid, rurl, ragent)) = remember_url {
                guard.remember_tab_snapshot(rid, rurl, ragent);
            }
            meta_changed
        } else {
            false
        }
    }

    /// Opens a new browser tab, enforcing `browser_policy::refusal` and starting the CEF engine if needed.
    pub fn open_tab(self: &Arc<Self>, raw_url: &str, from_address: bool, agent_driven: bool) -> u64 {
        self.open_tab_with_options(
            raw_url,
            OpenTabOptions {
                from_address,
                agent_driven,
                ..OpenTabOptions::default()
            },
        )
    }

    /// Opens a new browser tab with explicit isolation/context/TaskSpace options (`ContextKind::Private`
    /// + `isolated: true` for isolated TaskSpaces so cookies/storage never bleed across spaces).
    pub fn open_tab_with_options(
        self: &Arc<Self>,
        raw_url: &str,
        options: OpenTabOptions,
    ) -> u64 {
        let from_address = options.from_address;
        let agent_driven = options.agent_driven;
        let background = options.background;
        let isolated = options.isolated || options.context.is_isolated();
        let context = if isolated && options.context.is_default() {
            ContextKind::Private
        } else {
            options.context
        };
        let allow_extension_pages = options.allow_extension_pages;
        let space_id = options.space_id;
        let profile_id = options.profile_id;
        let fingerprint = options.fingerprint;
        let redacted_context = context.redacted();

        let search_engine = self.search_engine();
        let candidate = if from_address {
            resolve_address_with_search_engine(raw_url, search_engine)
        } else {
            browser_policy::with_scheme(raw_url)
        };
        let refusal = browser_policy::refusal(&candidate, &[])
            .map(|r| r.code().to_owned())
            .or_else(|| {
                if agent_driven {
                    agent_hard_origin_refusal(&candidate)
                } else {
                    None
                }
            });
        let target_url = if refusal.is_some() {
            "about:blank".to_owned()
        } else {
            candidate
        };
        let tab_id = self.next_tab_id.fetch_add(1, Ordering::Relaxed);
        let surface = Arc::new(TabSurfaceFrame::new());

        let (connected, width_pt, height_pt, scale, eff_zoom, visible_ids, should_focus, should_try_connect) = {
            let Ok(mut guard) = self.inner.lock() else {
                return tab_id;
            };
            if let Some(ref w) = guard.waker {
                surface.set_waker(w.clone());
            }
            if let Ok(mut map) = self.surfaces.lock() {
                map.insert(tab_id, Arc::clone(&surface));
            }
            let ((w, h), sc) = guard.ui_viewport.unwrap_or(guard.last_viewport);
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
            let responsive_zoom = compute_responsive_narrow_zoom(w);
            let initial_loading = refusal.is_none()
                && !target_url.eq_ignore_ascii_case("about:blank")
                && !engine_unavailable;
            guard.tab_wire_contexts.insert(tab_id, context.clone());
            let mut new_tab = CefTabState {
                id: tab_id,
                url: target_url.clone(),
                title: String::new(),
                loading: initial_loading,
                audible: false,
                can_go_back: false,
                can_go_forward: false,
                zoom: initial_zoom,
                cursor: CursorKind::Default,
                load_error: None,
                favicon: None,
                context: redacted_context,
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
                pending_download_saves: Vec::new(),
                unsupported_video: None,
                passkey_refused: None,
                opener_tab_id: options.opener_tab_id,
                residency: if background {
                    TabResidency::Hidden {
                        since: Instant::now(),
                    }
                } else {
                    TabResidency::Active
                },
                surface,
                has_engine_tab: connected,
                sent_viewport_pt: connected.then_some((w, h, sc)),
                responsive_zoom,
                applied_zoom: 1.0,
                loading_since: initial_loading.then(Instant::now),
                recent_diagnostics: Vec::new(),
                last_recorded_history: None,
                last_reload_attempt: None,
                document: 0,
                agent_dialog: None,
                isolated,
                space_id,
                profile_id,
                fingerprint: fingerprint.clone(),
                allow_extension_pages,
                last_permission_prompt_blocked: None,
            };
            let eff_zoom = new_tab.effective_zoom();
            if connected {
                new_tab.applied_zoom = eff_zoom;
            }
            guard.tabs.push(new_tab);
            let should_focus = !background && (!agent_driven || guard.user_visible_tab.is_none());
            if background {
                guard.ui_attached_tabs.insert(tab_id);
                // Pre-warmed pooled tab: keep it briefly awake at 15 FPS until its first frame
                // lands and `activate_pooled_tabs` / `sleep_pooled_tab` puts it to sleep, without
                // stealing `user_visible_tab` or `focused_tab` from the active slide.
                guard.unthrottled_tabs.insert(tab_id);
            } else if !agent_driven {
                guard.ui_attached_tabs.insert(tab_id);
                guard.user_visible_tab = Some(tab_id);
                guard.focused_tab = Some(tab_id);
            } else {
                guard.unthrottled_tabs.insert(tab_id);
                if guard.focused_tab.is_none() {
                    guard.focused_tab = Some(tab_id);
                }
            }
            if !connected {
                guard.pending_opens.push((tab_id, target_url.clone()));
            }
            let mut visible_ids = guard.compute_visible_tab_ids();
            if connected && !background && guard.ui_visible && !visible_ids.contains(&tab_id) {
                visible_ids.push(tab_id);
            }
            let try_connect = !connected
                && matches!(
                    guard.status,
                    EngineStatus::Installed | EngineStatus::Unchecked
                );
            (
                connected,
                w,
                h,
                sc,
                eff_zoom,
                visible_ids,
                should_focus,
                try_connect,
            )
        };

        if connected {
            self.send(HostMsg::OpenTab {
                tab_id,
                url: target_url,
                width_pt,
                height_pt,
                scale,
                focused: should_focus,
                file_roots: Vec::new(),
                context,
                preview: None,
                agent_driven,
                isolated,
                allow_extension_pages,
                is_popup: false,
                ext_open_request_id: None,
                fingerprint,
            });
            if agent_driven {
                self.send(HostMsg::SetAgentDriven {
                    tab_id,
                    agent_driven: true,
                });
                self.send(HostMsg::SetTabUnthrottled {
                    tab_id,
                    active: true,
                });
            } else if background {
                self.send(HostMsg::SetTabUnthrottled {
                    tab_id,
                    active: true,
                });
            }
            // Under `LifecycleMode::Explicit`, send the union of user-visible and opened tabs so
            // background agent or pre-warmed tabs never hide/freeze the user's currently viewed tab.
            if !visible_ids.is_empty() {
                self.send(HostMsg::SetVisibleTabs {
                    tab_ids: visible_ids,
                });
            }
            if should_focus {
                self.send(HostMsg::FocusTab { tab_id });
            }
            if (eff_zoom - 1.0).abs() > 0.005 {
                self.send(HostMsg::SetZoom {
                    tab_id,
                    factor: eff_zoom,
                });
            }
        } else if should_try_connect {
            self.connect_async();
        }
        self.cancel_idle_shutdown();
        self.wake();
        tab_id
    }

    pub fn close_tab(&self, tab_id: u64) {
        let (profile_dirs, was_unthrottled, next_focused, visible_ids, should_schedule_idle_shutdown) = {
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(prev) = guard.tabs.iter().find(|t| t.id == tab_id) {
                    let url = prev.url.clone();
                    let agent = prev.prompts.agent_driven;
                    guard.remember_tab_snapshot(tab_id, url, agent);
                }
                guard.tabs.retain(|t| t.id != tab_id);
                guard.pending_opens.retain(|(id, _)| *id != tab_id);
                guard.ui_attached_tabs.remove(&tab_id);
                guard.tab_sandboxes.remove(&tab_id);
                guard.tab_wire_contexts.remove(&tab_id);
                let was_unthrottled = guard.unthrottled_tabs.remove(&tab_id);
                if guard.focused_tab == Some(tab_id) {
                    guard.focused_tab = guard.tabs.last().map(|t| t.id);
                }
                if guard.user_visible_tab == Some(tab_id) {
                    guard.user_visible_tab = guard.focused_tab;
                }
                if let Some(fg) = guard.conn.as_ref().and_then(|c| c.frame_coalescer.as_ref()) {
                    fg.0.drop_tab(tab_id);
                    fg.0.set_priority_tab(guard.focused_tab.or(guard.user_visible_tab));
                }
                let visible_ids = guard.compute_visible_tab_ids();
                let should_idle = guard.tabs.is_empty()
                    && guard.pending_opens.is_empty()
                    && guard.conn.is_some();
                (
                    guard.all_upload_profile_dirs(),
                    was_unthrottled,
                    guard.focused_tab,
                    visible_ids,
                    should_idle,
                )
            } else {
                (Vec::new(), false, None, Vec::new(), false)
            }
        };
        for profile_dir in profile_dirs {
            remove_cef_tab_uploads(&profile_dir, tab_id);
        }
        if let Ok(mut map) = self.surfaces.lock() {
            map.remove(&tab_id);
        }
        if let Ok(mut obs) = self.observers.lock() {
            obs.remove(&tab_id);
        }
        if was_unthrottled {
            self.send(HostMsg::SetTabUnthrottled {
                tab_id,
                active: false,
            });
        }
        self.send(HostMsg::CloseTab { tab_id });
        if !visible_ids.is_empty() {
            self.send(HostMsg::SetVisibleTabs {
                tab_ids: visible_ids,
            });
        }
        if let Some(next_id) = next_focused {
            self.send(HostMsg::FocusTab { tab_id: next_id });
        }
        if should_schedule_idle_shutdown {
            self.schedule_idle_shutdown_if_empty();
        }
        self.wake();
    }

    /// Marks whether `tab_id` is currently open in the desktop `BrowserWorkspace` tab strip so
    /// background idle-session reapers never destroy a live tab the user still has open.
    pub fn set_tab_ui_attached(&self, tab_id: u64, attached: bool) {
        let changed = if let Ok(mut guard) = self.inner.lock() {
            if attached {
                guard.ui_attached_tabs.insert(tab_id)
            } else {
                guard.ui_attached_tabs.remove(&tab_id)
            }
        } else {
            false
        };
        if changed {
            self.bump_state_generation();
        }
    }

    /// Returns `true` if `tab_id` is attached to the desktop UI or currently visible in the pane.
    pub fn is_tab_ui_attached(&self, tab_id: u64) -> bool {
        self.inner.lock().ok().is_some_and(|g| {
            g.ui_attached_tabs.contains(&tab_id) || g.user_visible_tab == Some(tab_id)
        })
    }

    /// Returns the authoritative desktop pane viewport `((width_pt, height_pt), scale)` if
    /// `CefEngineSurface` has measured and reported its layout bounds.
    pub fn ui_viewport(&self) -> Option<((f32, f32), f32)> {
        self.inner.lock().ok().and_then(|g| g.ui_viewport)
    }

    /// Returns `true` if `tab_id` currently exists in the host's live tab table.
    pub fn is_tab_alive(&self, tab_id: u64) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|g| g.tabs.iter().any(|t| t.id == tab_id))
    }

    /// Lock-free recording of direct human interaction on `tab_id`.
    pub fn touch_tab_user_activity(&self, tab_id: u64) {
        if let Ok(map) = self.surfaces.lock() {
            if let Some(sf) = map.get(&tab_id) {
                sf.touch_user_activity();
            }
        }
    }

    /// Returns `None` if `tab_id` is currently protected from idle reaping until a host state
    /// transition (UI-attached, visible, focused, loading, or open JS dialog), or
    /// `Some(remaining_ms)` until user-activity protection expires (`0` if immediately eligible).
    pub fn tab_idle_reap_wait_ms(&self, tab_id: u64, idle_ttl: Duration) -> Option<u64> {
        let Ok(guard) = self.inner.lock() else {
            return None;
        };
        if guard.ui_attached_tabs.contains(&tab_id)
            || guard.user_visible_tab == Some(tab_id)
            || guard.focused_tab == Some(tab_id)
        {
            return None;
        }
        if let Some(tab) = guard.tabs.iter().find(|t| t.id == tab_id) {
            if tab.loading || tab.prompts.dialog.open().is_some() {
                return None;
            }
            let ttl_ms = idle_ttl.as_millis().min(u64::MAX as u128) as u64;
            if let Some(age_ms) = tab.surface.last_user_activity_age_ms() {
                if age_ms < ttl_ms {
                    return Some(ttl_ms - age_ms);
                }
            }
        }
        Some(0)
    }

    /// Returns `true` if `tab_id` must NOT be silently reaped by `BotBrowserOrchestrator`'s idle
    /// session reaper (e.g. attached to `BrowserWorkspace`, currently visible/focused, loading,
    /// showing a blocking dialog, or interacted with by the user within `idle_ttl`).
    pub fn is_tab_protected_from_idle_reap(&self, tab_id: u64, idle_ttl: Duration) -> bool {
        self.tab_idle_reap_wait_ms(tab_id, idle_ttl) != Some(0)
    }

    /// Cleanly respawns a single CEF browser tab in a fresh renderer process on the EXACT same
    /// `tab_id` (leaving all other tabs completely untouched). Works both for rescuing a hung,
    /// crashed, or stalled tab AND for resurrecting a tab that was unexpectedly closed.
    pub fn respawn_tab(&self, tab_id: u64, url_override: Option<&str>) -> bool {
        self.cancel_idle_shutdown();
        let surface = Arc::new(TabSurfaceFrame::new());
        surface.touch_user_activity();
        let (
            connected,
            target_url,
            width_pt,
            height_pt,
            scale,
            eff_zoom,
            agent_driven,
            was_unthrottled,
            should_focus,
            visible_ids,
            tab_context,
            tab_isolated,
            tab_allow_ext,
            tab_fingerprint,
        ) = {
            let Ok(mut guard) = self.inner.lock() else {
                return false;
            };
            if let Some(ref waker) = guard.waker {
                surface.set_waker(waker.clone());
            }
            let existing = guard.tabs.iter().find(|t| t.id == tab_id).cloned();
            let remembered = guard.last_known_tab_urls.get(&tab_id).cloned();
            let is_non_blank_url = |u: &str| {
                let t = u.trim();
                !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
            };
            let raw_url = url_override
                .map(str::trim)
                .filter(|u| is_non_blank_url(u))
                .map(str::to_owned)
                .or_else(|| {
                    existing
                        .as_ref()
                        .map(|t| t.url.clone())
                        .filter(|u| is_non_blank_url(u))
                })
                .or_else(|| {
                    remembered
                        .as_ref()
                        .map(|(u, _)| u.clone())
                        .filter(|u| is_non_blank_url(u))
                })
                .or_else(|| {
                    url_override
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(str::to_owned)
                });
            let raw_url = match raw_url {
                Some(u) => u,
                None if existing.is_some() => "about:blank".to_owned(),
                None => return false,
            };
            let target_url = if raw_url.eq_ignore_ascii_case("about:blank") {
                "about:blank".to_owned()
            } else {
                browser_policy::with_scheme(&raw_url)
            };
            let agent_driven = existing
                .as_ref()
                .map(|t| t.prompts.agent_driven)
                .or_else(|| remembered.as_ref().map(|(_, a)| *a))
                .unwrap_or(false);
            let tab_wire_context = guard
                .tab_wire_contexts
                .get(&tab_id)
                .cloned()
                .or_else(|| existing.as_ref().map(|t| t.context.clone()))
                .unwrap_or_default();
            let tab_redacted_context = tab_wire_context.redacted();
            let tab_isolated = existing
                .as_ref()
                .map(|t| t.isolated || t.context.is_isolated())
                .unwrap_or(false);
            let tab_allow_ext = existing
                .as_ref()
                .map(|t| t.allow_extension_pages)
                .unwrap_or(false);
            let tab_fingerprint = existing.as_ref().and_then(|t| t.fingerprint.clone());
            let ((w, h), sc) = guard
                .ui_viewport
                .or_else(|| existing.as_ref().map(|t| (t.viewport_pt, t.scale)))
                .unwrap_or(guard.last_viewport);
            let saved_zoom = existing
                .as_ref()
                .map(|t| t.zoom)
                .unwrap_or_else(|| guard.site_zoom.get(&target_url));
            let responsive_zoom = compute_responsive_narrow_zoom(w);
            let connected = guard.conn.is_some();
            let engine_unavailable = matches!(
                guard.status,
                EngineStatus::NotInstalled
                    | EngineStatus::Unsupported
                    | EngineStatus::Paused(_)
                    | EngineStatus::Failed(_)
            );
            let initial_loading = !target_url.eq_ignore_ascii_case("about:blank") && !engine_unavailable;
            let mut prompts = TabPromptState::default();
            prompts.agent_driven = agent_driven;
            let was_unthrottled = guard.unthrottled_tabs.contains(&tab_id) || agent_driven;
            if was_unthrottled {
                guard.unthrottled_tabs.insert(tab_id);
            }
            guard.tab_wire_contexts.insert(tab_id, tab_wire_context.clone());
            let mut new_tab = CefTabState {
                id: tab_id,
                url: target_url.clone(),
                title: existing
                    .as_ref()
                    .map(|t| t.title.clone())
                    .unwrap_or_default(),
                loading: initial_loading,
                audible: false,
                can_go_back: false,
                can_go_forward: false,
                zoom: saved_zoom,
                cursor: CursorKind::Default,
                load_error: None,
                favicon: existing.as_ref().and_then(|t| t.favicon.clone()),
                context: tab_redacted_context,
                inspecting: false,
                picked_element: None,
                device: existing.as_ref().and_then(|t| t.device.clone()),
                viewport_pt: (w, h),
                scale: sc,
                find: FindState::default(),
                site_info: SiteInfoState::default(),
                prompts,
                context_menu: None,
                downloads: existing
                    .as_ref()
                    .map(|t| t.downloads.clone())
                    .unwrap_or_default(),
                pending_download_saves: Vec::new(),
                unsupported_video: None,
                passkey_refused: None,
                opener_tab_id: existing.as_ref().and_then(|t| t.opener_tab_id),
                residency: TabResidency::Active,
                surface: Arc::clone(&surface),
                has_engine_tab: connected,
                sent_viewport_pt: connected.then_some((w, h, sc)),
                responsive_zoom,
                applied_zoom: 1.0,
                loading_since: initial_loading.then(Instant::now),
                recent_diagnostics: Vec::new(),
                last_recorded_history: None,
                last_reload_attempt: None,
                document: 0,
                agent_dialog: None,
                isolated: tab_isolated,
                space_id: existing.as_ref().and_then(|t| t.space_id.clone()),
                profile_id: existing.as_ref().and_then(|t| t.profile_id.clone()),
                fingerprint: tab_fingerprint.clone(),
                allow_extension_pages: tab_allow_ext,
                last_permission_prompt_blocked: None,
            };
            let eff_zoom = new_tab.effective_zoom();
            if connected {
                new_tab.applied_zoom = eff_zoom;
            }
            if let Some(slot) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                *slot = new_tab;
            } else {
                guard.tabs.push(new_tab);
            }
            guard.pending_opens.retain(|(id, _)| *id != tab_id);
            if !connected {
                guard.pending_opens.push((tab_id, target_url.clone()));
            }
            let should_focus = guard.user_visible_tab == Some(tab_id)
                || guard.focused_tab == Some(tab_id)
                || guard.user_visible_tab.is_none();
            if should_focus {
                guard.user_visible_tab = Some(tab_id);
                guard.focused_tab = Some(tab_id);
            }
            let mut visible_ids = guard.compute_visible_tab_ids();
            if connected && guard.ui_visible && !visible_ids.contains(&tab_id) {
                visible_ids.push(tab_id);
            }
            (
                connected,
                target_url,
                w,
                h,
                sc,
                eff_zoom,
                agent_driven,
                was_unthrottled,
                should_focus,
                visible_ids,
                tab_wire_context,
                tab_isolated,
                tab_allow_ext,
                tab_fingerprint,
            )
        };

        if let Ok(mut map) = self.surfaces.lock() {
            map.insert(tab_id, Arc::clone(&surface));
        }

        if connected {
            // `EngineManager::open_tab` atomically tears down any existing wedged browser on
            // `tab_id` (without emitting `TabClosed`) and creates a fresh renderer process on the
            // same `tab_id`.
            self.send(HostMsg::OpenTab {
                tab_id,
                url: target_url,
                width_pt,
                height_pt,
                scale,
                focused: should_focus,
                file_roots: Vec::new(),
                context: tab_context,
                preview: None,
                agent_driven,
                isolated: tab_isolated,
                allow_extension_pages: tab_allow_ext,
                is_popup: false,
                ext_open_request_id: None,
                fingerprint: tab_fingerprint,
            });
            if agent_driven {
                self.send(HostMsg::SetAgentDriven {
                    tab_id,
                    agent_driven: true,
                });
            }
            if was_unthrottled {
                self.send(HostMsg::SetTabUnthrottled {
                    tab_id,
                    active: true,
                });
            }
            if !visible_ids.is_empty() {
                self.send(HostMsg::SetVisibleTabs {
                    tab_ids: visible_ids,
                });
            }
            if should_focus {
                self.send(HostMsg::FocusTab { tab_id });
            }
            if (eff_zoom - 1.0).abs() > 0.005 {
                self.send(HostMsg::SetZoom {
                    tab_id,
                    factor: eff_zoom,
                });
            }
        }
        self.wake();
        true
    }

    /// Returns whether `tab_id` is currently held unthrottled for active agent automation.
    pub fn is_tab_unthrottled(&self, tab_id: u64) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|g| g.unthrottled_tabs.contains(&tab_id))
    }

    /// Keeps a tab's CEF renderer awake and painting in the background (e.g. for agent automation
    /// tabs so screenshots and live previews render even before the browser side panel is opened).
    pub fn set_tab_unthrottled(&self, tab_id: u64, active: bool) {
        let changed = if let Ok(mut guard) = self.inner.lock() {
            if active {
                guard.unthrottled_tabs.insert(tab_id)
            } else {
                guard.unthrottled_tabs.remove(&tab_id)
            }
        } else {
            true
        };
        if !changed && !active {
            return;
        }
        self.send(HostMsg::SetTabUnthrottled { tab_id, active });
        self.wake();
    }

    /// Updates whether the desktop browser split pane is visible and unoccluded. When `false`,
    /// emits an empty `SetVisibleTabs` so CEF puts user tabs into low-power hidden mode (1 FPS +
    /// `was_hidden(1)`), saving GPU and compositor CPU while the user works in chat. When `true`,
    /// synchronizes any active tab to the latest authoritative `ui_viewport` BEFORE waking it so
    /// CEF never paints a stale-aspect frame on reveal.
    pub fn set_ui_visible(&self, visible: bool) {
        let mut pre_wake_resizes: Vec<(u64, f32, f32, f32)> = Vec::new();
        let mut pre_wake_zooms: Vec<(u64, f64)> = Vec::new();
        let maybe_visible_ids = if let Ok(mut guard) = self.inner.lock() {
            if guard.ui_visible == visible {
                return;
            }
            guard.ui_visible = visible;
            let visible_ids = guard.compute_visible_tab_ids();
            if visible && guard.conn.is_some() {
                if let Some(((uw, uh), usc)) = guard.ui_viewport {
                    for &tid in &visible_ids {
                        if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tid) {
                            if tab.device.is_none() {
                                tab.viewport_pt = (uw, uh);
                                tab.scale = usc;
                                tab.responsive_zoom = compute_responsive_narrow_zoom(uw);
                            }
                            let desired_vp = (tab.viewport_pt.0, tab.viewport_pt.1, tab.scale);
                            let sent_matches = tab.sent_viewport_pt.is_some_and(|(sw, sh, ss)| {
                                (sw - desired_vp.0).abs() <= 0.5
                                    && (sh - desired_vp.1).abs() <= 0.5
                                    && (ss - desired_vp.2).abs() <= 0.01
                            });
                            if !sent_matches {
                                tab.sent_viewport_pt = Some(desired_vp);
                                pre_wake_resizes.push((tid, desired_vp.0, desired_vp.1, desired_vp.2));
                            }
                            let eff = tab.effective_zoom();
                            if (eff - tab.applied_zoom).abs() > 0.005 {
                                tab.applied_zoom = eff;
                                pre_wake_zooms.push((tid, eff));
                            }
                        }
                    }
                }
            }
            Some(visible_ids)
        } else {
            None
        };
        for (tid, w, h, s) in pre_wake_resizes {
            if !self.send(HostMsg::Resize {
                tab_id: tid,
                width_pt: w,
                height_pt: h,
                scale: s,
            }) {
                if let Ok(mut guard) = self.inner.lock() {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tid) {
                        tab.sent_viewport_pt = None;
                    }
                }
            }
        }
        if let Some(tab_ids) = maybe_visible_ids {
            self.send(HostMsg::SetVisibleTabs { tab_ids });
            for (tid, factor) in pre_wake_zooms {
                self.send(HostMsg::SetZoom { tab_id: tid, factor });
            }
            self.wake();
        }
    }

    /// Dynamically switches `tab_id` between agent-driven automation mode and human takeover mode,
    /// propagating `HostMsg::SetAgentDriven` so CEF restores or enforces agent/human gates cleanly.
    pub fn set_agent_driven(&self, tab_id: u64, agent_driven: bool) -> bool {
        let updated = {
            let Ok(mut guard) = self.inner.lock() else {
                return false;
            };
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return false;
            };
            tab.prompts.agent_driven = agent_driven;
            if agent_driven {
                guard.unthrottled_tabs.insert(tab_id);
            } else {
                guard.unthrottled_tabs.remove(&tab_id);
            }
            true
        };
        if !updated {
            return false;
        }
        self.send(HostMsg::SetAgentDriven {
            tab_id,
            agent_driven,
        });
        self.send(HostMsg::SetTabUnthrottled {
            tab_id,
            active: agent_driven,
        });
        self.wake();
        true
    }

    /// Requests Tier 2 Chromium Page Lifecycle freeze/unfreeze for a hidden tab, updating the
    /// explicit [`TabResidency`] state machine via [`step_residency`].
    pub fn freeze_tab(&self, tab_id: u64, frozen: bool) {
        let now = Instant::now();
        let send_freeze = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return;
            };
            if frozen && matches!(tab.residency, TabResidency::Active) {
                step_residency(&mut tab.residency, ResidencyEvent::BecameHidden { now });
            }
            let eff = step_residency(&mut tab.residency, ResidencyEvent::SetFrozen { frozen, now });
            eff.send_freeze.unwrap_or(frozen)
        };
        self.send(HostMsg::FreezeTab {
            tab_id,
            frozen: send_freeze,
        });
        self.wake();
    }

    /// Requests Tier 3 renderer hibernation (`HostMsg::HibernateTab`) for an idle background tab
    /// via [`step_residency`]. Refuses to hibernate currently visible, audible, dialog-blocked, or
    /// actively unthrottled tabs.
    pub fn hibernate_tab(&self, tab_id: u64) -> bool {
        let now = Instant::now();
        let should_send = {
            let Ok(mut guard) = self.inner.lock() else {
                return false;
            };
            let is_visible = guard.ui_visible
                && (guard.focused_tab == Some(tab_id) || guard.user_visible_tab == Some(tab_id));
            if is_visible || guard.unthrottled_tabs.contains(&tab_id) {
                return false;
            }
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return false;
            };
            if tab.audible || tab.prompts.dialog.open().is_some() || tab.agent_dialog.is_some() {
                return false;
            }
            if matches!(tab.residency, TabResidency::Active) {
                step_residency(&mut tab.residency, ResidencyEvent::BecameHidden { now });
            }
            let eff = step_residency(&mut tab.residency, ResidencyEvent::Hibernate { now });
            if eff.send_hibernate {
                tab.has_engine_tab = false;
                tab.sent_viewport_pt = None;
                true
            } else {
                false
            }
        };
        if should_send {
            self.send(HostMsg::HibernateTab { tab_id });
            self.wake();
        }
        should_send
    }

    /// Hibernates all idle hidden/frozen background tabs inactive for at least `idle_threshold`,
    /// returning the list of hibernated tab IDs.
    pub fn hibernate_idle_background_tabs(&self, idle_threshold: Duration) -> Vec<u64> {
        let now = Instant::now();
        let candidates: Vec<u64> = {
            let Ok(guard) = self.inner.lock() else {
                return Vec::new();
            };
            guard
                .tabs
                .iter()
                .filter(|t| {
                    let is_visible = guard.ui_visible
                        && (guard.focused_tab == Some(t.id)
                            || guard.user_visible_tab == Some(t.id));
                    !is_visible
                        && !guard.unthrottled_tabs.contains(&t.id)
                        && !t.audible
                        && t.prompts.dialog.open().is_none()
                        && t.agent_dialog.is_none()
                        && t.residency
                            .inactive_since()
                            .is_some_and(|since| now.saturating_duration_since(since) >= idle_threshold)
                })
                .map(|t| t.id)
                .collect()
        };
        let mut hibernated = Vec::new();
        for tid in candidates {
            if self.hibernate_tab(tid) {
                hibernated.push(tid);
            }
        }
        hibernated
    }

    pub fn focus_tab(&self, tab_id: u64) {
        self.touch_tab_user_activity(tab_id);
        let mut resend_resize: Option<(f32, f32, f32)> = None;
        let mut resend_zoom: Option<f64> = None;
        let mut visible_ids: Vec<u64> = Vec::new();
        let mut tab_missing_with_history = false;
        let mut wake_hibernated = false;
        if let Ok(mut guard) = self.inner.lock() {
            guard.user_visible_tab = Some(tab_id);
            guard.focused_tab = Some(tab_id);
            if let Some(fg) = guard.conn.as_ref().and_then(|c| c.frame_coalescer.as_ref()) {
                fg.0.set_priority_tab(Some(tab_id));
            }
            let now = Instant::now();
            let connected = guard.conn.is_some();
            let ui_vp = guard.ui_viewport;
            let mut found = false;
            for tab in &mut guard.tabs {
                if tab.id == tab_id {
                    found = true;
                    if tab.residency.is_hibernated() {
                        step_residency(&mut tab.residency, ResidencyEvent::BeginWake);
                        wake_hibernated = !tab.has_engine_tab;
                    } else {
                        step_residency(&mut tab.residency, ResidencyEvent::BecameAwake);
                    }
                    if tab.device.is_none() {
                        if let Some(((uw, uh), usc)) = ui_vp {
                            tab.viewport_pt = (uw, uh);
                            tab.scale = usc;
                            tab.responsive_zoom = compute_responsive_narrow_zoom(uw);
                        }
                    }
                    let desired_vp = (tab.viewport_pt.0, tab.viewport_pt.1, tab.scale);
                    let sent_matches = tab.sent_viewport_pt.is_some_and(|(sw, sh, ss)| {
                        (sw - desired_vp.0).abs() <= 0.5
                            && (sh - desired_vp.1).abs() <= 0.5
                            && (ss - desired_vp.2).abs() <= 0.01
                    });
                    if connected && !sent_matches {
                        resend_resize = Some(desired_vp);
                        tab.sent_viewport_pt = Some(desired_vp);
                    }
                    let eff = tab.effective_zoom();
                    if connected && (eff - tab.applied_zoom).abs() > 0.005 {
                        resend_zoom = Some(eff);
                        tab.applied_zoom = eff;
                    }
                } else {
                    step_residency(&mut tab.residency, ResidencyEvent::BecameHidden { now });
                }
            }
            if !found && guard.last_known_tab_urls.contains_key(&tab_id) {
                tab_missing_with_history = true;
            }
            visible_ids = guard.compute_visible_tab_ids();
            if guard.ui_visible && visible_ids.is_empty() {
                visible_ids.push(tab_id);
            }
        }
        if tab_missing_with_history || wake_hibernated {
            let _ = self.respawn_tab(tab_id, None);
            return;
        }
        // Send pending resize BEFORE waking/focusing the tab so CEF updates `view_state` prior to
        // `was_hidden(0)` and never paints a stale-aspect frame from a previous view layout.
        if let Some((w, h, s)) = resend_resize {
            if !self.send(HostMsg::Resize {
                tab_id,
                width_pt: w,
                height_pt: h,
                scale: s,
            }) {
                if let Ok(mut guard) = self.inner.lock() {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.sent_viewport_pt = None;
                    }
                }
            }
        }
        // Always mark the tab visible before focusing so `LifecycleMode::Explicit` wakes the tab
        // and triggers an immediate compositor repaint.
        self.send(HostMsg::SetVisibleTabs {
            tab_ids: visible_ids,
        });
        self.send(HostMsg::FocusTab { tab_id });
        if let Some(factor) = resend_zoom {
            self.send(HostMsg::SetZoom { tab_id, factor });
        }
        self.wake();
    }

    /// Atomically promotes `active_tab_id` to visible/focused (60 FPS, `was_hidden(0)`) while
    /// putting all `hidden_tab_ids` (pooled `N-1`/`N+1` tabs) into hidden sleep (1 FPS,
    /// `was_hidden(1)`, unfocused) without bouncing a pre-warmed tab through `Sleep -> Wake`.
    pub fn activate_pooled_tabs(&self, active_tab_id: u64, hidden_tab_ids: &[u64]) {
        self.touch_tab_user_activity(active_tab_id);
        let mut resend_resize: Option<(f32, f32, f32)> = None;
        let mut resend_zoom: Option<f64> = None;
        let mut active_was_unthrottled = false;
        let mut hidden_unthrottle_off: Vec<u64> = Vec::new();
        let mut visible_ids: Vec<u64> = Vec::new();
        let mut tab_missing_with_history = false;
        let mut wake_hibernated = false;

        if let Ok(mut guard) = self.inner.lock() {
            guard.user_visible_tab = Some(active_tab_id);
            guard.focused_tab = Some(active_tab_id);
            if let Some(fg) = guard.conn.as_ref().and_then(|c| c.frame_coalescer.as_ref()) {
                fg.0.set_priority_tab(Some(active_tab_id));
            }
            let now = Instant::now();
            let connected = guard.conn.is_some();
            let ui_vp = guard.ui_viewport;

            active_was_unthrottled = guard.unthrottled_tabs.remove(&active_tab_id);
            for &hid in hidden_tab_ids {
                if hid != active_tab_id && guard.unthrottled_tabs.remove(&hid) {
                    hidden_unthrottle_off.push(hid);
                }
            }

            let mut found = false;
            for tab in &mut guard.tabs {
                if tab.id == active_tab_id {
                    found = true;
                    if tab.residency.is_hibernated() {
                        step_residency(&mut tab.residency, ResidencyEvent::BeginWake);
                        wake_hibernated = !tab.has_engine_tab;
                    } else {
                        step_residency(&mut tab.residency, ResidencyEvent::BecameAwake);
                    }
                    if tab.device.is_none() {
                        if let Some(((uw, uh), usc)) = ui_vp {
                            tab.viewport_pt = (uw, uh);
                            tab.scale = usc;
                            tab.responsive_zoom = compute_responsive_narrow_zoom(uw);
                        }
                    }
                    let desired_vp = (tab.viewport_pt.0, tab.viewport_pt.1, tab.scale);
                    let sent_matches = tab.sent_viewport_pt.is_some_and(|(sw, sh, ss)| {
                        (sw - desired_vp.0).abs() <= 0.5
                            && (sh - desired_vp.1).abs() <= 0.5
                            && (ss - desired_vp.2).abs() <= 0.01
                    });
                    if connected && !sent_matches {
                        resend_resize = Some(desired_vp);
                        tab.sent_viewport_pt = Some(desired_vp);
                    }
                    let eff = tab.effective_zoom();
                    if connected && (eff - tab.applied_zoom).abs() > 0.005 {
                        resend_zoom = Some(eff);
                        tab.applied_zoom = eff;
                    }
                } else if hidden_tab_ids.contains(&tab.id) {
                    step_residency(&mut tab.residency, ResidencyEvent::BecameHidden { now });
                }
            }
            if !found && guard.last_known_tab_urls.contains_key(&active_tab_id) {
                tab_missing_with_history = true;
            }
            visible_ids = guard.compute_visible_tab_ids();
            if guard.ui_visible && visible_ids.is_empty() {
                visible_ids.push(active_tab_id);
            }
            visible_ids.retain(|id| *id == active_tab_id || !hidden_tab_ids.contains(id));
        }

        if tab_missing_with_history || wake_hibernated {
            for hid in hidden_unthrottle_off {
                self.send(HostMsg::SetTabUnthrottled {
                    tab_id: hid,
                    active: false,
                });
            }
            if active_was_unthrottled {
                self.send(HostMsg::SetTabUnthrottled {
                    tab_id: active_tab_id,
                    active: false,
                });
            }
            let _ = self.respawn_tab(active_tab_id, None);
            return;
        }

        if let Some((w, h, s)) = resend_resize {
            if !self.send(HostMsg::Resize {
                tab_id: active_tab_id,
                width_pt: w,
                height_pt: h,
                scale: s,
            }) {
                if let Ok(mut guard) = self.inner.lock() {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == active_tab_id) {
                        tab.sent_viewport_pt = None;
                    }
                }
            }
        }
        // Promote `active_tab_id` into `SetVisibleTabs` BEFORE clearing `unthrottled_tabs` so a
        // pre-warmed `AwakeBackground` tab transitions directly to `Visible` (`BecameVisible`)
        // without bouncing through `Sleep (was_hidden(1)) -> Wake (was_hidden(0))`.
        self.send(HostMsg::SetVisibleTabs {
            tab_ids: visible_ids,
        });
        if active_was_unthrottled {
            self.send(HostMsg::SetTabUnthrottled {
                tab_id: active_tab_id,
                active: false,
            });
        }
        for hid in hidden_unthrottle_off {
            self.send(HostMsg::SetTabUnthrottled {
                tab_id: hid,
                active: false,
            });
        }
        self.send(HostMsg::FocusTab {
            tab_id: active_tab_id,
        });
        if let Some(factor) = resend_zoom {
            self.send(HostMsg::SetZoom {
                tab_id: active_tab_id,
                factor,
            });
        }
        self.wake();
    }

    /// Releases a pre-warmed background pooled tab from `unthrottled_tabs` once its first frame
    /// has painted so CEF immediately sleeps it at 1 FPS (`was_hidden(1)`) until promoted.
    pub fn sleep_pooled_tab(&self, tab_id: u64) {
        let should_release = self.inner.lock().ok().is_some_and(|mut guard| {
            if guard.user_visible_tab == Some(tab_id) || guard.focused_tab == Some(tab_id) {
                return false;
            }
            let removed = guard.unthrottled_tabs.remove(&tab_id);
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                step_residency(
                    &mut tab.residency,
                    ResidencyEvent::BecameHidden {
                        now: Instant::now(),
                    },
                );
            }
            removed
        });
        if should_release {
            self.send(HostMsg::SetTabUnthrottled {
                tab_id,
                active: false,
            });
        }
    }

    pub fn tab(&self, tab_id: u64) -> Option<CefTabState> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.tabs.iter().find(|t| t.id == tab_id).cloned())
    }

    /// Returns a snapshot of all live tabs currently tracked by this host.
    pub fn tabs_snapshot(&self) -> Vec<CefTabState> {
        self.inner
            .lock()
            .map(|g| g.tabs.clone())
            .unwrap_or_default()
    }

    /// Returns all live tabs directly opened by `opener_tab_id`.
    pub fn child_tabs(&self, opener_tab_id: u64) -> Vec<CefTabState> {
        self.inner
            .lock()
            .map(|g| {
                g.tabs
                    .iter()
                    .filter(|t| t.opener_tab_id == Some(opener_tab_id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns the number of live tabs currently registered on this host.
    pub fn tab_count(&self) -> usize {
        self.inner.lock().map(|g| g.tabs.len()).unwrap_or(0)
    }

    /// Returns the configured Chromium `--lang` locale for this host.
    pub fn locale(&self) -> String {
        self.inner
            .lock()
            .map(|g| g.locale.clone())
            .unwrap_or_else(|_| "en-US".to_owned())
    }

    /// Rotates or suspends (`None`, fail-closed) the loopback proxy endpoint bound to
    /// `profile_id` on the running CEF engine sidecar and updates cached respawn contexts.
    pub fn set_profile_proxy(&self, profile_id: &str, proxy: Option<RemoteProxyConfig>) {
        let pid = profile_id.trim();
        if pid.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            for ctx in guard.tab_wire_contexts.values_mut() {
                if let ContextKind::FingerprintProfile {
                    profile_id: ctx_pid,
                    proxy: ctx_proxy,
                    ..
                } = ctx
                {
                    if ctx_pid == pid {
                        *ctx_proxy = proxy.clone();
                    }
                }
            }
        }
        self.send(HostMsg::SetProfileProxy {
            profile_id: pid.to_owned(),
            proxy,
        });
        self.wake();
    }

    /// Pushes a live [`browser_policy::FingerprintProfileSpec`] update (timezone/locale/geo/UA)
    /// to an already-open tab on the running CEF engine sidecar.
    pub fn update_tab_fingerprint(
        &self,
        tab_id: u64,
        fingerprint: browser_policy::FingerprintProfileSpec,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.fingerprint = Some(fingerprint.clone());
                if tab.profile_id.is_none() && !fingerprint.profile_id.trim().is_empty() {
                    tab.profile_id = Some(fingerprint.profile_id.trim().to_owned());
                }
            }
        }
        self.send(HostMsg::UpdateTabFingerprint {
            tab_id,
            fingerprint,
        });
        self.wake();
    }

    /// Returns all live tab IDs on this host bound to `profile_id` (or all tabs if this host is
    /// dedicated to a profile and the tab carries a matching `ContextKind::FingerprintProfile`).
    pub fn tab_ids_for_profile(&self, profile_id: &str) -> Vec<u64> {
        let pid = profile_id.trim();
        if pid.is_empty() {
            return Vec::new();
        }
        self.inner
            .lock()
            .map(|g| {
                g.tabs
                    .iter()
                    .filter(|t| {
                        t.profile_id.as_deref() == Some(pid)
                            || matches!(
                                &t.context,
                                ContextKind::FingerprintProfile { profile_id: p, .. } if p == pid
                            )
                    })
                    .map(|t| t.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn tab_surface(&self, tab_id: u64) -> Option<Arc<TabSurfaceFrame>> {
        self.surfaces.lock().ok().and_then(|m| m.get(&tab_id).cloned())
    }

    pub fn navigate(&self, tab_id: u64, raw_url: &str, from_address: bool) -> Result<String, String> {
        self.touch_tab_user_activity(tab_id);
        let search_engine = self.search_engine();
        let candidate = if from_address {
            resolve_address_with_search_engine(raw_url, search_engine)
        } else {
            browser_policy::with_scheme(raw_url)
        };
        let is_agent_driven = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.tabs.iter().find(|t| t.id == tab_id).map(|t| t.prompts.agent_driven))
            .unwrap_or(false);
        let refusal_code = browser_policy::refusal(&candidate, &[])
            .map(|r| r.code().to_owned())
            .or_else(|| {
                if is_agent_driven {
                    agent_hard_origin_refusal(&candidate)
                } else {
                    None
                }
            });
        if let Some(code) = refusal_code {
            let token = self.next_notice_token.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                    let origin = tab.url.clone();
                    tab.prompts.refusal = Some(RefusalNotice::new(
                        token,
                        code.clone(),
                        origin,
                        Some(raw_url.to_owned()),
                        Instant::now(),
                    ));
                }
            }
            self.wake();
            return Err(code);
        }
        let mut cancel_menu_id: Option<u64> = None;
        let mut dismiss_dialogs: Vec<(u64, bool, String)> = Vec::new();
        let mut needs_respawn = false;
        let mut visible_ids: Vec<u64> = Vec::new();
        if let Ok(mut guard) = self.inner.lock() {
            let is_connected = guard.conn.is_some();
            let mut tab_missing_engine = false;
            let mut remembered_agent = is_agent_driven;
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                let will_load = !candidate.eq_ignore_ascii_case("about:blank");
                tab.url = candidate.clone();
                tab.loading = will_load;
                tab.loading_since = will_load.then(Instant::now);
                tab.load_error = None;
                tab.last_reload_attempt = None;
                tab.passkey_refused = None;
                tab.prompts.refusal = None;
                remembered_agent = tab.prompts.agent_driven;
                if let Some(menu) = tab.context_menu.take() {
                    cancel_menu_id = Some(menu.id);
                }
                if let Some(dlg_id) = tab.prompts.dialog.open().map(|d| d.id) {
                    dismiss_dialogs = tab.prompts.dialog.answer(
                        dlg_id,
                        true,
                        String::new(),
                        false,
                        Instant::now(),
                    );
                }
                if !tab.has_engine_tab {
                    tab_missing_engine = true;
                    if is_connected {
                        needs_respawn = true;
                    }
                }
            } else {
                needs_respawn = true;
            }
            if !candidate.trim().is_empty() && !candidate.eq_ignore_ascii_case("about:blank") {
                guard.remember_tab_snapshot(tab_id, candidate.clone(), remembered_agent);
            }
            if let Some(entry) = guard.pending_opens.iter_mut().find(|(id, _)| *id == tab_id) {
                entry.1 = candidate.clone();
            } else if !is_connected && tab_missing_engine {
                guard.pending_opens.push((tab_id, candidate.clone()));
            }
            visible_ids = guard.compute_visible_tab_ids();
        }
        if needs_respawn {
            let _ = self.respawn_tab(tab_id, Some(&candidate));
            return Ok(candidate);
        }
        if let Some(menu_id) = cancel_menu_id {
            self.send(HostMsg::ContextMenuAction {
                tab_id,
                id: menu_id,
                action: None,
            });
        }
        for (did, acc, reply) in dismiss_dialogs {
            self.send(HostMsg::AnswerDialog {
                tab_id,
                id: did,
                accept: acc,
                text: reply,
            });
        }
        if visible_ids.contains(&tab_id) {
            self.send(HostMsg::SetVisibleTabs {
                tab_ids: visible_ids,
            });
        }
        self.send(HostMsg::Navigate {
            tab_id,
            url: candidate.clone(),
        });
        self.wake();
        Ok(candidate)
    }

    pub fn back(&self, tab_id: u64) {
        self.touch_tab_user_activity(tab_id);
        self.send(HostMsg::Back { tab_id });
    }

    pub fn forward(&self, tab_id: u64) {
        self.touch_tab_user_activity(tab_id);
        self.send(HostMsg::Forward { tab_id });
    }

    pub fn reload(&self, tab_id: u64, ignore_cache: bool) {
        self.reload_with_fallback(tab_id, ignore_cache, None);
    }

    /// Reloads `tab_id`, recovering cleanly to `fallback_url` (or the tab's last known non-blank
    /// URL) whenever the tab is stuck on `about:blank`, refused, crashed, stalled, or dead.
    pub fn reload_with_fallback(
        &self,
        tab_id: u64,
        ignore_cache: bool,
        fallback_url: Option<&str>,
    ) {
        self.touch_tab_user_activity(tab_id);
        let clean_fallback = fallback_url
            .map(str::trim)
            .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"))
            .map(ToString::to_string);
        let mut cancel_menu_id: Option<u64> = None;
        let mut dismiss_dialogs: Vec<(u64, bool, String)> = Vec::new();
        let mut should_respawn = false;
        let mut navigate_blank_to: Option<String> = None;
        let mut respawn_url: Option<String> = clean_fallback.clone();
        let mut visible_ids: Vec<u64> = Vec::new();
        if let Ok(mut guard) = self.inner.lock() {
            let is_connected = guard.conn.is_some();
            let remembered_non_blank = guard
                .last_known_tab_urls
                .get(&tab_id)
                .map(|(u, _)| u.clone())
                .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("about:blank"));
            if respawn_url.is_none() {
                respawn_url = remembered_non_blank.clone();
            }
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                let frame_count = tab.surface.frame_count();
                let frame_age_ms = tab.surface.last_frame_age_ms();
                let crash_error = tab.load_error.as_deref().is_some_and(|e| {
                    let low = e.to_ascii_lowercase();
                    low.contains("page_crashed")
                        || low.contains("crashed")
                        || low.contains("terminated")
                });
                let stalled_loading = tab.loading
                    && tab
                        .loading_since
                        .is_some_and(|s| s.elapsed() >= Duration::from_secs(6))
                    && (frame_count == 0 || frame_age_ms.unwrap_or(u64::MAX) >= 4_000);
                let repeated_stalled_reload = tab
                    .last_reload_attempt
                    .is_some_and(|(at, prev_frames)| {
                        at.elapsed() <= Duration::from_secs(12) && frame_count == prev_frames
                    });
                let unpainted_non_blank = !tab.loading
                    && frame_count == 0
                    && !tab.is_blank()
                    && is_connected;
                let blank_with_recovery = tab.is_blank() && respawn_url.is_some();
                if (!tab.has_engine_tab && is_connected)
                    || crash_error
                    || stalled_loading
                    || repeated_stalled_reload
                    || unpainted_non_blank
                {
                    should_respawn = true;
                } else if blank_with_recovery {
                    navigate_blank_to = respawn_url.clone();
                } else {
                    tab.load_error = None;
                    tab.passkey_refused = None;
                    tab.prompts.refusal = None;
                    tab.loading = true;
                    tab.loading_since = Some(Instant::now());
                    tab.last_reload_attempt = Some((Instant::now(), frame_count));
                    if let Some(menu) = tab.context_menu.take() {
                        cancel_menu_id = Some(menu.id);
                    }
                    if let Some(dlg_id) = tab.prompts.dialog.open().map(|d| d.id) {
                        dismiss_dialogs = tab.prompts.dialog.answer(
                            dlg_id,
                            true,
                            String::new(),
                            false,
                            Instant::now(),
                        );
                    }
                }
            } else {
                // Tab was unexpectedly closed (e.g. engine crash/reaper) — resurrect cleanly.
                should_respawn = true;
            }
            visible_ids = guard.compute_visible_tab_ids();
        }
        if should_respawn {
            let _ = self.respawn_tab(tab_id, respawn_url.as_deref());
            return;
        }
        if let Some(url) = navigate_blank_to {
            let _ = self.navigate(tab_id, &url, false);
            return;
        }
        if let Some(menu_id) = cancel_menu_id {
            self.send(HostMsg::ContextMenuAction {
                tab_id,
                id: menu_id,
                action: None,
            });
        }
        for (did, acc, reply) in dismiss_dialogs {
            self.send(HostMsg::AnswerDialog {
                tab_id,
                id: did,
                accept: acc,
                text: reply,
            });
        }
        if visible_ids.contains(&tab_id) {
            self.send(HostMsg::SetVisibleTabs {
                tab_ids: visible_ids,
            });
            self.send(HostMsg::FocusTab { tab_id });
        }
        self.send(HostMsg::Reload {
            tab_id,
            ignore_cache,
        });
        self.wake();
    }

    pub fn stop(&self, tab_id: u64) {
        self.touch_tab_user_activity(tab_id);
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.loading = false;
                tab.loading_since = None;
            }
        }
        self.send(HostMsg::Stop { tab_id });
        self.wake();
    }

    pub fn set_zoom(&self, tab_id: u64, factor: f64) -> f64 {
        let clamped = clamp_zoom(factor);
        let mut wire_zoom = clamped;
        if let Ok(mut guard) = self.inner.lock() {
            let url = guard
                .tabs
                .iter_mut()
                .find(|t| t.id == tab_id)
                .map(|t| {
                    t.zoom = clamped;
                    wire_zoom = t.effective_zoom();
                    t.applied_zoom = wire_zoom;
                    t.url.clone()
                });
            if let Some(u) = url {
                guard.site_zoom.set(&u, clamped);
            }
        }
        self.send(HostMsg::SetZoom {
            tab_id,
            factor: wire_zoom,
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
        self.resize_inner(tab_id, width_pt, height_pt, scale, false, false);
    }

    /// Resizes `tab_id` from the authoritative desktop GPUI surface (`CefEngineSurface`).
    /// Updates `ui_viewport` so all newly opened / popup / respawned desktop tabs launch directly
    /// at the real split-pane size without flashing as a `1280x800` floating window. When
    /// `force == true`, bypasses `sent_viewport_pt` deduplication and re-sends `SetVisibleTabs` +
    /// `Resize` to repair a drifted or dropped-frame viewport.
    pub fn resize_from_ui(
        &self,
        tab_id: u64,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        force: bool,
    ) {
        self.resize_inner(tab_id, width_pt, height_pt, scale, true, force);
    }

    fn resize_inner(
        &self,
        tab_id: u64,
        width_pt: f32,
        height_pt: f32,
        scale: f32,
        from_ui: bool,
        force: bool,
    ) {
        let w = width_pt.max(1.0);
        let h = height_pt.max(1.0);
        let s = scale.clamp(1.0, 4.0);
        let (should_send_resize, should_send_nudge, new_wire_zoom, wake_visible_ids) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if from_ui {
                guard.ui_viewport = Some(((w, h), s));
                guard.ui_attached_tabs.insert(tab_id);
                guard.last_viewport = ((w, h), s);
            } else if guard.ui_viewport.is_none() {
                guard.last_viewport = ((w, h), s);
            }
            let connected = guard.conn.is_some();
            let visible_ids = if force && connected {
                let mut ids = guard.compute_visible_tab_ids();
                if from_ui
                    && guard.ui_visible
                    && !ids.contains(&tab_id)
                    && guard.tabs.iter().any(|t| t.id == tab_id && t.has_engine_tab)
                {
                    ids.push(tab_id);
                }
                ids
            } else {
                Vec::new()
            };
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.viewport_pt = (w, h);
                tab.scale = s;
                tab.responsive_zoom = compute_responsive_narrow_zoom(w);
                let prev_sent_matched = tab.sent_viewport_pt.is_some_and(|(sw, sh, ss)| {
                    (sw - w).abs() <= 0.5 && (sh - h).abs() <= 0.5 && (ss - s).abs() <= 0.01
                });
                let send_resize = connected && (force || !prev_sent_matched);
                let send_nudge = connected && force && prev_sent_matched;
                if send_resize {
                    tab.sent_viewport_pt = Some((w, h, s));
                }
                let eff = tab.effective_zoom();
                let zoom_update = if connected && (eff - tab.applied_zoom).abs() > 0.005 {
                    tab.applied_zoom = eff;
                    Some(eff)
                } else {
                    None
                };
                (send_resize, send_nudge, zoom_update, visible_ids)
            } else {
                (false, false, None, Vec::new())
            }
        };
        if force && wake_visible_ids.contains(&tab_id) {
            self.send(HostMsg::SetVisibleTabs {
                tab_ids: wake_visible_ids,
            });
        }
        if should_send_nudge {
            // Break Chromium's same-rect `CefRenderWidgetHostViewOSR::WasResized()` early return
            // even against older sidecar binaries by sending a 1pt width nudge immediately prior
            // to the exact target resize.
            let nudge_w = if w > 2.0 { w - 1.0 } else { w + 1.0 };
            let _ = self.send(HostMsg::Resize {
                tab_id,
                width_pt: nudge_w,
                height_pt: h,
                scale: s,
            });
        }
        if should_send_resize {
            if !self.send(HostMsg::Resize {
                tab_id,
                width_pt: w,
                height_pt: h,
                scale: s,
            }) {
                if let Ok(mut guard) = self.inner.lock() {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.sent_viewport_pt = None;
                    }
                }
            }
        }
        if let Some(factor) = new_wire_zoom {
            self.send(HostMsg::SetZoom { tab_id, factor });
        }
    }

    pub fn set_device_emulation(&self, tab_id: u64, device: Option<Device>) {
        let (emulate_scale, wire_zoom) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let ui_area = guard
                .ui_viewport
                .map(|((w, h), _)| [w, h])
                .unwrap_or([guard.last_viewport.0 .0, guard.last_viewport.0 .1]);
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.device = device.clone();
                let area = [tab.viewport_pt.0, tab.viewport_pt.1];
                let fit_scale = device
                    .as_ref()
                    .map(|d| d.fit(area))
                    .unwrap_or(1.0);
                let eff = tab.effective_zoom();
                let zoom_upd = if (eff - tab.applied_zoom).abs() > 0.005 {
                    tab.applied_zoom = eff;
                    Some(eff)
                } else {
                    None
                };
                (fit_scale, zoom_upd)
            } else {
                let fit_scale = device
                    .as_ref()
                    .map(|d| d.fit(ui_area))
                    .unwrap_or(1.0);
                (fit_scale, None)
            }
        };
        self.send(HostMsg::Emulate {
            tab_id,
            device,
            scale: emulate_scale,
        });
        if let Some(factor) = wire_zoom {
            self.send(HostMsg::SetZoom { tab_id, factor });
        }
        self.wake();
    }

    pub fn send_mouse_move(&self, tab_id: u64, x: f32, y: f32, mods: u8, leave: bool) {
        if !leave {
            self.touch_tab_user_activity(tab_id);
        }
        self.send(HostMsg::MouseMove {
            tab_id,
            x,
            y,
            mods,
            leave,
        });
    }

    fn cancel_orphaned_context_menu(&self, tab_id: u64) {
        let orphaned_menu_id = self.inner.lock().ok().and_then(|mut g| {
            g.tabs
                .iter_mut()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.context_menu.take())
                .map(|m| m.id)
        });
        if let Some(menu_id) = orphaned_menu_id {
            self.send(HostMsg::ContextMenuAction {
                tab_id,
                id: menu_id,
                action: None,
            });
            self.wake();
        }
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
        self.touch_tab_user_activity(tab_id);
        if !up && button != PointerBtn::Secondary {
            self.cancel_orphaned_context_menu(tab_id);
        }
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
        self.touch_tab_user_activity(tab_id);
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
        self.touch_tab_user_activity(tab_id);
        if down && named.as_deref() == Some("Escape") {
            self.cancel_orphaned_context_menu(tab_id);
        }
        self.send(HostMsg::Key {
            tab_id,
            down,
            text,
            named,
            mods,
        });
    }

    pub fn send_ime(&self, tab_id: u64, commit: Option<String>, preedit: Option<String>) {
        self.send_ime_with_selection(tab_id, commit, preedit, None);
    }

    pub fn send_ime_with_selection(
        &self,
        tab_id: u64,
        commit: Option<String>,
        preedit: Option<String>,
        selection: Option<(u32, u32)>,
    ) {
        self.touch_tab_user_activity(tab_id);
        self.send(HostMsg::Ime {
            tab_id,
            commit,
            preedit,
            selection_start: selection.map(|(s, _)| s),
            selection_end: selection.map(|(_, e)| e),
        });
    }

    pub fn copy_selection(&self, tab_id: u64, cut: bool) {
        self.touch_tab_user_activity(tab_id);
        self.send(HostMsg::CopySelection { tab_id, cut });
    }

    pub fn paste_text(&self, tab_id: u64, text: String) {
        self.touch_tab_user_activity(tab_id);
        self.send(HostMsg::PasteText { tab_id, text });
    }

    pub fn edit_cmd(&self, tab_id: u64, cmd: impl Into<String>) {
        self.touch_tab_user_activity(tab_id);
        self.send(HostMsg::EditCmd {
            tab_id,
            cmd: cmd.into(),
        });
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

    pub fn highlight_node(&self, tab_id: u64, backend_node_id: Option<i64>) {
        self.send(HostMsg::HighlightNode {
            tab_id,
            backend_node_id,
        });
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

    pub fn downloads_dir(&self) -> PathBuf {
        self.inner
            .lock()
            .map(|g| g.downloads_dir.clone())
            .unwrap_or_default()
    }

    pub fn set_downloads_dir(&self, dir: PathBuf) {
        if let Ok(mut guard) = self.inner.lock() {
            if !dir.as_os_str().is_empty() && !path_is_inside(&dir, &guard.profile_dir) {
                guard.downloads_dir = dir;
            }
        }
        self.wake();
    }

    pub fn recent_downloads(&self) -> Vec<DownloadFile> {
        self.inner
            .lock()
            .map(|g| g.recent_downloads.clone())
            .unwrap_or_default()
    }

    /// Returns downloads recorded on `tab_id`.
    pub fn tab_downloads(&self, tab_id: u64) -> Vec<DownloadFile> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.tabs.iter().find(|t| t.id == tab_id).map(|t| t.downloads.clone()))
            .unwrap_or_default()
    }

    /// Returns downloads recorded on `tab_id` or any adopted popup tab opened by `tab_id`.
    pub fn tab_or_child_downloads(&self, tab_id: u64) -> Vec<DownloadFile> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for tab in &guard.tabs {
            if tab.id == tab_id || tab.opener_tab_id == Some(tab_id) {
                for dl in &tab.downloads {
                    if !out.iter().any(|existing: &DownloadFile| existing.id == dl.id) {
                        out.push(dl.clone());
                    }
                }
            }
        }
        out
    }

    pub fn clear_completed_downloads(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard
                .recent_downloads
                .retain(|d| d.state == DownloadState::Pending);
            for tab in &mut guard.tabs {
                tab.downloads
                    .retain(|d| d.state == DownloadState::Pending);
            }
        }
        self.wake();
    }

    /// Resolves a held executable download confirmation (`approve == true` saves into
    /// `downloads_dir` with a collision-safe filename; `false` cancels the download in CEF).
    pub fn answer_download_save(&self, tab_id: u64, id: u64, approve: bool) {
        let path_opt = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            let downloads_dir = guard.downloads_dir.clone();
            let profile_dir = guard.profile_dir.clone();
            let pending = guard
                .tabs
                .iter_mut()
                .find(|t| t.id == tab_id)
                .and_then(|tab| {
                    let pos = tab.pending_download_saves.iter().position(|p| p.id == id)?;
                    Some(tab.pending_download_saves.remove(pos))
                });
            let Some(pending) = pending else {
                return;
            };
            if approve {
                allocate_unique_download_path(&downloads_dir, &profile_dir, &pending.name)
                    .and_then(|p| p.to_str().map(str::to_owned))
            } else {
                None
            }
        };
        self.send(HostMsg::AnswerDownloadSave {
            tab_id,
            id,
            path: path_opt,
        });
        self.wake();
    }

    /// Triggers an authenticated browser download for `url` (typically an MP4 video that
    /// minimal CEF cannot decode inline). When `auto_open` is true, the desktop UI opens the
    /// downloaded file in the OS native video player once it finishes.
    pub fn start_video_download(
        &self,
        tab_id: u64,
        url: impl Into<String>,
        filename: Option<String>,
        auto_open: bool,
    ) {
        let url = url.into();
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        self.send(HostMsg::StartDownload {
            tab_id,
            url: trimmed.to_owned(),
            filename,
            auto_open,
            agent_download: false,
        });
        self.wake();
    }

    /// Triggers an authenticated agent browser download for `url` into the tab's agent staging
    /// directory / bound [`SessionSandbox`] without auto-opening in an external OS viewer.
    pub fn start_agent_download(&self, tab_id: u64, url: String, filename: Option<String>) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        self.send(HostMsg::StartDownload {
            tab_id,
            url: trimmed.to_owned(),
            filename,
            auto_open: false,
            agent_download: true,
        });
        self.wake();
    }

    /// Returns any currently reported unsupported-video diagnostic for `tab_id` mapped into the
    /// cross-crate [`crate::types::BrowserUnsupportedVideoInfo`] snapshot contract.
    pub fn tab_unsupported_video(
        &self,
        tab_id: u64,
    ) -> Option<crate::types::BrowserUnsupportedVideoInfo> {
        let guard = self.inner.lock().ok()?;
        let uv = guard
            .tabs
            .iter()
            .find(|t| t.id == tab_id)?
            .unsupported_video
            .as_ref()?;
        let codec_hint = if !uv.mime.trim().is_empty() {
            uv.mime.trim().to_owned()
        } else {
            "video/mp4 (H.264/AAC)".to_owned()
        };
        let reason = if !uv.filename.trim().is_empty() {
            format!(
                "Embedded Chromium engine lacks proprietary H.264/AAC codecs to decode '{}' inline; download via browser_download or switch to native playback",
                uv.filename.trim()
            )
        } else {
            "Embedded Chromium engine lacks proprietary H.264/AAC codecs to decode this video inline; download via browser_download or switch to native playback"
                .to_owned()
        };
        Some(crate::types::BrowserUnsupportedVideoInfo {
            src: uv.src.clone(),
            page_url: uv.page_url.clone(),
            codec_hint,
            reason,
        })
    }

    pub fn dismiss_unsupported_video(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.unsupported_video = None;
            }
        }
        self.wake();
    }

    pub fn dismiss_passkey_refused(&self, tab_id: u64) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.passkey_refused = None;
            }
        }
        self.wake();
    }

    /// Configures whether the host desktop app can fulfill macOS WebAuthn / Passkey requests
    /// natively via `AuthenticationServices` (advertised in `HostMsg::Hello`).
    pub fn set_host_passkeys(&self, enabled: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.host_passkeys = enabled;
        }
    }

    pub fn host_passkeys(&self) -> bool {
        self.inner.lock().map(|g| g.host_passkeys).unwrap_or(false)
    }

    pub fn is_ui_visible(&self) -> bool {
        self.inner.lock().map(|g| g.ui_visible).unwrap_or(false)
    }

    pub fn answer_passkey(
        &self,
        tab_id: u64,
        request_id: u64,
        ok: bool,
        credential_json: Option<String>,
        error_name: Option<String>,
        error_message: Option<String>,
    ) {
        self.send(HostMsg::AnswerPasskey {
            tab_id,
            request_id,
            ok,
            credential_json,
            error_name,
            error_message,
        });
        self.wake();
    }

    /// Configures whether the host desktop app presents native OS file open/save dialogs on behalf
    /// of this windowless CEF sidecar (advertised in `HostMsg::Hello`).
    pub fn set_host_file_dialogs(&self, enabled: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.host_file_dialogs = enabled;
        }
    }

    pub fn host_file_dialogs(&self) -> bool {
        self.inner.lock().map(|g| g.host_file_dialogs).unwrap_or(false)
    }

    /// Sends the host desktop app's native file picker result (`None` or empty cancels) back to CEF.
    pub fn answer_file_dialog(&self, tab_id: u64, id: u64, paths: Option<Vec<String>>) {
        self.send(HostMsg::AnswerFileDialog { tab_id, id, paths });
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
        self.history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.recent(limit)))
            .unwrap_or_default()
    }

    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
    ) -> Vec<crate::engine::history::HistoryVisit> {
        self.history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.search(query, limit)))
            .unwrap_or_default()
    }

    pub fn forget_history(&self, url: &str) -> bool {
        let removed = self
            .history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.forget(url)))
            .unwrap_or(false);
        if removed {
            self.wake();
        }
        removed
    }

    pub fn clear_history(&self) -> bool {
        let cleared = self
            .history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.clear_all()))
            .unwrap_or(false);
        if cleared {
            self.wake();
        }
        cleared
    }

    pub fn history_count(&self) -> usize {
        self.history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.count()))
            .unwrap_or(0)
    }

    /// Records a visited web page into persistent `browser-history.sqlite` (used by both CEF and
    /// macOS native `WKWebView` / `RustCdp` tabs so browsing history persists and syncs uniformly).
    pub fn record_history(&self, url: &str, title: &str, favicon: Option<&str>) {
        if let Ok(hist_guard) = self.history.lock() {
            if let Some(ref hist) = *hist_guard {
                hist.record(url, title, favicon);
            }
        }
    }

    /// Exports persistent history visits, deletion tombstones, and `cleared_before_ms` for cloud sync.
    pub fn export_history_for_sync(&self, max_entries: usize) -> crate::browser_sync::BrowserHistorySyncPayload {
        let (visits, deleted_urls, cleared_before_ms) = self
            .history
            .lock()
            .ok()
            .and_then(|h| h.as_ref().map(|s| s.export_for_sync(max_entries)))
            .unwrap_or_default();
        crate::browser_sync::BrowserHistorySyncPayload {
            schema_version: crate::browser_sync::BROWSER_SYNC_SCHEMA_VERSION,
            visits,
            deleted_urls,
            cleared_before_ms,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// Merges a cloud-synced history payload into persistent `browser-history.sqlite`.
    pub fn merge_history_from_sync(
        &self,
        payload: &crate::browser_sync::BrowserHistorySyncPayload,
    ) -> usize {
        let changed = self
            .history
            .lock()
            .ok()
            .and_then(|h| {
                h.as_ref().map(|s| {
                    s.merge_from_sync(
                        &payload.visits,
                        &payload.deleted_urls,
                        payload.cleared_before_ms,
                    )
                })
            })
            .unwrap_or(0);
        if changed > 0 {
            self.wake();
        }
        changed
    }

    /// Lists all active (non-deleted) bookmarks ordered newest-first.
    pub fn list_bookmarks(&self) -> Vec<BrowserBookmark> {
        self.bookmarks
            .lock()
            .ok()
            .map(|b| b.list())
            .unwrap_or_default()
    }

    pub fn bookmark_count(&self) -> usize {
        self.bookmarks
            .lock()
            .ok()
            .map(|b| b.count())
            .unwrap_or(0)
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks
            .lock()
            .ok()
            .is_some_and(|b| b.is_bookmarked(url))
    }

    pub fn toggle_bookmark(
        &self,
        url: &str,
        title: &str,
        favicon: Option<&str>,
    ) -> Option<(bool, BrowserBookmark)> {
        let res = self
            .bookmarks
            .lock()
            .ok()
            .and_then(|mut b| b.toggle(url, title, favicon));
        if res.is_some() {
            self.wake();
        }
        res
    }

    pub fn upsert_bookmark(
        &self,
        url: &str,
        title: &str,
        folder: &str,
        favicon: Option<&str>,
    ) -> Option<BrowserBookmark> {
        let res = self
            .bookmarks
            .lock()
            .ok()
            .and_then(|mut b| b.upsert(url, title, folder, favicon));
        if res.is_some() {
            self.wake();
        }
        res
    }

    pub fn remove_bookmark_by_url(&self, url: &str) -> bool {
        let removed = self
            .bookmarks
            .lock()
            .ok()
            .is_some_and(|mut b| b.remove_by_url(url));
        if removed {
            self.wake();
        }
        removed
    }

    pub fn export_bookmarks_for_sync(&self) -> crate::browser_sync::BrowserBookmarksSyncPayload {
        let bookmarks = self
            .bookmarks
            .lock()
            .ok()
            .map(|b| b.export_all_for_sync())
            .unwrap_or_default();
        crate::browser_sync::BrowserBookmarksSyncPayload {
            schema_version: crate::browser_sync::BROWSER_SYNC_SCHEMA_VERSION,
            bookmarks,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    pub fn merge_bookmarks_from_sync(
        &self,
        payload: &crate::browser_sync::BrowserBookmarksSyncPayload,
    ) -> usize {
        let changed = self
            .bookmarks
            .lock()
            .ok()
            .map(|mut b| b.merge_from_sync(&payload.bookmarks))
            .unwrap_or(0);
        if changed > 0 {
            self.wake();
        }
        changed
    }

    pub fn export_site_zoom_for_sync(&self) -> std::collections::BTreeMap<String, f64> {
        self.inner
            .lock()
            .ok()
            .map(|g| g.site_zoom.export_all())
            .unwrap_or_default()
    }

    pub fn merge_site_zoom_from_sync(
        &self,
        remote: &std::collections::BTreeMap<String, f64>,
    ) -> usize {
        let changed = self
            .inner
            .lock()
            .ok()
            .map(|mut g| g.site_zoom.merge_from_sync(remote))
            .unwrap_or(0);
        if changed > 0 {
            self.wake();
        }
        changed
    }

    pub fn merge_site_permissions_from_sync(&self, remote: &[SiteDecision]) -> usize {
        let (changed, sync_entries) = {
            let Ok(mut guard) = self.inner.lock() else {
                return 0;
            };
            let changed = guard.site_permissions.merge_from_sync(remote);
            let entries = if changed > 0 && guard.caps.permission_sync && guard.conn.is_some() {
                Some(
                    guard
                        .site_permissions
                        .list()
                        .iter()
                        .map(|d| SitePermissionEntry {
                            origin: d.origin.clone(),
                            kind: d.permission,
                            allow: d.setting == SiteSetting::Allow,
                        })
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            };
            (changed, entries)
        };
        if let Some(entries) = sync_entries {
            self.send(HostMsg::SyncSitePermissions { entries });
        }
        if changed > 0 {
            self.wake();
        }
        changed
    }

    /// Snapshots an external browser's history SQLite DB off-lock and records visits into Fabushi's history.
    pub fn import_history_from_browser_profile(
        &self,
        profile: &DetectedBrowserProfile,
        engine: ExternalBrowserEngine,
        limit: usize,
    ) -> Result<usize, String> {
        let items = read_history_from_profile(profile, engine, limit)?;
        let count = items.len();
        if count > 0 {
            if let Ok(hist_guard) = self.history.lock() {
                if let Some(ref hist) = *hist_guard {
                    for (url, title) in items {
                        hist.record(&url, &title, None);
                    }
                }
            }
            self.wake();
        }
        Ok(count)
    }

    pub fn list_all_site_permissions(&self) -> Vec<SiteDecision> {
        self.inner
            .lock()
            .ok()
            .map(|g| g.site_permissions.list().to_vec())
            .unwrap_or_default()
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

    pub fn set_site_permission(&self, origin: &str, kind: PermissionKind, setting: SiteSetting) {
        let sync_entries = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            guard
                .site_permissions
                .set(origin.to_owned(), kind, setting);
            if guard.caps.permission_sync && guard.conn.is_some() {
                Some(
                    guard
                        .site_permissions
                        .list()
                        .iter()
                        .map(|d| SitePermissionEntry {
                            origin: d.origin.clone(),
                            kind: d.permission,
                            allow: d.setting == SiteSetting::Allow,
                        })
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            }
        };
        if let Some(entries) = sync_entries {
            self.send(HostMsg::SyncSitePermissions { entries });
        }
        self.wake();
    }

    pub fn remove_site_permission(&self, origin: &str, kind: PermissionKind) {
        self.reset_site_permission(origin, kind);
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

    /// Force-dismisses any active JS dialog (`alert`/`confirm`/`prompt`) on `tab_id` for bot self-healing,
    /// handling both host-prompted `prompts.dialog` and CDP-held `agent_dialog`.
    pub fn dismiss_active_dialog(&self, tab_id: u64) -> bool {
        enum DismissAction {
            PromptReplies(Vec<(u64, bool, String)>),
            AgentCdp { use_typed: bool },
            None,
        }
        let action = {
            let Ok(mut guard) = self.inner.lock() else {
                return false;
            };
            let use_typed = guard.caps.agent_tools;
            let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return false;
            };
            if let Some(id) = tab.prompts.dialog.open().map(|d| d.id) {
                let replies =
                    tab.prompts
                        .dialog
                        .answer(id, false, String::new(), true, Instant::now());
                if !replies.is_empty() {
                    DismissAction::PromptReplies(replies)
                } else {
                    DismissAction::None
                }
            } else if tab.agent_dialog.take().is_some() {
                DismissAction::AgentCdp { use_typed }
            } else {
                DismissAction::None
            }
        };
        match action {
            DismissAction::PromptReplies(replies) => {
                for (did, acc, reply) in replies {
                    self.send(HostMsg::AnswerDialog {
                        tab_id,
                        id: did,
                        accept: acc,
                        text: reply,
                    });
                }
                self.wake();
                true
            }
            DismissAction::AgentCdp { use_typed } => {
                let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
                let params = serde_json::json!({ "accept": false });
                if use_typed {
                    self.send(HostMsg::TypedCdpCall {
                        tab_id,
                        request_id,
                        method: "Page.handleJavaScriptDialog".to_owned(),
                        params,
                        session_id: None,
                        frame_id: None,
                    });
                } else {
                    self.send(HostMsg::CdpCall {
                        tab_id,
                        request_id,
                        method: "Page.handleJavaScriptDialog".to_owned(),
                        params,
                        session_id: None,
                    });
                }
                self.wake();
                true
            }
            DismissAction::None => false,
        }
    }

    /// Async variant of [`Self::dismiss_active_dialog`] that awaits CDP confirmation when
    /// dismissing a CDP-held `agent_dialog` on a live engine connection.
    pub async fn dismiss_active_dialog_async(&self, tab_id: u64) -> Result<bool, String> {
        let has_prompt = self
            .inner
            .lock()
            .ok()
            .and_then(|g| {
                g.tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .map(|t| (t.prompts.dialog.open().is_some(), t.agent_dialog.is_some(), g.conn.is_some()))
            })
            .unwrap_or((false, false, false));
        match has_prompt {
            (true, _, _) => Ok(self.dismiss_active_dialog(tab_id)),
            (false, true, true) => {
                self.send_cdp_async(
                    tab_id,
                    "Page.handleJavaScriptDialog",
                    serde_json::json!({ "accept": false }),
                )
                .await?;
                if let Ok(mut guard) = self.inner.lock() {
                    if let Some(tab) = guard.tabs.iter_mut().find(|t| t.id == tab_id) {
                        tab.agent_dialog = None;
                    }
                }
                self.wake();
                Ok(true)
            }
            (false, true, false) => Ok(self.dismiss_active_dialog(tab_id)),
            (false, false, _) => Ok(false),
        }
    }

    /// Registers a pending request with an RAII cancellation guard, dispatches `msg`, and awaits
    /// the correlated oneshot response with bounded `timeout`.
    ///
    /// Dropping or cancelling the returned future mid-flight automatically removes `request_id`
    /// from `pending_requests`, eliminating map leaks on caller cancellation or `tokio::select!`.
    async fn send_rpc_request<T>(
        &self,
        op_name: &str,
        timeout: Duration,
        track_cdp_timeout: bool,
        build_pending: impl FnOnce(oneshot::Sender<Result<T, String>>) -> PendingRequest,
        build_msg: impl FnOnce(u64) -> HostMsg,
    ) -> Result<T, String> {
        struct PendingRequestGuard<'a> {
            inner: &'a Mutex<InnerState>,
            request_id: u64,
            armed: bool,
        }
        impl Drop for PendingRequestGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    if let Ok(mut g) = self.inner.lock() {
                        g.pending_requests.remove(&self.request_id);
                    }
                }
            }
        }

        let started = Instant::now();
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
            guard.pending_requests.insert(request_id, build_pending(tx));
        }
        let mut req_guard = PendingRequestGuard {
            inner: &self.inner,
            request_id,
            armed: true,
        };

        if !self.send(build_msg(request_id)) {
            tracing::warn!(
                phase = "engine_rpc_send",
                op = op_name,
                request_id,
                "failed enqueueing IPC request to CEF browser engine"
            );
            return Err(format!("failed sending {op_name} to CEF browser engine"));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => {
                req_guard.armed = false;
                if track_cdp_timeout {
                    if let Ok(mut g) = self.inner.lock() {
                        g.consecutive_cdp_timeouts = 0;
                    }
                }
                res
            }
            Ok(Err(_)) => {
                req_guard.armed = false;
                tracing::warn!(
                    phase = "engine_rpc_channel_closed",
                    op = op_name,
                    request_id,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "CEF engine RPC response channel closed before reply"
                );
                Err(format!("{op_name} response channel closed"))
            }
            Err(_) => {
                let consecutive = if track_cdp_timeout {
                    self.inner
                        .lock()
                        .map(|mut g| {
                            g.pending_requests.remove(&request_id);
                            g.consecutive_cdp_timeouts =
                                g.consecutive_cdp_timeouts.saturating_add(1);
                            g.consecutive_cdp_timeouts
                        })
                        .unwrap_or(0)
                } else {
                    0
                };
                if track_cdp_timeout {
                    req_guard.armed = false;
                }
                tracing::warn!(
                    phase = "engine_rpc_timeout",
                    op = op_name,
                    request_id,
                    timeout_ms = timeout.as_millis() as u64,
                    consecutive_cdp_timeouts = consecutive,
                    "CEF engine RPC timed out"
                );
                Err(format!(
                    "{op_name} timed out after {}ms",
                    timeout.as_millis()
                ))
            }
        }
    }

    /// Sends a lightweight Ping heartbeat to the CEF main thread and awaits Pong within `timeout`.
    pub async fn ping_async(&self, timeout: Duration) -> Result<(usize, usize), String> {
        self.send_rpc_request(
            "CEF engine Ping",
            timeout,
            false,
            PendingRequest::Ping,
            |request_id| HostMsg::Ping { request_id },
        )
        .await
    }

    /// Restarts the browser engine sidecar and waits up to 15s for it to become Ready again.
    pub async fn restart_engine_async(self: &Arc<Self>) -> Result<(), String> {
        let mut state_rx = self.subscribe_state();
        self.restart_engine();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let _ = state_rx.borrow_and_update();
            let status = self.status();
            if status.is_ready() {
                return Ok(());
            }
            if let EngineStatus::Failed(ref failure) = status {
                return Err(format!(
                    "browser engine restart failed: {}",
                    failure.describe_full(false)
                ));
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            if !matches!(
                tokio::time::timeout(rem, state_rx.changed()).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
        Err("browser engine restart timed out after 15s".to_string())
    }

    /// Evaluates lock-free/non-blocking health of `tab_id` from host state, surface frames,
    /// renderer crash status, blocking dialogs, and CDP timeout counters.
    pub fn tab_health(&self, tab_id: u64) -> BrowserHealthReport {
        let Ok(guard) = self.inner.lock() else {
            return BrowserHealthReport {
                healthy: false,
                state: BrowserHealthState::EngineDisconnected,
                backend: BrowserBackendKind::CefEngine,
                url: String::new(),
                title: String::new(),
                loading: false,
                loading_ms: None,
                frame_age_ms: None,
                frame_count: 0,
                load_error: Some("engine mutex poisoned".to_owned()),
                blocking_dialog: None,
                consecutive_cdp_timeouts: 0,
                recent_diagnostics: Vec::new(),
                suggested_recovery: Some("restart_engine".to_owned()),
                profile_id: None,
                isolated: None,
                summary: "Browser engine mutex is unavailable".to_owned(),
            };
        };
        let connected = guard.conn.is_some();
        let consecutive_cdp_timeouts = guard.consecutive_cdp_timeouts;
        let status = guard.status.clone();
        let tab = guard.tabs.iter().find(|t| t.id == tab_id).cloned();
        drop(guard);

        let Some(tab) = tab else {
            return BrowserHealthReport {
                healthy: false,
                state: BrowserHealthState::EngineDisconnected,
                backend: BrowserBackendKind::CefEngine,
                url: String::new(),
                title: String::new(),
                loading: false,
                loading_ms: None,
                frame_age_ms: None,
                frame_count: 0,
                load_error: Some(format!("tab {tab_id} not found")),
                blocking_dialog: None,
                consecutive_cdp_timeouts,
                recent_diagnostics: Vec::new(),
                suggested_recovery: Some("restart_tab".to_owned()),
                profile_id: None,
                isolated: None,
                summary: format!("Browser tab {tab_id} no longer exists"),
            };
        };

        let frame_count = tab.surface.frame_count();
        let frame_age_ms = tab.surface.last_frame_age_ms();
        let loading_ms = tab
            .loading_since
            .map(|since| since.elapsed().as_millis() as u64);
        let blocking_dialog = tab
            .prompts
            .dialog
            .open()
            .or(tab.agent_dialog.as_ref())
            .map(|d| format!("{:?}: {}", d.kind, d.message));

        let (state, suggested_recovery, summary) = if !connected {
            (
                BrowserHealthState::EngineDisconnected,
                Some("restart_engine".to_owned()),
                format!("CEF browser engine disconnected (status={status:?})"),
            )
        } else if let Some(ref err) = tab.load_error {
            let low = err.to_ascii_lowercase();
            if low.contains("page_crashed") || low.contains("crashed") || low.contains("terminated") {
                (
                    BrowserHealthState::RendererCrashed,
                    Some("reload".to_owned()),
                    format!("Browser renderer crashed: {err}"),
                )
            } else {
                (
                    BrowserHealthState::LoadError,
                    Some("reload".to_owned()),
                    format!("Page load error: {err}"),
                )
            }
        } else if let Some(ref dlg) = blocking_dialog {
            (
                BrowserHealthState::DialogBlocked,
                Some("dismiss_dialog".to_owned()),
                format!("Blocking JavaScript dialog open: {dlg}"),
            )
        } else if consecutive_cdp_timeouts >= 2 {
            (
                BrowserHealthState::EngineHung,
                Some("restart_engine".to_owned()),
                format!(
                    "Browser engine unresponsive ({consecutive_cdp_timeouts} consecutive CDP timeouts)"
                ),
            )
        } else if tab.loading
            && loading_ms.unwrap_or(0) >= 20_000
            && (frame_count == 0 || frame_age_ms.unwrap_or(u64::MAX) >= 15_000)
        {
            (
                BrowserHealthState::FrameStalled,
                Some("reload".to_owned()),
                format!(
                    "Tab has been loading for {}s without fresh frames (frames={frame_count}, last_frame_age_ms={frame_age_ms:?})",
                    loading_ms.unwrap_or(0) / 1000
                ),
            )
        } else if tab.loading {
            (
                BrowserHealthState::Loading,
                None,
                format!("Tab is loading ({})", tab.url),
            )
        } else {
            (
                BrowserHealthState::Healthy,
                None,
                format!("Tab healthy ({}, frames={frame_count})", tab.url),
            )
        };

        let is_isolated = tab.isolated || tab.context.is_isolated() || tab.profile_id.is_some();
        BrowserHealthReport {
            healthy: !state.is_anomaly(),
            state,
            backend: BrowserBackendKind::CefEngine,
            url: tab.url,
            title: tab.title,
            loading: tab.loading,
            loading_ms,
            frame_age_ms,
            frame_count,
            load_error: tab.load_error,
            blocking_dialog,
            consecutive_cdp_timeouts,
            recent_diagnostics: tab.recent_diagnostics,
            suggested_recovery,
            profile_id: tab.profile_id,
            isolated: Some(is_isolated),
            summary,
        }
    }

    /// Binds a per-session [`crate::sandbox::SessionSandbox`] to `tab_id` so agent downloads
    /// stay isolated inside `sandbox.downloads_dir()` (with SHA-256 recording and dangerous
    /// executable blocking) instead of mirroring into user global `~/Downloads`.
    pub fn bind_tab_sandbox(
        &self,
        tab_id: u64,
        sandbox: Arc<crate::sandbox::SessionSandbox>,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.tab_sandboxes.insert(tab_id, sandbox);
        }
    }

    /// Removes any [`crate::sandbox::SessionSandbox`] binding for `tab_id` and cleans up its
    /// staged CEF upload artifacts.
    pub fn unbind_tab_sandbox(&self, tab_id: u64) {
        let profile_dirs = self
            .inner
            .lock()
            .ok()
            .map(|mut guard| {
                guard.tab_sandboxes.remove(&tab_id);
                guard.all_upload_profile_dirs()
            })
            .unwrap_or_default();
        for profile_dir in profile_dirs {
            remove_cef_tab_uploads(&profile_dir, tab_id);
        }
    }

    /// Removes all staged CEF upload files under `<profile>/opencode-page-uploads/<tab_id>/`.
    /// Called on cross-origin transitions or explicit session cleanup.
    pub fn clear_tab_staged_uploads(&self, tab_id: u64) {
        let profile_dirs = self
            .inner
            .lock()
            .ok()
            .map(|guard| guard.all_upload_profile_dirs())
            .unwrap_or_default();
        for profile_dir in profile_dirs {
            remove_cef_tab_uploads(&profile_dir, tab_id);
        }
    }

    /// Returns the bound [`crate::sandbox::SessionSandbox`] for `tab_id`, if any.
    pub fn tab_sandbox(&self, tab_id: u64) -> Option<Arc<crate::sandbox::SessionSandbox>> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.tab_sandboxes.get(&tab_id).cloned())
    }

    /// Waits briefly when a freshly spawned CEF sidecar is still in `EngineStatus::Connecting`
    /// so `EngineMsg::Ready` delivers the engine's authoritative `active_profile_dir` before any
    /// upload file is staged.
    async fn wait_for_engine_ready_for_upload(&self, timeout: Duration) -> Result<(), String> {
        let mut rx = self.state_watch.subscribe();
        let deadline = Instant::now() + timeout;
        loop {
            let state = {
                let guard = self
                    .inner
                    .lock()
                    .map_err(|_| "engine mutex poisoned".to_string())?;
                if guard.conn.is_none() {
                    return Err("CEF browser engine is not connected".to_string());
                }
                match guard.status {
                    EngineStatus::Ready => Ok(true),
                    EngineStatus::Connecting => Ok(false),
                    EngineStatus::Failed(_) => {
                        Err("CEF browser engine failed before becoming ready".to_string())
                    }
                    _ => Ok(true),
                }
            }?;
            if state {
                return Ok(());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(
                    "Timed out waiting for CEF browser engine Ready handshake before file upload"
                        .to_string(),
                );
            };
            if remaining.is_zero() {
                return Err(
                    "Timed out waiting for CEF browser engine Ready handshake before file upload"
                        .to_string(),
                );
            }
            match tokio::time::timeout(remaining, rx.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err("CEF browser engine state channel closed".to_string()),
                Err(_) => {
                    return Err(
                        "Timed out waiting for CEF browser engine Ready handshake before file upload"
                            .to_string(),
                    );
                }
            }
        }
    }

    /// Re-probes legacy `<profile>-throwaway/pid-<pid>` fallback if the connected engine did not
    /// explicitly report a diverged `profile_dir` (e.g., rev <= 19 before upgrade).
    fn refresh_active_profile_dir_fallback(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let pid = guard
            .caps
            .pid
            .max(guard.conn.as_ref().and_then(|c| c.child_pid).unwrap_or(0));
        if pid == 0 {
            return;
        }
        let legacy_throwaway =
            throwaway_scratch_dir(&guard.profile_dir).join(format!("pid-{pid}"));
        if is_valid_regular_dir(&legacy_throwaway)
            && guard.active_profile_dir.as_deref() != Some(legacy_throwaway.as_path())
        {
            tracing::warn!(
                configured = %guard.profile_dir.display(),
                detected_throwaway = %legacy_throwaway.display(),
                engine_pid = pid,
                "Detected legacy CEF throwaway profile directory during upload staging recovery"
            );
            guard.active_profile_dir = Some(legacy_throwaway);
            guard.active_profile_temporary = true;
        }
    }

    fn prepare_sandboxed_file_transfer(
        &self,
        op_name: &str,
        tab_id: u64,
        verified_paths: &[PathBuf],
    ) -> Result<StagedCefUploads, String> {
        let (profile_dir, sandbox, tab_url) = {
            let guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            let sandbox = guard.tab_sandboxes.get(&tab_id).cloned().ok_or_else(|| {
                format!("refusing CEF {op_name}: no SessionSandbox bound to tab {tab_id}")
            })?;
            let tab_url = guard
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .map(|t| t.url.clone())
                .unwrap_or_default();
            (guard.effective_upload_profile_dir(), sandbox, tab_url)
        };

        let contained_paths =
            verify_cef_tab_sandbox_upload(&profile_dir, tab_id, &sandbox, &tab_url, verified_paths)?;
        let stage_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        stage_files_for_cef_tab(&profile_dir, tab_id, stage_id, &contained_paths)
    }

    /// Stages physically verified sandbox files into
    /// `<active_profile>/opencode-page-uploads/<tab_id>/req<id>/<idx>/<filename>` and invokes
    /// `HostMsg::UploadFiles` over the CEF sidecar wire protocol.
    ///
    /// Committed staged files remain readable on disk while Chromium and page JS stream the upload
    /// asynchronously, and are cleaned up fail-closed on cross-origin navigation, tab close,
    /// sandbox unbind, or engine shutdown (while any staging or RPC error rolls back immediately).
    ///
    /// Fail-Closed: strictly requires a bound [`crate::sandbox::SessionSandbox`] on `tab_id`,
    /// verifies the tab has not crossed origins since files were staged, and validates that every
    /// file physically resides inside `sandbox.uploads_dir()`.
    pub async fn upload_files_async(
        &self,
        tab_id: u64,
        backend_node_id: i64,
        verified_paths: &[PathBuf],
        session_id: Option<String>,
        frame_id: Option<String>,
    ) -> Result<Value, String> {
        self.wait_for_engine_ready_for_upload(Duration::from_secs(10))
            .await?;
        for attempt in 0..2 {
            let mut staged =
                self.prepare_sandboxed_file_transfer("UploadFiles", tab_id, verified_paths)?;
            let files = staged.file_strings();
            let sid = session_id.clone();
            let fid = frame_id.clone();
            let res = self
                .send_rpc_request(
                    "UploadFiles",
                    Duration::from_secs(30),
                    true,
                    PendingRequest::Cdp,
                    |request_id| HostMsg::UploadFiles {
                        tab_id,
                        request_id,
                        backend_node_id,
                        files,
                        session_id: sid,
                        frame_id: fid,
                    },
                )
                .await;
            match res {
                Ok(val) => {
                    staged.commit();
                    return Ok(val);
                }
                Err(err) if attempt == 0 && is_recoverable_upload_staging_error(&err) => {
                    drop(staged);
                    self.refresh_active_profile_dir_fallback();
                    tracing::warn!(
                        tab_id,
                        active_profile = %self.active_profile_dir().display(),
                        configured_profile = %self.profile_dir().display(),
                        error = %err,
                        "CEF UploadFiles hit pre-CDP staging marker/dir error; re-verifying sandbox, restoring marker, and retrying once"
                    );
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        Err("CEF UploadFiles exhausted retry budget".to_string())
    }

    /// Stages physically verified sandbox files into
    /// `<active_profile>/opencode-page-uploads/<tab_id>/req<id>/<idx>/<filename>` and invokes
    /// `HostMsg::DropFiles` at `(x, y)` over the CEF sidecar wire protocol.
    ///
    /// Fail-Closed: strictly requires a bound [`crate::sandbox::SessionSandbox`] on `tab_id`,
    /// verifies the tab has not crossed origins since files were staged, and validates that every
    /// file physically resides inside `sandbox.uploads_dir()`.
    pub async fn drop_files_async(
        &self,
        tab_id: u64,
        x: f64,
        y: f64,
        verified_paths: &[PathBuf],
    ) -> Result<Value, String> {
        if !x.is_finite() || !y.is_finite() {
            return Err(format!(
                "CEF DropFiles requires finite coordinates, got x={x}, y={y}"
            ));
        }
        self.wait_for_engine_ready_for_upload(Duration::from_secs(10))
            .await?;
        for attempt in 0..2 {
            let mut staged =
                self.prepare_sandboxed_file_transfer("DropFiles", tab_id, verified_paths)?;
            let files = staged.file_strings();
            let res = self
                .send_rpc_request(
                    "DropFiles",
                    Duration::from_secs(30),
                    true,
                    PendingRequest::Cdp,
                    |request_id| HostMsg::DropFiles {
                        tab_id,
                        request_id,
                        x,
                        y,
                        files,
                    },
                )
                .await;
            match res {
                Ok(val) => {
                    staged.commit();
                    return Ok(val);
                }
                Err(err) if attempt == 0 && is_recoverable_upload_staging_error(&err) => {
                    drop(staged);
                    self.refresh_active_profile_dir_fallback();
                    tracing::warn!(
                        tab_id,
                        active_profile = %self.active_profile_dir().display(),
                        configured_profile = %self.profile_dir().display(),
                        error = %err,
                        "CEF DropFiles hit pre-CDP staging marker/dir error; re-verifying sandbox, restoring marker, and retrying once"
                    );
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        Err("CEF DropFiles exhausted retry budget".to_string())
    }

    /// Sends a CDP call over the CEF engine socket and awaits its correlated response.
    pub async fn send_cdp_async(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.send_cdp_in_session_async(tab_id, method, params, None, None)
            .await
    }

    /// Sends a CDP call targeting an optional OOPIF `session_id` and/or `frame_id` over the CEF
    /// engine socket and awaits its correlated response.
    pub async fn send_cdp_in_session_async(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
        session_id: Option<String>,
        frame_id: Option<String>,
    ) -> Result<Value, String> {
        let session_id = session_id.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        });
        let frame_id = frame_id.and_then(|f| {
            let t = f.trim();
            (!t.is_empty()).then(|| t.to_owned())
        });
        let use_typed = {
            let guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() {
                return Err("CEF browser engine is not connected".to_string());
            }
            should_use_typed_cdp_for_target(
                method,
                &params,
                &guard.caps,
                session_id.as_deref(),
                frame_id.as_deref(),
            )
        };

        let op_label = format!("CDP call '{method}'");
        let method_owned = method.to_owned();
        self.send_rpc_request(
            &op_label,
            Duration::from_secs(30),
            true,
            PendingRequest::Cdp,
            |request_id| {
                if use_typed {
                    HostMsg::TypedCdpCall {
                        tab_id,
                        request_id,
                        method: method_owned,
                        params,
                        session_id,
                        frame_id,
                    }
                } else {
                    HostMsg::CdpCall {
                        tab_id,
                        request_id,
                        method: method_owned,
                        params,
                        session_id,
                    }
                }
            },
        )
        .await
    }

    pub async fn query_site_cookies_async(&self, tab_id: u64) -> Result<usize, String> {
        self.send_rpc_request(
            "SiteCookies",
            Duration::from_secs(5),
            false,
            PendingRequest::SiteCookies,
            |request_id| HostMsg::SiteCookies { tab_id, request_id },
        )
        .await
    }

    pub async fn clear_site_async(&self, tab_id: u64) -> Result<bool, String> {
        self.send_rpc_request(
            "ClearSite",
            Duration::from_secs(35),
            false,
            PendingRequest::ProfileAction,
            |request_id| HostMsg::ClearSite { tab_id, request_id },
        )
        .await
    }

    pub async fn clear_site_cache_async(&self, tab_id: u64) -> Result<bool, String> {
        self.send_rpc_request(
            "ClearSiteCache",
            Duration::from_secs(35),
            false,
            PendingRequest::ProfileAction,
            |request_id| HostMsg::ClearSiteCache { tab_id, request_id },
        )
        .await
    }

    pub async fn list_partition_cookies_async(
        &self,
        partition: Option<String>,
    ) -> Result<Vec<WireCookie>, String> {
        self.send_rpc_request(
            "ProfileCookiesList",
            Duration::from_secs(10),
            false,
            PendingRequest::ProfileCookies,
            |request_id| HostMsg::ProfileCookiesList {
                request_id,
                partition: partition.clone(),
            },
        )
        .await
    }

    pub async fn list_profile_cookies_async(&self) -> Result<Vec<WireCookie>, String> {
        self.list_partition_cookies_async(self.cookie_partition())
            .await
    }

    pub async fn cookie_count_async(&self) -> Result<usize, String> {
        self.list_profile_cookies_async().await.map(|c| c.len())
    }

    pub fn set_tokio_handle(&self, handle: tokio::runtime::Handle) {
        if let Ok(mut slot) = self.tokio_handle.lock() {
            *slot = Some(handle);
        }
    }

    pub async fn import_partition_cookies_async(
        &self,
        partition: Option<String>,
        cookies: Vec<WireCookie>,
    ) -> Result<u32, String> {
        self.send_rpc_request(
            "ProfileCookiesSet",
            Duration::from_secs(10),
            false,
            PendingRequest::ProfileCookiesImported,
            |request_id| HostMsg::ProfileCookiesSet {
                request_id,
                partition: partition.clone(),
                cookies,
            },
        )
        .await
    }

    pub async fn import_profile_cookies_async(
        &self,
        cookies: Vec<WireCookie>,
    ) -> Result<u32, String> {
        self.import_partition_cookies_async(self.cookie_partition(), cookies)
            .await
    }

    pub async fn delete_partition_cookie_async(
        &self,
        partition: Option<String>,
        url: &str,
        name: &str,
    ) -> Result<bool, String> {
        let url_owned = url.to_string();
        let name_owned = name.to_string();
        self.send_rpc_request(
            "ProfileCookieDelete",
            Duration::from_secs(10),
            false,
            PendingRequest::ProfileAction,
            |request_id| HostMsg::ProfileCookieDelete {
                request_id,
                partition: partition.clone(),
                url: url_owned.clone(),
                name: name_owned.clone(),
            },
        )
        .await
    }

    pub async fn delete_profile_cookie_async(
        &self,
        url: &str,
        name: &str,
    ) -> Result<bool, String> {
        self.delete_partition_cookie_async(self.cookie_partition(), url, name)
            .await
    }

    /// Inspects the live CEF profile cookie store and surgically removes poisoned `.host`
    /// domain cookies (e.g. `.mp.weixin.qq.com` `uuid` or exact-host shadowing duplicates) while
    /// preserving live host-only cookies and unrelated parent-domain cookies.
    pub async fn heal_poisoned_profile_cookies_async(&self) -> Result<usize, String> {
        let cookies = self.list_profile_cookies_async().await?;
        let plan = crate::browser_sync::plan_profile_cookie_healing(&cookies);
        if plan.is_empty() {
            return Ok(0);
        }
        let mut healed = 0usize;
        for action in plan.actions {
            let mut any_deleted = false;
            for url in &action.delete_urls {
                if self
                    .delete_profile_cookie_async(url, &action.name)
                    .await
                    .unwrap_or(false)
                {
                    any_deleted = true;
                }
            }
            if !action.restore_cookies.is_empty() {
                let _ = self.import_profile_cookies_async(action.restore_cookies).await;
            }
            if any_deleted {
                healed = healed.saturating_add(action.removed_count);
            }
        }
        if healed > 0 {
            tracing::info!(
                healed_count = healed,
                "Healed poisoned CEF profile cookies (shadowing domain cookies)"
            );
        }
        Ok(healed)
    }

    /// Executes [`Self::heal_poisoned_profile_cookies_async`] at most once per CEF engine
    /// connection generation.
    pub async fn heal_poisoned_profile_cookies_once_async(&self) -> Result<usize, String> {
        let current_gen = {
            let guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() || !guard.caps.cookies {
                return Ok(0);
            }
            guard.connect_generation.max(1)
        };
        if self.poisoned_cookies_healed_gen.load(Ordering::Acquire) == current_gen {
            return Ok(0);
        }
        let healed = self.heal_poisoned_profile_cookies_async().await?;
        self.poisoned_cookies_healed_gen
            .store(current_gen, Ordering::Release);
        Ok(healed)
    }

    /// Performs strictly additive, non-clobbering startup cookie hydration from
    /// `BrowserProfileStore` into the live CEF cookie store at most once per connection generation.
    ///
    /// Restores cloud-synced cookies pulled before CEF connected, session-only auth cookies, and
    /// any logins missing after a fresh device setup or temporary-profile recovery without ever
    /// overwriting existing live CEF cookies.
    pub async fn hydrate_missing_cookies_from_profile_store_once_async(
        &self,
    ) -> Result<usize, String> {
        let (current_gen, base_dir, namespace) = {
            let guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            if guard.conn.is_none() || !guard.caps.cookies {
                return Ok(0);
            }
            let Some(base_dir) = guard.profile_store_base_dir.clone() else {
                return Ok(0);
            };
            (
                guard.connect_generation.max(1),
                base_dir,
                guard.profile_store_namespace.clone(),
            )
        };
        if self.hydrated_cookies_gen.load(Ordering::Acquire) == current_gen {
            return Ok(0);
        }
        let now_secs = chrono::Utc::now().timestamp();
        let store = crate::session_import::BrowserProfileStore::new(&base_dir);
        let stored = store
            .load_active_cookies(&namespace, None, now_secs)
            .unwrap_or_default();
        if stored.is_empty() {
            self.hydrated_cookies_gen
                .store(current_gen, Ordering::Release);
            return Ok(0);
        }
        let live_wire = self.list_profile_cookies_async().await?;
        let live_cookies = crate::browser_sync::wire_cookies_to_browser_cookies(&live_wire);
        let missing =
            crate::browser_sync::compute_additive_missing_cookies(&live_cookies, &stored, now_secs);
        self.hydrated_cookies_gen
            .store(current_gen, Ordering::Release);
        if missing.is_empty() {
            return Ok(0);
        }
        let wire_missing = crate::browser_sync::browser_cookies_to_wire_cookies(&missing);
        let imported = self.import_profile_cookies_async(wire_missing).await? as usize;
        if imported > 0 {
            tracing::info!(
                namespace = %namespace,
                imported_count = imported,
                "Hydrated missing persisted/cloud-synced cookies into live CEF profile"
            );
        }
        Ok(imported)
    }

    /// Clears all cookies, caches, site storage, and browsing history (matching OpenCode's
    /// "Clear browsing data") while preserving saved site permissions.
    pub async fn clear_browsing_data_async(&self) -> Result<bool, String> {
        let _ = self.clear_history();
        let (connected, profile_dir) = {
            let guard = self
                .inner
                .lock()
                .map_err(|_| "engine mutex poisoned".to_string())?;
            (guard.conn.is_some(), guard.profile_dir.clone())
        };

        if connected {
            let res = self
                .send_rpc_request(
                    "ClearProfileData",
                    Duration::from_secs(35),
                    false,
                    PendingRequest::ProfileAction,
                    |request_id| HostMsg::ClearProfileData {
                        request_id,
                        sites: Vec::new(),
                    },
                )
                .await;
            match res {
                Err(ref msg) if msg == "CEF browser engine is not connected" => {
                    clear_offline_profile_storage(&profile_dir);
                    self.wake();
                    Ok(true)
                }
                other => {
                    self.wake();
                    other
                }
            }
        } else {
            clear_offline_profile_storage(&profile_dir);
            self.wake();
            Ok(true)
        }
    }

    fn cancel_idle_shutdown(&self) {
        self.idle_shutdown_generation.fetch_add(1, Ordering::AcqRel);
        self.idle_shutdown_armed.store(false, Ordering::Release);
        self.idle_shutdown_notify.notify_waiters();
        if let Ok(mut g) = self.idle_shutdown_cv.0.lock() {
            *g = g.wrapping_add(1);
            self.idle_shutdown_cv.1.notify_all();
        }
    }

    /// Schedules a cancellable 180s idle auto-shutdown timer if the CEF sidecar is connected
    /// and zero tabs remain open. Opening or respawning any tab cancels the timer immediately.
    pub fn schedule_idle_shutdown_if_empty(&self) {
        self.schedule_idle_shutdown_with_ttl(DEFAULT_IDLE_SIDECAR_SHUTDOWN_TTL);
    }

    /// Schedules a cancellable idle sidecar shutdown timer with an explicit `ttl` when zero tabs
    /// are open and a sidecar connection is live.
    pub fn schedule_idle_shutdown_with_ttl(&self, ttl: Duration) {
        if ttl.is_zero() {
            return;
        }
        let runtime_handle = match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                if let Ok(mut slot) = self.tokio_handle.lock() {
                    *slot = Some(h.clone());
                }
                Some(h)
            }
            Err(_) => self.tokio_handle.lock().ok().and_then(|g| g.clone()),
        };
        let should_arm = self.inner.lock().ok().is_some_and(|g| {
            g.tabs.is_empty() && g.pending_opens.is_empty() && g.conn.is_some()
        });
        if !should_arm {
            return;
        }
        if self
            .idle_shutdown_armed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let expected_gen = self.idle_shutdown_generation.load(Ordering::Acquire);
        let weak = self.self_weak.clone();
        let gen_ref = Arc::clone(&self.idle_shutdown_generation);
        let armed_ref = Arc::clone(&self.idle_shutdown_armed);

        if let Some(handle) = runtime_handle {
            let notify = Arc::clone(&self.idle_shutdown_notify);
            handle.spawn(async move {
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if gen_ref.load(Ordering::Acquire) != expected_gen {
                    return;
                }
                let fired = tokio::select! {
                    _ = &mut notified => false,
                    _ = tokio::time::sleep(ttl) => true,
                };
                if gen_ref.load(Ordering::Acquire) == expected_gen {
                    armed_ref.store(false, Ordering::Release);
                    if fired {
                        if let Some(host) = weak.upgrade() {
                            let _ = tokio::task::spawn_blocking(move || {
                                host.shutdown_if_idle(expected_gen);
                            })
                            .await;
                        }
                    }
                }
            });
        } else {
            let cv = Arc::clone(&self.idle_shutdown_cv);
            let spawned = thread::Builder::new()
                .name("fabushi-cef-idle-reap".into())
                .spawn(move || {
                    let deadline = Instant::now() + ttl;
                    let (lock, cvar) = &*cv;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let mut fired = true;
                    loop {
                        if gen_ref.load(Ordering::Acquire) != expected_gen {
                            fired = false;
                            break;
                        }
                        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                            break;
                        };
                        if rem.is_zero() {
                            break;
                        }
                        let (next_g, timeout_res) = cvar
                            .wait_timeout(guard, rem)
                            .unwrap_or_else(|e| e.into_inner());
                        guard = next_g;
                        if timeout_res.timed_out() {
                            break;
                        }
                    }
                    drop(guard);
                    if gen_ref.load(Ordering::Acquire) == expected_gen {
                        armed_ref.store(false, Ordering::Release);
                        if fired {
                            if let Some(host) = weak.upgrade() {
                                host.shutdown_if_idle(expected_gen);
                            }
                        }
                    }
                });
            if spawned.is_err() && self.idle_shutdown_generation.load(Ordering::Acquire) == expected_gen {
                self.idle_shutdown_armed.store(false, Ordering::Release);
            }
        }
    }

    fn shutdown_if_idle(&self, expected_gen: u64) -> bool {
        if self.idle_shutdown_generation.load(Ordering::Acquire) != expected_gen {
            return false;
        }
        let conn = {
            let Ok(mut guard) = self.inner.lock() else {
                return false;
            };
            if self.idle_shutdown_generation.load(Ordering::Acquire) != expected_gen {
                return false;
            }
            if !guard.tabs.is_empty()
                || !guard.pending_opens.is_empty()
                || !guard.pending_requests.is_empty()
                || guard.conn.is_none()
            {
                return false;
            }
            guard.connect_generation = guard.connect_generation.wrapping_add(1);
            guard.active_profile_dir = None;
            guard.active_profile_temporary = false;
            let has_sock = std::env::var_os(ENV_ENGINE_SOCKET)
                .or_else(|| std::env::var_os("OPENCODE_BROWSER_SOCKET"))
                .filter(|v| !v.is_empty())
                .is_some();
            guard.status = if guard.resolve_installed().is_some() || has_sock {
                EngineStatus::Installed
            } else if current_target_key().is_none() {
                EngineStatus::Unsupported
            } else {
                EngineStatus::NotInstalled
            };
            guard.conn.take()
        };
        if let Some(handle) = conn {
            tracing::info!(
                phase = "cef_idle_shutdown",
                child_pid = ?handle.child_pid,
                "Shutting down idle CEF browser sidecar after 0 active tabs"
            );
            let _ = handle.outbox.send(HostMsg::Shutdown);
            if let Some(pid) = handle.child_pid {
                wait_child_exit_or_kill(pid, handle.child_exited.as_ref(), Duration::from_secs(5));
            }
            let _ = std::fs::remove_file(&handle.sock_path);
            self.wake();
            return true;
        }
        false
    }

    pub fn shutdown(&self) {
        self.cancel_idle_shutdown();
        self.shutting_down.store(true, Ordering::Relaxed);
        let (conn, upload_profile_dirs) = match self.inner.lock() {
            Ok(mut g) => {
                let dirs = g.all_upload_profile_dirs();
                g.active_profile_dir = None;
                g.active_profile_temporary = false;
                (g.conn.take(), dirs)
            }
            Err(_) => (None, Vec::new()),
        };
        if let Some(handle) = conn {
            let _ = handle.outbox.send(HostMsg::Shutdown);
            if let Some(pid) = handle.child_pid {
                wait_child_exit_or_kill(pid, handle.child_exited.as_ref(), Duration::from_secs(5));
            }
            let _ = std::fs::remove_file(&handle.sock_path);
        }
        for profile_dir in upload_profile_dirs {
            remove_all_cef_uploads(&profile_dir);
        }
    }
}

impl Drop for CefEngineHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Waits for a child process to exit via its watcher `Condvar` signal (zero polling) up to `grace`,
/// force-killing the PID only if it is still alive after the grace period expires.
fn wait_child_exit_or_kill(
    pid: u32,
    exited_signal: Option<&Arc<(Mutex<bool>, Condvar)>>,
    grace: Duration,
) {
    if !pid_alive(pid) {
        return;
    }
    if let Some(pair) = exited_signal {
        let (lock, cvar) = &**pair;
        let deadline = Instant::now() + grace;
        let mut exited = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*exited {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (guard, timeout_res) = cvar
                .wait_timeout(exited, rem)
                .unwrap_or_else(|e| e.into_inner());
            exited = guard;
            if timeout_res.timed_out() {
                break;
            }
        }
    }
    if pid_alive(pid) {
        kill_pid(pid);
    }
}

/// Reads a single newline-delimited IPC line into `buf` without allocating an intermediate
/// `String`, enforcing `max_bytes` BEFORE growing `buf`. Returns `Ok(false)` on clean EOF.
fn read_line_bytes_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<bool> {
    buf.clear();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(false);
            }
            break;
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("IPC line exceeded {max_bytes} byte limit"),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let avail_len = available.len();
        if buf.len().saturating_add(avail_len) > max_bytes {
            reader.consume(avail_len);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("IPC line exceeded {max_bytes} byte limit"),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(avail_len);
    }
    Ok(true)
}

/// Reads a single newline-delimited IPC line from `reader`, enforcing `max_bytes` BEFORE
/// allocating unbounded memory into `buf`. Returns `Ok(None)` on clean EOF.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    if !read_line_bytes_bounded(reader, buf, max_bytes)? {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(buf).into_owned()))
}

fn clear_offline_profile_storage(profile_dir: &Path) {
    if !profile_dir.is_dir() || engine_log::is_reparse_or_symlink(profile_dir) {
        return;
    }
    let targets = [
        "Cookies",
        "Cookies-journal",
        "Network",
        "Cache",
        "Code Cache",
        "GPUCache",
        "DawnGraphiteCache",
        "DawnWebGPUCache",
        "Local Storage",
        "Session Storage",
        "IndexedDB",
        "Service Worker",
        "Shared Dictionary",
        "SessionRestore",
        "blob_storage",
        "File System",
        "WebStorage",
        "Default/Cookies",
        "Default/Cookies-journal",
        "Default/Network",
        "Default/Cache",
        "Default/Code Cache",
        "Default/GPUCache",
        "Default/Local Storage",
        "Default/Session Storage",
        "Default/IndexedDB",
        "Default/Service Worker",
    ];
    for rel in targets {
        let p = profile_dir.join(rel);
        if engine_log::is_reparse_or_symlink(&p) {
            continue;
        }
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(&p);
        } else if p.is_file() {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn chromium_locale(locale: &str) -> String {
    let trimmed = locale.trim();
    if trimmed.is_empty() {
        return "en-US".to_owned();
    }
    let normalized = trimmed.replace('_', "-");
    let low = normalized.to_ascii_lowercase();
    if low == "zh" || low.starts_with("zh-cn") || low.starts_with("zh-hans") {
        return "zh-CN".to_owned();
    }
    if low.starts_with("zh-tw") || low.starts_with("zh-hk") || low.starts_with("zh-hant") {
        return "zh-TW".to_owned();
    }
    if low == "en" {
        return "en-US".to_owned();
    }
    normalized
}

fn spawn_engine_process(
    installed: &InstalledEngine,
    sock_path: &Path,
    profile_dir: &Path,
    locale: &str,
    extension_paths: &[PathBuf],
) -> Result<Child, std::io::Error> {
    let mut cmd = Command::new(&installed.executable);
    cmd.arg("--socket")
        .arg(sock_path)
        .arg("--lang")
        .arg(chromium_locale(locale))
        .env(ENV_ENGINE_PROFILE, profile_dir)
        .env("OPENCODE_BROWSER_PROFILE", profile_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(engine_log::stderr_stdio());
    for ext_path in extension_paths {
        if !ext_path.as_os_str().is_empty() {
            cmd.arg("--extension").arg(ext_path);
        }
    }
    // Windows host renders BGRA CpuFrame by default unless FABUSHI_CEF_GPU_FRAMES=1 opts into
    // D3D11 SharedFrame delivery; keeping CPU fallback avoids blank panes when no GPU importer is bound.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if !env_flag_enabled("FABUSHI_CEF_GPU_FRAMES") {
            cmd.arg("--cpu-frames");
        }
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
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
}

/// Waits briefly if a previous CEF process is still releasing its Chromium singleton lock or
/// `browser-engine`'s `engine.lock` (held through `CefRuntime::drop` cleanup after `cef::shutdown`).
fn wait_profile_unlocked(profile_dir: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    #[cfg(unix)]
    {
        let lock = profile_dir.join("SingletonLock");
        while Instant::now() < deadline {
            let Ok(target) = std::fs::read_link(&lock) else {
                break;
            };
            let target_str = target.to_string_lossy();
            let holder_pid = target_str
                .rsplit_once('-')
                .and_then(|(_, pid_s)| pid_s.parse::<u32>().ok());
            match holder_pid {
                Some(pid) if pid_alive(pid) => thread::sleep(Duration::from_millis(25)),
                _ => {
                    // Stale lock from a dead process; CEF cleans it or we can proceed immediately.
                    break;
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let lock = profile_dir.join("lockfile");
        while Instant::now() < deadline {
            if !lock.exists() {
                break;
            }
            if std::fs::OpenOptions::new().write(true).open(&lock).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    // Also wait for `apps/browser-engine`'s `engine.lock` so a newly spawned sidecar does not
    // race a dying sibling's `CefRuntime::drop()` and get demoted to `<profile>-throwaway/pid-*`.
    let engine_lock = profile_dir.join("engine.lock");
    while Instant::now() < deadline {
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(&engine_lock) else {
            return;
        };
        if file.try_lock().is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn classify_spawn_error(installed: &InstalledEngine, err: &std::io::Error) -> Fault {
    let raw = err.raw_os_error();
    #[cfg(unix)]
    {
        if matches!(raw, Some(libc::ENOEXEC) | Some(libc::ENOENT)) {
            return Fault::Damaged(raw.map(|c| c as u32));
        }
        if matches!(raw, Some(libc::EACCES) | Some(libc::EPERM)) {
            return Fault::Prevented(format!("{err} ({})", installed.executable.display()));
        }
    }
    #[cfg(windows)]
    {
        // ERROR_BAD_EXE_FORMAT (193), ERROR_MOD_NOT_FOUND (126), ERROR_FILE_CORRUPT (1392)
        if matches!(raw, Some(193) | Some(126) | Some(1392)) {
            return Fault::Damaged(raw.map(|c| c as u32));
        }
        // ERROR_ACCESS_DENIED (5), ERROR_VIRUS_INFECTED (225), ERROR_ACCESS_DISABLED_BY_POLICY (1260), ERROR_CODEINTEGRITY_POLICY (4551)
        if matches!(raw, Some(5) | Some(225) | Some(1260) | Some(4551)) {
            return Fault::Prevented(format!("{err} ({})", installed.executable.display()));
        }
    }
    Fault::Launch(format!("spawn {}: {err}", installed.executable.display()))
}

fn wait_child_ended(child: &mut Child) -> Option<Ended> {
    child.wait().ok().and_then(Ended::from_status)
}

fn classify_early_exit(child: &mut Child) -> Fault {
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut ended = None;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                ended = Ended::from_status(status);
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    if ended.is_none() {
        let _ = child.kill();
        ended = child.wait().ok().and_then(Ended::from_status);
    }
    match ended {
        Some(Ended::Code(code)) if is_oom_exit_code(code) => Fault::OutOfMemory,
        #[cfg(windows)]
        Some(Ended::Code(code)) if matches!(code, 0xC000_0135 | 0xC000_007B | 0xC000_012F) => {
            Fault::Damaged(Some(code))
        }
        #[cfg(target_os = "macos")]
        Some(Ended::Signal(sig)) if sig == libc::SIGKILL => {
            // macOS kills invalidly signed / truncated binaries on exec with SIGKILL (Code Signature Invalid).
            Fault::Damaged(None)
        }
        other => Fault::Exited(other),
    }
}

fn should_discard_on_early_exit(fault: &Fault, stderr_tail: Option<&str>) -> bool {
    if matches!(fault, Fault::Damaged(_)) {
        return true;
    }
    let Some(text) = stderr_tail else {
        return false;
    };
    let low = text.to_ascii_lowercase();
    low.contains("library not loaded")
        || low.contains("code signature invalid")
        || low.contains("image not found")
        || low.contains("cannot open shared object file")
        || low.contains("bad cpu type")
}

fn is_oom_exit_code(code: u32) -> bool {
    // Chromium OOM exit codes & Linux SIGKILL/137.
    matches!(
        code,
        137 | 0xE000_0008 | 0xC000_0017 | 0xC000_012D | 0x8000_0003
    )
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `kill(pid, 0)` only checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
fn kill_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    // SAFETY: Sending SIGKILL to a child browser engine PID we spawned.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if pid == 0 {
        return false;
    }
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
}

#[cfg(windows)]
fn kill_pid(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if pid == 0 {
        return;
    }
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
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

fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    use std::path::Component;
    if let Ok(c) = std::fs::canonicalize(path) {
        return c;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(mut base) = std::fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                if seg == ".." {
                    base.pop();
                } else if seg != "." {
                    base.push(seg);
                }
            }
            return base;
        }
        cur = parent;
    }
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn path_is_inside(candidate: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let norm_cand = canonicalize_existing_ancestor(candidate);
    let norm_root = canonicalize_existing_ancestor(root);
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut c_iter = norm_cand.components();
        for r_comp in norm_root.components() {
            let Some(c_comp) = c_iter.next() else {
                return false;
            };
            if !c_comp
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&r_comp.as_os_str().to_string_lossy())
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        norm_cand.starts_with(&norm_root)
    }
}

pub(crate) fn resolve_browser_downloads_dir(data_dir: &Path, profile_dir: &Path) -> PathBuf {
    if let Some(override_dir) = std::env::var_os("FABUSHI_BROWSER_DOWNLOADS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        if !path_is_inside(&override_dir, profile_dir) {
            return override_dir;
        }
    }
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home_dir) = home.filter(|p| !p.as_os_str().is_empty()) {
        let user_downloads = home_dir.join("Downloads");
        if !path_is_inside(&user_downloads, profile_dir) {
            return user_downloads;
        }
    }
    let fallback = data_dir.join("downloads");
    if !path_is_inside(&fallback, profile_dir) {
        return fallback;
    }
    std::env::temp_dir().join("fabushi-downloads")
}

pub(crate) fn allocate_unique_download_path(
    downloads_dir: &Path,
    profile_dir: &Path,
    suggested_name: &str,
) -> Option<PathBuf> {
    if downloads_dir.as_os_str().is_empty() || path_is_inside(downloads_dir, profile_dir) {
        return None;
    }
    if std::fs::create_dir_all(downloads_dir).is_err() {
        return None;
    }
    let clean = browser_policy::sanitize_download_name(suggested_name);
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_owned(), Some(e.to_owned())),
        _ => (clean.clone(), None),
    };
    for idx in 0u32..10_000 {
        let candidate_name = if idx == 0 {
            clean.clone()
        } else if let Some(ref ext) = ext {
            format!("{stem} ({idx}).{ext}")
        } else {
            format!("{stem} ({idx})")
        };
        let candidate = downloads_dir.join(&candidate_name);
        let crdownload = downloads_dir.join(format!("{candidate_name}.crdownload"));
        if !candidate.exists() && !crdownload.exists() {
            return Some(candidate);
        }
    }
    None
}

const CEF_UPLOADS_DIR: &str = "opencode-page-uploads";
const CEF_UPLOADS_MARKER: &str = ".opencode-page-uploads";
const CEF_MAX_UPLOAD_FILE_BYTES: u64 = browser_policy::MAX_BROWSER_DISK_UPLOAD_FILE_BYTES;
const CEF_MAX_UPLOAD_TOTAL_BYTES: u64 = browser_policy::MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES;
const CEF_MAX_RETAINED_UPLOAD_BATCHES_PER_TAB: usize = 16;

struct StagedCefUploads {
    req_dir: PathBuf,
    staged_files: Vec<PathBuf>,
    committed: bool,
}

impl StagedCefUploads {
    fn file_strings(&self) -> Vec<String> {
        self.staged_files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for StagedCefUploads {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_dir_all(&self.req_dir);
        }
    }
}

fn throwaway_scratch_dir(profile_dir: &Path) -> PathBuf {
    let name = profile_dir
        .file_name()
        .map_or_else(|| "browser-profile".to_owned(), |n| n.to_string_lossy().into_owned());
    profile_dir.with_file_name(format!("{name}-throwaway"))
}

fn is_valid_regular_dir(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

/// Resolves the authoritative active profile directory for a connected CEF engine process.
///
/// 1. When `reported_profile_dir` is provided by `EngineMsg::Ready` (engine rev >= 20), validates
///    it is an existing regular non-symlink directory and (for host-spawned children) confines it
///    to either `configured_profile_dir` or `<configured>-throwaway/<pid-*>`.
/// 2. When `reported_profile_dir` is omitted (legacy engine rev <= 19 before upgrade), probes
///    `<configured>-throwaway/pid-<engine_pid>` so throwaway fallback sessions still stage uploads
///    into the exact directory verified by `apps/browser-engine/src/agent.rs`.
fn resolve_engine_active_profile_dir(
    configured_profile_dir: &Path,
    reported_profile_dir: Option<&str>,
    temporary_flag: bool,
    engine_pid: u32,
    is_spawned_child: bool,
) -> (PathBuf, bool) {
    let canon_configured = std::fs::canonicalize(configured_profile_dir)
        .unwrap_or_else(|_| configured_profile_dir.to_path_buf());
    if let Some(raw) = reported_profile_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let reported_path = PathBuf::from(raw);
        if is_valid_regular_dir(&reported_path) {
            let canon_reported =
                std::fs::canonicalize(&reported_path).unwrap_or_else(|_| reported_path.clone());
            let allowed = if is_spawned_child {
                let scratch = throwaway_scratch_dir(configured_profile_dir);
                let canon_scratch = std::fs::canonicalize(&scratch).unwrap_or(scratch);
                canon_reported == canon_configured || canon_reported.starts_with(&canon_scratch)
            } else {
                true
            };
            if allowed {
                let is_temp = temporary_flag || canon_reported != canon_configured;
                return (reported_path, is_temp);
            }
            tracing::warn!(
                configured = %configured_profile_dir.display(),
                reported = %reported_path.display(),
                engine_pid,
                "Ignoring unexpected engine-reported profile_dir outside configured/throwaway roots"
            );
        }
    }
    if engine_pid > 0 {
        let legacy_throwaway =
            throwaway_scratch_dir(configured_profile_dir).join(format!("pid-{engine_pid}"));
        if is_valid_regular_dir(&legacy_throwaway) {
            return (legacy_throwaway, true);
        }
    }
    (configured_profile_dir.to_path_buf(), temporary_flag)
}

/// Returns true if another live `browser-engine` process currently holds `profile_dir/engine.lock`.
fn is_engine_profile_locked(profile_dir: &Path) -> bool {
    let lock_path = profile_dir.join("engine.lock");
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(&lock_path) else {
        return false;
    };
    file.try_lock().is_err()
}

/// Returns true when the CEF engine rejected an upload BEFORE invoking CDP/DOM because the
/// staging root or `.opencode-page-uploads` ownership marker was missing (zero page side effects,
/// safe for a single fail-closed re-verify + re-stage retry).
fn is_recoverable_upload_staging_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("missing its ownership marker")
        || lower.contains("tab upload staging directory does not exist")
}

fn remove_cef_tab_uploads(profile_dir: &Path, tab_id: u64) {
    let root = profile_dir.join(CEF_UPLOADS_DIR);
    if std::fs::symlink_metadata(&root).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        && std::fs::symlink_metadata(root.join(CEF_UPLOADS_MARKER))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
    {
        let _ = std::fs::remove_dir_all(root.join(tab_id.to_string()));
    }
}

fn remove_all_cef_uploads(profile_dir: &Path) {
    // Never delete the entire `opencode-page-uploads/` root (and its ownership marker) if a live
    // engine process currently holds `engine.lock` on this profile directory.
    if is_engine_profile_locked(profile_dir) {
        return;
    }
    let root = profile_dir.join(CEF_UPLOADS_DIR);
    if std::fs::symlink_metadata(&root).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        && std::fs::symlink_metadata(root.join(CEF_UPLOADS_MARKER))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
    {
        let _ = std::fs::remove_dir_all(&root);
    }
}

fn prune_old_cef_tab_upload_batches(tab_dir: &Path, keep_existing: usize) {
    let Ok(entries) = std::fs::read_dir(tab_dir) else {
        return;
    };
    let mut batches: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(req_num) = name_str
            .strip_prefix("req")
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        batches.push((req_num, path));
    }
    if batches.len() <= keep_existing {
        return;
    }
    batches.sort_by_key(|(num, _)| *num);
    let drop_count = batches.len().saturating_sub(keep_existing);
    for (_, stale_dir) in batches.into_iter().take(drop_count) {
        let _ = std::fs::remove_dir_all(stale_dir);
    }
}

fn verify_cef_tab_sandbox_upload(
    profile_dir: &Path,
    tab_id: u64,
    sandbox: &crate::sandbox::SessionSandbox,
    tab_url: &str,
    verified_paths: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    if verified_paths.is_empty() || verified_paths.len() > browser_policy::MAX_UPLOAD_FILES_PER_CALL
    {
        return Err(format!(
            "Expected 1..={} upload files.",
            browser_policy::MAX_UPLOAD_FILES_PER_CALL
        ));
    }
    let trimmed = tab_url.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("about:blank") {
        if let Some(origin) = browser_policy::destination_origin(trimmed) {
            let cleanup = sandbox
                .on_origin_changed(&origin)
                .map_err(|e| e.to_string())?;
            if cleanup.origin_changed {
                remove_cef_tab_uploads(profile_dir, tab_id);
                return Err(format!(
                    "Uploads cleared automatically due to cross-origin transition to '{origin}'; re-stage explicitly if intended."
                ));
            }
        }
    }
    let mut contained = Vec::with_capacity(verified_paths.len());
    for path in verified_paths {
        let canon = sandbox
            .verify_upload_path_contained(path)
            .map_err(|e| e.to_string())?;
        contained.push(canon);
    }
    Ok(contained)
}

/// Enforces non-overridable SSRF / private-network / metadata / obfuscated-IP / extension-origin
/// hard blocks on `agent_driven` tabs at the CEF host layer (while leaving loopback-dev & allowlist
/// decisions to the upper `OriginPolicyConfig` layer).
fn agent_hard_origin_refusal(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return None;
    }
    let cfg = browser_policy::OriginPolicyConfig {
        allow_loopback_dev: true,
        ..Default::default()
    };
    match browser_policy::evaluate_origin_policy(trimmed, &cfg, &[]) {
        browser_policy::OriginDecision::Deny { code, .. } => {
            Some(crate::backend::origin_deny_code_str(code).to_owned())
        }
        _ => None,
    }
}

fn ensure_cef_private_dir(path: &Path, label: &str) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!("{label} is not a regular directory."));
        }
    } else {
        std::fs::create_dir_all(path).map_err(|e| format!("failed to create {label}: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to set 0o700 on {label}: {e}"))?;
    }
    Ok(())
}

fn ensure_cef_uploads_marker(uploads_root: &Path) -> Result<(), String> {
    let marker = uploads_root.join(CEF_UPLOADS_MARKER);
    if let Ok(meta) = std::fs::symlink_metadata(&marker) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("CEF uploads ownership marker is not a regular file.".to_owned());
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&marker)
        {
            Ok(mut f) => {
                f.write_all(b"opencode-page-uploads\n")
                    .map_err(|e| format!("failed to write CEF uploads ownership marker: {e}"))?;
                f.flush()
                    .map_err(|e| format!("failed to flush CEF uploads ownership marker: {e}"))?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = std::fs::symlink_metadata(&marker)
                    .map_err(|e| format!("CEF uploads ownership marker vanished: {e}"))?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err("CEF uploads ownership marker is not a regular file.".to_owned());
                }
            }
            Err(err) => {
                return Err(format!(
                    "failed to write CEF uploads ownership marker: {err}"
                ));
            }
        }
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&marker, b"opencode-page-uploads\n")
            .map_err(|e| format!("failed to write CEF uploads ownership marker: {e}"))?;
    }
    Ok(())
}

fn stage_files_for_cef_tab(
    profile_dir: &Path,
    tab_id: u64,
    request_id: u64,
    verified_paths: &[PathBuf],
) -> Result<StagedCefUploads, String> {
    if verified_paths.is_empty() || verified_paths.len() > browser_policy::MAX_UPLOAD_FILES_PER_CALL
    {
        return Err(format!(
            "Expected 1..={} upload files.",
            browser_policy::MAX_UPLOAD_FILES_PER_CALL
        ));
    }
    let uploads_root = profile_dir.join(CEF_UPLOADS_DIR);
    ensure_cef_private_dir(&uploads_root, "CEF uploads root")?;
    ensure_cef_uploads_marker(&uploads_root)?;
    let tab_dir = uploads_root.join(tab_id.to_string());
    ensure_cef_private_dir(&tab_dir, "CEF tab uploads dir")?;
    prune_old_cef_tab_upload_batches(
        &tab_dir,
        CEF_MAX_RETAINED_UPLOAD_BATCHES_PER_TAB.saturating_sub(1),
    );

    let req_dir = tab_dir.join(format!("req{request_id}"));
    ensure_cef_private_dir(&req_dir, "CEF request uploads dir")?;

    // Construct RAII guard upfront so any mid-batch failure or failed RPC automatically removes
    // the entire request staging directory (zero leftover files).
    let mut staged = StagedCefUploads {
        req_dir: req_dir.clone(),
        staged_files: Vec::with_capacity(verified_paths.len()),
        committed: false,
    };
    let mut total_bytes = 0u64;
    for (idx, src) in verified_paths.iter().enumerate() {
        let meta = std::fs::symlink_metadata(src)
            .map_err(|e| format!("upload source '{}' missing: {e}", src.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Upload source must be a regular non-symlink file.".to_owned());
        }
        let file_bytes = meta.len();
        if file_bytes > CEF_MAX_UPLOAD_FILE_BYTES {
            let max_mib = CEF_MAX_UPLOAD_FILE_BYTES / (1024 * 1024);
            return Err(format!(
                "Staged upload file exceeds the {max_mib} MiB single-file CEF transfer limit."
            ));
        }
        total_bytes = total_bytes.saturating_add(file_bytes);
        if total_bytes > CEF_MAX_UPLOAD_TOTAL_BYTES {
            let max_mib = CEF_MAX_UPLOAD_TOTAL_BYTES / (1024 * 1024);
            return Err(format!(
                "Staged upload files exceed the {max_mib} MiB CEF transfer limit."
            ));
        }
        let raw_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("upload.bin");
        let safe_name = browser_policy::validate_single_segment_filename(raw_name)
            .unwrap_or_else(|_| browser_policy::sanitize_download_name(raw_name));
        // Isolate each file in `req<id>/<idx>/<safe_name>` so Chromium exposes the exact original
        // filename (`File.name == safe_name`) without any synthetic `req<id>_0_` prefix pollution.
        let slot_dir = req_dir.join(idx.to_string());
        ensure_cef_private_dir(&slot_dir, "CEF upload file slot dir")?;
        let dest = slot_dir.join(&safe_name);
        if std::fs::hard_link(src, &dest).is_err() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                let mut reader = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(src)
                    .map_err(|e| format!("failed opening upload source '{safe_name}': {e}"))?;
                let mut writer = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&dest)
                    .map_err(|e| format!("failed creating staged upload '{safe_name}': {e}"))?;
                std::io::copy(&mut reader, &mut writer)
                    .map_err(|e| format!("failed copying staged upload '{safe_name}': {e}"))?;
            }
            #[cfg(not(unix))]
            {
                std::fs::copy(src, &dest)
                    .map_err(|e| format!("failed staging upload file '{safe_name}': {e}"))?;
            }
        }
        let canon = std::fs::canonicalize(&dest).unwrap_or(dest);
        staged.staged_files.push(canon);
    }

    Ok(staged)
}

fn isolate_agent_download_to_sandbox(
    sandbox: &crate::sandbox::SessionSandbox,
    file: &mut DownloadFile,
) {
    if file.path.is_empty() {
        return;
    }
    let original_path = PathBuf::from(&file.path);
    let mime = (!file.mime.trim().is_empty()).then_some(file.mime.as_str());
    let source_origin = file
        .source_url
        .as_deref()
        .and_then(browser_policy::destination_origin);

    match sandbox.record_download(
        &file.name,
        &original_path,
        mime,
        source_origin.as_deref(),
    ) {
        Ok(record) => {
            if original_path != record.sandbox_path && original_path.is_file() {
                let _ = std::fs::remove_file(&original_path);
            }
            file.name = record.file_name;
            file.path = record.sandbox_path.to_string_lossy().into_owned();
            file.bytes = record.size_bytes;
        }
        Err(err) => {
            if original_path.is_file() {
                let _ = std::fs::remove_file(&original_path);
            }
            file.state = DownloadState::Failed;
            file.error = Some(err.to_string());
            file.path.clear();
        }
    }
}

fn mirror_agent_download_to_user_dir(downloads_dir: &Path, file: &mut DownloadFile) {
    if file.path.is_empty() {
        return;
    }
    let src = Path::new(&file.path);
    if !src.is_file() || path_is_inside(src, downloads_dir) {
        return;
    }
    let src_parent = src.parent().unwrap_or(src);
    let Some(dest) = allocate_unique_download_path(downloads_dir, src_parent, &file.name) else {
        return;
    };
    if std::fs::copy(src, &dest).is_ok() {
        if let Some(final_name) = dest.file_name().and_then(|n| n.to_str()) {
            file.name = final_name.to_owned();
        }
        file.path = dest.to_string_lossy().into_owned();
    }
}

fn should_use_typed_cdp(method: &str, params: &Value, caps: &EngineCapabilities) -> bool {
    if !caps.agent_tools {
        return false;
    }
    let has_explicit_context_id = params
        .get("contextId")
        .and_then(|v| v.as_i64())
        .is_some();
    if has_explicit_context_id {
        return true;
    }
    if method.starts_with("Input.")
        || method.starts_with("Profiler.")
        || method.starts_with("HeapProfiler.")
        || method.starts_with("Tracing.")
    {
        return true;
    }
    if matches!(
        method,
        "DOM.getNodeForLocation"
            | "Page.enable"
            | "Page.createIsolatedWorld"
            | "Page.handleJavaScriptDialog"
            | "Runtime.enable"
            | "Runtime.releaseObjectGroup"
            | "Log.enable"
            | "Target.setAutoAttach"
            | "Target.detachFromTarget"
    ) {
        return true;
    }
    // When browser extensions are active, `HostMsg::CdpCall` blocks raw `DOM.*` and
    // `Accessibility.*` calls, whereas `HostMsg::TypedCdpCall` mediates them via frame authority.
    caps.extensions
        && (method.starts_with("DOM.") || method.starts_with("Accessibility."))
}

fn should_use_typed_cdp_for_target(
    method: &str,
    params: &Value,
    caps: &EngineCapabilities,
    session_id: Option<&str>,
    frame_id: Option<&str>,
) -> bool {
    if !caps.agent_tools {
        return false;
    }
    if session_id.is_some() || frame_id.is_some() {
        return true;
    }
    should_use_typed_cdp(method, params, caps)
}

fn upsert_recent_download(list: &mut Vec<DownloadFile>, file: DownloadFile) {
    if let Some(existing) = list.iter_mut().find(|d| d.id == file.id) {
        *existing = file;
    } else {
        list.insert(0, file);
        if list.len() > 100 {
            list.truncate(100);
        }
    }
}

#[cfg(test)]
mod download_path_tests {
    use super::*;

    #[test]
    fn test_allocate_unique_download_path_handles_collisions_and_rejects_profile_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let profile_dir = tmp.path().join("profile");
        let downloads_dir = tmp.path().join("downloads");
        std::fs::create_dir_all(&profile_dir).unwrap();

        // Paths inside profile_dir must be rejected (including non-existent child dirs and symlinked parents).
        assert!(
            allocate_unique_download_path(&profile_dir.join("sub"), &profile_dir, "clip.mp4")
                .is_none()
        );
        #[cfg(unix)]
        {
            let link_root = tmp.path().join("var-link");
            std::os::unix::fs::symlink(tmp.path(), &link_root).unwrap();
            let symlinked_sub = link_root.join("profile").join("nested-nonexistent");
            assert!(
                allocate_unique_download_path(&symlinked_sub, &profile_dir, "clip.mp4").is_none()
            );
        }

        let p0 = allocate_unique_download_path(&downloads_dir, &profile_dir, "clip.mp4").unwrap();
        assert_eq!(p0, downloads_dir.join("clip.mp4"));
        std::fs::write(&p0, b"v1").unwrap();

        // Collision on existing file -> "clip (1).mp4"
        let p1 = allocate_unique_download_path(&downloads_dir, &profile_dir, "clip.mp4").unwrap();
        assert_eq!(p1, downloads_dir.join("clip (1).mp4"));
        // Active .crdownload partial must also be skipped -> "clip (2).mp4"
        std::fs::write(downloads_dir.join("clip (1).mp4.crdownload"), b"partial").unwrap();
        let p2 = allocate_unique_download_path(&downloads_dir, &profile_dir, "clip.mp4").unwrap();
        assert_eq!(p2, downloads_dir.join("clip (2).mp4"));

        // Extensionless filename collision
        let e0 = allocate_unique_download_path(&downloads_dir, &profile_dir, "README").unwrap();
        assert_eq!(e0, downloads_dir.join("README"));
        std::fs::write(&e0, b"hi").unwrap();
        let e1 = allocate_unique_download_path(&downloads_dir, &profile_dir, "README").unwrap();
        assert_eq!(e1, downloads_dir.join("README (1)"));
    }

    #[test]
    fn test_mirror_agent_download_to_user_dir_copies_and_updates_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let staged_dir = tmp.path().join("opencode-page-downloads");
        let downloads_dir = tmp.path().join("user-downloads");
        std::fs::create_dir_all(&staged_dir).unwrap();
        let staged_file = staged_dir.join("gemini-video.mp4");
        std::fs::write(&staged_file, b"mp4-payload-bytes").unwrap();

        let mut dl = DownloadFile {
            id: "file_1".to_string(),
            name: "gemini-video.mp4".to_string(),
            mime: "video/mp4".to_string(),
            bytes: 17,
            total_bytes: Some(17),
            state: DownloadState::Completed,
            path: staged_file.to_string_lossy().into_owned(),
            error: None,
            source_url: Some("https://example.com/gemini-video.mp4".to_string()),
            user_save: false,
            auto_open: false,
        };
        mirror_agent_download_to_user_dir(&downloads_dir, &mut dl);

        let expected = downloads_dir.join("gemini-video.mp4");
        assert_eq!(Path::new(&dl.path), expected.as_path());
        assert_eq!(dl.name, "gemini-video.mp4");
        assert_eq!(std::fs::read(&expected).unwrap(), b"mp4-payload-bytes");

        // Second call when already inside downloads_dir must be a no-op (no duplicate copy).
        mirror_agent_download_to_user_dir(&downloads_dir, &mut dl);
        assert_eq!(Path::new(&dl.path), expected.as_path());
        assert!(!downloads_dir.join("gemini-video (1).mp4").exists());
    }

    #[test]
    fn test_resolve_browser_downloads_dir_avoids_profile_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let profile_dir = data_dir.join("profile");
        let resolved = resolve_browser_downloads_dir(&data_dir, &profile_dir);
        assert!(!path_is_inside(&resolved, &profile_dir));
    }

    #[test]
    fn test_should_use_typed_cdp_routes_input_typed_only_and_extension_dom_calls() {
        let caps_no_ext = EngineCapabilities {
            agent_tools: true,
            extensions: false,
            ..Default::default()
        };
        assert!(should_use_typed_cdp(
            "Input.dispatchKeyEvent",
            &serde_json::json!({ "type": "rawKeyDown", "key": "Enter" }),
            &caps_no_ext,
        ));
        assert!(should_use_typed_cdp(
            "DOM.getNodeForLocation",
            &serde_json::json!({ "x": 10, "y": 10 }),
            &caps_no_ext,
        ));
        assert!(should_use_typed_cdp(
            "Page.enable",
            &serde_json::json!({}),
            &caps_no_ext,
        ));
        assert!(should_use_typed_cdp(
            "Page.handleJavaScriptDialog",
            &serde_json::json!({ "accept": true }),
            &caps_no_ext,
        ));
        assert!(should_use_typed_cdp(
            "Runtime.evaluate",
            &serde_json::json!({ "expression": "1+1", "contextId": 7 }),
            &caps_no_ext,
        ));
        // Root-frame Runtime.evaluate without contextId stays on CdpCall.
        assert!(!should_use_typed_cdp(
            "Runtime.evaluate",
            &serde_json::json!({ "expression": "1+1" }),
            &caps_no_ext,
        ));
        // DOM.getDocument stays on CdpCall when extensions are inactive, switches to TypedCdpCall when active.
        assert!(!should_use_typed_cdp(
            "DOM.getDocument",
            &serde_json::json!({}),
            &caps_no_ext,
        ));
        let caps_with_ext = EngineCapabilities {
            agent_tools: true,
            extensions: true,
            ..Default::default()
        };
        assert!(should_use_typed_cdp(
            "DOM.getDocument",
            &serde_json::json!({}),
            &caps_with_ext,
        ));
        assert!(should_use_typed_cdp(
            "Accessibility.getFullAXTree",
            &serde_json::json!({}),
            &caps_with_ext,
        ));
    }

    #[test]
    fn test_handle_engine_msg_surfaces_cdp_events_agent_dialogs_auth_and_file_chooser() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let tab_id = host.open_tab("https://search.google.com/", false, true);

        // 1. Network in-flight + error events flow into per-tab observer buffer.
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id,
            method: "Network.requestWillBeSent".into(),
            params: serde_json::json!({ "requestId": "req-1", "type": "XHR" }),
            session_id: None,
        });
        assert_eq!(host.inflight_network_count(tab_id), 1);
        assert!(host.last_network_activity_ms(tab_id) > 0);

        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id,
            method: "Network.responseReceived".into(),
            params: serde_json::json!({
                "requestId": "req-1",
                "response": { "status": 500, "url": "https://search.google.com/api/inspect" }
            }),
            session_id: None,
        });
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id,
            method: "Network.loadingFinished".into(),
            params: serde_json::json!({ "requestId": "req-1" }),
            session_id: None,
        });
        assert_eq!(host.inflight_network_count(tab_id), 0);

        // 2. Agent JS dialog opening/closing updates CefTabState::agent_dialog & tab_health.
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id,
            method: "Page.javascriptDialogOpening".into(),
            params: serde_json::json!({
                "id": 99,
                "type": "confirm",
                "url": "https://search.google.com/",
                "message": "Proceed with inspection?",
                "defaultPrompt": ""
            }),
            session_id: None,
        });
        let tab = host.tab(tab_id).expect("tab exists");
        assert_eq!(
            tab.agent_dialog.as_ref().map(|d| (d.kind, d.message.as_str())),
            Some((DialogKind::Confirm, "Proceed with inspection?"))
        );
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id,
            method: "Page.javascriptDialogClosed".into(),
            params: serde_json::json!({ "id": 99, "result": true }),
            session_id: None,
        });
        assert!(host.tab(tab_id).unwrap().agent_dialog.is_none());

        // 3. AuthAgentRequired and FileChooserBlocked surface in observer events & diagnostics.
        host.handle_engine_msg(EngineMsg::AuthAgentRequired {
            tab_id,
            origin: "https://internal.example.com".into(),
        });
        host.handle_engine_msg(EngineMsg::FileChooserBlocked { tab_id });

        let other_events = host.host_observer_events_since(999_999, 0, 16);
        assert!(other_events.is_empty());
        let tab_events = host.host_observer_events_since(tab_id, 0, 16);
        assert!(tab_events.iter().any(|e| e.kind == "network_error" && e.text.contains("HTTP 500")));
        assert!(tab_events.iter().any(|e| e.kind == "js_dialog"));
        assert!(tab_events.iter().any(|e| e.kind == "auth_required"));
        assert!(tab_events.iter().any(|e| e.kind == "file_chooser_blocked"));
    }

    #[test]
    fn test_set_device_emulation_uses_device_fit_instead_of_retina_dpr() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let (tx, rx) = mpsc::channel::<HostMsg>();
        {
            let mut guard = host.inner.lock().unwrap();
            guard.conn = Some(ConnectionHandle {
                _generation: 1,
                outbox: tx,
                child_pid: None,
                child_exited: None,
                sock_path: tmp.path().join("dummy.sock"),
                stderr_tail: None,
                _writer_thread: None,
                _reader_thread: None,
                frame_coalescer: None,
                _frame_decode_thread: None,
                #[cfg(target_os = "macos")]
                _mach_receiver: None,
            });
        }
        // Tab viewport is 500x800pt on a macOS Retina 2.0 display; emulating a 1000x800 desktop
        // preset with `scale: None` must fit to 0.5, NEVER pass Retina DPR 2.0!
        let tab_id = host.open_tab("https://example.com/", false, false);
        host.resize_from_ui(tab_id, 500.0, 800.0, 2.0, false);
        let device = Device {
            width: 1000,
            height: 800,
            preset: Some("custom".into()),
            profile: crate::engine::device::Profile::Desktop,
            scale: None,
        };
        host.set_device_emulation(tab_id, Some(device));

        let mut emulate_scale = None;
        while let Ok(msg) = rx.try_recv() {
            if let HostMsg::Emulate { scale, .. } = msg {
                emulate_scale = Some(scale);
            }
        }
        let got = emulate_scale.expect("HostMsg::Emulate must be sent");
        assert!(
            (got - 0.5).abs() < 0.01,
            "expected Device::fit scale ~0.5, not Retina DPR 2.0; got {got}"
        );
    }

    fn attach_mock_outbox(
        host: &Arc<CefEngineHost>,
        tmp: &tempfile::TempDir,
        agent_tools: bool,
    ) -> mpsc::Receiver<HostMsg> {
        let (tx, rx) = mpsc::channel::<HostMsg>();
        let mut guard = host.inner.lock().unwrap();
        guard.caps.agent_tools = agent_tools;
        guard.conn = Some(ConnectionHandle {
            _generation: 1,
            outbox: tx,
            child_pid: None,
            child_exited: None,
            sock_path: tmp.path().join("mock.sock"),
            stderr_tail: None,
            _writer_thread: None,
            _reader_thread: None,
            frame_coalescer: None,
            _frame_decode_thread: None,
            #[cfg(target_os = "macos")]
            _mach_receiver: None,
        });
        rx
    }

    #[test]
    fn test_typed_cdp_routes_isolated_world_and_oopif_sessions_and_isolation_lifecycle() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);

        // 1. Page.createIsolatedWorld + OOPIF session_id/frame_id route via TypedCdpCall.
        let caps = EngineCapabilities {
            agent_tools: true,
            ..Default::default()
        };
        assert!(should_use_typed_cdp(
            "Page.createIsolatedWorld",
            &serde_json::json!({ "frameId": "F1", "worldName": "fabushi_observer" }),
            &caps,
        ));
        assert!(should_use_typed_cdp_for_target(
            "DOM.getDocument",
            &serde_json::json!({}),
            &caps,
            Some("sess-oopif-1"),
            None,
        ));

        // 2. OpenTabOptions opens isolated ContextKind::Private tab with space_id & profile_id.
        let opts = OpenTabOptions::default()
            .with_agent_driven(true)
            .with_isolated(true)
            .with_space_id("space-42")
            .with_profile_id("prof-work");
        let isolated_tid = host.open_tab_with_options("https://example.com/", opts);
        let tab = host.tab(isolated_tid).unwrap();
        assert!(tab.isolated);
        assert_eq!(tab.context, ContextKind::Private);
        assert_eq!(tab.space_id.as_deref(), Some("space-42"));
        assert_eq!(tab.profile_id.as_deref(), Some("prof-work"));

        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(msgs.iter().any(|m| matches!(
            m,
            HostMsg::OpenTab { tab_id, context: ContextKind::Private, isolated: true, .. } if *tab_id == isolated_tid
        )));

        // 3. set_agent_driven toggles dynamically and emits HostMsg::SetAgentDriven.
        assert!(host.set_agent_driven(isolated_tid, false));
        assert!(!host.tab(isolated_tid).unwrap().prompts.agent_driven);
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(msgs.iter().any(|m| matches!(
            m,
            HostMsg::SetAgentDriven { tab_id, agent_driven: false } if *tab_id == isolated_tid
        )));

        // 4. Freeze + Hibernate residency transitions & focus wake.
        let fg_tid = host.open_tab("https://fg.example.com/", false, false);
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).count();
        assert_eq!(host.focused_tab_id(), Some(fg_tid));

        host.freeze_tab(isolated_tid, true);
        assert!(host.tab(isolated_tid).unwrap().residency.is_frozen());
        assert!(host.hibernate_tab(isolated_tid));
        assert!(host.tab(isolated_tid).unwrap().residency.is_hibernated());
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(msgs.iter().any(|m| matches!(m, HostMsg::FreezeTab { tab_id, frozen: true } if *tab_id == isolated_tid)));
        assert!(msgs.iter().any(|m| matches!(m, HostMsg::HibernateTab { tab_id } if *tab_id == isolated_tid)));

        // Focusing hibernated tab wakes it via respawn_tab preserving ContextKind::Private + isolated=true!
        host.focus_tab(isolated_tid);
        assert!(!host.tab(isolated_tid).unwrap().residency.is_hibernated());
        assert!(host.tab(isolated_tid).unwrap().isolated);
        assert_eq!(host.tab(isolated_tid).unwrap().context, ContextKind::Private);
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(msgs.iter().any(|m| matches!(
            m,
            HostMsg::OpenTab { tab_id, context: ContextKind::Private, isolated: true, .. } if *tab_id == isolated_tid
        )));

        // 5. dismiss_active_dialog handles CDP-held agent_dialog and sends Page.handleJavaScriptDialog.
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id: isolated_tid,
            method: "Page.javascriptDialogOpening".into(),
            params: serde_json::json!({
                "id": 9,
                "type": "alert",
                "url": "https://example.com/",
                "message": "Agent modal"
            }),
            session_id: None,
        });
        assert!(host.active_js_dialog(isolated_tid).is_some());
        assert!(host.dismiss_active_dialog(isolated_tid));
        assert!(host.active_js_dialog(isolated_tid).is_none());
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(msgs.iter().any(|m| matches!(
            m,
            HostMsg::TypedCdpCall { tab_id, method, .. } if *tab_id == isolated_tid && method == "Page.handleJavaScriptDialog"
        )));

        // 6. Web OOPIF sessions tracked while chrome-extension:// targets are strictly ignored.
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id: isolated_tid,
            method: "Target.attachedToTarget".into(),
            params: serde_json::json!({
                "sessionId": "sid-web-1",
                "targetInfo": { "targetId": "frame-web-1", "type": "iframe", "url": "https://pay.example.com/frame" }
            }),
            session_id: None,
        });
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id: isolated_tid,
            method: "Target.attachedToTarget".into(),
            params: serde_json::json!({
                "sessionId": "sid-ext-9",
                "targetInfo": { "targetId": "frame-ext-9", "type": "iframe", "url": "chrome-extension://abcdef/bg.html" }
            }),
            session_id: None,
        });
        assert_eq!(
            host.list_oopif_sessions(isolated_tid),
            vec![("frame-web-1".to_owned(), "sid-web-1".to_owned())]
        );
        host.handle_engine_msg(EngineMsg::CdpEvent {
            tab_id: isolated_tid,
            method: "Target.detachedFromTarget".into(),
            params: serde_json::json!({ "sessionId": "sid-web-1" }),
            session_id: None,
        });
        assert!(host.list_oopif_sessions(isolated_tid).is_empty());

        // 7. PermissionPromptBlocked, SharedFrame, DmabufPool/DmabufFrame CPU fallback, and config flags.
        host.handle_engine_msg(EngineMsg::PermissionPromptBlocked {
            tab_id: isolated_tid,
            origin: "https://meet.example.com".into(),
            reason: browser_policy::BrowserPermissionPromptReason::Camera,
        });
        let (orig, reason) = host.take_permission_prompt_blocked(isolated_tid).unwrap();
        assert_eq!(orig, "https://meet.example.com");
        assert_eq!(reason, browser_policy::BrowserPermissionPromptReason::Camera);

        host.handle_engine_msg(EngineMsg::SharedFrame {
            tab_id: isolated_tid,
            frame_id: 1,
            width: 800,
            height: 600,
            texture: "handle".into(),
            release_fence: "fence".into(),
        });
        assert_eq!(host.shared_frame_count(), 1);

        host.handle_engine_msg(EngineMsg::DmabufPool {
            tab_id: isolated_tid,
            pool: 3,
            buffers: 2,
            width: 800,
            height: 600,
            stride: 3200,
            offset: 0,
            modifier: 0,
        });
        host.handle_engine_msg(EngineMsg::DmabufFrame {
            tab_id: isolated_tid,
            frame_id: 7,
            pool: 3,
            slot: 0,
        });
        assert_eq!(host.dmabuf_frame_count(), 1);
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(msgs.iter().any(|m| matches!(m, HostMsg::DmabufFailed { .. })));
        assert!(msgs.iter().any(|m| matches!(m, HostMsg::FrameRead { tab_id, pool: 3, frame_id: 7 } if *tab_id == isolated_tid)));

        host.set_extensions_enabled(true);
        host.set_daily_driver(true);
        assert!(host.extensions_enabled());
        assert!(host.daily_driver());
    }

    #[test]
    fn test_controlled_permission_refused_reload_fallback_respawn_and_multi_wakers() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);

        // 1. Multi-slot waker fan-out does not clobber sibling subscribers.
        let hits_a = Arc::new(AtomicUsize::new(0));
        let hits_b = Arc::new(AtomicUsize::new(0));
        let ha = Arc::clone(&hits_a);
        let hb = Arc::clone(&hits_b);
        host.register_waker(10, Arc::new(move || { ha.fetch_add(1, AtomicOrdering::SeqCst); }));
        host.register_waker(11, Arc::new(move || { hb.fetch_add(1, AtomicOrdering::SeqCst); }));

        let tid = host.open_tab("https://gemini.google.com/app", true, false);
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).count();

        // 2. ControlledPermissionRefused records refusal + visible load_error and clears loading.
        host.handle_engine_msg(EngineMsg::ControlledPermissionRefused {
            tab_id: tid,
            url: Some("https://gemini.google.com".into()),
        });
        let snap = host.tab(tid).unwrap();
        assert!(!snap.loading);
        assert!(snap
            .prompts
            .refusal
            .as_ref()
            .is_some_and(|r| r.code.contains("controlled_permission_refused")));
        assert!(snap
            .load_error
            .as_deref()
            .is_some_and(|e| e.contains("controlled_permission_refused")));
        assert!(hits_a.load(AtomicOrdering::SeqCst) > 0);
        assert!(hits_b.load(AtomicOrdering::SeqCst) > 0);

        host.unregister_waker(10);
        let a_before = hits_a.load(AtomicOrdering::SeqCst);
        let b_before = hits_b.load(AtomicOrdering::SeqCst);

        // 3. Tab stuck on `about:blank` recovers via `reload_with_fallback` by navigating instead
        // of sending a no-op `HostMsg::Reload` to `about:blank`.
        host.handle_engine_msg(EngineMsg::TabUpdate {
            tab: crate::engine::protocol::TabSnapshot {
                tab_id: tid,
                url: "about:blank".into(),
                title: "about:blank".into(),
                loading: false,
                can_go_back: false,
                can_go_forward: false,
                zoom: 1.0,
                cursor: crate::engine::protocol::CursorKind::Default,
                load_error: None,
                favicon: None,
                context: ContextKind::Default,
                preview: None,
                agent_driven: true,
                document: 0,
                audible: false,
            },
        });
        assert_eq!(hits_a.load(AtomicOrdering::SeqCst), a_before);
        assert!(hits_b.load(AtomicOrdering::SeqCst) > b_before);

        host.reload_with_fallback(tid, false, Some("https://gemini.google.com/app"));
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostMsg::Navigate { tab_id, url } if *tab_id == tid && url == "https://gemini.google.com/app"
            )),
            "reload_with_fallback on about:blank must navigate to recovery URL, got: {msgs:?}"
        );

        // 4. respawn_tab(tid, None) ignores `about:blank` in existing.url and restores remembered URL.
        host.handle_engine_msg(EngineMsg::TabClosed { tab_id: tid });
        assert!(host.respawn_tab(tid, None));
        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            msgs.iter().any(|m| matches!(
                m,
                HostMsg::OpenTab { tab_id, url, .. } if *tab_id == tid && url == "https://gemini.google.com/app"
            )),
            "respawn_tab must restore remembered non-blank URL, got: {msgs:?}"
        );
    }

    #[test]
    fn test_ime_wire_protocol_and_host_send_ime_with_selection() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);
        let tid = host.open_tab("https://chatgpt.com/", false, false);
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();

        // 1. Preedit with explicit UTF-16 selection (e.g. cursor moved inside Pinyin)
        host.send_ime_with_selection(tid, None, Some("ni'hao".into()), Some((2, 2)));
        // 2. CJK commit via send_ime (omits selection fields on wire)
        host.send_ime(tid, Some("你好世界".into()), None);
        // 3. Cancel composition via empty preedit
        host.send_ime(tid, None, Some(String::new()));

        let msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(msgs.len(), 3, "expected 3 IME messages, got {msgs:?}");
        assert!(matches!(
            &msgs[0],
            HostMsg::Ime {
                tab_id,
                commit: None,
                preedit: Some(p),
                selection_start: Some(2),
                selection_end: Some(2),
            } if *tab_id == tid && p == "ni'hao"
        ));
        assert!(matches!(
            &msgs[1],
            HostMsg::Ime {
                tab_id,
                commit: Some(c),
                preedit: None,
                selection_start: None,
                selection_end: None,
            } if *tab_id == tid && c == "你好世界"
        ));
        assert!(matches!(
            &msgs[2],
            HostMsg::Ime {
                tab_id,
                commit: None,
                preedit: Some(p),
                selection_start: None,
                selection_end: None,
            } if *tab_id == tid && p.is_empty()
        ));

        // Wire JSON round-trip & backward compatibility with legacy 3-field HostMsg::Ime payloads.
        let commit_json = serde_json::to_string(&msgs[1]).expect("serialize commit");
        assert!(
            !commit_json.contains("selection_start") && !commit_json.contains("selection_end"),
            "None selection fields should be omitted from wire JSON: {commit_json}"
        );
        let preedit_json = serde_json::to_string(&msgs[0]).expect("serialize preedit");
        let parsed_preedit: HostMsg =
            serde_json::from_str(&preedit_json).expect("deserialize preedit");
        assert!(matches!(
            parsed_preedit,
            HostMsg::Ime {
                selection_start: Some(2),
                selection_end: Some(2),
                ..
            }
        ));
        let legacy_json =
            r#"{"type":"ime","tab_id":42,"commit":"中文测试","preedit":null}"#;
        let parsed_legacy: HostMsg =
            serde_json::from_str(legacy_json).expect("legacy 3-field HostMsg::Ime must deserialize");
        assert!(matches!(
            parsed_legacy,
            HostMsg::Ime {
                tab_id: 42,
                commit: Some(ref c),
                preedit: None,
                selection_start: None,
                selection_end: None,
            } if c == "中文测试"
        ));
    }

    #[test]
    fn test_pooled_background_tabs_and_instant_activation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);

        let active_tid = host.open_tab("http://127.0.0.1:43210/s/tok/apps/slide-1/", false, false);
        assert_eq!(host.focused_tab_id(), Some(active_tid));
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).count();

        // Opening a background pre-warm tab must NOT steal focus or visibility from `active_tid`.
        let next_tid = host.open_tab_with_options(
            "http://127.0.0.1:43210/s/tok/apps/slide-2/?preload=1",
            OpenTabOptions::default().with_background(true),
        );
        assert_eq!(host.focused_tab_id(), Some(active_tid));
        let open_msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(open_msgs.iter().any(|m| matches!(
            m,
            HostMsg::OpenTab { tab_id, focused: false, .. } if *tab_id == next_tid
        )));
        assert!(open_msgs.iter().any(|m| matches!(
            m,
            HostMsg::SetTabUnthrottled { tab_id, active: true } if *tab_id == next_tid
        )));
        assert!(!open_msgs.iter().any(|m| matches!(
            m,
            HostMsg::FocusTab { tab_id } if *tab_id == next_tid
        )));
        assert!(!open_msgs.iter().any(|m| matches!(
            m,
            HostMsg::SetVisibleTabs { tab_ids } if tab_ids.contains(&next_tid)
        )));

        // Promoting `next_tid` while sleeping `active_tid` emits `SetVisibleTabs([next_tid])`
        // BEFORE releasing `SetTabUnthrottled(next_tid, false)` to avoid Sleep -> Wake bounce.
        host.activate_pooled_tabs(next_tid, &[active_tid]);
        assert_eq!(host.focused_tab_id(), Some(next_tid));
        let swap_msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let vis_pos = swap_msgs.iter().position(|m| matches!(
            m,
            HostMsg::SetVisibleTabs { tab_ids } if tab_ids.as_slice() == [next_tid]
        ));
        let unthrottle_pos = swap_msgs.iter().position(|m| matches!(
            m,
            HostMsg::SetTabUnthrottled { tab_id, active: false } if *tab_id == next_tid
        ));
        assert!(
            vis_pos.is_some() && unthrottle_pos.is_some() && vis_pos < unthrottle_pos,
            "SetVisibleTabs([next_tid]) must precede SetTabUnthrottled(next_tid, false); got: {swap_msgs:?}"
        );
        assert!(swap_msgs.iter().any(|m| matches!(
            m,
            HostMsg::FocusTab { tab_id } if *tab_id == next_tid
        )));

        // `sleep_pooled_tab` puts a pre-warmed background tab to sleep without affecting the active tab.
        let next2_tid = host.open_tab_with_options(
            "http://127.0.0.1:43210/s/tok/apps/slide-3/?preload=1",
            OpenTabOptions::default().with_background(true),
        );
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).count();
        host.sleep_pooled_tab(next2_tid);
        host.sleep_pooled_tab(next_tid); // active tab must stay untouched
        let sleep_msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(sleep_msgs.iter().any(|m| matches!(
            m,
            HostMsg::SetTabUnthrottled { tab_id, active: false } if *tab_id == next2_tid
        )));
        assert!(!sleep_msgs.iter().any(|m| matches!(
            m,
            HostMsg::SetTabUnthrottled { tab_id, active: false } if *tab_id == next_tid
        )));
    }

    #[test]
    fn test_context_menu_cancel_orphaned_wakes_and_clears_state() {
        use crate::engine::protocol::{PageContextMenu, PointerBtn};
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);
        let wake_hits = Arc::new(AtomicUsize::new(0));
        let wh = Arc::clone(&wake_hits);
        host.register_waker(42, Arc::new(move || {
            wh.fetch_add(1, AtomicOrdering::SeqCst);
        }));

        let tid = host.open_tab("https://chatgpt.com/", false, false);
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).count();

        let make_menu = |id: u64| PageContextMenu {
            id,
            x: 180,
            y: 260,
            page_url: "https://chatgpt.com/".to_string(),
            frame_url: "https://chatgpt.com/".to_string(),
            link_url: Some("https://accounts.google.com/o/oauth2/auth".to_string()),
            src_url: None,
            selection_text: String::new(),
            is_editable: false,
            is_image: false,
            has_image_contents: false,
            can_cut: false,
            can_copy: false,
            can_paste: false,
            can_select_all: true,
            misspelled_word: None,
            suggestions: Vec::new(),
            spellcheck: false,
            languages: Vec::new(),
            dictionaries: Vec::new(),
            extensions: Vec::new(),
        };

        // 1. Receiving EngineMsg::ContextMenu stores menu, bumps state_generation, and fires waker.
        let gen_before = host.state_generation();
        let hits_before = wake_hits.load(AtomicOrdering::SeqCst);
        host.handle_engine_msg(EngineMsg::ContextMenu {
            tab_id: tid,
            menu: make_menu(7),
        });
        assert!(host.state_generation() > gen_before);
        assert!(wake_hits.load(AtomicOrdering::SeqCst) > hits_before);
        assert_eq!(
            host.tab(tid)
                .and_then(|t| t.context_menu)
                .and_then(|m| m.link_url),
            Some("https://accounts.google.com/o/oauth2/auth".to_string())
        );

        // 2. Right mouse-up (macOS button release right after menu opens) must NOT cancel menu.
        host.send_mouse_button(tid, 180.0, 260.0, PointerBtn::Secondary, true, 1, 0);
        assert!(
            host.tab(tid).and_then(|t| t.context_menu).is_some(),
            "releasing Secondary mouse button must not dismiss a freshly opened context menu"
        );

        // 3. Pressing Escape cancels orphaned context menu, sends Cancel to CEF, bumps generation & wakes UI.
        let _ = std::iter::from_fn(|| rx.try_recv().ok()).count();
        let gen_before_esc = host.state_generation();
        let hits_before_esc = wake_hits.load(AtomicOrdering::SeqCst);
        host.send_key(tid, true, None, Some("Escape".to_string()), 0);
        assert!(
            host.tab(tid).and_then(|t| t.context_menu).is_none(),
            "Escape must clear tab.context_menu immediately"
        );
        assert!(
            host.state_generation() > gen_before_esc,
            "cancel_orphaned_context_menu must bump state_generation"
        );
        assert!(
            wake_hits.load(AtomicOrdering::SeqCst) > hits_before_esc,
            "cancel_orphaned_context_menu must invoke host.wake() so UI dismisses menu immediately"
        );
        let esc_msgs: Vec<HostMsg> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            esc_msgs.iter().any(|m| matches!(
                m,
                HostMsg::ContextMenuAction { tab_id, id: 7, action: None } if *tab_id == tid
            )),
            "expected ContextMenuAction(None) cancel on Escape, got: {esc_msgs:?}"
        );

        // 4. Left mouse-down outside also cancels orphaned context menu and wakes UI.
        host.handle_engine_msg(EngineMsg::ContextMenu {
            tab_id: tid,
            menu: make_menu(8),
        });
        let hits_before_click = wake_hits.load(AtomicOrdering::SeqCst);
        host.send_mouse_button(tid, 20.0, 20.0, PointerBtn::Primary, false, 1, 0);
        assert!(host.tab(tid).and_then(|t| t.context_menu).is_none());
        assert!(wake_hits.load(AtomicOrdering::SeqCst) > hits_before_click);
    }

    #[test]
    fn test_cpu_frame_coalescer_drops_superseded_frames_before_base64_decode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let active_tid = host.open_tab("https://game.example.com/", false, false);
        let bg_tid = host.open_tab_with_options(
            "https://next.example.com/",
            OpenTabOptions::default().with_background(true),
        );
        let coalescer = CpuFrameCoalescer::new(Arc::clone(&host.surfaces));
        coalescer.set_priority_tab(Some(active_tid));

        // Enqueue 10 wire-format CpuFrame NDJSON lines for `active_tid` BEFORE the decoder drains.
        // 9 superseded frames MUST be dropped pre-decode so ONLY frame #10 is Base64-decoded!
        let mut reader_buf = coalescer.acquire_raw_line_buf();
        let mut raw_ptrs = Vec::new();
        for frame_id in 1..=10u64 {
            let pixels = vec![(frame_id as u8).wrapping_mul(17); 8 * 8 * 4];
            let wire_line = serde_json::to_vec(&EngineMsg::CpuFrame {
                tab_id: active_tid,
                frame_id,
                width: 8,
                height: 8,
                bgra_b64: base64::engine::general_purpose::STANDARD.encode(&pixels),
            })
            .expect("serialize CpuFrame");
            assert_eq!(fast_peek_cpu_frame_tab_id(&wire_line), Some(active_tid));
            reader_buf.clear();
            reader_buf.extend_from_slice(&wire_line);
            reader_buf.push(b'\n');
            raw_ptrs.push(reader_buf.as_ptr() as usize);
            reader_buf = coalescer.submit_raw_ndjson(active_tid, reader_buf);
        }
        // Raw-line swap reuses the 2 buffers across frames 3..=10 without unbounded alloc churn.
        assert_eq!(raw_ptrs[0], raw_ptrs[2]);
        assert_eq!(raw_ptrs[1], raw_ptrs[3]);

        // Also enqueue a background tab frame BEFORE draining to verify priority ordering.
        let bg_pixels = vec![0xEEu8; 4 * 4 * 4];
        let mut bg_line = serde_json::to_vec(&EngineMsg::CpuFrame {
            tab_id: bg_tid,
            frame_id: 77,
            width: 4,
            height: 4,
            bgra_b64: base64::engine::general_purpose::STANDARD.encode(&bg_pixels),
        })
        .unwrap();
        bg_line.push(b'\n');
        let _ = coalescer.submit_raw_ndjson(bg_tid, bg_line);

        // First drain MUST pick priority `active_tid` ahead of `bg_tid`.
        assert_eq!(coalescer.drain_one_nonblocking(), Some(active_tid));
        assert_eq!(coalescer.decoded_frames(), 1, "only latest of 10 queued frames must decode");
        assert_eq!(coalescer.coalesced_drops(), 9, "9 superseded frames dropped pre-decode");

        let sf = host.tab_surface(active_tid).expect("active surface");
        let stats = sf.transport_stats();
        assert_eq!(stats.frames_pushed, 1);
        assert_eq!(stats.dropped_pre_decode, 9);
        assert_eq!(stats.dropped_unconsumed, 0);
        let (_gen, latest) = sf.take_latest_if_newer(0).expect("decoded frame 10");
        assert_eq!(latest.frame_id, 10);
        assert_eq!(latest.width, 8);
        assert_eq!(latest.height, 8);
        assert!(latest.bgra.iter().all(|&b| b == 170));

        // Second drain decodes background tab; third drain is empty.
        assert_eq!(coalescer.drain_one_nonblocking(), Some(bg_tid));
        assert_eq!(coalescer.drain_one_nonblocking(), None);
        let bg_sf = host.tab_surface(bg_tid).expect("bg surface");
        assert_eq!(bg_sf.take_latest_if_newer(0).unwrap().1.frame_id, 77);

        // Non-standard JSON field order (bgra_b64 before tab_id) falls back cleanly to serde_json.
        let custom_b64 = base64::engine::general_purpose::STANDARD.encode(vec![0x5Au8; 16]);
        let reordered = format!(
            r#"{{"bgra_b64":"{custom_b64}","height":2,"width":2,"frame_id":99,"tab_id":{active_tid},"type":"cpu_frame"}}"#
        );
        assert!(fast_peek_cpu_frame_tab_id(reordered.as_bytes()).is_none());
        let parsed: EngineMsg = serde_json::from_slice(reordered.as_bytes()).unwrap();
        host.handle_engine_msg(parsed);
        let (_gen2, frame99) = sf.take_latest_if_newer(1).expect("fallback frame 99");
        assert_eq!(frame99.frame_id, 99);
        assert!(frame99.bgra.iter().all(|&b| b == 0x5A));
    }

    #[test]
    fn test_cpu_frame_coalescer_steady_state_buffer_pool_reuse_and_stats() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let tid = host.open_tab("https://scene.example.com/", false, false);
        let sf = host.tab_surface(tid).expect("surface");
        let coalescer = CpuFrameCoalescer::new(Arc::clone(&host.surfaces));

        let width = 32u32;
        let height = 32u32;
        let frame_bytes = (width * height * 4) as usize;
        let mut last_gen = 0u64;
        let mut first_pixel_ptr: Option<usize> = None;

        for frame_id in 1..=12u64 {
            let pixels = vec![(frame_id & 0xFF) as u8; frame_bytes];
            let mut wire = serde_json::to_vec(&EngineMsg::CpuFrame {
                tab_id: tid,
                frame_id,
                width,
                height,
                bgra_b64: base64::engine::general_purpose::STANDARD.encode(&pixels),
            })
            .unwrap();
            wire.push(b'\n');
            let _ = coalescer.submit_raw_ndjson(tid, wire);
            assert_eq!(coalescer.drain_one_nonblocking(), Some(tid));

            let (next_gen, frame) = sf.take_latest_if_newer(last_gen).expect("decoded frame");
            last_gen = next_gen;
            assert_eq!(frame.frame_id, frame_id);
            let ptr = frame.bgra.as_ptr() as usize;
            if let Some(expected_ptr) = first_pixel_ptr {
                assert_eq!(
                    ptr, expected_ptr,
                    "steady-state CpuFrame #{frame_id} must decode into exact recycled buffer"
                );
            } else {
                first_pixel_ptr = Some(ptr);
            }
            assert!(sf.recycle_frame(frame));
        }

        let stats = host.tab_frame_stats(tid).expect("tab stats");
        assert_eq!(stats.frames_pushed, 12);
        assert_eq!(stats.frames_consumed, 12);
        assert_eq!(stats.delivery_fps, 12);
        assert_eq!(stats.pool_misses, 1, "only first frame allocates heap buffer");
        assert_eq!(stats.pool_hits, 11, "all 11 subsequent frames hit recycled buffer pool");
        assert_eq!(stats.buffers_recycled, 12);
        assert_eq!(stats.dropped_pre_decode, 0);
        assert_eq!(stats.dropped_unconsumed, 0);
        assert!(stats.max_decode_us >= stats.last_decode_us || stats.max_decode_us == 0);
    }

    #[test]
    fn test_set_frame_rate_clamps_deduplicates_and_emits_host_msg() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);

        assert_eq!(host.target_frame_rate(), 60);

        host.set_frame_rate(120);
        host.set_frame_rate(120); // deduplicated!
        host.set_frame_rate(999); // clamped to 240
        host.set_frame_rate(4); // clamped to 15

        let sent: Vec<u32> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|m| match m {
                HostMsg::SetFrameRate { fps } => Some(fps),
                _ => None,
            })
            .collect();
        assert_eq!(sent, vec![120, 240, 15]);
        assert_eq!(host.target_frame_rate(), 15);
    }

    #[test]
    fn test_popup_open_allocates_child_tab_inherits_sandbox_and_propagates_unthrottled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let host = CefEngineHost::new(tmp.path());
        let rx = attach_mock_outbox(&host, &tmp, true);

        let sandbox = Arc::new(
            crate::sandbox::SessionSandbox::new(tmp.path(), "sess-mp-popup").unwrap(),
        );
        let opener_tid = host.open_tab_with_options(
            "https://mp.weixin.qq.com/cgi-bin/home",
            OpenTabOptions::default()
                .with_agent_driven(true)
                .with_profile_id("fp_wechat_01"),
        );
        host.bind_tab_sandbox(opener_tid, Arc::clone(&sandbox));
        host.set_tab_unthrottled(opener_tid, true);
        // Drain initial OpenTab message so we only inspect popup messages.
        while rx.try_recv().is_ok() {}
        let _ = host.drain_ui_events();

        // Case 1: Fallback PopupOpen (`adopted_tab_id: None`) MUST immediately allocate a child tab
        // inheriting opener's profile, sandbox, agent_driven, and unthrottled flag, AND emit
        // a real `cef-tab-<child>` PopupEvent + `CefHostUiEvent::PopupOpened { adopted_tab_id: Some(..) }`.
        host.handle_engine_msg(EngineMsg::PopupOpen {
            tab_id: opener_tid,
            url: "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video".into(),
            background: false,
            adopted_tab_id: None,
        });

        let children = host.child_tabs(opener_tid);
        assert_eq!(children.len(), 1, "fallback PopupOpen must create a live child tab");
        let child = &children[0];
        assert_eq!(child.opener_tab_id, Some(opener_tid));
        assert_eq!(child.profile_id.as_deref(), Some("fp_wechat_01"));
        assert!(child.prompts.agent_driven);
        assert!(
            host.tab_sandbox(child.id).is_some(),
            "child popup tab must inherit opener SessionSandbox"
        );
        assert!(
            host.inner
                .lock()
                .unwrap()
                .unthrottled_tabs
                .contains(&child.id),
            "child popup tab must inherit unthrottled automation status"
        );

        let popups = host.take_recent_popups(opener_tid);
        assert_eq!(popups.len(), 1);
        assert_eq!(popups[0].target_id, format!("cef-tab-{}", child.id));

        let ui_events = host.drain_ui_events();
        assert!(
            ui_events.iter().any(|ev| matches!(
                ev,
                CefHostUiEvent::PopupOpened {
                    opener_tab_id,
                    adopted_tab_id: Some(cid),
                    ..
                } if *opener_tab_id == opener_tid && *cid == child.id
            )),
            "UI must receive adopted_tab_id = Some(child_id) for immediate tab binding"
        );

        // Case 2: Sidecar-adopted popup (`adopted_tab_id: Some(2_000_005)`) also propagates
        // opener sandbox and unthrottled state.
        let adopted_tid = 2_000_005u64;
        host.handle_engine_msg(EngineMsg::PopupOpen {
            tab_id: opener_tid,
            url: "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=article".into(),
            background: false,
            adopted_tab_id: Some(adopted_tid),
        });
        assert!(host.tab(adopted_tid).is_some());
        assert_eq!(host.tab(adopted_tid).unwrap().opener_tab_id, Some(opener_tid));
        assert!(host.tab_sandbox(adopted_tid).is_some());
        assert!(
            host.inner
                .lock()
                .unwrap()
                .unthrottled_tabs
                .contains(&adopted_tid)
        );
    }

    #[test]
    fn test_resolve_engine_active_profile_dir_and_security_confinement() {
        let tmp = tempfile::TempDir::new().unwrap();
        let configured = tmp.path().join("browser-profile");
        let scratch = throwaway_scratch_dir(&configured);
        let throwaway_pid = scratch.join("pid-43210");
        let outside_dir = tmp.path().join("unrelated-external-dir");
        std::fs::create_dir_all(&configured).unwrap();
        std::fs::create_dir_all(&throwaway_pid).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        // 1. Spawned child reporting its throwaway dir is accepted and marked temporary.
        let (resolved, is_temp) = resolve_engine_active_profile_dir(
            &configured,
            Some(throwaway_pid.to_str().unwrap()),
            true,
            43210,
            true,
        );
        assert_eq!(resolved, throwaway_pid);
        assert!(is_temp);

        // 2. Spawned child reporting an out-of-bounds directory is rejected fail-closed!
        let (fallback, _) = resolve_engine_active_profile_dir(
            &configured,
            Some(outside_dir.to_str().unwrap()),
            false,
            99999,
            true,
        );
        assert_eq!(fallback, configured);

        // 3. External socket (`is_spawned_child == false`) accepts valid external engine profile dir.
        let (ext_dir, ext_temp) = resolve_engine_active_profile_dir(
            &configured,
            Some(outside_dir.to_str().unwrap()),
            false,
            99999,
            false,
        );
        assert_eq!(ext_dir, outside_dir);
        assert!(ext_temp);

        // 4. Legacy rev <= 19 engine omitting `profile_dir` auto-detects `<profile>-throwaway/pid-<pid>`.
        let (legacy_dir, legacy_temp) =
            resolve_engine_active_profile_dir(&configured, None, false, 43210, true);
        assert_eq!(legacy_dir, throwaway_pid);
        assert!(legacy_temp);
    }

    #[test]
    fn test_wait_profile_unlocked_waits_for_engine_lock_and_remove_all_respects_live_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let profile = tmp.path().join("browser-profile");
        std::fs::create_dir_all(&profile).unwrap();

        // Stage a valid uploads root + ownership marker.
        let uploads_root = profile.join(CEF_UPLOADS_DIR);
        ensure_cef_private_dir(&uploads_root, "test uploads root").unwrap();
        ensure_cef_uploads_marker(&uploads_root).unwrap();
        let marker = uploads_root.join(CEF_UPLOADS_MARKER);
        assert!(marker.is_file());

        // Acquire `engine.lock` just like a live `browser-engine` process.
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(profile.join("engine.lock"))
            .unwrap();
        lock_file.try_lock().expect("acquire engine.lock");
        assert!(is_engine_profile_locked(&profile));

        // `remove_all_cef_uploads` MUST NOT wipe `.opencode-page-uploads` while a live engine holds `engine.lock`.
        remove_all_cef_uploads(&profile);
        assert!(
            marker.is_file(),
            "remove_all_cef_uploads must not delete ownership marker while live engine holds engine.lock"
        );

        // `wait_profile_unlocked` waits until the sibling engine drops `engine.lock`.
        let started = Instant::now();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(90));
            drop(lock_file);
        });
        wait_profile_unlocked(&profile, Duration::from_millis(800));
        let elapsed = started.elapsed();
        releaser.join().unwrap();
        assert!(
            elapsed >= Duration::from_millis(70),
            "wait_profile_unlocked returned too early ({elapsed:?}) before engine.lock released"
        );
        assert!(!is_engine_profile_locked(&profile));

        // Once unlocked, `remove_all_cef_uploads` cleans up the owned staging root.
        remove_all_cef_uploads(&profile);
        assert!(!uploads_root.exists());
    }

    #[test]
    fn test_is_recoverable_upload_staging_error_matches_only_pre_cdp_staging_errors() {
        assert!(is_recoverable_upload_staging_error(
            "Upload staging directory is missing its ownership marker."
        ));
        assert!(is_recoverable_upload_staging_error(
            "Tab upload staging directory does not exist."
        ));
        assert!(!is_recoverable_upload_staging_error(
            "Agent browser tools cannot upload files into extension pages."
        ));
        assert!(!is_recoverable_upload_staging_error(
            "Staged upload file exceeds the 2048 MiB single-file limit."
        ));
    }
}
