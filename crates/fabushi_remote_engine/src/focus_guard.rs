//! Per-PID async mutation serialization and background-action focus restoration guard.

use crate::error::EngineResult;
use crate::is_headless_test_env;
use parking_lot::Mutex as SyncMutex;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

/// Default post-mutation settle delay on macOS before checking whether the target app
/// reflexively stole frontmost focus.
pub const DEFAULT_FOCUS_SETTLE_MS: u64 = 50;

tokio::task_local! {
    static HELD_MUTATION_PIDS: SyncMutex<HashSet<u32>>;
}

struct TaskPidScopeGuard {
    pid: u32,
}

impl Drop for TaskPidScopeGuard {
    fn drop(&mut self) {
        let _ = HELD_MUTATION_PIDS.try_with(|set| {
            set.lock().remove(&self.pid);
        });
    }
}

struct WeakPruneGuard {
    pid: u32,
    locks: Arc<SyncMutex<HashMap<u32, Weak<AsyncMutex<()>>>>>,
}

impl Drop for WeakPruneGuard {
    fn drop(&mut self) {
        let mut map = self.locks.lock();
        if let Some(weak) = map.get(&self.pid) {
            if weak.strong_count() == 0 {
                map.remove(&self.pid);
            }
        }
        map.retain(|_, weak| weak.strong_count() > 0);
    }
}

/// Process-scoped async lock table serializing mutations targeting the same PID while
/// allowing mutations against distinct PIDs to proceed concurrently.
#[derive(Debug, Default)]
pub struct PerPidMutationLock {
    locks: Arc<SyncMutex<HashMap<u32, Weak<AsyncMutex<()>>>>>,
}

impl PerPidMutationLock {
    pub fn new() -> Self {
        Self {
            locks: Arc::new(SyncMutex::new(HashMap::new())),
        }
    }

    /// Returns `true` if the current async task already holds the mutation lock for `pid`.
    pub fn is_held_by_current_task(&self, pid: u32) -> bool {
        HELD_MUTATION_PIDS
            .try_with(|set| set.lock().contains(&pid))
            .unwrap_or(false)
    }

    /// Returns the number of live PID entries currently tracked in the lock table.
    pub fn tracked_pid_count(&self) -> usize {
        let mut map = self.locks.lock();
        map.retain(|_, weak| weak.strong_count() > 0);
        map.len()
    }

    fn get_or_create_lock(&self, pid: u32) -> Arc<AsyncMutex<()>> {
        let mut map = self.locks.lock();
        map.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = map.get(&pid).and_then(Weak::upgrade) {
            return existing;
        }
        let created = Arc::new(AsyncMutex::new(()));
        map.insert(pid, Arc::downgrade(&created));
        created
    }

    /// Executes `op` serialized against other mutations for `pid`.
    ///
    /// - Mutations targeting the SAME `pid` serialize strictly.
    /// - Mutations targeting DIFFERENT `pid`s run concurrently.
    /// - Reentrant calls for the SAME `pid` inside the same async task pass through without deadlocking.
    /// - Dropped `Weak` entries are automatically pruned when no waiters remain.
    pub async fn run_serialized<F, Fut, T>(&self, pid: u32, op: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if self.is_held_by_current_task(pid) {
            return op().await;
        }

        // Drop order is reverse of declaration: `_mutex_guard` drops its OwnedMutexGuard
        // (and strong Arc) BEFORE `_prune_guard` inspects `Weak::strong_count()`.
        let _prune_guard = WeakPruneGuard {
            pid,
            locks: Arc::clone(&self.locks),
        };
        let _mutex_guard = self.get_or_create_lock(pid).lock_owned().await;

        let already_in_scope = HELD_MUTATION_PIDS
            .try_with(|set| {
                set.lock().insert(pid);
            })
            .is_ok();

        if already_in_scope {
            let _task_guard = TaskPidScopeGuard { pid };
            op().await
        } else {
            let mut initial = HashSet::new();
            initial.insert(pid);
            HELD_MUTATION_PIDS
                .scope(SyncMutex::new(initial), op())
                .await
        }
    }
}

/// Result metadata emitted by [`FocusGuard`] after wrapping a background or escalated mutation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FocusRestoreOutcome {
    pub prior_frontmost_pid: Option<u32>,
    pub post_action_frontmost_pid: Option<u32>,
    pub prior_frontmost_window_id: Option<u64>,
    pub prior_cursor_pos: Option<(i32, i32)>,
    pub restored_focus: bool,
    pub restored_cursor: bool,
    pub supported: bool,
}

/// Type-erased handle for an active OS-native reactive focus-steal guard.
pub trait BackgroundFocusStealGuardHandle: Send {
    fn finish(self: Box<Self>) -> bool;
}

/// Platform focus query, cursor save/restore, and activation controller used by [`FocusGuard`].
pub trait FocusController: Send + Sync {
    fn frontmost_pid(&self) -> Option<u32>;
    fn activate_pid(&self, pid: u32) -> EngineResult<()>;
    fn supports_focus_restore(&self) -> bool;

    /// Returns the currently active top-level window ID (HWND on Windows, X11 XID on Linux) when available.
    fn frontmost_window_id(&self) -> Option<u64> {
        None
    }

    /// Activates a specific window when `window_id` is known, falling back to `activate_pid`.
    fn activate_window(&self, pid: u32, _window_id: Option<u64>) -> EngineResult<()> {
        self.activate_pid(pid)
    }

    /// Restores a previously saved foreground application/window.
    fn restore_foreground(
        &self,
        prior_pid: Option<u32>,
        prior_window_id: Option<u64>,
    ) -> EngineResult<()> {
        if let Some(pid) = prior_pid {
            self.activate_window(pid, prior_window_id)
        } else {
            Ok(())
        }
    }

    /// Captures the current OS pointer coordinates `(x, y)` before foreground escalation.
    fn current_cursor_position(&self) -> Option<(i32, i32)> {
        None
    }

    /// Restores the OS pointer coordinates `(x, y)` after brief foreground escalation.
    fn restore_cursor_position(&self, _x: i32, _y: i32) -> EngineResult<()> {
        Ok(())
    }

    /// Installs an OS-native reactive focus-steal guard during a background mutation when supported.
    fn begin_background_focus_steal_guard(
        &self,
        _target_pid: u32,
        _prior_frontmost_pid: Option<u32>,
    ) -> Option<Box<dyn BackgroundFocusStealGuardHandle>> {
        None
    }
}

/// No-op focus controller used in headless test environments and unsupported display servers.
#[derive(Debug, Default)]
pub struct NoopFocusController;

impl FocusController for NoopFocusController {
    fn frontmost_pid(&self) -> Option<u32> {
        None
    }

    fn activate_pid(&self, _pid: u32) -> EngineResult<()> {
        Ok(())
    }

    fn supports_focus_restore(&self) -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
mod macos_focus {
    use super::*;
    use crate::error::RemoteEngineError;
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    use core_foundation_sys::base::{CFRelease, CFTypeRef};
    use core_foundation_sys::string::CFStringRef;
    use std::ffi::c_void;
    use std::ptr;

    const AX_OK: i32 = 0;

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
        fn AXUIElementSetAttributeValue(
            element: *const c_void,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: *const c_void;
    }

    struct MacOsStealGuardAdapter(crate::input::macos_bg::FocusStealGuard);

    impl BackgroundFocusStealGuardHandle for MacOsStealGuardAdapter {
        fn finish(self: Box<Self>) -> bool {
            self.0.finish()
        }
    }

    #[derive(Debug, Default)]
    pub struct MacOsFocusController;

    impl MacOsFocusController {
        fn activate_via_ax_frontmost(pid: u32) -> EngineResult<()> {
            if !unsafe { AXIsProcessTrusted() } {
                return Err(RemoteEngineError::PermissionDenied(
                    "Accessibility permission required to restore frontmost application focus"
                        .to_string(),
                ));
            }
            let app = unsafe { AXUIElementCreateApplication(pid as i32) };
            if app.is_null() {
                return Err(RemoteEngineError::NotFound(format!(
                    "failed to open AXUIElement for PID {pid}"
                )));
            }
            let attr = CFString::new("AXFrontmost");
            let rc = unsafe {
                AXUIElementSetAttributeValue(
                    app,
                    attr.as_concrete_TypeRef(),
                    kCFBooleanTrue as CFTypeRef,
                )
            };
            unsafe { CFRelease(app as CFTypeRef) };
            if rc == AX_OK {
                return Ok(());
            }
            Err(RemoteEngineError::Other(format!(
                "failed to restore focus to PID {pid} via AXFrontmost (status={rc})"
            )))
        }
    }

    impl FocusController for MacOsFocusController {
        fn frontmost_pid(&self) -> Option<u32> {
            if let Some(pid) = crate::input::macos_bg::frontmost_pid_live() {
                return Some(pid);
            }
            if !unsafe { AXIsProcessTrusted() } {
                return None;
            }
            let sys = unsafe { AXUIElementCreateSystemWide() };
            if sys.is_null() {
                return None;
            }
            let attr = CFString::new("AXFocusedApplication");
            let mut app: CFTypeRef = ptr::null();
            let status = unsafe {
                AXUIElementCopyAttributeValue(sys, attr.as_concrete_TypeRef(), &mut app)
            };
            unsafe { CFRelease(sys as CFTypeRef) };
            if status != AX_OK || app.is_null() {
                return None;
            }
            let mut pid: i32 = 0;
            let pid_status = unsafe { AXUIElementGetPid(app as *const c_void, &mut pid) };
            unsafe { CFRelease(app) };
            if pid_status == AX_OK && pid > 0 {
                Some(pid as u32)
            } else {
                None
            }
        }

        fn activate_pid(&self, pid: u32) -> EngineResult<()> {
            if Self::activate_via_ax_frontmost(pid).is_ok() {
                return Ok(());
            }
            crate::input::macos_bg::make_exact_window_key(pid, None)
        }

        fn activate_window(&self, pid: u32, window_id: Option<u64>) -> EngineResult<()> {
            if window_id.is_some()
                && crate::input::macos_bg::make_exact_window_key(pid, window_id).is_ok()
            {
                return Ok(());
            }
            self.activate_pid(pid)
        }

        fn supports_focus_restore(&self) -> bool {
            let ax_trusted = unsafe { AXIsProcessTrusted() };
            ax_trusted || crate::input::macos_bg::frontmost_pid_live().is_some()
        }

        fn current_cursor_position(&self) -> Option<(i32, i32)> {
            crate::input::macos_bg::current_cursor_position()
        }

        fn restore_cursor_position(&self, x: i32, y: i32) -> EngineResult<()> {
            crate::input::macos_bg::restore_cursor_position(x, y)
        }

        fn begin_background_focus_steal_guard(
            &self,
            target_pid: u32,
            prior_frontmost_pid: Option<u32>,
        ) -> Option<Box<dyn BackgroundFocusStealGuardHandle>> {
            crate::input::macos_bg::install_focus_steal_guard(target_pid, prior_frontmost_pid)
                .map(|g| Box::new(MacOsStealGuardAdapter(g)) as Box<dyn BackgroundFocusStealGuardHandle>)
        }
    }
}

#[cfg(target_os = "windows")]
mod windows_focus {
    use super::*;
    use crate::error::RemoteEngineError;
    use std::ffi::c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    }

    #[derive(Debug, Default)]
    pub struct WindowsFocusController;

    impl FocusController for WindowsFocusController {
        fn frontmost_pid(&self) -> Option<u32> {
            let wid = crate::input::windows_bg::current_foreground_window()?;
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(wid as usize as *mut c_void, &mut pid);
            }
            (pid > 0).then_some(pid)
        }

        fn frontmost_window_id(&self) -> Option<u64> {
            crate::input::windows_bg::current_foreground_window()
        }

        fn activate_pid(&self, pid: u32) -> EngineResult<()> {
            let wins = crate::ax_platform::windows::list_windows(Some(pid))?;
            let target = wins
                .iter()
                .find(|w| w.is_visible && !w.is_minimized)
                .or_else(|| wins.first())
                .ok_or_else(|| {
                    RemoteEngineError::NotFound(format!("no top-level window found for PID {pid}"))
                })?;
            crate::input::windows_bg::force_foreground_window(target.window_id)
        }

        fn activate_window(&self, pid: u32, window_id: Option<u64>) -> EngineResult<()> {
            if let Some(wid) = window_id {
                crate::input::windows_bg::force_foreground_window(wid)
            } else {
                self.activate_pid(pid)
            }
        }

        fn restore_foreground(
            &self,
            prior_pid: Option<u32>,
            prior_window_id: Option<u64>,
        ) -> EngineResult<()> {
            if let Some(wid) = prior_window_id {
                if crate::input::windows_bg::force_foreground_window(wid).is_ok() {
                    return Ok(());
                }
            }
            if let Some(pid) = prior_pid {
                self.activate_pid(pid)
            } else {
                Ok(())
            }
        }

        fn supports_focus_restore(&self) -> bool {
            true
        }

        fn current_cursor_position(&self) -> Option<(i32, i32)> {
            crate::input::windows_bg::current_cursor_position()
        }

        fn restore_cursor_position(&self, x: i32, y: i32) -> EngineResult<()> {
            crate::input::windows_bg::restore_cursor_position(x, y)
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_focus {
    use super::*;
    use crate::ax_platform::DisplayServerKind;
    use crate::error::RemoteEngineError;

    #[derive(Debug, Default)]
    pub struct LinuxX11FocusController;

    impl FocusController for LinuxX11FocusController {
        fn frontmost_pid(&self) -> Option<u32> {
            let wid = crate::input::linux_bg::current_active_window_x11()?;
            crate::ax_platform::linux::list_windows(None)
                .ok()?
                .into_iter()
                .find(|w| w.window_id == wid)
                .map(|w| w.pid)
        }

        fn frontmost_window_id(&self) -> Option<u64> {
            crate::input::linux_bg::current_active_window_x11()
        }

        fn activate_pid(&self, pid: u32) -> EngineResult<()> {
            let wins = crate::ax_platform::linux::list_windows(Some(pid))?;
            let target = wins
                .iter()
                .find(|w| w.is_visible && !w.is_minimized)
                .or_else(|| wins.first())
                .ok_or_else(|| {
                    RemoteEngineError::NotFound(format!("no X11 window found for PID {pid}"))
                })?;
            crate::input::linux_bg::activate_window_x11(target.window_id)
        }

        fn activate_window(&self, pid: u32, window_id: Option<u64>) -> EngineResult<()> {
            if let Some(wid) = window_id {
                crate::input::linux_bg::activate_window_x11(wid)
            } else {
                self.activate_pid(pid)
            }
        }

        fn restore_foreground(
            &self,
            prior_pid: Option<u32>,
            prior_window_id: Option<u64>,
        ) -> EngineResult<()> {
            if let Some(wid) = prior_window_id {
                if crate::input::linux_bg::activate_window_x11(wid).is_ok() {
                    return Ok(());
                }
            }
            if let Some(pid) = prior_pid {
                self.activate_pid(pid)
            } else {
                Ok(())
            }
        }

        fn supports_focus_restore(&self) -> bool {
            crate::ax_platform::linux::probe_linux_desktop().display_server
                == DisplayServerKind::X11
        }

        fn current_cursor_position(&self) -> Option<(i32, i32)> {
            crate::input::linux_bg::current_cursor_position()
        }

        fn restore_cursor_position(&self, x: i32, y: i32) -> EngineResult<()> {
            crate::input::linux_bg::restore_cursor_position(x, y)
        }
    }
}

fn foreground_escalation_lock() -> &'static AsyncMutex<()> {
    static LOCK: std::sync::OnceLock<AsyncMutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| AsyncMutex::new(()))
}

/// Guards background mutations against reflexive focus theft and provides serialized
/// foreground escalation with guaranteed prior app/window and mouse cursor restoration.
pub struct FocusGuard {
    controller: Arc<dyn FocusController>,
    settle_delay: Duration,
}

impl std::fmt::Debug for FocusGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FocusGuard")
            .field("supported", &self.controller.supports_focus_restore())
            .field("settle_delay", &self.settle_delay)
            .finish()
    }
}

impl Default for FocusGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusGuard {
    pub fn new() -> Self {
        if is_headless_test_env() {
            return Self::with_controller(Arc::new(NoopFocusController), Duration::ZERO);
        }
        #[cfg(target_os = "macos")]
        {
            Self::with_controller(
                Arc::new(macos_focus::MacOsFocusController),
                Duration::from_millis(DEFAULT_FOCUS_SETTLE_MS),
            )
        }
        #[cfg(target_os = "windows")]
        {
            Self::with_controller(
                Arc::new(windows_focus::WindowsFocusController),
                Duration::from_millis(DEFAULT_FOCUS_SETTLE_MS),
            )
        }
        #[cfg(target_os = "linux")]
        {
            Self::with_controller(
                Arc::new(linux_focus::LinuxX11FocusController),
                Duration::from_millis(DEFAULT_FOCUS_SETTLE_MS),
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Self::with_controller(Arc::new(NoopFocusController), Duration::ZERO)
        }
    }

    pub fn with_controller(controller: Arc<dyn FocusController>, settle_delay: Duration) -> Self {
        let effective_delay = if is_headless_test_env() {
            Duration::ZERO
        } else {
            settle_delay
        };
        Self {
            controller,
            settle_delay: effective_delay,
        }
    }

    pub fn supports_focus_restore(&self) -> bool {
        self.controller.supports_focus_restore()
    }

    /// Explicitly activates / raises `pid` as the frontmost application when supported.
    pub fn activate_pid(&self, pid: u32) -> EngineResult<()> {
        self.controller.activate_pid(pid)
    }

    /// Explicitly activates / raises a specific target window (or its owning `pid`) when supported.
    pub fn activate_window(&self, pid: u32, window_id: Option<u64>) -> EngineResult<()> {
        self.controller.activate_window(pid, window_id)
    }

    /// Executes an async mutation targeting `target_pid` in the background, installing any
    /// OS-native reactive focus-steal guard and restoring prior focus if `target_pid` reflexively
    /// stole foreground focus from a different user application/window.
    pub async fn guard_async<F, Fut, T>(
        &self,
        target_pid: u32,
        op: F,
    ) -> (EngineResult<T>, FocusRestoreOutcome)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = EngineResult<T>>,
    {
        if !self.controller.supports_focus_restore() {
            let res = op().await;
            return (
                res,
                FocusRestoreOutcome {
                    supported: false,
                    ..Default::default()
                },
            );
        }

        let prior = self.controller.frontmost_pid();
        let prior_window_id = self.controller.frontmost_window_id();
        let prior_cursor = self.controller.current_cursor_position();
        let steal_guard = self
            .controller
            .begin_background_focus_steal_guard(target_pid, prior);

        let res = op().await;

        let mut post = prior;
        let mut restored_focus = false;
        let snapped_by_observer = steal_guard.map(|g| g.finish()).unwrap_or(false);
        if snapped_by_observer {
            restored_focus = true;
        }

        let should_check_restore = match prior {
            Some(prior_pid) => prior_pid != target_pid,
            None => prior_window_id.is_some(),
        };
        if should_check_restore {
            if !self.settle_delay.is_zero() {
                tokio::time::sleep(self.settle_delay).await;
            }
            post = self.controller.frontmost_pid();
            let post_wid = self.controller.frontmost_window_id();
            let drifted = post == Some(target_pid)
                || (prior_window_id.is_some() && post_wid.is_some() && post_wid != prior_window_id);
            if drifted {
                if let Err(err) = self.controller.restore_foreground(prior, prior_window_id) {
                    tracing::debug!(
                        prior_pid = ?prior,
                        prior_window_id = ?prior_window_id,
                        target_pid,
                        error = %err,
                        "FocusGuard failed to restore prior foreground focus"
                    );
                } else {
                    restored_focus = true;
                }
            }
        }

        (
            res,
            FocusRestoreOutcome {
                prior_frontmost_pid: prior,
                post_action_frontmost_pid: post,
                prior_frontmost_window_id: prior_window_id,
                prior_cursor_pos: prior_cursor,
                restored_focus,
                restored_cursor: false,
                supported: true,
            },
        )
    }

    /// Executes an explicit foreground-escalated action against `(target_pid, target_window_id)`
    /// while serialized globally across foreground turns:
    /// 1. Captures prior frontmost application/window AND prior mouse cursor position.
    /// 2. Briefly activates the target window.
    /// 3. Runs `op`.
    /// 4. **ALWAYS restores prior frontmost app/window AND prior cursor position** before returning
    ///    (even when `op` returns an error), reporting `restored_focus` / `restored_cursor`.
    pub async fn run_with_foreground_restore<F, Fut, T>(
        &self,
        target_pid: u32,
        target_window_id: Option<u64>,
        op: F,
    ) -> (EngineResult<T>, FocusRestoreOutcome)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = EngineResult<T>>,
    {
        let _fg_lock = foreground_escalation_lock().lock().await;
        let supported = self.controller.supports_focus_restore();
        let prior_pid = if supported {
            self.controller.frontmost_pid()
        } else {
            None
        };
        let prior_window_id = if supported {
            self.controller.frontmost_window_id()
        } else {
            None
        };
        let prior_cursor = self.controller.current_cursor_position();

        if supported {
            let _ = self
                .controller
                .activate_window(target_pid, target_window_id);
            if !is_headless_test_env() {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }

        let res = op().await;

        if supported && !self.settle_delay.is_zero() {
            tokio::time::sleep(self.settle_delay).await;
        }

        let post_pid = if supported {
            self.controller.frontmost_pid()
        } else {
            None
        };

        let mut restored_cursor = false;
        if let Some((cx, cy)) = prior_cursor {
            if let Err(err) = self.controller.restore_cursor_position(cx, cy) {
                tracing::debug!(
                    cx,
                    cy,
                    error = %err,
                    "FocusGuard failed to restore prior cursor position"
                );
            } else {
                restored_cursor = true;
            }
        }

        let mut restored_focus = false;
        if supported {
            let need_restore = match (prior_pid, prior_window_id) {
                (Some(p), _) if p != target_pid => true,
                (_, Some(w)) if target_window_id.is_some_and(|tw| tw != w) => true,
                (None, Some(_)) => true,
                _ => false,
            };
            if need_restore {
                if let Err(err) = self
                    .controller
                    .restore_foreground(prior_pid, prior_window_id)
                {
                    tracing::debug!(
                        prior_pid = ?prior_pid,
                        prior_window_id = ?prior_window_id,
                        target_pid,
                        error = %err,
                        "FocusGuard failed to restore prior foreground app/window after foreground escalation"
                    );
                } else {
                    restored_focus = true;
                }
            }
        }

        (
            res,
            FocusRestoreOutcome {
                prior_frontmost_pid: prior_pid,
                post_action_frontmost_pid: post_pid,
                prior_frontmost_window_id: prior_window_id,
                prior_cursor_pos: prior_cursor,
                restored_focus,
                restored_cursor,
                supported,
            },
        )
    }

    /// Synchronous wrapper around an AX mutation for blocking FFI closures.
    pub fn guard_sync<F, T>(&self, target_pid: u32, op: F) -> (EngineResult<T>, FocusRestoreOutcome)
    where
        F: FnOnce() -> EngineResult<T>,
    {
        if !self.controller.supports_focus_restore() {
            let res = op();
            return (
                res,
                FocusRestoreOutcome {
                    supported: false,
                    ..Default::default()
                },
            );
        }

        let prior = self.controller.frontmost_pid();
        let prior_window_id = self.controller.frontmost_window_id();
        let prior_cursor = self.controller.current_cursor_position();
        let steal_guard = self
            .controller
            .begin_background_focus_steal_guard(target_pid, prior);

        let res = op();

        let mut post = prior;
        let mut restored_focus = steal_guard.map(|g| g.finish()).unwrap_or(false);
        let should_check_restore = match prior {
            Some(prior_pid) => prior_pid != target_pid,
            None => prior_window_id.is_some(),
        };
        if should_check_restore {
            if !self.settle_delay.is_zero() {
                std::thread::sleep(self.settle_delay);
            }
            post = self.controller.frontmost_pid();
            let post_wid = self.controller.frontmost_window_id();
            let drifted = post == Some(target_pid)
                || (prior_window_id.is_some() && post_wid.is_some() && post_wid != prior_window_id);
            if drifted {
                if let Err(err) = self.controller.restore_foreground(prior, prior_window_id) {
                    tracing::debug!(
                        prior_pid = ?prior,
                        prior_window_id = ?prior_window_id,
                        target_pid,
                        error = %err,
                        "FocusGuard failed to restore prior foreground focus"
                    );
                } else {
                    restored_focus = true;
                }
            }
        }

        (
            res,
            FocusRestoreOutcome {
                prior_frontmost_pid: prior,
                post_action_frontmost_pid: post,
                prior_frontmost_window_id: prior_window_id,
                prior_cursor_pos: prior_cursor,
                restored_focus,
                restored_cursor: false,
                supported: true,
            },
        )
    }
}
