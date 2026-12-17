//! NSApplication subclass implementing CEF's `CrAppProtocol` / `CefAppProtocol` on macOS.

use std::cell::Cell;
use std::ffi::c_void;

use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObjectProtocol};
use objc2::{ClassType, DefinedClass, MainThreadMarker, define_class, extern_methods, msg_send};
use objc2_app_kit::{NSApp, NSApplication, NSEvent};

#[derive(Default)]
pub struct AppIvars {
    handling_send_event: Cell<Bool>,
}

define_class!(
    #[unsafe(super(NSApplication))]
    #[name = "FabushiCefApplication"]
    #[ivars = AppIvars]
    pub struct FabushiCefApplication;

    impl FabushiCefApplication {
        #[unsafe(method(sendEvent:))]
        unsafe fn send_event(&self, event: &NSEvent) {
            let prev = self.ivars().handling_send_event.get();
            self.ivars().handling_send_event.set(Bool::YES);
            let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            self.ivars().handling_send_event.set(prev);
        }
    }

    unsafe impl CrAppControlProtocol for FabushiCefApplication {
        #[unsafe(method(setHandlingSendEvent:))]
        unsafe fn set_handling_send_event(&self, handling: Bool) {
            self.ivars().handling_send_event.set(handling);
        }
    }

    unsafe impl CrAppProtocol for FabushiCefApplication {
        #[unsafe(method(isHandlingSendEvent))]
        unsafe fn is_handling_send_event(&self) -> Bool {
            self.ivars().handling_send_event.get()
        }
    }

    unsafe impl CefAppProtocol for FabushiCefApplication {}
);

impl FabushiCefApplication {
    extern_methods! {
        #[unsafe(method(sharedApplication))]
        pub fn shared_application() -> Retained<Self>;
    }
}

pub fn ensure_ns_application() {
    let mtm = MainThreadMarker::new().expect("CEF must initialize on the main thread");
    let _ = FabushiCefApplication::shared_application();
    assert!(NSApp(mtm).isKindOfClass(FabushiCefApplication::class()));
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: u32, self_code: *mut *const c_void) -> i32;
    fn SecRequirementCreateWithString(text: *const c_void, flags: u32, requirement: *mut *const c_void) -> i32;
    fn SecCodeCheckValidity(code: *const c_void, flags: u32, requirement: *const c_void) -> i32;
    fn SecKeychainCopyDefault(keychain: *mut *const c_void) -> i32;
    fn SecKeychainOpen(path: *const std::ffi::c_char, keychain: *mut *const c_void) -> i32;
    fn SecKeychainGetStatus(keychain: *const c_void, status: *mut u32) -> i32;
    fn SecKeychainFindGenericPassword(
        keychain_or_array: *const c_void,
        service_name_length: u32,
        service_name: *const std::ffi::c_char,
        account_name_length: u32,
        account_name: *const std::ffi::c_char,
        password_length: *mut u32,
        password_data: *mut *mut c_void,
        item_ref: *mut *const c_void,
    ) -> i32;
}

/// Canonical Fabushi browser-engine bundle identifier on macOS.
pub const FABUSHI_BUNDLE_ID: &str = "com.fabushi.browser-engine";
/// Canonical macOS Keychain service name for Fabushi's OSCrypt browser cookie key.
pub const FABUSHI_KEYCHAIN_SERVICE: &str = "Fabushi Browser Safe Storage";
/// Canonical macOS Keychain account name for Fabushi's OSCrypt browser cookie key.
pub const FABUSHI_KEYCHAIN_ACCOUNT: &str = "Fabushi Browser";
/// Legacy macOS Keychain service name (read-only fallback for pre-migration profiles).
pub const LEGACY_KEYCHAIN_SERVICE: &str = "OpenCode Browser Safe Storage";
/// Legacy macOS Keychain account name (read-only fallback for pre-migration profiles).
pub const LEGACY_KEYCHAIN_ACCOUNT: &str = "OpenCode Browser";

/// What encrypts the profile's cookies on macOS: the engine's own Keychain item, or Chromium's
/// fixed mock key (`--use-mock-keychain`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CookieKey {
    Keychain,
    Mock,
}

impl CookieKey {
    pub fn name(self) -> &'static str {
        match self {
            CookieKey::Keychain => "keychain",
            CookieKey::Mock => "mock",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "keychain" => Some(CookieKey::Keychain),
            "mock" => Some(CookieKey::Mock),
            _ => None,
        }
    }
}

static COOKIE_KEY: std::sync::OnceLock<CookieKey> = std::sync::OnceLock::new();
static KEYCHAIN_IDENTITY: std::sync::OnceLock<(&'static str, &'static str)> =
    std::sync::OnceLock::new();

/// Decides this run's key once, in the browser process, before CEF starts (`Profile::open`).
/// Returns `Ok(())` when the lasting profile matches the resolved cookie key and may be opened
/// directly, or `Err(reason)` when opening it would fail to decrypt or overwrite existing cookies.
///
/// Key compatibility rules (Chrome-grade zero-loss upgrades):
/// - If `lasting_root` already carries `fabushi-cookie-key` (or legacy `opencode-cookie-key`) =
///   `"mock"` AND already has a `Cookies` database on disk (e.g. profiles created on v2.68.0–v2.68.5
///   before `CFBundleIdentifier` matched `com.fabushi.browser-engine`), this run honors
///   `CookieKey::Mock` on the lasting profile so every saved sign-in remains 100% decryptable
///   instead of falling back to a throwaway profile.
/// - If `recorded == Some(Mock)` with NO `Cookies` database on disk yet, a Developer ID build with
///   an unlocked keychain upgrades the marker cleanly to `CookieKey::Keychain`.
/// - If `recorded == Some(Keychain)`, only a Developer ID build with an unlocked keychain (and
///   without `FABUSHI_BROWSER_MOCK_KEYCHAIN=1`) opens the lasting profile; otherwise the run uses a
///   throwaway profile so Keychain cookies are never overwritten.
/// - If `recorded == None`, a Developer ID build with an unlocked keychain uses `CookieKey::Keychain`
///   (and resolves read-only legacy Keychain identity BEFORE writing `fabushi-cookie-key`); an
///   unsigned build refuses only when both a `Cookies` database AND a browser Keychain item exist.
pub fn decide_cookie_key_for_profile(
    lasting_root: &std::path::Path,
    allow_write_marker: bool,
) -> Result<(), String> {
    let signed = is_developer_id_signed()
        || debug_override("FABUSHI_BROWSER_FAULT_SIGNED").is_some()
        || debug_override("OPENCODE_BROWSER_FAULT_SIGNED").is_some();
    let mock_flag = |var: &str| std::env::var_os(var).as_deref() == Some(std::ffi::OsStr::new("1"));
    let mock_env =
        mock_flag("FABUSHI_BROWSER_MOCK_KEYCHAIN") || mock_flag("OPENCODE_BROWSER_MOCK_KEYCHAIN");
    let kc_ready = signed && !mock_env && keychain_ready();

    let marker = lasting_root.join("fabushi-cookie-key");
    let legacy_marker = lasting_root.join("opencode-cookie-key");
    let recorded = std::fs::read_to_string(&marker)
        .ok()
        .or_else(|| std::fs::read_to_string(&legacy_marker).ok())
        .and_then(|s| CookieKey::parse(s.trim()));
    let has_db = crate::profile::has_cookie_database(lasting_root);

    // Resolve read-only legacy Keychain identity BEFORE writing `fabushi-cookie-key`.
    let legacy_keychain_fallback = kc_ready
        && !has_keychain_item(FABUSHI_KEYCHAIN_SERVICE, FABUSHI_KEYCHAIN_ACCOUNT)
        && has_keychain_item(LEGACY_KEYCHAIN_SERVICE, LEGACY_KEYCHAIN_ACCOUNT)
        && !marker.exists()
        && (legacy_marker.exists() || has_db);

    let record_marker = |key_to_record: CookieKey, overwrite: bool| -> Result<(), String> {
        if !allow_write_marker || (!overwrite && marker.exists()) {
            return Ok(());
        }
        std::fs::write(&marker, key_to_record.name())
            .map_err(|e| format!("could not record the profile's cookie key ({e})"))
    };

    let (key, lasting_ok) = match recorded {
        Some(CookieKey::Mock) => {
            if has_db {
                // Preserve existing mock-encrypted cookie database across signed upgrades.
                (CookieKey::Mock, record_marker(CookieKey::Mock, false))
            } else if kc_ready {
                (CookieKey::Keychain, record_marker(CookieKey::Keychain, true))
            } else if signed && !mock_env {
                (
                    CookieKey::Mock,
                    Err("a Developer ID build without its Keychain (locked or missing keychain) never initializes a fresh lasting profile with the mock key".into()),
                )
            } else {
                (CookieKey::Mock, record_marker(CookieKey::Mock, false))
            }
        }
        Some(CookieKey::Keychain) => {
            if kc_ready {
                (CookieKey::Keychain, record_marker(CookieKey::Keychain, false))
            } else {
                (
                    CookieKey::Mock,
                    Err("the profile's cookies use the keychain key and this run uses the mock key".into()),
                )
            }
        }
        None => {
            if kc_ready {
                (CookieKey::Keychain, record_marker(CookieKey::Keychain, true))
            } else if signed {
                (
                    CookieKey::Mock,
                    Err("a Developer ID build without its Keychain (locked or missing keychain, or FABUSHI_BROWSER_MOCK_KEYCHAIN=1) never writes into the lasting profile".into()),
                )
            } else if has_db
                && (has_keychain_item(FABUSHI_KEYCHAIN_SERVICE, FABUSHI_KEYCHAIN_ACCOUNT)
                    || has_keychain_item(LEGACY_KEYCHAIN_SERVICE, LEGACY_KEYCHAIN_ACCOUNT))
            {
                (
                    CookieKey::Mock,
                    Err("the profile holds cookies with no record of their key while a browser Keychain item exists, and a mock-key run never guesses it".into()),
                )
            } else {
                (CookieKey::Mock, record_marker(CookieKey::Mock, true))
            }
        }
    };

    let identity = if key == CookieKey::Keychain && legacy_keychain_fallback {
        (LEGACY_KEYCHAIN_SERVICE, LEGACY_KEYCHAIN_ACCOUNT)
    } else {
        (FABUSHI_KEYCHAIN_SERVICE, FABUSHI_KEYCHAIN_ACCOUNT)
    };
    let _ = COOKIE_KEY.set(key);
    let _ = KEYCHAIN_IDENTITY.set(identity);
    lasting_ok
}

/// This run's key (`decide_cookie_key_for_profile`); the mock key if it was never decided.
pub fn cookie_key() -> CookieKey {
    COOKIE_KEY.get().copied().unwrap_or(CookieKey::Mock)
}

/// Debug builds only: lets a proof stand in for a Developer ID signature
/// (`FABUSHI_BROWSER_FAULT_SIGNED=1`) or for the default keychain
/// (`FABUSHI_BROWSER_FAULT_KEYCHAIN=<throwaway keychain path>`). Release builds never read them.
fn debug_override(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) { std::env::var_os(name).filter(|v| !v.is_empty()) } else { None }
}

/// Whether the default keychain exists and is unlocked, readable and writable now. Asking never
/// shows UI.
fn keychain_ready() -> bool {
    const K_SEC_UNLOCK_STATE_STATUS: u32 = 1;
    const K_SEC_READ_PERM_STATUS: u32 = 2;
    const K_SEC_WRITE_PERM_STATUS: u32 = 4;
    const READY: u32 = K_SEC_UNLOCK_STATE_STATUS | K_SEC_READ_PERM_STATUS | K_SEC_WRITE_PERM_STATUS;
    unsafe {
        let mut keychain: *const c_void = std::ptr::null();
        let fault_kc = debug_override("FABUSHI_BROWSER_FAULT_KEYCHAIN")
            .or_else(|| debug_override("OPENCODE_BROWSER_FAULT_KEYCHAIN"));
        let opened = match fault_kc.and_then(|p| std::ffi::CString::new(p.into_encoded_bytes()).ok()) {
            Some(path) => SecKeychainOpen(path.as_ptr(), &mut keychain),
            None => SecKeychainCopyDefault(&mut keychain),
        };
        if opened != 0 || keychain.is_null() {
            return false;
        }
        let mut status = 0u32;
        let read = SecKeychainGetStatus(keychain, &mut status);
        CFRelease(keychain);
        read == 0 && status & READY == READY
    }
}

/// Non-interactive metadata lookup for whether a generic Keychain item exists (passes NULL for
/// `password_data` and `item_ref` so macOS never accesses secret bytes or displays SecurityAgent).
fn has_keychain_item(service: &str, account: &str) -> bool {
    unsafe {
        SecKeychainFindGenericPassword(
            std::ptr::null(),
            service.len() as u32,
            service.as_ptr().cast(),
            account.len() as u32,
            account.as_ptr().cast(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) == 0
    }
}

/// Resolves the macOS Keychain `(service, account)` identity for OSCrypt.
///
/// Always prefers `"Fabushi Browser Safe Storage"` / `"Fabushi Browser"`, returning the cached
/// decision made by [`decide_cookie_key_for_profile`] before `fabushi-cookie-key` is written.
pub fn resolved_keychain_identity(lasting_profile_root: &std::path::Path) -> (&'static str, &'static str) {
    if let Some(&cached) = KEYCHAIN_IDENTITY.get() {
        return cached;
    }
    if cookie_key() != CookieKey::Keychain {
        return (FABUSHI_KEYCHAIN_SERVICE, FABUSHI_KEYCHAIN_ACCOUNT);
    }
    if !has_keychain_item(FABUSHI_KEYCHAIN_SERVICE, FABUSHI_KEYCHAIN_ACCOUNT)
        && has_keychain_item(LEGACY_KEYCHAIN_SERVICE, LEGACY_KEYCHAIN_ACCOUNT)
        && !lasting_profile_root.join("fabushi-cookie-key").exists()
        && (lasting_profile_root.join("opencode-cookie-key").exists()
            || crate::profile::has_cookie_database(lasting_profile_root))
    {
        return (LEGACY_KEYCHAIN_SERVICE, LEGACY_KEYCHAIN_ACCOUNT);
    }
    (FABUSHI_KEYCHAIN_SERVICE, FABUSHI_KEYCHAIN_ACCOUNT)
}

/// Default Fabushi Developer ID Application requirement: Apple's Developer ID intermediate
/// (`1.2.840.113635.100.6.2.6`) and leaf (`1.2.840.113635.100.6.1.13`) marker extensions on
/// Fabushi's own bundle identifier (`com.fabushi.browser-engine`), rejecting unsigned, ad-hoc,
/// self-signed, and Apple Development builds without hardcoding an unrelated upstream Team ID.
const DEFAULT_FABUSHI_DEVELOPER_ID_REQUIREMENT: &str = "anchor apple generic and identifier \"com.fabushi.browser-engine\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists";

fn valid_apple_team_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (trimmed.len() == 10 && trimmed.chars().all(|c| c.is_ascii_alphanumeric())).then_some(trimmed)
}

/// Resolves the macOS code-signing requirement string for [`is_developer_id_signed`]:
/// 1. Runtime env `FABUSHI_BROWSER_ENGINE_REQUIREMENT` (when non-empty),
/// 2. Compile-time `FABUSHI_BROWSER_ENGINE_REQUIREMENT` (when non-empty),
/// 3. Runtime or compile-time `FABUSHI_APPLE_TEAM_ID` (strictly 10 ASCII alphanumerics) pinned
///    onto `com.fabushi.browser-engine`,
/// 4. Default Fabushi Developer ID requirement on `com.fabushi.browser-engine`.
pub fn resolved_developer_id_requirement() -> String {
    if let Ok(req) = std::env::var("FABUSHI_BROWSER_ENGINE_REQUIREMENT") {
        let trimmed = req.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Some(req) = option_env!("FABUSHI_BROWSER_ENGINE_REQUIREMENT") {
        let trimmed = req.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    let team_id = std::env::var("FABUSHI_APPLE_TEAM_ID")
        .ok()
        .and_then(|v| valid_apple_team_id(&v).map(str::to_owned))
        .or_else(|| {
            option_env!("FABUSHI_APPLE_TEAM_ID")
                .and_then(valid_apple_team_id)
                .map(str::to_owned)
        });
    if let Some(team) = team_id {
        return format!(
            "{DEFAULT_FABUSHI_DEVELOPER_ID_REQUIREMENT} and certificate leaf[subject.OU] = \"{team}\""
        );
    }
    DEFAULT_FABUSHI_DEVELOPER_ID_REQUIREMENT.to_owned()
}

/// Whether the running engine is a valid Fabushi Developer ID build (`SecCodeCheckValidity`
/// against [`resolved_developer_id_requirement`]). Only such a build opens the real Keychain item
/// `"Fabushi Browser Safe Storage"`, whose access list names that signature. Ad-hoc,
/// "Apple Development", unsigned, or tampered builds gracefully stay on `--use-mock-keychain`
/// so macOS never prompts via `SecurityAgent`.
pub fn is_developer_id_signed() -> bool {
    const K_SEC_CS_DEFAULT_FLAGS: u32 = 0;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    let requirement_str = resolved_developer_id_requirement();
    unsafe {
        let text = CFStringCreateWithBytes(
            std::ptr::null(),
            requirement_str.as_ptr(),
            requirement_str.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if text.is_null() {
            return false;
        }
        let mut requirement: *const c_void = std::ptr::null();
        let created = SecRequirementCreateWithString(text, K_SEC_CS_DEFAULT_FLAGS, &mut requirement);
        CFRelease(text);
        if created != 0 || requirement.is_null() {
            return false;
        }
        let mut self_code: *const c_void = std::ptr::null();
        if SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &mut self_code) != 0 || self_code.is_null() {
            CFRelease(requirement);
            return false;
        }
        let status = SecCodeCheckValidity(self_code, K_SEC_CS_DEFAULT_FLAGS, requirement);
        CFRelease(self_code);
        CFRelease(requirement);
        status == 0
    }
}

/// Drains pending AppKit `NSEvent`s and ready CoreFoundation run-loop sources without blocking.
///
/// Pumping AppKit's event queue inside an autorelease pool ensures that any fallback native panel
/// owned by the sidecar (such as a legacy-host `NSOpenPanel`, `NSPrintPanel`, or DevTools window)
/// keeps acknowledging WindowServer events and Powerbox XPC callbacks instead of stalling with
/// macOS's spinning wait cursor.
pub fn pump_run_loop(seconds: f64) {
    const K_CF_RUN_LOOP_RUN_HANDLED_SOURCE: i32 = 4;
    const MAX_APPKIT_EVENTS: usize = 64;
    const MAX_CF_SOURCES: usize = 32;

    objc2::rc::autoreleasepool(|_| {
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApp(mtm);
            let past = objc2_foundation::NSDate::distantPast();
            let mode = unsafe { objc2_foundation::NSDefaultRunLoopMode };
            let mut dispatched = 0usize;
            for _ in 0..MAX_APPKIT_EVENTS {
                let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    objc2_app_kit::NSEventMask::Any,
                    Some(&past),
                    mode,
                    true,
                ) else {
                    break;
                };
                app.sendEvent(&event);
                dispatched += 1;
            }
            if dispatched > 0 {
                app.updateWindows();
            }
        }
        unsafe {
            for i in 0..MAX_CF_SOURCES {
                let timeout = if i == 0 { seconds } else { 0.0 };
                let res = CFRunLoopRunInMode(kCFRunLoopDefaultMode, timeout, 1);
                if res != K_CF_RUN_LOOP_RUN_HANDLED_SOURCE {
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn developer_id_requirement_uses_fabushi_bundle_id_and_never_upstream_team() {
        let req = resolved_developer_id_requirement();
        assert!(req.contains("com.fabushi.browser-engine"), "req={req}");
        assert!(!req.contains("co.anomaly.opencode"), "req={req}");
        assert!(!req.contains("5NZ4Q7NXJ4"), "req={req}");
        assert_eq!(FABUSHI_KEYCHAIN_SERVICE, "Fabushi Browser Safe Storage");
        assert_eq!(LEGACY_KEYCHAIN_SERVICE, "OpenCode Browser Safe Storage");
    }

    #[test]
    fn valid_apple_team_id_rejects_injection_and_accepts_10_alnum() {
        assert_eq!(valid_apple_team_id("ABC1234567"), Some("ABC1234567"));
        assert_eq!(valid_apple_team_id("  XYZ9876543 "), Some("XYZ9876543"));
        assert_eq!(valid_apple_team_id("short"), None);
        assert_eq!(valid_apple_team_id("ABC\" or true"), None);
    }
}
