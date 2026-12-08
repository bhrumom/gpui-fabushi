//! Windows Win32 window discovery and honest UI Automation capability adapter.
//!
//! Compiles cleanly across Windows, macOS, and Linux. Production paths NEVER fabricate
//! fake UIA accessibility trees when COM UIA bindings are not linked.

use crate::ax_platform::{
    DisplayServerKind, PlatformAppRecord, PlatformAxNode, PlatformWindowRecord,
};
use crate::error::{EngineResult, RemoteEngineError};
use crate::is_headless_test_env;

/// Snapshot of Windows UIA / Win32 discovery capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsDesktopProbe {
    pub display_server: DisplayServerKind,
    pub win32_window_enum_available: bool,
    pub uia_com_linked: bool,
    pub a11y_limitation: Option<String>,
    pub background_input_limitation: Option<String>,
}

pub fn probe_windows_desktop() -> WindowsDesktopProbe {
    #[cfg(target_os = "windows")]
    {
        WindowsDesktopProbe {
            display_server: DisplayServerKind::Win32,
            win32_window_enum_available: true,
            uia_com_linked: false,
            a11y_limitation: Some(
                "Win32 window enumeration is active, but Windows UI Automation COM (IUIAutomation) is not linked in this build"
                    .to_string(),
            ),
            background_input_limitation: Some(
                "Windows background semantic input requires UI Automation COM (IUIAutomation); foreground SendInput is active"
                    .to_string(),
            ),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        WindowsDesktopProbe {
            display_server: DisplayServerKind::Unknown,
            win32_window_enum_available: false,
            uia_com_linked: false,
            a11y_limitation: Some(
                "Windows UI Automation is only available on Windows hosts".to_string(),
            ),
            background_input_limitation: Some(
                "Windows input delivery is only available on Windows hosts".to_string(),
            ),
        }
    }
}

#[cfg(target_os = "windows")]
mod win32_ffi {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::c_void;

    type Hwnd = *mut c_void;
    type Bool = i32;
    type Lparam = isize;

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            cb: unsafe extern "system" fn(Hwnd, Lparam) -> Bool,
            lparam: Lparam,
        ) -> Bool;
        fn IsWindowVisible(hwnd: Hwnd) -> Bool;
        fn IsIconic(hwnd: Hwnd) -> Bool;
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max_count: i32) -> i32;
        fn GetClassNameW(hwnd: Hwnd, buf: *mut u16, max_count: i32) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> Bool;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
    }

    struct EnumState {
        foreground: Hwnd,
        pid_filter: Option<u32>,
        windows: Vec<PlatformWindowRecord>,
    }

    unsafe extern "system" fn enum_window_cb(hwnd: Hwnd, lparam: Lparam) -> Bool {
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let state = unsafe { &mut *(lparam as *mut EnumState) };
        let mut pid: u32 = 0;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return 1;
        }
        if let Some(filter) = state.pid_filter {
            if pid != filter {
                return 1;
            }
        }
        let title_len = unsafe { GetWindowTextLengthW(hwnd) };
        let title = if title_len > 0 {
            let mut buf = vec![0u16; (title_len as usize) + 1];
            let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            String::from_utf16_lossy(&buf[..copied.max(0) as usize])
        } else {
            String::new()
        };
        let mut class_buf = [0u16; 128];
        let class_len =
            unsafe { GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32) };
        let class_name = if class_len > 0 {
            String::from_utf16_lossy(&class_buf[..class_len as usize])
        } else {
            format!("pid-{pid}")
        };

        let mut rect = Rect::default();
        let has_rect = unsafe { GetWindowRect(hwnd, &mut rect) } != 0;
        let bounds = if has_rect {
            [
                rect.left,
                rect.top,
                (rect.right - rect.left).max(0),
                (rect.bottom - rect.top).max(0),
            ]
        } else {
            [0, 0, 0, 0]
        };

        if title.is_empty() && bounds[2] == 0 && bounds[3] == 0 {
            return 1;
        }

        let is_minimized = unsafe { IsIconic(hwnd) } != 0;
        state.windows.push(PlatformWindowRecord {
            window_id: (hwnd as usize as u64).max(1),
            pid,
            app_name: class_name,
            title,
            bounds,
            display_id: Some(0),
            scale_factor_x100: 100,
            is_focused: hwnd == state.foreground,
            is_minimized,
            is_visible: !is_minimized,
        });
        1
    }

    pub fn list_windows(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
        let mut state = EnumState {
            foreground: unsafe { GetForegroundWindow() },
            pid_filter,
            windows: Vec::new(),
        };
        let ok = unsafe { EnumWindows(enum_window_cb, (&mut state as *mut EnumState) as Lparam) };
        if ok == 0 && state.windows.is_empty() {
            return Err(RemoteEngineError::Unavailable(
                "Win32 EnumWindows returned no accessible windows".to_string(),
            ));
        }
        Ok(state.windows)
    }

    pub fn list_apps() -> EngineResult<Vec<PlatformAppRecord>> {
        let windows = list_windows(None)?;
        let mut by_pid: BTreeMap<u32, PlatformAppRecord> = BTreeMap::new();
        for win in windows {
            let entry = by_pid.entry(win.pid).or_insert_with(|| PlatformAppRecord {
                pid: win.pid,
                name: win.app_name.clone(),
                bundle_id: None,
                executable_path: None,
                is_frontmost: false,
                window_count: 0,
            });
            entry.window_count += 1;
            if win.is_focused {
                entry.is_frontmost = true;
            }
        }
        Ok(by_pid.into_values().collect())
    }
}

pub fn list_windows(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
    if is_headless_test_env() {
        let mut fixture = vec![PlatformWindowRecord {
            window_id: 200_101,
            pid: 2001,
            app_name: "Fabushi".to_string(),
            title: "Fabushi Windows Headless".to_string(),
            bounds: [0, 0, 1280, 720],
            display_id: Some(0),
            scale_factor_x100: 100,
            is_focused: true,
            is_minimized: false,
            is_visible: true,
        }];
        if let Some(pid) = pid_filter {
            fixture.retain(|w| w.pid == pid);
        }
        return Ok(fixture);
    }

    #[cfg(target_os = "windows")]
    {
        win32_ffi::list_windows(pid_filter)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = pid_filter;
        Err(RemoteEngineError::Unavailable(
            "Win32 window enumeration is only supported on Windows hosts".to_string(),
        ))
    }
}

pub fn list_apps() -> EngineResult<Vec<PlatformAppRecord>> {
    if is_headless_test_env() {
        return Ok(vec![PlatformAppRecord {
            pid: 2001,
            name: "Fabushi".to_string(),
            bundle_id: None,
            executable_path: Some("C:\\Program Files\\Fabushi\\fabushi.exe".to_string()),
            is_frontmost: true,
            window_count: 1,
        }]);
    }

    #[cfg(target_os = "windows")]
    {
        win32_ffi::list_apps()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(RemoteEngineError::Unavailable(
            "Win32 application enumeration is only supported on Windows hosts".to_string(),
        ))
    }
}

pub fn capture_window_ax_tree(
    pid: u32,
    window_id: u64,
    _max_depth: u32,
) -> EngineResult<PlatformAxNode> {
    if is_headless_test_env() {
        return Ok(PlatformAxNode {
            element_id: format!("win32-headless:{pid}:root"),
            ax_path: "root".to_string(),
            role: "Window".to_string(),
            name: Some(format!("Window {window_id}")),
            value: None,
            enabled: Some(true),
            selected: Some(false),
            focused: Some(true),
            bounds: Some([0, 0, 1280, 720]),
            actions: vec!["focus".to_string()],
            custom_actions: Vec::new(),
            children: Vec::new(),
        });
    }

    let probe = probe_windows_desktop();
    Err(RemoteEngineError::Unavailable(
        probe.a11y_limitation.unwrap_or_else(|| {
            format!(
                "Windows UI Automation COM interface is not linked (pid={pid}, window_id={window_id})"
            )
        }),
    ))
}
