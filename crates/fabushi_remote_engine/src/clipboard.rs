use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use gpui_telegram_proto::remote_control_contracts::ClipboardPayloadDto;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub trait ClipboardBackend: Send + Sync {
    fn read_text(&self) -> EngineResult<Option<String>>;
    fn write_text(&self, text: &str) -> EngineResult<()>;
    fn read_image_png_b64(&self) -> EngineResult<Option<String>>;
    fn write_image_png_b64(&self, b64: &str) -> EngineResult<()>;
    /// Returns an OS-native monotonic clipboard change counter when available.
    fn change_count(&self) -> Option<u64> {
        None
    }
}

#[derive(Debug, Default)]
pub struct InMemoryClipboardBackend {
    text: Mutex<Option<String>>,
    image_b64: Mutex<Option<String>>,
    changes: AtomicU64,
}

impl ClipboardBackend for InMemoryClipboardBackend {
    fn read_text(&self) -> EngineResult<Option<String>> {
        Ok(self.text.lock().clone())
    }

    fn write_text(&self, text: &str) -> EngineResult<()> {
        *self.text.lock() = Some(text.to_string());
        *self.image_b64.lock() = None;
        self.changes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn read_image_png_b64(&self) -> EngineResult<Option<String>> {
        Ok(self.image_b64.lock().clone())
    }

    fn write_image_png_b64(&self, b64: &str) -> EngineResult<()> {
        *self.image_b64.lock() = Some(b64.to_string());
        *self.text.lock() = None;
        self.changes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn change_count(&self) -> Option<u64> {
        Some(self.changes.load(Ordering::SeqCst))
    }
}

#[cfg(not(target_os = "macos"))]
#[derive(Debug)]
struct UnavailableClipboardBackend {
    reason: String,
}

#[cfg(not(target_os = "macos"))]
impl UnavailableClipboardBackend {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl ClipboardBackend for UnavailableClipboardBackend {
    fn read_text(&self) -> EngineResult<Option<String>> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn write_text(&self, _text: &str) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn read_image_png_b64(&self) -> EngineResult<Option<String>> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }

    fn write_image_png_b64(&self, _b64: &str) -> EngineResult<()> {
        Err(RemoteEngineError::Unavailable(self.reason.clone()))
    }
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod macos_clipboard {
    use super::*;
    use objc::rc::autoreleasepool;
    use objc::runtime::{BOOL, NO, Object};
    use objc::{class, msg_send, sel, sel_impl};

    pub struct MacOsPasteboardBackend;

    /// Must only be called inside an active `@autoreleasepool` (`objc::rc::autoreleasepool`).
    unsafe fn nsstring(s: &str) -> *mut Object {
        unsafe {
            let cls = class!(NSString);
            let obj: *mut Object = msg_send![cls, alloc];
            let bytes = s.as_ptr() as *const std::ffi::c_void;
            let len = s.len();
            // NSUTF8StringEncoding = 4
            let ns: *mut Object = msg_send![obj, initWithBytes:bytes length:len encoding:4usize];
            let _: *mut Object = msg_send![ns, autorelease];
            ns
        }
    }

    impl ClipboardBackend for MacOsPasteboardBackend {
        fn read_text(&self) -> EngineResult<Option<String>> {
            autoreleasepool(|| unsafe {
                let pb: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
                if pb.is_null() {
                    return Ok(None);
                }
                let ptype = nsstring("public.utf8-plain-text");
                let ns_str: *mut Object = msg_send![pb, stringForType:ptype];
                if ns_str.is_null() {
                    return Ok(None);
                }
                let c_ptr: *const libc::c_char = msg_send![ns_str, UTF8String];
                if c_ptr.is_null() {
                    return Ok(None);
                }
                let s = std::ffi::CStr::from_ptr(c_ptr).to_string_lossy().into_owned();
                Ok(Some(s))
            })
        }

        fn write_text(&self, text: &str) -> EngineResult<()> {
            autoreleasepool(|| unsafe {
                let pb: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
                if pb.is_null() {
                    return Err(RemoteEngineError::Unavailable(
                        "macOS NSPasteboard generalPasteboard unavailable".into(),
                    ));
                }
                let _: isize = msg_send![pb, clearContents];
                let ns = nsstring(text);
                let ptype = nsstring("public.utf8-plain-text");
                let ok: BOOL = msg_send![pb, setString:ns forType:ptype];
                if ok == NO {
                    return Err(RemoteEngineError::Other(
                        "NSPasteboard setString:forType: failed".into(),
                    ));
                }
                Ok(())
            })
        }

        fn read_image_png_b64(&self) -> EngineResult<Option<String>> {
            autoreleasepool(|| unsafe {
                let pb: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
                if pb.is_null() {
                    return Ok(None);
                }
                let ptype = nsstring("public.png");
                let ns_data: *mut Object = msg_send![pb, dataForType:ptype];
                if ns_data.is_null() {
                    return Ok(None);
                }
                let len: usize = msg_send![ns_data, length];
                let ptr: *const u8 = msg_send![ns_data, bytes];
                if ptr.is_null() || len == 0 {
                    return Ok(None);
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                use base64::Engine as _;
                Ok(Some(base64::engine::general_purpose::STANDARD.encode(slice)))
            })
        }

        fn write_image_png_b64(&self, b64: &str) -> EngineResult<()> {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| RemoteEngineError::InvalidArgument(e.to_string()))?;
            autoreleasepool(|| unsafe {
                let pb: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
                if pb.is_null() {
                    return Err(RemoteEngineError::Unavailable(
                        "macOS NSPasteboard generalPasteboard unavailable".into(),
                    ));
                }
                let _: isize = msg_send![pb, clearContents];
                let ns_data: *mut Object = msg_send![
                    class!(NSData),
                    dataWithBytes:bytes.as_ptr() as *const std::ffi::c_void
                    length:bytes.len()
                ];
                if ns_data.is_null() {
                    return Err(RemoteEngineError::Other(
                        "NSData dataWithBytes:length: returned null".into(),
                    ));
                }
                let ptype = nsstring("public.png");
                let ok: BOOL = msg_send![pb, setData:ns_data forType:ptype];
                if ok == NO {
                    return Err(RemoteEngineError::Other(
                        "NSPasteboard setData:forType: failed".into(),
                    ));
                }
                Ok(())
            })
        }

        fn change_count(&self) -> Option<u64> {
            autoreleasepool(|| unsafe {
                let pb: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
                if pb.is_null() {
                    return None;
                }
                let count: isize = msg_send![pb, changeCount];
                Some(count.max(0) as u64)
            })
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_clipboard {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    #[derive(Debug, Clone)]
    enum LinuxClipTool {
        Wayland { copy: PathBuf, paste: PathBuf },
        Xclip(PathBuf),
        Xsel(PathBuf),
    }

    pub struct LinuxClipboardBackend {
        tool: LinuxClipTool,
    }

    fn find_in_path(bin: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let full = dir.join(bin);
            if full.is_file() {
                return Some(full);
            }
        }
        None
    }

    impl LinuxClipboardBackend {
        pub fn detect() -> Option<Self> {
            let has_wayland = std::env::var_os("WAYLAND_DISPLAY")
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let has_x11 = std::env::var_os("DISPLAY")
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            if has_wayland {
                if let (Some(copy), Some(paste)) =
                    (find_in_path("wl-copy"), find_in_path("wl-paste"))
                {
                    return Some(Self {
                        tool: LinuxClipTool::Wayland { copy, paste },
                    });
                }
            }
            if has_x11 {
                if let Some(xclip) = find_in_path("xclip") {
                    return Some(Self {
                        tool: LinuxClipTool::Xclip(xclip),
                    });
                }
                if let Some(xsel) = find_in_path("xsel") {
                    return Some(Self {
                        tool: LinuxClipTool::Xsel(xsel),
                    });
                }
            }
            None
        }

        fn run_write(&self, bytes: &[u8], mime: Option<&str>) -> EngineResult<()> {
            let mut cmd = match &self.tool {
                LinuxClipTool::Wayland { copy, .. } => {
                    let mut c = Command::new(copy);
                    if let Some(m) = mime {
                        c.args(["--type", m]);
                    }
                    c
                }
                LinuxClipTool::Xclip(bin) => {
                    let mut c = Command::new(bin);
                    c.args(["-selection", "clipboard", "-i"]);
                    if let Some(m) = mime {
                        c.args(["-t", m]);
                    }
                    c
                }
                LinuxClipTool::Xsel(bin) => {
                    if mime.is_some() {
                        return Err(RemoteEngineError::Unavailable(
                            "xsel does not support binary image clipboard writes".into(),
                        ));
                    }
                    let mut c = Command::new(bin);
                    c.args(["--clipboard", "--input"]);
                    c
                }
            };
            use std::os::unix::process::CommandExt;
            let max_fd: libc::c_int = unsafe {
                let mut rlim = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) == 0 && rlim.rlim_cur > 3 {
                    (rlim.rlim_cur.min(8192)) as libc::c_int
                } else {
                    1024
                }
            };
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // Ensure daemonized clipboard owners (e.g. `xclip -i` / `wl-copy`) never retain
            // inherited non-CLOEXEC parent descriptors (flock FDs, sockets, SQLite handles).
            unsafe {
                cmd.pre_exec(move || {
                    for fd in 3..max_fd {
                        let flags = libc::fcntl(fd, libc::F_GETFD);
                        if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 {
                            let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                        }
                    }
                    Ok(())
                });
            }
            let mut child = cmd.spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes)?;
            }
            let status = child.wait()?;
            if !status.success() {
                return Err(RemoteEngineError::Other(format!(
                    "Linux clipboard write exited with {status}"
                )));
            }
            Ok(())
        }
    }

    impl ClipboardBackend for LinuxClipboardBackend {
        fn read_text(&self) -> EngineResult<Option<String>> {
            let output = match &self.tool {
                LinuxClipTool::Wayland { paste, .. } => Command::new(paste)
                    .args(["--no-newline", "--type", "text/plain"])
                    .output()?,
                LinuxClipTool::Xclip(bin) => Command::new(bin)
                    .args(["-selection", "clipboard", "-o"])
                    .output()?,
                LinuxClipTool::Xsel(bin) => Command::new(bin)
                    .args(["--clipboard", "--output"])
                    .output()?,
            };
            if !output.status.success() {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            if text.is_empty() {
                Ok(None)
            } else {
                Ok(Some(text))
            }
        }

        fn write_text(&self, text: &str) -> EngineResult<()> {
            self.run_write(text.as_bytes(), None)
        }

        fn read_image_png_b64(&self) -> EngineResult<Option<String>> {
            let output = match &self.tool {
                LinuxClipTool::Wayland { paste, .. } => Command::new(paste)
                    .args(["--type", "image/png"])
                    .output()?,
                LinuxClipTool::Xclip(bin) => Command::new(bin)
                    .args(["-selection", "clipboard", "-t", "image/png", "-o"])
                    .output()?,
                LinuxClipTool::Xsel(_) => return Ok(None),
            };
            if !output.status.success() || output.stdout.is_empty() {
                return Ok(None);
            }
            use base64::Engine as _;
            Ok(Some(
                base64::engine::general_purpose::STANDARD.encode(&output.stdout),
            ))
        }

        fn write_image_png_b64(&self, b64: &str) -> EngineResult<()> {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| RemoteEngineError::InvalidArgument(e.to_string()))?;
            self.run_write(&bytes, Some("image/png"))
        }
    }
}

#[cfg(target_os = "windows")]
mod win_clipboard {
    use super::*;
    use std::ffi::c_void;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(u_format: u32) -> *mut c_void;
        fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
        fn GetClipboardSequenceNumber() -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
        fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(h_mem: *mut c_void) -> i32;
        fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    struct OpenClipboardGuard;
    impl Drop for OpenClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    fn open_clipboard() -> EngineResult<OpenClipboardGuard> {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
            return Err(RemoteEngineError::Io(std::io::Error::last_os_error()));
        }
        Ok(OpenClipboardGuard)
    }

    pub struct WindowsClipboardBackend;

    impl ClipboardBackend for WindowsClipboardBackend {
        fn read_text(&self) -> EngineResult<Option<String>> {
            let _guard = open_clipboard()?;
            let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
            if handle.is_null() {
                return Ok(None);
            }
            let ptr = unsafe { GlobalLock(handle) } as *const u16;
            if ptr.is_null() {
                return Ok(None);
            }
            let mut len = 0usize;
            unsafe {
                while *ptr.add(len) != 0 {
                    len += 1;
                    if len > 8 * 1024 * 1024 {
                        break;
                    }
                }
            }
            let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
            let text = String::from_utf16_lossy(slice);
            unsafe {
                let _ = GlobalUnlock(handle);
            }
            Ok(Some(text))
        }

        fn write_text(&self, text: &str) -> EngineResult<()> {
            let _guard = open_clipboard()?;
            if unsafe { EmptyClipboard() } == 0 {
                return Err(RemoteEngineError::Io(std::io::Error::last_os_error()));
            }
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes_len = wide.len() * std::mem::size_of::<u16>();
            let h_mem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes_len) };
            if h_mem.is_null() {
                return Err(RemoteEngineError::Io(std::io::Error::last_os_error()));
            }
            let dst = unsafe { GlobalLock(h_mem) } as *mut u16;
            if dst.is_null() {
                unsafe {
                    let _ = GlobalFree(h_mem);
                }
                return Err(RemoteEngineError::Io(std::io::Error::last_os_error()));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(h_mem);
            }
            let set_res = unsafe { SetClipboardData(CF_UNICODETEXT, h_mem) };
            if set_res.is_null() {
                unsafe {
                    let _ = GlobalFree(h_mem);
                }
                return Err(RemoteEngineError::Io(std::io::Error::last_os_error()));
            }
            Ok(())
        }

        fn read_image_png_b64(&self) -> EngineResult<Option<String>> {
            Ok(None)
        }

        fn write_image_png_b64(&self, _b64: &str) -> EngineResult<()> {
            Err(RemoteEngineError::Unavailable(
                "Windows image clipboard write not yet implemented; use text clipboard".into(),
            ))
        }

        fn change_count(&self) -> Option<u64> {
            Some(u64::from(unsafe { GetClipboardSequenceNumber() }))
        }
    }
}

fn digest_payload(payload: &ClipboardPayloadDto) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(payload.mime_type.as_bytes());
    h.update(b"\0");
    if let Some(t) = payload.text.as_deref() {
        h.update(t.as_bytes());
    }
    h.update(b"\0");
    if let Some(img) = payload.image_b64.as_deref() {
        h.update(img.as_bytes());
    }
    h.finalize().into()
}

pub struct ClipboardSyncEngine {
    origin_id: String,
    seq: AtomicU64,
    last_remote_origin_seq: Mutex<(String, u64)>,
    last_applied_digest: Mutex<Option<[u8; 32]>>,
    last_seen_change_count: Mutex<Option<u64>>,
    backend: Arc<dyn ClipboardBackend>,
}

impl ClipboardSyncEngine {
    pub fn new(origin_id: impl Into<String>) -> Self {
        if is_headless_test_env() {
            return Self::with_backend(origin_id, Arc::new(InMemoryClipboardBackend::default()));
        }
        #[cfg(target_os = "macos")]
        {
            Self::with_backend(origin_id, Arc::new(macos_clipboard::MacOsPasteboardBackend))
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(backend) = linux_clipboard::LinuxClipboardBackend::detect() {
                Self::with_backend(origin_id, Arc::new(backend))
            } else {
                Self::with_backend(
                    origin_id,
                    Arc::new(UnavailableClipboardBackend::new(
                        "no Linux display session or clipboard tool (wl-clipboard / xclip / xsel) available",
                    )),
                )
            }
        }
        #[cfg(target_os = "windows")]
        {
            Self::with_backend(origin_id, Arc::new(win_clipboard::WindowsClipboardBackend))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            Self::with_backend(
                origin_id,
                Arc::new(UnavailableClipboardBackend::new(
                    "native clipboard backend unavailable on this platform",
                )),
            )
        }
    }

    pub fn with_backend(origin_id: impl Into<String>, backend: Arc<dyn ClipboardBackend>) -> Self {
        let initial_change = backend.change_count();
        Self {
            origin_id: origin_id.into(),
            seq: AtomicU64::new(0),
            last_remote_origin_seq: Mutex::new((String::new(), 0)),
            last_applied_digest: Mutex::new(None),
            last_seen_change_count: Mutex::new(initial_change),
            backend,
        }
    }

    pub fn headless(origin_id: impl Into<String>) -> Self {
        Self::with_backend(origin_id, Arc::new(InMemoryClipboardBackend::default()))
    }

    pub fn origin_id(&self) -> &str {
        &self.origin_id
    }

    pub fn change_count(&self) -> Option<u64> {
        self.backend.change_count()
    }

    pub fn read_text(&self) -> EngineResult<Option<String>> {
        self.backend.read_text()
    }

    pub fn write_text(&self, text: &str) -> EngineResult<()> {
        self.backend.write_text(text)
    }

    pub fn read_image_png_b64(&self) -> EngineResult<Option<String>> {
        self.backend.read_image_png_b64()
    }

    pub fn write_image_png_b64(&self, b64: &str) -> EngineResult<()> {
        self.backend.write_image_png_b64(b64)
    }

    /// Polls the OS clipboard and returns `Some(payload)` only when local clipboard contents
    /// changed since the last observed/applied digest (using `change_count()` as fast-path).
    pub fn poll_local_change(&self) -> EngineResult<Option<ClipboardPayloadDto>> {
        if let Some(count) = self.backend.change_count() {
            let mut prev = self.last_seen_change_count.lock();
            if *prev == Some(count) {
                return Ok(None);
            }
            *prev = Some(count);
        }
        let payload = self.get_local()?;
        let digest = digest_payload(&payload);
        let mut prev_digest = self.last_applied_digest.lock();
        if *prev_digest == Some(digest) {
            return Ok(None);
        }
        *prev_digest = Some(digest);
        Ok(Some(payload))
    }

    pub fn get_local(&self) -> EngineResult<ClipboardPayloadDto> {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(text) = self.backend.read_text()? {
            return Ok(ClipboardPayloadDto {
                mime_type: "text/plain".to_string(),
                text: Some(text),
                image_b64: None,
                origin_id: self.origin_id.clone(),
                seq,
            });
        }
        if let Some(image_b64) = self.backend.read_image_png_b64()? {
            return Ok(ClipboardPayloadDto {
                mime_type: "image/png".to_string(),
                text: None,
                image_b64: Some(image_b64),
                origin_id: self.origin_id.clone(),
                seq,
            });
        }
        Ok(ClipboardPayloadDto {
            mime_type: "text/plain".to_string(),
            text: Some(String::new()),
            image_b64: None,
            origin_id: self.origin_id.clone(),
            seq,
        })
    }

    /// Sets local clipboard directly from a local caller (CLI / host UI) without remote loop guard.
    pub fn set_local_text(&self, text: &str) -> EngineResult<ClipboardPayloadDto> {
        self.backend.write_text(text)?;
        if let Some(c) = self.backend.change_count() {
            *self.last_seen_change_count.lock() = Some(c);
        }
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let payload = ClipboardPayloadDto {
            mime_type: "text/plain".to_string(),
            text: Some(text.to_string()),
            image_b64: None,
            origin_id: self.origin_id.clone(),
            seq,
        };
        *self.last_applied_digest.lock() = Some(digest_payload(&payload));
        Ok(payload)
    }

    pub fn set_local_image_png_b64(&self, b64: &str) -> EngineResult<ClipboardPayloadDto> {
        self.backend.write_image_png_b64(b64)?;
        if let Some(c) = self.backend.change_count() {
            *self.last_seen_change_count.lock() = Some(c);
        }
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let payload = ClipboardPayloadDto {
            mime_type: "image/png".to_string(),
            text: None,
            image_b64: Some(b64.to_string()),
            origin_id: self.origin_id.clone(),
            seq,
        };
        *self.last_applied_digest.lock() = Some(digest_payload(&payload));
        Ok(payload)
    }

    /// Applies a remote clipboard payload, returning `false` when suppressed by loop prevention.
    pub fn apply_remote(&self, payload: &ClipboardPayloadDto) -> EngineResult<bool> {
        if payload.origin_id == self.origin_id {
            return Ok(false);
        }
        {
            let mut last = self.last_remote_origin_seq.lock();
            if last.0 == payload.origin_id && payload.seq <= last.1 {
                return Ok(false);
            }
            *last = (payload.origin_id.clone(), payload.seq);
        }
        let digest = digest_payload(payload);
        {
            let mut prev_digest = self.last_applied_digest.lock();
            if *prev_digest == Some(digest) {
                return Ok(false);
            }
            *prev_digest = Some(digest);
        }
        if let Some(text) = payload.text.as_deref() {
            self.backend.write_text(text)?;
            if let Some(c) = self.backend.change_count() {
                *self.last_seen_change_count.lock() = Some(c);
            }
            return Ok(true);
        }
        if let Some(image_b64) = payload.image_b64.as_deref() {
            self.backend.write_image_png_b64(image_b64)?;
            if let Some(c) = self.backend.change_count() {
                *self.last_seen_change_count.lock() = Some(c);
            }
            return Ok(true);
        }
        Ok(false)
    }
}
