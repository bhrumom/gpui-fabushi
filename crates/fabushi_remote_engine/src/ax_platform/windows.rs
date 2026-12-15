//! Windows Win32 window discovery and native UI Automation COM (`IUIAutomation`) adapter.
//!
//! Compiles cleanly across Windows, macOS, and Linux. On Windows hosts, uses real
//! `IUIAutomation` COM via `windows` 0.61 with single-RPC `IUIAutomationCacheRequest`,
//! `CoreWindow` root fallback, password redaction, anonymous wrapper depth collapse,
//! 8 UIA control patterns, and `DisabledHwndGuard`/`HiddenChromiumGuard` focus-steal shields.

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
            uia_com_linked: true,
            a11y_limitation: None,
            background_input_limitation: Some(
                "Windows background UIA COM, PostMessageW, and unoccluded synthetic pen are active; \
                 occluded Chromium/WPF/GTK/WinUI3 pixel actions require foreground escalation"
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
mod win32_uia {
    use super::*;
    use crate::ax_platform::point_inspect::{
        MAX_ANCESTORS, MAX_AX_TEXT_BYTES, MAX_SNIPPET_CHARS, POINT_INSPECT_BUDGET,
        PointInspectAncestor, PointInspectResult, compose_ax_text, fallback_window_result,
        is_distinct_larger_ancestor, normalize_bounds_f32, point_in_bounds, sanitize_browser_url,
        sanitize_snippet,
    };
    use crate::input::windows_bg::{
        NoActivateGuard, is_chromium_target_window, is_xaml_host_hwnd,
    };
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{
        CloseHandle, FALSE, HWND, LPARAM, POINT, RECT, RPC_E_CHANGED_MODE, TRUE,
    };
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
        IUIAutomationElementArray, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
        IUIAutomationLegacyIAccessiblePattern, IUIAutomationRangeValuePattern,
        IUIAutomationScrollItemPattern, IUIAutomationScrollPattern,
        IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
        ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount,
        ToggleState_Off, ToggleState_On, TreeScope, TreeScope_Children, TreeScope_Element,
        TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
        UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ControlTypePropertyId,
        UIA_EditControlTypeId, UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId,
        UIA_HelpTextPropertyId, UIA_HyperlinkControlTypeId, UIA_InvokePatternId,
        UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
        UIA_LegacyIAccessiblePatternId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId,
        UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_RadioButtonControlTypeId,
        UIA_RangeValuePatternId, UIA_ScrollItemPatternId, UIA_ScrollPatternId,
        UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId,
        UIA_SplitButtonControlTypeId, UIA_TabItemControlTypeId, UIA_TogglePatternId,
        UIA_ToggleToggleStatePropertyId, UIA_TreeItemControlTypeId, UIA_ValuePatternId,
        UIA_ValueValuePropertyId,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
        MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetClassNameW,
        GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    use windows::core::{BOOL, BSTR, HRESULT, Interface, PWSTR};

    const MAX_TREE_NODES: usize = 2500;
    const MAX_RAW_DEPTH: usize = 32;
    const MAX_POINT_INSPECT_DEPTH: usize = 12;
    const WS_EX_TRANSPARENT_BIT: u32 = 0x0000_0020;

    struct ThreadDpiV2Guard {
        previous: DPI_AWARENESS_CONTEXT,
    }

    impl ThreadDpiV2Guard {
        fn enter() -> Self {
            let previous = unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            };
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

    /// RAII shield disabling a window while a UIA pattern executes, preventing UWP/XAML
    /// and Chromium UIA handlers from calling `SetForegroundWindow(self)` and stealing focus.
    struct DisabledHwndGuard {
        hwnd: HWND,
        was_enabled: bool,
        armed: bool,
    }

    impl DisabledHwndGuard {
        fn disable(hwnd: HWND) -> Self {
            if hwnd.0.is_null() {
                return Self {
                    hwnd,
                    was_enabled: false,
                    armed: false,
                };
            }
            let was_disabled = unsafe { EnableWindow(hwnd, false).as_bool() };
            Self {
                hwnd,
                was_enabled: !was_disabled,
                armed: true,
            }
        }
    }

    impl Drop for DisabledHwndGuard {
        fn drop(&mut self) {
            if self.armed {
                unsafe {
                    let _ = EnableWindow(self.hwnd, self.was_enabled);
                }
            }
        }
    }

    /// Disables hidden Chromium helper HWNDs (`Chrome_WidgetWin_*` / `Chrome_RenderWidgetHostHWND`)
    /// owned by the target PID for the duration of a UIA call so occluded Chromium windows cannot
    /// show and activate a legacy helper HWND.
    struct HiddenChromiumGuard {
        windows: Vec<HWND>,
        _no_activate: Vec<NoActivateGuard>,
    }

    impl HiddenChromiumGuard {
        fn disable_for(top: HWND) -> Self {
            struct Scan {
                pid: u32,
                found: Vec<HWND>,
            }
            fn consider(scan: &mut Scan, window: HWND) {
                let mut buf = [0u16; 64];
                let n = unsafe { GetClassNameW(window, &mut buf) };
                if n <= 0 {
                    return;
                }
                let cls = String::from_utf16_lossy(&buf[..n as usize]);
                let is_helper =
                    cls.starts_with("Chrome_WidgetWin_") || cls == "Chrome_RenderWidgetHostHWND";
                if is_helper
                    && !unsafe { IsWindowVisible(window).as_bool() }
                    && unsafe { IsWindowEnabled(window).as_bool() }
                {
                    scan.found.push(window);
                }
            }
            unsafe extern "system" fn child_cb(child: HWND, lparam: LPARAM) -> BOOL {
                let scan = unsafe { &mut *(lparam.0 as *mut Scan) };
                consider(scan, child);
                TRUE
            }
            unsafe extern "system" fn top_cb(window: HWND, lparam: LPARAM) -> BOOL {
                let scan = unsafe { &mut *(lparam.0 as *mut Scan) };
                let mut pid = 0u32;
                let _ = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
                if pid == scan.pid {
                    consider(scan, window);
                    unsafe {
                        let _ = EnumChildWindows(Some(window), Some(child_cb), lparam);
                    }
                }
                TRUE
            }

            let mut pid = 0u32;
            let _ = unsafe { GetWindowThreadProcessId(top, Some(&mut pid)) };
            let mut scan = Scan {
                pid,
                found: Vec::new(),
            };
            if pid != 0 {
                unsafe {
                    let _ = EnumWindows(Some(top_cb), LPARAM(&mut scan as *mut Scan as isize));
                }
            }
            let no_activate = scan
                .found
                .iter()
                .map(|w| NoActivateGuard::arm(*w))
                .collect();
            for w in &scan.found {
                unsafe {
                    let _ = EnableWindow(*w, false);
                }
            }
            Self {
                windows: scan.found,
                _no_activate: no_activate,
            }
        }
    }

    impl Drop for HiddenChromiumGuard {
        fn drop(&mut self) {
            for w in &self.windows {
                unsafe {
                    let _ = EnableWindow(*w, true);
                }
            }
        }
    }

    fn run_with_focus_shield<T>(host_hwnd: HWND, f: impl FnOnce() -> T) -> T {
        if host_hwnd.0.is_null() {
            return f();
        }
        let root = unsafe {
            let r = GetAncestor(host_hwnd, GA_ROOT);
            if r.0.is_null() { host_hwnd } else { r }
        };
        let is_chromium = is_chromium_target_window(root);
        let needs_shield = is_xaml_host_hwnd(root) || is_chromium;
        let _hidden = if is_chromium {
            Some(HiddenChromiumGuard::disable_for(root))
        } else {
            None
        };
        let _disabled = if needs_shield {
            Some(DisabledHwndGuard::disable(root))
        } else {
            None
        };
        f()
    }

    fn ensure_com() -> EngineResult<()> {
        let hr: HRESULT = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() || hr == RPC_E_CHANGED_MODE {
            Ok(())
        } else {
            Err(RemoteEngineError::Unavailable(format!(
                "COM CoInitializeEx(COINIT_MULTITHREADED) failed: {}",
                windows::core::Error::from(hr)
            )))
        }
    }

    fn create_automation() -> EngineResult<IUIAutomation> {
        ensure_com()?;
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.map_err(|e| {
            RemoteEngineError::Unavailable(format!("CoCreateInstance(CUIAutomation) failed: {e}"))
        })
    }

    fn build_cache_request(
        automation: &IUIAutomation,
        scope: TreeScope,
    ) -> EngineResult<IUIAutomationCacheRequest> {
        let req = unsafe { automation.CreateCacheRequest() }.map_err(|e| {
            RemoteEngineError::Unavailable(format!("CreateCacheRequest failed: {e}"))
        })?;
        for prop in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_ValueValuePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_HelpTextPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_HasKeyboardFocusPropertyId,
        ] {
            let _ = unsafe { req.AddProperty(prop) };
        }
        for pat in [
            UIA_InvokePatternId,
            UIA_TogglePatternId,
            UIA_SelectionItemPatternId,
            UIA_ExpandCollapsePatternId,
            UIA_ValuePatternId,
            UIA_RangeValuePatternId,
            UIA_ScrollItemPatternId,
            UIA_ScrollPatternId,
        ] {
            let _ = unsafe { req.AddPattern(pat) };
        }
        let _ = unsafe { req.SetTreeScope(scope) };
        if let Ok(cond) = unsafe { automation.ControlViewCondition() } {
            let _ = unsafe { req.SetTreeFilter(&cond) };
        }
        Ok(req)
    }

    fn cached_children(
        element: &IUIAutomationElement,
    ) -> windows::core::Result<Option<IUIAutomationElementArray>> {
        let mut raw = std::ptr::null_mut();
        let hr = unsafe {
            (Interface::vtable(element).GetCachedChildren)(Interface::as_raw(element), &mut raw)
        };
        hr.ok()?;
        if raw.is_null() {
            Ok(None)
        } else {
            Ok(Some(unsafe { IUIAutomationElementArray::from_raw(raw) }))
        }
    }

    fn read_window_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }

    fn is_unsafe_for_bulk_subtree(hwnd: HWND) -> bool {
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        let overlay_mask = WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
        if (style & overlay_mask) == overlay_mask {
            return true;
        }
        read_window_class(hwnd).starts_with("SAL")
    }

    fn build_updated_cache_with_retry(
        element: &IUIAutomationElement,
        cache_req: &IUIAutomationCacheRequest,
    ) -> EngineResult<IUIAutomationElement> {
        let mut last_err = String::new();
        for attempt in 0..3u32 {
            match unsafe { element.BuildUpdatedCache(cache_req) } {
                Ok(cached) => return Ok(cached),
                Err(err) => {
                    last_err = err.to_string();
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(40));
                    }
                }
            }
        }
        Err(RemoteEngineError::Unavailable(format!(
            "UIA BuildUpdatedCache failed after 3 attempts: {last_err}"
        )))
    }

    pub fn list_windows(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
        let _dpi = ThreadDpiV2Guard::enter();

        struct EnumState {
            foreground: HWND,
            pid_filter: Option<u32>,
            windows: Vec<PlatformWindowRecord>,
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            if !unsafe { IsWindowVisible(hwnd).as_bool() } {
                return TRUE;
            }
            let state = unsafe { &mut *(lparam.0 as *mut EnumState) };
            let mut pid = 0u32;
            let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 {
                return TRUE;
            }
            if let Some(filter) = state.pid_filter {
                if pid != filter {
                    return TRUE;
                }
            }
            let title_len = unsafe { GetWindowTextLengthW(hwnd) };
            let title = if title_len > 0 {
                let mut buf = vec![0u16; (title_len as usize) + 1];
                let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
                String::from_utf16_lossy(&buf[..copied.max(0) as usize])
            } else {
                String::new()
            };
            let class_name = read_window_class(hwnd);
            let app_name = if class_name.is_empty() {
                format!("pid-{pid}")
            } else {
                class_name
            };
            let mut rect = RECT::default();
            let bounds = if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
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
                return TRUE;
            }
            let is_minimized = unsafe { IsIconic(hwnd).as_bool() };
            state.windows.push(PlatformWindowRecord {
                window_id: (hwnd.0 as usize as u64).max(1),
                pid,
                app_name,
                title,
                bounds,
                display_id: Some(0),
                scale_factor_x100: 100,
                is_focused: hwnd == state.foreground,
                is_minimized,
                is_visible: !is_minimized,
            });
            TRUE
        }

        let mut state = EnumState {
            foreground: unsafe { GetForegroundWindow() },
            pid_filter,
            windows: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_cb),
                LPARAM(&mut state as *mut EnumState as isize),
            );
        }
        if state.windows.is_empty() && pid_filter.is_none() {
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

    pub fn capture_window_ax_tree(
        pid: u32,
        window_id: u64,
        max_depth: u32,
    ) -> EngineResult<PlatformAxNode> {
        let _dpi = ThreadDpiV2Guard::enter();
        let automation = create_automation()?;
        let hwnd = resolve_target_hwnd(pid, Some(window_id))?;
        let max_depth = (max_depth as usize).clamp(1, 20);

        if is_unsafe_for_bulk_subtree(hwnd) {
            let shallow_req = build_cache_request(
                &automation,
                TreeScope(TreeScope_Element.0 | TreeScope_Children.0),
            )?;
            let uncached = unsafe { automation.ElementFromHandle(hwnd) }.map_err(|e| {
                RemoteEngineError::Unavailable(format!("UIA ElementFromHandle failed: {e}"))
            })?;
            let root_elem = build_updated_cache_with_retry(&uncached, &shallow_req)?;
            let mut visited = 0usize;
            return Ok(walk_shallow_level(
                &root_elem,
                &shallow_req,
                pid,
                "root".to_string(),
                0,
                0,
                max_depth.min(6),
                &mut visited,
            ));
        }

        let cache_req = build_cache_request(&automation, TreeScope_Subtree)?;
        let uncached = unsafe { automation.ElementFromHandle(hwnd) }.map_err(|e| {
            RemoteEngineError::Unavailable(format!("UIA ElementFromHandle failed: {e}"))
        })?;
        let root_elem = build_updated_cache_with_retry(&uncached, &cache_req)?;
        let mut visited = 0usize;
        let primary = walk_cached_subtree(
            &root_elem,
            pid,
            "root".to_string(),
            0,
            0,
            max_depth,
            &mut visited,
        );

        // CoreWindow UWP fallback: if ElementFromHandle yields an empty wrapper with no
        // actionable descendants, walk GetRootElement().FindAll(TreeScope_Children) filtered by PID.
        if !tree_has_actionable_nodes(&primary) {
            if let Some(fallback) =
                walk_root_by_pid(&automation, &cache_req, pid, window_id, max_depth)
            {
                if tree_has_actionable_nodes(&fallback) {
                    return Ok(fallback);
                }
            }
        }
        Ok(primary)
    }

    fn tree_has_actionable_nodes(node: &PlatformAxNode) -> bool {
        if node.ax_path != "root" && !node.actions.is_empty() {
            return true;
        }
        node.children.iter().any(tree_has_actionable_nodes)
    }

    fn walk_root_by_pid(
        automation: &IUIAutomation,
        cache_req: &IUIAutomationCacheRequest,
        target_pid: u32,
        window_id: u64,
        max_depth: usize,
    ) -> Option<PlatformAxNode> {
        let root = unsafe { automation.GetRootElement() }.ok()?;
        let true_cond = unsafe { automation.CreateTrueCondition() }.ok()?;
        let kids = unsafe { root.FindAll(TreeScope_Children, &true_cond) }.ok()?;
        let count = unsafe { kids.Length() }.ok()?;
        let mut visited = 0usize;
        let mut matched_children = Vec::new();

        for i in 0..count {
            let Ok(elem) = (unsafe { kids.GetElement(i) }) else {
                continue;
            };
            let elem_pid = match unsafe { elem.GetCurrentPropertyValue(UIA_ProcessIdPropertyId) } {
                Ok(v) if v.vt() == VT_I4 => unsafe { v.Anonymous.Anonymous.Anonymous.lVal as u32 },
                _ => continue,
            };
            if elem_pid != target_pid {
                continue;
            }
            let Ok(cached) = build_updated_cache_with_retry(&elem, cache_req) else {
                continue;
            };
            let prefix = format!("pidroot:{i}");
            matched_children.push(walk_cached_subtree(
                &cached,
                target_pid,
                prefix,
                1,
                1,
                max_depth,
                &mut visited,
            ));
        }

        if matched_children.is_empty() {
            return None;
        }
        if matched_children.len() == 1 {
            return matched_children.pop();
        }
        Some(PlatformAxNode {
            element_id: format!("win32-uia:{target_pid}:root"),
            ax_path: "root".to_string(),
            role: "Window".to_string(),
            name: Some(format!("Window 0x{window_id:x}")),
            value: None,
            enabled: Some(true),
            selected: None,
            focused: None,
            bounds: None,
            actions: vec!["focus".to_string()],
            custom_actions: Vec::new(),
            children: matched_children,
        })
    }

    fn walk_cached_subtree(
        element: &IUIAutomationElement,
        pid: u32,
        ax_path: String,
        raw_depth: usize,
        logical_depth: usize,
        max_depth: usize,
        visited: &mut usize,
    ) -> PlatformAxNode {
        *visited += 1;
        let mut node = project_cached_element(element, pid, &ax_path);
        let anonymous_wrapper = is_anonymous_wrapper(&node);
        let next_logical = if anonymous_wrapper {
            logical_depth
        } else {
            logical_depth + 1
        };
        if next_logical > max_depth || raw_depth >= MAX_RAW_DEPTH || *visited >= MAX_TREE_NODES {
            return node;
        }
        let Ok(Some(children)) = cached_children(element) else {
            return node;
        };
        let len = unsafe { children.Length() }.unwrap_or(0).max(0) as usize;
        for i in 0..len {
            if *visited >= MAX_TREE_NODES {
                break;
            }
            if let Ok(child) = unsafe { children.GetElement(i as i32) } {
                let child_path = if ax_path == "root" {
                    i.to_string()
                } else {
                    format!("{ax_path}.{i}")
                };
                node.children.push(walk_cached_subtree(
                    &child,
                    pid,
                    child_path,
                    raw_depth + 1,
                    next_logical,
                    max_depth,
                    visited,
                ));
            }
        }
        node
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_shallow_level(
        element: &IUIAutomationElement,
        shallow_req: &IUIAutomationCacheRequest,
        pid: u32,
        ax_path: String,
        raw_depth: usize,
        logical_depth: usize,
        max_depth: usize,
        visited: &mut usize,
    ) -> PlatformAxNode {
        *visited += 1;
        let mut node = project_cached_element(element, pid, &ax_path);
        let next_logical = if is_anonymous_wrapper(&node) {
            logical_depth
        } else {
            logical_depth + 1
        };
        if next_logical > max_depth || raw_depth >= MAX_RAW_DEPTH || *visited >= MAX_TREE_NODES {
            return node;
        }
        let Ok(Some(children)) = cached_children(element) else {
            return node;
        };
        let len = unsafe { children.Length() }.unwrap_or(0).max(0) as usize;
        for i in 0..len {
            if *visited >= MAX_TREE_NODES {
                break;
            }
            if let Ok(child) = unsafe { children.GetElement(i as i32) } {
                if let Ok(cached_child) = unsafe { child.BuildUpdatedCache(shallow_req) } {
                    let child_path = if ax_path == "root" {
                        i.to_string()
                    } else {
                        format!("{ax_path}.{i}")
                    };
                    node.children.push(walk_shallow_level(
                        &cached_child,
                        shallow_req,
                        pid,
                        child_path,
                        raw_depth + 1,
                        next_logical,
                        max_depth,
                        visited,
                    ));
                }
            }
        }
        node
    }

    fn is_anonymous_wrapper(node: &PlatformAxNode) -> bool {
        let blank = |s: Option<&str>| s.is_none_or(|v| v.trim().is_empty());
        matches!(node.role.as_str(), "Group" | "Pane" | "Custom")
            && node.actions.is_empty()
            && blank(node.name.as_deref())
            && blank(node.value.as_deref())
    }

    fn project_cached_element(
        element: &IUIAutomationElement,
        pid: u32,
        ax_path: &str,
    ) -> PlatformAxNode {
        let role = unsafe { element.CachedControlType() }
            .ok()
            .map(|ct| control_type_name(ct.0))
            .unwrap_or_else(|| "Unknown".to_string());
        let name = unsafe { element.CachedName() }
            .ok()
            .map(|b| b.to_string())
            .filter(|s| !s.trim().is_empty());
        let is_password =
            crate::platform_guards::uia_is_password_fail_closed(read_cached_is_password(element));
        let value = if is_password {
            None
        } else {
            read_cached_bstr(element, UIA_ValueValuePropertyId)
        };
        let enabled = read_cached_bool(element, UIA_IsEnabledPropertyId);
        let focused = read_cached_bool(element, UIA_HasKeyboardFocusPropertyId);
        let selected = read_cached_selected(element);
        let bounds = unsafe { element.CachedBoundingRectangle() }
            .ok()
            .filter(|r| r.right > r.left && r.bottom > r.top)
            .map(|r| [r.left, r.top, r.right - r.left, r.bottom - r.top]);
        let (actions, custom_actions) = detect_cached_actions(element, &role);

        PlatformAxNode {
            element_id: format!("win32-uia:{pid}:{ax_path}"),
            ax_path: ax_path.to_string(),
            role,
            name,
            value,
            enabled,
            selected,
            focused,
            bounds,
            actions,
            custom_actions,
            children: Vec::new(),
        }
    }

    fn read_cached_bstr(element: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<String> {
        let v = unsafe { element.GetCachedPropertyValue(prop) }.ok()?;
        if v.vt() == VT_BSTR {
            let s = unsafe { v.Anonymous.Anonymous.Anonymous.bstrVal.to_string() };
            if s.trim().is_empty() { None } else { Some(s) }
        } else {
            None
        }
    }

    fn variant_bool(v: &VARIANT) -> Option<bool> {
        if v.vt() == VT_BOOL {
            Some(unsafe { v.Anonymous.Anonymous.Anonymous.boolVal.as_bool() })
        } else {
            None
        }
    }

    fn read_cached_bool(element: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<bool> {
        let v = unsafe { element.GetCachedPropertyValue(prop) }.ok()?;
        variant_bool(&v)
    }

    fn read_cached_is_password(element: &IUIAutomationElement) -> Option<bool> {
        let v = unsafe { element.GetCachedPropertyValueEx(UIA_IsPasswordPropertyId, TRUE.as_bool()) }
            .ok()?;
        variant_bool(&v)
    }

    fn read_cached_selected(element: &IUIAutomationElement) -> Option<bool> {
        if let Ok(pat) = unsafe { element.GetCachedPattern(UIA_TogglePatternId) } {
            if let Ok(toggle) = pat.cast::<IUIAutomationTogglePattern>() {
                return match unsafe { toggle.CachedToggleState() } {
                    Ok(st) if st == ToggleState_On => Some(true),
                    Ok(st) if st == ToggleState_Off => Some(false),
                    _ => None,
                };
            }
        }
        if let Ok(pat) = unsafe { element.GetCachedPattern(UIA_SelectionItemPatternId) } {
            if let Ok(sel) = pat.cast::<IUIAutomationSelectionItemPattern>() {
                return unsafe { sel.CachedIsSelected() }
                    .ok()
                    .map(|b| b.as_bool());
            }
        }
        None
    }

    fn detect_cached_actions(
        element: &IUIAutomationElement,
        role: &str,
    ) -> (Vec<String>, Vec<String>) {
        let mut actions = Vec::new();
        let mut custom = Vec::new();
        let push_unique = |list: &mut Vec<String>, name: &str| {
            if !list.iter().any(|existing| existing == name) {
                list.push(name.to_string());
            }
        };
        if unsafe { element.GetCachedPattern(UIA_InvokePatternId) }.is_ok() {
            push_unique(&mut actions, "press");
        }
        if unsafe { element.GetCachedPattern(UIA_TogglePatternId) }.is_ok() {
            push_unique(&mut actions, "toggle");
        }
        if unsafe { element.GetCachedPattern(UIA_SelectionItemPatternId) }.is_ok() {
            push_unique(&mut actions, "select");
        }
        if unsafe { element.GetCachedPattern(UIA_ExpandCollapsePatternId) }.is_ok() {
            push_unique(&mut custom, "expand");
            push_unique(&mut custom, "collapse");
        }
        if unsafe { element.GetCachedPattern(UIA_ValuePatternId) }.is_ok()
            || unsafe { element.GetCachedPattern(UIA_RangeValuePatternId) }.is_ok()
        {
            push_unique(&mut actions, "set_value");
        }
        if unsafe { element.GetCachedPattern(UIA_ScrollItemPatternId) }.is_ok() {
            push_unique(&mut custom, "scroll_into_view");
        }
        if unsafe { element.GetCachedPattern(UIA_ScrollPatternId) }.is_ok() {
            push_unique(&mut custom, "scroll");
        }
        if actions.is_empty() && role == "MenuItem" {
            push_unique(&mut actions, "press");
        }
        if !actions.is_empty() || matches!(role, "Window" | "Edit" | "Document" | "ComboBox") {
            push_unique(&mut actions, "focus");
        }
        (actions, custom)
    }

    fn control_type_name(id: i32) -> String {
        match id {
            50000 => "Button",
            50001 => "Calendar",
            50002 => "CheckBox",
            50003 => "ComboBox",
            50004 => "Edit",
            50005 => "Hyperlink",
            50006 => "Image",
            50007 => "ListItem",
            50008 => "List",
            50009 => "Menu",
            50010 => "MenuBar",
            50011 => "MenuItem",
            50012 => "ProgressBar",
            50013 => "RadioButton",
            50014 => "ScrollBar",
            50015 => "Slider",
            50016 => "Spinner",
            50017 => "StatusBar",
            50018 => "Tab",
            50019 => "TabItem",
            50020 => "Text",
            50021 => "ToolBar",
            50022 => "ToolTip",
            50023 => "Tree",
            50024 => "TreeItem",
            50025 => "Custom",
            50026 => "Group",
            50027 => "Thumb",
            50028 => "DataGrid",
            50029 => "DataItem",
            50030 => "Document",
            50031 => "SplitButton",
            50032 => "Window",
            50033 => "Pane",
            50034 => "Header",
            50035 => "HeaderItem",
            50036 => "Table",
            50037 => "TitleBar",
            50038 => "Separator",
            50039 => "SemanticZoom",
            50040 => "AppBar",
            _ => "Unknown",
        }
        .to_string()
    }

    fn resolve_target_hwnd(target_pid: u32, window_id: Option<u64>) -> EngineResult<HWND> {
        if let Some(wid) = window_id.filter(|&id| id > 0) {
            let hwnd = HWND(wid as usize as *mut c_void);
            if unsafe { IsWindow(Some(hwnd)).as_bool() } {
                return Ok(hwnd);
            }
            return Err(RemoteEngineError::NotFound(format!(
                "[window_not_found] window 0x{wid:x} no longer exists"
            )));
        }
        let wins = list_windows(Some(target_pid))?;
        let chosen = wins
            .iter()
            .find(|w| w.is_focused)
            .or_else(|| wins.first())
            .ok_or_else(|| {
                RemoteEngineError::NotFound(format!(
                    "[window_not_found] no visible window found for pid {target_pid}"
                ))
            })?;
        Ok(HWND(chosen.window_id as usize as *mut c_void))
    }

    fn resolve_element_by_path(
        automation: &IUIAutomation,
        hwnd: HWND,
        path: &str,
    ) -> EngineResult<IUIAutomationElement> {
        let walker = unsafe { automation.ControlViewWalker() }.map_err(|e| {
            RemoteEngineError::Unavailable(format!("ControlViewWalker failed: {e}"))
        })?;

        let (mut current, rest_segments): (IUIAutomationElement, Vec<&str>) =
            if let Some(rest) = path.strip_prefix("pidroot:") {
                let mut parts = rest.split('.');
                let root_idx: i32 = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| {
                        RemoteEngineError::InvalidArgument(format!("invalid pidroot UIA path '{path}'"))
                    })?;
                let desktop_root = unsafe { automation.GetRootElement() }.map_err(|e| {
                    RemoteEngineError::Unavailable(format!("GetRootElement failed: {e}"))
                })?;
                let true_cond = unsafe { automation.CreateTrueCondition() }.map_err(|e| {
                    RemoteEngineError::Unavailable(format!("CreateTrueCondition failed: {e}"))
                })?;
                let kids = unsafe { desktop_root.FindAll(TreeScope_Children, &true_cond) }
                    .map_err(|e| RemoteEngineError::Unavailable(format!("FindAll failed: {e}")))?;
                let elem = unsafe { kids.GetElement(root_idx) }.map_err(|_| {
                    RemoteEngineError::NotFound(format!("UIA pidroot child {root_idx} disappeared"))
                })?;
                (elem, parts.collect())
            } else {
                let root = unsafe { automation.ElementFromHandle(hwnd) }.map_err(|e| {
                    RemoteEngineError::Unavailable(format!("ElementFromHandle failed: {e}"))
                })?;
                if path == "root" || path.is_empty() {
                    return Ok(root);
                }
                (root, path.split('.').collect())
            };

        for seg in rest_segments {
            if seg.is_empty() {
                continue;
            }
            let target_idx: usize = seg.parse().map_err(|_| {
                RemoteEngineError::InvalidArgument(format!("invalid UIA child index '{seg}'"))
            })?;
            let mut child = unsafe { walker.GetFirstChildElement(&current) }.map_err(|_| {
                RemoteEngineError::NotFound(format!(
                    "UIA element disappeared before child segment '{seg}'"
                ))
            })?;
            for _ in 0..target_idx {
                child = unsafe { walker.GetNextSiblingElement(&child) }.map_err(|_| {
                    RemoteEngineError::NotFound(format!(
                        "UIA child index {target_idx} out of bounds in path '{path}'"
                    ))
                })?;
            }
            current = child;
        }
        Ok(current)
    }

    fn execute_uia_pattern(
        element: &IUIAutomationElement,
        host_hwnd: HWND,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let norm = action.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "UIA action must not be empty".to_string(),
            ));
        }
        if unsafe { element.CurrentIsEnabled() }.is_ok_and(|enabled| !enabled.as_bool()) {
            return Err(RemoteEngineError::Unavailable(
                "target UIA element is disabled".to_string(),
            ));
        }

        run_with_focus_shield(host_hwnd, || match norm.as_str() {
            "press" | "click" | "invoke" | "confirm" => {
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_InvokePatternId) } {
                    if let Ok(invoke) = pat.cast::<IUIAutomationInvokePattern>() {
                        return unsafe { invoke.Invoke() }.map_err(|e| {
                            RemoteEngineError::Other(format!("UIA InvokePattern.Invoke failed: {e}"))
                        });
                    }
                }
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_TogglePatternId) } {
                    if let Ok(toggle) = pat.cast::<IUIAutomationTogglePattern>() {
                        return unsafe { toggle.Toggle() }.map_err(|e| {
                            RemoteEngineError::Other(format!("UIA TogglePattern.Toggle failed: {e}"))
                        });
                    }
                }
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_SelectionItemPatternId) } {
                    if let Ok(sel) = pat.cast::<IUIAutomationSelectionItemPattern>() {
                        return unsafe { sel.Select() }.map_err(|e| {
                            RemoteEngineError::Other(format!(
                                "UIA SelectionItemPattern.Select failed: {e}"
                            ))
                        });
                    }
                }
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_ExpandCollapsePatternId) } {
                    if let Ok(exp) = pat.cast::<IUIAutomationExpandCollapsePattern>() {
                        return unsafe { exp.Expand() }.map_err(|e| {
                            RemoteEngineError::Other(format!(
                                "UIA ExpandCollapsePattern.Expand failed: {e}"
                            ))
                        });
                    }
                }
                if let Ok(ct) = unsafe { element.CurrentControlType() } {
                    if ct == UIA_EditControlTypeId && unsafe { element.SetFocus() }.is_ok() {
                        return Ok(());
                    }
                }
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_LegacyIAccessiblePatternId) }
                {
                    if let Ok(legacy) = pat.cast::<IUIAutomationLegacyIAccessiblePattern>() {
                        return unsafe { legacy.DoDefaultAction() }.map_err(|e| {
                            RemoteEngineError::Other(format!(
                                "UIA LegacyIAccessible.DoDefaultAction failed: {e}"
                            ))
                        });
                    }
                }
                Err(RemoteEngineError::Unavailable(
                    "target UIA element exposes no Invoke/Toggle/SelectionItem/ExpandCollapse/SetFocus/LegacyIAccessible pattern"
                        .to_string(),
                ))
            }
            "toggle" => {
                let pat = unsafe { element.GetCurrentPattern(UIA_TogglePatternId) }.map_err(|_| {
                    RemoteEngineError::Unavailable(
                        "target UIA element does not support TogglePattern".to_string(),
                    )
                })?;
                let toggle = pat.cast::<IUIAutomationTogglePattern>().map_err(|e| {
                    RemoteEngineError::Other(format!("TogglePattern cast failed: {e}"))
                })?;
                unsafe { toggle.Toggle() }.map_err(|e| {
                    RemoteEngineError::Other(format!("UIA TogglePattern.Toggle failed: {e}"))
                })
            }
            "select" => {
                let pat = unsafe { element.GetCurrentPattern(UIA_SelectionItemPatternId) }
                    .map_err(|_| {
                        RemoteEngineError::Unavailable(
                            "target UIA element does not support SelectionItemPattern".to_string(),
                        )
                    })?;
                let sel = pat.cast::<IUIAutomationSelectionItemPattern>().map_err(|e| {
                    RemoteEngineError::Other(format!("SelectionItemPattern cast failed: {e}"))
                })?;
                unsafe { sel.Select() }.map_err(|e| {
                    RemoteEngineError::Other(format!("UIA SelectionItemPattern.Select failed: {e}"))
                })
            }
            "expand" => {
                let pat = unsafe { element.GetCurrentPattern(UIA_ExpandCollapsePatternId) }
                    .map_err(|_| {
                        RemoteEngineError::Unavailable(
                            "target UIA element does not support ExpandCollapsePattern".to_string(),
                        )
                    })?;
                let exp = pat.cast::<IUIAutomationExpandCollapsePattern>().map_err(|e| {
                    RemoteEngineError::Other(format!("ExpandCollapsePattern cast failed: {e}"))
                })?;
                unsafe { exp.Expand() }.map_err(|e| {
                    RemoteEngineError::Other(format!("UIA ExpandCollapsePattern.Expand failed: {e}"))
                })
            }
            "collapse" => {
                let pat = unsafe { element.GetCurrentPattern(UIA_ExpandCollapsePatternId) }
                    .map_err(|_| {
                        RemoteEngineError::Unavailable(
                            "target UIA element does not support ExpandCollapsePattern".to_string(),
                        )
                    })?;
                let exp = pat.cast::<IUIAutomationExpandCollapsePattern>().map_err(|e| {
                    RemoteEngineError::Other(format!("ExpandCollapsePattern cast failed: {e}"))
                })?;
                unsafe { exp.Collapse() }.map_err(|e| {
                    RemoteEngineError::Other(format!(
                        "UIA ExpandCollapsePattern.Collapse failed: {e}"
                    ))
                })
            }
            "set_value" | "type" | "type_text" => {
                let val_str = value.unwrap_or("");
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_ValuePatternId) } {
                    if let Ok(vp) = pat.cast::<IUIAutomationValuePattern>() {
                        let bstr = BSTR::from(val_str);
                        return unsafe { vp.SetValue(&bstr) }.map_err(|e| {
                            RemoteEngineError::Other(format!(
                                "UIA ValuePattern.SetValue failed: {e}"
                            ))
                        });
                    }
                }
                if let Ok(num) = val_str.trim().parse::<f64>() {
                    if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_RangeValuePatternId) } {
                        if let Ok(rvp) = pat.cast::<IUIAutomationRangeValuePattern>() {
                            return unsafe { rvp.SetValue(num) }.map_err(|e| {
                                RemoteEngineError::Other(format!(
                                    "UIA RangeValuePattern.SetValue failed: {e}"
                                ))
                            });
                        }
                    }
                }
                Err(RemoteEngineError::Unavailable(
                    "target UIA element does not support ValuePattern or RangeValuePattern"
                        .to_string(),
                ))
            }
            "scroll_into_view" => {
                let pat = unsafe { element.GetCurrentPattern(UIA_ScrollItemPatternId) }.map_err(
                    |_| {
                        RemoteEngineError::Unavailable(
                            "target UIA element does not support ScrollItemPattern".to_string(),
                        )
                    },
                )?;
                let item = pat.cast::<IUIAutomationScrollItemPattern>().map_err(|e| {
                    RemoteEngineError::Other(format!("ScrollItemPattern cast failed: {e}"))
                })?;
                unsafe { item.ScrollIntoView() }.map_err(|e| {
                    RemoteEngineError::Other(format!(
                        "UIA ScrollItemPattern.ScrollIntoView failed: {e}"
                    ))
                })
            }
            "scroll" | "scroll_down" | "scroll_up" | "scroll_left" | "scroll_right" => {
                if let Ok(pat) = unsafe { element.GetCurrentPattern(UIA_ScrollItemPatternId) } {
                    if let Ok(item) = pat.cast::<IUIAutomationScrollItemPattern>() {
                        if norm == "scroll" && value.is_none() {
                            return unsafe { item.ScrollIntoView() }.map_err(|e| {
                                RemoteEngineError::Other(format!(
                                    "UIA ScrollItemPattern.ScrollIntoView failed: {e}"
                                ))
                            });
                        }
                    }
                }
                let pat = unsafe { element.GetCurrentPattern(UIA_ScrollPatternId) }.map_err(|_| {
                    RemoteEngineError::Unavailable(
                        "target UIA element does not support ScrollPattern".to_string(),
                    )
                })?;
                let sp = pat.cast::<IUIAutomationScrollPattern>().map_err(|e| {
                    RemoteEngineError::Other(format!("ScrollPattern cast failed: {e}"))
                })?;
                let dir = value.unwrap_or(norm.as_str()).trim().to_ascii_lowercase();
                let (h_amt, v_amt) = match dir.as_str() {
                    "up" | "scroll_up" => (ScrollAmount_NoAmount, ScrollAmount_LargeDecrement),
                    "left" | "scroll_left" => (ScrollAmount_LargeDecrement, ScrollAmount_NoAmount),
                    "right" | "scroll_right" => (ScrollAmount_LargeIncrement, ScrollAmount_NoAmount),
                    _ => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement),
                };
                unsafe { sp.Scroll(h_amt, v_amt) }.map_err(|e| {
                    RemoteEngineError::Other(format!("UIA ScrollPattern.Scroll failed: {e}"))
                })
            }
            "focus" => unsafe { element.SetFocus() }
                .map_err(|e| RemoteEngineError::Other(format!("UIA SetFocus failed: {e}"))),
            other => Err(RemoteEngineError::InvalidArgument(format!(
                "unsupported Windows UIA semantic action '{other}'"
            ))),
        })
    }

    pub fn perform_ax_path_action_for_window(
        target_pid: u32,
        window_id: Option<u64>,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let _dpi = ThreadDpiV2Guard::enter();
        let automation = create_automation()?;
        let hwnd = resolve_target_hwnd(target_pid, window_id)?;
        let elem = resolve_element_by_path(&automation, hwnd, path)?;
        execute_uia_pattern(&elem, hwnd, action, value)
    }

    fn is_coord_independent_control(elem: &IUIAutomationElement, action: &str) -> bool {
        let Ok(ct) = (unsafe { elem.CurrentControlType() }) else {
            return false;
        };
        if matches!(action, "set_value" | "type" | "type_text") {
            return ct == UIA_EditControlTypeId;
        }
        matches!(
            ct,
            UIA_ButtonControlTypeId
                | UIA_MenuItemControlTypeId
                | UIA_HyperlinkControlTypeId
                | UIA_TabItemControlTypeId
                | UIA_ListItemControlTypeId
                | UIA_CheckBoxControlTypeId
                | UIA_RadioButtonControlTypeId
                | UIA_SplitButtonControlTypeId
                | UIA_TreeItemControlTypeId
        )
    }

    fn element_supports_action(elem: &IUIAutomationElement, action: &str) -> bool {
        match action {
            "press" | "click" | "invoke" => {
                unsafe { elem.GetCurrentPattern(UIA_InvokePatternId) }.is_ok()
                    || unsafe { elem.GetCurrentPattern(UIA_TogglePatternId) }.is_ok()
                    || unsafe { elem.GetCurrentPattern(UIA_SelectionItemPatternId) }.is_ok()
                    || unsafe { elem.GetCurrentPattern(UIA_ExpandCollapsePatternId) }.is_ok()
            }
            "toggle" => unsafe { elem.GetCurrentPattern(UIA_TogglePatternId) }.is_ok(),
            "select" => unsafe { elem.GetCurrentPattern(UIA_SelectionItemPatternId) }.is_ok(),
            "expand" | "collapse" => {
                unsafe { elem.GetCurrentPattern(UIA_ExpandCollapsePatternId) }.is_ok()
            }
            "set_value" | "type" | "type_text" => {
                unsafe { elem.GetCurrentPattern(UIA_ValuePatternId) }.is_ok()
                    || unsafe { elem.GetCurrentPattern(UIA_RangeValuePatternId) }.is_ok()
            }
            _ => false,
        }
    }

    /// Background PX -> UIA hit-test promotion. Tries `ElementFromPoint` first for unoccluded
    /// O(1) hits, then falls back to window-rooted `TreeScope_Subtree` bounding-rect search so
    /// occluded and UWP (`ApplicationFrameHost`) windows still execute background UIA patterns.
    pub fn hit_test_and_perform_background(
        target_pid: u32,
        window_id: u64,
        screen_x: i32,
        screen_y: i32,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<bool> {
        let norm = action.trim().to_ascii_lowercase();
        if !matches!(
            norm.as_str(),
            "press" | "click" | "invoke" | "toggle" | "select" | "expand" | "collapse" | "set_value"
        ) {
            return Ok(false);
        }
        let _dpi = ThreadDpiV2Guard::enter();
        let automation = create_automation()?;
        let hwnd = resolve_target_hwnd(target_pid, Some(window_id))?;

        let elem_pid_of = |el: &IUIAutomationElement| -> u32 {
            match unsafe { el.GetCurrentPropertyValue(UIA_ProcessIdPropertyId) } {
                Ok(v) if v.vt() == VT_I4 => unsafe { v.Anonymous.Anonymous.Anonymous.lVal as u32 },
                _ => 0,
            }
        };

        // Fast path: desktop ElementFromPoint when point directly hits target PID.
        if let Ok(hit) = unsafe { automation.ElementFromPoint(POINT { x: screen_x, y: screen_y }) }
        {
            let hit_pid = elem_pid_of(&hit);
            if hit_pid == target_pid || is_xaml_host_hwnd(hwnd) {
                let walker = unsafe { automation.ControlViewWalker() }.ok();
                let mut candidate = hit;
                for _ in 0..4 {
                    let cand_pid = elem_pid_of(&candidate);
                    if cand_pid == target_pid
                        && is_coord_independent_control(&candidate, &norm)
                        && element_supports_action(&candidate, &norm)
                    {
                        if execute_uia_pattern(&candidate, hwnd, &norm, value).is_ok() {
                            return Ok(true);
                        }
                        break;
                    }
                    let Some(ref w) = walker else { break };
                    let Ok(parent) = (unsafe { w.GetParentElement(&candidate) }) else {
                        break;
                    };
                    candidate = parent;
                }
            }
        }

        // Occluded / UWP fallback: scan target window's own UIA subtree for smallest containing control.
        if is_unsafe_for_bulk_subtree(hwnd) {
            return Ok(false);
        }
        let Ok(root) = (unsafe { automation.ElementFromHandle(hwnd) }) else {
            return Ok(false);
        };
        let Ok(true_cond) = (unsafe { automation.CreateTrueCondition() }) else {
            return Ok(false);
        };
        let Ok(all) = (unsafe { root.FindAll(TreeScope_Subtree, &true_cond) }) else {
            return Ok(false);
        };
        let count = unsafe { all.Length() }.unwrap_or(0).clamp(0, 1500);
        let mut best: Option<(i64, IUIAutomationElement)> = None;
        for i in 0..count {
            let Ok(el) = (unsafe { all.GetElement(i) }) else {
                continue;
            };
            let Ok(rect) = (unsafe { el.CurrentBoundingRectangle() }) else {
                continue;
            };
            if screen_x < rect.left
                || screen_x >= rect.right
                || screen_y < rect.top
                || screen_y >= rect.bottom
            {
                continue;
            }
            if !is_coord_independent_control(&el, &norm) || !element_supports_action(&el, &norm) {
                continue;
            }
            let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
            if area > 0 && best.as_ref().is_none_or(|(best_area, _)| area < *best_area) {
                best = Some((area, el));
            }
        }
        if let Some((_, elem)) = best {
            if execute_uia_pattern(&elem, hwnd, &norm, value).is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ── Read-Only Point Inspection Beneath Fabushi Overlay ─────────────────────

    struct MonitorScaleEntry {
        phys_rect: RECT,
        scale: f64,
    }

    fn logical_point_to_physical(screen_x: f64, screen_y: f64) -> (i32, i32, f32) {
        unsafe extern "system" fn collect_monitors(
            monitor: HMONITOR,
            _hdc: HDC,
            rect: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let entries = unsafe { &mut *(data.0 as *mut Vec<MonitorScaleEntry>) };
            if let Some(r) = unsafe { rect.as_ref() } {
                let mut dpi_x = 96u32;
                let mut dpi_y = 96u32;
                let scale = if unsafe {
                    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
                }
                .is_ok()
                    && dpi_x > 0
                {
                    (f64::from(dpi_x) / 96.0).clamp(1.0, 4.0)
                } else {
                    1.0
                };
                entries.push(MonitorScaleEntry {
                    phys_rect: *r,
                    scale,
                });
            }
            TRUE
        }

        let mut monitors: Vec<MonitorScaleEntry> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(collect_monitors),
                LPARAM(&mut monitors as *mut Vec<MonitorScaleEntry> as isize),
            );
        }

        let scale = monitors
            .iter()
            .find(|m| {
                let logical = [
                    (f64::from(m.phys_rect.left) / m.scale) as f32,
                    (f64::from(m.phys_rect.top) / m.scale) as f32,
                    (f64::from(m.phys_rect.right - m.phys_rect.left) / m.scale) as f32,
                    (f64::from(m.phys_rect.bottom - m.phys_rect.top) / m.scale) as f32,
                ];
                point_in_bounds(logical, screen_x, screen_y)
            })
            .or_else(|| monitors.first())
            .map(|m| m.scale)
            .unwrap_or(1.0);

        let phys_x = (screen_x * scale).round() as i32;
        let phys_y = (screen_y * scale).round() as i32;
        (phys_x, phys_y, scale as f32)
    }

    fn phys_rect_to_logical(rect: RECT, scale: f32) -> Option<[f32; 4]> {
        let s = if scale.is_finite() && scale > 0.1 {
            scale
        } else {
            1.0
        };
        normalize_bounds_f32([
            rect.left as f32 / s,
            rect.top as f32 / s,
            (rect.right - rect.left) as f32 / s,
            (rect.bottom - rect.top) as f32 / s,
        ])
    }

    fn window_visual_rect(hwnd: HWND) -> Option<RECT> {
        let mut dwm = RECT::default();
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut dwm as *mut RECT).cast::<c_void>(),
                std::mem::size_of::<RECT>() as u32,
            )
        }
        .is_ok()
            && dwm.right > dwm.left
            && dwm.bottom > dwm.top
        {
            return Some(dwm);
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            Some(rect)
        } else {
            None
        }
    }

    fn window_is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked: u32 = 0;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        }
        .is_ok()
            && cloaked != 0
    }

    fn query_process_exe_names(pid: u32) -> Option<(String, String)> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .is_ok();
        unsafe {
            let _ = CloseHandle(handle);
        }
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let exe_name = full
            .rsplit(['\\', '/'])
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        let app_stem = exe_name
            .strip_suffix(".exe")
            .or_else(|| exe_name.strip_suffix(".EXE"))
            .unwrap_or(&exe_name)
            .to_string();
        Some((app_stem, exe_name))
    }

    struct TopmostWin32Window {
        hwnd: HWND,
        pid: u32,
        title: String,
        class_name: String,
        rect: RECT,
    }

    fn find_topmost_window_at_phys_point(
        phys_x: i32,
        phys_y: i32,
        exclude_pid: u32,
    ) -> Option<TopmostWin32Window> {
        struct SearchState {
            phys_x: i32,
            phys_y: i32,
            exclude_pid: u32,
            found: Option<TopmostWin32Window>,
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            if !unsafe { IsWindowVisible(hwnd).as_bool() } || unsafe { IsIconic(hwnd).as_bool() } {
                return TRUE;
            }
            let state = unsafe { &mut *(lparam.0 as *mut SearchState) };
            let mut pid = 0u32;
            let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 || pid == state.exclude_pid {
                return TRUE;
            }
            if window_is_cloaked(hwnd) {
                return TRUE;
            }
            let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
            let is_click_through_overlay =
                (ex_style & WS_EX_LAYERED.0) != 0 && (ex_style & WS_EX_TRANSPARENT_BIT) != 0;
            let is_tool_overlay =
                (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_NOACTIVATE.0) != 0;
            if is_click_through_overlay || is_tool_overlay {
                return TRUE;
            }

            let Some(rect) = window_visual_rect(hwnd) else {
                return TRUE;
            };
            if state.phys_x < rect.left
                || state.phys_x >= rect.right
                || state.phys_y < rect.top
                || state.phys_y >= rect.bottom
            {
                return TRUE;
            }

            let class_name = read_window_class(hwnd);
            if matches!(class_name.as_str(), "Progman" | "WorkerW") {
                return TRUE;
            }

            let title_len = unsafe { GetWindowTextLengthW(hwnd) };
            let title = if title_len > 0 {
                let mut buf = vec![0u16; (title_len as usize) + 1];
                let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
                String::from_utf16_lossy(&buf[..copied.max(0) as usize])
            } else {
                String::new()
            };
            if title.is_empty() && (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return TRUE;
            }

            state.found = Some(TopmostWin32Window {
                hwnd,
                pid,
                title,
                class_name,
                rect,
            });
            FALSE
        }

        let mut state = SearchState {
            phys_x,
            phys_y,
            exclude_pid,
            found: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_cb),
                LPARAM(&mut state as *mut SearchState as isize),
            );
        }
        state.found
    }

    fn build_point_inspect_cache_request(
        automation: &IUIAutomation,
    ) -> EngineResult<IUIAutomationCacheRequest> {
        let req = unsafe { automation.CreateCacheRequest() }.map_err(|e| {
            RemoteEngineError::Unavailable(format!("CreateCacheRequest failed: {e}"))
        })?;
        for prop in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_ValueValuePropertyId,
            UIA_HelpTextPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            let _ = unsafe { req.AddProperty(prop) };
        }
        let _ = unsafe { req.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0)) };
        if let Ok(cond) = unsafe { automation.ControlViewCondition() } {
            let _ = unsafe { req.SetTreeFilter(&cond) };
        }
        Ok(req)
    }

    struct UiaTrailNode {
        role: String,
        name: String,
        value: String,
        help_text: String,
        bounds: [f32; 4],
    }

    fn extract_cached_trail_node(
        element: &IUIAutomationElement,
        scale: f32,
        fallback_bounds: [f32; 4],
    ) -> UiaTrailNode {
        let role = unsafe { element.CachedControlType() }
            .ok()
            .map(|ct| control_type_name(ct.0))
            .unwrap_or_else(|| "Unknown".to_string());
        let name = unsafe { element.CachedName() }
            .ok()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let is_password =
            crate::platform_guards::uia_is_password_fail_closed(read_cached_is_password(element));
        let value = if is_password {
            String::new()
        } else {
            read_cached_bstr(element, UIA_ValueValuePropertyId).unwrap_or_default()
        };
        let help_text = read_cached_bstr(element, UIA_HelpTextPropertyId).unwrap_or_default();
        let bounds = unsafe { element.CachedBoundingRectangle() }
            .ok()
            .and_then(|r| phys_rect_to_logical(r, scale))
            .unwrap_or(fallback_bounds);
        UiaTrailNode {
            role,
            name,
            value,
            help_text,
            bounds,
        }
    }

    /// Inspects the UI element at logical screen coordinates `(screen_x, screen_y)` beneath
    /// Fabushi's overlay by enumerating top-level Win32 windows in Z-order (skipping
    /// `exclude_pid`) and performing a bounded cached UIA child descent rooted at that `HWND`.
    pub fn inspect_element_at_point(
        screen_x: f64,
        screen_y: f64,
        exclude_pid: u32,
    ) -> Option<PointInspectResult> {
        let _dpi = ThreadDpiV2Guard::enter();
        let deadline = Instant::now() + POINT_INSPECT_BUDGET;
        let (phys_x, phys_y, scale) = logical_point_to_physical(screen_x, screen_y);
        let win = find_topmost_window_at_phys_point(phys_x, phys_y, exclude_pid)?;
        let window_bounds = phys_rect_to_logical(win.rect, scale)?;
        let window_id = Some((win.hwnd.0 as usize as u64).max(1));

        let (app_name, process_or_bundle) = query_process_exe_names(win.pid).unwrap_or_else(|| {
            let fallback = if win.class_name.is_empty() {
                format!("pid-{}", win.pid)
            } else {
                win.class_name.clone()
            };
            (fallback.clone(), fallback)
        });

        let fallback = |ax_available: bool| {
            fallback_window_result(
                app_name.clone(),
                process_or_bundle.clone(),
                win.pid,
                window_id,
                win.title.clone(),
                window_bounds,
                ax_available,
            )
        };

        if Instant::now() >= deadline {
            return Some(fallback(true));
        }

        let Ok(automation) = create_automation() else {
            return Some(fallback(false));
        };
        let Ok(cache_req) = build_point_inspect_cache_request(&automation) else {
            return Some(fallback(false));
        };
        let Ok(root_uncached) = (unsafe { automation.ElementFromHandle(win.hwnd) }) else {
            return Some(fallback(true));
        };
        let Ok(mut current) = (unsafe { root_uncached.BuildUpdatedCache(&cache_req) }) else {
            return Some(fallback(true));
        };

        let mut trail: Vec<UiaTrailNode> = Vec::with_capacity(MAX_POINT_INSPECT_DEPTH);
        for depth in 0..MAX_POINT_INSPECT_DEPTH {
            let node = extract_cached_trail_node(&current, scale, window_bounds);
            let prev_bounds = node.bounds;
            trail.push(node);

            if depth + 1 >= MAX_POINT_INSPECT_DEPTH || Instant::now() >= deadline {
                break;
            }
            let Ok(Some(children)) = cached_children(&current) else {
                break;
            };
            let count = unsafe { children.Length() }.unwrap_or(0).clamp(0, 256);
            let mut best_child: Option<(i64, IUIAutomationElement)> = None;
            for i in 0..count {
                if Instant::now() >= deadline {
                    break;
                }
                let Ok(child) = (unsafe { children.GetElement(i) }) else {
                    continue;
                };
                if read_cached_bool(&child, UIA_IsOffscreenPropertyId) == Some(true) {
                    continue;
                }
                let Ok(rect) = (unsafe { child.CachedBoundingRectangle() }) else {
                    continue;
                };
                if rect.right <= rect.left || rect.bottom <= rect.top {
                    continue;
                }
                if phys_x < rect.left
                    || phys_x >= rect.right
                    || phys_y < rect.top
                    || phys_y >= rect.bottom
                {
                    continue;
                }
                let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
                if area > 0 && best_child.as_ref().is_none_or(|(best_area, _)| area <= *best_area) {
                    best_child = Some((area, child));
                }
            }

            let Some((_, next_child)) = best_child else {
                break;
            };
            if Instant::now() >= deadline {
                trail.push(extract_cached_trail_node(&next_child, scale, prev_bounds));
                break;
            }
            match unsafe { next_child.BuildUpdatedCache(&cache_req) } {
                Ok(cached_next) => current = cached_next,
                Err(_) => {
                    trail.push(extract_cached_trail_node(&next_child, scale, prev_bounds));
                    break;
                }
            }
        }

        let Some(leaf) = trail.last() else {
            return Some(fallback(true));
        };

        let mut browser_url = sanitize_browser_url(&leaf.value)
            .or_else(|| sanitize_browser_url(&leaf.name));

        let mut snippet = [&leaf.name, &leaf.value, &leaf.help_text]
            .iter()
            .map(|s| sanitize_snippet(s, MAX_SNIPPET_CHARS))
            .find(|s| !s.is_empty())
            .unwrap_or_default();

        let mut ax_text = compose_ax_text(
            &[
                ("name", leaf.name.as_str()),
                ("value", leaf.value.as_str()),
                ("help", leaf.help_text.as_str()),
            ],
            MAX_AX_TEXT_BYTES,
        );

        let mut ancestors: Vec<PointInspectAncestor> = Vec::new();
        let mut last_bounds = leaf.bounds;
        for anc in trail[..trail.len().saturating_sub(1)].iter().rev() {
            if browser_url.is_none() {
                browser_url = sanitize_browser_url(&anc.value)
                    .or_else(|| sanitize_browser_url(&anc.name));
            }
            let anc_snippet = [&anc.name, &anc.value, &anc.help_text]
                .iter()
                .map(|s| sanitize_snippet(s, MAX_SNIPPET_CHARS))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            if snippet.is_empty() && !anc_snippet.is_empty() {
                snippet = anc_snippet.clone();
            }
            if ax_text.is_empty() && !anc_snippet.is_empty() {
                ax_text = anc_snippet.clone();
            }
            if ancestors.len() < MAX_ANCESTORS && is_distinct_larger_ancestor(anc.bounds, last_bounds) {
                ancestors.push(PointInspectAncestor {
                    role: anc.role.clone(),
                    snippet: anc_snippet,
                    bounds: anc.bounds,
                });
                last_bounds = anc.bounds;
            }
        }

        let clean_window_title = sanitize_snippet(&win.title, MAX_SNIPPET_CHARS);
        if ancestors.len() < MAX_ANCESTORS
            && is_distinct_larger_ancestor(window_bounds, last_bounds)
        {
            ancestors.push(PointInspectAncestor {
                role: "Window".to_string(),
                snippet: clean_window_title.clone(),
                bounds: window_bounds,
            });
        }
        if snippet.is_empty() {
            snippet = if clean_window_title.is_empty() {
                sanitize_snippet(&app_name, MAX_SNIPPET_CHARS)
            } else {
                clean_window_title.clone()
            };
        }
        if ax_text.is_empty() {
            ax_text = clean_window_title.clone();
        }

        Some(PointInspectResult {
            app_name,
            process_or_bundle,
            pid: win.pid,
            window_id,
            window_title: clean_window_title,
            browser_url,
            role: leaf.role.clone(),
            snippet,
            ax_text,
            bounds: leaf.bounds,
            window_bounds: Some(window_bounds),
            ancestors,
            ax_available: true,
        })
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
        win32_uia::list_windows(pid_filter)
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
        win32_uia::list_apps()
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
    max_depth: u32,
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

    #[cfg(target_os = "windows")]
    {
        win32_uia::capture_window_ax_tree(pid, window_id, max_depth)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pid, window_id, max_depth);
        let probe = probe_windows_desktop();
        Err(RemoteEngineError::Unavailable(
            probe.a11y_limitation.unwrap_or_else(|| {
                "Windows UI Automation COM interface is only available on Windows hosts".to_string()
            }),
        ))
    }
}

pub fn perform_ax_path_action_for_window(
    target_pid: u32,
    window_id: Option<u64>,
    path: &str,
    action: &str,
    value: Option<&str>,
) -> EngineResult<()> {
    if is_headless_test_env() {
        let _ = (target_pid, window_id, path, action, value);
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        win32_uia::perform_ax_path_action_for_window(target_pid, window_id, path, action, value)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target_pid, window_id, path, action, value);
        Err(RemoteEngineError::Unavailable(
            "Windows UI Automation semantic actions are only available on Windows hosts"
                .to_string(),
        ))
    }
}

pub fn hit_test_and_perform_background(
    target_pid: u32,
    window_id: u64,
    screen_x: i32,
    screen_y: i32,
    action: &str,
    value: Option<&str>,
) -> EngineResult<bool> {
    if is_headless_test_env() {
        let _ = (target_pid, window_id, screen_x, screen_y, action, value);
        return Ok(false);
    }

    #[cfg(target_os = "windows")]
    {
        win32_uia::hit_test_and_perform_background(
            target_pid, window_id, screen_x, screen_y, action, value,
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target_pid, window_id, screen_x, screen_y, action, value);
        Ok(false)
    }
}

pub fn inspect_element_at_point(
    screen_x: f64,
    screen_y: f64,
    exclude_pid: u32,
) -> Option<crate::ax_platform::point_inspect::PointInspectResult> {
    if is_headless_test_env() {
        let _ = (screen_x, screen_y, exclude_pid);
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        win32_uia::inspect_element_at_point(screen_x, screen_y, exclude_pid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (screen_x, screen_y, exclude_pid);
        None
    }
}
