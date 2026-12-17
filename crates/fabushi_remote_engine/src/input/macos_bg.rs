//! macOS native background window input delivery (CUA 2.0).
//!
//! Delivers mouse, drag, scroll, and keyboard input directly to a target `(pid, CGWindowID)`
//! without moving the user's hardware cursor, raising the target window, or stealing focus:
//! - Dynamic `OnceLock` `dlopen`/`dlsym` loader for `SkyLight.framework` (never hard-linked).
//! - `SLEventPostToPid` (fallback public `CGEventPostToPid`) with exact window-routing stamps
//!   (`CGEventSetWindowLocation` + fields `0/1/3/7/40/51/58/91/92`).
//! - `SLSEventAuthenticationMessage` on keyboard events ONLY (with mandatory macOS 14 Sonoma
//!   `class_respondsToSelector` guard; never attached to mouse events).
//! - Chromium/Electron 4-step background click primer (`move` -> `(-1,-1)` decoy -> target click).
//! - 248-byte `SLPSPostEventRecordTo` AppKit in-app activation & make-key records without raising.
//! - GTK 3 Quartz AppKit-activated `NSEvent` left-click route; honest `background_unavailable`
//!   refusals for Tk, LibreOffice VCL, Canvas/Game (Blender/Unity/Unreal/Godot), and Electron scroll.
//! - Private serial background `NSOperationQueue` `NSWorkspaceDidActivateApplicationNotification`
//!   `FocusStealGuard` that immediately snaps focus back on reflexive focus steals.

#[cfg(target_os = "macos")]
mod imp {
    use crate::error::{EngineResult, RemoteEngineError};
    use crate::input::{
        BackgroundInputOutcome, BackgroundRefusal, HumanTakeoverInputKind, MacOsTextSegment,
        WindowBackgroundRequest, WindowHumanFastInputRequest, is_modifier_key,
        macos_virtual_keycode, split_text_for_macos_cgevent,
    };
    use core_foundation::array::{CFArray, CFArrayCreate};
    use core_foundation::base::{CFGetTypeID, CFRetain, CFTypeID, CFTypeRef, TCFType, kCFAllocatorDefault};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation_sys::base::CFRelease;
    use core_foundation_sys::dictionary::CFDictionaryRef;
    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use std::sync::OnceLock;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;

    const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
    const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM: i32 = 1;

    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
    const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
    const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
    const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;

    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
    const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;

    const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

    const FLAG_NULL: u64 = 0;
    const FLAG_ALPHA_SHIFT: u64 = 0x0001_0000;
    const FLAG_SHIFT: u64 = 0x0002_0000;
    const FLAG_CONTROL: u64 = 0x0004_0000;
    const FLAG_ALTERNATE: u64 = 0x0008_0000;
    const FLAG_COMMAND: u64 = 0x0010_0000;
    const FLAG_SECONDARY_FN: u64 = 0x0080_0000;

    const HW_CAPTURE_IGNORE_GLOBAL_CLIP_SHAPE: u32 = 1 << 11;
    const HW_CAPTURE_BEST_RESOLUTION: u32 = 1 << 8;

    const TOOLKIT_TK: i32 = 1;
    const TOOLKIT_VCL: i32 = 2;
    const TOOLKIT_GTK3_QUARTZ: i32 = 3;
    const TOOLKIT_CANVAS_GAME: i32 = 4;

    const DEFAULT_FOCUS_GUARD_TIMEOUT_MS: u64 = 5_000;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    /// Minimal WindowServer window description retrieved by `CGWindowID`.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct WindowDesc {
        pub pid: u32,
        pub bounds: [i32; 4],
        pub is_on_screen: bool,
    }

    struct CfOwned(*mut c_void);

    impl CfOwned {
        fn new(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0 as CFTypeRef) };
            }
        }
    }

    // ── Frameworks & Native ObjC Helpers ───────────────────────────────────────

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventCreateMouseEvent(
            source: *const c_void,
            mouse_type: u32,
            mouse_cursor_position: CgPoint,
            mouse_button: u32,
        ) -> *mut c_void;
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventKeyboardSetUnicodeString(
            event: *mut c_void,
            string_length: usize,
            unicode_string: *const u16,
        );
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventSetLocation(event: *mut c_void, location: CgPoint);
        fn CGEventGetLocation(event: *const c_void) -> CgPoint;
        fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
        fn CGEventPostToPid(pid: libc::pid_t, event: *mut c_void);
        fn CGWarpMouseCursorPosition(new_cursor_position: CgPoint) -> i32;
        fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
        fn CGWindowListCreateDescriptionFromArray(window_array: CFArrayRef) -> CFArrayRef;
        fn CGImageGetTypeID() -> CFTypeID;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFBooleanGetTypeID() -> CFTypeID;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
        fn CFNumberGetTypeID() -> CFTypeID;
        fn CFNumberGetValue(number: CFTypeRef, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFDictionaryGetTypeID() -> CFTypeID;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    }

    unsafe extern "C" {
        fn fabushi_focus_steal_guard_begin(
            target_pid: i32,
            restore_pid: i32,
            timeout_ms: u64,
        ) -> u64;
        fn fabushi_focus_steal_guard_did_restore(lease_id: u64) -> bool;
        fn fabushi_focus_steal_guard_end(lease_id: u64) -> bool;
        fn fabushi_ns_activate_pid(pid: i32) -> bool;
        fn fabushi_ns_frontmost_pid() -> i32;
        fn fabushi_post_appkit_defined_event(pid: i32, window_id: u32, subtype: i16) -> bool;
        fn fabushi_post_ns_mouse_event(
            pid: i32,
            window_id: u32,
            kind: i32,
            screen_x: f64,
            screen_y: f64,
            local_x: f64,
            local_y: f64,
            window_height: f64,
            click_count: i64,
            pressure: f32,
        ) -> bool;
        fn fabushi_detect_pointer_toolkit(pid: i32) -> i32;
        fn fabushi_pid_app_metadata(
            pid: i32,
            bundle_id_out: *mut c_char,
            bundle_id_len: usize,
            exec_path_out: *mut c_char,
            exec_path_len: usize,
            out_is_electron: *mut bool,
        ) -> bool;
    }

    // ── SkyLight Dynamic SPI Loader (OnceLock + dlopen/dlsym) ──────────────────

    type PostToPidFn = unsafe extern "C" fn(libc::pid_t, *mut c_void);
    type SetAuthMsgFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
    type SetWindowLocFn = unsafe extern "C" fn(*mut c_void, CgPoint);
    type SetIntFieldFn = unsafe extern "C" fn(*mut c_void, u32, i64);
    type ConnectionIdFn = unsafe extern "C" fn() -> u32;
    type GetActiveSpaceFn = unsafe extern "C" fn(u32) -> u64;
    type CopySpacesForWindowsFn = unsafe extern "C" fn(u32, i32, *const c_void) -> *mut c_void;
    type CopyManagedDisplayForWindowFn = unsafe extern "C" fn(u32, u32) -> *mut c_void;
    type ManagedDisplayGetCurrentSpaceFn = unsafe extern "C" fn(u32, *const c_void) -> u64;
    type GetWindowOwnerFn = unsafe extern "C" fn(u32, u32, *mut u32) -> i32;
    type GetConnectionPsnFn = unsafe extern "C" fn(u32, *mut c_void) -> i32;
    type GetFrontProcessFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type SetFrontProcessFn = unsafe extern "C" fn(*const c_void, u32, u32) -> i32;
    type PostEventRecordToFn = unsafe extern "C" fn(*const c_void, *const u8) -> i32;
    type HwCaptureWindowListFn = unsafe extern "C" fn(c_int, *mut u32, c_int, u32) -> *const c_void;
    type GetProcessForPidFn = unsafe extern "C" fn(libc::pid_t, *mut c_void) -> i32;
    type GetProcessPidFn = unsafe extern "C" fn(*const c_void, *mut libc::pid_t) -> i32;

    type ObjcGetClassFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type ObjectGetClassFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type SelRegisterNameFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type ClassRespondsToSelectorFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
    type ObjcPoolPushFn = unsafe extern "C" fn() -> *mut c_void;
    type ObjcPoolPopFn = unsafe extern "C" fn(*mut c_void);
    type AuthFactoryMsgSendFn =
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, c_int, c_uint) -> *mut c_void;

    struct SkyLightApi {
        post_to_pid: Option<PostToPidFn>,
        set_auth_msg: Option<SetAuthMsgFn>,
        set_window_loc: Option<SetWindowLocFn>,
        set_int_field: Option<SetIntFieldFn>,
        main_connection_id: Option<ConnectionIdFn>,
        get_active_space: Option<GetActiveSpaceFn>,
        copy_spaces_for_windows: Option<CopySpacesForWindowsFn>,
        copy_managed_display_for_window: Option<CopyManagedDisplayForWindowFn>,
        managed_display_get_current_space: Option<ManagedDisplayGetCurrentSpaceFn>,
        get_window_owner: Option<GetWindowOwnerFn>,
        get_connection_psn: Option<GetConnectionPsnFn>,
        get_front_process: Option<GetFrontProcessFn>,
        set_front_process_with_options: Option<SetFrontProcessFn>,
        post_event_record_to: Option<PostEventRecordToFn>,
        hw_capture_window_list: Option<HwCaptureWindowListFn>,
        get_process_for_pid: Option<GetProcessForPidFn>,
        get_process_pid: Option<GetProcessPidFn>,
        objc_get_class: Option<ObjcGetClassFn>,
        object_get_class: Option<ObjectGetClassFn>,
        sel_register_name: Option<SelRegisterNameFn>,
        class_responds_to_selector: Option<ClassRespondsToSelectorFn>,
        objc_autorelease_pool_push: Option<ObjcPoolPushFn>,
        objc_autorelease_pool_pop: Option<ObjcPoolPopFn>,
        objc_msg_send_auth: Option<AuthFactoryMsgSendFn>,
    }

    unsafe fn dlsym_opt<T: Copy>(name: &CStr) -> Option<T> {
        let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
        }
    }

    fn skylight() -> &'static SkyLightApi {
        static API: OnceLock<SkyLightApi> = OnceLock::new();
        API.get_or_init(|| {
            unsafe {
                let _ = libc::dlopen(
                    c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(),
                    libc::RTLD_LAZY | libc::RTLD_GLOBAL,
                );
            }
            unsafe {
                SkyLightApi {
                    post_to_pid: dlsym_opt(c"SLEventPostToPid"),
                    set_auth_msg: dlsym_opt(c"SLEventSetAuthenticationMessage"),
                    set_window_loc: dlsym_opt(c"CGEventSetWindowLocation"),
                    set_int_field: dlsym_opt(c"SLEventSetIntegerValueField"),
                    main_connection_id: dlsym_opt(c"CGSMainConnectionID"),
                    get_active_space: dlsym_opt(c"SLSGetActiveSpace")
                        .or_else(|| dlsym_opt(c"CGSGetActiveSpace")),
                    copy_spaces_for_windows: dlsym_opt(c"SLSCopySpacesForWindows")
                        .or_else(|| dlsym_opt(c"CGSCopySpacesForWindows")),
                    copy_managed_display_for_window: dlsym_opt(c"SLSCopyManagedDisplayForWindow")
                        .or_else(|| dlsym_opt(c"CGSCopyManagedDisplayForWindow")),
                    managed_display_get_current_space: dlsym_opt(
                        c"SLSManagedDisplayGetCurrentSpace",
                    )
                    .or_else(|| dlsym_opt(c"CGSManagedDisplayGetCurrentSpace")),
                    get_window_owner: dlsym_opt(c"SLSGetWindowOwner"),
                    get_connection_psn: dlsym_opt(c"SLSGetConnectionPSN"),
                    get_front_process: dlsym_opt(c"_SLPSGetFrontProcess"),
                    set_front_process_with_options: dlsym_opt(c"SLPSSetFrontProcessWithOptions"),
                    post_event_record_to: dlsym_opt(c"SLPSPostEventRecordTo"),
                    hw_capture_window_list: dlsym_opt(c"SLSHWCaptureWindowList")
                        .or_else(|| dlsym_opt(c"CGSHWCaptureWindowList")),
                    get_process_for_pid: dlsym_opt(c"GetProcessForPID"),
                    get_process_pid: dlsym_opt(c"GetProcessPID"),
                    objc_get_class: dlsym_opt(c"objc_getClass"),
                    object_get_class: dlsym_opt(c"object_getClass"),
                    sel_register_name: dlsym_opt(c"sel_registerName"),
                    class_responds_to_selector: dlsym_opt(c"class_respondsToSelector"),
                    objc_autorelease_pool_push: dlsym_opt(c"objc_autoreleasePoolPush"),
                    objc_autorelease_pool_pop: dlsym_opt(c"objc_autoreleasePoolPop"),
                    objc_msg_send_auth: dlsym_opt(c"objc_msgSend"),
                }
            }
        })
    }

    // ── SkyLight Event Posting & SLSEventAuthenticationMessage ─────────────────

    /// Probes the `__CGEvent` layout (`{CFRuntimeBase(16), u32(4), pad(4), SLSEventRecord*}`)
    /// at offsets `[24, 32, 16]` for resilience across macOS versions.
    unsafe fn extract_sls_event_record(event_ptr: *mut c_void) -> *mut c_void {
        for &offset in &[24usize, 32, 16] {
            let slot = unsafe { (event_ptr as *const u8).add(offset).cast::<*mut c_void>() };
            let ptr = unsafe { std::ptr::read_unaligned(slot) };
            if !ptr.is_null() {
                return ptr;
            }
        }
        std::ptr::null_mut()
    }

    struct AutoreleasePoolGuard {
        pool: *mut c_void,
        pop: ObjcPoolPopFn,
    }

    impl Drop for AutoreleasePoolGuard {
        fn drop(&mut self) {
            unsafe { (self.pop)(self.pool) };
        }
    }

    fn attach_keyboard_auth_message(pid: libc::pid_t, event_ptr: *mut c_void) {
        let sl = skylight();
        let (
            Some(get_class),
            Some(object_get_class),
            Some(sel_reg),
            Some(responds),
            Some(msg_send),
            Some(set_auth),
        ) = (
            sl.objc_get_class,
            sl.object_get_class,
            sl.sel_register_name,
            sl.class_responds_to_selector,
            sl.objc_msg_send_auth,
            sl.set_auth_msg,
        )
        else {
            return;
        };
        let _pool = sl
            .objc_autorelease_pool_push
            .zip(sl.objc_autorelease_pool_pop)
            .map(|(push, pop)| AutoreleasePoolGuard {
                pool: unsafe { push() },
                pop,
            });
        unsafe {
            let cls = get_class(c"SLSEventAuthenticationMessage".as_ptr());
            let sel = sel_reg(c"messageWithEventRecord:pid:version:".as_ptr());
            if cls.is_null() || sel.is_null() {
                return;
            }
            // CRITICAL macOS 14/15 check: `+messageWithEventRecord:pid:version:` is a CLASS
            // method, which lives on the metaclass (`object_getClass(cls)`). Checking `cls`
            // directly checks instance methods and always returns false; skipping the check
            // crashes on macOS 14 Sonoma where the selector does not exist.
            let meta = object_get_class(cls);
            if meta.is_null() || !responds(meta, sel) {
                return;
            }
            let record = extract_sls_event_record(event_ptr);
            if record.is_null() {
                return;
            }
            let msg = msg_send(cls, sel, record, pid as c_int, 0u32);
            if !msg.is_null() {
                set_auth(event_ptr, msg);
            }
        }
    }

    fn post_event_to_pid(pid: u32, event_ptr: *mut c_void, attach_auth_message: bool) {
        // Tag every Fabushi-synthesized background event so listen-only CGEventTap ignores it.
        const CG_EVENT_FIELD_SOURCE_USER_DATA: u32 = 42;
        stamp_int_field(
            event_ptr,
            CG_EVENT_FIELD_SOURCE_USER_DATA,
            crate::input_arbiter::FABUSHI_EVENT_TAG,
        );
        let sl = skylight();
        if let Some(post_fn) = sl.post_to_pid {
            if attach_auth_message {
                attach_keyboard_auth_message(pid as libc::pid_t, event_ptr);
            }
            unsafe { post_fn(pid as libc::pid_t, event_ptr) };
        } else {
            unsafe { CGEventPostToPid(pid as libc::pid_t, event_ptr) };
        }
    }

    fn stamp_window_location(event_ptr: *mut c_void, local_x: f64, local_y: f64) {
        if let Some(f) = skylight().set_window_loc {
            unsafe {
                f(
                    event_ptr,
                    CgPoint {
                        x: local_x,
                        y: local_y,
                    },
                );
            }
        }
    }

    fn stamp_int_field(event_ptr: *mut c_void, field: u32, value: i64) {
        if let Some(f) = skylight().set_int_field {
            unsafe { f(event_ptr, field, value) };
        } else {
            unsafe { CGEventSetIntegerValueField(event_ptr, field, value) };
        }
    }

    // ── SkyLight Space Queries & Off-Space Window Capture ──────────────────────

    /// Returns `true` when `SLSCopySpacesForWindows` shows `window_id` is NOT on the active
    /// Space for its managed display (or main active Space).
    pub(crate) fn skylight_window_is_off_active_space(window_id: u32) -> bool {
        let sl = skylight();
        let (Some(cid_fn), Some(copy_spaces)) = (sl.main_connection_id, sl.copy_spaces_for_windows)
        else {
            return false;
        };
        let cid = unsafe { cid_fn() };
        if cid == 0 {
            return false;
        }

        // Query Space membership ONE window at a time (`SLSCopySpacesForWindows` returns union).
        let win_num = CFNumber::from(i64::from(window_id));
        let win_ref = win_num.as_concrete_TypeRef() as CFTypeRef;
        let arr = CFArray::<CFTypeRef>::from_copyable(&[win_ref]);
        let spaces_ptr = unsafe { copy_spaces(cid, 0x7, arr.as_concrete_TypeRef() as *const c_void) };
        if spaces_ptr.is_null() {
            return false;
        }
        let spaces: CFArray<CFTypeRef> =
            unsafe { CFArray::wrap_under_create_rule(spaces_ptr as _) };
        let mut window_spaces = Vec::with_capacity(spaces.len() as usize);
        for item in spaces.iter() {
            let item = *item;
            if unsafe { CFGetTypeID(item) } != CFNumber::type_id() {
                continue;
            }
            let num = unsafe { CFNumber::wrap_under_get_rule(item as _) };
            if let Some(sid) = num.to_i64().and_then(|v| u64::try_from(v).ok()).filter(|&v| v != 0) {
                window_spaces.push(sid);
            }
        }
        if window_spaces.is_empty() {
            return false;
        }

        let active_space = sl
            .copy_managed_display_for_window
            .zip(sl.managed_display_get_current_space)
            .and_then(|(copy_disp, get_disp_space)| {
                let disp_ptr = unsafe { copy_disp(cid, window_id) };
                if disp_ptr.is_null() {
                    return None;
                }
                let disp = unsafe { CFString::wrap_under_create_rule(disp_ptr as _) };
                let sid = unsafe { get_disp_space(cid, disp.as_concrete_TypeRef() as *const c_void) };
                (sid != 0).then_some(sid)
            })
            .or_else(|| {
                sl.get_active_space
                    .map(|f| unsafe { f(cid) })
                    .filter(|&sid| sid != 0)
            });

        match active_space {
            Some(current) => !window_spaces.contains(&current),
            None => false,
        }
    }

    /// Captures a window's WindowServer backing store via `SLSHWCaptureWindowList`, returning
    /// a `+1` retained `CGImageRef` (caller MUST `CFRelease`).
    pub(crate) fn skylight_hw_capture_window(window_id: u32) -> Option<*const c_void> {
        let sl = skylight();
        let capture = sl.hw_capture_window_list?;
        let cid_u32 = unsafe { (sl.main_connection_id?)() };
        let cid = c_int::try_from(cid_u32).ok()?;
        let mut wid = window_id;
        let arr_ptr = unsafe {
            capture(
                cid,
                &mut wid,
                1,
                HW_CAPTURE_IGNORE_GLOBAL_CLIP_SHAPE | HW_CAPTURE_BEST_RESOLUTION,
            )
        };
        if arr_ptr.is_null() {
            return None;
        }
        let images: CFArray<CFTypeRef> = unsafe { CFArray::wrap_under_create_rule(arr_ptr as _) };
        let first = *images.get(0)?;
        if first.is_null() || unsafe { CFGetTypeID(first) } != unsafe { CGImageGetTypeID() } {
            return None;
        }
        unsafe {
            CFRetain(first);
        }
        Some(first)
    }

    // ── PSN & 248-Byte Focus-Without-Raise / Make-Key Records ──────────────────

    fn resolve_psn_for_window(window_id: u32, pid: u32, out_psn: &mut [u8; 8]) -> bool {
        let sl = skylight();
        if let (Some(cid_fn), Some(get_owner), Some(get_psn)) = (
            sl.main_connection_id,
            sl.get_window_owner,
            sl.get_connection_psn,
        ) {
            let cid = unsafe { cid_fn() };
            let mut owner_cid: u32 = 0;
            if unsafe { get_owner(cid, window_id, &mut owner_cid) } == 0
                && owner_cid != 0
                && unsafe { get_psn(owner_cid, out_psn.as_mut_ptr().cast::<c_void>()) } == 0
            {
                return true;
            }
        }
        if let Some(get_for_pid) = sl.get_process_for_pid {
            return unsafe {
                get_for_pid(pid as libc::pid_t, out_psn.as_mut_ptr().cast::<c_void>())
            } == 0;
        }
        false
    }

    fn build_appkit_focus_record(window_id: u32, activated: bool) -> [u8; 0xF8] {
        let mut buf = [0u8; 0xF8];
        buf[0x04] = 0xF8;
        buf[0x08] = 0x0D;
        buf[0x3C..0x40].copy_from_slice(&window_id.to_le_bytes());
        buf[0x8A] = if activated { 0x01 } else { 0x02 };
        buf
    }

    fn build_make_key_record(window_id: u32, event_kind: u8) -> [u8; 0xF8] {
        let mut rec = [0u8; 0xF8];
        rec[0x04] = 0xF8;
        rec[0x08] = event_kind;
        rec[0x20..0x30].fill(0xFF);
        rec[0x3A] = 0x10;
        rec[0x3C..0x40].copy_from_slice(&window_id.to_le_bytes());
        rec
    }

    /// Temporarily tells the target app's AppKit it is active with `window_id` as its in-app key
    /// window without moving WindowServer's front process or raising window z-order. Sends the
    /// deactivation record (`0x8A = 0x02`) automatically on `Drop`.
    struct InAppKeyScope {
        psn: [u8; 8],
        window_id: u32,
        active: bool,
    }

    impl InAppKeyScope {
        fn enter(pid: u32, window_id: u32, include_make_key_pair: bool) -> Option<Self> {
            let post = skylight().post_event_record_to?;
            let mut psn = [0u8; 8];
            if !resolve_psn_for_window(window_id, pid, &mut psn) {
                return None;
            }
            let act = build_appkit_focus_record(window_id, true);
            let ok = unsafe { post(psn.as_ptr().cast::<c_void>(), act.as_ptr()) } == 0;
            if include_make_key_pair {
                std::thread::sleep(Duration::from_millis(25));
                for kind in [0x01u8, 0x02u8] {
                    let rec = build_make_key_record(window_id, kind);
                    let _ = unsafe { post(psn.as_ptr().cast::<c_void>(), rec.as_ptr()) };
                }
            }
            ok.then_some(Self {
                psn,
                window_id,
                active: true,
            })
        }
    }

    impl Drop for InAppKeyScope {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            if let Some(post) = skylight().post_event_record_to {
                let deact = build_appkit_focus_record(self.window_id, false);
                let _ = unsafe { post(self.psn.as_ptr().cast::<c_void>(), deact.as_ptr()) };
            }
            self.active = false;
        }
    }

    /// Reads WindowServer's live frontmost process PID via `_SLPSGetFrontProcess` + `GetProcessPID`,
    /// falling back to `NSWorkspace.frontmostApplication`.
    pub fn frontmost_pid_live() -> Option<u32> {
        let sl = skylight();
        if let (Some(get_front), Some(to_pid)) = (sl.get_front_process, sl.get_process_pid) {
            let mut psn = [0u8; 8];
            if unsafe { get_front(psn.as_mut_ptr().cast::<c_void>()) } == 0 && psn != [0u8; 8] {
                let mut pid: libc::pid_t = 0;
                if unsafe { to_pid(psn.as_ptr().cast::<c_void>(), &mut pid) } == 0 && pid > 0 {
                    return Some(pid as u32);
                }
            }
        }
        let ns_pid = unsafe { fabushi_ns_frontmost_pid() };
        (ns_pid > 0).then_some(ns_pid as u32)
    }

    /// Explicitly activates `pid` (and makes `window_id` native key if supplied) for foreground
    /// delivery or focus restoration, using `SLPSSetFrontProcessWithOptions` + make-key records
    /// with `NSRunningApplication::activateWithOptions(0)` fallback.
    pub fn make_exact_window_key(pid: u32, window_id: Option<u64>) -> EngineResult<()> {
        if pid == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "target PID must be non-zero".to_string(),
            ));
        }
        let wid = window_id.and_then(|w| u32::try_from(w).ok()).unwrap_or(0);
        let sl = skylight();
        if let Some(set_front) = sl.set_front_process_with_options {
            let mut psn = [0u8; 8];
            if resolve_psn_for_window(wid, pid, &mut psn) {
                let opts = if wid != 0 { 0x200u32 } else { 0x400u32 };
                if unsafe { set_front(psn.as_ptr().cast::<c_void>(), wid, opts) } == 0 {
                    if wid != 0 {
                        if let Some(post) = sl.post_event_record_to {
                            for kind in [0x01u8, 0x02u8] {
                                let rec = build_make_key_record(wid, kind);
                                let _ =
                                    unsafe { post(psn.as_ptr().cast::<c_void>(), rec.as_ptr()) };
                            }
                        }
                    }
                    // On macOS 14+ Sonoma/Sequoia, SLPSSetFrontProcessWithOptions alone can be
                    // ignored while Fabushi is frontmost; pair with cooperative NSRunningApplication
                    // activation (`yieldActivationToApplication:`) if frontmost did not transfer.
                    if frontmost_pid_live() != Some(pid) {
                        let _ = unsafe { fabushi_ns_activate_pid(pid as i32) };
                    }
                    return Ok(());
                }
            }
        }
        if unsafe { fabushi_ns_activate_pid(pid as i32) } {
            Ok(())
        } else {
            Err(RemoteEngineError::Other(format!(
                "failed to activate macOS PID {pid} (window_id={window_id:?})"
            )))
        }
    }

    // ── FocusStealGuard (NSWorkspaceDidActivateApplicationNotification) ────────

    /// RAII focus-steal guard backed by a private serial background `NSOperationQueue`
    /// observing `NSWorkspaceDidActivateApplicationNotification` (never `mainQueue`).
    ///
    /// While alive, any reflexive activation of `target_pid` snaps focus immediately back
    /// to the user's prior frontmost application (unless the user physically clicked or pressed
    /// a modifier within the last 1.0s).
    #[derive(Debug)]
    pub struct FocusStealGuard {
        lease_id: u64,
        ended: bool,
    }

    impl FocusStealGuard {
        /// Returns `true` if a reflexive focus steal was detected and snapped back so far.
        pub fn did_restore(&self) -> bool {
            if self.ended || self.lease_id == 0 {
                return false;
            }
            unsafe { fabushi_focus_steal_guard_did_restore(self.lease_id) }
        }

        /// Ends the guard early and returns `true` if a focus restore fired while guarded.
        pub fn finish(mut self) -> bool {
            self.end_inner()
        }

        fn end_inner(&mut self) -> bool {
            if self.ended || self.lease_id == 0 {
                return false;
            }
            self.ended = true;
            unsafe { fabushi_focus_steal_guard_end(self.lease_id) }
        }
    }

    impl Drop for FocusStealGuard {
        fn drop(&mut self) {
            let _ = self.end_inner();
        }
    }

    /// Installs a reactive `NSWorkspace` focus-steal guard for `target_pid` restoring to
    /// `prior_frontmost_pid` (or the current live frontmost PID if `None`).
    pub fn install_focus_steal_guard(
        target_pid: u32,
        prior_frontmost_pid: Option<u32>,
    ) -> Option<FocusStealGuard> {
        if crate::is_headless_test_env() {
            return None;
        }
        let restore_pid = prior_frontmost_pid.or_else(frontmost_pid_live)?;
        if restore_pid == 0 || (target_pid != 0 && restore_pid == target_pid) {
            return None;
        }
        let lease_id = unsafe {
            fabushi_focus_steal_guard_begin(
                target_pid as i32,
                restore_pid as i32,
                DEFAULT_FOCUS_GUARD_TIMEOUT_MS,
            )
        };
        (lease_id != 0).then_some(FocusStealGuard {
            lease_id,
            ended: false,
        })
    }

    // ── Cursor Save / Restore ──────────────────────────────────────────────────

    /// Reads the current hardware cursor logical position `(x, y)`.
    pub fn current_cursor_position() -> Option<(i32, i32)> {
        if crate::is_headless_test_env() {
            return Some((0, 0));
        }
        let src = CfOwned::new(unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM) })?;
        let ev = CfOwned::new(unsafe { CGEventCreate(src.as_ptr()) })?;
        let pt = unsafe { CGEventGetLocation(ev.as_ptr()) };
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return None;
        }
        Some((pt.x.round() as i32, pt.y.round() as i32))
    }

    /// Restores the hardware cursor position to logical `(x, y)` and re-associates pointer deltas.
    pub fn restore_cursor_position(x: i32, y: i32) -> EngineResult<()> {
        if crate::is_headless_test_env() {
            return Ok(());
        }
        let rc = unsafe {
            CGWarpMouseCursorPosition(CgPoint {
                x: f64::from(x),
                y: f64::from(y),
            })
        };
        let _ = unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
        if rc != 0 {
            return Err(RemoteEngineError::Other(format!(
                "CGWarpMouseCursorPosition({x}, {y}) failed with CGError {rc}"
            )));
        }
        Ok(())
    }

    // ── WindowServer Single-Window Lookup & App Classification ─────────────────

    fn cf_dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
        let cf_key = CFString::new(key);
        let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if val.is_null() || unsafe { CFGetTypeID(val as CFTypeRef) } != unsafe { CFNumberGetTypeID() }
        {
            return None;
        }
        let mut out = 0i64;
        let ok = unsafe {
            CFNumberGetValue(
                val as CFTypeRef,
                K_CF_NUMBER_SINT64_TYPE,
                (&mut out as *mut i64).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
    }

    fn cf_dict_f64(dict: CFDictionaryRef, key: &str) -> Option<f64> {
        let cf_key = CFString::new(key);
        let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if val.is_null() || unsafe { CFGetTypeID(val as CFTypeRef) } != unsafe { CFNumberGetTypeID() }
        {
            return None;
        }
        let mut out = 0.0f64;
        let ok = unsafe {
            CFNumberGetValue(
                val as CFTypeRef,
                K_CF_NUMBER_FLOAT64_TYPE,
                (&mut out as *mut f64).cast::<c_void>(),
            )
        };
        (ok != 0).then_some(out)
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
            cf_dict_i64(dict, key).map(|v| v != 0)
        } else {
            None
        }
    }

    /// O(1) WindowServer query for a single `CGWindowID` via `CGWindowListCreateDescriptionFromArray`.
    pub(crate) fn describe_window_by_id(window_id: u32) -> Option<WindowDesc> {
        if window_id == 0 {
            return None;
        }
        let mut ids = [window_id as usize as *const c_void];
        let req_arr = unsafe { CFArrayCreate(kCFAllocatorDefault, ids.as_mut_ptr(), 1, std::ptr::null()) };
        if req_arr.is_null() {
            return None;
        }
        let raw_arr = unsafe { CGWindowListCreateDescriptionFromArray(req_arr) };
        unsafe { CFRelease(req_arr as CFTypeRef) };
        if raw_arr.is_null() {
            return None;
        }
        let count = unsafe { CFArrayGetCount(raw_arr) }.max(0);
        let mut found = None;
        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(raw_arr, i) };
            if item.is_null()
                || unsafe { CFGetTypeID(item as CFTypeRef) } != unsafe { CFDictionaryGetTypeID() }
            {
                continue;
            }
            let dict = item as CFDictionaryRef;
            let num = cf_dict_i64(dict, "kCGWindowNumber").unwrap_or(0);
            if num as u32 != window_id {
                continue;
            }
            let pid = cf_dict_i64(dict, "kCGWindowOwnerPID").unwrap_or(0);
            if pid <= 0 {
                continue;
            }
            let bounds_key = CFString::new("kCGWindowBounds");
            let bptr =
                unsafe { CFDictionaryGetValue(dict, bounds_key.as_concrete_TypeRef().cast()) };
            let bounds = if !bptr.is_null()
                && unsafe { CFGetTypeID(bptr as CFTypeRef) } == unsafe { CFDictionaryGetTypeID() }
            {
                let bd = bptr as CFDictionaryRef;
                [
                    cf_dict_f64(bd, "X").unwrap_or(0.0).round() as i32,
                    cf_dict_f64(bd, "Y").unwrap_or(0.0).round() as i32,
                    cf_dict_f64(bd, "Width").unwrap_or(0.0).round().max(0.0) as i32,
                    cf_dict_f64(bd, "Height").unwrap_or(0.0).round().max(0.0) as i32,
                ]
            } else {
                [0, 0, 0, 0]
            };
            let is_on_screen = cf_dict_bool(dict, "kCGWindowIsOnscreen").unwrap_or(false);
            found = Some(WindowDesc {
                pid: pid as u32,
                bounds,
                is_on_screen,
            });
            break;
        }
        unsafe { CFRelease(raw_arr as CFTypeRef) };
        found
    }

    fn cf_dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
        let cf_key = CFString::new(key);
        let ptr = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
        if ptr.is_null() {
            return None;
        }
        if unsafe { CFGetTypeID(ptr as CFTypeRef) } != CFString::type_id() {
            return None;
        }
        let s = unsafe { CFString::wrap_under_get_rule(ptr as _) };
        Some(s.to_string())
    }

    fn is_native_file_panel_title(title: &str) -> bool {
        matches!(
            title.trim(),
            "Open"
                | "Save"
                | "Save As"
                | "Choose"
                | "Choose File"
                | "Select"
                | "Export"
                | "打开"
                | "存储"
                | "另存为"
                | "选择"
                | "选择文件"
                | "导出"
        )
    }

    /// Detects macOS out-of-process `NSOpenPanel`/`NSSavePanel` (`openAndSavePanelService` /
    /// `NSRemoteView`) file sheets whose inner file list silently drops `SLEventPostToPid`
    /// background events, allowing `delivery="auto"` to immediately escalate via FocusGuard.
    pub(super) fn is_macos_remote_file_panel_window(pid: u32, window_id: u32) -> bool {
        if window_id == 0 {
            return false;
        }
        if crate::capture::is_self_auxiliary_modal_window(window_id as u64) {
            return true;
        }
        let (bundle_opt, exec_opt, _) = pid_app_metadata(pid);
        if bundle_opt
            .as_deref()
            .is_some_and(|b| b.contains("openAndSavePanelService"))
            || exec_opt
                .as_deref()
                .is_some_and(|e| e.contains("openAndSavePanelService"))
        {
            return true;
        }
        let mut ids = [window_id as usize as *const c_void];
        let req_arr = unsafe {
            CFArrayCreate(kCFAllocatorDefault, ids.as_mut_ptr(), 1, std::ptr::null())
        };
        if req_arr.is_null() {
            return false;
        }
        let raw_arr = unsafe { CGWindowListCreateDescriptionFromArray(req_arr) };
        unsafe { CFRelease(req_arr as CFTypeRef) };
        if raw_arr.is_null() {
            return false;
        }
        let mut matched = false;
        let count = unsafe { CFArrayGetCount(raw_arr) }.max(0);
        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(raw_arr, i) };
            if item.is_null()
                || unsafe { CFGetTypeID(item as CFTypeRef) } != unsafe { CFDictionaryGetTypeID() }
            {
                continue;
            }
            let dict = item as CFDictionaryRef;
            let num = cf_dict_i64(dict, "kCGWindowNumber").unwrap_or(0);
            if num as u32 != window_id {
                continue;
            }
            let owner_name = cf_dict_string(dict, "kCGWindowOwnerName").unwrap_or_default();
            let win_name = cf_dict_string(dict, "kCGWindowName").unwrap_or_default();
            let layer = cf_dict_i64(dict, "kCGWindowLayer").unwrap_or(0);
            if owner_name.contains("openAndSavePanelService")
                || (is_native_file_panel_title(&win_name) && layer >= 0)
            {
                matched = true;
            }
            break;
        }
        unsafe { CFRelease(raw_arr as CFTypeRef) };
        matched
    }

    fn cstr_buf_to_opt(buf: &[c_char]) -> Option<String> {
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if nul == 0 {
            return None;
        }
        let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        (!s.is_empty()).then_some(s)
    }

    /// Reads `(bundle_id, executable_path, bundles_electron_or_cef)` for `pid`.
    pub(crate) fn pid_app_metadata(pid: u32) -> (Option<String>, Option<String>, bool) {
        let mut bundle_buf = [0 as c_char; 256];
        let mut exec_buf = [0 as c_char; 1024];
        let mut is_electron = false;
        let _ = unsafe {
            fabushi_pid_app_metadata(
                pid as i32,
                bundle_buf.as_mut_ptr(),
                bundle_buf.len(),
                exec_buf.as_mut_ptr(),
                exec_buf.len(),
                &mut is_electron,
            )
        };
        (
            cstr_buf_to_opt(&bundle_buf),
            cstr_buf_to_opt(&exec_buf),
            is_electron,
        )
    }

    /// Returns `true` when `pid` belongs to Chromium, Electron, or a CEF-backed app.
    pub(crate) fn is_chromium_or_electron_pid(pid: u32) -> bool {
        let (bundle_id, exec_path, bundles_electron) = pid_app_metadata(pid);
        if bundles_electron {
            return true;
        }
        let bid = bundle_id.unwrap_or_default().to_ascii_lowercase();
        let exec = exec_path.unwrap_or_default().to_ascii_lowercase();
        const CHROMIUM_PREFIXES: &[&str] = &[
            "com.google.chrome",
            "org.chromium.",
            "com.microsoft.edgemac",
            "com.brave.browser",
            "company.thebrowser.browser",
            "company.thebrowser.dia",
            "com.vivaldi.vivaldi",
            "com.operasoftware.opera",
            "com.microsoft.vscode",
            "com.todesktop.",
            "com.tinyspeck.slackmacgap",
            "com.hnc.discord",
            "notion.id",
            "md.obsidian",
            "com.github.electron",
            "com.alibaba.dingtalkmac",
            "com.electron.lark",
            "com.bytedance.feishu",
        ];
        if CHROMIUM_PREFIXES.iter().any(|p| bid.starts_with(p)) {
            return true;
        }
        exec.contains("electron")
            || exec.contains("chromium")
            || exec.contains("google chrome")
            || exec.contains("microsoft edge")
            || exec.contains("brave browser")
    }

    /// Returns `true` when `pid` belongs to an application (e.g. macOS Qt/WeChat/QQ/WeCom or
    /// Chromium/Electron) whose text input pipeline drops background `CGEventPostToPid` typing
    /// unless the window is frontmost.
    pub(crate) fn is_foreground_keyboard_required_pid(pid: u32) -> bool {
        if is_chromium_or_electron_pid(pid) {
            return true;
        }
        let (bundle_id, exec_path, _) = pid_app_metadata(pid);
        let bid = bundle_id.unwrap_or_default().to_ascii_lowercase();
        let exec = exec_path.unwrap_or_default().to_ascii_lowercase();
        const FG_KB_BUNDLE_PREFIXES: &[&str] = &[
            "com.tencent.xinwechat",
            "com.tencent.wechat",
            "com.tencent.qq",
            "com.tencent.weworkmac",
        ];
        if FG_KB_BUNDLE_PREFIXES.iter().any(|p| bid.starts_with(p)) {
            return true;
        }
        exec.contains("/wechat.app/")
            || exec.contains("/qq.app/")
            || exec.contains("/wecom.app/")
            || exec.contains("/wework.app/")
    }

    // ── Background Input Primitives ────────────────────────────────────────────

    fn private_event_source() -> Result<CfOwned, BackgroundRefusal> {
        CfOwned::new(unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE) }).ok_or_else(
            || {
                BackgroundRefusal::new(
                    "background_unavailable",
                    "CGEventSourceCreate(kCGEventSourceStatePrivate) returned NULL",
                    Some("foreground"),
                )
            },
        )
    }

    fn modifier_flags_from_list(modifiers: &[String]) -> u64 {
        let mut flags = FLAG_NULL;
        for m in modifiers {
            match m.trim().to_ascii_lowercase().as_str() {
                "cmd" | "command" | "meta" | "super" | "win" | "metaleft" | "metaright"
                | "commandleft" | "commandright" | "osleft" | "osright" => flags |= FLAG_COMMAND,
                "shift" | "shiftleft" | "shiftright" => flags |= FLAG_SHIFT,
                "alt" | "option" | "altleft" | "altright" | "optionleft" | "optionright" => {
                    flags |= FLAG_ALTERNATE
                }
                "ctrl" | "control" | "controlleft" | "controlright" => flags |= FLAG_CONTROL,
                "capslock" => flags |= FLAG_ALPHA_SHIFT,
                "fn" | "function" => flags |= FLAG_SECONDARY_FN,
                _ => {}
            }
        }
        flags
    }

    fn modifier_keycode_and_flag(m: &str) -> Option<(u16, u64)> {
        match m.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "win" | "metaleft" | "commandleft"
            | "osleft" => Some((0x37, FLAG_COMMAND)),
            "metaright" | "commandright" | "osright" => Some((0x36, FLAG_COMMAND)),
            "shift" | "shiftleft" => Some((0x38, FLAG_SHIFT)),
            "shiftright" => Some((0x3C, FLAG_SHIFT)),
            "alt" | "option" | "altleft" | "optionleft" => Some((0x3A, FLAG_ALTERNATE)),
            "altright" | "optionright" => Some((0x3D, FLAG_ALTERNATE)),
            "ctrl" | "control" | "controlleft" => Some((0x3B, FLAG_CONTROL)),
            "controlright" => Some((0x3E, FLAG_CONTROL)),
            "fn" | "function" => Some((0x3F, FLAG_SECONDARY_FN)),
            _ => None,
        }
    }

    fn next_click_group_id() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as i64
            | 1
    }

    #[allow(clippy::too_many_arguments)]
    fn build_and_post_mouse_event(
        source: &CfOwned,
        pid: u32,
        wid: u32,
        event_type: u32,
        button: u32,
        screen: (f64, f64),
        local: (f64, f64),
        phase: i64,
        click_state: i64,
        button_number: i64,
        subtype: i64,
        click_group_id: i64,
        flags: u64,
    ) -> Result<(), BackgroundRefusal> {
        let ev = CfOwned::new(unsafe {
            CGEventCreateMouseEvent(
                source.as_ptr(),
                event_type,
                CgPoint {
                    x: screen.0,
                    y: screen.1,
                },
                button,
            )
        })
        .ok_or_else(|| {
            BackgroundRefusal::new(
                "background_unavailable",
                format!("CGEventCreateMouseEvent(type={event_type}) failed"),
                Some("foreground"),
            )
        })?;

        let ptr = ev.as_ptr();
        unsafe { CGEventSetFlags(ptr, flags) };
        stamp_window_location(ptr, local.0, local.1);
        stamp_int_field(ptr, 0, phase);
        stamp_int_field(ptr, 1, click_state);
        stamp_int_field(ptr, 3, button_number);
        stamp_int_field(ptr, 7, subtype);
        stamp_int_field(ptr, 40, i64::from(pid));
        stamp_int_field(ptr, 51, i64::from(wid));
        stamp_int_field(ptr, 58, click_group_id);
        stamp_int_field(ptr, 91, i64::from(wid));
        stamp_int_field(ptr, 92, i64::from(wid));

        // CRITICAL: Mouse events MUST NOT attach `SLSEventAuthenticationMessage`.
        post_event_to_pid(pid, ptr, false);
        Ok(())
    }

    fn execute_gtk3_left_click(
        pid: u32,
        wid: u32,
        screen: (f64, f64),
        local: (f64, f64),
        window_height: f64,
        count: usize,
    ) -> Result<(), BackgroundRefusal> {
        // Tell AppKit the target GTK3 process is active without raising WindowServer z-order,
        // send NSEvent-constructed mouse events carrying windowNumber, then deactivate on exit.
        let _in_app = InAppKeyScope::enter(pid, wid, false);
        let _ = unsafe { fabushi_post_appkit_defined_event(pid as i32, wid, 1) };
        std::thread::sleep(Duration::from_millis(80));

        let mut ok = unsafe {
            fabushi_post_ns_mouse_event(
                pid as i32,
                wid,
                0,
                screen.0,
                screen.1,
                local.0,
                local.1,
                window_height,
                0,
                0.0,
            )
        };
        std::thread::sleep(Duration::from_millis(40));
        for n in 1..=count.max(1) as i64 {
            ok &= unsafe {
                fabushi_post_ns_mouse_event(
                    pid as i32,
                    wid,
                    1,
                    screen.0,
                    screen.1,
                    local.0,
                    local.1,
                    window_height,
                    n,
                    1.0,
                )
            };
            std::thread::sleep(Duration::from_millis(45));
            ok &= unsafe {
                fabushi_post_ns_mouse_event(
                    pid as i32,
                    wid,
                    2,
                    screen.0,
                    screen.1,
                    local.0,
                    local.1,
                    window_height,
                    n,
                    0.0,
                )
            };
            if n < count as i64 {
                std::thread::sleep(Duration::from_millis(60));
            }
        }
        let _ = unsafe { fabushi_post_appkit_defined_event(pid as i32, wid, 2) };
        if ok {
            Ok(())
        } else {
            Err(BackgroundRefusal::new(
                "background_unavailable",
                format!("GTK3 Quartz AppKit-activated click failed for pid {pid}"),
                Some("foreground"),
            ))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_background_click(
        pid: u32,
        wid: u32,
        screen: (f64, f64),
        local: (f64, f64),
        window_height: f64,
        button: &str,
        count: usize,
        modifiers: &[String],
        is_chromium: bool,
        toolkit: i32,
    ) -> Result<String, BackgroundRefusal> {
        let is_left = button == "left";
        if toolkit == TOOLKIT_GTK3_QUARTZ {
            if !is_left {
                return Err(BackgroundRefusal::new(
                    "background_unavailable",
                    format!(
                        "GTK3 Quartz pid {pid} self-activates on non-left background presses; retry with delivery='foreground'"
                    ),
                    Some("foreground"),
                ));
            }
            execute_gtk3_left_click(pid, wid, screen, local, window_height, count)?;
            return Ok("appkit_activated_gtk3".to_string());
        }

        let source = private_event_source()?;
        let flags = modifier_flags_from_list(modifiers);
        let group_id = next_click_group_id();
        let (down_ty, up_ty, cg_btn, btn_num) = match button {
            "right" => (
                K_CG_EVENT_RIGHT_MOUSE_DOWN,
                K_CG_EVENT_RIGHT_MOUSE_UP,
                K_CG_MOUSE_BUTTON_RIGHT,
                1i64,
            ),
            "middle" => (
                K_CG_EVENT_OTHER_MOUSE_DOWN,
                K_CG_EVENT_OTHER_MOUSE_UP,
                K_CG_MOUSE_BUTTON_CENTER,
                2i64,
            ),
            _ => (
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                K_CG_EVENT_LEFT_MOUSE_UP,
                K_CG_MOUSE_BUTTON_LEFT,
                0i64,
            ),
        };

        let _in_app = if is_chromium && is_left {
            let scope = InAppKeyScope::enter(pid, wid, false);
            std::thread::sleep(Duration::from_millis(40));
            scope
        } else {
            None
        };

        let pacing = crate::input_pacing::InputPacingConfig::from_env();
        // Step 1: leading stamped MouseMoved primer so target NSView/renderer updates cursor tracking.
        build_and_post_mouse_event(
            &source,
            pid,
            wid,
            K_CG_EVENT_MOUSE_MOVED,
            K_CG_MOUSE_BUTTON_LEFT,
            screen,
            local,
            2,
            0,
            0,
            3,
            group_id,
            flags,
        )?;
        std::thread::sleep(pacing.mouse_primer_duration());

        // Step 2 (Chromium / Electron): off-screen (-1, -1) decoy click to satisfy user-activation gate.
        if is_chromium && is_left {
            let decoy = (-1.0, -1.0);
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                K_CG_MOUSE_BUTTON_LEFT,
                decoy,
                decoy,
                1,
                1,
                0,
                3,
                group_id,
                flags,
            )?;
            std::thread::sleep(Duration::from_millis(2));
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                K_CG_EVENT_LEFT_MOUSE_UP,
                K_CG_MOUSE_BUTTON_LEFT,
                decoy,
                decoy,
                2,
                1,
                0,
                3,
                group_id,
                flags,
            )?;
            std::thread::sleep(Duration::from_millis(85));
        }

        // Step 3: target down/up pair(s) with clickState 1..=count.
        let pairs = count.clamp(1, 3);
        for idx in 1..=pairs {
            let click_state = idx as i64;
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                down_ty,
                cg_btn,
                screen,
                local,
                3,
                click_state,
                btn_num,
                3,
                group_id,
                flags,
            )?;
            std::thread::sleep(pacing.click_gap_duration());
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                up_ty,
                cg_btn,
                screen,
                local,
                3,
                click_state,
                btn_num,
                3,
                group_id,
                flags,
            )?;
            if idx < pairs {
                std::thread::sleep(pacing.multi_click_gap_duration());
            }
        }

        Ok(if is_chromium && is_left {
            "skylight_chromium_primer".to_string()
        } else {
            "skylight_pid".to_string()
        })
    }

    fn execute_background_scroll(
        pid: u32,
        wid: u32,
        screen: (f64, f64),
        local: (f64, f64),
        scroll_x: i32,
        scroll_y: i32,
        is_chromium: bool,
    ) -> Result<String, BackgroundRefusal> {
        if is_chromium {
            return Err(BackgroundRefusal::new(
                "background_unavailable",
                format!(
                    "Chromium/Electron pid {pid} drops SkyLight background scroll events; retry with delivery='foreground' (focus and cursor are restored automatically)"
                ),
                Some("foreground"),
            ));
        }
        let source = private_event_source()?;
        let group_id = next_click_group_id();
        build_and_post_mouse_event(
            &source,
            pid,
            wid,
            K_CG_EVENT_MOUSE_MOVED,
            K_CG_MOUSE_BUTTON_LEFT,
            screen,
            local,
            2,
            0,
            0,
            3,
            group_id,
            FLAG_NULL,
        )?;
        std::thread::sleep(Duration::from_millis(15));

        let ev = CfOwned::new(unsafe {
            CGEventCreateScrollWheelEvent2(
                source.as_ptr(),
                K_CG_SCROLL_EVENT_UNIT_LINE,
                2,
                scroll_y.clamp(-50, 50),
                scroll_x.clamp(-50, 50),
                0,
            )
        })
        .ok_or_else(|| {
            BackgroundRefusal::new(
                "background_unavailable",
                "CGEventCreateScrollWheelEvent2 returned NULL",
                Some("foreground"),
            )
        })?;
        let ptr = ev.as_ptr();
        unsafe {
            CGEventSetLocation(
                ptr,
                CgPoint {
                    x: screen.0,
                    y: screen.1,
                },
            );
        }
        stamp_window_location(ptr, local.0, local.1);
        stamp_int_field(ptr, 40, i64::from(pid));
        stamp_int_field(ptr, 51, i64::from(wid));
        stamp_int_field(ptr, 58, group_id);
        stamp_int_field(ptr, 91, i64::from(wid));
        stamp_int_field(ptr, 92, i64::from(wid));
        post_event_to_pid(pid, ptr, false);
        Ok("skylight_scroll".to_string())
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_background_drag(
        pid: u32,
        wid: u32,
        from_screen: (f64, f64),
        from_local: (f64, f64),
        to_screen: (f64, f64),
        to_local: (f64, f64),
        modifiers: &[String],
        is_chromium: bool,
    ) -> Result<String, BackgroundRefusal> {
        let source = private_event_source()?;
        let flags = modifier_flags_from_list(modifiers);
        let group_id = next_click_group_id();
        let _in_app = InAppKeyScope::enter(pid, wid, false);
        std::thread::sleep(Duration::from_millis(30));

        build_and_post_mouse_event(
            &source,
            pid,
            wid,
            K_CG_EVENT_MOUSE_MOVED,
            K_CG_MOUSE_BUTTON_LEFT,
            from_screen,
            from_local,
            2,
            0,
            0,
            3,
            group_id,
            flags,
        )?;
        std::thread::sleep(Duration::from_millis(15));

        if is_chromium {
            let decoy = (-1.0, -1.0);
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                K_CG_MOUSE_BUTTON_LEFT,
                decoy,
                decoy,
                1,
                1,
                0,
                3,
                group_id,
                flags,
            )?;
            std::thread::sleep(Duration::from_millis(2));
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                K_CG_EVENT_LEFT_MOUSE_UP,
                K_CG_MOUSE_BUTTON_LEFT,
                decoy,
                decoy,
                2,
                1,
                0,
                3,
                group_id,
                flags,
            )?;
            std::thread::sleep(Duration::from_millis(80));
        }

        build_and_post_mouse_event(
            &source,
            pid,
            wid,
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            K_CG_MOUSE_BUTTON_LEFT,
            from_screen,
            from_local,
            3,
            1,
            0,
            0,
            group_id,
            flags,
        )?;
        std::thread::sleep(Duration::from_millis(30));

        const DRAG_STEPS: usize = 8;
        for i in 1..=DRAG_STEPS {
            let t = i as f64 / DRAG_STEPS as f64;
            let sx = from_screen.0 + (to_screen.0 - from_screen.0) * t;
            let sy = from_screen.1 + (to_screen.1 - from_screen.1) * t;
            let lx = from_local.0 + (to_local.0 - from_local.0) * t;
            let ly = from_local.1 + (to_local.1 - from_local.1) * t;
            build_and_post_mouse_event(
                &source,
                pid,
                wid,
                K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                K_CG_MOUSE_BUTTON_LEFT,
                (sx, sy),
                (lx, ly),
                3,
                1,
                0,
                0,
                group_id,
                flags,
            )?;
            std::thread::sleep(Duration::from_millis(if i == DRAG_STEPS { 40 } else { 15 }));
        }

        build_and_post_mouse_event(
            &source,
            pid,
            wid,
            K_CG_EVENT_LEFT_MOUSE_UP,
            K_CG_MOUSE_BUTTON_LEFT,
            to_screen,
            to_local,
            3,
            1,
            0,
            0,
            group_id,
            flags,
        )?;
        Ok("skylight_drag".to_string())
    }

    fn post_bg_key_event(
        source: &CfOwned,
        pid: u32,
        wid: u32,
        keycode: u16,
        key_down: bool,
        flags: u64,
        unicode_utf16: Option<&[u16]>,
    ) -> Result<(), BackgroundRefusal> {
        let ev = CfOwned::new(unsafe {
            CGEventCreateKeyboardEvent(source.as_ptr(), keycode, key_down)
        })
        .ok_or_else(|| {
            BackgroundRefusal::new(
                "background_unavailable",
                format!("CGEventCreateKeyboardEvent(keycode={keycode}, down={key_down}) failed"),
                Some("foreground"),
            )
        })?;
        let ptr = ev.as_ptr();
        if let Some(units) = unicode_utf16 {
            unsafe { CGEventKeyboardSetUnicodeString(ptr, units.len(), units.as_ptr()) };
        }
        unsafe { CGEventSetFlags(ptr, flags) };
        stamp_int_field(ptr, 40, i64::from(pid));
        stamp_int_field(ptr, 51, i64::from(wid));
        // Keyboard events carry `SLSEventAuthenticationMessage` (with macOS 14 selector guard).
        post_event_to_pid(pid, ptr, true);
        Ok(())
    }

    /// Tries macOS Accessibility `AXSelectedText` insertion on the focused element of `pid`,
    /// polling `AXValue` every 10ms up to 200ms with CRLF/NBSP normalization before falling back
    /// to `AXValue` (stripping Electron's lone `"\n"` empty-block sentinel).
    pub(crate) fn try_ax_type_focused_with_settle(pid: u32, text: &str) -> bool {
        if text.is_empty() || crate::is_headless_test_env() {
            return false;
        }
        unsafe extern "C" {
            fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
            fn AXUIElementCopyAttributeValue(
                element: *const c_void,
                attribute: core_foundation_sys::string::CFStringRef,
                value: *mut CFTypeRef,
            ) -> i32;
            fn AXUIElementSetAttributeValue(
                element: *const c_void,
                attribute: core_foundation_sys::string::CFStringRef,
                value: CFTypeRef,
            ) -> i32;
        }
        let read_cf_string = |el: *const c_void, attr_name: &str| -> Option<String> {
            let attr = CFString::new(attr_name);
            let mut raw: CFTypeRef = std::ptr::null();
            let rc = unsafe {
                AXUIElementCopyAttributeValue(el, attr.as_concrete_TypeRef(), &mut raw)
            };
            if rc != 0 || raw.is_null() {
                return None;
            }
            if unsafe { CFGetTypeID(raw) } != CFString::type_id() {
                unsafe { CFRelease(raw) };
                return None;
            }
            let s = unsafe { CFString::wrap_under_create_rule(raw as _) };
            Some(s.to_string())
        };

        let app = unsafe { AXUIElementCreateApplication(pid as i32) };
        if app.is_null() {
            return false;
        }
        let focus_attr = CFString::new("AXFocusedUIElement");
        let mut focused_raw: CFTypeRef = std::ptr::null();
        let rc = unsafe {
            AXUIElementCopyAttributeValue(app, focus_attr.as_concrete_TypeRef(), &mut focused_raw)
        };
        unsafe { CFRelease(app) };
        if rc != 0 || focused_raw.is_null() {
            return false;
        }
        let focused = focused_raw as *const c_void;
        let role = read_cf_string(focused, "AXRole").unwrap_or_default();
        let subrole = read_cf_string(focused, "AXSubrole");
        if role == "AXSecureTextField" || subrole.as_deref() == Some("AXSecureTextField") {
            unsafe { CFRelease(focused_raw) };
            return false;
        }

        let before = read_cf_string(focused, "AXValue").unwrap_or_default();
        let sel_attr = CFString::new("AXSelectedText");
        let cf_text = CFString::new(text);
        let sel_rc = unsafe {
            AXUIElementSetAttributeValue(
                focused,
                sel_attr.as_concrete_TypeRef(),
                cf_text.as_CFTypeRef(),
            )
        };
        if sel_rc == 0 {
            let deadline = std::time::Instant::now() + Duration::from_millis(200);
            while std::time::Instant::now() < deadline {
                if let Some(after) = read_cf_string(focused, "AXValue") {
                    if crate::platform_guards::did_ax_insert_settle(&before, &after, text) {
                        unsafe { CFRelease(focused_raw) };
                        return true;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        // Fallback to AXValue when existing value is empty (or Electron's lone "\n" sentinel).
        let base = crate::platform_guards::strip_electron_empty_sentinel(&before);
        let next_val = if base.is_empty() {
            text.to_string()
        } else {
            format!("{base}{text}")
        };
        let val_attr = CFString::new("AXValue");
        let cf_next = CFString::new(&next_val);
        let val_rc = unsafe {
            AXUIElementSetAttributeValue(
                focused,
                val_attr.as_concrete_TypeRef(),
                cf_next.as_CFTypeRef(),
            )
        };
        let settled = val_rc == 0
            && read_cf_string(focused, "AXValue")
                .is_some_and(|after| crate::platform_guards::did_ax_insert_settle(&before, &after, text));
        unsafe { CFRelease(focused_raw) };
        settled
    }

    fn execute_background_type(pid: u32, wid: u32, text: &str) -> Result<String, BackgroundRefusal> {
        if crate::macos_permissions::is_secure_event_input_enabled() {
            return Err(BackgroundRefusal::new(
                "secure_input_active",
                "macOS Secure Event Input is active (password field or Keychain); refusing background keyboard typing",
                None::<&str>,
            ));
        }
        if is_chromium_or_electron_pid(pid) && try_ax_type_focused_with_settle(pid, text) {
            return Ok("ax_selected_text_settled".to_string());
        }
        if is_foreground_keyboard_required_pid(pid) {
            return Err(BackgroundRefusal::new(
                "background_unavailable",
                format!(
                    "target app pid {pid} (Qt/WeChat/QQ/WeCom/Chromium/Electron) drops background CGEvent keyboard typing; escalate with delivery='foreground' or delivery='auto'"
                ),
                Some("foreground"),
            ));
        }
        if crate::input_pacing::needs_clipboard_paste(text) {
            return Err(BackgroundRefusal::new(
                "background_unavailable",
                format!(
                    "non-ASCII/CJK/multi-line text in pid {pid} requires foreground clipboard-guarded paste to avoid Qt/Electron/IME silent drops; escalate with delivery='foreground' or delivery='auto'"
                ),
                Some("foreground"),
            ));
        }
        let source = private_event_source()?;
        // Prime target window as in-app key window without raising or stealing user focus.
        let _key_scope = InAppKeyScope::enter(pid, wid, true);
        std::thread::sleep(Duration::from_millis(30));

        for seg in split_text_for_macos_cgevent(text) {
            match seg {
                MacOsTextSegment::Return => {
                    post_bg_key_event(&source, pid, wid, 0x24, true, FLAG_NULL, None)?;
                    std::thread::sleep(Duration::from_millis(6));
                    post_bg_key_event(&source, pid, wid, 0x24, false, FLAG_NULL, None)?;
                    std::thread::sleep(Duration::from_millis(6));
                }
                MacOsTextSegment::Tab => {
                    post_bg_key_event(&source, pid, wid, 0x30, true, FLAG_NULL, None)?;
                    std::thread::sleep(Duration::from_millis(6));
                    post_bg_key_event(&source, pid, wid, 0x30, false, FLAG_NULL, None)?;
                    std::thread::sleep(Duration::from_millis(6));
                }
                MacOsTextSegment::TextChunk(chunk) => {
                    let utf16: Vec<u16> = chunk.encode_utf16().collect();
                    post_bg_key_event(&source, pid, wid, 0, true, FLAG_NULL, Some(&utf16))?;
                    std::thread::sleep(Duration::from_millis(4));
                    post_bg_key_event(&source, pid, wid, 0, false, FLAG_NULL, Some(&utf16))?;
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
        }
        // Allow target app runloop to drain posted key events before InAppKeyScope::drop deactivates it.
        std::thread::sleep(Duration::from_millis(20));
        Ok("skylight_keyboard_auth".to_string())
    }

    fn execute_background_key(
        pid: u32,
        wid: u32,
        action: &str,
        key_str: &str,
        modifiers: &[String],
    ) -> Result<String, BackgroundRefusal> {
        if crate::macos_permissions::is_secure_event_input_enabled() {
            return Err(BackgroundRefusal::new(
                "secure_input_active",
                "macOS Secure Event Input is active; refusing background key synthesis",
                None::<&str>,
            ));
        }
        let source = private_event_source()?;
        let _key_scope = InAppKeyScope::enter(pid, wid, true);
        std::thread::sleep(Duration::from_millis(30));

        let trimmed = key_str.trim();
        let (keycode, extra_flags) = if trimmed == "+" || trimmed.eq_ignore_ascii_case("plus") {
            (0x18u16, FLAG_SHIFT)
        } else if !is_modifier_key(trimmed) && trimmed.chars().count() == 1 {
            let ch = trimmed.chars().next().unwrap_or('\0');
            if let Some((dyn_vk, dyn_flags)) =
                crate::macos_permissions::resolve_dynamic_macos_keycode(ch)
            {
                (dyn_vk, dyn_flags)
            } else {
                let code = macos_virtual_keycode(trimmed).ok_or_else(|| {
                    BackgroundRefusal::new(
                        "invalid_argument",
                        format!("unsupported macOS virtual key '{trimmed}'"),
                        None::<&str>,
                    )
                })?;
                (code, FLAG_NULL)
            }
        } else {
            let code = macos_virtual_keycode(trimmed).ok_or_else(|| {
                BackgroundRefusal::new(
                    "invalid_argument",
                    format!("unsupported macOS virtual key '{trimmed}'"),
                    None::<&str>,
                )
            })?;
            (code, FLAG_NULL)
        };

        if is_modifier_key(trimmed) {
            let flag = modifier_flags_from_list(&[trimmed.to_string()]);
            if action != "key_up" {
                post_bg_key_event(&source, pid, wid, keycode, true, flag, None)?;
                std::thread::sleep(Duration::from_millis(8));
            }
            if action != "key_down" {
                post_bg_key_event(&source, pid, wid, keycode, false, FLAG_NULL, None)?;
            }
            return Ok("skylight_keyboard_auth".to_string());
        }

        let mut mod_list: Vec<(u16, u64)> = Vec::new();
        let mut active_flags = extra_flags;
        for m in modifiers {
            if let Some((mc, mf)) = modifier_keycode_and_flag(m) {
                if !mod_list.iter().any(|&(c, _)| c == mc) {
                    mod_list.push((mc, mf));
                }
            }
        }

        if action != "key_down" && action != "key_up" {
            for &(mc, mf) in &mod_list {
                active_flags |= mf;
                post_bg_key_event(&source, pid, wid, mc, true, active_flags, None)?;
                std::thread::sleep(Duration::from_millis(6));
            }
        } else {
            active_flags |= modifier_flags_from_list(modifiers);
        }

        if action != "key_up" {
            post_bg_key_event(&source, pid, wid, keycode, true, active_flags, None)?;
            std::thread::sleep(Duration::from_millis(8));
        }
        if action != "key_down" {
            // Omit Command on key-up so background Mac Catalyst apps do not latch the shortcut.
            let up_flags = active_flags & !FLAG_COMMAND;
            post_bg_key_event(&source, pid, wid, keycode, false, up_flags, None)?;
            std::thread::sleep(Duration::from_millis(6));
        }

        if action != "key_down" && action != "key_up" {
            for &(mc, mf) in mod_list.iter().rev() {
                active_flags &= !mf;
                post_bg_key_event(&source, pid, wid, mc, false, active_flags, None)?;
                std::thread::sleep(Duration::from_millis(6));
            }
        }
        // Allow target app runloop to drain posted key events before InAppKeyScope::drop deactivates it.
        std::thread::sleep(Duration::from_millis(20));
        Ok("skylight_keyboard_auth".to_string())
    }

    // ── Public Entry Points ────────────────────────────────────────────────────

    /// Returns `true` when macOS native per-PID/window background input delivery is available.
    pub fn supports_background_window_input() -> bool {
        if crate::is_headless_test_env() {
            return true;
        }
        unsafe { AXIsProcessTrusted() }
    }

    /// Executes a background mouse, scroll, drag, or keyboard action directly against
    /// `(req.pid, req.window_id)` without stealing foreground focus or moving the user's cursor.
    ///
    /// `req.x`/`req.y`/`req.end_x`/`req.end_y` are window-local logical coordinates relative to
    /// the target window's top-left origin.
    pub fn execute_window_background(
        req: &WindowBackgroundRequest,
    ) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(BackgroundRefusal::new(
                "permission_denied",
                "macOS Accessibility permission is required for background window input",
                None::<&str>,
            ));
        }
        let wid = u32::try_from(req.window_id)
            .ok()
            .filter(|&w| w != 0)
            .ok_or_else(|| {
                BackgroundRefusal::new(
                    "window_not_found",
                    format!("invalid macOS CGWindowID {}", req.window_id),
                    None::<&str>,
                )
            })?;
        if req.pid == 0 {
            return Err(BackgroundRefusal::new(
                "window_not_found",
                "target PID must be non-zero",
                None::<&str>,
            ));
        }

        let live_desc = describe_window_by_id(wid).ok_or_else(|| {
            BackgroundRefusal::new(
                "window_not_found",
                format!("macOS window {wid} no longer exists; re-run list_windows"),
                None::<&str>,
            )
        })?;
        if live_desc.pid != req.pid {
            return Err(BackgroundRefusal::new(
                "owner_pid_mismatch",
                format!(
                    "macOS window {wid} is owned by pid {}, not requested pid {}",
                    live_desc.pid, req.pid
                ),
                None::<&str>,
            ));
        }

        let bounds = if live_desc.bounds[2] > 0 && live_desc.bounds[3] > 0 {
            live_desc.bounds
        } else {
            req.window_bounds.unwrap_or(live_desc.bounds)
        };
        if bounds[2] <= 0 || bounds[3] <= 0 {
            return Err(BackgroundRefusal::new(
                "minimized_or_hidden_window",
                format!("macOS window {wid} has empty bounds {:?}; use semantic AX or foreground delivery", bounds),
                Some("foreground"),
            ));
        }

        let act = req.action.trim().to_ascii_lowercase();
        if is_macos_remote_file_panel_window(req.pid, wid) {
            return Err(BackgroundRefusal::new(
                "background_unavailable",
                format!(
                    "macOS NSOpenPanel/NSSavePanel remote file dialog (wid={wid}, pid={}) hosts its file view in out-of-process NSRemoteView and drops background SLEventPostToPid input; escalate via FocusGuard foreground delivery",
                    req.pid
                ),
                Some("foreground"),
            ));
        }
        let toolkit = unsafe { fabushi_detect_pointer_toolkit(req.pid as i32) };
        let is_chromium = is_chromium_or_electron_pid(req.pid);

        let is_pointer_action = matches!(
            act.as_str(),
            "click"
                | "left_click"
                | "right_click"
                | "middle_click"
                | "double_click"
                | "move"
                | "move_cursor"
                | "mouse_move"
                | "hover"
                | "scroll"
                | "scroll_wheel"
                | "drag"
        );
        if is_pointer_action {
            match toolkit {
                TOOLKIT_TK => {
                    return Err(BackgroundRefusal::new(
                        "background_unavailable",
                        format!(
                            "Tk toolkit in pid {} reads the hardware pointer position and cannot be clicked in background; retry with delivery='foreground'",
                            req.pid
                        ),
                        Some("foreground"),
                    ));
                }
                TOOLKIT_VCL => {
                    return Err(BackgroundRefusal::new(
                        "background_unavailable",
                        format!(
                            "LibreOffice VCL in pid {} drops background PID-routed mouse events; retry with delivery='foreground'",
                            req.pid
                        ),
                        Some("foreground"),
                    ));
                }
                TOOLKIT_CANVAS_GAME => {
                    return Err(BackgroundRefusal::new(
                        "background_unavailable",
                        format!(
                            "Canvas/Game engine in pid {} ignores SkyLight background pointer events; retry with delivery='foreground'",
                            req.pid
                        ),
                        Some("foreground"),
                    ));
                }
                TOOLKIT_GTK3_QUARTZ
                    if !matches!(act.as_str(), "click" | "left_click" | "double_click") =>
                {
                    return Err(BackgroundRefusal::new(
                        "background_unavailable",
                        format!(
                            "GTK3 Quartz in pid {} only supports background left-clicks via AppKit activation; retry '{act}' with delivery='foreground'",
                            req.pid
                        ),
                        Some("foreground"),
                    ));
                }
                _ => {}
            }
        }

        let focus_guard = install_focus_steal_guard(req.pid, None);

        let resolve_point = |x: Option<i32>, y: Option<i32>| -> ((f64, f64), (f64, f64)) {
            let lx = x.map(f64::from).unwrap_or_else(|| f64::from(bounds[2]) / 2.0);
            let ly = y.map(f64::from).unwrap_or_else(|| f64::from(bounds[3]) / 2.0);
            let sx = f64::from(bounds[0]) + lx;
            let sy = f64::from(bounds[1]) + ly;
            ((sx, sy), (lx, ly))
        };

        let result: Result<(Option<(i32, i32)>, String, String), BackgroundRefusal> =
            match act.as_str() {
                "click" | "left_click" | "double_click" | "right_click" | "middle_click" => {
                    let ((sx, sy), (lx, ly)) = resolve_point(req.x, req.y);
                    let button = match act.as_str() {
                        "right_click" => "right",
                        "middle_click" => "middle",
                        _ => "left",
                    };
                    let count = if act == "double_click" { 2 } else { 1 };
                    let route = execute_background_click(
                        req.pid,
                        wid,
                        (sx, sy),
                        (lx, ly),
                        f64::from(bounds[3]),
                        button,
                        count,
                        &req.modifiers,
                        is_chromium,
                        toolkit,
                    )?;
                    let pos = (sx.round() as i32, sy.round() as i32);
                    Ok((
                        Some(pos),
                        route,
                        format!(
                            "background {act} delivered to pid={} window_id={} at local=({:.0},{:.0}) screen=({}, {})",
                            req.pid, wid, lx, ly, pos.0, pos.1
                        ),
                    ))
                }
                "move" | "move_cursor" | "mouse_move" | "hover" => {
                    let ((sx, sy), (lx, ly)) = resolve_point(req.x, req.y);
                    let pos = (sx.round() as i32, sy.round() as i32);
                    if act == "hover" {
                        let _ = crate::ax_platform::macos::hit_test_and_perform_background(
                            req.pid,
                            req.window_id,
                            pos.0,
                            pos.1,
                            "AXShowAlternateUI",
                            None,
                        );
                    }
                    let source = private_event_source()?;
                    let group_id = next_click_group_id();
                    build_and_post_mouse_event(
                        &source,
                        req.pid,
                        wid,
                        K_CG_EVENT_MOUSE_MOVED,
                        K_CG_MOUSE_BUTTON_LEFT,
                        (sx, sy),
                        (lx, ly),
                        2,
                        0,
                        0,
                        3,
                        group_id,
                        modifier_flags_from_list(&req.modifiers),
                    )?;
                    Ok((
                        Some(pos),
                        "skylight_move".to_string(),
                        format!(
                            "background {act} delivered to pid={} window_id={} at screen=({}, {})",
                            req.pid, wid, pos.0, pos.1
                        ),
                    ))
                }
                "scroll" | "scroll_wheel" => {
                    let ((sx, sy), (lx, ly)) = resolve_point(req.x, req.y);
                    let dx = req.scroll_x.unwrap_or(0);
                    let dy = req
                        .scroll_y
                        .or_else(|| req.text.as_deref().and_then(|t| t.trim().parse::<i32>().ok()))
                        .unwrap_or(-3);
                    let route = execute_background_scroll(
                        req.pid,
                        wid,
                        (sx, sy),
                        (lx, ly),
                        dx,
                        dy,
                        is_chromium,
                    )?;
                    let pos = (sx.round() as i32, sy.round() as i32);
                    Ok((
                        Some(pos),
                        route,
                        format!(
                            "background scroll ({dx}, {dy}) delivered to pid={} window_id={} at ({}, {})",
                            req.pid, wid, pos.0, pos.1
                        ),
                    ))
                }
                "drag" => {
                    let (Some(ex), Some(ey)) = (req.end_x, req.end_y) else {
                        return Err(BackgroundRefusal::new(
                            "invalid_argument",
                            "drag requires both end_x and end_y coordinates",
                            None::<&str>,
                        ));
                    };
                    let ((sx0, sy0), (lx0, ly0)) = resolve_point(req.x, req.y);
                    let ((sx1, sy1), (lx1, ly1)) = resolve_point(Some(ex), Some(ey));
                    let route = execute_background_drag(
                        req.pid,
                        wid,
                        (sx0, sy0),
                        (lx0, ly0),
                        (sx1, sy1),
                        (lx1, ly1),
                        &req.modifiers,
                        is_chromium,
                    )?;
                    let end_pos = (sx1.round() as i32, sy1.round() as i32);
                    Ok((
                        Some(end_pos),
                        route,
                        format!(
                            "background drag delivered to pid={} window_id={} from ({:.0},{:.0}) to ({:.0},{:.0})",
                            req.pid, wid, lx0, ly0, lx1, ly1
                        ),
                    ))
                }
                "type" | "type_string" | "text" => {
                    let text = req.text.as_deref().unwrap_or("");
                    let route = execute_background_type(req.pid, wid, text)?;
                    Ok((
                        None,
                        route,
                        format!(
                            "background typed {} chars to pid={} window_id={} without stealing focus",
                            text.chars().count(),
                            req.pid,
                            wid
                        ),
                    ))
                }
                "key" | "key_press" | "press" | "hotkey" | "key_down" | "key_up" => {
                    let key_str = req.key.as_deref().ok_or_else(|| {
                        BackgroundRefusal::new(
                            "invalid_argument",
                            format!("keyboard action '{act}' requires 'key'"),
                            None::<&str>,
                        )
                    })?;
                    let route =
                        execute_background_key(req.pid, wid, &act, key_str, &req.modifiers)?;
                    Ok((
                        None,
                        route,
                        format!(
                            "background key '{key_str}' (modifiers={:?}) delivered to pid={} window_id={}",
                            req.modifiers, req.pid, wid
                        ),
                    ))
                }
                other => Err(BackgroundRefusal::new(
                    "background_unavailable",
                    format!("action '{other}' is not supported by macOS background window input"),
                    Some("foreground"),
                )),
            };

        // Brief settle so any reflexive activation notification fires while the guard is still live.
        std::thread::sleep(Duration::from_millis(35));
        let focus_restored = focus_guard.map(|g| g.finish()).unwrap_or(false);

        let (cursor_pos, route, detail) = result?;
        Ok(BackgroundInputOutcome {
            cursor_pos,
            focus_restored,
            route,
            detail,
        })
    }

    fn parse_fast_button(button: &str) -> (u32, u32, u32, u32, i64) {
        match button.trim().to_ascii_lowercase().as_str() {
            "right" => (
                K_CG_EVENT_RIGHT_MOUSE_DOWN,
                K_CG_EVENT_RIGHT_MOUSE_DRAGGED,
                K_CG_EVENT_RIGHT_MOUSE_UP,
                K_CG_MOUSE_BUTTON_RIGHT,
                1i64,
            ),
            "middle" | "center" => (
                K_CG_EVENT_OTHER_MOUSE_DOWN,
                K_CG_EVENT_OTHER_MOUSE_DRAGGED,
                K_CG_EVENT_OTHER_MOUSE_UP,
                K_CG_MOUSE_BUTTON_CENTER,
                2i64,
            ),
            _ => (
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                K_CG_EVENT_LEFT_MOUSE_UP,
                K_CG_MOUSE_BUTTON_LEFT,
                0i64,
            ),
        }
    }

    /// Installs a non-blocking, short-timeout (250ms) focus-steal guard for discrete `MouseDown`
    /// events without ever sleeping on the input thread, reusing a single slot across rapid clicks.
    fn install_fast_mouse_down_focus_guard(target_pid: u32) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST_FAST_GUARD_LEASE: AtomicU64 = AtomicU64::new(0);
        const FAST_GUARD_TIMEOUT_MS: u64 = 250;

        if crate::is_headless_test_env() {
            return;
        }
        let Some(restore_pid) = frontmost_pid_live() else {
            return;
        };
        if restore_pid == 0 || (target_pid != 0 && restore_pid == target_pid) {
            return;
        }
        let prev = LAST_FAST_GUARD_LEASE.swap(0, Ordering::AcqRel);
        if prev != 0 {
            unsafe {
                let _ = fabushi_focus_steal_guard_end(prev);
            }
        }
        let lease = unsafe {
            fabushi_focus_steal_guard_begin(
                target_pid as i32,
                restore_pid as i32,
                FAST_GUARD_TIMEOUT_MS,
            )
        };
        if lease != 0 {
            LAST_FAST_GUARD_LEASE.store(lease, Ordering::Release);
        }
    }

    fn execute_fast_background_text(
        source: &CfOwned,
        pid: u32,
        wid: u32,
        text: &str,
    ) -> Result<(), BackgroundRefusal> {
        for seg in split_text_for_macos_cgevent(text) {
            match seg {
                MacOsTextSegment::Return => {
                    post_bg_key_event(source, pid, wid, 0x24, true, FLAG_NULL, None)?;
                    std::thread::sleep(Duration::from_millis(2));
                    post_bg_key_event(source, pid, wid, 0x24, false, FLAG_NULL, None)?;
                }
                MacOsTextSegment::Tab => {
                    post_bg_key_event(source, pid, wid, 0x30, true, FLAG_NULL, None)?;
                    std::thread::sleep(Duration::from_millis(2));
                    post_bg_key_event(source, pid, wid, 0x30, false, FLAG_NULL, None)?;
                }
                MacOsTextSegment::TextChunk(chunk) => {
                    let utf16: Vec<u16> = chunk.encode_utf16().collect();
                    post_bg_key_event(source, pid, wid, 0, true, FLAG_NULL, Some(&utf16))?;
                    std::thread::sleep(Duration::from_millis(2));
                    post_bg_key_event(source, pid, wid, 0, false, FLAG_NULL, Some(&utf16))?;
                }
            }
        }
        Ok(())
    }

    fn execute_fast_background_key(
        pid: u32,
        wid: u32,
        action: &str,
        key: Option<&str>,
        text: Option<&str>,
        modifiers: &[String],
    ) -> Result<String, BackgroundRefusal> {
        let source = private_event_source()?;
        // Zero-sleep AppKit in-app key record so background AppKit text responders accept keystrokes.
        let _key_scope = InAppKeyScope::enter(pid, wid, false);

        let act = action.trim().to_ascii_lowercase();
        if act == "release_all" {
            for code in [0x37u16, 0x36, 0x38, 0x3C, 0x3A, 0x3D, 0x3B, 0x3E] {
                let _ = post_bg_key_event(&source, pid, wid, code, false, FLAG_NULL, None);
            }
            return Ok("skylight_human_fast_key".to_string());
        }

        if matches!(act.as_str(), "type" | "type_string" | "text")
            || (act.is_empty() && key.is_none() && text.is_some())
        {
            execute_fast_background_text(&source, pid, wid, text.unwrap_or(""))?;
            return Ok("skylight_human_fast_text".to_string());
        }

        let Some(raw_key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
            if let Some(txt) = text.filter(|t| !t.is_empty()) {
                execute_fast_background_text(&source, pid, wid, txt)?;
                return Ok("skylight_human_fast_text".to_string());
            }
            return Err(BackgroundRefusal::new(
                "invalid_argument",
                format!("human fast key action '{act}' requires 'key' or 'text'"),
                None::<&str>,
            ));
        };

        let (keycode, extra_flags) = if raw_key == "+" || raw_key.eq_ignore_ascii_case("plus") {
            (0x18u16, FLAG_SHIFT)
        } else {
            let code = macos_virtual_keycode(raw_key).ok_or_else(|| {
                BackgroundRefusal::new(
                    "invalid_argument",
                    format!("unsupported macOS virtual key '{raw_key}'"),
                    None::<&str>,
                )
            })?;
            (code, FLAG_NULL)
        };

        if is_modifier_key(raw_key) {
            let flag = modifier_flags_from_list(&[raw_key.to_string()]);
            match act.as_str() {
                "key_down" | "down" => {
                    post_bg_key_event(&source, pid, wid, keycode, true, flag, None)?;
                }
                "key_up" | "up" => {
                    post_bg_key_event(&source, pid, wid, keycode, false, FLAG_NULL, None)?;
                }
                _ => {
                    post_bg_key_event(&source, pid, wid, keycode, true, flag, None)?;
                    std::thread::sleep(Duration::from_millis(2));
                    post_bg_key_event(&source, pid, wid, keycode, false, FLAG_NULL, None)?;
                }
            }
            return Ok("skylight_human_fast_key".to_string());
        }

        let is_down_only = matches!(act.as_str(), "key_down" | "down");
        let is_up_only = matches!(act.as_str(), "key_up" | "up");
        let is_pair = !is_down_only && !is_up_only;

        let mut mod_list: Vec<(u16, u64)> = Vec::new();
        let mut active_flags = extra_flags;
        for m in modifiers {
            if let Some((mc, mf)) = modifier_keycode_and_flag(m) {
                if !mod_list.iter().any(|&(c, _)| c == mc) {
                    mod_list.push((mc, mf));
                }
            }
        }

        if is_pair {
            for &(mc, mf) in &mod_list {
                active_flags |= mf;
                post_bg_key_event(&source, pid, wid, mc, true, active_flags, None)?;
            }
        } else {
            active_flags |= modifier_flags_from_list(modifiers);
        }

        if !is_up_only {
            post_bg_key_event(&source, pid, wid, keycode, true, active_flags, None)?;
        }
        if is_pair {
            std::thread::sleep(Duration::from_millis(2));
        }
        if !is_down_only {
            let up_flags = active_flags & !FLAG_COMMAND;
            post_bg_key_event(&source, pid, wid, keycode, false, up_flags, None)?;
        }

        if is_pair {
            for &(mc, mf) in mod_list.iter().rev() {
                active_flags &= !mf;
                post_bg_key_event(&source, pid, wid, mc, false, active_flags, None)?;
            }
        }

        Ok("skylight_human_fast_key".to_string())
    }

    /// Zero-sleep human takeover background window input delivery for macOS (`SLEventPostToPid`).
    ///
    /// Delivers discrete `MouseMove` (or `*MouseDragged`), `MouseDown`, `MouseUp`, `Scroll`, and
    /// `Key` events with 0ms pointer/scroll sleep, no `mouse_primer` / `click_gap` / trailing 35ms
    /// settle, and a non-blocking short-timeout `FocusStealGuard` on `MouseDown` only.
    pub fn execute_window_background_human_fast(
        req: &WindowHumanFastInputRequest,
    ) -> Result<BackgroundInputOutcome, BackgroundRefusal> {
        if !unsafe { AXIsProcessTrusted() } {
            return Err(BackgroundRefusal::new(
                "permission_denied",
                "macOS Accessibility permission is required for background window input",
                None::<&str>,
            ));
        }
        let wid = u32::try_from(req.window_id)
            .ok()
            .filter(|&w| w != 0)
            .ok_or_else(|| {
                BackgroundRefusal::new(
                    "window_not_found",
                    format!("invalid macOS CGWindowID {}", req.window_id),
                    None::<&str>,
                )
            })?;
        if req.pid == 0 {
            return Err(BackgroundRefusal::new(
                "window_not_found",
                "target PID must be non-zero",
                None::<&str>,
            ));
        }

        let bounds = if let Some(b) = req.window_bounds.filter(|b| b[2] > 0 && b[3] > 0) {
            b
        } else {
            let live_desc = describe_window_by_id(wid).ok_or_else(|| {
                BackgroundRefusal::new(
                    "window_not_found",
                    format!("macOS window {wid} no longer exists"),
                    None::<&str>,
                )
            })?;
            if live_desc.pid != req.pid {
                return Err(BackgroundRefusal::new(
                    "owner_pid_mismatch",
                    format!(
                        "macOS window {wid} is owned by pid {}, not requested pid {}",
                        live_desc.pid, req.pid
                    ),
                    None::<&str>,
                ));
            }
            if live_desc.bounds[2] <= 0 || live_desc.bounds[3] <= 0 {
                return Err(BackgroundRefusal::new(
                    "minimized_or_hidden_window",
                    format!("macOS window {wid} has empty bounds {:?}", live_desc.bounds),
                    Some("foreground"),
                ));
            }
            live_desc.bounds
        };

        let resolve_xy = |x: i32, y: i32| -> ((f64, f64), (f64, f64)) {
            let lx = f64::from(x);
            let ly = f64::from(y);
            let sx = f64::from(bounds[0]) + lx;
            let sy = f64::from(bounds[1]) + ly;
            ((sx, sy), (lx, ly))
        };

        match &req.kind {
            HumanTakeoverInputKind::MouseMove {
                x,
                y,
                pressed_button,
                modifiers,
            } => {
                let ((sx, sy), (lx, ly)) = resolve_xy(*x, *y);
                let source = private_event_source()?;
                let flags = modifier_flags_from_list(modifiers);
                let group_id = next_click_group_id();
                let route = if let Some(btn_str) =
                    pressed_button.as_deref().filter(|s| !s.trim().is_empty())
                {
                    let (_, drag_ty, _, cg_btn, btn_num) = parse_fast_button(btn_str);
                    build_and_post_mouse_event(
                        &source,
                        req.pid,
                        wid,
                        drag_ty,
                        cg_btn,
                        (sx, sy),
                        (lx, ly),
                        3,
                        1,
                        btn_num,
                        0,
                        group_id,
                        flags,
                    )?;
                    "skylight_human_fast_drag"
                } else {
                    build_and_post_mouse_event(
                        &source,
                        req.pid,
                        wid,
                        K_CG_EVENT_MOUSE_MOVED,
                        K_CG_MOUSE_BUTTON_LEFT,
                        (sx, sy),
                        (lx, ly),
                        2,
                        0,
                        0,
                        3,
                        group_id,
                        flags,
                    )?;
                    "skylight_human_fast_move"
                };
                let pos = (sx.round() as i32, sy.round() as i32);
                Ok(BackgroundInputOutcome {
                    cursor_pos: Some(pos),
                    focus_restored: false,
                    route: route.to_string(),
                    detail: format!(
                        "fast {route} delivered to pid={} window_id={} at ({}, {})",
                        req.pid, wid, pos.0, pos.1
                    ),
                })
            }
            HumanTakeoverInputKind::MouseDown {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                install_fast_mouse_down_focus_guard(req.pid);
                let ((sx, sy), (lx, ly)) = resolve_xy(*x, *y);
                let (down_ty, _, _, cg_btn, btn_num) = parse_fast_button(button);
                let source = private_event_source()?;
                let flags = modifier_flags_from_list(modifiers);
                let group_id = next_click_group_id();
                let click_state = i64::from((*click_count).max(1));
                build_and_post_mouse_event(
                    &source,
                    req.pid,
                    wid,
                    down_ty,
                    cg_btn,
                    (sx, sy),
                    (lx, ly),
                    3,
                    click_state,
                    btn_num,
                    3,
                    group_id,
                    flags,
                )?;
                let pos = (sx.round() as i32, sy.round() as i32);
                Ok(BackgroundInputOutcome {
                    cursor_pos: Some(pos),
                    focus_restored: false,
                    route: "skylight_human_fast_mouse_down".to_string(),
                    detail: format!(
                        "fast mouse_down ({button}, clicks={click_state}) delivered to pid={} window_id={} at ({}, {})",
                        req.pid, wid, pos.0, pos.1
                    ),
                })
            }
            HumanTakeoverInputKind::MouseUp {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                let ((sx, sy), (lx, ly)) = resolve_xy(*x, *y);
                let (_, _, up_ty, cg_btn, btn_num) = parse_fast_button(button);
                let source = private_event_source()?;
                let flags = modifier_flags_from_list(modifiers);
                let group_id = next_click_group_id();
                let click_state = i64::from((*click_count).max(1));
                build_and_post_mouse_event(
                    &source,
                    req.pid,
                    wid,
                    up_ty,
                    cg_btn,
                    (sx, sy),
                    (lx, ly),
                    3,
                    click_state,
                    btn_num,
                    3,
                    group_id,
                    flags,
                )?;
                let pos = (sx.round() as i32, sy.round() as i32);
                Ok(BackgroundInputOutcome {
                    cursor_pos: Some(pos),
                    focus_restored: false,
                    route: "skylight_human_fast_mouse_up".to_string(),
                    detail: format!(
                        "fast mouse_up ({button}, clicks={click_state}) delivered to pid={} window_id={} at ({}, {})",
                        req.pid, wid, pos.0, pos.1
                    ),
                })
            }
            HumanTakeoverInputKind::Scroll {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => {
                let ((sx, sy), (lx, ly)) = resolve_xy(*x, *y);
                let source = private_event_source()?;
                let group_id = next_click_group_id();
                let ev = CfOwned::new(unsafe {
                    CGEventCreateScrollWheelEvent2(
                        source.as_ptr(),
                        K_CG_SCROLL_EVENT_UNIT_LINE,
                        2,
                        (*dy).clamp(-120, 120),
                        (*dx).clamp(-120, 120),
                        0,
                    )
                })
                .ok_or_else(|| {
                    BackgroundRefusal::new(
                        "background_unavailable",
                        "CGEventCreateScrollWheelEvent2 returned NULL",
                        Some("foreground"),
                    )
                })?;
                let ptr = ev.as_ptr();
                unsafe {
                    CGEventSetFlags(ptr, modifier_flags_from_list(modifiers));
                    CGEventSetLocation(ptr, CgPoint { x: sx, y: sy });
                }
                stamp_window_location(ptr, lx, ly);
                stamp_int_field(ptr, 40, i64::from(req.pid));
                stamp_int_field(ptr, 51, i64::from(wid));
                stamp_int_field(ptr, 58, group_id);
                stamp_int_field(ptr, 91, i64::from(wid));
                stamp_int_field(ptr, 92, i64::from(wid));
                post_event_to_pid(req.pid, ptr, false);
                let pos = (sx.round() as i32, sy.round() as i32);
                Ok(BackgroundInputOutcome {
                    cursor_pos: Some(pos),
                    focus_restored: false,
                    route: "skylight_human_fast_scroll".to_string(),
                    detail: format!(
                        "fast scroll ({dx}, {dy}) delivered to pid={} window_id={} at ({}, {})",
                        req.pid, wid, pos.0, pos.1
                    ),
                })
            }
            HumanTakeoverInputKind::Key {
                action,
                key,
                text,
                modifiers,
            } => {
                let route = execute_fast_background_key(
                    req.pid,
                    wid,
                    action,
                    key.as_deref(),
                    text.as_deref(),
                    modifiers,
                )?;
                Ok(BackgroundInputOutcome {
                    cursor_pos: None,
                    focus_restored: false,
                    route,
                    detail: format!(
                        "fast key action='{action}' key={key:?} delivered to pid={} window_id={}",
                        req.pid, wid
                    ),
                })
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    FocusStealGuard, current_cursor_position, execute_window_background,
    execute_window_background_human_fast, frontmost_pid_live, install_focus_steal_guard,
    make_exact_window_key, restore_cursor_position, supports_background_window_input,
};

#[cfg(target_os = "macos")]
pub(crate) use imp::{
    describe_window_by_id, is_chromium_or_electron_pid, is_foreground_keyboard_required_pid,
    pid_app_metadata, skylight_hw_capture_window, skylight_window_is_off_active_space,
};
