//! macOS Accessibility (AXUIElement) and CoreGraphics window discovery adapter (CUA 2.0).
//!
//! Features:
//! - Safe Chromium/Electron AX enablement: tries `AXManualAccessibility = true` first and ONLY
//!   falls back to `AXEnhancedUserInterface = true` on `kAXErrorAttributeUnsupported` for verified
//!   Chromium/Electron processes (never triggering VoiceOver mode on native AppKit/Catalyst apps),
//!   cached per `(pid, pbi_start_tvsec, pbi_start_tvusec)` for PID-reuse safety.
//! - Exact `CGWindowID` matching via `_AXUIElementGetWindow` + off-Space
//!   `_AXUIElementCreateWithRemoteToken` fallback instead of fragile bounds equality.
//! - Occluded Chromium `AXWebArea` pending-DOM flush via `AXUIElementCopyElementAtPosition`.
//! - Window-scoped `perform_ax_path_action_for_window` and PX->AX `hit_test_and_perform_background`.
//! - Accurate CoreGraphics per-display `display_id` and `scale_factor_x100` in `list_windows`.

#[cfg(target_os = "macos")]
mod imp {
    use crate::accessibility::classify_ax_actions;
    use crate::ax_platform::point_inspect::{
        MAX_ANCESTORS, MAX_AX_TEXT_BYTES, MAX_SNIPPET_CHARS, POINT_INSPECT_BUDGET,
        PointInspectAncestor, PointInspectResult, compose_ax_text, fallback_window_result,
        is_distinct_larger_ancestor, normalize_bounds_f32, point_in_bounds, sanitize_browser_url,
        sanitize_snippet,
    };
    use crate::ax_platform::{PlatformAppRecord, PlatformAxNode, PlatformWindowRecord};
    use crate::error::{EngineResult, RemoteEngineError};
    use core_foundation::base::TCFType;
    use core_foundation::data::CFData;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_foundation_sys::array::{
        CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
    };
    use core_foundation_sys::base::{CFGetTypeID, CFRelease, CFRetain, CFTypeID, CFTypeRef};
    use core_foundation_sys::data::CFDataRef;
    use core_foundation_sys::dictionary::CFDictionaryRef;
    use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
    use gpui_telegram_proto::AccessibilityNodeDto;
    use parking_lot::Mutex;
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    const AX_OK: i32 = 0;
    const K_AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
    const K_AX_ERROR_ACTION_UNSUPPORTED: i32 = -25206;
    const K_AX_VALUE_CGPOINT_TYPE: i32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: i32 = 2;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    const MAX_REMOTE_TOKEN_ELEMENT_ID: u64 = 2_000;
    const REMOTE_TOKEN_PROBE_DEADLINE: Duration = Duration::from_millis(300);
    const REMOTE_TOKEN_CANDIDATE_TIMEOUT_S: f32 = 0.05;
    const COCOA_TOKEN_MAGIC: i32 = 0x636f_636f; // 'coco'

    const MAX_AX_WALK_NODES: u32 = 1536;
    const MAX_AX_RAW_DEPTH: u32 = 48;
    const WEB_AREA_PROBE_DEPTH: u32 = 10;
    const WEB_AREA_PROBE_BUDGET: u32 = 400;
    const AX_LOOKUP_IPC_TIMEOUT_S: f32 = 0.5;
    const AX_ENABLE_IPC_TIMEOUT_S: f32 = 0.25;
    const AX_WALK_IPC_TIMEOUT_S: f32 = 0.25;
    const AX_WALK_DEADLINE: Duration = Duration::from_millis(2_500);
    const WEB_AREA_FLUSH_DEADLINE: Duration = Duration::from_millis(250);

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

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct AxCgRect {
        origin: AxCgPoint,
        size: AxCgSize,
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementGetTypeID() -> CFTypeID;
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
        fn AXUIElementCopyElementAtPosition(
            application: *const c_void,
            x: f32,
            y: f32,
            element: *mut *const c_void,
        ) -> i32;
        fn AXUIElementSetMessagingTimeout(element: *const c_void, timeout_in_seconds: f32) -> i32;
        fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
        fn AXValueGetValue(value: CFTypeRef, value_type: i32, value_ptr: *mut c_void) -> bool;
    }

    type AxGetWindowFn = unsafe extern "C" fn(*const c_void, *mut u32) -> i32;
    type AxCreateWithRemoteTokenFn = unsafe extern "C" fn(CFDataRef) -> *const c_void;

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

    fn ax_create_with_remote_token_fn() -> Option<AxCreateWithRemoteTokenFn> {
        static SYM: OnceLock<Option<AxCreateWithRemoteTokenFn>> = OnceLock::new();
        *SYM.get_or_init(|| {
            let ptr = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    c"_AXUIElementCreateWithRemoteToken".as_ptr(),
                )
            };
            if ptr.is_null() {
                None
            } else {
                Some(unsafe {
                    std::mem::transmute_copy::<*mut c_void, AxCreateWithRemoteTokenFn>(&ptr)
                })
            }
        })
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGDisplayBounds(display: u32) -> AxCgRect;
        fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
        fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
        fn CGDisplayModeRelease(mode: *const c_void);
        fn CGDisplayPixelsWide(display: u32) -> usize;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: *const c_void;
        fn CFBooleanGetTypeID() -> CFTypeID;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
        fn CFNumberGetTypeID() -> CFTypeID;
        fn CFNumberGetValue(number: CFTypeRef, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFDictionaryGetTypeID() -> CFTypeID;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
        fn CFURLGetTypeID() -> CFTypeID;
        fn CFURLGetString(an_url: CFTypeRef) -> CFStringRef;
    }

    unsafe extern "C" {
        fn fabushi_proc_start_time(pid: i32, out_sec: *mut u64, out_usec: *mut u64) -> bool;
    }

    // ── PID-Lifetime-Keyed Chromium/Electron AX Enablement ─────────────────────

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AxOptInKind {
        NotNeeded,
        OptedIn,
    }

    #[derive(Clone, Copy)]
    struct ProcessAxCacheEntry {
        stamp: (u64, u64),
        kind: AxOptInKind,
    }

    fn ax_opt_in_cache() -> &'static Mutex<HashMap<i32, ProcessAxCacheEntry>> {
        static CACHE: OnceLock<Mutex<HashMap<i32, ProcessAxCacheEntry>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn proc_start_stamp(pid: i32) -> Option<(u64, u64)> {
        let mut sec = 0u64;
        let mut usec = 0u64;
        if unsafe { fabushi_proc_start_time(pid, &mut sec, &mut usec) } {
            Some((sec, usec))
        } else {
            None
        }
    }

    fn process_is_opted_in_web(pid: i32) -> bool {
        let Some(stamp) = proc_start_stamp(pid) else {
            return false;
        };
        ax_opt_in_cache()
            .lock()
            .get(&pid)
            .is_some_and(|e| e.stamp == stamp && e.kind == AxOptInKind::OptedIn)
    }

    fn count_web_area_descendants(
        el: *const c_void,
        depth: u32,
        cap: &mut u32,
        deadline: Instant,
    ) -> u32 {
        if depth == 0 || *cap == 0 || !cap_timeout_until(el, deadline, Some(AX_ENABLE_IPC_TIMEOUT_S))
        {
            return 0;
        }
        let Some(arr_val) = copy_children_array(el) else {
            return 0;
        };
        let arr = arr_val as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) }.max(0);
        let mut total = 0u32;
        for i in 0..count {
            if *cap == 0 || Instant::now() >= deadline {
                break;
            }
            let child = unsafe { CFArrayGetValueAtIndex(arr, i) };
            if child.is_null() {
                continue;
            }
            *cap -= 1;
            total += 1;
            total += count_web_area_descendants(child, depth - 1, cap, deadline);
        }
        unsafe { CFRelease(arr_val) };
        total
    }

    fn find_web_area_element(
        el: *const c_void,
        depth: u32,
        budget: &mut u32,
        deadline: Instant,
    ) -> Option<*const c_void> {
        if depth == 0
            || *budget == 0
            || !cap_timeout_until(el, deadline, Some(AX_ENABLE_IPC_TIMEOUT_S))
        {
            return None;
        }
        let arr_val = copy_children_array(el)?;
        let arr = arr_val as CFArrayRef;
        let count = unsafe { CFArrayGetCount(arr) }.max(0);
        let mut found: Option<*const c_void> = None;
        for i in 0..count {
            if found.is_some() || *budget == 0 || Instant::now() >= deadline {
                break;
            }
            let child = unsafe { CFArrayGetValueAtIndex(arr, i) };
            if child.is_null() {
                continue;
            }
            if !cap_timeout_until(child, deadline, Some(AX_ENABLE_IPC_TIMEOUT_S)) {
                break;
            }
            *budget -= 1;
            match ax_string(child, "AXRole").as_deref() {
                Some("AXMenuBar") => {}
                Some("AXWebArea") => {
                    unsafe { CFRetain(child as CFTypeRef) };
                    found = Some(child);
                }
                _ => {
                    found = find_web_area_element(child, depth - 1, budget, deadline);
                }
            }
        }
        unsafe { CFRelease(arr_val) };
        found
    }

    /// Safely activates Chromium/Electron web accessibility trees without forcing native AppKit
    /// or Catalyst apps into permanent VoiceOver mode.
    ///
    /// 1. Tries `AXManualAccessibility = true` first.
    /// 2. ONLY if `AXManualAccessibility` returns `kAXErrorAttributeUnsupported (-25205)` AND
    ///    the target process is Chromium/Electron, falls back to `AXEnhancedUserInterface = true`.
    /// 3. Caches per `(pid, pbi_start_tvsec, pbi_start_tvusec)` to stay safe across PID reuse.
    fn enable_chromium_electron_ax(pid: i32, app_el: *const c_void) {
        let stamp = proc_start_stamp(pid);
        if let Some(st) = stamp {
            if let Some(entry) = ax_opt_in_cache().lock().get(&pid).copied() {
                if entry.stamp == st {
                    return;
                }
            }
        }

        unsafe { AXUIElementSetMessagingTimeout(app_el, AX_ENABLE_IPC_TIMEOUT_S) };
        let manual_attr = CFString::new("AXManualAccessibility");
        let manual_rc = unsafe {
            AXUIElementSetAttributeValue(
                app_el,
                manual_attr.as_concrete_TypeRef(),
                kCFBooleanTrue as CFTypeRef,
            )
        };

        let kind = if manual_rc == AX_OK {
            Some(AxOptInKind::OptedIn)
        } else if manual_rc == K_AX_ERROR_ATTRIBUTE_UNSUPPORTED {
            if crate::input::macos_bg::is_chromium_or_electron_pid(pid as u32) {
                let enh_attr = CFString::new("AXEnhancedUserInterface");
                let enh_rc = unsafe {
                    AXUIElementSetAttributeValue(
                        app_el,
                        enh_attr.as_concrete_TypeRef(),
                        kCFBooleanTrue as CFTypeRef,
                    )
                };
                if enh_rc == AX_OK || ax_bool(app_el, "AXEnhancedUserInterface") == Some(true) {
                    Some(AxOptInKind::OptedIn)
                } else {
                    None
                }
            } else {
                Some(AxOptInKind::NotNeeded)
            }
        } else {
            None
        };

        if let Some(opt_kind) = kind {
            if opt_kind == AxOptInKind::OptedIn {
                // Bounded wait for Chromium/Electron to materialize its async AXWebArea tree.
                let deadline = Instant::now() + Duration::from_millis(1200);
                while Instant::now() < deadline {
                    let mut budget = WEB_AREA_PROBE_BUDGET;
                    if let Some(web_area) =
                        find_web_area_element(app_el, WEB_AREA_PROBE_DEPTH, &mut budget, deadline)
                    {
                        let mut sample_cap = 64u32;
                        let nodes =
                            count_web_area_descendants(web_area, 4, &mut sample_cap, deadline);
                        unsafe { CFRelease(web_area as CFTypeRef) };
                        if nodes > 0 {
                            std::thread::sleep(Duration::from_millis(50));
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(60));
                }
            }
            if let Some(st) = stamp {
                ax_opt_in_cache().lock().insert(
                    pid,
                    ProcessAxCacheEntry {
                        stamp: st,
                        kind: opt_kind,
                    },
                );
            }
        }
        unsafe { AXUIElementSetMessagingTimeout(app_el, AX_LOOKUP_IPC_TIMEOUT_S) };
    }

    /// Flushes pending DOM->AX updates in an occluded Chromium/Electron window by issuing a
    /// non-mutating `AXUIElementCopyElementAtPosition` probe at the center of its `AXWebArea`.
    fn flush_pending_web_updates(pid: i32, win_el: *const c_void) {
        if !process_is_opted_in_web(pid) {
            return;
        }
        let deadline = Instant::now() + WEB_AREA_FLUSH_DEADLINE;
        let mut budget = WEB_AREA_PROBE_BUDGET;
        let Some(web_area) =
            find_web_area_element(win_el, WEB_AREA_PROBE_DEPTH, &mut budget, deadline)
        else {
            return;
        };
        if !cap_timeout_until(web_area, deadline, Some(AX_WALK_IPC_TIMEOUT_S)) {
            unsafe { CFRelease(web_area as CFTypeRef) };
            return;
        }
        let area_bounds = ax_bounds(web_area);
        unsafe { CFRelease(web_area as CFTypeRef) };
        let Some([ax, ay, aw, ah]) = area_bounds else {
            return;
        };
        if aw <= 0 || ah <= 0 {
            return;
        }
        let _ = cap_timeout_until(win_el, deadline, Some(AX_WALK_IPC_TIMEOUT_S));
        let (px, py) = if let Some([wx, wy, ww, wh]) = ax_bounds(win_el) {
            let left = ax.max(wx);
            let top = ay.max(wy);
            let right = (ax + aw).min(wx + ww);
            let bottom = (ay + ah).min(wy + wh);
            if right > left && bottom > top {
                ((left + right) as f32 / 2.0, (top + bottom) as f32 / 2.0)
            } else {
                (ax as f32 + aw as f32 / 2.0, ay as f32 + ah as f32 / 2.0)
            }
        } else {
            (ax as f32 + aw as f32 / 2.0, ay as f32 + ah as f32 / 2.0)
        };
        let app = unsafe { AXUIElementCreateApplication(pid) };
        if app.is_null() {
            return;
        }
        unsafe { AXUIElementSetMessagingTimeout(app, 0.25) };
        let mut hit: *const c_void = ptr::null();
        let rc = unsafe { AXUIElementCopyElementAtPosition(app, px, py, &mut hit) };
        if rc == AX_OK && !hit.is_null() {
            unsafe { CFRelease(hit as CFTypeRef) };
        }
        unsafe { CFRelease(app as CFTypeRef) };
    }

    // ── Core AX Attribute & Window ID Helpers ──────────────────────────────────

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

    fn ax_copy_element(element: *const c_void, attribute: &str) -> Option<*const c_void> {
        let val = ax_copy_value(element, attribute)?;
        if unsafe { CFGetTypeID(val) } != unsafe { AXUIElementGetTypeID() } {
            unsafe { CFRelease(val) };
            return None;
        }
        Some(val as *const c_void)
    }

    fn ax_get_window_id(element: *const c_void) -> Option<u32> {
        let get_win = ax_get_window_fn()?;
        let mut wid = 0u32;
        let rc = unsafe { get_win(element, &mut wid) };
        (rc == AX_OK && wid != 0).then_some(wid)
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
        let tid = unsafe { CFGetTypeID(val) };
        let result = if tid == unsafe { CFBooleanGetTypeID() } {
            Some(unsafe { CFBooleanGetValue(val) } != 0)
        } else if tid == unsafe { CFNumberGetTypeID() } {
            let mut n = 0i64;
            let ok = unsafe {
                CFNumberGetValue(
                    val,
                    K_CF_NUMBER_SINT64_TYPE,
                    (&mut n as *mut i64).cast::<c_void>(),
                )
            };
            (ok != 0).then_some(n != 0)
        } else {
            None
        };
        unsafe { CFRelease(val) };
        result
    }

    fn ax_raw_action_names(element: *const c_void) -> Vec<String> {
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
        raw
    }

    fn ax_actions(element: *const c_void) -> (Vec<String>, Vec<String>) {
        let raw = ax_raw_action_names(element);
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
            return crate::input::macos_bg::frontmost_pid_live();
        }
        let sys = unsafe { AXUIElementCreateSystemWide() };
        if sys.is_null() {
            return crate::input::macos_bg::frontmost_pid_live();
        }
        let app = ax_copy_value(sys, "AXFocusedApplication");
        unsafe { CFRelease(sys as CFTypeRef) };
        let Some(app) = app else {
            return crate::input::macos_bg::frontmost_pid_live();
        };
        let mut pid: i32 = 0;
        let rc = unsafe { AXUIElementGetPid(app as *const c_void, &mut pid) };
        unsafe { CFRelease(app) };
        if rc == AX_OK && pid > 0 {
            Some(pid as u32)
        } else {
            crate::input::macos_bg::frontmost_pid_live()
        }
    }

    // ── CoreGraphics Display Geometry (Accurate display_id & scale_factor_x100) ─

    #[derive(Clone, Copy)]
    struct DisplayGeometry {
        display_index: u32,
        origin_x: f64,
        origin_y: f64,
        logical_w: f64,
        logical_h: f64,
        scale_factor_x100: u32,
    }

    fn query_active_display_geometries() -> Vec<DisplayGeometry> {
        let mut ids = [0u32; 32];
        let mut count = 0u32;
        let rc = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if rc != 0 || count == 0 {
            return Vec::new();
        }
        let n = (count as usize).min(ids.len());
        let mut out = Vec::with_capacity(n);
        for (idx, &cg_id) in ids[..n].iter().enumerate() {
            let rect = unsafe { CGDisplayBounds(cg_id) };
            let logical_w = rect.size.width.max(1.0);
            let logical_h = rect.size.height.max(1.0);
            let mode = unsafe { CGDisplayCopyDisplayMode(cg_id) };
            let pixel_w = if !mode.is_null() {
                let pw = unsafe { CGDisplayModeGetPixelWidth(mode) };
                unsafe { CGDisplayModeRelease(mode) };
                pw
            } else {
                unsafe { CGDisplayPixelsWide(cg_id) }
            };
            let effective_pw = if pixel_w > 0 {
                pixel_w as f64
            } else {
                logical_w
            };
            let scale_x100 = ((effective_pw / logical_w) * 100.0)
                .round()
                .clamp(100.0, 400.0) as u32;
            out.push(DisplayGeometry {
                display_index: idx as u32,
                origin_x: rect.origin.x,
                origin_y: rect.origin.y,
                logical_w,
                logical_h,
                scale_factor_x100: scale_x100,
            });
        }
        out
    }

    fn match_display_for_bounds(
        displays: &[DisplayGeometry],
        bounds: [i32; 4],
    ) -> (Option<u32>, u32) {
        if displays.is_empty() {
            return (Some(0), 200);
        }
        let wx = f64::from(bounds[0]);
        let wy = f64::from(bounds[1]);
        let ww = f64::from(bounds[2].max(0));
        let wh = f64::from(bounds[3].max(0));

        // 1. Largest intersection area between window rect and display logical rect.
        let mut best_overlap: Option<(f64, &DisplayGeometry)> = None;
        if ww > 0.0 && wh > 0.0 {
            for d in displays {
                let ix0 = wx.max(d.origin_x);
                let iy0 = wy.max(d.origin_y);
                let ix1 = (wx + ww).min(d.origin_x + d.logical_w);
                let iy1 = (wy + wh).min(d.origin_y + d.logical_h);
                let area = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
                if area > 0.0 && best_overlap.is_none_or(|(best, _)| area > best) {
                    best_overlap = Some((area, d));
                }
            }
        }
        if let Some((_, d)) = best_overlap {
            return (Some(d.display_index), d.scale_factor_x100);
        }

        // 2. Fallback to display containing window center, else primary display (index 0).
        let cx = wx + ww / 2.0;
        let cy = wy + wh / 2.0;
        if let Some(d) = displays.iter().find(|d| {
            cx >= d.origin_x
                && cx < d.origin_x + d.logical_w
                && cy >= d.origin_y
                && cy < d.origin_y + d.logical_h
        }) {
            return (Some(d.display_index), d.scale_factor_x100);
        }
        let first = displays[0];
        (Some(first.display_index), first.scale_factor_x100)
    }

    /// Resolves the logical display index containing `window_id` for `capture/macos_window.rs`.
    pub(crate) fn display_index_for_window_id(window_id: u32) -> Option<u32> {
        let desc = crate::input::macos_bg::describe_window_by_id(window_id)?;
        let displays = query_active_display_geometries();
        match_display_for_bounds(&displays, desc.bounds).0
    }

    // ── CGWindowList Parsing ───────────────────────────────────────────────────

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
        // Query all non-desktop windows so background, occluded, and off-Space windows stay discoverable.
        let opts = K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
        let arr = unsafe { CGWindowListCopyWindowInfo(opts, 0) };
        if arr.is_null() {
            return Err(RemoteEngineError::Unavailable(
                "CGWindowListCopyWindowInfo returned null".to_string(),
            ));
        }
        let front_pid = focused_app_pid();
        let displays = query_active_display_geometries();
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
            if !on_screen
                && (!has_size || (bounds[2] < 80 && bounds[3] < 80 && title.trim().is_empty()))
            {
                continue;
            }

            let is_focused = on_screen
                && front_pid == Some(pid_u32)
                && out.iter().all(|w| w.pid != pid_u32 || !w.is_focused);

            let (display_id, scale_factor_x100) = match_display_for_bounds(&displays, bounds);

            out.push(PlatformWindowRecord {
                window_id: win_num as u64,
                pid: pid_u32,
                app_name,
                title,
                bounds,
                display_id,
                scale_factor_x100,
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
            let entry = by_pid.entry(win.pid).or_insert_with(|| {
                let (bundle_id, executable_path, _) =
                    crate::input::macos_bg::pid_app_metadata(win.pid);
                PlatformAppRecord {
                    pid: win.pid,
                    name: win.app_name.clone(),
                    bundle_id,
                    executable_path,
                    is_frontmost: front_pid == Some(win.pid),
                    window_count: 0,
                }
            });
            entry.window_count += 1;
            if win.is_focused {
                entry.is_frontmost = true;
            }
        }
        Ok(by_pid.into_values().collect())
    }

    // ── Exact Window Resolution (_AXUIElementGetWindow + Remote Token Probe) ───

    fn remote_token_bytes(pid: i32, element_id: u64) -> [u8; 20] {
        let mut token = [0u8; 20];
        token[0..4].copy_from_slice(&pid.to_ne_bytes());
        token[8..12].copy_from_slice(&COCOA_TOKEN_MAGIC.to_ne_bytes());
        token[12..20].copy_from_slice(&element_id.to_ne_bytes());
        token
    }

    fn cap_timeout_until(el: *const c_void, deadline: Instant, ceiling_s: Option<f32>) -> bool {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return false;
        }
        let secs = rem.as_secs_f32();
        let t = ceiling_s.map_or(secs, |c| secs.min(c));
        unsafe { AXUIElementSetMessagingTimeout(el, t) };
        true
    }

    fn is_window_element_with_id(
        el: *const c_void,
        wanted_wid: u32,
        deadline: Instant,
        ceiling_s: Option<f32>,
    ) -> bool {
        cap_timeout_until(el, deadline, ceiling_s)
            && ax_string(el, "AXRole").as_deref() == Some("AXWindow")
            && cap_timeout_until(el, deadline, ceiling_s)
            && ax_get_window_id(el) == Some(wanted_wid)
    }

    /// Probes `_AXUIElementCreateWithRemoteToken` for windows omitted from `AXWindows` because
    /// they live on another macOS Space. Always restores bounded messaging timeout on exit.
    fn find_off_space_window_by_remote_token(
        app: *const c_void,
        pid: i32,
        wanted_wid: u32,
    ) -> Option<*const c_void> {
        let deadline = Instant::now() + REMOTE_TOKEN_PROBE_DEADLINE;

        // Fast check: AXFocusedWindow / AXMainWindow / AXFocusedUIElement->AXWindow first.
        for attr in ["AXFocusedWindow", "AXMainWindow"] {
            if !cap_timeout_until(app, deadline, None) {
                unsafe { AXUIElementSetMessagingTimeout(app, AX_LOOKUP_IPC_TIMEOUT_S) };
                return None;
            }
            if let Some(cand) = ax_copy_element(app, attr) {
                if is_window_element_with_id(cand, wanted_wid, deadline, None) {
                    unsafe { AXUIElementSetMessagingTimeout(cand, AX_LOOKUP_IPC_TIMEOUT_S) };
                    unsafe { AXUIElementSetMessagingTimeout(app, AX_LOOKUP_IPC_TIMEOUT_S) };
                    return Some(cand);
                }
                unsafe { CFRelease(cand as CFTypeRef) };
            }
        }
        if cap_timeout_until(app, deadline, None) {
            if let Some(focused_el) = ax_copy_element(app, "AXFocusedUIElement") {
                let win = if cap_timeout_until(focused_el, deadline, None) {
                    ax_copy_element(focused_el, "AXWindow")
                } else {
                    None
                };
                unsafe { CFRelease(focused_el as CFTypeRef) };
                if let Some(cand) = win {
                    if is_window_element_with_id(cand, wanted_wid, deadline, None) {
                        unsafe { AXUIElementSetMessagingTimeout(cand, AX_LOOKUP_IPC_TIMEOUT_S) };
                        unsafe { AXUIElementSetMessagingTimeout(app, AX_LOOKUP_IPC_TIMEOUT_S) };
                        return Some(cand);
                    }
                    unsafe { CFRelease(cand as CFTypeRef) };
                }
            }
        }
        unsafe { AXUIElementSetMessagingTimeout(app, AX_LOOKUP_IPC_TIMEOUT_S) };

        // Bounded remote-token scan (`elem_id in 0..2000`, 50ms per-candidate, 300ms total).
        let create_remote = ax_create_with_remote_token_fn()?;
        for elem_id in 0..MAX_REMOTE_TOKEN_ELEMENT_ID {
            if Instant::now() >= deadline {
                return None;
            }
            let bytes = remote_token_bytes(pid, elem_id);
            let data = CFData::from_buffer(&bytes);
            let cand = unsafe { create_remote(data.as_concrete_TypeRef()) };
            if cand.is_null() {
                continue;
            }
            if is_window_element_with_id(
                cand,
                wanted_wid,
                deadline,
                Some(REMOTE_TOKEN_CANDIDATE_TIMEOUT_S),
            ) {
                unsafe { AXUIElementSetMessagingTimeout(cand, AX_LOOKUP_IPC_TIMEOUT_S) };
                return Some(cand);
            }
            unsafe { CFRelease(cand as CFTypeRef) };
        }
        None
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
        unsafe { AXUIElementSetMessagingTimeout(sys, AX_LOOKUP_IPC_TIMEOUT_S) };
        let app = ax_copy_value(sys, "AXFocusedApplication");
        unsafe { CFRelease(sys as CFTypeRef) };
        let Some(app) = app else {
            return Err(RemoteEngineError::NotFound("no focused application".into()));
        };
        unsafe { AXUIElementSetMessagingTimeout(app as *const c_void, AX_LOOKUP_IPC_TIMEOUT_S) };
        let mut pid: i32 = 0;
        let _ = unsafe { AXUIElementGetPid(app as *const c_void, &mut pid) };
        if pid > 0 {
            enable_chromium_electron_ax(pid, app as *const c_void);
        }
        let win = ax_copy_value(app as *const c_void, "AXFocusedWindow");
        unsafe { CFRelease(app) };
        let Some(win) = win else {
            return Err(RemoteEngineError::NotFound("no focused window".into()));
        };
        unsafe { AXUIElementSetMessagingTimeout(win as *const c_void, AX_LOOKUP_IPC_TIMEOUT_S) };
        Ok((win as *const c_void, pid))
    }

    fn window_for_pid_and_id(
        pid: i32,
        window_id: Option<u64>,
        target_bounds: Option<[i32; 4]>,
    ) -> EngineResult<*const c_void> {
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
        unsafe { AXUIElementSetMessagingTimeout(app, AX_LOOKUP_IPC_TIMEOUT_S) };
        enable_chromium_electron_ax(pid, app);

        let wanted_wid = window_id.and_then(|w| u32::try_from(w).ok()).filter(|&w| w != 0);

        if let Some(wid) = wanted_wid {
            let mut saw_any_cg_wid = false;
            if let Some(arr_val) = ax_copy_value(app, "AXWindows") {
                if unsafe { CFGetTypeID(arr_val) } == unsafe { CFArrayGetTypeID() } {
                    let arr = arr_val as CFArrayRef;
                    let count = unsafe { CFArrayGetCount(arr) }.max(0);
                    for i in 0..count {
                        let w = unsafe { CFArrayGetValueAtIndex(arr, i) };
                        if w.is_null() {
                            continue;
                        }
                        unsafe { AXUIElementSetMessagingTimeout(w, AX_LOOKUP_IPC_TIMEOUT_S) };
                        if let Some(got_wid) = ax_get_window_id(w) {
                            saw_any_cg_wid = true;
                            if got_wid == wid {
                                unsafe {
                                    CFRetain(w as CFTypeRef);
                                    CFRelease(arr_val);
                                    CFRelease(app as CFTypeRef);
                                }
                                return Ok(w);
                            }
                        }
                        // Recursively inspect attached AXSheet/AXDialog children (e.g. NSOpenPanel
                        // and nested Cmd+Shift+G "Go to Folder" sheets) whose CGWindowID is `wid`.
                        if let Some(sheet) = find_attached_sheet_or_dialog_by_wid(w, wid, 4) {
                            unsafe {
                                CFRelease(arr_val);
                                CFRelease(app as CFTypeRef);
                            }
                            return Ok(sheet);
                        }
                    }
                }
                unsafe { CFRelease(arr_val) };
            }

            // Off-Space / stale Space view fallback via remote token probe.
            let should_probe = crate::input::macos_bg::skylight_window_is_off_active_space(wid)
                || crate::input::macos_bg::describe_window_by_id(wid)
                    .is_some_and(|desc| !desc.is_on_screen);
            if should_probe {
                if let Some(found) = find_off_space_window_by_remote_token(app, pid, wid) {
                    unsafe { CFRelease(app as CFTypeRef) };
                    return Ok(found);
                }
            }

            // If `_AXUIElementGetWindow` succeeded on other windows of this PID, refuse cleanly
            // instead of blindly mutating a sibling window!
            if saw_any_cg_wid {
                unsafe { CFRelease(app as CFTypeRef) };
                return Err(RemoteEngineError::NotFound(format!(
                    "[off_space_or_ax_unresolved] AX window {wid} for PID {pid} not found in AXWindows or remote tokens"
                )));
            }
        }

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
                        unsafe { AXUIElementSetMessagingTimeout(w, AX_LOOKUP_IPC_TIMEOUT_S) };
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
            Some(w) => {
                unsafe { AXUIElementSetMessagingTimeout(w as *const c_void, AX_LOOKUP_IPC_TIMEOUT_S) };
                Ok(w as *const c_void)
            }
            None => Err(RemoteEngineError::NotFound(format!(
                "application PID {pid} has no accessible focused/main window"
            ))),
        }
    }

    // ── AX Tree Walk ───────────────────────────────────────────────────────────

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

    fn is_leaf_ax_role(role: &str) -> bool {
        matches!(
            role,
            "AXStaticText"
                | "AXImage"
                | "AXCheckBox"
                | "AXRadioButton"
                | "AXTextField"
                | "AXTextArea"
                | "AXSecureTextField"
                | "AXSearchField"
                | "AXProgressIndicator"
                | "AXSlider"
                | "AXIncrementor"
                | "AXColorWell"
                | "AXValueIndicator"
                | "AXSplitter"
                | "AXGrowArea"
        )
    }

    fn is_row_container_role(role: &str) -> bool {
        matches!(
            role,
            "AXTable" | "AXOutline" | "AXList" | "AXBrowser" | "AXGrid"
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

    /// Recursively searches attached `AXSheet` and `AXDialog` descendants up to `max_depth`
    /// levels deep for a node matching `wid` (handling both `NSOpenPanel` sheets and nested
    /// `Cmd+Shift+G` "Go to Folder" sheets).
    fn find_attached_sheet_or_dialog_by_wid(
        parent: *const c_void,
        wid: u32,
        max_depth: u8,
    ) -> Option<*const c_void> {
        if max_depth == 0 {
            return None;
        }
        let children_val = ax_copy_value(parent, "AXChildren")?;
        let mut found: Option<*const c_void> = None;
        if unsafe { CFGetTypeID(children_val) } == unsafe { CFArrayGetTypeID() } {
            let carr = children_val as CFArrayRef;
            let ccount = unsafe { CFArrayGetCount(carr) }.max(0);
            for j in 0..ccount {
                let ch = unsafe { CFArrayGetValueAtIndex(carr, j) };
                if ch.is_null() {
                    continue;
                }
                unsafe { AXUIElementSetMessagingTimeout(ch, AX_LOOKUP_IPC_TIMEOUT_S) };
                let role = ax_string(ch, "AXRole");
                let is_modal_container = matches!(
                    role.as_deref(),
                    Some("AXSheet" | "AXDialog" | "AXWindow")
                );
                if is_modal_container {
                    if ax_get_window_id(ch) == Some(wid) {
                        unsafe { CFRetain(ch as CFTypeRef) };
                        found = Some(ch);
                        break;
                    }
                    if let Some(nested) =
                        find_attached_sheet_or_dialog_by_wid(ch, wid, max_depth.saturating_sub(1))
                    {
                        found = Some(nested);
                        break;
                    }
                }
            }
        }
        unsafe { CFRelease(children_val) };
        found
    }

    /// Role-aware child lookup avoiding wasted `AXVisibleChildren`/`AXRows` IPC round-trips
    /// on leaf AX nodes during tree traversal, and prioritizing visible rows in large file tables
    /// (`AXTable`/`AXOutline`/`AXList`/`AXBrowser`) so `NSOpenPanel` stays within walk budgets.
    fn copy_children_array_for_role(el: *const c_void, role: &str) -> Option<CFTypeRef> {
        let attrs: &[&str] = if is_leaf_ax_role(role) {
            return None;
        } else if is_row_container_role(role) {
            &["AXVisibleRows", "AXVisibleChildren", "AXRows", "AXChildren"]
        } else if matches!(role, "AXButton" | "AXLink" | "AXMenuItem" | "AXHeading") {
            &["AXChildren"]
        } else {
            &["AXChildren", "AXVisibleChildren"]
        };
        for attr in attrs {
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
        deadline: Instant,
    ) -> Vec<PlatformAxNode> {
        if !is_root && !cap_timeout_until(el, deadline, Some(AX_WALK_IPC_TIMEOUT_S)) {
            return Vec::new();
        }
        if is_root {
            let _ = cap_timeout_until(el, deadline, Some(AX_WALK_IPC_TIMEOUT_S));
        }
        *visited += 1;
        let role = ax_string(el, "AXRole").unwrap_or_else(|| "unknown".into());
        let subrole = ax_string(el, "AXSubrole");
        let is_secure_field =
            role == "AXSecureTextField" || subrole.as_deref() == Some("AXSecureTextField");
        let name = ax_string(el, "AXTitle")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| ax_string(el, "AXDescription").filter(|s| !s.trim().is_empty()))
            .or_else(|| ax_string(el, "AXHelp").filter(|s| !s.trim().is_empty()))
            .or_else(|| ax_string(el, "AXPlaceholderValue").filter(|s| !s.trim().is_empty()));
        let value = if is_secure_field {
            None
        } else {
            ax_string(el, "AXValue").filter(|s| !s.trim().is_empty())
        };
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
            && !is_secure_field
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
        if !is_secure_field
            && depth < max_depth
            && raw_depth < MAX_AX_RAW_DEPTH
            && *visited < MAX_AX_WALK_NODES
            && Instant::now() < deadline
        {
            if let Some(arr_val) = copy_children_array_for_role(el, &role) {
                let arr = arr_val as CFArrayRef;
                let count = unsafe { CFArrayGetCount(arr) }.max(0);
                for i in 0..count {
                    if *visited >= MAX_AX_WALK_NODES || Instant::now() >= deadline {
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
                        deadline,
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
        deadline: Instant,
    ) -> PlatformAxNode {
        walk_platform_node_list(
            el, path, pid, depth, 0, max_depth, visited, true, deadline,
        )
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
        flush_pending_web_updates(pid, win);
        let mut visited = 0;
        let deadline = Instant::now() + AX_WALK_DEADLINE;
        let node = walk_platform_node(
            win,
            "root",
            pid,
            0,
            max_depth.unwrap_or(10).clamp(1, 20),
            &mut visited,
            deadline,
        );
        unsafe { CFRelease(win as CFTypeRef) };
        Ok(platform_node_to_unminted_dto(&node))
    }

    pub fn capture_window_ax_tree(
        pid: u32,
        target_bounds: Option<[i32; 4]>,
        max_depth: u32,
    ) -> EngineResult<PlatformAxNode> {
        let win = window_for_pid_and_id(pid as i32, None, target_bounds)?;
        flush_pending_web_updates(pid as i32, win);
        let mut visited = 0;
        let deadline = Instant::now() + AX_WALK_DEADLINE;
        let node = walk_platform_node(
            win,
            "root",
            pid as i32,
            0,
            max_depth.clamp(1, 20),
            &mut visited,
            deadline,
        );
        unsafe { CFRelease(win as CFTypeRef) };
        Ok(node)
    }

    /// Captures the AX tree for an exact `(pid, window_id)` using `_AXUIElementGetWindow`
    /// (with off-Space `_AXUIElementCreateWithRemoteToken` fallback) and Chromium web-area flush.
    pub fn capture_window_ax_tree_for_window(
        pid: u32,
        window_id: u64,
        target_bounds: Option<[i32; 4]>,
        max_depth: u32,
    ) -> EngineResult<PlatformAxNode> {
        let win = window_for_pid_and_id(pid as i32, Some(window_id), target_bounds)?;
        flush_pending_web_updates(pid as i32, win);
        let mut visited = 0;
        let deadline = Instant::now() + AX_WALK_DEADLINE;
        let node = walk_platform_node(
            win,
            "root",
            pid as i32,
            0,
            max_depth.clamp(1, 20),
            &mut visited,
            deadline,
        );
        unsafe { CFRelease(win as CFTypeRef) };
        Ok(node)
    }

    // ── Semantic Actions & Background PX->AX Hit-Test ──────────────────────────

    /// Walks `el` and up to 3 `AXParent` ancestors to locate an `AXRow` inside an `AXOutline` /
    /// `AXTable` (such as macOS `NSOpenPanel` file lists), scrolls it into view best-effort, and
    /// sets `AXSelected = true` so file rows select deterministically without failing with `-25206`.
    fn try_select_ax_row_ancestor(el: *const c_void) -> Option<i32> {
        let mut cur = el;
        let mut owned_cur = false;
        for _ in 0..=3 {
            let role = ax_string(cur, "AXRole").unwrap_or_default();
            if role == "AXRow" {
                let scroll_act = CFString::new("AXScrollToVisible");
                let _ = unsafe { AXUIElementPerformAction(cur, scroll_act.as_concrete_TypeRef()) };
                let sel_attr = CFString::new("AXSelected");
                let rc = unsafe {
                    AXUIElementSetAttributeValue(
                        cur,
                        sel_attr.as_concrete_TypeRef(),
                        kCFBooleanTrue as CFTypeRef,
                    )
                };
                if owned_cur {
                    unsafe { CFRelease(cur as CFTypeRef) };
                }
                return Some(rc);
            }
            let Some(parent) = ax_copy_element(cur, "AXParent") else {
                break;
            };
            if owned_cur {
                unsafe { CFRelease(cur as CFTypeRef) };
            }
            unsafe { AXUIElementSetMessagingTimeout(parent, AX_LOOKUP_IPC_TIMEOUT_S) };
            cur = parent;
            owned_cur = true;
        }
        if owned_cur {
            unsafe { CFRelease(cur as CFTypeRef) };
        }
        None
    }

    fn perform_action_on_element(
        el: *const c_void,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let trimmed = action.trim();
        let lower = trimmed.to_ascii_lowercase();
        let perform_name = |ax_name: &str| -> i32 {
            let a = CFString::new(ax_name);
            unsafe { AXUIElementPerformAction(el, a.as_concrete_TypeRef()) }
        };

        let rc = match lower.as_str() {
            "press" | "click" | "left_click" | "toggle" => {
                let rc = perform_name("AXPress");
                if rc == K_AX_ERROR_ACTION_UNSUPPORTED {
                    try_select_ax_row_ancestor(el).unwrap_or(rc)
                } else {
                    rc
                }
            }
            "double_click" => {
                let _ = try_select_ax_row_ancestor(el);
                let advertised = ax_raw_action_names(el);
                if advertised.iter().any(|raw| raw == "AXConfirm") {
                    perform_name("AXConfirm")
                } else {
                    return Err(RemoteEngineError::Unavailable(
                        "AX element does not advertise AXConfirm for double_click; fall back to coordinate double-click".into(),
                    ));
                }
            }
            "right_click" | "show_menu" => perform_name("AXShowMenu"),
            "confirm" => perform_name("AXConfirm"),
            "cancel" => perform_name("AXCancel"),
            "raise" => perform_name("AXRaise"),
            "increment" => perform_name("AXIncrement"),
            "decrement" => perform_name("AXDecrement"),
            "pick" | "select" => {
                let rc = perform_name("AXPick");
                if rc == AX_OK {
                    rc
                } else if let Some(sel_rc) = try_select_ax_row_ancestor(el) {
                    if sel_rc == AX_OK {
                        sel_rc
                    } else {
                        perform_name("AXPress")
                    }
                } else if rc == K_AX_ERROR_ACTION_UNSUPPORTED {
                    perform_name("AXPress")
                } else {
                    rc
                }
            }
            "scroll_to_visible" => perform_name("AXScrollToVisible"),
            "focus" => {
                let attr = CFString::new("AXFocused");
                unsafe {
                    AXUIElementSetAttributeValue(
                        el,
                        attr.as_concrete_TypeRef(),
                        kCFBooleanTrue as CFTypeRef,
                    )
                }
            }
            "set_value" | "type" | "type_text" => {
                let attr = CFString::new("AXValue");
                let text = value.unwrap_or("");
                let role = ax_string(el, "AXRole").unwrap_or_default();
                let is_numeric_role =
                    matches!(role.as_str(), "AXSlider" | "AXStepper" | "AXIncrementor");
                if is_numeric_role {
                    if let Ok(num) = text.trim().parse::<f64>() {
                        let cf_num = CFNumber::from(num);
                        unsafe {
                            AXUIElementSetAttributeValue(
                                el,
                                attr.as_concrete_TypeRef(),
                                cf_num.as_CFTypeRef(),
                            )
                        }
                    } else {
                        let cf_str = CFString::new(text);
                        unsafe {
                            AXUIElementSetAttributeValue(
                                el,
                                attr.as_concrete_TypeRef(),
                                cf_str.as_CFTypeRef(),
                            )
                        }
                    }
                } else {
                    // For text inputs (especially async Electron/Chromium contenteditable fields),
                    // try AXSelectedText first and poll AXValue every 10ms up to 200ms before
                    // falling back to AXValue (stripping Electron's lone "\n" sentinel).
                    let before_val = ax_string(el, "AXValue").unwrap_or_default();
                    let is_append_like = matches!(lower.as_str(), "type" | "type_text");
                    let mut settled_via_selected = false;
                    if is_append_like && !text.is_empty() {
                        let sel_attr = CFString::new("AXSelectedText");
                        let cf_ins = CFString::new(text);
                        let sel_rc = unsafe {
                            AXUIElementSetAttributeValue(
                                el,
                                sel_attr.as_concrete_TypeRef(),
                                cf_ins.as_CFTypeRef(),
                            )
                        };
                        if sel_rc == AX_OK {
                            let settle_deadline = Instant::now() + Duration::from_millis(200);
                            while Instant::now() < settle_deadline {
                                if let Some(after) = ax_string(el, "AXValue") {
                                    if crate::platform_guards::did_ax_insert_settle(
                                        &before_val,
                                        &after,
                                        text,
                                    ) {
                                        settled_via_selected = true;
                                        break;
                                    }
                                }
                                std::thread::sleep(Duration::from_millis(10));
                            }
                        }
                    }
                    if settled_via_selected {
                        AX_OK
                    } else {
                        let target_text = if is_append_like {
                            let base =
                                crate::platform_guards::strip_electron_empty_sentinel(&before_val);
                            if base.is_empty() {
                                text.to_string()
                            } else {
                                format!("{base}{text}")
                            }
                        } else {
                            text.to_string()
                        };
                        let cf_str = CFString::new(&target_text);
                        unsafe {
                            AXUIElementSetAttributeValue(
                                el,
                                attr.as_concrete_TypeRef(),
                                cf_str.as_CFTypeRef(),
                            )
                        }
                    }
                }
            }
            _ => {
                if trimmed.starts_with("AX") || trimmed.starts_with("Name:") {
                    perform_name(trimmed)
                } else {
                    let advertised = ax_raw_action_names(el);
                    if let Some(wire) = advertised.iter().find(|raw| {
                        raw.as_str() == trimmed
                            || raw
                                .lines()
                                .next()
                                .and_then(|l| l.strip_prefix("Name:"))
                                .map(str::trim)
                                == Some(trimmed)
                    }) {
                        perform_name(wire)
                    } else {
                        return Err(RemoteEngineError::InvalidArgument(format!(
                            "unsupported semantic action '{trimmed}'"
                        )));
                    }
                }
            }
        };

        if rc != AX_OK {
            return Err(RemoteEngineError::Other(format!(
                "AXUIElement action '{trimmed}' failed with status {rc}"
            )));
        }
        Ok(())
    }

    /// Executes an AX semantic action addressed by `(target_pid, window_id, path)`.
    pub fn perform_ax_path_action_for_window(
        target_pid: i32,
        window_id: Option<u64>,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        let win = window_for_pid_and_id(target_pid, window_id, None)?;
        let mut cur = win;
        if path != "root" {
            for seg in path.split('.') {
                let idx: isize = seg.parse().map_err(|_| {
                    unsafe { CFRelease(cur as CFTypeRef) };
                    RemoteEngineError::InvalidArgument("invalid AX index".into())
                })?;
                unsafe { AXUIElementSetMessagingTimeout(cur, AX_LOOKUP_IPC_TIMEOUT_S) };
                let role = ax_string(cur, "AXRole").unwrap_or_default();
                let Some(arr_val) =
                    copy_children_array_for_role(cur, &role).or_else(|| copy_children_array(cur))
                else {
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
        unsafe { AXUIElementSetMessagingTimeout(cur, AX_LOOKUP_IPC_TIMEOUT_S) };
        let res = perform_action_on_element(cur, action, value);
        unsafe { CFRelease(cur as CFTypeRef) };
        res
    }

    pub fn perform_ax_path_action(
        target_pid: i32,
        path: &str,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        perform_ax_path_action_for_window(target_pid, None, path, action, value)
    }

    fn element_belongs_to_window(el: *const c_void, wanted_wid: u32) -> bool {
        if let Some(w) = ax_copy_element(el, "AXWindow") {
            let matched = ax_get_window_id(w) == Some(wanted_wid);
            unsafe { CFRelease(w as CFTypeRef) };
            if matched {
                return true;
            }
        }
        let mut cur = el;
        let mut owned = false;
        let mut matched = false;
        for _ in 0..32 {
            match ax_string(cur, "AXRole").as_deref() {
                Some("AXWindow") | Some("AXSheet") => {
                    matched = ax_get_window_id(cur) == Some(wanted_wid);
                    break;
                }
                Some("AXApplication") | None => break,
                _ => {}
            }
            let parent = ax_copy_element(cur, "AXParent");
            if owned {
                unsafe { CFRelease(cur as CFTypeRef) };
            }
            match parent {
                Some(p) => {
                    cur = p;
                    owned = true;
                }
                None => {
                    owned = false;
                    break;
                }
            }
        }
        if owned {
            unsafe { CFRelease(cur as CFTypeRef) };
        }
        matched
    }

    fn element_is_in_web_content(el: *const c_void) -> bool {
        let mut cur = el;
        let mut owned = false;
        let mut in_web = false;
        for _ in 0..32 {
            match ax_string(cur, "AXRole").as_deref() {
                Some("AXWebArea") => {
                    in_web = true;
                    break;
                }
                Some("AXWindow") | Some("AXApplication") | None => break,
                _ => {}
            }
            let parent = ax_copy_element(cur, "AXParent");
            if owned {
                unsafe { CFRelease(cur as CFTypeRef) };
            }
            match parent {
                Some(p) => {
                    cur = p;
                    owned = true;
                }
                None => {
                    owned = false;
                    break;
                }
            }
        }
        if owned {
            unsafe { CFRelease(cur as CFTypeRef) };
        }
        in_web
    }

    /// Hit-tests `(screen_x, screen_y)` in `target_pid` via `AXUIElementCopyElementAtPosition`
    /// (which also flushes pending Chromium `AXWebArea` updates) and promotes native actionable
    /// controls to zero-focus-steal background AX execution when safe.
    ///
    /// Returns `Ok(true)` if an AX action was executed, or `Ok(false)` to let the caller fall
    /// through cleanly to SkyLight background pixel input.
    pub fn hit_test_and_perform_background(
        target_pid: u32,
        window_id: u64,
        screen_x: i32,
        screen_y: i32,
        action: &str,
        value: Option<&str>,
    ) -> EngineResult<bool> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(RemoteEngineError::PermissionDenied(
                "Accessibility permission required".into(),
            ));
        }
        let Some(wid) = u32::try_from(window_id).ok().filter(|&w| w != 0) else {
            return Ok(false);
        };
        let app = unsafe { AXUIElementCreateApplication(target_pid as i32) };
        if app.is_null() {
            return Ok(false);
        }
        enable_chromium_electron_ax(target_pid as i32, app);
        unsafe { AXUIElementSetMessagingTimeout(app, 0.35) };

        let mut hit: *const c_void = ptr::null();
        let rc = unsafe {
            AXUIElementCopyElementAtPosition(app, screen_x as f32, screen_y as f32, &mut hit)
        };
        unsafe { CFRelease(app as CFTypeRef) };
        if rc != AX_OK || hit.is_null() {
            return Ok(false);
        }

        if !element_belongs_to_window(hit, wid) {
            unsafe { CFRelease(hit as CFTypeRef) };
            return Ok(false);
        }

        let trimmed = action.trim();
        let lower = trimmed.to_ascii_lowercase();

        // Special hover path: walk up to 6 ancestors for `AXShowAlternateUI`.
        if trimmed == "AXShowAlternateUI" {
            let mut cur = hit;
            let mut performed = false;
            for _ in 0..=6 {
                let advertised = ax_raw_action_names(cur);
                if advertised.iter().any(|a| a == "AXShowAlternateUI") {
                    performed = perform_action_on_element(cur, "AXShowAlternateUI", None).is_ok();
                    unsafe { CFRelease(cur as CFTypeRef) };
                    return Ok(performed);
                }
                let next = ax_copy_element(cur, "AXParent");
                unsafe { CFRelease(cur as CFTypeRef) };
                match next {
                    Some(p) => cur = p,
                    None => return Ok(false),
                }
            }
            unsafe { CFRelease(cur as CFTypeRef) };
            return Ok(performed);
        }

        let in_web = element_is_in_web_content(hit);

        // For click/right_click, never perform hollow unadvertised AXPress on web content;
        // on native controls, check `hit` and immediate clickable parent (e.g. label inside AXButton).
        let performed = match lower.as_str() {
            "click" | "left_click" | "press" => {
                if in_web {
                    false
                } else {
                    let mut cur = hit;
                    let mut owned_extra = false;
                    let mut ok = false;
                    for _ in 0..=2 {
                        let role = ax_string(cur, "AXRole").unwrap_or_default();
                        if matches!(role.as_str(), "AXWindow" | "AXWebArea" | "AXApplication") {
                            break;
                        }
                        let advertised = ax_raw_action_names(cur);
                        if advertised.iter().any(|a| a == "AXPress") {
                            ok = perform_action_on_element(cur, "press", None).is_ok();
                            break;
                        }
                        let Some(parent) = ax_copy_element(cur, "AXParent") else {
                            break;
                        };
                        if owned_extra {
                            unsafe { CFRelease(cur as CFTypeRef) };
                        }
                        cur = parent;
                        owned_extra = true;
                    }
                    if owned_extra {
                        unsafe { CFRelease(cur as CFTypeRef) };
                    }
                    ok
                }
            }
            "right_click" | "show_menu" => {
                if !in_web && ax_raw_action_names(hit).iter().any(|a| a == "AXShowMenu") {
                    perform_action_on_element(hit, "right_click", None).is_ok()
                } else {
                    false
                }
            }
            "set_value" if value.is_some() => {
                let role = ax_string(hit, "AXRole").unwrap_or_default();
                if matches!(
                    role.as_str(),
                    "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox"
                ) {
                    perform_action_on_element(hit, "set_value", value).is_ok()
                } else {
                    false
                }
            }
            _ => false,
        };

        unsafe { CFRelease(hit as CFTypeRef) };
        Ok(performed)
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

    // ── Read-Only Point Inspection Beneath Fabushi Overlay ─────────────────────

    struct OwnedAxElement(*const c_void);

    impl OwnedAxElement {
        fn new(ptr: *const c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        fn as_ptr(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for OwnedAxElement {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0 as CFTypeRef) };
            }
        }
    }

    struct TopmostMacWindow {
        app_name: String,
        process_or_bundle: String,
        pid: u32,
        window_id: Option<u64>,
        window_title: String,
        window_bounds: [f32; 4],
    }

    fn ax_bounds_f32(element: *const c_void) -> Option<[f32; 4]> {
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
        normalize_bounds_f32([
            pt.x as f32,
            pt.y as f32,
            sz.width.max(0.0) as f32,
            sz.height.max(0.0) as f32,
        ])
    }

    fn ax_url_string(element: *const c_void, attribute: &str) -> Option<String> {
        let val = ax_copy_value(element, attribute)?;
        let tid = unsafe { CFGetTypeID(val) };
        let raw = if tid == unsafe { CFStringGetTypeID() } {
            let s = unsafe { CFString::wrap_under_get_rule(val as CFStringRef) };
            Some(s.to_string())
        } else if tid == unsafe { CFURLGetTypeID() } {
            let cf_str = unsafe { CFURLGetString(val) };
            if cf_str.is_null() {
                None
            } else {
                let s = unsafe { CFString::wrap_under_get_rule(cf_str) };
                Some(s.to_string())
            }
        } else {
            None
        };
        unsafe { CFRelease(val) };
        raw.and_then(|s| sanitize_browser_url(&s))
    }

    /// Non-blocking single-shot Chromium/Electron AX opt-in so hovering over browsers/Electron
    /// apps never triggers a sleep loop inside the 200ms hover budget.
    fn try_enable_chromium_ax_nonblocking(pid: i32, app_el: *const c_void) {
        let stamp = proc_start_stamp(pid);
        if let Some(st) = stamp {
            if let Some(entry) = ax_opt_in_cache().lock().get(&pid).copied() {
                if entry.stamp == st {
                    return;
                }
            }
        }
        unsafe { AXUIElementSetMessagingTimeout(app_el, 0.04) };
        let manual_attr = CFString::new("AXManualAccessibility");
        let manual_rc = unsafe {
            AXUIElementSetAttributeValue(
                app_el,
                manual_attr.as_concrete_TypeRef(),
                kCFBooleanTrue as CFTypeRef,
            )
        };
        let kind = if manual_rc == AX_OK {
            Some(AxOptInKind::OptedIn)
        } else if manual_rc == K_AX_ERROR_ATTRIBUTE_UNSUPPORTED {
            if crate::input::macos_bg::is_chromium_or_electron_pid(pid as u32) {
                let enh_attr = CFString::new("AXEnhancedUserInterface");
                let enh_rc = unsafe {
                    AXUIElementSetAttributeValue(
                        app_el,
                        enh_attr.as_concrete_TypeRef(),
                        kCFBooleanTrue as CFTypeRef,
                    )
                };
                (enh_rc == AX_OK).then_some(AxOptInKind::OptedIn)
            } else {
                Some(AxOptInKind::NotNeeded)
            }
        } else {
            None
        };
        if let (Some(opt_kind), Some(st)) = (kind, stamp) {
            ax_opt_in_cache().lock().insert(
                pid,
                ProcessAxCacheEntry {
                    stamp: st,
                    kind: opt_kind,
                },
            );
        }
    }

    fn find_topmost_window_at_point(
        screen_x: f64,
        screen_y: f64,
        exclude_pid: u32,
    ) -> Option<TopmostMacWindow> {
        let opts = K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
        let arr = unsafe { CGWindowListCopyWindowInfo(opts, 0) };
        if arr.is_null() {
            return None;
        }
        let count = unsafe { CFArrayGetCount(arr) }.max(0);
        let mut matched: Option<TopmostMacWindow> = None;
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
            if pid_u32 == exclude_pid {
                continue;
            }
            if cf_dict_f64(dict, "kCGWindowAlpha").is_some_and(|a| a <= 0.01) {
                continue;
            }
            let app_name = cf_dict_string(dict, "kCGWindowOwnerName")
                .unwrap_or_else(|| format!("pid-{pid_u32}"));
            if matches!(app_name.as_str(), "Window Server" | "WindowServer") {
                continue;
            }

            let bounds_key = CFString::new("kCGWindowBounds");
            let bounds_ptr =
                unsafe { CFDictionaryGetValue(dict, bounds_key.as_concrete_TypeRef().cast()) };
            if bounds_ptr.is_null()
                || unsafe { CFGetTypeID(bounds_ptr as CFTypeRef) }
                    != unsafe { CFDictionaryGetTypeID() }
            {
                continue;
            }
            let bdict = bounds_ptr as CFDictionaryRef;
            let raw_bounds = [
                cf_dict_f64(bdict, "X").unwrap_or(0.0) as f32,
                cf_dict_f64(bdict, "Y").unwrap_or(0.0) as f32,
                cf_dict_f64(bdict, "Width").unwrap_or(0.0).max(0.0) as f32,
                cf_dict_f64(bdict, "Height").unwrap_or(0.0).max(0.0) as f32,
            ];
            let Some(window_bounds) = normalize_bounds_f32(raw_bounds) else {
                continue;
            };
            if !point_in_bounds(window_bounds, screen_x, screen_y) {
                continue;
            }

            let win_num = cf_dict_i64(dict, "kCGWindowNumber").unwrap_or(0);
            let window_id = (win_num > 0).then_some(win_num as u64);
            let window_title = cf_dict_string(dict, "kCGWindowName").unwrap_or_default();
            let (bundle_id, exec_path, _) = crate::input::macos_bg::pid_app_metadata(pid_u32);
            let process_or_bundle = bundle_id
                .or_else(|| {
                    exec_path.and_then(|p| {
                        std::path::Path::new(&p)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(ToString::to_string)
                    })
                })
                .unwrap_or_else(|| app_name.clone());

            matched = Some(TopmostMacWindow {
                app_name,
                process_or_bundle,
                pid: pid_u32,
                window_id,
                window_title,
                window_bounds,
            });
            break;
        }
        unsafe { CFRelease(arr as CFTypeRef) };
        matched
    }

    /// Inspects the UI element at logical screen coordinates `(screen_x, screen_y)` beneath
    /// Fabushi's overlay by resolving the topmost non-`exclude_pid` window via `CGWindowList`
    /// and querying `AXUIElementCopyElementAtPosition` directly against that application's PID.
    pub fn inspect_element_at_point(
        screen_x: f64,
        screen_y: f64,
        exclude_pid: u32,
    ) -> Option<PointInspectResult> {
        let win = find_topmost_window_at_point(screen_x, screen_y, exclude_pid)?;
        let TopmostMacWindow {
            app_name,
            process_or_bundle,
            pid,
            window_id,
            mut window_title,
            window_bounds,
        } = win;

        if !crate::macos_permissions::is_accessibility_trusted() {
            return Some(fallback_window_result(
                app_name,
                process_or_bundle,
                pid,
                window_id,
                window_title,
                window_bounds,
                false,
            ));
        }

        let deadline = Instant::now() + POINT_INSPECT_BUDGET;
        let Some(app_el) = OwnedAxElement::new(unsafe { AXUIElementCreateApplication(pid as i32) })
        else {
            return Some(fallback_window_result(
                app_name,
                process_or_bundle,
                pid,
                window_id,
                window_title,
                window_bounds,
                true,
            ));
        };

        try_enable_chromium_ax_nonblocking(pid as i32, app_el.as_ptr());
        if !cap_timeout_until(app_el.as_ptr(), deadline, Some(0.20)) {
            return Some(fallback_window_result(
                app_name,
                process_or_bundle,
                pid,
                window_id,
                window_title,
                window_bounds,
                true,
            ));
        }

        let mut hit_ptr: *const c_void = ptr::null();
        let rc = unsafe {
            AXUIElementCopyElementAtPosition(
                app_el.as_ptr(),
                screen_x as f32,
                screen_y as f32,
                &mut hit_ptr,
            )
        };
        drop(app_el);

        let Some(hit_el) = (rc == AX_OK)
            .then(|| OwnedAxElement::new(hit_ptr))
            .flatten()
        else {
            return Some(fallback_window_result(
                app_name,
                process_or_bundle,
                pid,
                window_id,
                window_title,
                window_bounds,
                true,
            ));
        };

        if !cap_timeout_until(hit_el.as_ptr(), deadline, Some(0.08)) {
            return Some(fallback_window_result(
                app_name,
                process_or_bundle,
                pid,
                window_id,
                window_title,
                window_bounds,
                true,
            ));
        }

        let role = ax_string(hit_el.as_ptr(), "AXRole").unwrap_or_else(|| "AXElement".to_string());
        let is_secure = role == "AXSecureTextField";
        let title = ax_string(hit_el.as_ptr(), "AXTitle").unwrap_or_default();
        let value = if is_secure {
            String::new()
        } else {
            ax_string(hit_el.as_ptr(), "AXValue").unwrap_or_default()
        };
        let description = ax_string(hit_el.as_ptr(), "AXDescription").unwrap_or_default();
        let selected_text = if is_secure {
            String::new()
        } else {
            ax_string(hit_el.as_ptr(), "AXSelectedText").unwrap_or_default()
        };
        let mut browser_url = ax_url_string(hit_el.as_ptr(), "AXURL")
            .or_else(|| ax_url_string(hit_el.as_ptr(), "AXDocument"));
        let bounds = ax_bounds_f32(hit_el.as_ptr()).unwrap_or(window_bounds);

        let mut snippet = [&selected_text, &title, &value, &description]
            .iter()
            .map(|s| sanitize_snippet(s, MAX_SNIPPET_CHARS))
            .find(|s| !s.is_empty())
            .unwrap_or_default();

        let mut ax_text = compose_ax_text(
            &[
                ("selected", selected_text.as_str()),
                ("title", title.as_str()),
                ("value", value.as_str()),
                ("description", description.as_str()),
            ],
            MAX_AX_TEXT_BYTES,
        );

        let mut ancestors: Vec<PointInspectAncestor> = Vec::new();
        let mut last_bounds = bounds;
        let mut cur = hit_el;

        for _ in 0..16 {
            if ancestors.len() >= MAX_ANCESTORS
                || Instant::now() >= deadline
                || !cap_timeout_until(cur.as_ptr(), deadline, Some(0.04))
            {
                break;
            }
            let Some(parent_ptr) = ax_copy_element(cur.as_ptr(), "AXParent") else {
                break;
            };
            let Some(parent) = OwnedAxElement::new(parent_ptr) else {
                break;
            };
            if !cap_timeout_until(parent.as_ptr(), deadline, Some(0.04)) {
                break;
            }
            let p_role = ax_string(parent.as_ptr(), "AXRole").unwrap_or_default();
            if p_role == "AXApplication" {
                break;
            }
            if browser_url.is_none()
                && matches!(
                    p_role.as_str(),
                    "AXWebArea" | "AXWindow" | "AXLink" | "AXGroup"
                )
            {
                browser_url = ax_url_string(parent.as_ptr(), "AXURL")
                    .or_else(|| ax_url_string(parent.as_ptr(), "AXDocument"));
            }

            let p_title = ax_string(parent.as_ptr(), "AXTitle").unwrap_or_default();
            let p_desc = ax_string(parent.as_ptr(), "AXDescription").unwrap_or_default();
            let p_val = if p_role == "AXSecureTextField" {
                String::new()
            } else {
                ax_string(parent.as_ptr(), "AXValue").unwrap_or_default()
            };
            if p_role == "AXWindow" && window_title.trim().is_empty() && !p_title.trim().is_empty()
            {
                window_title = sanitize_snippet(&p_title, MAX_SNIPPET_CHARS);
            }
            let p_snippet = [&p_title, &p_desc, &p_val]
                .iter()
                .map(|s| sanitize_snippet(s, MAX_SNIPPET_CHARS))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            if snippet.is_empty() && !p_snippet.is_empty() {
                snippet = p_snippet.clone();
            }
            if ax_text.is_empty() && !p_snippet.is_empty() {
                ax_text = p_snippet.clone();
            }

            if let Some(p_bounds) = ax_bounds_f32(parent.as_ptr()) {
                if is_distinct_larger_ancestor(p_bounds, last_bounds) {
                    ancestors.push(PointInspectAncestor {
                        role: if p_role.is_empty() {
                            "AXGroup".to_string()
                        } else {
                            p_role.clone()
                        },
                        snippet: p_snippet,
                        bounds: p_bounds,
                    });
                    last_bounds = p_bounds;
                }
            }
            let stop_after_window = p_role == "AXWindow";
            cur = parent;
            if stop_after_window {
                break;
            }
        }

        let clean_window_title = sanitize_snippet(&window_title, MAX_SNIPPET_CHARS);
        if ancestors.len() < MAX_ANCESTORS
            && is_distinct_larger_ancestor(window_bounds, last_bounds)
        {
            ancestors.push(PointInspectAncestor {
                role: "AXWindow".to_string(),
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
            pid,
            window_id,
            window_title: clean_window_title,
            browser_url,
            role,
            snippet,
            ax_text,
            bounds,
            window_bounds: Some(window_bounds),
            ancestors,
            ax_available: true,
        })
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    capture_tree, capture_window_ax_tree, capture_window_ax_tree_for_window,
    hit_test_and_perform_background, inspect_element_at_point, list_apps, list_windows,
    perform_ax_path_action, perform_ax_path_action_for_window, perform_semantic_action,
};

#[cfg(target_os = "macos")]
pub(crate) use imp::display_index_for_window_id;
