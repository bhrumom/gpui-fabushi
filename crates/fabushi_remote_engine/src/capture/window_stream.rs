//! Persistent cross-platform Single-Window & Full-Desktop continuous frame streaming.
//!
//! Provides [`WindowStreamHub`] and [`WindowStreamSession`] with:
//! - Persistent macOS ScreenCaptureKit `SCStream` single-window dirty-frame push with clean
//!   fallback to `fabushi_sck_capture_window` (fail-closed on missing TCC permission; never
//!   emits fake gray frames)
//! - Windows WGC `CreateForWindow` single-window capture hook (`PrintWindow` fallback)
//! - Linux X11 XComposite/MIT-SHM hook & honest Wayland PipeWire portal capability reporting
//! - Bounded frame ring with latest-frame drop policy (zero unbounded queues)
//! - Pre-encode FNV-1a dirty-frame deduplication and bounding dirty-rect computation
//! - Dynamic FPS (`1..=60`) and `max_dimension` (`240..=2560`) clamping
//! - Automatic `AgentCursorPresenceDto` overlay snapshot attachment

use crate::capture::{
    CaptureFormat, ScreenCaptureEngine, downscale_rgba_if_needed, encode_rgba_image,
};
use crate::codec::{compute_dirty_rects, compute_frame_hash};
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use crate::presence::CursorPresenceHub;
use gpui_telegram_proto::{
    AgentCursorPresenceDto, RemoteDirtyRectDto, StreamTargetKind, WindowStreamFrameDto,
};
use image::RgbaImage;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Default frame rate cap for continuous live window/desktop streaming.
pub const DEFAULT_STREAM_FPS: u32 = 15;
/// Minimum allowed dynamic stream FPS.
pub const MIN_STREAM_FPS: u32 = 1;
/// Maximum allowed dynamic stream FPS (clamped to 60fps for zero-lag interactive streaming).
pub const MAX_STREAM_FPS: u32 = 60;
/// Default maximum frame dimension (longest edge in pixels).
pub const DEFAULT_STREAM_MAX_DIMENSION: u32 = 1280;
/// Minimum allowed maximum frame dimension.
pub const MIN_STREAM_MAX_DIMENSION: u32 = 240;
/// Maximum allowed frame dimension.
pub const MAX_STREAM_MAX_DIMENSION: u32 = 2560;
/// Default bounded frame ring capacity.
pub const DEFAULT_RING_CAPACITY: usize = 3;
/// Maximum bounded frame ring capacity.
pub const MAX_RING_CAPACITY: usize = 8;
/// Maximum concurrent active streaming sessions managed by [`WindowStreamHub`].
pub const MAX_ACTIVE_STREAM_SESSIONS: usize = 32;
/// Default per-frame encoded payload byte budget (4 MiB).
pub const DEFAULT_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Hard upper per-frame encoded payload byte ceiling (8 MiB).
pub const MAX_ENCODED_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Supported frame payload encodings for live window/desktop streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowStreamCodec {
    Jpeg { quality: u8 },
    Png,
    Bgra8,
}

impl Default for WindowStreamCodec {
    fn default() -> Self {
        Self::Jpeg { quality: 78 }
    }
}

impl WindowStreamCodec {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Jpeg { .. } => "jpeg",
            Self::Png => "png",
            Self::Bgra8 => "bgra8",
        }
    }

    pub fn from_codec_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" | "mjpeg" => Some(Self::Jpeg { quality: 78 }),
            "png" => Some(Self::Png),
            "bgra8" | "bgra" => Some(Self::Bgra8),
            _ => None,
        }
    }

    pub fn to_capture_format(self) -> CaptureFormat {
        match self {
            Self::Jpeg { quality } => CaptureFormat::Jpeg {
                quality: quality.clamp(20, 95),
            },
            Self::Png => CaptureFormat::Png,
            Self::Bgra8 => CaptureFormat::Bgra8,
        }
    }
}

/// Active native capture backend backing a live window/desktop stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowStreamBackendKind {
    MacOsScreenCaptureKitStream,
    MacOsScreenCaptureKitSnapshot,
    WindowsWgcCreateForWindow,
    WindowsPrintWindow,
    LinuxX11XCompositeShm,
    LinuxWaylandPipeWireUnavailable,
    DesktopAdaptiveCapture,
    HeadlessFixture,
    Unavailable,
}

impl WindowStreamBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MacOsScreenCaptureKitStream => "macos_sck_scstream",
            Self::MacOsScreenCaptureKitSnapshot => "macos_sck_snapshot",
            Self::WindowsWgcCreateForWindow => "windows_wgc_create_for_window",
            Self::WindowsPrintWindow => "windows_printwindow",
            Self::LinuxX11XCompositeShm => "linux_x11_xcomposite_shm",
            Self::LinuxWaylandPipeWireUnavailable => "linux_wayland_pipewire_unavailable",
            Self::DesktopAdaptiveCapture => "desktop_adaptive_capture",
            Self::HeadlessFixture => "headless_fixture",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Honest platform capability probe for live single-window & desktop streaming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowStreamCapabilities {
    pub single_window_streaming_supported: bool,
    pub desktop_streaming_supported: bool,
    pub persistent_native_stream: bool,
    pub backend: WindowStreamBackendKind,
    pub backend_name: String,
    pub recommended_fps: u32,
    pub max_fps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}

/// Honestly probes live window/desktop streaming support on the current host.
pub fn probe_window_stream_capabilities() -> WindowStreamCapabilities {
    if is_headless_test_env() {
        return WindowStreamCapabilities {
            single_window_streaming_supported: true,
            desktop_streaming_supported: true,
            persistent_native_stream: false,
            backend: WindowStreamBackendKind::HeadlessFixture,
            backend_name: "headless_window_stream_fixture".to_string(),
            recommended_fps: DEFAULT_STREAM_FPS,
            max_fps: MAX_STREAM_FPS,
            limitation: Some("running in headless test environment".to_string()),
        };
    }

    #[cfg(target_os = "macos")]
    {
        let granted = crate::macos_permissions::preflight_screen_capture_access()
            || crate::macos_permissions::is_sck_live_verified();
        WindowStreamCapabilities {
            single_window_streaming_supported: granted,
            desktop_streaming_supported: granted,
            persistent_native_stream: granted,
            backend: if granted {
                WindowStreamBackendKind::MacOsScreenCaptureKitStream
            } else {
                WindowStreamBackendKind::Unavailable
            },
            backend_name: "macos_screencapturekit_scstream".to_string(),
            recommended_fps: 24,
            max_fps: MAX_STREAM_FPS,
            limitation: if granted {
                None
            } else {
                Some(
                    "Screen Recording permission required in System Settings > Privacy & Security"
                        .to_string(),
                )
            },
        }
    }

    #[cfg(target_os = "windows")]
    {
        let wgc_ready = crate::capture::windows_window::probe_wgc_window_stream_available();
        WindowStreamCapabilities {
            single_window_streaming_supported: true,
            desktop_streaming_supported: true,
            persistent_native_stream: wgc_ready,
            backend: if wgc_ready {
                WindowStreamBackendKind::WindowsWgcCreateForWindow
            } else {
                WindowStreamBackendKind::WindowsPrintWindow
            },
            backend_name: if wgc_ready {
                "windows_wgc_create_for_window".to_string()
            } else {
                "windows_printwindow_fallback".to_string()
            },
            recommended_fps: if wgc_ready { 24 } else { 15 },
            max_fps: MAX_STREAM_FPS,
            limitation: if wgc_ready {
                None
            } else {
                Some(
                    "Windows.Graphics.Capture unavailable; using PrintWindow single-window capture"
                        .to_string(),
                )
            },
        }
    }

    #[cfg(target_os = "linux")]
    {
        let (name, supported, limitation) =
            crate::capture::linux_window::probe_linux_window_stream_backend();
        let display_server = crate::capabilities::current_display_server();
        let desktop_ok = matches!(
            display_server,
            crate::ax_platform::DisplayServerKind::X11
                | crate::ax_platform::DisplayServerKind::Wayland
        );
        let backend = if supported {
            WindowStreamBackendKind::LinuxX11XCompositeShm
        } else if display_server == crate::ax_platform::DisplayServerKind::Wayland {
            WindowStreamBackendKind::LinuxWaylandPipeWireUnavailable
        } else {
            WindowStreamBackendKind::Unavailable
        };
        WindowStreamCapabilities {
            single_window_streaming_supported: supported,
            desktop_streaming_supported: desktop_ok,
            persistent_native_stream: false,
            backend,
            backend_name: name.to_string(),
            recommended_fps: if supported { 15 } else { 10 },
            max_fps: MAX_STREAM_FPS,
            limitation,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        WindowStreamCapabilities {
            single_window_streaming_supported: false,
            desktop_streaming_supported: false,
            persistent_native_stream: false,
            backend: WindowStreamBackendKind::Unavailable,
            backend_name: "unsupported".to_string(),
            recommended_fps: DEFAULT_STREAM_FPS,
            max_fps: MAX_STREAM_FPS,
            limitation: Some(format!(
                "live window streaming is unsupported on {}",
                std::env::consts::OS
            )),
        }
    }
}

/// Configuration for opening a [`WindowStreamSession`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowStreamConfig {
    pub target: StreamTargetKind,
    pub max_fps: u32,
    pub max_dimension: u32,
    pub codec: WindowStreamCodec,
    pub ring_capacity: usize,
    pub skip_identical_frames: bool,
    pub include_cursor_overlay: bool,
    pub max_frame_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_bounds: Option<[i32; 4]>,
}

impl Default for WindowStreamConfig {
    fn default() -> Self {
        Self {
            target: StreamTargetKind::default(),
            max_fps: DEFAULT_STREAM_FPS,
            max_dimension: DEFAULT_STREAM_MAX_DIMENSION,
            codec: WindowStreamCodec::default(),
            ring_capacity: DEFAULT_RING_CAPACITY,
            skip_identical_frames: true,
            include_cursor_overlay: true,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            fallback_bounds: None,
        }
    }
}

impl WindowStreamConfig {
    /// Constructs a sanitized single-window streaming configuration.
    pub fn for_window(
        pid: u32,
        window_id: u64,
        app_name: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            target: StreamTargetKind::Window {
                pid,
                window_id,
                app_name: app_name.into(),
                title: title.into(),
            },
            ..Self::default()
        }
    }

    /// Constructs a sanitized desktop streaming configuration.
    pub fn for_desktop(display_id: Option<u32>) -> Self {
        Self {
            target: StreamTargetKind::Desktop { display_id },
            ..Self::default()
        }
    }

    /// Returns a clamped copy enforcing all hard resource bounds.
    pub fn clamped(mut self) -> Self {
        self.max_fps = self.max_fps.clamp(MIN_STREAM_FPS, MAX_STREAM_FPS);
        self.max_dimension = self
            .max_dimension
            .clamp(MIN_STREAM_MAX_DIMENSION, MAX_STREAM_MAX_DIMENSION);
        self.ring_capacity = self.ring_capacity.clamp(1, MAX_RING_CAPACITY);
        self.max_frame_bytes = self
            .max_frame_bytes
            .clamp(64 * 1024, MAX_ENCODED_FRAME_BYTES);
        if let WindowStreamCodec::Jpeg { quality } = &mut self.codec {
            *quality = (*quality).clamp(20, 95);
        }
        self
    }
}

/// Captured live stream frame containing raw encoded bytes plus optional dirty-rect and cursors.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamedFrame {
    pub session_id: String,
    pub seq: u64,
    pub timestamp_ms: i64,
    pub width: u32,
    pub height: u32,
    pub codec: String,
    pub mime_type: String,
    pub is_keyframe: bool,
    pub frame_hash: u64,
    pub data: Vec<u8>,
    pub dirty_rect: Option<RemoteDirtyRectDto>,
    pub cursor_overlay: Vec<AgentCursorPresenceDto>,
    pub backend: WindowStreamBackendKind,
}

impl StreamedFrame {
    pub fn to_base64(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&self.data)
    }

    /// Converts this engine frame into the canonical wire/UI [`WindowStreamFrameDto`].
    pub fn to_proto_dto(&self) -> WindowStreamFrameDto {
        WindowStreamFrameDto {
            session_id: self.session_id.clone(),
            seq: self.seq,
            timestamp_ms: self.timestamp_ms,
            width: self.width,
            height: self.height,
            codec: self.codec.clone(),
            is_keyframe: self.is_keyframe,
            payload_b64: self.to_base64(),
            cursor_overlay: self.cursor_overlay.clone(),
            dirty_rect: self.dirty_rect,
        }
    }
}

/// Fixed-capacity frame ring buffer implementing a strict latest-frame drop policy.
#[derive(Debug)]
pub struct BoundedFrameRing {
    capacity: usize,
    frames: VecDeque<Arc<StreamedFrame>>,
    dropped_frames: u64,
}

impl BoundedFrameRing {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.clamp(1, MAX_RING_CAPACITY);
        Self {
            capacity: cap,
            frames: VecDeque::with_capacity(cap),
            dropped_frames: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// Pushes a newly captured frame, evicting the oldest unread frame when full.
    pub fn push(&mut self, frame: Arc<StreamedFrame>) {
        while self.frames.len() >= self.capacity {
            let _ = self.frames.pop_front();
            self.dropped_frames = self.dropped_frames.saturating_add(1);
        }
        self.frames.push_back(frame);
    }

    /// Pops the oldest unread frame in FIFO order.
    pub fn pop_oldest(&mut self) -> Option<Arc<StreamedFrame>> {
        self.frames.pop_front()
    }

    /// Drains any stale intermediate frames and returns only the newest frame (latest-frame policy).
    pub fn take_latest(&mut self) -> Option<Arc<StreamedFrame>> {
        if self.frames.len() > 1 {
            let skipped = (self.frames.len() - 1) as u64;
            self.dropped_frames = self.dropped_frames.saturating_add(skipped);
            while self.frames.len() > 1 {
                let _ = self.frames.pop_front();
            }
        }
        self.frames.pop_back()
    }

    /// Peeks at the newest buffered frame without consuming it.
    pub fn peek_latest(&self) -> Option<Arc<StreamedFrame>> {
        self.frames.back().cloned()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

/// Telemetry & operational state snapshot of a [`WindowStreamSession`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowStreamMetrics {
    pub session_id: String,
    pub target: StreamTargetKind,
    pub frames_captured: u64,
    pub frames_deduplicated: u64,
    pub frames_dropped: u64,
    pub last_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame_hash: Option<u64>,
    pub last_capture_ms: i64,
    #[serde(default)]
    pub last_frame_age_ms: u64,
    #[serde(default)]
    pub target_idle: bool,
    pub current_fps_limit: u32,
    pub current_max_dimension: u32,
    pub backend: WindowStreamBackendKind,
    pub closed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
    #[serde(default)]
    pub permission_denied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Summary descriptor for listing active streams on [`WindowStreamHub`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowStreamSessionSummary {
    pub session_id: String,
    pub target: StreamTargetKind,
    pub max_fps: u32,
    pub max_dimension: u32,
    pub backend: WindowStreamBackendKind,
    pub closed: bool,
}

struct SessionInner {
    config: WindowStreamConfig,
    ring: BoundedFrameRing,
    last_rgba: Option<(u32, u32, Vec<u8>)>,
    last_frame_hash: Option<u64>,
    last_capture_instant: Option<Instant>,
    last_capture_ms: i64,
    frames_captured: u64,
    frames_deduplicated: u64,
    backend: WindowStreamBackendKind,
    close_reason: Option<String>,
    permission_denied: bool,
    last_error: Option<String>,
    #[cfg(target_os = "macos")]
    macos_sck_stream: Option<crate::capture::macos_window::MacOsWindowStreamHandle>,
    #[cfg(target_os = "macos")]
    macos_sck_fallback: bool,
}

/// Active single-window or full-desktop live streaming session.
pub struct WindowStreamSession {
    session_id: String,
    capture: Arc<ScreenCaptureEngine>,
    presence: Arc<CursorPresenceHub>,
    inner: Mutex<SessionInner>,
    seq: AtomicU64,
    closed: AtomicBool,
    latest_tx: watch::Sender<Option<Arc<StreamedFrame>>>,
}

impl WindowStreamSession {
    fn new(
        session_id: String,
        config: WindowStreamConfig,
        capture: Arc<ScreenCaptureEngine>,
        presence: Arc<CursorPresenceHub>,
    ) -> Self {
        let clamped = config.clamped();
        let initial_backend = initial_backend_for_target(&clamped.target);
        let ring = BoundedFrameRing::new(clamped.ring_capacity);
        let (latest_tx, _rx) = watch::channel(None);
        Self {
            session_id,
            capture,
            presence,
            inner: Mutex::new(SessionInner {
                config: clamped,
                ring,
                last_rgba: None,
                last_frame_hash: None,
                last_capture_instant: None,
                last_capture_ms: 0,
                frames_captured: 0,
                frames_deduplicated: 0,
                backend: initial_backend,
                close_reason: None,
                permission_denied: false,
                last_error: None,
                #[cfg(target_os = "macos")]
                macos_sck_stream: None,
                #[cfg(target_os = "macos")]
                macos_sck_fallback: false,
            }),
            seq: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            latest_tx,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn config(&self) -> WindowStreamConfig {
        self.inner.lock().config.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Dynamically updates FPS cap, max dimension, and/or codec with strict safety clamping.
    pub fn update_tuning(
        &self,
        max_fps: Option<u32>,
        max_dimension: Option<u32>,
        codec: Option<WindowStreamCodec>,
    ) -> WindowStreamConfig {
        let mut guard = self.inner.lock();
        if let Some(fps) = max_fps {
            guard.config.max_fps = fps.clamp(MIN_STREAM_FPS, MAX_STREAM_FPS);
        }
        if let Some(dim) = max_dimension {
            guard.config.max_dimension =
                dim.clamp(MIN_STREAM_MAX_DIMENSION, MAX_STREAM_MAX_DIMENSION);
        }
        if let Some(mut c) = codec {
            if let WindowStreamCodec::Jpeg { quality } = &mut c {
                *quality = (*quality).clamp(20, 95);
            }
            guard.config.codec = c;
        }
        #[cfg(target_os = "macos")]
        if let Some(ref handle) = guard.macos_sck_stream {
            let _ = handle.update_config(guard.config.max_fps, guard.config.max_dimension);
        }
        guard.config.clone()
    }

    /// Subscribes to the latest-frame watch channel (zero queue growth under slow receivers).
    pub fn subscribe_latest(&self) -> watch::Receiver<Option<Arc<StreamedFrame>>> {
        self.latest_tx.subscribe()
    }

    /// Returns the most recently captured frame without consuming the ring buffer.
    pub fn latest_frame(&self) -> Option<Arc<StreamedFrame>> {
        self.inner.lock().ring.peek_latest()
    }

    /// Drains any stale buffered frames and pops the freshest frame (latest-frame drop policy).
    pub fn drain_latest_frame(&self) -> Option<Arc<StreamedFrame>> {
        self.inner.lock().ring.take_latest()
    }

    /// Captures a frame only when the dynamic FPS interval has elapsed since the previous capture.
    pub fn capture_if_due(&self) -> EngineResult<Option<Arc<StreamedFrame>>> {
        let due = {
            let guard = self.inner.lock();
            match guard.last_capture_instant {
                None => true,
                Some(prev) => {
                    let min_interval =
                        Duration::from_millis((1000u64 / u64::from(guard.config.max_fps.max(1))).max(1));
                    prev.elapsed() >= min_interval
                }
            }
        };
        if !due {
            return Ok(None);
        }
        self.capture_next_frame()
    }

    /// Immediately captures or polls the next dirty frame for this stream session.
    ///
    /// Returns:
    /// - `Ok(Some(frame))` when a new or changed frame was captured and pushed to the bounded ring.
    /// - `Ok(None)` when the frame was unchanged (deduplicated) or native `SCStream` had no new dirty frame.
    /// - `Err(...)` honestly propagating permission denials, window-not-found, or unsupported backends
    ///   without ever synthesizing fake gray frames.
    pub fn capture_next_frame(&self) -> EngineResult<Option<Arc<StreamedFrame>>> {
        if self.is_closed() {
            return Err(RemoteEngineError::Unavailable(format!(
                "window stream session '{}' is closed",
                self.session_id
            )));
        }

        let cfg = self.config();

        #[cfg(target_os = "macos")]
        if cfg.codec == WindowStreamCodec::Bgra8 && !is_headless_test_env() {
            if let StreamTargetKind::Window { window_id, .. } = &cfg.target {
                if self.capture.backend_ref().capture_window_rgba(*window_id)?.is_none() {
                    return self.capture_next_frame_macos_bgra(*window_id, &cfg);
                }
            }
        }

        let captured_rgba = self.capture_target_rgba(&cfg)?;
        let Some((rgba, backend_used)) = captured_rgba else {
            let mut guard = self.inner.lock();
            guard.last_capture_instant = Some(Instant::now());
            guard.frames_deduplicated = guard.frames_deduplicated.saturating_add(1);
            return Ok(None);
        };

        let scaled = downscale_rgba_if_needed(
            rgba,
            Some(cfg.max_dimension),
            Some(cfg.max_dimension),
        );
        let width = scaled.width();
        let height = scaled.height();
        let frame_hash = compute_frame_hash(scaled.as_raw());

        {
            let mut guard = self.inner.lock();
            guard.last_capture_instant = Some(Instant::now());
            guard.backend = backend_used;
            if guard.config.skip_identical_frames && guard.last_frame_hash == Some(frame_hash) {
                guard.frames_deduplicated = guard.frames_deduplicated.saturating_add(1);
                return Ok(None);
            }
        }

        let is_raw_bgra = cfg.codec == WindowStreamCodec::Bgra8;
        let (dirty_rect, next_last_rgba) = if is_raw_bgra {
            // Skip 4MB raw RGBA clone + CPU tile-diff for local in-process BGRA8 streams.
            (None, None)
        } else {
            let dirty = {
                let guard = self.inner.lock();
                match guard.last_rgba.as_ref() {
                    Some((pw, ph, prev_bytes)) if *pw == width && *ph == height => {
                        let tiles =
                            compute_dirty_rects(prev_bytes, scaled.as_raw(), width, height, 64);
                        merge_dirty_rects(&tiles)
                    }
                    _ => None,
                }
            };
            (dirty, Some((width, height, scaled.as_raw().clone())))
        };

        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let encoded = encode_bounded_stream_frame(
            scaled,
            cfg.codec,
            cfg.max_frame_bytes,
            seq,
        )?;

        let cursor_overlay = if cfg.include_cursor_overlay {
            self.presence.snapshot_active()
        } else {
            Vec::new()
        };

        let streamed = Arc::new(StreamedFrame {
            session_id: self.session_id.clone(),
            seq,
            timestamp_ms: encoded.captured_at_ms,
            width: encoded.width,
            height: encoded.height,
            codec: cfg.codec.as_str().to_string(),
            mime_type: encoded.mime_type,
            is_keyframe: true,
            frame_hash,
            data: encoded.data,
            dirty_rect,
            cursor_overlay,
            backend: backend_used,
        });

        {
            let mut guard = self.inner.lock();
            guard.last_rgba = next_last_rgba;
            guard.last_frame_hash = Some(frame_hash);
            guard.last_capture_ms = streamed.timestamp_ms;
            guard.frames_captured = guard.frames_captured.saturating_add(1);
            guard.ring.push(Arc::clone(&streamed));
        }

        let _ = self.latest_tx.send(Some(Arc::clone(&streamed)));
        Ok(Some(streamed))
    }

    fn capture_target_rgba(
        &self,
        cfg: &WindowStreamConfig,
    ) -> EngineResult<Option<(RgbaImage, WindowStreamBackendKind)>> {
        match &cfg.target {
            StreamTargetKind::Desktop { display_id } => {
                let disp = display_id.unwrap_or(0);
                if let Some(rgba) = self.capture.backend_ref().capture_rgba(disp)? {
                    let backend = if is_headless_test_env() {
                        WindowStreamBackendKind::HeadlessFixture
                    } else {
                        WindowStreamBackendKind::DesktopAdaptiveCapture
                    };
                    return Ok(Some((rgba, backend)));
                }
                let frame = self.capture.capture_screen_scaled(
                    disp,
                    CaptureFormat::Png,
                    Some(cfg.max_dimension),
                    Some(cfg.max_dimension),
                )?;
                let rgba = image::load_from_memory(&frame.data)
                    .map(|img| img.to_rgba8())
                    .map_err(|e| RemoteEngineError::Other(format!("desktop frame decode error: {e}")))?;
                let backend = if is_headless_test_env() {
                    WindowStreamBackendKind::HeadlessFixture
                } else {
                    WindowStreamBackendKind::DesktopAdaptiveCapture
                };
                Ok(Some((rgba, backend)))
            }
            StreamTargetKind::Window { window_id, .. } => {
                let wid = *window_id;
                // Backend override path (used by headless fixtures and custom test backends).
                if let Some(rgba) = self.capture.backend_ref().capture_window_rgba(wid)? {
                    let backend = if is_headless_test_env() {
                        WindowStreamBackendKind::HeadlessFixture
                    } else {
                        WindowStreamBackendKind::DesktopAdaptiveCapture
                    };
                    return Ok(Some((rgba, backend)));
                }

                if is_headless_test_env() {
                    if let Some(rgba) = self.capture.backend_ref().capture_rgba(0)? {
                        return Ok(Some((rgba, WindowStreamBackendKind::HeadlessFixture)));
                    }
                    let frame = self.capture.capture_window_by_id(
                        wid,
                        0,
                        cfg.fallback_bounds,
                        Some(cfg.max_dimension),
                        CaptureFormat::Png,
                    )?;
                    let rgba = image::load_from_memory(&frame.data)
                        .map(|img| img.to_rgba8())
                        .map_err(|e| {
                            RemoteEngineError::Other(format!("headless window decode error: {e}"))
                        })?;
                    return Ok(Some((rgba, WindowStreamBackendKind::HeadlessFixture)));
                }

                #[cfg(target_os = "macos")]
                {
                    return self.capture_macos_window_stream_rgba(wid, cfg);
                }

                #[cfg(target_os = "windows")]
                {
                    let rgba =
                        crate::capture::windows_window::capture_window_wgc_first_rgba(wid)?;
                    let backend = if crate::capture::windows_window::probe_wgc_window_stream_available() {
                        WindowStreamBackendKind::WindowsWgcCreateForWindow
                    } else {
                        WindowStreamBackendKind::WindowsPrintWindow
                    };
                    return Ok(Some((rgba, backend)));
                }

                #[cfg(target_os = "linux")]
                {
                    let rgba = crate::capture::linux_window::capture_window_rgba_by_id(wid)?;
                    return Ok(Some((rgba, WindowStreamBackendKind::LinuxX11XCompositeShm)));
                }

                #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
                {
                    Err(RemoteEngineError::Unavailable(format!(
                        "single-window streaming for window_id={wid} is unsupported on {}",
                        std::env::consts::OS
                    )))
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn capture_macos_window_stream_rgba(
        &self,
        window_id: u64,
        cfg: &WindowStreamConfig,
    ) -> EngineResult<Option<(RgbaImage, WindowStreamBackendKind)>> {
        use crate::capture::macos_window::{MacOsWindowStreamHandle, capture_window_rgba_by_id};

        let mut guard = self.inner.lock();
        if !guard.macos_sck_fallback {
            if guard.macos_sck_stream.is_none() {
                match MacOsWindowStreamHandle::start(window_id, cfg.max_fps, cfg.max_dimension) {
                    Ok(handle) => {
                        guard.macos_sck_stream = Some(handle);
                    }
                    Err(err @ RemoteEngineError::PermissionDenied(_))
                    | Err(err @ RemoteEngineError::NotFound(_)) => {
                        // Fail-closed honestly on missing TCC permission or closed window.
                        return Err(err);
                    }
                    Err(err) => {
                        tracing::debug!(
                            window_id,
                            error = %err,
                            "persistent SCStream unavailable; falling back cleanly to fabushi_sck_capture_window"
                        );
                        guard.macos_sck_fallback = true;
                    }
                }
            }

            if let Some(ref mut handle) = guard.macos_sck_stream {
                match handle.poll_latest_rgba() {
                    Ok(Some(native)) => {
                        return Ok(Some((
                            native.rgba,
                            WindowStreamBackendKind::MacOsScreenCaptureKitStream,
                        )));
                    }
                    Ok(None) => {
                        // Before the first SCStream callback arrives, do a clean one-shot SCK
                        // snapshot so viewers see the window immediately rather than waiting idle.
                        if guard.frames_captured == 0 {
                            drop(guard);
                            let rgba = capture_window_rgba_by_id(window_id)?;
                            return Ok(Some((
                                rgba,
                                WindowStreamBackendKind::MacOsScreenCaptureKitSnapshot,
                            )));
                        }
                        return Ok(None);
                    }
                    Err(err @ RemoteEngineError::PermissionDenied(_))
                    | Err(err @ RemoteEngineError::NotFound(_)) => {
                        guard.macos_sck_stream = None;
                        return Err(err);
                    }
                    Err(err) => {
                        tracing::debug!(
                            window_id,
                            error = %err,
                            "persistent SCStream stopped; falling back cleanly to fabushi_sck_capture_window"
                        );
                        guard.macos_sck_stream = None;
                        guard.macos_sck_fallback = true;
                    }
                }
            }
        }
        drop(guard);

        let rgba = capture_window_rgba_by_id(window_id)?;
        Ok(Some((
            rgba,
            WindowStreamBackendKind::MacOsScreenCaptureKitSnapshot,
        )))
    }

    #[cfg(target_os = "macos")]
    fn capture_next_frame_macos_bgra(
        &self,
        window_id: u64,
        cfg: &WindowStreamConfig,
    ) -> EngineResult<Option<Arc<StreamedFrame>>> {
        let Some((width, height, frame_hash, timestamp_ms, bgra, backend_used)) =
            self.capture_macos_window_stream_bgra(window_id, cfg)?
        else {
            let mut guard = self.inner.lock();
            guard.last_capture_instant = Some(Instant::now());
            guard.frames_deduplicated = guard.frames_deduplicated.saturating_add(1);
            return Ok(None);
        };

        {
            let mut guard = self.inner.lock();
            guard.last_capture_instant = Some(Instant::now());
            guard.backend = backend_used;
            if guard.config.skip_identical_frames && guard.last_frame_hash == Some(frame_hash) {
                guard.frames_deduplicated = guard.frames_deduplicated.saturating_add(1);
                return Ok(None);
            }
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let cursor_overlay = if cfg.include_cursor_overlay {
            self.presence.snapshot_active()
        } else {
            Vec::new()
        };
        let effective_ts = if timestamp_ms > 0 {
            timestamp_ms
        } else {
            chrono::Utc::now().timestamp_millis()
        };

        let streamed = Arc::new(StreamedFrame {
            session_id: self.session_id.clone(),
            seq,
            timestamp_ms: effective_ts,
            width,
            height,
            codec: "bgra8".to_string(),
            mime_type: "application/octet-stream".to_string(),
            is_keyframe: true,
            frame_hash,
            data: bgra,
            dirty_rect: None,
            cursor_overlay,
            backend: backend_used,
        });

        {
            let mut guard = self.inner.lock();
            guard.last_rgba = None;
            guard.last_frame_hash = Some(frame_hash);
            guard.last_capture_ms = streamed.timestamp_ms;
            guard.frames_captured = guard.frames_captured.saturating_add(1);
            guard.ring.push(Arc::clone(&streamed));
        }

        let _ = self.latest_tx.send(Some(Arc::clone(&streamed)));
        Ok(Some(streamed))
    }

    #[cfg(target_os = "macos")]
    #[allow(clippy::type_complexity)]
    fn capture_macos_window_stream_bgra(
        &self,
        window_id: u64,
        cfg: &WindowStreamConfig,
    ) -> EngineResult<Option<(u32, u32, u64, i64, Vec<u8>, WindowStreamBackendKind)>> {
        use crate::capture::macos_window::{MacOsWindowStreamHandle, capture_window_by_id};

        let mut guard = self.inner.lock();
        if !guard.macos_sck_fallback {
            if guard.macos_sck_stream.is_none() {
                match MacOsWindowStreamHandle::start(window_id, cfg.max_fps, cfg.max_dimension) {
                    Ok(handle) => {
                        guard.macos_sck_stream = Some(handle);
                    }
                    Err(err @ RemoteEngineError::PermissionDenied(_))
                    | Err(err @ RemoteEngineError::NotFound(_)) => {
                        return Err(err);
                    }
                    Err(err) => {
                        tracing::debug!(
                            window_id,
                            error = %err,
                            "persistent SCStream unavailable (BGRA8); falling back cleanly to fabushi_sck_capture_window"
                        );
                        guard.macos_sck_fallback = true;
                    }
                }
            }

            if let Some(ref mut handle) = guard.macos_sck_stream {
                match handle.poll_latest_bgra() {
                    Ok(Some(native)) => {
                        return Ok(Some((
                            native.width,
                            native.height,
                            native.frame_hash,
                            native.timestamp_ms,
                            native.bgra,
                            WindowStreamBackendKind::MacOsScreenCaptureKitStream,
                        )));
                    }
                    Ok(None) => {
                        if guard.frames_captured == 0 {
                            drop(guard);
                            let frame = capture_window_by_id(
                                window_id,
                                Some(cfg.max_dimension),
                                CaptureFormat::Bgra8,
                                0,
                            )?;
                            let hash = compute_frame_hash(&frame.data);
                            return Ok(Some((
                                frame.width,
                                frame.height,
                                hash,
                                frame.captured_at_ms,
                                frame.data,
                                WindowStreamBackendKind::MacOsScreenCaptureKitSnapshot,
                            )));
                        }
                        return Ok(None);
                    }
                    Err(err @ RemoteEngineError::PermissionDenied(_))
                    | Err(err @ RemoteEngineError::NotFound(_)) => {
                        guard.macos_sck_stream = None;
                        return Err(err);
                    }
                    Err(err) => {
                        tracing::debug!(
                            window_id,
                            error = %err,
                            "persistent SCStream stopped (BGRA8); falling back cleanly to fabushi_sck_capture_window"
                        );
                        guard.macos_sck_stream = None;
                        guard.macos_sck_fallback = true;
                    }
                }
            }
        }
        drop(guard);

        let frame = capture_window_by_id(
            window_id,
            Some(cfg.max_dimension),
            CaptureFormat::Bgra8,
            0,
        )?;
        let hash = compute_frame_hash(&frame.data);
        Ok(Some((
            frame.width,
            frame.height,
            hash,
            frame.captured_at_ms,
            frame.data,
            WindowStreamBackendKind::MacOsScreenCaptureKitSnapshot,
        )))
    }

    #[cfg(target_os = "macos")]
    fn macos_stream_wait_token(&self) -> Option<(u64, u64)> {
        let guard = self.inner.lock();
        guard.macos_sck_stream.as_ref().and_then(|h| h.wait_token())
    }

    /// Spawns a bounded background Tokio pump pushing dirty frames at `config.max_fps` until closed.
    pub fn spawn_background_pump(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let session = Arc::clone(self);
        tokio::spawn(async move {
            let mut consecutive_errors = 0u32;
            let mut last_emit_instant: Option<Instant> = None;
            while !session.is_closed() {
                let iter_start = Instant::now();
                let fps = session.config().max_fps.clamp(MIN_STREAM_FPS, MAX_STREAM_FPS);
                let min_interval = Duration::from_micros(1_000_000u64 / u64::from(fps));

                // Event-driven wakeup on macOS persistent SCStream: wait on native pthread_cond_t
                // (up to 120ms) outside `self.inner` mutex so `close()` and `update_tuning()`
                // never block, then emit immediately as soon as SCStream pushes a dirty frame.
                #[cfg(target_os = "macos")]
                let waited_on_sck = if !is_headless_test_env() {
                    if let Some((handle_id, last_seen_seq)) = session.macos_stream_wait_token() {
                        let _has_new = tokio::task::spawn_blocking(move || {
                            crate::capture::macos_window::wait_for_stream_handle_frame(
                                handle_id,
                                last_seen_seq,
                                120,
                            )
                        })
                        .await
                        .unwrap_or(false);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                #[cfg(not(target_os = "macos"))]
                let waited_on_sck = false;

                if session.is_closed() {
                    break;
                }

                let session_for_blocking = Arc::clone(&session);
                let result = tokio::task::spawn_blocking(move || {
                    session_for_blocking.capture_next_frame()
                })
                .await;

                match result {
                    Ok(Ok(Some(_))) => {
                        consecutive_errors = 0;
                        session.inner.lock().last_error = None;
                        let now = Instant::now();
                        if let Some(prev) = last_emit_instant {
                            if let Some(remaining) =
                                min_interval.checked_sub(now.saturating_duration_since(prev))
                            {
                                if !remaining.is_zero() {
                                    tokio::time::sleep(remaining).await;
                                }
                            }
                        } else if !waited_on_sck {
                            if let Some(remaining) = min_interval.checked_sub(iter_start.elapsed()) {
                                if !remaining.is_zero() {
                                    tokio::time::sleep(remaining).await;
                                }
                            }
                        }
                        last_emit_instant = Some(Instant::now());
                    }
                    Ok(Ok(None)) => {
                        consecutive_errors = 0;
                        if waited_on_sck {
                            if iter_start.elapsed() < Duration::from_millis(2) {
                                tokio::time::sleep(Duration::from_millis(2)).await;
                            }
                        } else if let Some(remaining) = min_interval.checked_sub(iter_start.elapsed())
                        {
                            if !remaining.is_zero() {
                                tokio::time::sleep(remaining).await;
                            }
                        }
                    }
                    Ok(Err(RemoteEngineError::PermissionDenied(msg))) => {
                        session.close_with_reason(msg, true);
                        break;
                    }
                    Ok(Err(RemoteEngineError::NotFound(msg)))
                    | Ok(Err(RemoteEngineError::InvalidArgument(msg))) => {
                        session.close_with_reason(msg, false);
                        break;
                    }
                    Ok(Err(err)) => {
                        consecutive_errors = consecutive_errors.saturating_add(1).min(8);
                        let err_msg = err.to_string();
                        let had_any_frame = {
                            let mut guard = session.inner.lock();
                            guard.last_error = Some(err_msg.clone());
                            guard.frames_captured > 0
                        };
                        if !had_any_frame && consecutive_errors >= 5 {
                            session.close_with_reason(err_msg, false);
                            break;
                        }
                        if !had_any_frame {
                            let _ = session.latest_tx.send_modify(|_| {});
                        }
                        let base_ms = (1000u64 / u64::from(fps)).max(16);
                        let backoff_ms =
                            (base_ms * u64::from(1u32 << consecutive_errors.min(4))).min(2000);
                        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    }
                    Err(join_err) => {
                        consecutive_errors = consecutive_errors.saturating_add(1).min(8);
                        let err_msg = format!("capture worker failed: {join_err}");
                        let had_any_frame = {
                            let mut guard = session.inner.lock();
                            guard.last_error = Some(err_msg.clone());
                            guard.frames_captured > 0
                        };
                        if !had_any_frame && consecutive_errors >= 3 {
                            session.close_with_reason(err_msg, false);
                            break;
                        }
                        let base_ms = (1000u64 / u64::from(fps)).max(16);
                        let backoff_ms =
                            (base_ms * u64::from(1u32 << consecutive_errors.min(4))).min(2000);
                        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    }
                }
            }
        })
    }

    /// Returns a metrics snapshot for telemetry & diagnostics.
    pub fn metrics(&self) -> WindowStreamMetrics {
        let guard = self.inner.lock();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let last_frame_age_ms = if guard.last_capture_ms > 0 {
            now_ms.saturating_sub(guard.last_capture_ms).max(0) as u64
        } else {
            0
        };
        let target_idle = !self.is_closed()
            && guard.frames_captured > 0
            && last_frame_age_ms >= 1_500;
        WindowStreamMetrics {
            session_id: self.session_id.clone(),
            target: guard.config.target.clone(),
            frames_captured: guard.frames_captured,
            frames_deduplicated: guard.frames_deduplicated,
            frames_dropped: guard.ring.dropped_frames(),
            last_seq: self.seq.load(Ordering::Relaxed),
            last_frame_hash: guard.last_frame_hash,
            last_capture_ms: guard.last_capture_ms,
            last_frame_age_ms,
            target_idle,
            current_fps_limit: guard.config.max_fps,
            current_max_dimension: guard.config.max_dimension,
            backend: guard.backend,
            closed: self.is_closed(),
            close_reason: guard.close_reason.clone(),
            permission_denied: guard.permission_denied,
            last_error: guard.last_error.clone(),
        }
    }

    /// Closes this streaming session with an honest terminal reason and immediately wakes any
    /// `subscribe_latest()` listeners so UI never remains stuck in `Connecting`.
    pub fn close_with_reason(&self, reason: impl Into<String>, permission_denied: bool) {
        let reason_str = reason.into();
        {
            let mut guard = self.inner.lock();
            if guard.close_reason.is_none() && !reason_str.trim().is_empty() {
                guard.close_reason = Some(reason_str.clone());
            }
            if permission_denied {
                guard.permission_denied = true;
            }
            if !reason_str.trim().is_empty() {
                guard.last_error = Some(reason_str);
            }
        }
        self.close();
        let _ = self.latest_tx.send_modify(|_| {});
    }

    /// Closes this streaming session and releases any active native capture handles.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let mut guard = self.inner.lock();
        #[cfg(target_os = "macos")]
        if let Some(mut handle) = guard.macos_sck_stream.take() {
            handle.stop();
        }
        guard.ring.clear();
        guard.last_rgba = None;
    }
}

impl Drop for WindowStreamSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Manages bounded concurrent live single-window & desktop streaming sessions.
pub struct WindowStreamHub {
    capture: Arc<ScreenCaptureEngine>,
    presence: Arc<CursorPresenceHub>,
    sessions: RwLock<HashMap<String, Arc<WindowStreamSession>>>,
}

impl WindowStreamHub {
    pub fn new(capture: Arc<ScreenCaptureEngine>, presence: Arc<CursorPresenceHub>) -> Self {
        Self {
            capture,
            presence,
            sessions: RwLock::new(HashMap::new()),
        }
    }

    pub fn capabilities(&self) -> WindowStreamCapabilities {
        probe_window_stream_capabilities()
    }

    /// Opens a new bounded streaming session with a freshly generated session ID.
    pub fn open_session(&self, config: WindowStreamConfig) -> EngineResult<Arc<WindowStreamSession>> {
        let sid = format!("wstream-{}", uuid::Uuid::new_v4().simple());
        self.open_session_with_id(sid, config)
    }

    /// Opens a new bounded streaming session under a caller-supplied `session_id`.
    pub fn open_session_with_id(
        &self,
        session_id: impl Into<String>,
        config: WindowStreamConfig,
    ) -> EngineResult<Arc<WindowStreamSession>> {
        let sid = session_id.into().trim().to_string();
        if sid.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "window stream session_id must not be empty".to_string(),
            ));
        }

        let mut map = self.sessions.write();
        // Prune closed sessions before checking capacity.
        map.retain(|_, s| !s.is_closed());
        if !map.contains_key(&sid) && map.len() >= MAX_ACTIVE_STREAM_SESSIONS {
            return Err(RemoteEngineError::Unavailable(format!(
                "maximum concurrent window stream sessions ({MAX_ACTIVE_STREAM_SESSIONS}) reached"
            )));
        }

        if let Some(existing) = map.remove(&sid) {
            existing.close();
        }

        let session = Arc::new(WindowStreamSession::new(
            sid.clone(),
            config,
            Arc::clone(&self.capture),
            Arc::clone(&self.presence),
        ));
        map.insert(sid, Arc::clone(&session));
        Ok(session)
    }

    pub fn get_session(&self, session_id: &str) -> Option<Arc<WindowStreamSession>> {
        self.sessions
            .read()
            .get(session_id.trim())
            .filter(|s| !s.is_closed())
            .cloned()
    }

    /// Returns a fresh cached [`crate::capture::CapturedFrame`] from any open stream session
    /// matching `target` (when captured within `max_age_ms`) so trajectory step recording can
    /// reuse a live frame with zero extra OS capture overhead.
    pub fn find_fresh_frame_for_target(
        &self,
        target: &gpui_telegram_proto::ActionTarget,
        max_age_ms: u64,
    ) -> Option<crate::capture::CapturedFrame> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let sessions: Vec<Arc<WindowStreamSession>> = self
            .sessions
            .read()
            .values()
            .filter(|s| !s.is_closed())
            .cloned()
            .collect();
        for sess in sessions {
            let cfg_target = sess.config().target;
            let matches_target = match (target, &cfg_target) {
                (
                    gpui_telegram_proto::ActionTarget::Window { window_id, .. },
                    StreamTargetKind::Window {
                        window_id: swid, ..
                    },
                ) => *window_id > 0 && *window_id == *swid,
                (
                    gpui_telegram_proto::ActionTarget::Desktop { display_id },
                    StreamTargetKind::Desktop {
                        display_id: sdisp,
                    },
                ) => {
                    let wanted = display_id.parse::<u32>().ok().unwrap_or(0);
                    sdisp.unwrap_or(0) == wanted
                }
                _ => false,
            };
            if !matches_target {
                continue;
            }
            if let Some(frame) = sess.latest_frame() {
                let age_ms = now_ms.saturating_sub(frame.timestamp_ms).max(0) as u64;
                if age_ms <= max_age_ms && !frame.data.is_empty() && frame.width > 0 && frame.height > 0 {
                    return Some(crate::capture::CapturedFrame {
                        width: frame.width,
                        height: frame.height,
                        mime_type: frame.mime_type.clone(),
                        data: frame.data.clone(),
                        captured_at_ms: frame.timestamp_ms,
                        display_id: 0,
                        seq: frame.seq,
                    });
                }
            }
        }
        None
    }

    pub fn list_sessions(&self) -> Vec<WindowStreamSessionSummary> {
        let mut out: Vec<WindowStreamSessionSummary> = self
            .sessions
            .read()
            .values()
            .map(|s| {
                let m = s.metrics();
                WindowStreamSessionSummary {
                    session_id: m.session_id,
                    target: m.target,
                    max_fps: m.current_fps_limit,
                    max_dimension: m.current_max_dimension,
                    backend: m.backend,
                    closed: m.closed,
                }
            })
            .collect();
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    pub fn active_session_count(&self) -> usize {
        self.sessions
            .read()
            .values()
            .filter(|s| !s.is_closed())
            .count()
    }

    pub fn close_session(&self, session_id: &str) -> bool {
        if let Some(sess) = self.sessions.write().remove(session_id.trim()) {
            sess.close();
            true
        } else {
            false
        }
    }

    pub fn close_all(&self) {
        let sessions: Vec<Arc<WindowStreamSession>> =
            self.sessions.write().drain().map(|(_, s)| s).collect();
        for s in sessions {
            s.close();
        }
    }
}

fn initial_backend_for_target(target: &StreamTargetKind) -> WindowStreamBackendKind {
    if is_headless_test_env() {
        return WindowStreamBackendKind::HeadlessFixture;
    }
    match target {
        StreamTargetKind::Desktop { .. } => WindowStreamBackendKind::DesktopAdaptiveCapture,
        StreamTargetKind::Window { .. } => probe_window_stream_capabilities().backend,
    }
}

fn merge_dirty_rects(tiles: &[RemoteDirtyRectDto]) -> Option<RemoteDirtyRectDto> {
    let first = tiles.first()?;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x.saturating_add(first.width);
    let mut max_y = first.y.saturating_add(first.height);
    for tile in &tiles[1..] {
        min_x = min_x.min(tile.x);
        min_y = min_y.min(tile.y);
        max_x = max_x.max(tile.x.saturating_add(tile.width));
        max_y = max_y.max(tile.y.saturating_add(tile.height));
    }
    Some(RemoteDirtyRectDto {
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x),
        height: max_y.saturating_sub(min_y),
    })
}

fn encode_bounded_stream_frame(
    rgba: RgbaImage,
    codec: WindowStreamCodec,
    max_frame_bytes: usize,
    seq: u64,
) -> EngineResult<crate::capture::CapturedFrame> {
    match codec {
        WindowStreamCodec::Bgra8 => {
            let primary = encode_rgba_image(rgba, CaptureFormat::Bgra8, 0, seq)?;
            let bgra_cap = (MAX_STREAM_MAX_DIMENSION as usize)
                * (MAX_STREAM_MAX_DIMENSION as usize)
                * 4;
            if primary.data.len() <= max_frame_bytes.max(bgra_cap) {
                return Ok(primary);
            }
            Err(RemoteEngineError::InvalidArgument(format!(
                "encoded bgra8 frame ({} bytes) exceeds maximum raw frame budget ({bgra_cap})",
                primary.data.len()
            )))
        }
        WindowStreamCodec::Png => {
            let primary = encode_rgba_image(rgba, CaptureFormat::Png, 0, seq)?;
            if primary.data.len() <= max_frame_bytes {
                return Ok(primary);
            }
            Err(RemoteEngineError::InvalidArgument(format!(
                "encoded png frame ({} bytes) exceeds bounded max_frame_bytes ({max_frame_bytes})",
                primary.data.len()
            )))
        }
        WindowStreamCodec::Jpeg { quality } => {
            let primary = encode_rgba_image(
                rgba.clone(),
                CaptureFormat::Jpeg {
                    quality: quality.clamp(20, 95),
                },
                0,
                seq,
            )?;
            if primary.data.len() <= max_frame_bytes {
                return Ok(primary);
            }
            for fallback_q in [quality.min(55), 36u8] {
                let candidate = encode_rgba_image(
                    rgba.clone(),
                    CaptureFormat::Jpeg {
                        quality: fallback_q,
                    },
                    0,
                    seq,
                )?;
                if candidate.data.len() <= max_frame_bytes {
                    return Ok(candidate);
                }
            }
            Err(RemoteEngineError::InvalidArgument(format!(
                "encoded jpeg frame ({} bytes) exceeds bounded max_frame_bytes ({max_frame_bytes})",
                primary.data.len()
            )))
        }
    }
}
