//! Zero-PNG-overhead native BGRA8 frame surface for CEF OSR frames + macOS Mach IOSurface pipe.
//!
//! GPUI 0.2.2 uploads `gpui::RenderImage` directly as `MTLPixelFormat::BGRA8Unorm` (macOS),
//! Vulkan BGRA (Linux), and D3D11 BGRA (Windows). Receiving native BGRA8 directly from CEF
//! (`IOSurface` over Mach ports on macOS, BGRA `CpuFrame` on Linux/Windows) avoids all PNG
//! encode/decode and R/B channel swaps on the live rendering hot path!

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageFormat, RgbaImage};

/// Maximum number of recycled BGRA8 pixel buffers retained per active tab surface.
/// Bounded to 3 buffers (~25 MB max at 1080p) so steady-state frame delivery runs with zero
/// repeated `mmap`/`munmap` page-fault storms while capping memory footprint per tab.
pub const MAX_POOLED_BUFFERS_PER_TAB: usize = 3;

/// Hard upper bound on a single pooled BGRA buffer (64 MiB covers 4K+ frames).
const MAX_RECYCLABLE_BUFFER_BYTES: usize = 64 * 1024 * 1024;

/// Sliding window for measuring real frame delivery FPS.
const FPS_WINDOW: Duration = Duration::from_secs(1);

/// Maximum timestamp entries kept in the 1-second delivery FPS window.
const MAX_FPS_WINDOW_SAMPLES: usize = 512;

/// Thread-safe RAII handle owning a CoreFoundation-retained macOS `IOSurfaceRef` with a balanced
/// `IOSurfaceIncrementUseCount` / `IOSurfaceDecrementUseCount` hold so Chromium/CEF never reuses
/// the backing GPU surface while GPUI is compositing it zero-copy.
#[cfg(target_os = "macos")]
pub struct RetainedIoSurface {
    ptr: *mut std::ffi::c_void,
}

#[cfg(target_os = "macos")]
unsafe impl Send for RetainedIoSurface {}

#[cfg(target_os = "macos")]
unsafe impl Sync for RetainedIoSurface {}

#[cfg(target_os = "macos")]
impl std::fmt::Debug for RetainedIoSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedIoSurface")
            .field("ptr", &(self.ptr as usize))
            .finish()
    }
}

#[cfg(target_os = "macos")]
impl RetainedIoSurface {
    /// Wraps an already-owned (`+1` retain count, e.g. from `IOSurfaceLookupFromMachPort`)
    /// `IOSurfaceRef` and increments its in-use count. Returns `None` if `ptr` is null.
    ///
    /// # Safety
    /// `ptr` must be a valid owned `IOSurfaceRef` (or null). Ownership transfers to `Self`, which
    /// decrements its use count and calls `CFRelease` on `Drop`.
    pub unsafe fn from_owned_ptr(ptr: *mut std::ffi::c_void) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        unsafe {
            mach_pipe::increment_use_count(ptr);
        }
        Some(Self { ptr })
    }

    /// Returns the raw `IOSurfaceRef` pointer (`*mut c_void`), valid while `self` is alive.
    #[inline]
    pub fn as_ptr(&self) -> *mut std::ffi::c_void {
        self.ptr
    }
}

#[cfg(target_os = "macos")]
impl Drop for RetainedIoSurface {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                mach_pipe::decrement_use_count(self.ptr);
                mach_pipe::cf_release(self.ptr);
            }
        }
    }
}

/// Immutable native BGRA8 frame delivered by the CEF 156 sidecar.
#[derive(Clone, Debug)]
pub struct BgraFrame {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    /// Tightly packed `width * height * 4` bytes in native BGRA8 order.
    /// On macOS zero-copy `IOSurface` frames (`io_surface.is_some()`), this is intentionally empty
    /// to eliminate GPU->CPU `memcpy` on the live 60–120 FPS hot path; callers needing CPU bytes
    /// should call [`BgraFrame::readback_bgra_pixels`] or [`BgraFrame::to_png_bytes`].
    pub bgra: Arc<Vec<u8>>,
    /// Retained macOS GPU `IOSurfaceRef` for zero-copy Metal `CVPixelBuffer` compositing.
    #[cfg(target_os = "macos")]
    pub io_surface: Option<Arc<RetainedIoSurface>>,
    /// Monotonic capture timestamp used for frame-stall and freeze detection.
    pub captured_at: Instant,
}

impl BgraFrame {
    /// Age of this frame in milliseconds since capture.
    pub fn age_ms(&self) -> u64 {
        self.captured_at.elapsed().as_millis() as u64
    }

    /// Returns the raw macOS `IOSurfaceRef` pointer (`*mut c_void`) when this frame is backed by
    /// a zero-copy GPU `IOSurface`, or `None` on CPU-backed frames / non-macOS platforms.
    #[inline]
    pub fn io_surface_ptr(&self) -> Option<*mut std::ffi::c_void> {
        #[cfg(target_os = "macos")]
        {
            self.io_surface.as_ref().map(|s| s.as_ptr())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Returns tightly packed `width * height * 4` BGRA8 pixel bytes for this frame.
    ///
    /// Returns a clone of `self.bgra` if CPU bytes are already populated; otherwise on macOS
    /// performs an on-demand `IOSurfaceLock(READ_ONLY)` readback from `self.io_surface`.
    pub fn readback_bgra_pixels(&self) -> Option<Vec<u8>> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if self.width == 0 || self.height == 0 || expected == 0 {
            return None;
        }
        if self.bgra.len() >= expected {
            return Some(self.bgra[..expected].to_vec());
        }
        #[cfg(target_os = "macos")]
        if let Some(ref surface) = self.io_surface {
            return mach_pipe::readback_iosurface_bgra(surface.as_ptr(), self.width, self.height);
        }
        None
    }

    /// Encodes the BGRA8 frame as RGBA8 PNG bytes on demand (for agent tools / chat thumbnails).
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "frame dimensions overflow".to_string())?;
        if self.width == 0 || self.height == 0 {
            return Err("invalid BGRA frame dimensions".to_string());
        }
        let mut rgba = if self.bgra.len() >= expected {
            self.bgra[..expected].to_vec()
        } else if let Some(pixels) = self.readback_bgra_pixels() {
            pixels
        } else {
            return Err("invalid BGRA frame dimensions".to_string());
        };
        if rgba.len() != expected {
            return Err("invalid BGRA frame dimensions".to_string());
        }
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let img = RgbaImage::from_raw(self.width, self.height, rgba)
            .ok_or_else(|| "failed creating RGBA image from BGRA frame".to_string())?;
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut out, ImageFormat::Png)
            .map_err(|e| format!("failed encoding frame PNG: {e}"))?;
        Ok(out.into_inner())
    }
}

pub type FrameWaker = Arc<dyn Fn() + Send + Sync>;

/// Monotonic transport, coalescing, decode-latency, and buffer-pool telemetry for a
/// [`TabSurfaceFrame`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTransportStats {
    /// Total decoded BGRA frames published into this surface.
    pub frames_pushed: u64,
    /// Total frames claimed by a consumer via [`TabSurfaceFrame::take_latest_if_newer`].
    pub frames_consumed: u64,
    /// Encoded/IOSurface frames coalesced and dropped BEFORE Base64 decode or pixel copy.
    pub dropped_pre_decode: u64,
    /// Decoded frames overwritten in `latest` before a UI consumer claimed them.
    pub dropped_unconsumed: u64,
    /// Most recent decode/copy duration in microseconds.
    pub last_decode_us: u64,
    /// Cumulative mean decode/copy duration in microseconds across recorded samples.
    pub avg_decode_us: u64,
    /// Peak observed decode/copy duration in microseconds.
    pub max_decode_us: u64,
    /// Real frame delivery rate measured over the trailing 1-second monotonic window.
    pub delivery_fps: u32,
    /// Buffer requests fulfilled from the recycled pool with zero heap allocation.
    pub pool_hits: u64,
    /// Buffer requests that required a fresh heap allocation.
    pub pool_misses: u64,
    /// Recycled buffers currently sitting warm in this tab's pool.
    pub pool_available: usize,
    /// Total pixel buffers returned to this tab's recycle pool.
    pub buffers_recycled: u64,
}

impl FrameTransportStats {
    /// Total frames dropped across both pre-decode coalescing and unconsumed overwrites.
    pub fn total_dropped(&self) -> u64 {
        self.dropped_pre_decode.saturating_add(self.dropped_unconsumed)
    }

    /// Ratio `[0.0, 1.0]` of buffer acquisitions satisfied by the recycled pool.
    pub fn pool_hit_rate(&self) -> f64 {
        let total = self.pool_hits.saturating_add(self.pool_misses);
        if total == 0 {
            0.0
        } else {
            self.pool_hits as f64 / total as f64
        }
    }
}

#[derive(Default)]
struct FrameTimingState {
    last_frame_at: Option<Instant>,
    recent_pushes: VecDeque<Instant>,
}

impl FrameTimingState {
    fn prune(&mut self, now: Instant) {
        while let Some(&front) = self.recent_pushes.front() {
            if now.saturating_duration_since(front) > FPS_WINDOW {
                self.recent_pushes.pop_front();
            } else {
                break;
            }
        }
    }

    fn record_push(&mut self, now: Instant) {
        self.last_frame_at = Some(now);
        self.prune(now);
        if self.recent_pushes.len() >= MAX_FPS_WINDOW_SAMPLES {
            self.recent_pushes.pop_front();
        }
        self.recent_pushes.push_back(now);
    }

    fn delivery_fps(&mut self, now: Instant) -> u32 {
        self.prune(now);
        self.recent_pushes.len().min(u32::MAX as usize) as u32
    }
}

/// Per-tab latest BGRA8 surface updated by the engine reader or macOS Mach IOSurface thread.
pub struct TabSurfaceFrame {
    latest: Mutex<Option<BgraFrame>>,
    /// Bounded pool of reusable pixel `Vec<u8>` allocations (`<= MAX_POOLED_BUFFERS_PER_TAB`).
    buffer_pool: Mutex<Vec<Vec<u8>>>,
    generation: AtomicU64,
    frame_count: AtomicU64,
    frames_consumed: AtomicU64,
    dropped_pre_decode: AtomicU64,
    dropped_unconsumed: AtomicU64,
    last_decode_us: AtomicU64,
    total_decode_us: AtomicU64,
    decode_samples: AtomicU64,
    max_decode_us: AtomicU64,
    pool_hits: AtomicU64,
    pool_misses: AtomicU64,
    buffers_recycled: AtomicU64,
    timing: Mutex<FrameTimingState>,
    /// Epoch milliseconds of the most recent direct human interaction on this tab (lock-free).
    last_user_activity_ms: AtomicI64,
    waker: Mutex<Option<FrameWaker>>,
    frame_watch: tokio::sync::watch::Sender<u64>,
}

impl std::fmt::Debug for TabSurfaceFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TabSurfaceFrame")
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .field("frame_count", &self.frame_count.load(Ordering::Relaxed))
            .field(
                "dropped_pre_decode",
                &self.dropped_pre_decode.load(Ordering::Relaxed),
            )
            .field(
                "dropped_unconsumed",
                &self.dropped_unconsumed.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl Default for TabSurfaceFrame {
    fn default() -> Self {
        Self::new()
    }
}

impl TabSurfaceFrame {
    pub fn new() -> Self {
        let (frame_watch, _) = tokio::sync::watch::channel(0u64);
        Self {
            latest: Mutex::new(None),
            buffer_pool: Mutex::new(Vec::with_capacity(MAX_POOLED_BUFFERS_PER_TAB)),
            generation: AtomicU64::new(0),
            frame_count: AtomicU64::new(0),
            frames_consumed: AtomicU64::new(0),
            dropped_pre_decode: AtomicU64::new(0),
            dropped_unconsumed: AtomicU64::new(0),
            last_decode_us: AtomicU64::new(0),
            total_decode_us: AtomicU64::new(0),
            decode_samples: AtomicU64::new(0),
            max_decode_us: AtomicU64::new(0),
            pool_hits: AtomicU64::new(0),
            pool_misses: AtomicU64::new(0),
            buffers_recycled: AtomicU64::new(0),
            timing: Mutex::new(FrameTimingState::default()),
            last_user_activity_ms: AtomicI64::new(0),
            waker: Mutex::new(None),
            frame_watch,
        }
    }

    /// Acquires a cleared `Vec<u8>` with capacity `>= min_capacity` from this tab's bounded
    /// recycle pool when a suitably sized buffer is available, avoiding repeated 8–20 MB
    /// `mmap`/`munmap` page-fault storms on the hot frame delivery path.
    pub fn acquire_buffer(&self, min_capacity: usize) -> Vec<u8> {
        if min_capacity == 0 {
            return Vec::new();
        }
        let max_acceptable = min_capacity
            .saturating_mul(2)
            .max(min_capacity.saturating_add(256 * 1024));
        if let Ok(mut pool) = self.buffer_pool.lock() {
            let mut best_idx: Option<usize> = None;
            let mut best_cap = usize::MAX;
            for (idx, buf) in pool.iter().enumerate() {
                let cap = buf.capacity();
                if cap >= min_capacity && cap <= max_acceptable && cap < best_cap {
                    best_cap = cap;
                    best_idx = Some(idx);
                }
            }
            if let Some(idx) = best_idx {
                let mut buf = pool.swap_remove(idx);
                buf.clear();
                drop(pool);
                self.pool_hits.fetch_add(1, Ordering::Relaxed);
                return buf;
            }
        }
        self.pool_misses.fetch_add(1, Ordering::Relaxed);
        Vec::with_capacity(min_capacity)
    }

    /// Returns a pixel `Vec<u8>` back to this tab's bounded recycle pool (`<= 3` buffers)
    /// while preserving its heap allocation (`len = 0`, unchanged `capacity`).
    pub fn recycle_buffer(&self, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        if cap == 0 || cap > MAX_RECYCLABLE_BUFFER_BYTES {
            return;
        }
        buf.clear();
        if let Ok(mut pool) = self.buffer_pool.lock() {
            if pool.len() >= MAX_POOLED_BUFFERS_PER_TAB {
                pool.remove(0);
            }
            pool.push(buf);
            drop(pool);
            self.buffers_recycled.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Attempts to reclaim the underlying `Vec<u8>` from an `Arc<Vec<u8>>` if this caller holds
    /// the sole strong reference, recycling it into the bounded buffer pool.
    pub fn recycle_arc_buffer(&self, bgra: Arc<Vec<u8>>) -> bool {
        match Arc::try_unwrap(bgra) {
            Ok(vec) => {
                self.recycle_buffer(vec);
                true
            }
            Err(_) => false,
        }
    }

    /// Reclaims and recycles a superseded [`BgraFrame`]'s pixel buffer if uniquely owned.
    pub fn recycle_frame(&self, frame: BgraFrame) -> bool {
        self.recycle_arc_buffer(frame.bgra)
    }

    /// Records `count` frames coalesced/dropped prior to Base64 decode or IOSurface pixel copy.
    pub fn record_dropped_pre_decode(&self, count: u64) {
        if count > 0 {
            self.dropped_pre_decode.fetch_add(count, Ordering::Relaxed);
        }
    }

    /// Records a single frame decode/copy duration in microseconds.
    pub fn record_decode_us(&self, decode_us: u64) {
        self.last_decode_us.store(decode_us, Ordering::Relaxed);
        self.total_decode_us.fetch_add(decode_us, Ordering::Relaxed);
        self.decode_samples.fetch_add(1, Ordering::Relaxed);
        self.max_decode_us.fetch_max(decode_us, Ordering::Relaxed);
    }

    /// Returns a point-in-time snapshot of monotonic transport, coalescing, decode latency,
    /// delivery FPS, and buffer-pool reuse metrics for this tab.
    pub fn transport_stats(&self) -> FrameTransportStats {
        let now = Instant::now();
        let delivery_fps = self
            .timing
            .lock()
            .map(|mut t| t.delivery_fps(now))
            .unwrap_or(0);
        let pool_available = self.buffer_pool.lock().map(|p| p.len()).unwrap_or(0);
        let samples = self.decode_samples.load(Ordering::Relaxed);
        let total_us = self.total_decode_us.load(Ordering::Relaxed);
        FrameTransportStats {
            frames_pushed: self.frame_count.load(Ordering::Relaxed),
            frames_consumed: self.frames_consumed.load(Ordering::Relaxed),
            dropped_pre_decode: self.dropped_pre_decode.load(Ordering::Relaxed),
            dropped_unconsumed: self.dropped_unconsumed.load(Ordering::Relaxed),
            last_decode_us: self.last_decode_us.load(Ordering::Relaxed),
            avg_decode_us: if samples > 0 { total_us / samples } else { 0 },
            max_decode_us: self.max_decode_us.load(Ordering::Relaxed),
            delivery_fps,
            pool_hits: self.pool_hits.load(Ordering::Relaxed),
            pool_misses: self.pool_misses.load(Ordering::Relaxed),
            pool_available,
            buffers_recycled: self.buffers_recycled.load(Ordering::Relaxed),
        }
    }

    /// Subscribes to monotonically increasing frame generation numbers published on every frame update.
    pub fn subscribe_frames(&self) -> tokio::sync::watch::Receiver<u64> {
        self.frame_watch.subscribe()
    }

    /// Lock-free recording of direct human interaction (click/scroll/key/navigation/reload).
    pub fn touch_user_activity(&self) {
        self.last_user_activity_ms
            .store(chrono::Utc::now().timestamp_millis(), Ordering::Release);
    }

    /// Milliseconds elapsed since the last direct human interaction, or `None` if never interacted.
    pub fn last_user_activity_age_ms(&self) -> Option<u64> {
        let ts = self.last_user_activity_ms.load(Ordering::Acquire);
        if ts <= 0 {
            return None;
        }
        let now = chrono::Utc::now().timestamp_millis();
        Some(now.saturating_sub(ts).max(0) as u64)
    }

    pub fn set_waker(&self, waker: FrameWaker) {
        if let Ok(mut guard) = self.waker.lock() {
            *guard = Some(waker);
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn frame_count(&self) -> u64 {
        self.frame_count.load(Ordering::Acquire)
    }

    pub fn last_frame_age_ms(&self) -> Option<u64> {
        self.timing
            .lock()
            .ok()
            .and_then(|g| g.last_frame_at.map(|ts| ts.elapsed().as_millis() as u64))
    }

    pub fn latest(&self) -> Option<BgraFrame> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    /// Takes ownership of the latest BGRA8 frame if its generation is strictly newer than
    /// `last_gen`, transferring the sole `Arc<Vec<u8>>` to the caller so [`Arc::try_unwrap`]
    /// succeeds with zero 8-20 MB pixel buffer memcpy on the 60-120 FPS rendering hot path.
    pub fn take_latest_if_newer(&self, last_gen: u64) -> Option<(u64, BgraFrame)> {
        let cur_gen = self.generation.load(Ordering::Acquire);
        if cur_gen == 0 || cur_gen <= last_gen {
            return None;
        }
        let mut guard = self.latest.lock().ok()?;
        let verified_gen = self.generation.load(Ordering::Acquire);
        if verified_gen == 0 || verified_gen <= last_gen {
            return None;
        }
        let frame = guard.take()?;
        drop(guard);
        self.frames_consumed.fetch_add(1, Ordering::Relaxed);
        Some((verified_gen, frame))
    }

    pub fn push_bgra(&self, frame_id: u64, width: u32, height: u32, bgra: Vec<u8>) {
        self.push_bgra_with_decode_us(frame_id, width, height, bgra, None);
    }

    /// Publishes a decoded BGRA8 frame into this surface, optionally recording its decode/copy
    /// latency in microseconds and recycling any superseded unconsumed frame buffer back into the
    /// bounded per-tab pool.
    pub fn push_bgra_with_decode_us(
        &self,
        frame_id: u64,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        decode_us: Option<u64>,
    ) {
        let expected = match (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        {
            Some(n) if n > 0 && bgra.len() >= n => n,
            _ => {
                self.recycle_buffer(bgra);
                return;
            }
        };
        let mut trimmed = bgra;
        trimmed.truncate(expected);
        if let Some(us) = decode_us {
            self.record_decode_us(us);
        }
        let now = Instant::now();
        let replaced = if let Ok(mut guard) = self.latest.lock() {
            guard.replace(BgraFrame {
                frame_id,
                width,
                height,
                bgra: Arc::new(trimmed),
                #[cfg(target_os = "macos")]
                io_surface: None,
                captured_at: now,
            })
        } else {
            None
        };
        if let Some(old_frame) = replaced {
            self.dropped_unconsumed.fetch_add(1, Ordering::Relaxed);
            let _ = self.recycle_frame(old_frame);
        }
        if let Ok(mut timing) = self.timing.lock() {
            timing.record_push(now);
        }
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        let next_gen = self.generation.fetch_add(1, Ordering::Release).wrapping_add(1);
        let _ = self.frame_watch.send(next_gen);
        let waker = self.waker.lock().ok().and_then(|g| g.clone());
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Publishes a zero-copy macOS GPU `IOSurface`-backed frame with zero CPU pixel copy.
    #[cfg(target_os = "macos")]
    pub fn push_io_surface_with_decode_us(
        &self,
        frame_id: u64,
        width: u32,
        height: u32,
        io_surface: Arc<RetainedIoSurface>,
        decode_us: Option<u64>,
    ) {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return;
        }
        if let Some(us) = decode_us {
            self.record_decode_us(us);
        }
        let now = Instant::now();
        let replaced = if let Ok(mut guard) = self.latest.lock() {
            guard.replace(BgraFrame {
                frame_id,
                width,
                height,
                bgra: Arc::new(Vec::new()),
                io_surface: Some(io_surface),
                captured_at: now,
            })
        } else {
            None
        };
        if let Some(old_frame) = replaced {
            self.dropped_unconsumed.fetch_add(1, Ordering::Relaxed);
            let _ = self.recycle_frame(old_frame);
        }
        if let Ok(mut timing) = self.timing.lock() {
            timing.record_push(now);
        }
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        let next_gen = self.generation.fetch_add(1, Ordering::Release).wrapping_add(1);
        let _ = self.frame_watch.send(next_gen);
        let waker = self.waker.lock().ok().and_then(|g| g.clone());
        if let Some(wake) = waker {
            wake();
        }
    }

    pub fn clear(&self) {
        let old = self.latest.lock().ok().and_then(|mut guard| guard.take());
        if let Some(old_frame) = old {
            let _ = self.recycle_frame(old_frame);
        }
        let next_gen = self.generation.fetch_add(1, Ordering::Release).wrapping_add(1);
        let _ = self.frame_watch.send(next_gen);
    }
}

// ============================================================================
// macOS Zero-Copy IOSurface over Mach Ports Receiver
// (Wire-compatible with apps/browser-engine/src/handlers.rs FrameSendMsg)
// ============================================================================

#[cfg(target_os = "macos")]
pub mod mach_pipe {
    use super::{RetainedIoSurface, TabSurfaceFrame};
    use std::collections::HashMap;
    use std::ffi::{CString, c_char, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    pub type MachPort = u32;
    type KernReturn = i32;

    const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
    const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
    const MACH_MSG_TYPE_COPY_SEND: u32 = 19;
    const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
    const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
    const MACH_PORT_DEAD: MachPort = u32::MAX;
    const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
    const MACH_PORT_LIMITS_INFO: i32 = 1;
    const MACH_PORT_LIMITS_INFO_COUNT: u32 = 1;
    const MACH_PORT_QLIMIT_BOOST: u32 = 32;
    const MACH_SEND_MSG: i32 = 0x0000_0001;
    const MACH_RCV_MSG: i32 = 0x0000_0002;
    const MACH_SEND_TIMEOUT: i32 = 0x0000_0010;
    const MACH_RCV_TIMEOUT: i32 = 0x0000_0100;
    const MACH_MSG_TIMEOUT_NONE: u32 = 0;
    const MACH_RCV_INVALID_NAME: KernReturn = 0x1000_4002;
    const MACH_RCV_PORT_DIED: KernReturn = 0x1000_4006;
    const MACH_RCV_PORT_CHANGED: KernReturn = 0x1000_4007;
    const MACH_WAKE_MSG_ID: i32 = 0x5741_4B45;
    const TASK_BOOTSTRAP_PORT: i32 = 4;
    const K_IOSURFACE_LOCK_READ_ONLY: u32 = 0x0000_0001;
    const K_PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct MachPortLimits {
        mpl_qlimit: u32,
    }

    unsafe extern "C" {
        fn mach_task_self() -> MachPort;
        fn task_get_special_port(task: MachPort, which: i32, port: *mut MachPort) -> KernReturn;
        fn mach_port_allocate(task: MachPort, right: u32, name: *mut MachPort) -> KernReturn;
        fn mach_port_insert_right(
            task: MachPort,
            name: MachPort,
            poly: MachPort,
            poly_poly: u32,
        ) -> KernReturn;
        fn mach_port_set_attributes(
            task: MachPort,
            name: MachPort,
            flavor: i32,
            port_info: *const MachPortLimits,
            port_info_cnt: u32,
        ) -> KernReturn;
        fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
        fn mach_port_mod_refs(task: MachPort, name: MachPort, right: u32, delta: i32)
            -> KernReturn;
        fn bootstrap_register2(
            bp: MachPort,
            service_name: *const c_char,
            sp: MachPort,
            flags: u64,
        ) -> KernReturn;
        fn mach_msg(
            msg: *mut MachMsgHeader,
            option: i32,
            send_size: u32,
            rcv_size: u32,
            rcv_name: MachPort,
            timeout: u32,
            notify: MachPort,
        ) -> KernReturn;
        fn mach_msg_destroy(msg: *mut MachMsgHeader);
    }

    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceLookupFromMachPort(port: MachPort) -> *mut c_void;
        fn IOSurfaceIncrementUseCount(buffer: *mut c_void);
        fn IOSurfaceDecrementUseCount(buffer: *mut c_void);
        fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> KernReturn;
        fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> KernReturn;
        fn IOSurfaceGetWidth(buffer: *mut c_void) -> usize;
        fn IOSurfaceGetHeight(buffer: *mut c_void) -> usize;
        fn IOSurfaceGetBytesPerRow(buffer: *mut c_void) -> usize;
        fn IOSurfaceGetBytesPerElement(buffer: *mut c_void) -> usize;
        fn IOSurfaceGetPixelFormat(buffer: *mut c_void) -> u32;
        fn IOSurfaceGetBaseAddress(buffer: *mut c_void) -> *const u8;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub(super) unsafe fn increment_use_count(buffer: *mut c_void) {
        unsafe { IOSurfaceIncrementUseCount(buffer) };
    }

    pub(super) unsafe fn decrement_use_count(buffer: *mut c_void) {
        unsafe { IOSurfaceDecrementUseCount(buffer) };
    }

    pub(super) unsafe fn cf_release(ptr: *mut c_void) {
        unsafe { CFRelease(ptr as *const c_void) };
    }

    /// On-demand CPU readback of a retained `IOSurfaceRef` into tightly packed BGRA8 bytes
    /// (used only for lazy screenshots or non-Metal fallbacks, never on the live 60–120 FPS path).
    pub(super) fn readback_iosurface_bgra(
        surface_ptr: *mut c_void,
        expected_w: u32,
        expected_h: u32,
    ) -> Option<Vec<u8>> {
        if surface_ptr.is_null() {
            return None;
        }
        unsafe {
            let lock_kr = IOSurfaceLock(
                surface_ptr,
                K_IOSURFACE_LOCK_READ_ONLY,
                std::ptr::null_mut(),
            );
            if lock_kr != 0 {
                return None;
            }
            let w = IOSurfaceGetWidth(surface_ptr);
            let h = IOSurfaceGetHeight(surface_ptr);
            let bpr = IOSurfaceGetBytesPerRow(surface_ptr);
            let bpe = IOSurfaceGetBytesPerElement(surface_ptr);
            let pix_fmt = IOSurfaceGetPixelFormat(surface_ptr);
            let base = IOSurfaceGetBaseAddress(surface_ptr);
            let row_bytes = w.saturating_mul(4);
            let total_bytes = row_bytes.checked_mul(h);
            let needs_rb_swap = pix_fmt == u32::from_be_bytes(*b"RGBA");
            let bpe_ok = bpe == 4 || bpe == 0;
            let dims_ok = w == expected_w as usize && h == expected_h as usize;
            let out = if let Some(total_bytes) = total_bytes.filter(|&n| {
                bpe_ok
                    && dims_ok
                    && !base.is_null()
                    && w > 0
                    && h > 0
                    && bpr >= row_bytes
                    && w <= 16384
                    && h <= 16384
                    && n > 0
            }) {
                let mut bgra = Vec::with_capacity(total_bytes);
                if bpr == row_bytes {
                    std::ptr::copy_nonoverlapping(base, bgra.as_mut_ptr(), total_bytes);
                } else {
                    for row in 0..h {
                        let src = base.add(row * bpr);
                        let dst = bgra.as_mut_ptr().add(row * row_bytes);
                        std::ptr::copy_nonoverlapping(src, dst, row_bytes);
                    }
                }
                bgra.set_len(total_bytes);
                if needs_rb_swap {
                    for px in bgra.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                }
                Some(bgra)
            } else {
                None
            };
            let _ = IOSurfaceUnlock(
                surface_ptr,
                K_IOSURFACE_LOCK_READ_ONLY,
                std::ptr::null_mut(),
            );
            out
        }
    }

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct MachMsgHeader {
        msgh_bits: u32,
        msgh_size: u32,
        msgh_remote_port: MachPort,
        msgh_local_port: MachPort,
        msgh_voucher_port: MachPort,
        msgh_id: i32,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct MachMsgBody {
        msgh_descriptor_count: u32,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct MachMsgPortDescriptor {
        name: MachPort,
        pad1: u32,
        pad2: u16,
        disposition: u8,
        type_: u8,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct FrameSendMsg {
        header: MachMsgHeader,
        body: MachMsgBody,
        port_desc: MachMsgPortDescriptor,
        tab_id: u64,
        frame_id: u64,
        width: u32,
        height: u32,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct FrameRecvMsg {
        msg: FrameSendMsg,
        trailer_a: [u8; 32],
        trailer_b: [u8; 32],
    }

    fn bootstrap_port() -> Result<MachPort, String> {
        let mut bp: MachPort = 0;
        let kr = unsafe { task_get_special_port(mach_task_self(), TASK_BOOTSTRAP_PORT, &mut bp) };
        if kr == 0 {
            Ok(bp)
        } else {
            Err(format!("task_get_special_port failed: {kr}"))
        }
    }

    enum RecvFrameOutcome {
        Frame(u64, u64, MachPort),
        EmptyOrWake,
        PortClosed,
    }

    /// Reads one Mach frame descriptor from `recv_port`.
    /// Passing `None` blocks indefinitely (`MACH_MSG_TIMEOUT_NONE`) for 0.00 Hz idle wakeups;
    /// passing `Some(0)` performs a non-blocking poll to drain queued bursts.
    fn recv_one_frame_msg(recv_port: MachPort, timeout_ms: Option<u32>) -> RecvFrameOutcome {
        let mut buf = FrameRecvMsg::default();
        let (option, timeout) = match timeout_ms {
            Some(ms) => (MACH_RCV_MSG | MACH_RCV_TIMEOUT, ms),
            None => (MACH_RCV_MSG, MACH_MSG_TIMEOUT_NONE),
        };
        let kr = unsafe {
            mach_msg(
                &mut buf.msg.header,
                option,
                0,
                std::mem::size_of::<FrameRecvMsg>() as u32,
                recv_port,
                timeout,
                0,
            )
        };
        if kr != 0 {
            if matches!(
                kr,
                MACH_RCV_INVALID_NAME | MACH_RCV_PORT_DIED | MACH_RCV_PORT_CHANGED
            ) {
                return RecvFrameOutcome::PortClosed;
            }
            return RecvFrameOutcome::EmptyOrWake;
        }
        let is_complex = (buf.msg.header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0;
        if !is_complex && buf.msg.header.msgh_id == MACH_WAKE_MSG_ID {
            return RecvFrameOutcome::EmptyOrWake;
        }
        let port = buf.msg.port_desc.name;
        let valid_desc = is_complex
            && buf.msg.body.msgh_descriptor_count >= 1
            && buf.msg.port_desc.type_ == MACH_MSG_PORT_DESCRIPTOR
            && buf.msg.port_desc.disposition == MACH_MSG_TYPE_PORT_SEND
            && port != 0
            && port != MACH_PORT_DEAD;
        if !valid_desc {
            unsafe { mach_msg_destroy(&mut buf.msg.header) };
            return RecvFrameOutcome::EmptyOrWake;
        }
        RecvFrameOutcome::Frame(buf.msg.tab_id, buf.msg.frame_id, port)
    }

    /// Sends a 0-payload empty Mach wake message to `recv_port` using our send right with
    /// non-blocking `MACH_SEND_TIMEOUT = 0` so `Drop` unblocks `mach_msg` immediately and can
    /// never deadlock even if the port queue is already full.
    fn send_wake_msg(recv_port: MachPort) {
        let mut header = MachMsgHeader {
            msgh_bits: MACH_MSG_TYPE_COPY_SEND,
            msgh_size: std::mem::size_of::<MachMsgHeader>() as u32,
            msgh_remote_port: recv_port,
            msgh_local_port: 0,
            msgh_voucher_port: 0,
            msgh_id: MACH_WAKE_MSG_ID,
        };
        unsafe {
            let _ = mach_msg(
                &mut header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                std::mem::size_of::<MachMsgHeader>() as u32,
                0,
                0,
                0,
                0,
            );
        }
    }

    pub struct MachReceiver {
        pub service_name: String,
        recv_port: MachPort,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl MachReceiver {
        pub fn start(
            surfaces: Arc<Mutex<HashMap<u64, Arc<TabSurfaceFrame>>>>,
            unique_tag: u64,
        ) -> Result<Self, String> {
            let service_name = format!(
                "com.fabushi.browser.engine.{}.{}",
                std::process::id(),
                unique_tag
            );
            let c_name = CString::new(service_name.as_str()).map_err(|e| e.to_string())?;
            let bp = bootstrap_port()?;
            let mut recv_port: MachPort = 0;
            unsafe {
                let task = mach_task_self();
                let kr = mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &mut recv_port);
                if kr != 0 {
                    return Err(format!("mach_port_allocate failed: {kr}"));
                }
                // Raise queue depth from macOS default (5) to 32 so frame bursts never back-pressure CEF.
                let limits = MachPortLimits {
                    mpl_qlimit: MACH_PORT_QLIMIT_BOOST,
                };
                let _ = mach_port_set_attributes(
                    task,
                    recv_port,
                    MACH_PORT_LIMITS_INFO,
                    &limits,
                    MACH_PORT_LIMITS_INFO_COUNT,
                );
                let kr =
                    mach_port_insert_right(task, recv_port, recv_port, MACH_MSG_TYPE_MAKE_SEND);
                if kr != 0 {
                    return Err(format!("mach_port_insert_right failed: {kr}"));
                }
                let kr = bootstrap_register2(bp, c_name.as_ptr(), recv_port, 0);
                if kr != 0 {
                    return Err(format!("bootstrap_register2({service_name}) failed: {kr}"));
                }
            }

            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = stop.clone();
            let handle = thread::Builder::new()
                .name("fabushi-browser-mach".into())
                .spawn(move || {
                    let mut latest_by_tab: HashMap<u64, (u64, MachPort)> = HashMap::new();
                    let mut dropped_by_tab: HashMap<u64, u64> = HashMap::new();
                    while !stop_flag.load(Ordering::Acquire) {
                        let (tab_id, frame_id, port) = match recv_one_frame_msg(recv_port, None) {
                            RecvFrameOutcome::Frame(t, f, p) => (t, f, p),
                            RecvFrameOutcome::EmptyOrWake => continue,
                            RecvFrameOutcome::PortClosed => break,
                        };
                        if stop_flag.load(Ordering::Acquire) {
                            unsafe {
                                let _ = mach_port_deallocate(mach_task_self(), port);
                            }
                            break;
                        }
                        latest_by_tab.clear();
                        dropped_by_tab.clear();
                        latest_by_tab.insert(tab_id, (frame_id, port));

                        // Non-blocking drain & coalesce: if CEF queued multiple frames while we
                        // handled the prior frame, drop superseded IOSurface ports immediately
                        // without locking or copying them so we never fall behind or stall CEF.
                        for _ in 0..64 {
                            if stop_flag.load(Ordering::Acquire) {
                                break;
                            }
                            let (t_id, f_id, p) = match recv_one_frame_msg(recv_port, Some(0)) {
                                RecvFrameOutcome::Frame(t, f, p) => (t, f, p),
                                RecvFrameOutcome::EmptyOrWake | RecvFrameOutcome::PortClosed => {
                                    break;
                                }
                            };
                            if let Some((_, old_port)) = latest_by_tab.insert(t_id, (f_id, p)) {
                                *dropped_by_tab.entry(t_id).or_insert(0) += 1;
                                unsafe {
                                    let _ = mach_port_deallocate(mach_task_self(), old_port);
                                }
                            }
                        }

                        if stop_flag.load(Ordering::Acquire) {
                            for (_, (_, p)) in latest_by_tab.drain() {
                                unsafe {
                                    let _ = mach_port_deallocate(mach_task_self(), p);
                                }
                            }
                            break;
                        }

                        for (t_id, (f_id, p)) in latest_by_tab.drain() {
                            let Some(surface) = surfaces
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .get(&t_id)
                                .cloned()
                            else {
                                unsafe {
                                    let _ = mach_port_deallocate(mach_task_self(), p);
                                }
                                continue;
                            };
                            if let Some(dropped) = dropped_by_tab.remove(&t_id) {
                                surface.record_dropped_pre_decode(dropped);
                            }
                            let surface_ptr = unsafe { IOSurfaceLookupFromMachPort(p) };
                            unsafe { mach_port_deallocate(mach_task_self(), p) };
                            if surface_ptr.is_null() {
                                continue;
                            }
                            let copy_start = Instant::now();
                            let (w, h, bpe, pix_fmt) = unsafe {
                                (
                                    IOSurfaceGetWidth(surface_ptr),
                                    IOSurfaceGetHeight(surface_ptr),
                                    IOSurfaceGetBytesPerElement(surface_ptr),
                                    IOSurfaceGetPixelFormat(surface_ptr),
                                )
                            };
                            let bpe_ok = bpe == 4 || bpe == 0;
                            let dims_ok = w > 0 && h > 0 && w <= 16384 && h <= 16384;
                            if pix_fmt == K_PIXEL_FORMAT_BGRA && bpe_ok && dims_ok {
                                // Zero-copy GPU->GPU handoff: retain IOSurface directly for
                                // GPUI `CVPixelBuffer`/`MetalRenderer` with zero CPU memcpy!
                                if let Some(retained) =
                                    unsafe { RetainedIoSurface::from_owned_ptr(surface_ptr) }
                                {
                                    let handoff_us = copy_start.elapsed().as_micros() as u64;
                                    surface.push_io_surface_with_decode_us(
                                        f_id,
                                        w as u32,
                                        h as u32,
                                        Arc::new(retained),
                                        Some(handoff_us),
                                    );
                                } else {
                                    unsafe { CFRelease(surface_ptr) };
                                }
                                continue;
                            }
                            let copied = unsafe {
                                let lock_kr = IOSurfaceLock(
                                    surface_ptr,
                                    K_IOSURFACE_LOCK_READ_ONLY,
                                    std::ptr::null_mut(),
                                );
                                let out = if lock_kr == 0 {
                                    let bpr = IOSurfaceGetBytesPerRow(surface_ptr);
                                    let base = IOSurfaceGetBaseAddress(surface_ptr);
                                    let row_bytes = w.saturating_mul(4);
                                    let total_bytes = row_bytes.checked_mul(h);
                                    // kCVPixelFormatType_32RGBA ('RGBA' = 0x52474241) needs R<->B swap to BGRA.
                                    let needs_rb_swap = pix_fmt == u32::from_be_bytes(*b"RGBA");
                                    if !bpe_ok {
                                        tracing::warn!(
                                            tab_id = t_id,
                                            frame_id = f_id,
                                            w,
                                            h,
                                            bpr,
                                            bpe,
                                            pix_fmt = format_args!("{pix_fmt:#010x}"),
                                            "MachReceiver skipping non-4-byte-per-pixel IOSurface"
                                        );
                                    }
                                    let res = if let Some(total_bytes) = total_bytes.filter(|&n| {
                                        bpe_ok
                                            && dims_ok
                                            && !base.is_null()
                                            && bpr >= row_bytes
                                            && n > 0
                                    }) {
                                        let mut bgra = surface.acquire_buffer(total_bytes);
                                        if bgra.capacity() < total_bytes {
                                            bgra.reserve(total_bytes);
                                        }
                                        if bpr == row_bytes {
                                            std::ptr::copy_nonoverlapping(
                                                base,
                                                bgra.as_mut_ptr(),
                                                total_bytes,
                                            );
                                        } else {
                                            for row in 0..h {
                                                let src = base.add(row * bpr);
                                                let dst = bgra.as_mut_ptr().add(row * row_bytes);
                                                std::ptr::copy_nonoverlapping(src, dst, row_bytes);
                                            }
                                        }
                                        // SAFETY: all `0..total_bytes` were written above.
                                        bgra.set_len(total_bytes);
                                        if needs_rb_swap {
                                            for px in bgra.chunks_exact_mut(4) {
                                                px.swap(0, 2);
                                            }
                                        }
                                        Some((w as u32, h as u32, bgra))
                                    } else {
                                        None
                                    };
                                    let _ = IOSurfaceUnlock(
                                        surface_ptr,
                                        K_IOSURFACE_LOCK_READ_ONLY,
                                        std::ptr::null_mut(),
                                    );
                                    res
                                } else {
                                    None
                                };
                                CFRelease(surface_ptr);
                                out
                            };
                            if let Some((w, h, bgra)) = copied {
                                let copy_us = copy_start.elapsed().as_micros() as u64;
                                surface.push_bgra_with_decode_us(f_id, w, h, bgra, Some(copy_us));
                            }
                        }
                    }
                })
                .map_err(|e| e.to_string())?;

            Ok(Self {
                service_name,
                recv_port,
                stop,
                handle: Some(handle),
            })
        }
    }

    impl Drop for MachReceiver {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            send_wake_msg(self.recv_port);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
            unsafe {
                let task = mach_task_self();
                let _ = mach_port_deallocate(task, self.recv_port);
                let _ = mach_port_mod_refs(task, self.recv_port, MACH_PORT_RIGHT_RECEIVE, -1);
            }
        }
    }
}

/// Shared map of active tab surfaces indexed by `tab_id`.
pub type SurfaceMap = Arc<Mutex<HashMap<u64, Arc<TabSurfaceFrame>>>>;

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn test_take_latest_if_newer_transfers_sole_arc_ownership() {
        let sf = TabSurfaceFrame::new();
        assert!(sf.take_latest_if_newer(0).is_none());

        sf.push_bgra(1, 2, 2, vec![0xAA; 16]);
        let (gen1, frame1) = sf.take_latest_if_newer(0).expect("first frame taken");
        assert_eq!(gen1, 1);
        assert_eq!(frame1.frame_id, 1);
        assert_eq!(
            Arc::strong_count(&frame1.bgra),
            1,
            "consumer must receive sole Arc ownership for zero-copy Arc::try_unwrap"
        );
        assert!(sf.take_latest_if_newer(gen1).is_none());

        sf.push_bgra(2, 2, 2, vec![0xBB; 16]);
        let (gen2, frame2) = sf.take_latest_if_newer(gen1).expect("second frame taken");
        assert_eq!(gen2, 2);
        assert_eq!(frame2.frame_id, 2);
        assert_eq!(Arc::strong_count(&frame2.bgra), 1);
    }

    #[test]
    fn test_buffer_pool_reuses_exact_allocation_in_steady_state() {
        let sf = TabSurfaceFrame::new();
        let frame_bytes = 64 * 64 * 4;

        // First acquire is a cold miss that allocates once.
        let mut first = sf.acquire_buffer(frame_bytes);
        let original_ptr = first.as_ptr() as usize;
        assert!(first.capacity() >= frame_bytes);
        first.resize(frame_bytes, 0x11);
        sf.push_bgra_with_decode_us(1, 64, 64, first, Some(420));

        // Consumer takes frame and recycles its buffer back to the surface pool.
        let (mut last_gen, frame) = sf.take_latest_if_newer(0).expect("frame 1");
        assert!(sf.recycle_frame(frame));

        let stats_after_first = sf.transport_stats();
        assert_eq!(stats_after_first.pool_misses, 1);
        assert_eq!(stats_after_first.pool_hits, 0);
        assert_eq!(stats_after_first.pool_available, 1);
        assert_eq!(stats_after_first.buffers_recycled, 1);

        // Steady state: 20 frames reuse the exact same heap allocation with zero new misses!
        for i in 2..=21u64 {
            let mut buf = sf.acquire_buffer(frame_bytes);
            assert_eq!(
                buf.as_ptr() as usize,
                original_ptr,
                "steady-state frame {i} must reuse the exact recycled Vec<u8> allocation"
            );
            assert_eq!(buf.len(), 0);
            buf.resize(frame_bytes, (i & 0xFF) as u8);
            sf.push_bgra_with_decode_us(i, 64, 64, buf, Some(300 + i * 10));
            let (next_gen, taken) = sf.take_latest_if_newer(last_gen).expect("frame taken");
            assert_eq!(taken.frame_id, i);
            last_gen = next_gen;
            assert!(sf.recycle_frame(taken));
        }

        let stats = sf.transport_stats();
        assert_eq!(stats.pool_misses, 1, "zero repeated heap allocs in steady state");
        assert_eq!(stats.pool_hits, 20);
        assert!(stats.pool_hit_rate() > 0.95);
        assert_eq!(stats.frames_pushed, 21);
        assert_eq!(stats.frames_consumed, 21);
        assert_eq!(stats.delivery_fps, 21);
        assert_eq!(stats.last_decode_us, 510);
        assert_eq!(stats.max_decode_us, 510);
        assert!(stats.avg_decode_us >= 300 && stats.avg_decode_us <= 510);
        assert!(stats.pool_available <= MAX_POOLED_BUFFERS_PER_TAB);
    }

    #[test]
    fn test_push_bgra_overwrite_recycles_superseded_buffer_and_bounds_pool() {
        let sf = TabSurfaceFrame::new();
        let frame_bytes = 32 * 32 * 4;

        // Push 6 frames without consuming: 5 superseded frames are recycled automatically,
        // and the bounded pool caps retained buffers at MAX_POOLED_BUFFERS_PER_TAB (3).
        for id in 1..=6u64 {
            sf.push_bgra_with_decode_us(id, 32, 32, vec![id as u8; frame_bytes], Some(id * 100));
        }
        sf.record_dropped_pre_decode(9);

        let stats = sf.transport_stats();
        assert_eq!(stats.frames_pushed, 6);
        assert_eq!(stats.frames_consumed, 0);
        assert_eq!(stats.dropped_unconsumed, 5);
        assert_eq!(stats.dropped_pre_decode, 9);
        assert_eq!(stats.total_dropped(), 14);
        assert_eq!(stats.buffers_recycled, 5);
        assert_eq!(stats.pool_available, MAX_POOLED_BUFFERS_PER_TAB);
        assert_eq!(stats.last_decode_us, 600);
        assert_eq!(stats.max_decode_us, 600);
        assert_eq!(stats.avg_decode_us, 350);
        assert_eq!(stats.delivery_fps, 6);

        let (_gen, latest) = sf.take_latest_if_newer(0).expect("latest frame present");
        assert_eq!(latest.frame_id, 6);
        assert_eq!(sf.transport_stats().frames_consumed, 1);

        // Shared Arc clone must not recycle until unique ownership is restored.
        let shared_copy = latest.clone();
        assert!(!sf.recycle_frame(shared_copy));
        assert!(sf.recycle_frame(latest));
        assert_eq!(sf.transport_stats().pool_available, MAX_POOLED_BUFFERS_PER_TAB);
    }

    #[test]
    fn test_buffer_pool_rejects_grossly_oversized_buffer_after_shrink() {
        let sf = TabSurfaceFrame::new();
        // Recycle a 4 MiB buffer (e.g. from 4K viewport).
        sf.recycle_buffer(Vec::with_capacity(4 * 1024 * 1024));
        assert_eq!(sf.transport_stats().pool_available, 1);

        // Requesting a tiny 4 KiB buffer should NOT reuse a 4 MiB allocation.
        let small = sf.acquire_buffer(4 * 1024);
        assert!(small.capacity() < 4 * 1024 * 1024);
        assert_eq!(sf.transport_stats().pool_misses, 1);
        assert_eq!(sf.transport_stats().pool_hits, 0);

        // Recycling 3 small buffers flushes out the old 4 MiB buffer from the bounded pool.
        sf.recycle_buffer(small);
        for _ in 0..MAX_POOLED_BUFFERS_PER_TAB {
            sf.recycle_buffer(Vec::with_capacity(4 * 1024));
        }
        assert_eq!(sf.transport_stats().pool_available, MAX_POOLED_BUFFERS_PER_TAB);
        let reused = sf.acquire_buffer(4 * 1024);
        assert!(reused.capacity() >= 4 * 1024 && reused.capacity() < 1024 * 1024);
        assert_eq!(sf.transport_stats().pool_hits, 1);
    }

    #[test]
    fn test_bgra_frame_readback_and_io_surface_accessors() {
        let sf = TabSurfaceFrame::new();
        let bgra = vec![0x10, 0x20, 0x30, 0xFF, 0x40, 0x50, 0x60, 0xFF, 0x70, 0x80, 0x90, 0xFF, 0xA0, 0xB0, 0xC0, 0xFF];
        sf.push_bgra(10, 2, 2, bgra.clone());
        let (_gen, frame) = sf.take_latest_if_newer(0).expect("frame present");
        assert!(frame.io_surface_ptr().is_none());
        assert_eq!(frame.readback_bgra_pixels().as_deref(), Some(bgra.as_slice()));
        let png = frame.to_png_bytes().expect("png encoding succeeds");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
