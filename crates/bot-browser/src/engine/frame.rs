//! Zero-PNG-overhead native BGRA8 frame surface for CEF OSR frames + macOS Mach IOSurface pipe.
//!
//! GPUI 0.2.2 uploads `gpui::RenderImage` directly as `MTLPixelFormat::BGRA8Unorm` (macOS),
//! Vulkan BGRA (Linux), and D3D11 BGRA (Windows). Receiving native BGRA8 directly from CEF
//! (`IOSurface` over Mach ports on macOS, BGRA `CpuFrame` on Linux/Windows) avoids all PNG
//! encode/decode and R/B channel swaps on the live rendering hot path!

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use image::{DynamicImage, ImageFormat, RgbaImage};

/// Immutable native BGRA8 frame delivered by the CEF 156 sidecar.
#[derive(Clone, Debug)]
pub struct BgraFrame {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    /// Tightly packed `width * height * 4` bytes in native BGRA8 order.
    pub bgra: Arc<Vec<u8>>,
    /// Monotonic capture timestamp used for frame-stall and freeze detection.
    pub captured_at: Instant,
}

impl BgraFrame {
    /// Age of this frame in milliseconds since capture.
    pub fn age_ms(&self) -> u64 {
        self.captured_at.elapsed().as_millis() as u64
    }

    /// Encodes the BGRA8 frame as RGBA8 PNG bytes on demand (for agent tools / chat thumbnails).
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "frame dimensions overflow".to_string())?;
        if self.bgra.len() < expected || self.width == 0 || self.height == 0 {
            return Err("invalid BGRA frame dimensions".to_string());
        }
        let mut rgba = self.bgra[..expected].to_vec();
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

/// Per-tab latest BGRA8 surface updated by the engine reader or macOS Mach IOSurface thread.
pub struct TabSurfaceFrame {
    latest: Mutex<Option<BgraFrame>>,
    generation: AtomicU64,
    frame_count: AtomicU64,
    last_frame_at: Mutex<Option<Instant>>,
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
            generation: AtomicU64::new(0),
            frame_count: AtomicU64::new(0),
            last_frame_at: Mutex::new(None),
            last_user_activity_ms: AtomicI64::new(0),
            waker: Mutex::new(None),
            frame_watch,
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
        self.last_frame_at
            .lock()
            .ok()
            .and_then(|g| g.map(|ts| ts.elapsed().as_millis() as u64))
    }

    pub fn latest(&self) -> Option<BgraFrame> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    /// Takes ownership of the latest BGRA8 frame if its generation is strictly newer than
    /// `last_gen`, transferring the sole `Arc<Vec<u8>>` to the caller so [`Arc::try_unwrap`]
    /// succeeds with zero 8-20 MB pixel buffer memcpy on the 60 FPS rendering hot path.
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
        Some((verified_gen, frame))
    }

    pub fn push_bgra(&self, frame_id: u64, width: u32, height: u32, bgra: Vec<u8>) {
        let expected = match (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        {
            Some(n) if n > 0 && bgra.len() >= n => n,
            _ => return,
        };
        let mut trimmed = bgra;
        trimmed.truncate(expected);
        let now = Instant::now();
        if let Ok(mut guard) = self.latest.lock() {
            *guard = Some(BgraFrame {
                frame_id,
                width,
                height,
                bgra: Arc::new(trimmed),
                captured_at: now,
            });
        }
        if let Ok(mut ts) = self.last_frame_at.lock() {
            *ts = Some(now);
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
        if let Ok(mut guard) = self.latest.lock() {
            *guard = None;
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
    use super::TabSurfaceFrame;
    use std::collections::HashMap;
    use std::ffi::{CString, c_char, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::{self, JoinHandle};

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
                        latest_by_tab.insert(tab_id, (frame_id, port));

                        // Non-blocking drain & coalesce: if CEF queued multiple frames while we
                        // copied the prior frame, drop superseded IOSurface ports immediately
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
                            let target = surfaces
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .get(&t_id)
                                .cloned();
                            if target.is_none() {
                                unsafe {
                                    let _ = mach_port_deallocate(mach_task_self(), p);
                                }
                                continue;
                            }
                            let surface_ptr = unsafe { IOSurfaceLookupFromMachPort(p) };
                            unsafe { mach_port_deallocate(mach_task_self(), p) };
                            if surface_ptr.is_null() {
                                continue;
                            }
                            let copied = unsafe {
                                let lock_kr = IOSurfaceLock(
                                    surface_ptr,
                                    K_IOSURFACE_LOCK_READ_ONLY,
                                    std::ptr::null_mut(),
                                );
                                let out = if lock_kr == 0 {
                                    let w = IOSurfaceGetWidth(surface_ptr);
                                    let h = IOSurfaceGetHeight(surface_ptr);
                                    let bpr = IOSurfaceGetBytesPerRow(surface_ptr);
                                    let bpe = IOSurfaceGetBytesPerElement(surface_ptr);
                                    let pix_fmt = IOSurfaceGetPixelFormat(surface_ptr);
                                    let base = IOSurfaceGetBaseAddress(surface_ptr);
                                    let row_bytes = w.saturating_mul(4);
                                    let total_bytes = row_bytes.checked_mul(h);
                                    // kCVPixelFormatType_32RGBA ('RGBA' = 0x52474241) needs R<->B swap to BGRA.
                                    let needs_rb_swap = pix_fmt == u32::from_be_bytes(*b"RGBA");
                                    let bpe_ok = bpe == 4 || bpe == 0;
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
                                            && !base.is_null()
                                            && w > 0
                                            && h > 0
                                            && bpr >= row_bytes
                                            && w <= 16384
                                            && h <= 16384
                                            && n > 0
                                    }) {
                                        let mut bgra = Vec::<u8>::with_capacity(total_bytes);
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
                            if let (Some((w, h, bgra)), Some(surface)) = (copied, target) {
                                surface.push_bgra(f_id, w, h, bgra);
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
}
