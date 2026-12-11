//! Native rich CUA actions: menu-bar traversal (`invoke_menu`), window management
//! (`window_manage`: set_frame/minimize/maximize/restore/close), shell-free app launch/kill
//! (`launch_app`, `kill_app`), and rich clipboard read/write (`clipboard_read`, `clipboard_write`).
//!
//! Strictly clean-room MIT Rust, zero shell invocation (`sh -c` / `cmd /C` forbidden),
//! and honest `Unavailable` degradation on unsupported host surfaces without faking success.

use crate::clipboard::ClipboardSyncEngine;
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;

/// Structured outcome of executing a rich CUA action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichActionOutcome {
    pub route: String,
    pub detail: String,
    pub committed: Option<String>,
    pub hint: Option<String>,
    pub next_call: Option<serde_json::Value>,
}

/// Validates a host file path for `clipboard_write` (must exist, be a regular file, no symlink escape).
fn validate_regular_file_path(raw: &str, max_bytes: u64) -> EngineResult<std::path::PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(
            "file path must not be empty".to_string(),
        ));
    }
    let path = Path::new(trimmed);
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        RemoteEngineError::NotFound(format!("path '{trimmed}' is not accessible: {e}"))
    })?;
    if meta.file_type().is_symlink() {
        return Err(RemoteEngineError::PermissionDenied(format!(
            "refusing symlink path '{trimmed}' for clipboard write"
        )));
    }
    if !meta.is_file() {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "path '{trimmed}' is not a regular file"
        )));
    }
    if meta.len() > max_bytes {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "file '{trimmed}' ({} bytes) exceeds {max_bytes}-byte clipboard limit",
            meta.len()
        )));
    }
    Ok(path.to_path_buf())
}

/// Executes `ClipboardRead { include_text }` backed by [`ClipboardSyncEngine`].
pub fn execute_clipboard_read(
    clipboard: &ClipboardSyncEngine,
    include_text: bool,
) -> EngineResult<RichActionOutcome> {
    let text = clipboard.read_text().ok().flatten();
    let has_text = text.as_ref().is_some_and(|t| !t.is_empty());
    let has_image = clipboard.read_image_png_b64().ok().flatten().is_some();

    let mut mime_types: Vec<&'static str> = Vec::new();
    if has_text {
        mime_types.push("text/plain");
    }
    if has_image {
        mime_types.push("image/png");
    }

    let payload = serde_json::json!({
        "mime_types": mime_types,
        "has_text": has_text,
        "has_image": has_image,
        "text": if include_text { text } else { None },
    });

    Ok(RichActionOutcome {
        route: "clipboard_native".to_string(),
        detail: payload.to_string(),
        committed: Some("committed".to_string()),
        hint: None,
        next_call: None,
    })
}

/// Executes `ClipboardWrite { text, image_path, file_path }` backed by [`ClipboardSyncEngine`].
pub fn execute_clipboard_write(
    clipboard: &ClipboardSyncEngine,
    text: Option<&str>,
    image_path: Option<&str>,
    file_path: Option<&str>,
) -> EngineResult<RichActionOutcome> {
    if let Some(txt) = text {
        clipboard.write_text(txt)?;
        let readback = clipboard.read_text().ok().flatten();
        let committed = match readback.as_deref() {
            Some(v) if v == txt => "committed",
            Some(_) => "not_committed",
            None => "unproven",
        };
        return Ok(RichActionOutcome {
            route: "clipboard_native".to_string(),
            detail: format!("wrote {} chars to host clipboard", txt.chars().count()),
            committed: Some(committed.to_string()),
            hint: None,
            next_call: None,
        });
    }

    if let Some(img_path) = image_path.map(str::trim).filter(|s| !s.is_empty()) {
        let verified = validate_regular_file_path(img_path, 16 * 1024 * 1024)?;
        let raw = std::fs::read(&verified)?;
        let img = image::load_from_memory(&raw).map_err(|e| {
            RemoteEngineError::InvalidArgument(format!("invalid image file '{img_path}': {e}"))
        })?;
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, image::ImageFormat::Png)
            .map_err(|e| RemoteEngineError::Other(format!("PNG encode failed: {e}")))?;
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes.into_inner());
        clipboard.write_image_png_b64(&b64)?;
        return Ok(RichActionOutcome {
            route: "clipboard_native_image".to_string(),
            detail: format!("wrote PNG image from '{}' to host clipboard", verified.display()),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    if let Some(fp) = file_path.map(str::trim).filter(|s| !s.is_empty()) {
        let verified = validate_regular_file_path(fp, 2 * 1024 * 1024)?;
        let content = std::fs::read_to_string(&verified).map_err(|e| {
            RemoteEngineError::InvalidArgument(format!(
                "file '{fp}' is not readable UTF-8 text: {e}"
            ))
        })?;
        clipboard.write_text(&content)?;
        return Ok(RichActionOutcome {
            route: "clipboard_native_file".to_string(),
            detail: format!(
                "wrote {} chars from '{}' to host clipboard",
                content.chars().count(),
                verified.display()
            ),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    Err(RemoteEngineError::InvalidArgument(
        "clipboard_write requires one of 'text', 'image_path', or 'file_path'".to_string(),
    ))
}

/// Launches an application or opens URLs strictly without invoking a shell (`sh -c` / `cmd /C`).
pub fn execute_launch_app(
    target: &str,
    args: &[String],
    urls: &[String],
) -> EngineResult<RichActionOutcome> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(
            "launch_app requires a non-empty 'target' app name, bundle_id, or executable".to_string(),
        ));
    }
    if trimmed.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(RemoteEngineError::InvalidArgument(
            "launch_app target contains forbidden control characters".to_string(),
        ));
    }
    if is_headless_test_env() {
        return Ok(RichActionOutcome {
            route: "headless_launch_app".to_string(),
            detail: format!(
                "headless launch_app target='{trimmed}' args={} urls={}",
                args.len(),
                urls.len()
            ),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("/usr/bin/open");
        if trimmed.contains('.') && !trimmed.contains('/') && !trimmed.ends_with(".app") {
            cmd.arg("-b").arg(trimmed);
        } else {
            cmd.arg("-a").arg(trimmed);
        }
        for url in urls {
            if !url.trim().is_empty() {
                cmd.arg(url.trim());
            }
        }
        if !args.is_empty() {
            cmd.arg("--args");
            for a in args {
                cmd.arg(a);
            }
        }
        let status = cmd.status()?;
        if !status.success() {
            return Err(RemoteEngineError::Other(format!(
                "macOS open failed for '{trimmed}' with status {status}"
            )));
        }
        return Ok(RichActionOutcome {
            route: "macos_open".to_string(),
            detail: format!("launched macOS app '{trimmed}'"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(target_os = "linux")]
    {
        let mut cmd = if !urls.is_empty() && trimmed.eq_ignore_ascii_case("xdg-open") {
            let mut c = Command::new("xdg-open");
            c.arg(&urls[0]);
            c
        } else {
            let mut c = Command::new(trimmed);
            for a in args {
                c.arg(a);
            }
            for url in urls {
                if !url.trim().is_empty() {
                    c.arg(url.trim());
                }
            }
            c
        };
        let child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        return Ok(RichActionOutcome {
            route: "linux_spawn".to_string(),
            detail: format!("launched Linux app '{trimmed}' (pid={})", child.id()),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new(trimmed);
        for a in args {
            cmd.arg(a);
        }
        for url in urls {
            if !url.trim().is_empty() {
                cmd.arg(url.trim());
            }
        }
        let child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        return Ok(RichActionOutcome {
            route: "windows_spawn".to_string(),
            detail: format!("launched Windows app '{trimmed}' (pid={})", child.id()),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (args, urls);
        Err(RemoteEngineError::Unavailable(
            "launch_app is not supported on this host OS".to_string(),
        ))
    }
}

/// Gracefully terminates a target application PID (refusing PID 0, 1, or current Fabushi process).
pub fn execute_kill_app(
    pid: Option<u32>,
    bundle_id: Option<&str>,
) -> EngineResult<RichActionOutcome> {
    let self_pid = std::process::id();
    let target_pid = match pid {
        Some(p) if p <= 1 || p == self_pid => {
            return Err(RemoteEngineError::PermissionDenied(format!(
                "refusing to terminate protected/self PID {p}"
            )));
        }
        Some(p) => p,
        None => {
            if let Some(bid) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
                if is_headless_test_env() {
                    return Ok(RichActionOutcome {
                        route: "headless_kill_app".to_string(),
                        detail: format!("headless kill_app bundle_id='{bid}'"),
                        committed: Some("committed".to_string()),
                        hint: None,
                        next_call: None,
                    });
                }
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "resolve bundle_id '{bid}' via list_apps and supply an explicit pid to kill_app"
                )));
            }
            return Err(RemoteEngineError::InvalidArgument(
                "kill_app requires a non-zero target 'pid'".to_string(),
            ));
        }
    };

    if is_headless_test_env() {
        return Ok(RichActionOutcome {
            route: "headless_kill_app".to_string(),
            detail: format!("headless kill_app pid={target_pid}"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(target_pid as libc::pid_t, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(RemoteEngineError::Other(format!(
                "SIGTERM to pid {target_pid} failed: {err}"
            )));
        }
        return Ok(RichActionOutcome {
            route: "unix_sigterm".to_string(),
            detail: format!("sent SIGTERM to pid {target_pid}"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, false, target_pid) }.map_err(|e| {
            RemoteEngineError::PermissionDenied(format!(
                "OpenProcess(PROCESS_TERMINATE, pid={target_pid}) failed: {e}"
            ))
        })?;
        let res = unsafe { TerminateProcess(handle, 0) };
        let _ = unsafe { CloseHandle(handle) };
        res.map_err(|e| {
            RemoteEngineError::Other(format!("TerminateProcess(pid={target_pid}) failed: {e}"))
        })?;
        return Ok(RichActionOutcome {
            route: "win32_terminate_process".to_string(),
            detail: format!("terminated Windows pid {target_pid}"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(not(any(unix, target_os = "windows")))]
    {
        Err(RemoteEngineError::Unavailable(
            "kill_app is not supported on this host OS".to_string(),
        ))
    }
}

/// Invokes a native application menu bar path (e.g. `["File", "Save"]`).
pub fn execute_invoke_menu(
    pid: u32,
    window_id: Option<u64>,
    path: &[String],
) -> EngineResult<RichActionOutcome> {
    let cleaned: Vec<String> = path
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(
            "invoke_menu requires a non-empty menu path (e.g. ['File', 'Save'])".to_string(),
        ));
    }
    if pid == 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "invoke_menu requires a non-zero target pid".to_string(),
        ));
    }
    if is_headless_test_env() {
        return Ok(RichActionOutcome {
            route: "headless_ax_menu".to_string(),
            detail: format!(
                "invoked menu path [{}] on pid={pid} window_id={:?}",
                cleaned.join(" > "),
                window_id
            ),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(target_os = "macos")]
    {
        macos_menu::invoke_ax_menu_bar(pid, &cleaned)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = window_id;
        Err(RemoteEngineError::Unavailable(format!(
            "native menu-bar traversal for [{}] is not yet available on '{}'; use keyboard shortcut/hotkey or AX element_token",
            cleaned.join(" > "),
            std::env::consts::OS
        )))
    }
}

/// Manages a target window's frame/state (`set_frame`, `minimize`, `maximize`, `restore`, `close`).
pub fn execute_window_manage(
    pid: u32,
    window_id: u64,
    op: &str,
    x: Option<i32>,
    y: Option<i32>,
    width: Option<u32>,
    height: Option<u32>,
) -> EngineResult<RichActionOutcome> {
    let op_low = op.trim().to_ascii_lowercase();
    if !matches!(
        op_low.as_str(),
        "set_frame"
            | "set_bounds"
            | "move"
            | "resize"
            | "minimize"
            | "maximize"
            | "restore"
            | "close"
            | "activate"
            | "focus"
            | "raise"
    ) {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "unsupported window_manage op '{op}': expected activate, focus, raise, set_frame, minimize, maximize, restore, or close"
        )));
    }
    if pid == 0 || window_id == 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "window_manage requires non-zero pid and window_id".to_string(),
        ));
    }
    if is_headless_test_env() {
        return Ok(RichActionOutcome {
            route: "headless_window_manage".to_string(),
            detail: format!(
                "window_manage op='{op_low}' pid={pid} window_id={window_id} rect=({x:?},{y:?},{width:?},{height:?})"
            ),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        });
    }

    #[cfg(target_os = "macos")]
    {
        macos_window_manage::manage_ax_window(pid, window_id, &op_low, x, y, width, height)
    }

    #[cfg(target_os = "windows")]
    {
        windows_window_manage::manage_win32_window(window_id, &op_low, x, y, width, height)
    }

    #[cfg(target_os = "linux")]
    {
        linux_window_manage::manage_linux_window(window_id, &op_low, x, y, width, height)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(RemoteEngineError::Unavailable(
            "window_manage is not supported on this host OS".to_string(),
        ))
    }
}

#[cfg(target_os = "macos")]
mod macos_menu {
    use super::*;
    use core_foundation::base::{CFGetTypeID, CFRelease, CFTypeRef, TCFType};
    use core_foundation::string::{CFString, CFStringRef};
    use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
    use std::ffi::c_void;

    type AXUIElementRef = *const c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
    }

    fn copy_attr(el: AXUIElementRef, name: &str) -> Option<CFTypeRef> {
        let attr = CFString::new(name);
        let mut out: CFTypeRef = std::ptr::null();
        let rc = unsafe { AXUIElementCopyAttributeValue(el, attr.as_concrete_TypeRef(), &mut out) };
        if rc == 0 && !out.is_null() {
            Some(out)
        } else {
            None
        }
    }

    fn read_title(el: AXUIElementRef) -> Option<String> {
        let ptr = copy_attr(el, "AXTitle")?;
        if unsafe { CFGetTypeID(ptr) } != CFString::type_id() {
            unsafe { CFRelease(ptr) };
            return None;
        }
        let s = unsafe { CFString::wrap_under_create_rule(ptr as CFStringRef) }.to_string();
        Some(s)
    }

    fn find_child_by_title(container: AXUIElementRef, wanted: &str) -> Option<AXUIElementRef> {
        let children_ptr = copy_attr(container, "AXChildren")?;
        if unsafe { CFGetTypeID(children_ptr) }
            != unsafe { core_foundation_sys::array::CFArrayGetTypeID() }
        {
            unsafe { CFRelease(children_ptr) };
            return None;
        }
        let arr = children_ptr as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        let mut matched: Option<AXUIElementRef> = None;
        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(arr, i) } as AXUIElementRef;
            if item.is_null() {
                continue;
            }
            if let Some(title) = read_title(item) {
                if title.trim().eq_ignore_ascii_case(wanted) {
                    unsafe { core_foundation_sys::base::CFRetain(item) };
                    matched = Some(item);
                    break;
                }
            }
        }
        unsafe { CFRelease(children_ptr) };
        matched
    }

    pub fn invoke_ax_menu_bar(pid: u32, path: &[String]) -> EngineResult<RichActionOutcome> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(RemoteEngineError::PermissionDenied(
                "macOS Accessibility permission is required for invoke_menu".to_string(),
            ));
        }
        let app = unsafe { AXUIElementCreateApplication(pid as i32) };
        if app.is_null() {
            return Err(RemoteEngineError::NotFound(format!(
                "unable to attach AXUIElement for pid {pid}"
            )));
        }
        let Some(menu_bar) = copy_attr(app, "AXMenuBar") else {
            unsafe { CFRelease(app) };
            return Err(RemoteEngineError::Unavailable(format!(
                "application pid {pid} exposes no AXMenuBar"
            )));
        };

        let mut current: AXUIElementRef = menu_bar;
        for (idx, segment) in path.iter().enumerate() {
            let Some(item) = find_child_by_title(current, segment) else {
                unsafe {
                    CFRelease(current);
                    CFRelease(app);
                }
                return Err(RemoteEngineError::NotFound(format!(
                    "menu item '{segment}' not found at step {idx} of [{}]",
                    path.join(" > ")
                )));
            };
            unsafe { CFRelease(current) };
            if idx + 1 == path.len() {
                let press = CFString::new("AXPress");
                let rc = unsafe { AXUIElementPerformAction(item, press.as_concrete_TypeRef()) };
                unsafe {
                    CFRelease(item);
                    CFRelease(app);
                }
                if rc != 0 {
                    return Err(RemoteEngineError::Other(format!(
                        "AXPress on menu item '{}' failed with AXError {rc}",
                        path.join(" > ")
                    )));
                }
                return Ok(RichActionOutcome {
                    route: "macos_ax_menu_bar".to_string(),
                    detail: format!("invoked macOS menu [{}] on pid={pid}", path.join(" > ")),
                    committed: Some("committed".to_string()),
                    hint: None,
                    next_call: None,
                });
            }
            // Descend into AXMenu child of the matched AXMenuBarItem / AXMenuItem.
            let children_ptr = copy_attr(item, "AXChildren");
            unsafe { CFRelease(item) };
            let Some(cptr) = children_ptr else {
                unsafe { CFRelease(app) };
                return Err(RemoteEngineError::NotFound(format!(
                    "menu item '{segment}' has no submenu"
                )));
            };
            if unsafe { CFGetTypeID(cptr) }
                != unsafe { core_foundation_sys::array::CFArrayGetTypeID() }
            {
                unsafe {
                    CFRelease(cptr);
                    CFRelease(app);
                }
                return Err(RemoteEngineError::NotFound(format!(
                    "submenu attribute under '{segment}' is not a CFArray"
                )));
            }
            let arr = cptr as CFArrayRef;
            let submenu = if unsafe { CFArrayGetCount(arr) } > 0 {
                let first = unsafe { CFArrayGetValueAtIndex(arr, 0) } as AXUIElementRef;
                if !first.is_null() {
                    unsafe { core_foundation_sys::base::CFRetain(first) };
                    Some(first)
                } else {
                    None
                }
            } else {
                None
            };
            unsafe { CFRelease(cptr) };
            let Some(next_menu) = submenu else {
                unsafe { CFRelease(app) };
                return Err(RemoteEngineError::NotFound(format!(
                    "submenu under '{segment}' is empty"
                )));
            };
            current = next_menu;
        }
        unsafe {
            CFRelease(current);
            CFRelease(app);
        }
        Err(RemoteEngineError::InvalidArgument(
            "invoke_menu path exhausted without leaf item".to_string(),
        ))
    }
}

#[cfg(target_os = "macos")]
mod macos_window_manage {
    use super::*;
    use core_foundation::base::{CFGetTypeID, CFRelease, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::string::{CFString, CFStringRef};
    use core_foundation_sys::array::{
        CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
    };
    use core_graphics::geometry::{CGPoint, CGSize};
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type AXUIElementRef = *const c_void;
    type AxGetWindowFn = unsafe extern "C" fn(*const c_void, *mut u32) -> i32;
    const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementSetAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
        fn AXValueCreate(value_type: i32, value_ptr: *const c_void) -> CFTypeRef;
    }

    fn ax_get_window_fn() -> Option<AxGetWindowFn> {
        static SYM: OnceLock<Option<AxGetWindowFn>> = OnceLock::new();
        *SYM.get_or_init(|| {
            let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"_AXUIElementGetWindow".as_ptr()) };
            if ptr.is_null() {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy::<*mut c_void, AxGetWindowFn>(&ptr) })
            }
        })
    }

    fn resolve_exact_ax_window(
        pid: u32,
        target_window_id: u64,
    ) -> EngineResult<(AXUIElementRef, AXUIElementRef)> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(RemoteEngineError::PermissionDenied(
                "macOS Accessibility permission is required for window_manage".to_string(),
            ));
        }
        let app = unsafe { AXUIElementCreateApplication(pid as i32) };
        if app.is_null() {
            return Err(RemoteEngineError::NotFound(format!(
                "unable to attach AXUIElement for pid {pid}"
            )));
        }
        let attr = CFString::new("AXWindows");
        let mut out: CFTypeRef = std::ptr::null();
        let rc = unsafe { AXUIElementCopyAttributeValue(app, attr.as_concrete_TypeRef(), &mut out) };
        if rc != 0 || out.is_null() {
            unsafe { CFRelease(app) };
            return Err(RemoteEngineError::NotFound(format!(
                "no AXWindows found for pid {pid} (AXError {rc})"
            )));
        }
        if unsafe { CFGetTypeID(out) } != unsafe { CFArrayGetTypeID() } {
            unsafe {
                CFRelease(out);
                CFRelease(app);
            }
            return Err(RemoteEngineError::Other(format!(
                "AXWindows for pid {pid} was not a CFArray"
            )));
        }
        let arr = out as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) };
        if count <= 0 {
            unsafe {
                CFRelease(out);
                CFRelease(app);
            }
            return Err(RemoteEngineError::NotFound(format!(
                "pid {pid} currently has 0 accessible windows"
            )));
        }

        let target_cg_wid = u32::try_from(target_window_id).ok().filter(|&v| v != 0);
        let get_wid_fn = ax_get_window_fn();
        let mut matched: Option<AXUIElementRef> = None;
        let mut saw_any_cg_wid = false;

        if let (Some(wanted_wid), Some(get_wid)) = (target_cg_wid, get_wid_fn) {
            for i in 0..count {
                let candidate = unsafe { CFArrayGetValueAtIndex(arr, i) } as AXUIElementRef;
                if candidate.is_null() {
                    continue;
                }
                let mut cg_wid: u32 = 0;
                if unsafe { get_wid(candidate, &mut cg_wid) } == 0 && cg_wid != 0 {
                    saw_any_cg_wid = true;
                    if cg_wid == wanted_wid {
                        unsafe { core_foundation_sys::base::CFRetain(candidate) };
                        matched = Some(candidate);
                        break;
                    }
                }
            }
        }

        if matched.is_none() {
            // Never silently mutate a sibling window when a specific CGWindowID was requested
            // and other windows of this PID resolved valid CGWindowIDs!
            if target_cg_wid.is_some() && (saw_any_cg_wid || count > 1) {
                unsafe {
                    CFRelease(out);
                    CFRelease(app);
                }
                return Err(RemoteEngineError::NotFound(format!(
                    "window_id {target_window_id} not found among {count} AXWindows of pid {pid}; refusing to mutate a different window"
                )));
            }
            let first = unsafe { CFArrayGetValueAtIndex(arr, 0) } as AXUIElementRef;
            if !first.is_null() {
                unsafe { core_foundation_sys::base::CFRetain(first) };
                matched = Some(first);
            }
        }

        unsafe { CFRelease(out) };
        match matched {
            Some(win) => Ok((app, win)),
            None => {
                unsafe { CFRelease(app) };
                Err(RemoteEngineError::NotFound(format!(
                    "no valid AXWindow handle found for pid {pid} window_id={target_window_id}"
                )))
            }
        }
    }

    pub fn manage_ax_window(
        pid: u32,
        window_id: u64,
        op: &str,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> EngineResult<RichActionOutcome> {
        let (app, win) = resolve_exact_ax_window(pid, window_id)?;
        let res = (|| -> EngineResult<()> {
            match op {
                "set_frame" | "set_bounds" | "move" | "resize" => {
                    if (x.is_none() || y.is_none()) && (width.is_none() || height.is_none()) {
                        return Err(RemoteEngineError::InvalidArgument(format!(
                            "window_manage '{op}' requires (x, y) and/or (width, height)"
                        )));
                    }
                    if let (Some(px), Some(py)) = (x, y) {
                        let pt = CGPoint::new(f64::from(px), f64::from(py));
                        let val = unsafe {
                            AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&pt as *const CGPoint).cast())
                        };
                        if val.is_null() {
                            return Err(RemoteEngineError::Other(
                                "AXValueCreate(CGPoint) returned null".to_string(),
                            ));
                        }
                        let attr = CFString::new("AXPosition");
                        let rc = unsafe {
                            AXUIElementSetAttributeValue(win, attr.as_concrete_TypeRef(), val)
                        };
                        unsafe { CFRelease(val) };
                        if rc != 0 {
                            return Err(RemoteEngineError::Other(format!(
                                "AXPosition update failed with AXError {rc}"
                            )));
                        }
                    }
                    if let (Some(w), Some(h)) = (width, height) {
                        let sz = CGSize::new(f64::from(w.max(64)), f64::from(h.max(64)));
                        let val = unsafe {
                            AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&sz as *const CGSize).cast())
                        };
                        if val.is_null() {
                            return Err(RemoteEngineError::Other(
                                "AXValueCreate(CGSize) returned null".to_string(),
                            ));
                        }
                        let attr = CFString::new("AXSize");
                        let rc = unsafe {
                            AXUIElementSetAttributeValue(win, attr.as_concrete_TypeRef(), val)
                        };
                        unsafe { CFRelease(val) };
                        if rc != 0 {
                            return Err(RemoteEngineError::Other(format!(
                                "AXSize update failed with AXError {rc}"
                            )));
                        }
                    }
                    Ok(())
                }
                "minimize" => {
                    let attr = CFString::new("AXMinimized");
                    let val = CFBoolean::true_value();
                    let rc = unsafe {
                        AXUIElementSetAttributeValue(
                            win,
                            attr.as_concrete_TypeRef(),
                            val.as_CFTypeRef(),
                        )
                    };
                    if rc != 0 {
                        return Err(RemoteEngineError::Other(format!(
                            "AXMinimized=true failed with AXError {rc}"
                        )));
                    }
                    Ok(())
                }
                "restore" => {
                    let attr = CFString::new("AXMinimized");
                    let val = CFBoolean::false_value();
                    let rc_min = unsafe {
                        AXUIElementSetAttributeValue(
                            win,
                            attr.as_concrete_TypeRef(),
                            val.as_CFTypeRef(),
                        )
                    };
                    let raise = CFString::new("AXRaise");
                    let rc_raise =
                        unsafe { AXUIElementPerformAction(win, raise.as_concrete_TypeRef()) };
                    if rc_min != 0 && rc_raise != 0 {
                        return Err(RemoteEngineError::Other(format!(
                            "restore failed: AXMinimized=false ({rc_min}), AXRaise ({rc_raise})"
                        )));
                    }
                    Ok(())
                }
                "activate" | "focus" | "raise" => {
                    // Unminimize if needed, promote this exact window to AXMain + AXRaise,
                    // then transfer macOS frontmost activation (with macOS 14+ cooperative yield).
                    let min_attr = CFString::new("AXMinimized");
                    let false_val = CFBoolean::false_value();
                    let _ = unsafe {
                        AXUIElementSetAttributeValue(
                            win,
                            min_attr.as_concrete_TypeRef(),
                            false_val.as_CFTypeRef(),
                        )
                    };
                    let main_attr = CFString::new("AXMain");
                    let true_val = CFBoolean::true_value();
                    let _ = unsafe {
                        AXUIElementSetAttributeValue(
                            win,
                            main_attr.as_concrete_TypeRef(),
                            true_val.as_CFTypeRef(),
                        )
                    };
                    let raise = CFString::new("AXRaise");
                    let _ = unsafe { AXUIElementPerformAction(win, raise.as_concrete_TypeRef()) };
                    let key_res = crate::input::macos_bg::make_exact_window_key(pid, Some(window_id));
                    let front_attr = CFString::new("AXFrontmost");
                    let front_rc = unsafe {
                        AXUIElementSetAttributeValue(
                            app,
                            front_attr.as_concrete_TypeRef(),
                            true_val.as_CFTypeRef(),
                        )
                    };
                    if key_res.is_err() && front_rc != 0 {
                        key_res?;
                    }
                    Ok(())
                }
                "maximize" => {
                    let attr = CFString::new("AXZoomButton");
                    let mut btn: CFTypeRef = std::ptr::null();
                    let rc = unsafe {
                        AXUIElementCopyAttributeValue(win, attr.as_concrete_TypeRef(), &mut btn)
                    };
                    if rc != 0 || btn.is_null() {
                        return Err(RemoteEngineError::Unavailable(format!(
                            "window exposes no AXZoomButton (AXError {rc})"
                        )));
                    }
                    let press = CFString::new("AXPress");
                    let press_rc =
                        unsafe { AXUIElementPerformAction(btn, press.as_concrete_TypeRef()) };
                    unsafe { CFRelease(btn) };
                    if press_rc != 0 {
                        return Err(RemoteEngineError::Other(format!(
                            "AXZoomButton AXPress failed with AXError {press_rc}"
                        )));
                    }
                    Ok(())
                }
                "close" => {
                    let attr = CFString::new("AXCloseButton");
                    let mut btn: CFTypeRef = std::ptr::null();
                    let rc = unsafe {
                        AXUIElementCopyAttributeValue(win, attr.as_concrete_TypeRef(), &mut btn)
                    };
                    if rc != 0 || btn.is_null() {
                        return Err(RemoteEngineError::Unavailable(format!(
                            "window exposes no AXCloseButton (AXError {rc})"
                        )));
                    }
                    let press = CFString::new("AXPress");
                    let press_rc =
                        unsafe { AXUIElementPerformAction(btn, press.as_concrete_TypeRef()) };
                    unsafe { CFRelease(btn) };
                    if press_rc != 0 {
                        return Err(RemoteEngineError::Other(format!(
                            "AXCloseButton AXPress failed with AXError {press_rc}"
                        )));
                    }
                    Ok(())
                }
                _ => Err(RemoteEngineError::InvalidArgument(format!(
                    "unsupported window_manage op '{op}'"
                ))),
            }
        })();
        unsafe {
            CFRelease(win);
            CFRelease(app);
        }
        res?;
        Ok(RichActionOutcome {
            route: "macos_ax_window_manage".to_string(),
            detail: format!("executed macOS window_manage '{op}' on pid={pid} window_id={window_id}"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        })
    }
}

#[cfg(target_os = "windows")]
mod windows_window_manage {
    use super::*;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, ShowWindow, WM_CLOSE,
    };

    pub fn manage_win32_window(
        window_id: u64,
        op: &str,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> EngineResult<RichActionOutcome> {
        let hwnd = HWND(window_id as usize as *mut std::ffi::c_void);
        match op {
            "set_frame" | "set_bounds" | "move" | "resize" => {
                let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
                if x.is_none() || y.is_none() {
                    flags |= SWP_NOMOVE;
                }
                if width.is_none() || height.is_none() {
                    flags |= SWP_NOSIZE;
                }
                unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        x.unwrap_or(0),
                        y.unwrap_or(0),
                        width.unwrap_or(0) as i32,
                        height.unwrap_or(0) as i32,
                        flags,
                    )
                }
                .map_err(|e| RemoteEngineError::Other(format!("SetWindowPos failed: {e}")))?;
            }
            "minimize" => {
                let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
            }
            "maximize" => {
                let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            }
            "restore" => {
                let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
            }
            "activate" | "focus" | "raise" => {
                let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
                crate::input::windows_bg::force_foreground_window(window_id)?;
            }
            "close" => {
                unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }
                    .map_err(|e| RemoteEngineError::Other(format!("PostMessageW(WM_CLOSE) failed: {e}")))?;
            }
            _ => {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "unsupported window_manage op '{op}'"
                )));
            }
        }
        Ok(RichActionOutcome {
            route: "win32_window_manage".to_string(),
            detail: format!("executed Windows window_manage '{op}' on hwnd=0x{window_id:x}"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        })
    }
}

#[cfg(target_os = "linux")]
mod linux_window_manage {
    use super::*;
    use crate::ax_platform::find_binary_on_path;

    pub fn manage_linux_window(
        window_id: u64,
        op: &str,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> EngineResult<RichActionOutcome> {
        let Some(wmctrl) = find_binary_on_path("wmctrl") else {
            return Err(RemoteEngineError::Unavailable(
                "Linux window_manage requires `wmctrl` on PATH (X11/XWayland)".to_string(),
            ));
        };
        let wid_hex = format!("0x{window_id:x}");
        let mut cmd = Command::new(wmctrl);
        match op {
            "set_frame" | "set_bounds" | "move" | "resize" => {
                let gx = x.map(|v| v.to_string()).unwrap_or_else(|| "-1".to_string());
                let gy = y.map(|v| v.to_string()).unwrap_or_else(|| "-1".to_string());
                let gw = width.map(|v| v.to_string()).unwrap_or_else(|| "-1".to_string());
                let gh = height.map(|v| v.to_string()).unwrap_or_else(|| "-1".to_string());
                cmd.args(["-i", "-r", &wid_hex, "-e", &format!("0,{gx},{gy},{gw},{gh}")]);
            }
            "minimize" => {
                cmd.args(["-i", "-r", &wid_hex, "-b", "add,hidden"]);
            }
            "maximize" => {
                cmd.args(["-i", "-r", &wid_hex, "-b", "add,maximized_vert,maximized_horz"]);
            }
            "restore" => {
                cmd.args([
                    "-i",
                    "-r",
                    &wid_hex,
                    "-b",
                    "remove,hidden,maximized_vert,maximized_horz",
                ]);
            }
            "activate" | "focus" | "raise" => {
                cmd.args(["-i", "-a", &wid_hex]);
            }
            "close" => {
                cmd.args(["-i", "-c", &wid_hex]);
            }
            _ => {
                return Err(RemoteEngineError::InvalidArgument(format!(
                    "unsupported window_manage op '{op}'"
                )));
            }
        }
        let status = cmd.status()?;
        if !status.success() {
            return Err(RemoteEngineError::Other(format!(
                "wmctrl failed for op '{op}' on {wid_hex} with {status}"
            )));
        }
        Ok(RichActionOutcome {
            route: "linux_wmctrl_window_manage".to_string(),
            detail: format!("executed Linux window_manage '{op}' on window {wid_hex}"),
            committed: Some("committed".to_string()),
            hint: None,
            next_call: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_read_and_write_roundtrip_and_refuse_protected_pids() {
        let clip = ClipboardSyncEngine::headless("test");
        let w = execute_clipboard_write(&clip, Some("hello 你好"), None, None)
            .expect("clipboard write");
        assert_eq!(w.committed.as_deref(), Some("committed"));
        let r = execute_clipboard_read(&clip, true).expect("clipboard read");
        assert!(r.detail.contains("hello 你好"));
        assert!(r.detail.contains("text/plain"));

        assert!(execute_kill_app(Some(1), None).is_err());
        assert!(execute_kill_app(Some(std::process::id()), None).is_err());
        assert!(execute_invoke_menu(100, Some(1), &[]).is_err());
        assert!(execute_invoke_menu(100, Some(1), &["File".into(), "Save".into()]).is_ok());

        for op in ["activate", "focus", "raise", "restore"] {
            let wm = execute_window_manage(100, 77, op, None, None, None, None)
                .unwrap_or_else(|e| panic!("window_manage '{op}' should succeed: {e}"));
            assert_eq!(wm.committed.as_deref(), Some("committed"));
        }
    }
}
