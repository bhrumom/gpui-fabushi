//! Zero-PNG-overhead native BGRA8 frame surface for CEF OSR frames + macOS Mach IOSurface pipe.
//!
//! GPUI 0.2.2 uploads `gpui::RenderImage` directly as `MTLPixelFormat::BGRA8Unorm` (macOS),
//! Vulkan BGRA (Linux), and D3D11 BGRA (Windows). Receiving native BGRA8 directly from CEF
//! (`IOSurface` over Mach ports on macOS, BGRA `CpuFrame` on Linux/Windows) avoids all PNG
//! encode/decode and R/B channel swaps on the live rendering hot path!

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use image::{DynamicImage, ImageFormat, RgbaImage};

/// Immutable native BGRA8 frame delivered by the CEF 156 sidecar.
#[derive(Clone, Debug)]
pub struct BgraFrame {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    /// Tightly packed `width * height * 4` bytes in native BGRA8 order.
    pub bgra: Arc<Vec<u8>>,
}

impl BgraFrame {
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
    waker: Mutex<Option<FrameWaker>>,
}

impl std::fmt::Debug for TabSurfaceFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TabSurfaceFrame")
            .field("generation", &self.generation.load(Ordering::Relaxed))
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
        Self {
            latest: Mutex::new(None),
            generation: AtomicU64::new(0),
            waker: Mutex::new(None),
        }
    }

    pub fn set_waker(&self, waker: FrameWaker) {
        if let Ok(mut guard) = self.waker.lock() {
            *guard = Some(waker);
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn latest(&self) -> Option<BgraFrame> {
        self.latest.lock().ok().and_then(|g| g.clone())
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
        if let Ok(mut guard) = self.latest.lock() {
            *guard = Some(BgraFrame {
                frame_id,
                width,
                height,
                bgra: Arc::new(trimmed),
            });
        }
        self.generation.fetch_add(1, Ordering::Release);
        let waker = self.waker.lock().ok().and_then(|g| g.clone());
        if let Some(wake) = waker {
            wake();
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.latest.lock() {
            *guard = None;
        }
        self.generation.fetch_add(1, Ordering::Release);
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
    const MACH_MSG_TYPE_MAKE_SEND: u32 = 20;
    const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
    const MACH_PORT_DEAD: MachPort = u32::MAX;
    const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
    const MACH_RCV_MSG: i32 = 0x0000_0002;
    const MACH_RCV_TIMEOUT: i32 = 0x0000_0100;
    const TASK_BOOTSTRAP_PORT: i32 = 4;
    const K_IOSURFACE_LOCK_READ_ONLY: u32 = 0x0000_0001;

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
                    let mut buf = FrameRecvMsg::default();
                    while !stop_flag.load(Ordering::Relaxed) {
                        buf = FrameRecvMsg::default();
                        let kr = unsafe {
                            mach_msg(
                                &mut buf.msg.header,
                                MACH_RCV_MSG | MACH_RCV_TIMEOUT,
                                0,
                                std::mem::size_of::<FrameRecvMsg>() as u32,
                                recv_port,
                                100,
                                0,
                            )
                        };
                        if kr != 0 {
                            continue;
                        }
                        let is_complex =
                            (buf.msg.header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0;
                        let port = buf.msg.port_desc.name;
                        let valid_desc = is_complex
                            && buf.msg.body.msgh_descriptor_count >= 1
                            && buf.msg.port_desc.type_ == MACH_MSG_PORT_DESCRIPTOR
                            && buf.msg.port_desc.disposition == MACH_MSG_TYPE_PORT_SEND
                            && port != 0
                            && port != MACH_PORT_DEAD;
                        if !valid_desc {
                            unsafe { mach_msg_destroy(&mut buf.msg.header) };
                            continue;
                        }
                        let surface_ptr = unsafe { IOSurfaceLookupFromMachPort(port) };
                        unsafe { mach_port_deallocate(mach_task_self(), port) };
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
                                let base = IOSurfaceGetBaseAddress(surface_ptr);
                                let row_bytes = w.saturating_mul(4);
                                let res = if !base.is_null()
                                    && w > 0
                                    && h > 0
                                    && bpr >= row_bytes
                                    && w <= 16384
                                    && h <= 16384
                                {
                                    let mut bgra = vec![0u8; row_bytes * h];
                                    for row in 0..h {
                                        let src = base.add(row * bpr);
                                        let dst = bgra.as_mut_ptr().add(row * row_bytes);
                                        std::ptr::copy_nonoverlapping(src, dst, row_bytes);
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
                            let target = surfaces
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .get(&buf.msg.tab_id)
                                .cloned();
                            if let Some(surface) = target {
                                surface.push_bgra(buf.msg.frame_id, w, h, bgra);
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
            self.stop.store(true, Ordering::Relaxed);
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
