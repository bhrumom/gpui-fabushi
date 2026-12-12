//! Cross-platform OS Global Hotkey Manager, macOS NSPanel overlay/popover polish,
//! and OS permission settings launcher for **Fabushi Point and Chat (指向提问)**.
//!
//! - **macOS**: Carbon `RegisterEventHotKey` via `native/macos_global_hotkey.m` (zero Accessibility
//!   or Input Monitoring permissions required), AppKit `NSPanel` polish, and Privacy links.
//! - **Windows**: Raw Win32 `RegisterHotKey` / `GetMessageW` on a dedicated message thread with
//!   clean `WM_QUIT` teardown (zero extra Cargo crates).
//! - **Linux**: Runtime-loaded `libX11.so.6` root-window `XGrabKey` (all 4 Lock/Mod2 permutations)
//!   with self-pipe `poll()` loop and safe `BadAccess` handler; honest Wayland fallback guiding
//!   users to bind `fabushi point-and-chat`.

use fabushi_ui_specs::point_and_chat::HotkeySpec;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::sync::Notify;

/// OS privacy permission pane opened from Point and Chat permission cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionSettingKind {
    ScreenRecording,
    Accessibility,
}

/// Snapshot of current global hotkey registration status and optional conflict/platform hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalHotkeyStatus {
    pub registered: bool,
    pub active_spec: String,
    pub display_label: String,
    pub error_or_hint: Option<String>,
}

impl Default for GlobalHotkeyStatus {
    fn default() -> Self {
        let default_spec = HotkeySpec::default_for_platform(std::env::consts::OS);
        Self {
            registered: false,
            active_spec: default_spec.to_config_string(),
            display_label: default_spec.display_label(cfg!(target_os = "macos")),
            error_or_hint: None,
        }
    }
}

struct ManagerState {
    status: GlobalHotkeyStatus,
    backend: PlatformBackendHandle,
}

/// Manages a single OS-wide global hotkey binding for Fabushi Point and Chat.
/// Trigger events wake [`GlobalHotkeyManager::trigger_notify`] reactively (zero polling).
pub struct GlobalHotkeyManager {
    notify: Arc<Notify>,
    state: Mutex<ManagerState>,
}

impl GlobalHotkeyManager {
    pub fn new() -> Self {
        Self {
            notify: Arc::new(Notify::new()),
            state: Mutex::new(ManagerState {
                status: GlobalHotkeyStatus::default(),
                backend: PlatformBackendHandle::default(),
            }),
        }
    }

    pub fn trigger_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }

    /// Parses `spec_str` via [`HotkeySpec::parse`], replaces any prior OS hotkey registration,
    /// and returns the resulting [`GlobalHotkeyStatus`].
    pub fn register_from_spec(&self, spec_str: &str) -> GlobalHotkeyStatus {
        let mut guard = self.state.lock();
        guard.backend.unregister();

        let spec = match HotkeySpec::parse(spec_str) {
            Ok(parsed) => parsed,
            Err(err) => {
                let trimmed = spec_str.trim().to_string();
                let st = GlobalHotkeyStatus {
                    registered: false,
                    active_spec: trimmed.clone(),
                    display_label: trimmed,
                    error_or_hint: Some(err),
                };
                guard.status = st.clone();
                return st;
            }
        };

        let active_spec = spec.to_config_string();
        let display_label = spec.display_label(cfg!(target_os = "macos"));
        let conflict_hint = spec.conflict_warning(std::env::consts::OS).map(str::to_string);
        let (registered, error_or_hint) = if !native_allowed() {
            (false, Some("Global hotkey OS registration is disabled in test/offline mode.".to_string()))
        } else {
            match platform_register(&spec, Arc::clone(&self.notify), &mut guard.backend) {
                Ok(platform_hint) => (true, platform_hint.or(conflict_hint)),
                Err(err) => (false, Some(err)),
            }
        };
        let st = GlobalHotkeyStatus { registered, active_spec, display_label, error_or_hint };
        guard.status = st.clone();
        st
    }

    pub fn unregister(&self) {
        let mut guard = self.state.lock();
        guard.backend.unregister();
        guard.status.registered = false;
    }

    pub fn status(&self) -> GlobalHotkeyStatus {
        self.state.lock().status.clone()
    }

    /// Opens the OS privacy settings pane for Screen Recording or Accessibility.
    pub fn open_os_permission_settings(kind: PermissionSettingKind) {
        #[cfg(target_os = "macos")]
        if native_allowed() {
            let code = matches!(kind, PermissionSettingKind::Accessibility) as i32;
            unsafe { macos_backend::fabushi_macos_open_privacy_settings(code) };
        }
        #[cfg(target_os = "windows")]
        {
            let _ = kind;
            if native_allowed() {
                let _ = std::process::Command::new("explorer.exe").arg("ms-settings:privacy").spawn();
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = kind;
    }

    /// Configures a macOS `WindowKind::PopUp` overlay borderless/transparent above menu bar & dock.
    /// # Safety
    /// `ns_view` must be a valid AppKit `NSView *` from `AppKitWindowHandle.ns_view`, or null.
    #[cfg(target_os = "macos")]
    pub unsafe fn configure_macos_overlay_window(ns_view: *mut std::ffi::c_void, x: f64, y: f64, w: f64, h: f64) {
        if !ns_view.is_null() && native_allowed() {
            unsafe { macos_backend::fabushi_macos_configure_point_overlay_window(ns_view, x, y, w, h) };
        }
    }

    /// Configures the macOS Ask/Chat `NSPanel` non-activating at global CG `(x, y, w, h)` and optionally key.
    /// # Safety
    /// `ns_view` must be a valid AppKit `NSView *` from `AppKitWindowHandle.ns_view`, or null.
    #[cfg(target_os = "macos")]
    pub unsafe fn configure_macos_popover_window(
        ns_view: *mut std::ffi::c_void, x: f64, y: f64, w: f64, h: f64, make_key: bool,
    ) {
        if !ns_view.is_null() && native_allowed() {
            unsafe { macos_backend::fabushi_macos_configure_point_popover_window(ns_view, x, y, w, h, make_key as i32) };
        }
    }
}

impl Default for GlobalHotkeyManager { fn default() -> Self { Self::new() } }
impl Drop for GlobalHotkeyManager { fn drop(&mut self) { self.unregister(); } }

/// Module-level wrapper for [`GlobalHotkeyManager::open_os_permission_settings`].
pub fn open_os_permission_settings(kind: PermissionSettingKind) {
    GlobalHotkeyManager::open_os_permission_settings(kind);
}

/// Module-level wrapper for [`GlobalHotkeyManager::configure_macos_overlay_window`].
/// # Safety
/// Same safety contract as [`GlobalHotkeyManager::configure_macos_overlay_window`].
#[cfg(target_os = "macos")]
pub unsafe fn configure_macos_overlay_window(ns_view: *mut std::ffi::c_void, x: f64, y: f64, w: f64, h: f64) {
    unsafe { GlobalHotkeyManager::configure_macos_overlay_window(ns_view, x, y, w, h) };
}

/// Module-level wrapper for [`GlobalHotkeyManager::configure_macos_popover_window`].
/// # Safety
/// Same safety contract as [`GlobalHotkeyManager::configure_macos_popover_window`].
#[cfg(target_os = "macos")]
pub unsafe fn configure_macos_popover_window(ns_view: *mut std::ffi::c_void, x: f64, y: f64, w: f64, h: f64, make_key: bool) {
    unsafe { GlobalHotkeyManager::configure_macos_popover_window(ns_view, x, y, w, h, make_key) };
}

fn native_allowed() -> bool {
    !cfg!(test) && std::env::var_os("GPUI_OFFLINE_TEST").is_none()
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", test))]
fn canonical_key_token(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(r) = lower.strip_prefix("key").filter(|r| r.len() == 1 && r.as_bytes()[0].is_ascii_lowercase()) {
        return r.to_string();
    }
    if let Some(r) = lower.strip_prefix("digit").filter(|r| r.len() == 1 && r.as_bytes()[0].is_ascii_digit()) {
        return r.to_string();
    }
    match lower.as_str() {
        "spacebar" => "space", "period" | "dot" => ".", "comma" => ",", "slash" => "/",
        "backslash" => "\\", "semicolon" => ";", "quote" => "'", "minus" => "-",
        "equal" | "equals" => "=", "grave" | "backquote" => "`", "bracketleft" => "[",
        "bracketright" => "]", "return" => "enter", "delete" => "backspace", "esc" => "escape",
        "arrowleft" => "left", "arrowright" => "right", "arrowup" => "up", "arrowdown" => "down",
        other => other,
    }
    .to_string()
}

#[cfg(any(target_os = "macos", test))]
fn macos_carbon_modifiers(spec: &HotkeySpec) -> u32 {
    (if spec.meta { 1 << 8 } else { 0 }) | (if spec.shift { 1 << 9 } else { 0 })
        | (if spec.alt { 1 << 11 } else { 0 }) | (if spec.ctrl { 1 << 12 } else { 0 })
}

#[cfg(any(target_os = "macos", test))]
fn macos_carbon_keycode(key: &str) -> Option<u32> {
    const TABLE: &[(&str, u32)] = &[
        ("a", 0x00), ("s", 0x01), ("d", 0x02), ("f", 0x03), ("h", 0x04), ("g", 0x05),
        ("z", 0x06), ("x", 0x07), ("c", 0x08), ("v", 0x09), ("b", 0x0B), ("q", 0x0C),
        ("w", 0x0D), ("e", 0x0E), ("r", 0x0F), ("y", 0x10), ("t", 0x11), ("1", 0x12),
        ("2", 0x13), ("3", 0x14), ("4", 0x15), ("6", 0x16), ("5", 0x17), ("=", 0x18),
        ("9", 0x19), ("7", 0x1A), ("-", 0x1B), ("8", 0x1C), ("0", 0x1D), ("]", 0x1E),
        ("o", 0x1F), ("u", 0x20), ("[", 0x21), ("i", 0x22), ("p", 0x23), ("enter", 0x24),
        ("l", 0x25), ("j", 0x26), ("'", 0x27), ("k", 0x28), (";", 0x29), ("\\", 0x2A),
        (",", 0x2B), ("/", 0x2C), ("n", 0x2D), ("m", 0x2E), (".", 0x2F), ("tab", 0x30),
        ("space", 0x31), ("`", 0x32), ("backspace", 0x33), ("escape", 0x35),
        ("f5", 0x60), ("f6", 0x61), ("f7", 0x62), ("f3", 0x63), ("f8", 0x64), ("f9", 0x65),
        ("f11", 0x67), ("f10", 0x6D), ("f12", 0x6F), ("f4", 0x76), ("f2", 0x78), ("f1", 0x7A),
        ("left", 0x7B), ("right", 0x7C), ("down", 0x7D), ("up", 0x7E),
    ];
    let norm = canonical_key_token(key);
    TABLE.iter().find(|(k, _)| *k == norm.as_str()).map(|(_, v)| *v)
}

#[cfg(any(target_os = "windows", test))]
fn windows_modifiers(spec: &HotkeySpec) -> u32 {
    0x4000 | (if spec.alt { 0x0001 } else { 0 }) | (if spec.ctrl { 0x0002 } else { 0 })
        | (if spec.shift { 0x0004 } else { 0 }) | (if spec.meta { 0x0008 } else { 0 })
}

#[cfg(any(target_os = "windows", test))]
fn windows_vk_code(key: &str) -> Option<u32> {
    let norm = canonical_key_token(key);
    if norm.len() == 1 {
        let b = norm.as_bytes()[0];
        if b.is_ascii_lowercase() { return Some((b - b'a' + 0x41) as u32); }
        if b.is_ascii_digit() { return Some(b as u32); }
    }
    if let Some(n) = norm.strip_prefix('f').and_then(|s| s.parse::<u32>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some(0x6F + n);
    }
    match norm.as_str() {
        "space" => Some(0x20), "backspace" => Some(0x08), "tab" => Some(0x09),
        "enter" => Some(0x0D), "escape" => Some(0x1B), "left" => Some(0x25),
        "up" => Some(0x26), "right" => Some(0x27), "down" => Some(0x28),
        ";" => Some(0xBA), "=" => Some(0xBB), "," => Some(0xBC), "-" => Some(0xBD),
        "." => Some(0xBE), "/" => Some(0xBF), "`" => Some(0xC0), "[" => Some(0xDB),
        "\\" => Some(0xDC), "]" => Some(0xDD), "'" => Some(0xDE),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_x11_modifiers(spec: &HotkeySpec) -> u32 {
    (if spec.shift { 1 << 0 } else { 0 }) | (if spec.ctrl { 1 << 2 } else { 0 })
        | (if spec.alt { 1 << 3 } else { 0 }) | (if spec.meta { 1 << 6 } else { 0 })
}

#[cfg(any(target_os = "linux", test))]
fn linux_x11_keysym(key: &str) -> Option<u64> {
    let norm = canonical_key_token(key);
    if norm.len() == 1 && (norm.as_bytes()[0].is_ascii_lowercase() || norm.as_bytes()[0].is_ascii_digit()) {
        return Some(norm.as_bytes()[0] as u64);
    }
    if let Some(n) = norm.strip_prefix('f').and_then(|s| s.parse::<u64>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some(0xFFBD + n);
    }
    match norm.as_str() {
        "space" => Some(0x0020), "backspace" => Some(0xFF08), "tab" => Some(0xFF09),
        "enter" => Some(0xFF0D), "escape" => Some(0xFF1B), "left" => Some(0xFF51),
        "up" => Some(0xFF52), "right" => Some(0xFF53), "down" => Some(0xFF54),
        "'" => Some(0x0027), "," => Some(0x002C), "-" => Some(0x002D), "." => Some(0x002E),
        "/" => Some(0x002F), ";" => Some(0x003B), "=" => Some(0x003D), "[" => Some(0x005B),
        "\\" => Some(0x005C), "]" => Some(0x005D), "`" => Some(0x0060),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod macos_backend {
    use super::{HotkeySpec, macos_carbon_keycode, macos_carbon_modifiers};
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::sync::Arc;
    use tokio::sync::Notify;

    unsafe extern "C" {
        pub(super) fn fabushi_macos_register_global_hotkey(keycode: u32, mods: u32, cb: extern "C" fn()) -> i32;
        pub(super) fn fabushi_macos_unregister_global_hotkey();
        pub(super) fn fabushi_macos_configure_point_overlay_window(v: *mut c_void, x: f64, y: f64, w: f64, h: f64);
        pub(super) fn fabushi_macos_configure_point_popover_window(v: *mut c_void, x: f64, y: f64, w: f64, h: f64, make_key: i32);
        pub(super) fn fabushi_macos_open_privacy_settings(kind: i32);
    }

    static ACTIVE_NOTIFY: Mutex<Option<Arc<Notify>>> = Mutex::new(None);
    extern "C" fn hotkey_callback_trampoline() {
        if let Some(n) = ACTIVE_NOTIFY.lock().clone() { n.notify_one(); }
    }

    #[derive(Default)]
    pub(super) struct PlatformBackendHandle { active: bool }
    impl PlatformBackendHandle {
        pub(super) fn unregister(&mut self) {
            if self.active {
                self.active = false;
                *ACTIVE_NOTIFY.lock() = None;
                unsafe { fabushi_macos_unregister_global_hotkey() };
            }
        }
    }

    pub(super) fn platform_register(
        spec: &HotkeySpec, notify: Arc<Notify>, backend: &mut PlatformBackendHandle,
    ) -> Result<Option<String>, String> {
        let keycode = macos_carbon_keycode(&spec.key)
            .ok_or_else(|| format!("Unsupported macOS hotkey key '{}'.", spec.key))?;
        let modifiers = macos_carbon_modifiers(spec);
        *ACTIVE_NOTIFY.lock() = Some(notify);
        let status = unsafe { fabushi_macos_register_global_hotkey(keycode, modifiers, hotkey_callback_trampoline) };
        if status == 0 {
            backend.active = true;
            Ok(None)
        } else {
            *ACTIVE_NOTIFY.lock() = None;
            let label = spec.display_label(true);
            Err(format!("Could not register macOS global hotkey '{label}' (OSStatus {status}). It may conflict with Spotlight, Raycast, or Alfred — try ⌥⇧Space or ⌘⇧. in Settings."))
        }
    }
}

#[cfg(target_os = "macos")]
use macos_backend::{PlatformBackendHandle, platform_register};

#[cfg(target_os = "windows")]
mod windows_backend {
    use super::{HotkeySpec, windows_modifiers, windows_vk_code};
    use std::ffi::c_void;
    use std::sync::{Arc, mpsc};
    use std::thread::JoinHandle;
    use tokio::sync::Notify;

    const HOTKEY_ID: i32 = 0x4642;
    const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const ERROR_HOTKEY_ALREADY_REGISTERED: u32 = 1409;

    #[repr(C)]
    struct WinPoint { _x: i32, _y: i32 }
    #[repr(C)]
    struct WinMsg { _hwnd: *mut c_void, message: u32, wparam: usize, _lparam: isize, _time: u32, _pt: WinPoint }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
        fn GetMessageW(msg: *mut WinMsg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
        fn PeekMessageW(msg: *mut WinMsg, hwnd: *mut c_void, min: u32, max: u32, rm: u32) -> i32;
        fn PostThreadMessageW(id_thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetLastError() -> u32;
    }

    #[derive(Default)]
    pub(super) struct PlatformBackendHandle { thread_id: u32, join: Option<JoinHandle<()>> }
    impl PlatformBackendHandle {
        pub(super) fn unregister(&mut self) {
            if self.thread_id != 0 {
                let tid = std::mem::replace(&mut self.thread_id, 0);
                unsafe { let _ = PostThreadMessageW(tid, WM_QUIT, 0, 0); }
            }
            if let Some(handle) = self.join.take() { let _ = handle.join(); }
        }
    }

    pub(super) fn platform_register(
        spec: &HotkeySpec, notify: Arc<Notify>, backend: &mut PlatformBackendHandle,
    ) -> Result<Option<String>, String> {
        let vk = windows_vk_code(&spec.key)
            .ok_or_else(|| format!("Unsupported Windows hotkey key '{}'.", spec.key))?;
        let mods = windows_modifiers(spec);
        let label = spec.display_label(false);
        let (tx, rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let handle = std::thread::Builder::new()
            .name("fabushi-win-hotkey".to_string())
            .spawn(move || unsafe {
                let mut msg = WinMsg {
                    _hwnd: std::ptr::null_mut(), message: 0, wparam: 0,
                    _lparam: 0, _time: 0, _pt: WinPoint { _x: 0, _y: 0 },
                };
                let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 0);
                let tid = GetCurrentThreadId();
                if RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, mods, vk) == 0 {
                    let code = GetLastError();
                    let err = if code == ERROR_HOTKEY_ALREADY_REGISTERED {
                        format!("Global hotkey '{label}' is already in use by another app (Win32 error {code}).")
                    } else {
                        format!("Failed to register Windows hotkey '{label}' (Win32 error {code}).")
                    };
                    let _ = tx.send(Err(err));
                    return;
                }
                let _ = tx.send(Ok(tid));
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY && msg.wparam == HOTKEY_ID as usize { notify.notify_one(); }
                }
                let _ = UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
            })
            .map_err(|e| format!("Failed to start Windows hotkey thread: {e}"))?;

        match rx.recv() {
            Ok(Ok(tid)) => { backend.thread_id = tid; backend.join = Some(handle); Ok(None) }
            Ok(Err(err)) => { let _ = handle.join(); Err(err) }
            Err(_) => { let _ = handle.join(); Err("Windows hotkey worker exited unexpectedly.".to_string()) }
        }
    }
}

#[cfg(target_os = "windows")]
use windows_backend::{PlatformBackendHandle, platform_register};

#[cfg(target_os = "linux")]
mod linux_backend {
    use super::{HotkeySpec, linux_x11_keysym, linux_x11_modifiers};
    use parking_lot::Mutex;
    use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::{Arc, OnceLock, mpsc};
    use std::thread::JoinHandle;
    use tokio::sync::Notify;

    const RTLD_LAZY: c_int = 1;
    const POLLIN: i16 = 0x0001;
    const POLLERR: i16 = 0x0008;
    const POLLHUP: i16 = 0x0010;
    const LOCK_MASK: u32 = 1 << 1;
    const MOD2_MASK: u32 = 1 << 4;
    const RELEVANT_MODS: u32 = (1 << 0) | (1 << 2) | (1 << 3) | (1 << 6);
    const LOCK_MOD2_PERMS: [u32; 4] = [0, LOCK_MASK, MOD2_MASK, LOCK_MASK | MOD2_MASK];
    const GRAB_MODE_ASYNC: c_int = 1;
    const KEY_PRESS: c_int = 2;
    const BAD_ACCESS: u8 = 10;
    const WAYLAND_HINT: &str = "Wayland restricts background global hotkeys. Bind `fabushi point-and-chat` to any shortcut in your Wayland compositor settings (or trigger from the tray / command palette).";

    #[repr(C)]
    struct PollFd { fd: c_int, events: i16, revents: i16 }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XKeyEvent {
        _event_type: c_int, _serial: c_ulong, _send_event: c_int, _display: *mut c_void,
        _window: c_ulong, _root: c_ulong, _subwindow: c_ulong, _time: c_ulong,
        _x: c_int, _y: c_int, _x_root: c_int, _y_root: c_int,
        state: c_uint, keycode: c_uint, _same_screen: c_int,
    }

    #[repr(C)]
    union XEvent { event_type: c_int, xkey: XKeyEvent, pad: [c_long; 24] }

    #[repr(C)]
    struct XErrorEvent {
        _event_type: c_int, _display: *mut c_void, _resourceid: c_ulong, _serial: c_ulong,
        error_code: u8, _request_code: u8, _minor_code: u8,
    }

    type XErrorHandler = unsafe extern "C" fn(*mut c_void, *mut XErrorEvent) -> c_int;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn pipe(fds: *mut c_int) -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
    }

    #[derive(Clone, Copy)]
    struct X11Api {
        open_display: unsafe extern "C" fn(*const c_char) -> *mut c_void,
        close_display: unsafe extern "C" fn(*mut c_void) -> c_int,
        default_root_window: unsafe extern "C" fn(*mut c_void) -> c_ulong,
        connection_number: unsafe extern "C" fn(*mut c_void) -> c_int,
        keysym_to_keycode: unsafe extern "C" fn(*mut c_void, c_ulong) -> u8,
        grab_key: unsafe extern "C" fn(*mut c_void, c_int, c_uint, c_ulong, c_int, c_int, c_int) -> c_int,
        ungrab_key: unsafe extern "C" fn(*mut c_void, c_int, c_uint, c_ulong) -> c_int,
        sync: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        pending: unsafe extern "C" fn(*mut c_void) -> c_int,
        next_event: unsafe extern "C" fn(*mut c_void, *mut XEvent) -> c_int,
        set_error_handler: unsafe extern "C" fn(Option<XErrorHandler>) -> Option<XErrorHandler>,
    }

    unsafe impl Send for X11Api {}
    unsafe impl Sync for X11Api {}

    impl X11Api {
        fn load() -> Option<&'static Self> {
            static API: OnceLock<Option<X11Api>> = OnceLock::new();
            API.get_or_init(|| unsafe {
                let mut h = dlopen(c"libX11.so.6".as_ptr(), RTLD_LAZY);
                if h.is_null() { h = dlopen(c"libX11.so".as_ptr(), RTLD_LAZY); }
                if h.is_null() { return None; }
                macro_rules! sym {
                    ($name:expr) => {{
                        let p = dlsym(h, $name.as_ptr());
                        if p.is_null() { return None; }
                        std::mem::transmute(p)
                    }};
                }
                Some(X11Api {
                    open_display: sym!(c"XOpenDisplay"),
                    close_display: sym!(c"XCloseDisplay"),
                    default_root_window: sym!(c"XDefaultRootWindow"),
                    connection_number: sym!(c"XConnectionNumber"),
                    keysym_to_keycode: sym!(c"XKeysymToKeycode"),
                    grab_key: sym!(c"XGrabKey"),
                    ungrab_key: sym!(c"XUngrabKey"),
                    sync: sym!(c"XSync"),
                    pending: sym!(c"XPending"),
                    next_event: sym!(c"XNextEvent"),
                    set_error_handler: sym!(c"XSetErrorHandler"),
                })
            })
            .as_ref()
        }
    }

    static X11_ERR_LOCK: Mutex<()> = Mutex::new(());
    static LAST_X11_ERR: AtomicU8 = AtomicU8::new(0);

    unsafe extern "C" fn x11_grab_error_handler(_: *mut c_void, err: *mut XErrorEvent) -> c_int {
        if !err.is_null() {
            LAST_X11_ERR.store(unsafe { (*err).error_code }, Ordering::SeqCst);
        }
        0
    }

    unsafe fn ungrab_all(x11: X11Api, dpy: *mut c_void, keycode: u8, mods: u32, root: c_ulong) {
        unsafe {
            for extra in LOCK_MOD2_PERMS {
                let _ = (x11.ungrab_key)(dpy, keycode as c_int, mods | extra, root);
            }
            let _ = (x11.sync)(dpy, 0);
        }
    }

    fn run_x11_worker(
        x11: X11Api,
        keysym: u64,
        x_mods: u32,
        label: String,
        has_wayland: bool,
        wake_read_fd: c_int,
        notify: Arc<Notify>,
        tx: mpsc::SyncSender<Result<(), String>>,
    ) {
        unsafe {
            let dpy = (x11.open_display)(std::ptr::null());
            if dpy.is_null() {
                let _ = close(wake_read_fd);
                let msg = if has_wayland { WAYLAND_HINT } else { "Could not open X11 display." };
                let _ = tx.send(Err(msg.to_string()));
                return;
            }
            let root = (x11.default_root_window)(dpy);
            let keycode = (x11.keysym_to_keycode)(dpy, keysym as c_ulong);
            let setup_err = if keycode == 0 {
                Some(format!("X11 keyboard map has no keycode for '{label}'."))
            } else {
                let err_code = {
                    let _guard = X11_ERR_LOCK.lock();
                    LAST_X11_ERR.store(0, Ordering::SeqCst);
                    let prev = (x11.set_error_handler)(Some(x11_grab_error_handler));
                    for extra in LOCK_MOD2_PERMS {
                        let _ = (x11.grab_key)(
                            dpy, keycode as c_int, x_mods | extra, root, 0, GRAB_MODE_ASYNC, GRAB_MODE_ASYNC,
                        );
                    }
                    let _ = (x11.sync)(dpy, 0);
                    let _ = (x11.set_error_handler)(prev);
                    LAST_X11_ERR.load(Ordering::SeqCst)
                };
                if err_code == 0 {
                    None
                } else {
                    ungrab_all(x11, dpy, keycode, x_mods, root);
                    Some(if err_code == BAD_ACCESS {
                        format!("X11 global hotkey '{label}' is already grabbed by another app. Change it in Settings or bind `fabushi point-and-chat`.")
                    } else {
                        format!("Failed to grab X11 global hotkey '{label}' (X11 error {err_code}).")
                    })
                }
            };
            if let Some(msg) = setup_err {
                let _ = (x11.close_display)(dpy);
                let _ = close(wake_read_fd);
                let _ = tx.send(Err(msg));
                return;
            }
            let _ = tx.send(Ok(()));

            let mut fds = [
                PollFd { fd: (x11.connection_number)(dpy), events: POLLIN, revents: 0 },
                PollFd { fd: wake_read_fd, events: POLLIN, revents: 0 },
            ];
            loop {
                fds[0].revents = 0;
                fds[1].revents = 0;
                let pr = poll(fds.as_mut_ptr(), 2, -1);
                if pr < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (fds[1].revents & (POLLIN | POLLHUP | POLLERR)) != 0 {
                    let mut drain = [0u8; 16];
                    let _ = read(wake_read_fd, drain.as_mut_ptr() as *mut c_void, drain.len());
                    break;
                }
                if (fds[0].revents & (POLLHUP | POLLERR)) != 0 {
                    break;
                }
                if (fds[0].revents & POLLIN) != 0 {
                    while (x11.pending)(dpy) > 0 {
                        let mut ev = XEvent { pad: [0; 24] };
                        let _ = (x11.next_event)(dpy, &mut ev);
                        if ev.event_type == KEY_PRESS
                            && ev.xkey.keycode == keycode as c_uint
                            && (ev.xkey.state & RELEVANT_MODS) == x_mods
                        {
                            notify.notify_one();
                        }
                    }
                }
            }
            ungrab_all(x11, dpy, keycode, x_mods, root);
            let _ = (x11.close_display)(dpy);
            let _ = close(wake_read_fd);
        }
    }

    #[derive(Default)]
    pub(super) struct PlatformBackendHandle {
        wake_write_fd: Option<c_int>,
        join: Option<JoinHandle<()>>,
    }

    impl PlatformBackendHandle {
        pub(super) fn unregister(&mut self) {
            if let Some(fd) = self.wake_write_fd.take() {
                let byte = 1u8;
                unsafe {
                    let _ = write(fd, &byte as *const u8 as *const c_void, 1);
                    let _ = close(fd);
                }
            }
            if let Some(handle) = self.join.take() {
                let _ = handle.join();
            }
        }
    }

    pub(super) fn platform_register(
        spec: &HotkeySpec,
        notify: Arc<Notify>,
        backend: &mut PlatformBackendHandle,
    ) -> Result<Option<String>, String> {
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        if has_wayland && !has_x11 {
            return Err(WAYLAND_HINT.to_string());
        }
        if !has_x11 {
            return Err("No X11 display detected (DISPLAY is unset). Bind `fabushi point-and-chat` to a desktop shortcut or trigger from the tray.".to_string());
        }
        let keysym = linux_x11_keysym(&spec.key)
            .ok_or_else(|| format!("Unsupported Linux X11 hotkey key '{}'.", spec.key))?;
        let x_mods = linux_x11_modifiers(spec);
        let label = spec.display_label(false);
        let x11 = X11Api::load().copied().ok_or_else(|| {
            if has_wayland { WAYLAND_HINT } else { "libX11.so.6 could not be loaded. Bind `fabushi point-and-chat` in your desktop environment shortcuts." }.to_string()
        })?;

        let mut pipe_fds = [-1 as c_int; 2];
        if unsafe { pipe(pipe_fds.as_mut_ptr()) } != 0 {
            return Err("Failed to allocate internal X11 hotkey wake pipe.".to_string());
        }
        let (wake_read_fd, wake_write_fd) = (pipe_fds[0], pipe_fds[1]);
        let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let handle = std::thread::Builder::new()
            .name("fabushi-x11-hotkey".to_string())
            .spawn(move || run_x11_worker(x11, keysym, x_mods, label, has_wayland, wake_read_fd, notify, tx))
            .map_err(|e| {
                unsafe { let _ = close(wake_read_fd); let _ = close(wake_write_fd); }
                format!("Failed to start Linux X11 hotkey thread: {e}")
            })?;

        match rx.recv() {
            Ok(Ok(())) => {
                backend.wake_write_fd = Some(wake_write_fd);
                backend.join = Some(handle);
                Ok(has_wayland.then(|| {
                    "Wayland session detected: XWayland hotkeys may only work in X11 apps. Bind `fabushi point-and-chat` in your compositor shortcuts for universal coverage.".to_string()
                }))
            }
            Ok(Err(err)) => { unsafe { let _ = close(wake_write_fd); } let _ = handle.join(); Err(err) }
            Err(_) => { unsafe { let _ = close(wake_write_fd); } let _ = handle.join(); Err("Linux X11 hotkey worker exited unexpectedly.".to_string()) }
        }
    }
}

#[cfg(target_os = "linux")]
use linux_backend::{PlatformBackendHandle, platform_register};

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod fallback_backend {
    use super::HotkeySpec;
    use std::sync::Arc;
    use tokio::sync::Notify;

    #[derive(Default)]
    pub(super) struct PlatformBackendHandle;
    impl PlatformBackendHandle { pub(super) fn unregister(&mut self) {} }

    pub(super) fn platform_register(_: &HotkeySpec, _: Arc<Notify>, _: &mut PlatformBackendHandle) -> Result<Option<String>, String> {
        Err("Global hotkeys are not supported on this platform. Trigger Point and Chat via `fabushi point-and-chat`.".to_string())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
use fallback_backend::{PlatformBackendHandle, platform_register};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycode_and_modifier_tables_cover_defaults_and_common_keys() {
        let mac_def = HotkeySpec::default_for_platform("macos");
        assert_eq!(macos_carbon_keycode(&mac_def.key), Some(0x31));
        assert_eq!(macos_carbon_modifiers(&mac_def), 1 << 11);

        let cmd_shift_dot = HotkeySpec::parse("Cmd+Shift+.").expect("parse Cmd+Shift+.");
        assert_eq!(macos_carbon_keycode(&cmd_shift_dot.key), Some(0x2F));
        assert_eq!(macos_carbon_modifiers(&cmd_shift_dot), (1 << 8) | (1 << 9));

        let win_def = HotkeySpec::default_for_platform("windows");
        assert_eq!(windows_vk_code(&win_def.key), Some(0x20));
        assert_eq!(windows_modifiers(&win_def), 0x4000 | 0x0001 | 0x0004);
        assert_eq!(windows_vk_code("A"), Some(0x41));
        assert_eq!(windows_vk_code("F12"), Some(0x7B));

        let linux_def = HotkeySpec::default_for_platform("linux");
        assert_eq!(linux_x11_keysym(&linux_def.key), Some(0x0020));
        assert_eq!(linux_x11_modifiers(&linux_def), (1 << 0) | (1 << 3));
        assert_eq!(linux_x11_keysym("A"), Some(b'a' as u64));
        assert_eq!(linux_x11_keysym("F1"), Some(0xFFBE));
        assert_eq!(linux_x11_keysym("."), Some(0x002E));
    }

    #[test]
    fn manager_rejects_invalid_hotkey_and_preserves_notify_identity() {
        let mgr = GlobalHotkeyManager::new();
        assert!(Arc::ptr_eq(&mgr.trigger_notify(), &mgr.trigger_notify()));

        let invalid = mgr.register_from_spec("Space");
        assert!(!invalid.registered);
        assert!(invalid.error_or_hint.is_some());

        let parsed = mgr.register_from_spec("Alt+Shift+Space");
        assert_eq!(parsed.active_spec, "Alt+Shift+Space");
        assert!(!parsed.registered);
        mgr.unregister();
        assert!(!mgr.status().registered);
    }
}
