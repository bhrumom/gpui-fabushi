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

/// Result metadata emitted by [`FocusGuard`] after wrapping a background AX mutation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FocusRestoreOutcome {
    pub prior_frontmost_pid: Option<u32>,
    pub post_action_frontmost_pid: Option<u32>,
    pub restored_focus: bool,
    pub supported: bool,
}

/// Platform focus query and restoration controller used by [`FocusGuard`].
pub trait FocusController: Send + Sync {
    fn frontmost_pid(&self) -> Option<u32>;
    fn activate_pid(&self, pid: u32) -> EngineResult<()>;
    fn supports_focus_restore(&self) -> bool;
}

/// No-op focus controller used on non-macOS platforms and headless test environments.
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

    #[derive(Debug, Default)]
    pub struct MacOsFocusController;

    impl FocusController for MacOsFocusController {
        fn frontmost_pid(&self) -> Option<u32> {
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
            if !unsafe { AXIsProcessTrusted() } {
                return Err(RemoteEngineError::PermissionDenied(
                    "Accessibility permission required to restore frontmost application focus"
                        .to_string(),
                ));
            }
            let app = unsafe { AXUIElementCreateApplication(pid as i32) };
            if app.is_null() {
                return Err(RemoteEngineError::NotFound(format!(
                    "failed to open AXUIElement for prior frontmost PID {pid}"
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

        fn supports_focus_restore(&self) -> bool {
            unsafe { AXIsProcessTrusted() }
        }
    }
}

/// Guards a background accessibility mutation so that if the target application reflexively
/// steals frontmost focus from a different user application, focus is restored after a brief
/// settle window (50ms on live macOS, 0ms in headless tests).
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
        #[cfg(not(target_os = "macos"))]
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

    /// Executes an async mutation targeting `target_pid` and restores prior focus if `target_pid`
    /// reflexively stole frontmost focus from a different PID.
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
                    prior_frontmost_pid: None,
                    post_action_frontmost_pid: None,
                    restored_focus: false,
                    supported: false,
                },
            );
        }

        let prior = self.controller.frontmost_pid();
        let res = op().await;

        let mut post = prior;
        let mut restored_focus = false;
        if let Some(prior_pid) = prior {
            if prior_pid != target_pid {
                if !self.settle_delay.is_zero() {
                    tokio::time::sleep(self.settle_delay).await;
                }
                post = self.controller.frontmost_pid();
                if post == Some(target_pid) {
                    if let Err(err) = self.controller.activate_pid(prior_pid) {
                        tracing::debug!(
                            prior_pid,
                            target_pid,
                            error = %err,
                            "FocusGuard failed to restore prior frontmost PID"
                        );
                    } else {
                        restored_focus = true;
                    }
                }
            }
        }

        (
            res,
            FocusRestoreOutcome {
                prior_frontmost_pid: prior,
                post_action_frontmost_pid: post,
                restored_focus,
                supported: true,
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
                    prior_frontmost_pid: None,
                    post_action_frontmost_pid: None,
                    restored_focus: false,
                    supported: false,
                },
            );
        }

        let prior = self.controller.frontmost_pid();
        let res = op();

        let mut post = prior;
        let mut restored_focus = false;
        if let Some(prior_pid) = prior {
            if prior_pid != target_pid {
                if !self.settle_delay.is_zero() {
                    std::thread::sleep(self.settle_delay);
                }
                post = self.controller.frontmost_pid();
                if post == Some(target_pid) {
                    if let Err(err) = self.controller.activate_pid(prior_pid) {
                        tracing::debug!(
                            prior_pid,
                            target_pid,
                            error = %err,
                            "FocusGuard failed to restore prior frontmost PID"
                        );
                    } else {
                        restored_focus = true;
                    }
                }
            }
        }

        (
            res,
            FocusRestoreOutcome {
                prior_frontmost_pid: prior,
                post_action_frontmost_pid: post,
                restored_focus,
                supported: true,
            },
        )
    }
}
