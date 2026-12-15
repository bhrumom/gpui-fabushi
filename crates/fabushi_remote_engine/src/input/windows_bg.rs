#![cfg(target_os = "windows")]

//! Windows native background window input delivery (CUA 2.0 parity).
//!
//! Features:
//! - UIPI mandatory integrity-level preflight (`OpenProcessToken` + `TokenIntegrityLevel`)
//!   returning `background_uipi_blocked` before `PostMessageW` can silently drop input.
//! - Empirical framework drop matrix (`would_be_silently_dropped`) for Chromium/Electron,
//!   WebView2/Tauri, WPF, Tk, GTK3/4, LibreOffice VCL (`SAL*`), and WinUI3.
//! - Unoccluded `CreateSyntheticPointerDevice(PT_PEN)` click route for Chromium/WPF/GTK
//!   with virtual-desktop origin subtraction and `WindowFromPoint` occlusion verification.
//! - Deepest-child `PostMessageW` routing (`ChildWindowFromPointEx` + `CS_DBLCLKS` +
//!   `EnumChildWindows`/`GetGUIThreadInfo` focused-child discovery + `WM_NULL` pump barrier)
//!   guarded by `NoActivateGuard` (gated on `IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop`).
//! - Reliable foreground activation/restore (`AttachThreadInput` + `VK_NONAME 0xFC`) and
//!   cursor save/restore under Per-Monitor V2 DPI awareness.

use crate::error::{EngineResult, RemoteEngineError};
use crate::input::{
    BackgroundInputOutcome, BackgroundRefusal, HumanTakeoverInputKind, WindowBackgroundRequest,
    WindowHumanFastInputRequest,
};
use std::ffi::c_void;
use std::thread::sleep;
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, FALSE, HANDLE, HWND, LPARAM, POINT, RECT, TRUE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, POINTER_FEEDBACK_DEFAULT,
    POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, VIRTUAL_KEY, VK_BACK,
    VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT,
    VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
    VK_UP, keybd_event,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE,
    POINTER_FLAG_UP, POINTER_INFO, POINTER_PEN_INFO,
};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx,
    EnumChildWindows, GA_ROOT, GCL_STYLE, GUITHREADINFO, GWL_EXSTYLE, GetAncestor,
    GetClassLongPtrW, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
    GetParent, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsChild, IsIconic, IsWindow, PT_PEN, PostMessageW, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, SetCursorPos, SetForegroundWindow,
    SetWindowLongPtrW, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WS_EX_NOACTIVATE, WindowFromPoint,
};
use windows::core::{BOOL, PWSTR};

const MK_LBUTTON: u32 = 0x0001;
const MK_RBUTTON: u32 = 0x0002;
const MK_MBUTTON: u32 = 0x0010;
const PEN_FLAG_BARREL: u32 = 0x0000_0001;
const KEY_HOLD_MS: u64 = 4;
const POST_CHUNK_UNITS: usize = 32;
const WHEEL_DELTA: i32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventKind {
    MouseClick,
    MouseMove,
    MouseScroll,
    Keystroke,
    KeyCombo,
    TextInput,
}

impl EventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::MouseClick => "mouse_click",
            Self::MouseMove => "mouse_move",
            Self::MouseScroll => "mouse_scroll",
            Self::Keystroke => "keystroke",
            Self::KeyCombo => "key_combo",
            Self::TextInput => "text_input",
        }
    }
}

struct ThreadDpiV2Guard {
    previous: DPI_AWARENESS_CONTEXT,
}

impl ThreadDpiV2Guard {
    fn enter() -> Self {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        Self { previous }
    }
}

impl Drop for ThreadDpiV2Guard {
    fn drop(&mut self) {
        if !self.previous.0.is_null() {
            unsafe {
                let _ = SetThreadDpiAwarenessContext(self.previous);
            }
        }
    }
}

/// RAII guard adding `WS_EX_NOACTIVATE` to a target window's root HWND only when it lives
/// on the currently active Windows Task View virtual desktop (prevents shell desktop corruption).
pub(crate) struct NoActivateGuard {
    root_addr: isize,
    applied: bool,
}

impl NoActivateGuard {
    pub(crate) fn arm(hwnd: HWND) -> Self {
        let root = root_hwnd(hwnd);
        let prev = unsafe { GetWindowLongPtrW(root, GWL_EXSTYLE) };
        let want = WS_EX_NOACTIVATE.0 as isize;
        let applied = (prev & want) == 0 && on_current_task_view_desktop(root) && {
            unsafe {
                let _ = SetWindowLongPtrW(root, GWL_EXSTYLE, prev | want);
                (GetWindowLongPtrW(root, GWL_EXSTYLE) & want) != 0
            }
        };
        Self {
            root_addr: root.0 as isize,
            applied,
        }
    }
}

impl Drop for NoActivateGuard {
    fn drop(&mut self) {
        if self.applied {
            let root = HWND(self.root_addr as *mut c_void);
            unsafe {
                let current = GetWindowLongPtrW(root, GWL_EXSTYLE);
                let mask = WS_EX_NOACTIVATE.0 as isize;
                let _ = SetWindowLongPtrW(root, GWL_EXSTYLE, current & !mask);
            }
        }
    }
}

fn on_current_task_view_desktop(root: HWND) -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(manager): windows::core::Result<IVirtualDesktopManager> =
            CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL)
        else {
            return true;
        };
        manager
            .IsWindowOnCurrentVirtualDesktop(root)
            .map_or(true, |on| on.as_bool())
    }
}

/// Returns `true` on Windows hosts (native `PostMessageW` + synthetic pen + UIA COM active).
pub fn supports_background_window_input() -> bool {
    true
}

/// Returns the current foreground top-level HWND as a `u64`, if any.
pub fn current_foreground_window() -> Option<u64> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd.0 as usize as u64)
    }
}

/// Brings `window_id` to the foreground using `AttachThreadInput` and a `VK_NONAME (0xFC)`
/// foreground-lock bypass fallback so focus restoration works reliably without UIAccess.
pub fn force_foreground_window(window_id: u64) -> EngineResult<()> {
    if window_id == 0 {
        return Err(RemoteEngineError::InvalidArgument(
            "window_id 0 is not a valid HWND".to_string(),
        ));
    }
    let target = HWND(window_id as usize as *mut c_void);
    if unsafe { !IsWindow(Some(target)).as_bool() } {
        return Err(RemoteEngineError::NotFound(format!(
            "[window_not_found] window 0x{window_id:x} no longer exists"
        )));
    }
    if force_foreground_assisted(target) {
        Ok(())
    } else {
        Err(RemoteEngineError::Unavailable(format!(
            "Windows foreground lock refused SetForegroundWindow for 0x{window_id:x}"
        )))
    }
}

/// Reads the live mouse cursor position in physical screen pixels (Per-Monitor V2).
pub fn current_cursor_position() -> Option<(i32, i32)> {
    let _dpi = ThreadDpiV2Guard::enter();
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

/// Restores the mouse cursor position in physical screen pixels (Per-Monitor V2).
pub fn restore_cursor_position(x: i32, y: i32) -> EngineResult<()> {
    let _dpi = ThreadDpiV2Guard::enter();
    unsafe { SetCursorPos(x, y) }
        .map_err(|e| RemoteEngineError::Unavailable(format!("SetCursorPos({x}, {y}) failed: {e}")))
}

/// Executes a targeted window action in the background without stealing foreground focus.
pub fn execute_window_background(
    req: &WindowBackgroundRequest,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let _dpi = ThreadDpiV2Guard::enter();
    if req.window_id == 0 {
        return Err(BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: "window_id 0 is not a valid HWND".to_string(),
            recommended_escalation: None,
        });
    }
    let hwnd = HWND(req.window_id as usize as *mut c_void);
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: format!("window 0x{:x} no longer exists", req.window_id),
            recommended_escalation: None,
        });
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return Err(BackgroundRefusal {
            code: "minimized_or_hidden_window".to_string(),
            reason: format!(
                "window 0x{:x} is minimized; raw background input requires a non-iconic window (semantic UIA actions still work)",
                req.window_id
            ),
            recommended_escalation: Some("foreground".to_string()),
        });
    }

    // Verify owning PID when provided (skip mismatch on UWP ApplicationFrameHost wrappers).
    if req.pid != 0 {
        let mut owner_pid = 0u32;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) };
        if owner_pid != 0 && owner_pid != req.pid && !is_xaml_host_hwnd(hwnd) {
            return Err(BackgroundRefusal {
                code: "owner_pid_mismatch".to_string(),
                reason: format!(
                    "window 0x{:x} belongs to pid {owner_pid}, not requested pid {}",
                    req.window_id, req.pid
                ),
                recommended_escalation: None,
            });
        }
    }

    // UIPI mandatory integrity-level preflight (blocks silent PostMessage drops to High-IL windows).
    if let Some(uipi_reason) = post_message_blocked_by_uipi(hwnd) {
        return Err(BackgroundRefusal {
            code: "background_uipi_blocked".to_string(),
            reason: uipi_reason,
            recommended_escalation: None,
        });
    }

    let action = req.action.trim().to_ascii_lowercase();
    let has_key = req.key.as_deref().is_some_and(|k| !k.trim().is_empty());
    let kind = classify_event_kind(&action, &req.modifiers, has_key)?;

    // Check empirical framework silent-drop matrix.
    if would_be_silently_dropped(hwnd, kind) {
        // For Chromium / WPF / GTK mouse clicks (not WinUI3), try unoccluded synthetic pen click!
        if kind == EventKind::MouseClick && !is_winui3_target_window(hwnd) {
            let (button, count) = parse_click_button_and_count(&action);
            if matches!(button, "left" | "right") {
                if let Some((sx, sy)) = resolve_screen_point(hwnd, req.window_bounds, req.x, req.y)
                {
                    if !target_visible_at_point(hwnd, sx, sy) {
                        return Err(BackgroundRefusal {
                            code: "background_occluded".to_string(),
                            reason: format!(
                                "target window 0x{:x} (class '{}') is occluded at ({sx}, {sy}); \
                                 background coordinate injection cannot reach it without raising",
                                req.window_id,
                                read_class_name(hwnd)
                            ),
                            recommended_escalation: Some("foreground".to_string()),
                        });
                    }
                    let barrel = button == "right";
                    return inject_pen_click(hwnd, sx, sy, count, barrel, button);
                }
            }
        }
        return Err(BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!(
                "window 0x{:x} (class '{}') silently drops background {} messages; \
                 prefer semantic UIA element_token or retry with delivery='foreground'",
                req.window_id,
                read_class_name(hwnd),
                kind.as_str()
            ),
            recommended_escalation: Some("foreground".to_string()),
        });
    }

    // Standard Win32 background delivery via PostMessageW to deepest child / focused descendant.
    match kind {
        EventKind::MouseClick => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, req.x, req.y).ok_or_else(
                || BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("action '{action}' requires valid (x, y) window coordinates"),
                    recommended_escalation: None,
                },
            )?;
            let (button, count) = parse_click_button_and_count(&action);
            post_click_screen(hwnd, sx, sy, count, button)
        }
        EventKind::MouseMove => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, req.x, req.y).ok_or_else(
                || BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("action '{action}' requires valid (x, y) window coordinates"),
                    recommended_escalation: None,
                },
            )?;
            if action == "drag" {
                let (ex, ey) =
                    resolve_screen_point(hwnd, req.window_bounds, req.end_x, req.end_y).ok_or_else(
                        || BackgroundRefusal {
                            code: "background_unavailable".to_string(),
                            reason: "drag action requires (end_x, end_y) window coordinates"
                                .to_string(),
                            recommended_escalation: None,
                        },
                    )?;
                post_drag_screen(hwnd, sx, sy, ex, ey)
            } else {
                post_move_screen(hwnd, sx, sy)
            }
        }
        EventKind::MouseScroll => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, req.x, req.y)
                .or_else(|| window_center_screen(hwnd))
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "unable to resolve screen anchor point for scroll".to_string(),
                    recommended_escalation: None,
                })?;
            let dx = req.scroll_x.unwrap_or(0);
            let dy = if req.scroll_x.is_none() && req.scroll_y.is_none() {
                req.text
                    .as_deref()
                    .and_then(|t| t.trim().parse::<i32>().ok())
                    .unwrap_or(-3)
            } else {
                req.scroll_y.unwrap_or(0)
            };
            post_scroll_screen(hwnd, sx, sy, dx, dy)
        }
        EventKind::TextInput => {
            let text = req.text.as_deref().unwrap_or("");
            if crate::input_pacing::needs_clipboard_paste(text)
                && (is_chromium_target_window(hwnd) || has_chromium_descendant(hwnd))
            {
                return Err(BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "non-ASCII/CJK/multi-line text on Chromium/Electron requires foreground clipboard-guarded paste (FocusGuard auto-restores prior window)".to_string(),
                    recommended_escalation: Some("foreground".to_string()),
                });
            }
            post_type_text(hwnd, text)
        }
        EventKind::Keystroke | EventKind::KeyCombo => {
            let key = req
                .key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("action '{action}' requires a non-empty 'key'"),
                    recommended_escalation: None,
                })?;
            post_key(hwnd, key, &req.modifiers)
        }
    }
}

fn classify_event_kind(
    action: &str,
    modifiers: &[String],
    has_key: bool,
) -> Result<EventKind, BackgroundRefusal> {
    match action {
        "click" | "left_click" | "right_click" | "middle_click" | "double_click"
        | "triple_click" | "mouse_down" | "mouse_up" => Ok(EventKind::MouseClick),
        "press" if !has_key => Ok(EventKind::MouseClick),
        "move" | "hover" | "mouse_move" | "move_cursor" | "drag" => Ok(EventKind::MouseMove),
        "scroll" | "wheel" | "scroll_wheel" => Ok(EventKind::MouseScroll),
        "type" | "type_text" | "type_string" | "text" | "insert_text" => Ok(EventKind::TextInput),
        "hotkey" => Ok(EventKind::KeyCombo),
        "key" | "press_key" | "key_press" | "key_down" | "key_up" | "press" => {
            if modifiers.is_empty() {
                Ok(EventKind::Keystroke)
            } else {
                Ok(EventKind::KeyCombo)
            }
        }
        other => Err(BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("unsupported Windows background window action '{other}'"),
            recommended_escalation: Some("foreground".to_string()),
        }),
    }
}

fn parse_click_button_and_count(action: &str) -> (&'static str, usize) {
    match action {
        "right_click" => ("right", 1),
        "middle_click" => ("middle", 1),
        "double_click" => ("left", 2),
        "triple_click" => ("left", 3),
        _ => ("left", 1),
    }
}

fn root_hwnd(hwnd: HWND) -> HWND {
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.0.is_null() { hwnd } else { root }
}

fn read_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return "<unknown>".to_string();
    }
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        "<unknown>".to_string()
    } else {
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

pub(crate) fn is_chromium_target_window(hwnd: HWND) -> bool {
    let cls = read_class_name(hwnd);
    cls.starts_with("Chrome_WidgetWin_") || cls.starts_with("CefBrowser")
}

fn has_chromium_descendant(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe extern "system" fn scan_cb(child: HWND, lparam: LPARAM) -> BOOL {
        let found = unsafe { &mut *(lparam.0 as *mut bool) };
        let cls = read_class_name(child);
        if cls.starts_with("Chrome_WidgetWin_") || cls.starts_with("CefBrowser") {
            *found = true;
            return FALSE;
        }
        TRUE
    }
    let mut found = false;
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(scan_cb),
            LPARAM(&mut found as *mut bool as isize),
        );
    }
    found
}

fn is_wpf_target_window(hwnd: HWND) -> bool {
    read_class_name(hwnd).starts_with("HwndWrapper")
}

fn is_tk_target_window(hwnd: HWND) -> bool {
    let cls = read_class_name(hwnd);
    cls == "TkTopLevel" || cls.starts_with("TkTopLevel.")
}

fn is_gtk_target_window(hwnd: HWND) -> bool {
    let cls = read_class_name(hwnd);
    cls.starts_with("gdkWindow") || cls.starts_with("gdkSurface")
}

fn is_vcl_target_window(hwnd: HWND) -> bool {
    read_class_name(hwnd).starts_with("SAL")
}

fn is_winui3_target_window(hwnd: HWND) -> bool {
    read_class_name(hwnd) == "WinUIDesktopWin32WindowClass"
}

pub(crate) fn is_xaml_host_hwnd(hwnd: HWND) -> bool {
    let cls = read_class_name(hwnd);
    if matches!(
        cls.as_str(),
        "ApplicationFrameWindow"
            | "WinUIDesktopWin32WindowClass"
            | "Windows.UI.Core.CoreWindow"
            | "Microsoft.UI.Content.DesktopChildSiteBridge"
    ) {
        return true;
    }
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if tid == 0 || pid == 0 {
        return false;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut path_buf = [0u16; 1024];
    let mut len = path_buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(path_buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || len == 0 {
        return false;
    }
    let full = String::from_utf16_lossy(&path_buf[..len as usize]).to_ascii_lowercase();
    let exe = full.rsplit(['\\', '/']).next().unwrap_or("");
    matches!(
        exe,
        "calculatorapp.exe"
            | "calc.exe"
            | "applicationframehost.exe"
            | "photos.exe"
            | "systemsettings.exe"
    ) || (exe == "notepad.exe"
        && (full.contains("\\windowsapps\\") || full.contains("/windowsapps/")))
}

fn target_is_foreground(hwnd: HWND) -> bool {
    let target = root_hwnd(hwnd);
    let fg = unsafe { GetForegroundWindow() };
    !target.0.is_null() && !fg.0.is_null() && target == root_hwnd(fg)
}

fn would_be_silently_dropped(hwnd: HWND, kind: EventKind) -> bool {
    use EventKind::*;
    if is_chromium_target_window(hwnd) {
        return true;
    }
    if has_chromium_descendant(hwnd) {
        return matches!(kind, MouseMove | MouseScroll | KeyCombo);
    }
    if is_wpf_target_window(hwnd) {
        return matches!(kind, MouseClick | MouseMove)
            || (!target_is_foreground(hwnd) && matches!(kind, Keystroke | KeyCombo));
    }
    if is_tk_target_window(hwnd) {
        return matches!(kind, MouseClick | Keystroke | KeyCombo | TextInput);
    }
    if is_gtk_target_window(hwnd) {
        return matches!(kind, MouseClick);
    }
    if is_vcl_target_window(hwnd) {
        return matches!(kind, Keystroke | KeyCombo);
    }
    if is_winui3_target_window(hwnd) {
        return matches!(kind, MouseClick | MouseMove | Keystroke | KeyCombo | TextInput);
    }
    if is_xaml_host_hwnd(hwnd) {
        return matches!(kind, Keystroke | KeyCombo | TextInput);
    }
    false
}

fn integrity_level_name(rid: u32) -> &'static str {
    match rid {
        0x0000 => "Untrusted",
        0x1000 => "Low",
        0x2000 => "Medium",
        0x2100 => "Medium+",
        0x3000 => "High",
        0x4000 => "System",
        _ => "Unknown",
    }
}

fn process_integrity_rid(process: HANDLE) -> Option<u32> {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.is_err() {
        return None;
    }
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed == 0 {
        unsafe {
            let _ = CloseHandle(token);
        }
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(token);
    }
    if !ok || buf.len() < std::mem::size_of::<TOKEN_MANDATORY_LABEL>() {
        return None;
    }
    let tml = unsafe { &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    let sid = tml.Label.Sid;
    let count_ptr = unsafe { GetSidSubAuthorityCount(sid) };
    if count_ptr.is_null() {
        return None;
    }
    let count = unsafe { *count_ptr };
    if count == 0 {
        return None;
    }
    let rid_ptr = unsafe { GetSidSubAuthority(sid, u32::from(count - 1)) };
    if rid_ptr.is_null() {
        return None;
    }
    Some(unsafe { *rid_ptr })
}

fn post_message_blocked_by_uipi(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } == 0 || pid == 0 {
        return None;
    }
    let own = process_integrity_rid(unsafe { GetCurrentProcess() })?;
    let target_handle =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let target = process_integrity_rid(target_handle);
    unsafe {
        let _ = CloseHandle(target_handle);
    }
    let target = target?;
    if target > own {
        Some(format!(
            "UIPI blocks input to higher-integrity window 0x{:x} (pid {pid}, {} integrity > current {} integrity); \
             run Fabushi elevated or target a non-elevated window",
            hwnd.0 as usize as u64,
            integrity_level_name(target),
            integrity_level_name(own)
        ))
    } else {
        None
    }
}

fn resolve_screen_point(
    hwnd: HWND,
    window_bounds: Option<[i32; 4]>,
    local_x: Option<i32>,
    local_y: Option<i32>,
) -> Option<(i32, i32)> {
    let lx = local_x?;
    let ly = local_y?;
    let (ox, oy) = if let Some([bx, by, bw, bh]) = window_bounds {
        if bw > 0 && bh > 0 {
            (bx, by)
        } else {
            live_window_origin(hwnd)?
        }
    } else {
        live_window_origin(hwnd)?
    };
    Some((ox.saturating_add(lx), oy.saturating_add(ly)))
}

fn live_window_origin(hwnd: HWND) -> Option<(i32, i32)> {
    let mut dwm = RECT::default();
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut dwm as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok()
        && dwm.right > dwm.left
        && dwm.bottom > dwm.top
    {
        return Some((dwm.left, dwm.top));
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        Some((rect.left, rect.top))
    } else {
        None
    }
}

fn window_center_screen(hwnd: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        Some(((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2))
    } else {
        None
    }
}

fn target_visible_at_point(target: HWND, sx: i32, sy: i32) -> bool {
    let hit = unsafe { WindowFromPoint(POINT { x: sx, y: sy }) };
    if hit.0.is_null() {
        return false;
    }
    let hit_root = root_hwnd(hit);
    let target_root = root_hwnd(target);
    !hit_root.0.is_null() && hit_root == target_root
}

fn force_foreground_attached(target: HWND) -> bool {
    let cur = unsafe { GetForegroundWindow() };
    if cur == target {
        return true;
    }
    let my_tid = unsafe { GetCurrentThreadId() };
    let mut pid = 0u32;
    let cur_tid = unsafe { GetWindowThreadProcessId(cur, Some(&mut pid)) };
    let attached = cur_tid != 0 && cur_tid != my_tid;
    if attached {
        unsafe {
            let _ = AttachThreadInput(my_tid, cur_tid, true);
        }
    }
    unsafe {
        let _ = SetForegroundWindow(target);
    }
    if attached {
        unsafe {
            let _ = AttachThreadInput(my_tid, cur_tid, false);
        }
    }
    let now = unsafe { GetForegroundWindow() };
    now == target || root_hwnd(now) == root_hwnd(target)
}

fn force_foreground_assisted(target: HWND) -> bool {
    if force_foreground_attached(target) {
        return true;
    }
    const VK_NONAME: u8 = 0xFC;
    unsafe {
        keybd_event(VK_NONAME, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(VK_NONAME, 0, KEYEVENTF_KEYUP, 0);
    }
    for _ in 0..3 {
        if force_foreground_attached(target) {
            return true;
        }
        sleep(Duration::from_millis(25));
    }
    false
}

fn restore_fg_if_stolen(prev_fg: HWND, target: HWND) -> bool {
    if prev_fg.0.is_null() {
        return false;
    }
    let target_root = root_hwnd(target);
    let prev_root = root_hwnd(prev_fg);
    if prev_root == target_root {
        return false;
    }
    let now = unsafe { GetForegroundWindow() };
    if root_hwnd(now) == target_root {
        let _ = force_foreground_attached(prev_fg);
        sleep(Duration::from_millis(12));
        return force_foreground_attached(prev_fg);
    }
    false
}

fn inject_pen_click(
    target: HWND,
    sx: i32,
    sy: i32,
    count: usize,
    barrel: bool,
    button_name: &str,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let vleft = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vtop = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let ix = sx.saturating_sub(vleft);
    let iy = sy.saturating_sub(vtop);
    let prev_fg = unsafe { GetForegroundWindow() };

    let pen_res: Result<(), String> = (|| {
        let _noact = NoActivateGuard::arm(target);
        let dev = unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }
            .map_err(|e| format!("CreateSyntheticPointerDevice(PT_PEN) failed: {e}"))?;
        let pen_flags = if barrel { PEN_FLAG_BARREL } else { 0 };
        let mk = |flags| POINTER_TYPE_INFO {
            r#type: PT_PEN,
            Anonymous: POINTER_TYPE_INFO_0 {
                penInfo: POINTER_PEN_INFO {
                    pointerInfo: POINTER_INFO {
                        pointerType: PT_PEN,
                        pointerId: 0,
                        pointerFlags: flags,
                        sourceDevice: HANDLE::default(),
                        hwndTarget: HWND::default(),
                        ptPixelLocation: POINT { x: ix, y: iy },
                        ..Default::default()
                    },
                    penFlags: pen_flags,
                    penMask: 0,
                    pressure: 512,
                    rotation: 0,
                    tiltX: 0,
                    tiltY: 0,
                },
            },
        };
        let down = mk(POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT);
        let up = mk(POINTER_FLAG_UP);
        let mut status = Ok(());
        let taps = count.max(1);
        for i in 0..taps {
            let r1 = unsafe { InjectSyntheticPointerInput(dev, &[down]) };
            sleep(Duration::from_millis(25));
            let r2 = unsafe { InjectSyntheticPointerInput(dev, &[up]) };
            if let Err(err) = r1.and(r2) {
                status = Err(format!("InjectSyntheticPointerInput(PT_PEN) failed: {err}"));
                break;
            }
            if i + 1 < taps {
                sleep(Duration::from_millis(70));
            }
        }
        unsafe {
            DestroySyntheticPointerDevice(dev);
        }
        status
    })();

    let focus_restored = restore_fg_if_stolen(prev_fg, target);
    match pen_res {
        Ok(()) => Ok(BackgroundInputOutcome {
            cursor_pos: Some((sx, sy)),
            focus_restored,
            route: "win32_synthetic_pen".to_string(),
            detail: format!(
                "injected background synthetic pen {button_name}-click x{} at ({sx}, {sy})",
                count.max(1)
            ),
        }),
        Err(reason) => Err(BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason,
            recommended_escalation: Some("foreground".to_string()),
        }),
    }
}

fn deepest_child(root: HWND, screen_pt: POINT) -> (HWND, POINT) {
    let mut current = root;
    for _ in 0..16 {
        let mut client = screen_pt;
        unsafe {
            let _ = ScreenToClient(current, &mut client);
        }
        let child = unsafe {
            ChildWindowFromPointEx(
                current,
                client,
                CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
            )
        };
        if child.is_invalid() || child == current {
            break;
        }
        if !unsafe { IsChild(root, child).as_bool() } && child != root {
            break;
        }
        current = child;
    }
    let mut client = screen_pt;
    unsafe {
        let _ = ScreenToClient(current, &mut client);
    }
    (current, client)
}

fn pack_xy_lparam(x: i32, y: i32) -> Result<LPARAM, BackgroundRefusal> {
    let in_i16 = |v: i32| (i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&v);
    if !in_i16(x) || !in_i16(y) {
        return Err(BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!(
                "window client coordinate ({x}, {y}) exceeds Win32 LPARAM i16 range"
            ),
            recommended_escalation: Some("foreground".to_string()),
        });
    }
    let packed = ((y as u16 as u32) << 16) | (x as u16 as u32);
    Ok(LPARAM(packed as isize))
}

fn wait_for_target_pump(hwnd: HWND) {
    for _ in 0..2 {
        let mut out = 0usize;
        let _ = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                250,
                Some(&mut out),
            )
        };
    }
}

fn post_click_screen(
    root: HWND,
    sx: i32,
    sy: i32,
    count: usize,
    button: &str,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let (target, client) = deepest_child(root, POINT { x: sx, y: sy });
    let lparam = pack_xy_lparam(client.x, client.y)?;
    let (down_msg, dbl_msg, up_msg, mk_flag) = match button {
        "right" => (WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP, MK_RBUTTON),
        "middle" => (WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP, MK_MBUTTON),
        _ => (WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, MK_LBUTTON),
    };
    let wants_double =
        unsafe { (GetClassLongPtrW(target, GCL_STYLE) as u32 & CS_DBLCLKS.0) != 0 };
    let prev_fg = unsafe { GetForegroundWindow() };

    {
        let _noact = NoActivateGuard::arm(root);
        let taps = count.max(1);
        for i in 0..taps {
            let press_msg = if wants_double && i % 2 == 1 {
                dbl_msg
            } else {
                down_msg
            };
            unsafe {
                PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(0), lparam)
                    .and_then(|()| {
                        PostMessageW(Some(target), press_msg, WPARAM(mk_flag as usize), lparam)
                    })
                    .and_then(|()| PostMessageW(Some(target), up_msg, WPARAM(0), lparam))
            }
            .map_err(|e| BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("PostMessageW click failed: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            })?;
            if i + 1 < taps {
                sleep(Duration::from_millis(80));
            }
        }
        wait_for_target_pump(target);
    }

    let focus_restored = restore_fg_if_stolen(prev_fg, root);
    Ok(BackgroundInputOutcome {
        cursor_pos: Some((sx, sy)),
        focus_restored,
        route: "win32_post_message".to_string(),
        detail: format!(
            "posted background {button}-click x{} to child HWND 0x{:x} at ({sx}, {sy})",
            count.max(1),
            target.0 as usize as u64
        ),
    })
}

fn post_move_screen(
    root: HWND,
    sx: i32,
    sy: i32,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let (target, client) = deepest_child(root, POINT { x: sx, y: sy });
    let lparam = pack_xy_lparam(client.x, client.y)?;
    let _noact = NoActivateGuard::arm(root);
    unsafe { PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(0), lparam) }.map_err(|e| {
        BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("PostMessageW(WM_MOUSEMOVE) failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        }
    })?;
    wait_for_target_pump(target);
    Ok(BackgroundInputOutcome {
        cursor_pos: Some((sx, sy)),
        focus_restored: false,
        route: "win32_post_message".to_string(),
        detail: format!("posted background mouse move to ({sx}, {sy})"),
    })
}

fn post_drag_screen(
    root: HWND,
    sx_from: i32,
    sy_from: i32,
    sx_to: i32,
    sy_to: i32,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let (target, c_from) = deepest_child(root, POINT { x: sx_from, y: sy_from });
    let mut c_to = POINT { x: sx_to, y: sy_to };
    unsafe {
        let _ = ScreenToClient(target, &mut c_to);
    }
    let prev_fg = unsafe { GetForegroundWindow() };
    {
        let _noact = NoActivateGuard::arm(root);
        let lp_from = pack_xy_lparam(c_from.x, c_from.y)?;
        let lp_to = pack_xy_lparam(c_to.x, c_to.y)?;
        let wdown = WPARAM(MK_LBUTTON as usize);
        unsafe {
            PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(0), lp_from)
                .and_then(|()| PostMessageW(Some(target), WM_LBUTTONDOWN, wdown, lp_from))
        }
        .map_err(|e| BackgroundRefusal {
            code: "background_unavailable".to_string(),
            reason: format!("PostMessageW drag start failed: {e}"),
            recommended_escalation: Some("foreground".to_string()),
        })?;
        sleep(Duration::from_millis(25));
        let steps = 10usize;
        for step in 1..=steps {
            let t = step as f64 / steps as f64;
            let ix = c_from.x + ((c_to.x - c_from.x) as f64 * t).round() as i32;
            let iy = c_from.y + ((c_to.y - c_from.y) as f64 * t).round() as i32;
            let lp = pack_xy_lparam(ix, iy)?;
            unsafe { PostMessageW(Some(target), WM_MOUSEMOVE, wdown, lp) }.map_err(|e| {
                BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW drag move failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                }
            })?;
            sleep(Duration::from_millis(8));
        }
        unsafe { PostMessageW(Some(target), WM_LBUTTONUP, WPARAM(0), lp_to) }.map_err(|e| {
            BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("PostMessageW drag end failed: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            }
        })?;
        wait_for_target_pump(target);
    }
    let focus_restored = restore_fg_if_stolen(prev_fg, root);
    Ok(BackgroundInputOutcome {
        cursor_pos: Some((sx_to, sy_to)),
        focus_restored,
        route: "win32_post_message".to_string(),
        detail: format!("posted background drag ({sx_from},{sy_from}) -> ({sx_to},{sy_to})"),
    })
}

fn post_scroll_screen(
    root: HWND,
    sx: i32,
    sy: i32,
    dx: i32,
    dy: i32,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let (target, _) = deepest_child(root, POINT { x: sx, y: sy });
    // WM_MOUSEWHEEL / WM_MOUSEHWHEEL carry screen coordinates in LPARAM.
    let lparam = pack_xy_lparam(sx, sy)?;
    let _noact = NoActivateGuard::arm(root);
    if dy != 0 {
        let delta = dy.saturating_mul(WHEEL_DELTA).clamp(i32::from(i16::MIN), i32::from(i16::MAX))
            as i16 as u16;
        let wparam = WPARAM((u32::from(delta) << 16) as usize);
        unsafe { PostMessageW(Some(target), WM_MOUSEWHEEL, wparam, lparam) }.map_err(|e| {
            BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("PostMessageW(WM_MOUSEWHEEL) failed: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            }
        })?;
    }
    if dx != 0 {
        let delta = dx.saturating_mul(WHEEL_DELTA).clamp(i32::from(i16::MIN), i32::from(i16::MAX))
            as i16 as u16;
        let wparam = WPARAM((u32::from(delta) << 16) as usize);
        unsafe { PostMessageW(Some(target), WM_MOUSEHWHEEL, wparam, lparam) }.map_err(|e| {
            BackgroundRefusal {
                code: "background_unavailable".to_string(),
                reason: format!("PostMessageW(WM_MOUSEHWHEEL) failed: {e}"),
                recommended_escalation: Some("foreground".to_string()),
            }
        })?;
    }
    wait_for_target_pump(target);
    Ok(BackgroundInputOutcome {
        cursor_pos: Some((sx, sy)),
        focus_restored: false,
        route: "win32_post_message".to_string(),
        detail: format!("posted background wheel scroll dx={dx}, dy={dy} at ({sx}, {sy})"),
    })
}

fn focused_descendant(parent: HWND) -> Option<HWND> {
    if parent.0.is_null() {
        return None;
    }
    let parent_thread = unsafe { GetWindowThreadProcessId(parent, None) };
    if parent_thread == 0 {
        return None;
    }

    unsafe extern "system" fn collect_thread(child: HWND, lparam: LPARAM) -> BOOL {
        let threads = unsafe { &mut *(lparam.0 as *mut Vec<u32>) };
        let tid = unsafe { GetWindowThreadProcessId(child, None) };
        if tid != 0 && !threads.contains(&tid) {
            threads.push(tid);
        }
        TRUE
    }

    let mut threads = vec![parent_thread];
    unsafe {
        let _ = EnumChildWindows(
            Some(parent),
            Some(collect_thread),
            LPARAM(&mut threads as *mut Vec<u32> as isize),
        );
    }

    let mut best: Option<(usize, HWND)> = None;
    for tid in threads {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(tid, &mut info) }.is_err() {
            continue;
        }
        let focused = info.hwndFocus;
        if focused.0.is_null()
            || focused == parent
            || !unsafe { IsChild(parent, focused).as_bool() }
        {
            continue;
        }
        let mut depth = 0usize;
        let mut cur = focused;
        while cur != parent && depth < 64 {
            let Ok(next) = (unsafe { GetParent(cur) }) else {
                break;
            };
            if next.0.is_null() {
                break;
            }
            depth += 1;
            cur = next;
        }
        if cur == parent && best.as_ref().is_none_or(|(d, _)| depth > *d) {
            best = Some((depth, focused));
        }
    }
    best.map(|(_, h)| h)
}

fn post_vk_pair(target: HWND, vk: VIRTUAL_KEY, use_sys: bool) -> Result<(), BackgroundRefusal> {
    let scan = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) };
    let ext = is_extended_vk(vk);
    let mut lp_down: u32 = 1 | (scan << 16);
    if ext {
        lp_down |= 1 << 24;
    }
    let lp_up = lp_down | (1 << 30) | (1 << 31);
    let (down_msg, up_msg) = if use_sys {
        (WM_SYSKEYDOWN, WM_SYSKEYUP)
    } else {
        (WM_KEYDOWN, WM_KEYUP)
    };
    unsafe {
        PostMessageW(
            Some(target),
            down_msg,
            WPARAM(usize::from(vk.0)),
            LPARAM(lp_down as isize),
        )
    }
    .map_err(|e| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("PostMessageW(KEYDOWN) failed: {e}"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    sleep(Duration::from_millis(KEY_HOLD_MS));
    unsafe {
        PostMessageW(
            Some(target),
            up_msg,
            WPARAM(usize::from(vk.0)),
            LPARAM(lp_up as isize),
        )
    }
    .map_err(|e| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("PostMessageW(KEYUP) failed: {e}"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    Ok(())
}

fn post_type_text(root: HWND, text: &str) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let target = focused_descendant(root).unwrap_or(root);
    let prev_fg = unsafe { GetForegroundWindow() };
    let mut units_sent = 0usize;
    {
        let _noact = NoActivateGuard::arm(root);
        let mut chars = text.chars().peekable();
        let mut since_barrier = 0usize;
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    post_vk_pair(target, VK_RETURN, false)?;
                    wait_for_target_pump(target);
                    since_barrier = 0;
                    units_sent += 1;
                }
                '\n' => {
                    post_vk_pair(target, VK_RETURN, false)?;
                    wait_for_target_pump(target);
                    since_barrier = 0;
                    units_sent += 1;
                }
                '\t' => {
                    post_vk_pair(target, VK_TAB, false)?;
                    wait_for_target_pump(target);
                    since_barrier = 0;
                    units_sent += 1;
                }
                other => {
                    let mut utf16 = [0u16; 2];
                    for &code_unit in other.encode_utf16(&mut utf16).iter() {
                        unsafe {
                            PostMessageW(
                                Some(target),
                                WM_CHAR,
                                WPARAM(usize::from(code_unit)),
                                LPARAM(1),
                            )
                        }
                        .map_err(|e| BackgroundRefusal {
                            code: "background_unavailable".to_string(),
                            reason: format!("PostMessageW(WM_CHAR) failed: {e}"),
                            recommended_escalation: Some("foreground".to_string()),
                        })?;
                        units_sent += 1;
                        since_barrier += 1;
                        if since_barrier >= POST_CHUNK_UNITS {
                            wait_for_target_pump(target);
                            since_barrier = 0;
                        }
                    }
                }
            }
        }
        wait_for_target_pump(target);
    }
    let focus_restored = restore_fg_if_stolen(prev_fg, root);
    Ok(BackgroundInputOutcome {
        cursor_pos: None,
        focus_restored,
        route: "win32_post_message".to_string(),
        detail: format!("posted {units_sent} UTF-16/key unit(s) via background WM_CHAR"),
    })
}

fn post_key(
    root: HWND,
    key: &str,
    modifiers: &[String],
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let target = focused_descendant(root).unwrap_or(root);
    let vk = resolve_vk(key).ok_or_else(|| BackgroundRefusal {
        code: "background_unavailable".to_string(),
        reason: format!("unknown Windows virtual key '{key}'"),
        recommended_escalation: Some("foreground".to_string()),
    })?;
    let mod_vks: Vec<VIRTUAL_KEY> = modifiers
        .iter()
        .filter_map(|m| resolve_modifier_vk(m))
        .collect();
    let has_alt = modifiers
        .iter()
        .any(|m| matches!(m.trim().to_ascii_lowercase().as_str(), "alt" | "option" | "menu"));
    let (down_msg, up_msg) = if has_alt {
        (WM_SYSKEYDOWN, WM_SYSKEYUP)
    } else {
        (WM_KEYDOWN, WM_KEYUP)
    };
    let prev_fg = unsafe { GetForegroundWindow() };

    {
        let _noact = NoActivateGuard::arm(root);
        for &mvk in &mod_vks {
            let scan = unsafe { MapVirtualKeyW(u32::from(mvk.0), MAPVK_VK_TO_VSC) };
            let lp = (1u32 | (scan << 16)) as isize;
            unsafe { PostMessageW(Some(target), down_msg, WPARAM(usize::from(mvk.0)), LPARAM(lp)) }
                .map_err(|e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW modifier down failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
        }
        post_vk_pair(target, vk, has_alt)?;
        for &mvk in mod_vks.iter().rev() {
            let scan = unsafe { MapVirtualKeyW(u32::from(mvk.0), MAPVK_VK_TO_VSC) };
            let lp = (1u32 | (scan << 16) | (1 << 30) | (1 << 31)) as isize;
            unsafe { PostMessageW(Some(target), up_msg, WPARAM(usize::from(mvk.0)), LPARAM(lp)) }
                .map_err(|e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW modifier up failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
        }
        wait_for_target_pump(target);
    }

    let focus_restored = restore_fg_if_stolen(prev_fg, root);
    Ok(BackgroundInputOutcome {
        cursor_pos: None,
        focus_restored,
        route: "win32_post_message".to_string(),
        detail: format!("posted background key '{key}' (modifiers={modifiers:?})"),
    })
}

fn resolve_modifier_vk(name: &str) -> Option<VIRTUAL_KEY> {
    match name.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(VK_CONTROL),
        "shift" => Some(VK_SHIFT),
        "alt" | "option" | "menu" => Some(VK_MENU),
        "cmd" | "command" | "meta" | "super" | "win" => Some(VK_LWIN),
        _ => None,
    }
}

fn resolve_vk(raw: &str) -> Option<VIRTUAL_KEY> {
    let low = raw.trim().to_ascii_lowercase();
    if let Some(mvk) = resolve_modifier_vk(&low) {
        return Some(mvk);
    }
    match low.as_str() {
        "enter" | "return" => return Some(VK_RETURN),
        "tab" => return Some(VK_TAB),
        "backspace" | "back" => return Some(VK_BACK),
        "escape" | "esc" => return Some(VK_ESCAPE),
        "space" | " " => return Some(VK_SPACE),
        "delete" | "del" => return Some(VK_DELETE),
        "insert" | "ins" => return Some(VK_INSERT),
        "home" => return Some(VK_HOME),
        "end" => return Some(VK_END),
        "pageup" | "pgup" | "page_up" => return Some(VK_PRIOR),
        "pagedown" | "pgdn" | "page_down" => return Some(VK_NEXT),
        "left" | "arrowleft" => return Some(VK_LEFT),
        "right" | "arrowright" => return Some(VK_RIGHT),
        "up" | "arrowup" => return Some(VK_UP),
        "down" | "arrowdown" => return Some(VK_DOWN),
        "capslock" => return Some(VK_CAPITAL),
        _ => {}
    }
    if let Some(rest) = low.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u16>() {
            if (1..=24).contains(&n) {
                return Some(VIRTUAL_KEY(VK_F1.0 + n - 1));
            }
        }
    }
    if let [b] = low.as_bytes() {
        return match b {
            b'a'..=b'z' => Some(VIRTUAL_KEY(u16::from(b - b'a' + b'A'))),
            b'0'..=b'9' => Some(VIRTUAL_KEY(u16::from(*b))),
            _ => None,
        };
    }
    None
}

fn is_extended_vk(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_LWIN
    )
}

/// Zero-sleep single-window human takeover input delivery for Windows (`PostMessageW` direct).
pub fn execute_window_background_human_fast(
    req: &WindowHumanFastInputRequest,
) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
    let _dpi = ThreadDpiV2Guard::enter();
    if req.window_id == 0 {
        return Err(BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: "window_id 0 is not a valid HWND".to_string(),
            recommended_escalation: None,
        });
    }
    let hwnd = HWND(req.window_id as usize as *mut c_void);
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(BackgroundRefusal {
            code: "window_not_found".to_string(),
            reason: format!("window 0x{:x} no longer exists", req.window_id),
            recommended_escalation: None,
        });
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return Err(BackgroundRefusal {
            code: "minimized_or_hidden_window".to_string(),
            reason: format!("window 0x{:x} is minimized", req.window_id),
            recommended_escalation: Some("foreground".to_string()),
        });
    }

    match &req.kind {
        HumanTakeoverInputKind::MouseMove {
            x,
            y,
            pressed_button,
            ..
        } => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, Some(*x), Some(*y))
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "unable to resolve screen coordinates for fast mouse move".to_string(),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            let (target, client) = deepest_child(hwnd, POINT { x: sx, y: sy });
            let lparam = pack_xy_lparam(client.x, client.y)?;
            let wparam = match pressed_button.as_deref().map(str::trim) {
                Some(b) if b.eq_ignore_ascii_case("left") => MK_LBUTTON as usize,
                Some(b) if b.eq_ignore_ascii_case("right") => MK_RBUTTON as usize,
                Some(b)
                    if b.eq_ignore_ascii_case("middle") || b.eq_ignore_ascii_case("center") =>
                {
                    MK_MBUTTON as usize
                }
                _ => 0usize,
            };
            unsafe { PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(wparam), lparam) }.map_err(
                |e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW(WM_MOUSEMOVE) failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                },
            )?;
            let route = if wparam != 0 {
                "win32_human_fast_drag"
            } else {
                "win32_human_fast_move"
            };
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((sx, sy)),
                focus_restored: false,
                route: route.to_string(),
                detail: format!("posted fast mouse move to ({sx}, {sy})"),
            })
        }
        HumanTakeoverInputKind::MouseDown {
            x,
            y,
            button,
            click_count,
            ..
        } => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, Some(*x), Some(*y))
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "unable to resolve screen coordinates for fast mouse down".to_string(),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            let (target, client) = deepest_child(hwnd, POINT { x: sx, y: sy });
            let lparam = pack_xy_lparam(client.x, client.y)?;
            let (down_msg, dbl_msg, mk_flag) = match button.trim().to_ascii_lowercase().as_str() {
                "right" => (WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, MK_RBUTTON),
                "middle" | "center" => (WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, MK_MBUTTON),
                _ => (WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, MK_LBUTTON),
            };
            let wants_double = (*click_count >= 2)
                && unsafe { (GetClassLongPtrW(target, GCL_STYLE) as u32 & CS_DBLCLKS.0) != 0 };
            let msg = if wants_double { dbl_msg } else { down_msg };
            let _noact = NoActivateGuard::arm(hwnd);
            unsafe { PostMessageW(Some(target), msg, WPARAM(mk_flag as usize), lparam) }.map_err(
                |e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW mouse down failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                },
            )?;
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((sx, sy)),
                focus_restored: false,
                route: "win32_human_fast_mouse_down".to_string(),
                detail: format!("posted fast {button} mouse down at ({sx}, {sy})"),
            })
        }
        HumanTakeoverInputKind::MouseUp { x, y, button, .. } => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, Some(*x), Some(*y))
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "unable to resolve screen coordinates for fast mouse up".to_string(),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            let (target, client) = deepest_child(hwnd, POINT { x: sx, y: sy });
            let lparam = pack_xy_lparam(client.x, client.y)?;
            let up_msg = match button.trim().to_ascii_lowercase().as_str() {
                "right" => WM_RBUTTONUP,
                "middle" | "center" => WM_MBUTTONUP,
                _ => WM_LBUTTONUP,
            };
            unsafe { PostMessageW(Some(target), up_msg, WPARAM(0), lparam) }.map_err(|e| {
                BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW mouse up failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                }
            })?;
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((sx, sy)),
                focus_restored: false,
                route: "win32_human_fast_mouse_up".to_string(),
                detail: format!("posted fast {button} mouse up at ({sx}, {sy})"),
            })
        }
        HumanTakeoverInputKind::Scroll { x, y, dx, dy, .. } => {
            let (sx, sy) = resolve_screen_point(hwnd, req.window_bounds, Some(*x), Some(*y))
                .or_else(|| window_center_screen(hwnd))
                .ok_or_else(|| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: "unable to resolve screen coordinates for fast scroll".to_string(),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            let (target, _) = deepest_child(hwnd, POINT { x: sx, y: sy });
            let lparam = pack_xy_lparam(sx, sy)?;
            if *dy != 0 {
                let delta = dy
                    .saturating_mul(WHEEL_DELTA)
                    .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
                    as u16;
                unsafe {
                    PostMessageW(
                        Some(target),
                        WM_MOUSEWHEEL,
                        WPARAM((u32::from(delta) << 16) as usize),
                        lparam,
                    )
                }
                .map_err(|e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW(WM_MOUSEWHEEL) failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            }
            if *dx != 0 {
                let delta = dx
                    .saturating_mul(WHEEL_DELTA)
                    .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
                    as u16;
                unsafe {
                    PostMessageW(
                        Some(target),
                        WM_MOUSEHWHEEL,
                        WPARAM((u32::from(delta) << 16) as usize),
                        lparam,
                    )
                }
                .map_err(|e| BackgroundRefusal {
                    code: "background_unavailable".to_string(),
                    reason: format!("PostMessageW(WM_MOUSEHWHEEL) failed: {e}"),
                    recommended_escalation: Some("foreground".to_string()),
                })?;
            }
            Ok(BackgroundInputOutcome {
                cursor_pos: Some((sx, sy)),
                focus_restored: false,
                route: "win32_human_fast_scroll".to_string(),
                detail: format!("posted fast wheel scroll dx={dx}, dy={dy} at ({sx}, {sy})"),
            })
        }
        HumanTakeoverInputKind::Key {
            action,
            key,
            text,
            modifiers,
        } => {
            let act = action.trim().to_ascii_lowercase();
            if matches!(act.as_str(), "type" | "type_string" | "text")
                || (act.is_empty() && key.is_none() && text.is_some())
            {
                post_type_text(hwnd, text.as_deref().unwrap_or(""))
            } else if let Some(k) = key.as_deref().filter(|s| !s.trim().is_empty()) {
                post_key(hwnd, k, modifiers)
            } else if let Some(t) = text.as_deref().filter(|s| !s.is_empty()) {
                post_type_text(hwnd, t)
            } else {
                Err(BackgroundRefusal {
                    code: "invalid_argument".to_string(),
                    reason: "human fast key input requires 'key' or 'text'".to_string(),
                    recommended_escalation: None,
                })
            }
        }
    }
}

/// Returns the canonical `dwExtraInfo` tag stamped onto Fabushi-synthesized Windows `SendInput`
/// events so low-level `WH_KEYBOARD_LL` / `WH_MOUSE_LL` monitors ignore self-injected input.
#[inline]
pub const fn windows_fabushi_extra_info_tag() -> usize {
    crate::input_arbiter::FABUSHI_EVENT_TAG as usize
}

/// Computes the exact LIFO dangling key/button up-releases required when Windows `SendInput`
/// returns `sent_count < steps.len()` due to UIPI or a secure desktop transition.
pub fn windows_partial_send_recovery_ups(
    steps: &[crate::input_arbiter::HeldInputStep],
    sent_count: usize,
) -> Vec<crate::input_arbiter::HeldInputItem> {
    crate::input_arbiter::HeldInputTracker::partial_send_recovery_ups(steps, sent_count)
}

/// Classifies a Win32 `GetMessageW` return code on the low-level hook pump (`-1 => HooksLost`
/// triggering a fail-safe emergency stop instead of spinning).
#[inline]
pub const fn classify_windows_hook_pump_return(rc: i32) -> crate::platform_guards::WinHookPumpStatus {
    crate::platform_guards::WinHookPumpStatus::from_get_message_return(rc)
}
