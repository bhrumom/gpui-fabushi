//! macOS Accessibility (AXUIElement) and CoreGraphics window discovery adapter.
//!
//! Includes best-effort `AXManualAccessibility` / `AXEnhancedUserInterface` activation for
//! Chromium/Electron apps, `AXEnabled`/`AXSelected`/`AXFocused`/`AXActionNames` inspection,
//! and standard-vs-custom action classification.

#[cfg(target_os = "macos")]
mod imp {
    use crate::accessibility::classify_ax_actions;
    use crate::ax_platform::{PlatformAppRecord, PlatformAxNode, PlatformWindowRecord};
    use crate::error::{EngineResult, RemoteEngineError};
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    use core_foundation_sys::array::{
        CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
    };
    use core_foundation_sys::base::{CFGetTypeID, CFRelease, CFRetain, CFTypeRef};
    use core_foundation_sys::dictionary::CFDictionaryRef;
    use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
    use gpui_telegram_proto::AccessibilityNodeDto;
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::ptr;

    const AX_OK: i32 = 0;
    const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct AxCgPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct AxCgSize {
        width: f64,
        height: f64,
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateSystemWide() -> *const c_void;
        fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
        fn AXUIElementCopyAttributeValue(
            element: *const c_void,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        fn AXUIElementCopyActionNames(element: *const c_void, names: *mut CFArrayRef) -> i32;
        fn AXUIElementPerformAction(element: *const c_void, action: CFStringRef) -> i32;
        fn AXUIElementSetAttributeValue(
            element: *const c_void,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
        fn AXValueGetValue(value: CFTypeRef, value_type: i32, value_ptr: *mut c_void) -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: *const c_void;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: CFTypeRef, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    }

    fn enable_chromium_electron_ax(app_el: *const c_void) {
        for attr_name in ["AXManualAccessibility", "AXEnhancedUserInterface"] {
            let attr = CFString::new(attr_name);
            let _ = unsafe {
                AXUIElementSetAttributeValue(
                    app_el,
                    attr.as_concrete_TypeRef(),
                    kCFBooleanTrue as CFTypeRef,
                )
            };
        }
    }

    fn ax_copy_value(element: *const c_void, attribute: &str) -> Option<CFTypeRef> {
        let attr = CFString::new(attribute);
        let mut val: CFTypeRef = ptr::null();
        let status = unsafe {
            AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut val)
        };
        if status == AX_OK && !val.is_null() {
            Some(val)
        } else {
            None
        }
    }

    fn ax_string(element: *const c_void, attribute: &str) -> Option<String> {
        let val = ax_copy_value(element, attribute)?;
        if unsafe { CFGetTypeID(val) } != unsafe { CFStringGetTypeID() } {
            unsafe { CFRelease(val) };
            return None;
        }
        let s = unsafe { CFString::wrap_under_create_rule(val as CFStringRef) };
        Some(s.to_string())
    }

    fn ax_bool(element: *const c_void, attribute: &str) -> Option<bool> {
        let val = ax_copy_value(element, attribute)?;
        let is_bool = unsafe { CFGetTypeID(val) } == unsafe { CFBooleanGetTypeID() };
        let result = if is_bool {
            Some(unsafe { CFBooleanGetValue(val) } != 0)
        } else {
            None
        };
        unsafe { CFRelease(val) };
        result
    }

    fn ax_actions(element: *const c_void) -> (Vec<String>, Vec<String>) {
        let mut arr: CFArrayRef = ptr::null();
        let status = unsafe { AXUIElementCopyActionNames(element, &mut arr) };
        let mut raw = Vec::new();
        if status == AX_OK && !arr.is_null() {
            let count = unsafe { CFArrayGetCount(arr) }.max(0);
            for i in 0..count {
                let item = unsafe { CFArrayGetValueAtIndex(arr, i) };
                if item.is_null() {
                    continue;
                }
                if unsafe { CFGetTypeID(item as CFTypeRef) } == unsafe { CFStringGetTypeID() } {
                    let s = unsafe { CFString::wrap_under_get_rule(item as CFStringRef) };
                    raw.push(s.to_string());
                }
            }
            unsafe { CFRelease(arr as CFTypeRef) };
        }
        let (mut std_actions, custom_actions) = classify_ax_actions(&raw);
        if !std_actions.iter().any(|a| a == "focus") {
            std_actions.push("focus".to_string());
        }
        (std_actions, custom_actions)
    }

    fn ax_bounds(element: *const c_void) -> Option<[i32; 4]> {
        let pos_val = ax_copy_value(element, "AXPosition")?;
        let mut pt = AxCgPoint::default();
        let ok_pos = unsafe {
            AXValueGetValue(
                pos_val,
                K_AX_VALUE_CGPOINT_TYPE,
                (&mut pt as *mut AxCgPoint).cast::<c_void>(),
            )
        };
        unsafe { CFRelease(pos_val) };
        if !ok_pos {
            return None;
        }
        let size_val = ax_copy_value(element, "AXSize")?;
        let mut sz = AxCgSize::default();
        let ok_size = unsafe {
            AXValueGetValue(
                size_val,
                K_AX_VALUE_CGSIZE_TYPE,
                (&mut sz as *mut AxCgSize).cast::<c_void>(),
            )
        };
        unsafe { CFRelease(size_val) };
        if !ok_size {
            return None;
        }
        Some([
            pt.x.round() as i32,
            pt.y.round() as i32,
            sz.width.round().max(0.0) as i32,
            sz.height.round().max(0.0) as i32,
        ])
    }

    fn focused_app_pid() -> Option<u32> {
        if !unsafe { AXIsProcessTrusted() } {
            return None;
        }
        let sys = unsafe { AXUIElementCreateSystemWide() };
        if sys.is_null() {
            return None;
        }
        let app = ax_copy_value(sys, "AXFocusedApplication");
        unsafe { CFRelease(sys as CFTypeRef) };
        let app = app?;
        let mut pid: i32 = 0;
        let rc = unsafe { AXUIElementGetPid(app as *const c_void, &mut pid) };
        unsafe { CFRelease(app) };
        if rc == AX_OK && pid > 0 {
            Some(pid as u32)
        } else {
            None
        }
    }

    fn cf_dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
        let cf_key = CFString::new(key);
        let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if val.is_null()
            || unsafe { CFGetTypeID(val as CFTypeRef) } != unsafe { CFNumberGetTypeID() }
        {
            return None;
        }
        let mut out: i64 = 0;
        let ok = unsafe {
            CFNumberGetValue(
                val as CFTypeRef,
                K_CF_NUMBER_SINT64_TYPE,
                (&mut out as *mut i64).cast::<c_void>(),
            )
        };
        if ok != 0 { Some(out) } else { None }
    }

    fn cf_dict_f64(dict: CFDictionaryRef, key: &str) -> Option<f64> {
        let cf_key = CFString::new(key);
        let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if val.is_null()
            || unsafe { CFGetTypeID(val as CFTypeRef) } != unsafe { CFNumberGetTypeID() }
        {
            return None;
        }
        let mut out: f64 = 0.0;
        let ok = unsafe {
            CFNumberGetValue(
                val as CFTypeRef,
                K_CF_NUMBER_FLOAT64_TYPE,
                (&mut out as *mut f64).cast::<c_void>(),
            )
        };
        if ok != 0 { Some(out) } else { None }
    }

    fn cf_dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
        let cf_key = CFString::new(key);
        let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if val.is_null()
            || unsafe { CFGetTypeID(val as CFTypeRef) } != unsafe { CFStringGetTypeID() }
        {
            return None;
        }
        let s = unsafe { CFString::wrap_under_get_rule(val as CFStringRef) };
        Some(s.to_string())
    }

    fn cf_dict_bool(dict: CFDictionaryRef, key: &str) -> Option<bool> {
        let cf_key = CFString::new(key);
        let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if val.is_null() {
            return None;
        }
        let tid = unsafe { CFGetTypeID(val as CFTypeRef) };
        if tid == unsafe { CFBooleanGetTypeID() } {
            Some(unsafe { CFBooleanGetValue(val as CFTypeRef) } != 0)
        } else if tid == unsafe { CFNumberGetTypeID() } {
            let mut out: i64 = 0;
            let ok = unsafe {
                CFNumberGetValue(
                    val as CFTypeRef,
                    K_CF_NUMBER_SINT64_TYPE,
                    (&mut out as *mut i64).cast::<c_void>(),
                )
            };
            if ok != 0 { Some(out != 0) } else { None }
        } else {
            None
        }
    }

    pub fn list_windows(pid_filter: Option<u32>) -> EngineResult<Vec<PlatformWindowRecord>> {
        // Query all non-desktop windows (not strictly ON_SCREEN_ONLY) so apps minimized or
        // on another Space (e.g. WeChat) remain discoverable and can be activated.
        let opts = K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
        let arr = unsafe { CGWindowListCopyWindowInfo(opts, 0) };
        if arr.is_null() {
            return Err(RemoteEngineError::Unavailable(
                "CGWindowListCopyWindowInfo returned null".to_string(),
            ));
        }
        let front_pid = focused_app_pid();
        let count = unsafe { CFArrayGetCount(arr) }.max(0);
        let mut out: Vec<PlatformWindowRecord> = Vec::new();
        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(arr, i) };
            if item.is_null()
                || unsafe { CFGetTypeID(item as CFTypeRef) } != unsafe { CFDictionaryGetTypeID() }
            {
                continue;
            }
            let dict = item as CFDictionaryRef;
            if cf_dict_i64(dict, "kCGWindowLayer").unwrap_or(0) != 0 {
                continue;
            }
            let pid = cf_dict_i64(dict, "kCGWindowOwnerPID").unwrap_or(0);
            if pid <= 0 {
                continue;
            }
            let pid_u32 = pid as u32;
            if let Some(filter) = pid_filter {
                if pid_u32 != filter {
                    continue;
                }
            }
            let win_num = cf_dict_i64(dict, "kCGWindowNumber").unwrap_or(0);
            if win_num <= 0 {
                continue;
            }
            let app_name = cf_dict_string(dict, "kCGWindowOwnerName")
                .unwrap_or_else(|| format!("pid-{pid_u32}"));
            let title = cf_dict_string(dict, "kCGWindowName").unwrap_or_default();

            let bounds_key = CFString::new("kCGWindowBounds");
            let bounds_ptr =
                unsafe { CFDictionaryGetValue(dict, bounds_key.as_concrete_TypeRef().cast()) };
            let bounds = if !bounds_ptr.is_null()
                && unsafe { CFGetTypeID(bounds_ptr as CFTypeRef) }
                    == unsafe { CFDictionaryGetTypeID() }
            {
                let bdict = bounds_ptr as CFDictionaryRef;
                [
                    cf_dict_f64(bdict, "X").unwrap_or(0.0).round() as i32,
                    cf_dict_f64(bdict, "Y").unwrap_or(0.0).round() as i32,
                    cf_dict_f64(bdict, "Width").unwrap_or(0.0).round().max(0.0) as i32,
                    cf_dict_f64(bdict, "Height").unwrap_or(0.0).round().max(0.0) as i32,
                ]
            } else {
                [0, 0, 0, 0]
            };

            let on_screen = cf_dict_bool(dict, "kCGWindowIsOnscreen").unwrap_or(false);
            let has_size = bounds[2] > 0 && bounds[3] > 0;
            // Filter out off-screen utility/zero-size helper windows with no title to avoid noise.
            if !on_screen && (!has_size || (bounds[2] < 80 && bounds[3] < 80 && title.trim().is_empty())) {
                continue;
            }

            let is_focused = on_screen
                && front_pid == Some(pid_u32)
                && out.iter().all(|w| w.pid != pid_u32 || !w.is_focused);

            out.push(PlatformWindowRecord {
                window_id: win_num as u64,
                pid: pid_u32,
                app_name,
                title,
                bounds,
                display_id: Some(0),
                scale_factor_x100: 200,
                is_focused,
                is_minimized: !on_screen && has_size,
                is_visible: on_screen && has_size,
            });
        }
        unsafe { CFRelease(arr as CFTypeRef) };
        Ok(out)
    }

    pub fn list_apps() -> EngineResult<Vec<PlatformAppRecord>> {
        let windows = list_windows(None)?;
        let front_pid = focused_app_pid();
        let mut by_pid: BTreeMap<u32, PlatformAppRecord> = BTreeMap::new();
        for win in windows {
            let entry = by_pid.entry(win.pid).or_insert_with(|| PlatformAppRecord {
                pid: win.pid,
                name: win.app_name.clone(),
                bundle_id: None,
                executable_path: None,
                is_frontmost: front_pid == Some(win.pid),
                window_count: 0,
            });
            entry.window_count += 1;
            if win.is_focused {
                entry.is_frontmost = true;
            }
        }
        Ok(by_pid.into_values().collect())
    }

    fn focused_window() -> EngineResult<(*const c_void, i32)> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(RemoteEngineError::PermissionDenied(
                "Accessibility permission required".into(),
            ));
        }
        let sys = unsafe { AXUIElementCreateSystemWide() };
        if sys.is_null() {
            return Err(RemoteEngineError::Other(
                "AXUIElementCreateSystemWide failed".into(),
            ));
        }
        let app = ax_copy_value(sys, "AXFocusedApplication");
        unsafe { CFRelease(sys as CFTypeRef) };
        let Some(app) = app else {
            return Err(RemoteEngineError::NotFound("no focused application".into()));
        };
        enable_chromium_electron_ax(app as *const c_void);
        let mut pid: i32 = 0;
        let _ = unsafe { AXUIElementGetPid(app as *const c_void, &mut pid) };
        let win = ax_copy_value(app as *const c_void, "AXFocusedWindow");
        unsafe { CFRelease(app) };
        let Some(win) = win else {
            return Err(RemoteEngineError::NotFound("no focused window".into()));
        };
        Ok((win as *const c_void, pid))
    }

    fn window_for_pid(pid: i32, target_bounds: Option<[i32; 4]>) -> EngineResult<*const c_void> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(RemoteEngineError::PermissionDenied(
                "Accessibility permission required".into(),
            ));
        }
        if pid <= 0 {
            return Err(RemoteEngineError::InvalidArgument(format!(
                "invalid target AX PID {pid}"
            )));
        }
        let app = unsafe { AXUIElementCreateApplication(pid) };
        if app.is_null() {
            return Err(RemoteEngineError::NotFound(format!(
                "failed to open AXUIElement for PID {pid}"
            )));
        }
        enable_chromium_electron_ax(app);

        if let Some(wanted) = target_bounds {
            if let Some(arr_val) = ax_copy_value(app, "AXWindows") {
                if unsafe { CFGetTypeID(arr_val) } == unsafe { CFArrayGetTypeID() } {
                    let arr = arr_val as CFArrayRef;
                    let count = unsafe { CFArrayGetCount(arr) }.max(0);
                    for i in 0..count {
                        let w = unsafe { CFArrayGetValueAtIndex(arr, i) };
                        if w.is_null() {
                            continue;
                        }
                        if ax_bounds(w) == Some(wanted) {
                            unsafe {
                                CFRetain(w as CFTypeRef);
                                CFRelease(arr_val);
                                CFRelease(app as CFTypeRef);
                            }
                            return Ok(w);
                        }
                    }
                }
                unsafe { CFRelease(arr_val) };
            }
        }

        let win = ax_copy_value(app, "AXFocusedWindow")
            .or_else(|| ax_copy_value(app, "AXMainWindow"))
            .or_else(|| {
                let arr_val = ax_copy_value(app, "AXWindows")?;
                let mut found: Option<CFTypeRef> = None;
                if unsafe { CFGetTypeID(arr_val) } == unsafe { CFArrayGetTypeID() } {
                    let arr = arr_val as CFArrayRef;
                    let count = unsafe { CFArrayGetCount(arr) }.max(0);
                    for i in 0..count {
                        let w = unsafe { CFArrayGetValueAtIndex(arr, i) };
                        if !w.is_null() {
                            unsafe { CFRetain(w as CFTypeRef) };
                            found = Some(w as CFTypeRef);
                            break;
                        }
                    }
                }
                unsafe { CFRelease(arr_val) };
                found
            });
        unsafe { CFRelease(app as CFTypeRef) };
        match win {
            Some(w) => Ok(w as *const c_void),
            None => Err(RemoteEngineError::NotFound(format!(
                "application PID {pid} has no accessible focused/main window"
            ))),
        }
    }

    const MAX_AX_WALK_NODES: u32 = 1024;
    const MAX_AX_RAW_DEPTH: u32 = 48;

    fn is_collapsible_layout_role(role: &str) -> bool {
        matches!(
            role,
            "AXGroup"
                | "AXSplitGroup"
                | "AXScrollArea"
                | "AXLayoutArea"
                | "AXLayoutItem"
                | "AXUnknown"
        )
    }

    fn copy_children_array(el: *const c_void) -> Option<CFTypeRef> {
        for attr in ["AXChildren", "AXVisibleChildren", "AXRows"] {
            if let Some(arr_val) = ax_copy_value(el, attr) {
                if unsafe { CFGetTypeID(arr_val) } == unsafe { CFArrayGetTypeID() } {
                    let count = unsafe { CFArrayGetCount(arr_val as CFArrayRef) };
                    if count > 0 {
                        return Some(arr_val);
                    }
                }
                unsafe { CFRelease(arr_val) };
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_platform_node_list(
        el: *const c_void,
        path: &str,
        pid: i32,
        depth: u32,
        raw_depth: u32,
        max_depth: u32,
        visited: &mut u32,
        is_root: bool,
    ) -> Vec<PlatformAxNode> {
        *visited += 1;
        let role = ax_string(el, "AXRole").unwrap_or_else(|| "unknown".into());
        let name = ax_string(el, "AXTitle")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| ax_string(el, "AXDescription").filter(|s| !s.trim().is_empty()))
            .or_else(|| ax_string(el, "AXHelp").filter(|s| !s.trim().is_empty()))
            .or_else(|| ax_string(el, "AXPlaceholderValue").filter(|s| !s.trim().is_empty()));
        let value = ax_string(el, "AXValue").filter(|s| !s.trim().is_empty());
        let enabled = ax_bool(el, "AXEnabled");
        let selected = ax_bool(el, "AXSelected");
        let focused = ax_bool(el, "AXFocused");
        let bounds = ax_bounds(el);
        let (mut actions, custom_actions) = ax_actions(el);
        if matches!(
            role.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
        ) && !actions.iter().any(|a| a == "set_value")
        {
            actions.push("set_value".to_string());
        }

        let has_interactive_actions = actions.iter().any(|a| a != "focus");
        let is_empty_layout_wrapper = !is_root
            && is_collapsible_layout_role(&role)
            && name.is_none()
            && value.is_none()
            && !has_interactive_actions
            && custom_actions.is_empty()
            && focused != Some(true)
            && selected != Some(true);

        let element_id = format!("macos-ax:{pid}:{path}");
        let mut children = Vec::new();
        let next_depth = if is_empty_layout_wrapper {
            depth
        } else {
            depth + 1
        };
        if depth < max_depth && raw_depth < MAX_AX_RAW_DEPTH && *visited < MAX_AX_WALK_NODES {
            if let Some(arr_val) = copy_children_array(el) {
                let arr = arr_val as CFArrayRef;
                let count = unsafe { CFArrayGetCount(arr) }.max(0);
                for i in 0..count {
                    if *visited >= MAX_AX_WALK_NODES {
                        break;
                    }
                    let child = unsafe { CFArrayGetValueAtIndex(arr, i) };
                    if child.is_null() {
                        continue;
                    }
                    let child_path = if path == "root" {
                        i.to_string()
                    } else {
                        format!("{path}.{i}")
                    };
                    children.extend(walk_platform_node_list(
                        child,
                        &child_path,
                        pid,
                        next_depth,
                        raw_depth + 1,
                        max_depth,
                        visited,
                        false,
                    ));
                }
                unsafe { CFRelease(arr_val) };
            }
        }

        if is_empty_layout_wrapper {
            return children;
        }

        vec![PlatformAxNode {
            element_id,
            ax_path: path.to_string(),
            role,
            name,
            value,
            enabled,
            selected,
            focused,
            bounds,
            actions,
            custom_actions,
            children,
        }]
    }

    fn walk_platform_node(
        el: *const c_void,
        path: &str,
        pid: i32,
        depth: u32,
        max_depth: u32,
        visited: &mut u32,
    ) -> PlatformAxNode {
        walk_platform_node_list(el, path, pid, depth, 0, max_depth, visited, true)
            .into_iter()
            .next()
            .unwrap_or_else(|| PlatformAxNode {
                element_id: format!("macos-ax:{pid}:{path}"),
                ax_path: path.to_string(),
                role: "AXWindow".to_string(),
                name: None,
                value: None,
                enabled: None,
                selected: None,
                focused: None,
                bounds: None,
                actions: Vec::new(),
                custom_actions: Vec::new(),
                children: Vec::new(),
            })
    }

    fn platform_node_to_unminted_dto(node: &PlatformAxNode) -> AccessibilityNodeDto {
        AccessibilityNodeDto {
            element_id: node.element_id.clone(),
            role: node.role.clone(),
            name: node.name.clone(),
            value: node.value.clone(),
            bounds: node.bounds,
            actions: node.actions.clone(),
            children: node
                .children
                .iter()
                .map(platform_node_to_unminted_dto)
                .collect(),
            element_token: None,
            enabled: node.enabled,
            selected: node.selected,
            focused: node.focused,
            custom_actions: node.custom_actions.clone(),
        }
    }

    pub fn capture_tree(max_depth: Option<u32>) -> EngineResult<AccessibilityNodeDto> {
        let (win, pid) = focused_window()?;
        let mut visited = 0;
        let node = walk_platform_node(
            win,
            "root",
            pid,
            0,
            max_depth.unwrap_or(10).clamp(1, 20),
            &mut visited,
        );
        unsafe { CFRelease(win as CFTypeRef) };
        Ok(platform_node_to_unminted_dto(&node))
    }

    pub fn capture_window_ax_tree(
        pid: u32,
        target_bounds: Option<[i32; 4]>,
        max_depth: u32,
    ) -> EngineResult<PlatformAxNode> {
        let win = window_for_pid(pid as i32, target_bounds)?;
        let mut visited = 0;
        let node = walk_platform_node(
            win,
            "root",
            pid as i32,
            0,
            max_depth.clamp(1, 20),
            &mut visited,
        );
        unsafe { CFRelease(win as CFTypeRef) };
        Ok(node)
    }

    pub fn perform_ax_path_action(
        target_pid: i32,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let win = window_for_pid(target_pid, None)?;
        let mut cur = win;
        if path != "root" {
            for seg in path.split('.') {
                let idx: isize = seg
                    .parse()
                    .map_err(|_| RemoteEngineError::InvalidArgument("invalid AX index".into()))?;
                let Some(arr_val) = copy_children_array(cur) else {
                    unsafe { CFRelease(cur as CFTypeRef) };
                    return Err(RemoteEngineError::NotFound("AX element disappeared".into()));
                };
                let arr = arr_val as CFArrayRef;
                let count = unsafe { CFArrayGetCount(arr) };
                if idx < 0 || idx >= count {
                    unsafe {
                        CFRelease(arr_val);
                        CFRelease(cur as CFTypeRef);
                    }
                    return Err(RemoteEngineError::NotFound(
                        "AX child index out of bounds".into(),
                    ));
                }
                let child = unsafe { CFArrayGetValueAtIndex(arr, idx) };
                unsafe {
                    CFRetain(child as CFTypeRef);
                    CFRelease(arr_val);
                    CFRelease(cur as CFTypeRef);
                }
                cur = child;
            }
        }
        let rc = match action.trim().to_ascii_lowercase().as_str() {
            "press" | "click" => {
                let a = CFString::new("AXPress");
                unsafe { AXUIElementPerformAction(cur, a.as_concrete_TypeRef()) }
            }
            "confirm" => {
                let a = CFString::new("AXConfirm");
                unsafe { AXUIElementPerformAction(cur, a.as_concrete_TypeRef()) }
            }
            "cancel" => {
                let a = CFString::new("AXCancel");
                unsafe { AXUIElementPerformAction(cur, a.as_concrete_TypeRef()) }
            }
            "raise" => {
                let a = CFString::new("AXRaise");
                unsafe { AXUIElementPerformAction(cur, a.as_concrete_TypeRef()) }
            }
            "focus" => {
                let attr = CFString::new("AXFocused");
                unsafe {
                    AXUIElementSetAttributeValue(
                        cur,
                        attr.as_concrete_TypeRef(),
                        kCFBooleanTrue as CFTypeRef,
                    )
                }
            }
            "set_value" => {
                let v = CFString::new(value.unwrap_or(""));
                let attr = CFString::new("AXValue");
                unsafe {
                    AXUIElementSetAttributeValue(cur, attr.as_concrete_TypeRef(), v.as_CFTypeRef())
                }
            }
            _ => {
                let trimmed = action.trim();
                if trimmed.starts_with("AX") || trimmed.starts_with("Name:") {
                    let a = CFString::new(trimmed);
                    unsafe { AXUIElementPerformAction(cur, a.as_concrete_TypeRef()) }
                } else {
                    unsafe { CFRelease(cur as CFTypeRef) };
                    return Err(RemoteEngineError::InvalidArgument(format!(
                        "unsupported semantic action '{trimmed}'"
                    )));
                }
            }
        };
        unsafe { CFRelease(cur as CFTypeRef) };
        if rc != AX_OK {
            return Err(RemoteEngineError::Other(format!(
                "AXUIElement action failed with status {rc}"
            )));
        }
        Ok(())
    }

    pub fn perform_semantic_action(
        element_id: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let mut parts = element_id.splitn(3, ':');
        if parts.next() != Some("macos-ax") {
            return Err(RemoteEngineError::InvalidArgument(
                "invalid macOS AX element_id".into(),
            ));
        }
        let pid_str = parts
            .next()
            .ok_or_else(|| RemoteEngineError::InvalidArgument("missing AX target PID".into()))?;
        let target_pid: i32 = pid_str.parse().map_err(|_| {
            RemoteEngineError::InvalidArgument(format!("invalid AX target PID '{pid_str}'"))
        })?;
        let path = parts
            .next()
            .ok_or_else(|| RemoteEngineError::InvalidArgument("missing AX path".into()))?;
        perform_ax_path_action(target_pid, path, action, value)
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    capture_tree, capture_window_ax_tree, list_apps, list_windows, perform_ax_path_action,
    perform_semantic_action,
};
