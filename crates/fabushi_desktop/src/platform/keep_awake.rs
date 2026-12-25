//! Cross-platform OS Keep-Awake & App Nap Suppression Controller for **Fabushi**.
//!
//! Keeps Fabushi and embedded mini-apps running continuously while the screen is locked,
//! the display is turned off, or the computer is idle — without preventing the monitor
//! from sleeping or the screen from locking:
//! - **macOS**: `NSProcessInfo` activity token (`NSActivityUserInitiated | NSActivityLatencyCritical |
//!   NSActivitySuddenTerminationDisabled | NSActivityAutomaticTerminationDisabled`, omitting
//!   `NSActivityIdleDisplaySleepDisabled`) + IOKit `kIOPMAssertionTypePreventUserIdleSystemSleep`
//!   via `native/macos_keep_awake.m`.
//! - **Windows**: Dedicated zero-poll worker thread (`fabushi-win-keep-awake`) blocking on an
//!   `mpsc::Receiver<bool>`, calling `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`
//!   (omitting `ES_DISPLAY_REQUIRED`) plus best-effort dynamic EcoQoS/PowerThrottling disable via
//!   `SetProcessInformation`.
//! - **Linux**: `systemd-inhibit --what=idle:sleep` (with automatic fallback to `--what=idle` if
//!   polkit denies `sleep`) running `cat` with a minimal env allowlist, Unix `process_group(0)`
//!   isolation, and clean EOF + `killpg(SIGTERM)` + `wait()` reaping.

/// Manages OS-level idle-sleep and throttling suppression for Fabushi Desktop.
///
/// Automatically releases any active OS assertion or inhibitor child process when disabled
/// or dropped. In unit tests and `GPUI_OFFLINE_TEST` runs, transitions are tracked cleanly
/// in memory without acquiring real OS power locks.
pub struct KeepAwakeController {
    enabled: bool,
    backend: PlatformKeepAwakeBackend,
}

impl KeepAwakeController {
    /// Creates a new controller in the disabled state without acquiring OS locks.
    pub fn new() -> Self {
        Self {
            enabled: false,
            backend: PlatformKeepAwakeBackend::default(),
        }
    }

    /// Returns `true` when keep-awake suppression is currently active.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enables or disables OS keep-awake suppression.
    ///
    /// Returns `true` when the controller transitioned state (or re-acquired a dropped
    /// inhibitor), and `false` on idempotent no-ops or if the OS backend could not acquire
    /// a keep-awake assertion.
    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if !native_allowed() {
            if self.enabled == enabled {
                return false;
            }
            self.enabled = enabled;
            return true;
        }

        if enabled {
            if self.enabled && self.backend.is_active() {
                return false;
            }
            let ok = self.backend.enable();
            self.enabled = ok;
            ok
        } else {
            let was_enabled = self.enabled;
            self.backend.disable();
            self.enabled = false;
            was_enabled
        }
    }
}

impl Default for KeepAwakeController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for KeepAwakeController {
    fn drop(&mut self) {
        let _ = self.set_enabled(false);
        self.backend.disable();
    }
}

fn native_allowed() -> bool {
    !cfg!(test) && std::env::var_os("GPUI_OFFLINE_TEST").is_none()
}

#[cfg(target_os = "macos")]
mod macos_backend {
    unsafe extern "C" {
        fn fabushi_macos_set_keep_awake(enabled: i32) -> i32;
    }

    #[derive(Default)]
    pub(super) struct PlatformKeepAwakeBackend {
        active: bool,
    }

    impl PlatformKeepAwakeBackend {
        pub(super) fn enable(&mut self) -> bool {
            if self.active {
                return true;
            }
            let ok = unsafe { fabushi_macos_set_keep_awake(1) } != 0;
            self.active = ok;
            ok
        }

        pub(super) fn disable(&mut self) {
            if self.active {
                self.active = false;
                let _ = unsafe { fabushi_macos_set_keep_awake(0) };
            }
        }

        pub(super) fn is_active(&mut self) -> bool {
            self.active
        }
    }

    impl Drop for PlatformKeepAwakeBackend {
        fn drop(&mut self) {
            self.disable();
        }
    }
}

#[cfg(target_os = "macos")]
use macos_backend::PlatformKeepAwakeBackend;

#[cfg(target_os = "windows")]
mod windows_backend {
    use std::ffi::{c_char, c_void};
    use std::sync::mpsc;
    use std::thread::JoinHandle;

    /// Prevents idle system sleep while still allowing the display to turn off and lock
    /// (intentionally omits `ES_DISPLAY_REQUIRED = 0x0000_0002`).
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_CONTINUOUS: u32 = 0x8000_0000;

    /// `PROCESS_INFORMATION_CLASS::ProcessPowerThrottling` (Windows 10 1709+).
    const PROCESS_POWER_THROTTLING: u32 = 4;
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;

    #[repr(C)]
    struct ProcessPowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    type SetProcessInformationFn =
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadExecutionState(es_flags: u32) -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetModuleHandleA(module_name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const c_char) -> *const c_void;
    }

    /// Best-effort dynamic toggle for Windows EcoQoS / execution-speed power throttling.
    /// - `disable_throttling = true`: explicitly disables EcoQoS (`ControlMask = EXECUTION_SPEED`, `StateMask = 0`).
    /// - `disable_throttling = false`: restores OS default policy (`ControlMask = 0`, `StateMask = 0`).
    fn set_windows_power_throttling(disable_throttling: bool) {
        unsafe {
            let kernel32 = GetModuleHandleA(c"kernel32.dll".as_ptr());
            if kernel32.is_null() {
                return;
            }
            let proc_addr = GetProcAddress(kernel32, c"SetProcessInformation".as_ptr());
            if proc_addr.is_null() {
                return;
            }
            let set_process_info: SetProcessInformationFn = std::mem::transmute(proc_addr);
            let mut state = ProcessPowerThrottlingState {
                version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                control_mask: if disable_throttling {
                    PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                } else {
                    0
                },
                state_mask: 0,
            };
            let _ = set_process_info(
                GetCurrentProcess(),
                PROCESS_POWER_THROTTLING,
                (&mut state as *mut ProcessPowerThrottlingState).cast::<c_void>(),
                std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
            );
        }
    }

    struct WinKeepAwakeWorker {
        cmd_tx: Option<mpsc::SyncSender<bool>>,
        ack_rx: mpsc::Receiver<bool>,
        join: Option<JoinHandle<()>>,
    }

    impl WinKeepAwakeWorker {
        fn spawn() -> Option<Self> {
            let (cmd_tx, cmd_rx) = mpsc::sync_channel::<bool>(1);
            let (ack_tx, ack_rx) = mpsc::sync_channel::<bool>(1);
            let join = std::thread::Builder::new()
                .name("fabushi-win-keep-awake".to_string())
                .spawn(move || {
                    while let Ok(enable) = cmd_rx.recv() {
                        let ok = if enable {
                            set_windows_power_throttling(true);
                            unsafe {
                                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) != 0
                            }
                        } else {
                            let cleared = unsafe { SetThreadExecutionState(ES_CONTINUOUS) != 0 };
                            set_windows_power_throttling(false);
                            cleared
                        };
                        let _ = ack_tx.send(ok);
                    }
                    let _ = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
                    set_windows_power_throttling(false);
                })
                .ok()?;
            Some(Self {
                cmd_tx: Some(cmd_tx),
                ack_rx,
                join: Some(join),
            })
        }

        fn send_state(&self, enable: bool) -> bool {
            let Some(ref tx) = self.cmd_tx else {
                return false;
            };
            if tx.send(enable).is_err() {
                return false;
            }
            self.ack_rx.recv().unwrap_or(false)
        }

        fn shutdown(&mut self) {
            drop(self.cmd_tx.take());
            if let Some(handle) = self.join.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for WinKeepAwakeWorker {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    #[derive(Default)]
    pub(super) struct PlatformKeepAwakeBackend {
        active: bool,
        worker: Option<WinKeepAwakeWorker>,
    }

    impl PlatformKeepAwakeBackend {
        pub(super) fn enable(&mut self) -> bool {
            if self.active && self.worker.is_some() {
                return true;
            }
            if self.worker.is_none() {
                self.worker = WinKeepAwakeWorker::spawn();
            }
            let ok = self
                .worker
                .as_ref()
                .is_some_and(|worker| worker.send_state(true));
            if !ok {
                self.worker = None;
            }
            self.active = ok;
            ok
        }

        pub(super) fn disable(&mut self) {
            if self.active {
                if let Some(ref worker) = self.worker {
                    let _ = worker.send_state(false);
                }
                self.active = false;
            }
        }

        pub(super) fn is_active(&mut self) -> bool {
            self.active && self.worker.is_some()
        }
    }

    impl Drop for PlatformKeepAwakeBackend {
        fn drop(&mut self) {
            self.disable();
            if let Some(mut worker) = self.worker.take() {
                worker.shutdown();
            }
        }
    }
}

#[cfg(target_os = "windows")]
use windows_backend::PlatformKeepAwakeBackend;

#[cfg(target_os = "linux")]
mod linux_backend {
    use std::ffi::c_int;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const SIGTERM: c_int = 15;
    const SIGKILL: c_int = 9;
    const INHIBIT_VERIFY_WAIT: Duration = Duration::from_millis(50);
    const TERMINATE_GRACE_WAIT: Duration = Duration::from_millis(200);
    const TERMINATE_POLL_STEP: Duration = Duration::from_millis(10);

    pub(super) const LINUX_INHIBIT_ENV_ALLOWLIST: &[&str] = &[
        "PATH",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "SYSTEMD_BUS_TIMEOUT",
    ];

    unsafe extern "C" {
        fn killpg(pgrp: c_int, sig: c_int) -> c_int;
    }

    pub(super) fn build_systemd_inhibit_command(what: &str) -> Command {
        let mut cmd = Command::new("systemd-inhibit");
        cmd.env_clear();
        for key in LINUX_INHIBIT_ENV_ALLOWLIST {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        cmd.arg(format!("--what={what}"))
            .arg("--who=Fabushi")
            .arg("--why=Keep Fabushi and mini-apps running while locked or idle")
            .arg("--mode=block")
            .arg("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        cmd
    }

    fn spawn_inhibit(what: &str) -> Option<Child> {
        let mut child = build_systemd_inhibit_command(what).spawn().ok()?;
        let deadline = Instant::now() + INHIBIT_VERIFY_WAIT;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return None,
                Ok(None) => std::thread::sleep(TERMINATE_POLL_STEP),
            }
        }
        match child.try_wait() {
            Ok(None) => Some(child),
            Ok(Some(_)) | Err(_) => None,
        }
    }

    pub(super) fn terminate_and_reap_child(mut child: Child) {
        // Drop stdin first so `cat` observes EOF and releases the inhibitor lock promptly.
        drop(child.stdin.take());
        let pgid = c_int::try_from(child.id()).ok().filter(|&p| p > 0);
        if let Some(pgrp) = pgid {
            unsafe {
                let _ = killpg(pgrp, SIGTERM);
            }
        }
        let deadline = Instant::now() + TERMINATE_GRACE_WAIT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(TERMINATE_POLL_STEP);
                }
                _ => break,
            }
        }
        if let Some(pgrp) = pgid {
            unsafe {
                let _ = killpg(pgrp, SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    #[derive(Default)]
    pub(super) struct PlatformKeepAwakeBackend {
        child: Option<Child>,
    }

    impl PlatformKeepAwakeBackend {
        pub(super) fn enable(&mut self) -> bool {
            if self.is_active() {
                return true;
            }
            let spawned = spawn_inhibit("idle:sleep").or_else(|| spawn_inhibit("idle"));
            if let Some(child) = spawned {
                self.child = Some(child);
                true
            } else {
                false
            }
        }

        pub(super) fn disable(&mut self) {
            if let Some(child) = self.child.take() {
                terminate_and_reap_child(child);
            }
        }

        pub(super) fn is_active(&mut self) -> bool {
            let Some(child) = self.child.as_mut() else {
                return false;
            };
            match child.try_wait() {
                Ok(None) => true,
                Ok(Some(_)) | Err(_) => {
                    self.child = None;
                    false
                }
            }
        }
    }

    impl Drop for PlatformKeepAwakeBackend {
        fn drop(&mut self) {
            self.disable();
        }
    }
}

#[cfg(target_os = "linux")]
use linux_backend::PlatformKeepAwakeBackend;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod fallback_backend {
    #[derive(Default)]
    pub(super) struct PlatformKeepAwakeBackend;

    impl PlatformKeepAwakeBackend {
        pub(super) fn enable(&mut self) -> bool {
            false
        }

        pub(super) fn disable(&mut self) {}

        pub(super) fn is_active(&mut self) -> bool {
            false
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
use fallback_backend::PlatformKeepAwakeBackend;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_starts_disabled_and_transitions_idempotently() {
        let mut ctrl = KeepAwakeController::new();
        assert!(!ctrl.is_enabled());
        assert!(!native_allowed());

        // Disabling while already disabled is a no-op.
        assert!(!ctrl.set_enabled(false));
        assert!(!ctrl.is_enabled());

        // Enabling transitions cleanly; repeated enables are idempotent.
        assert!(ctrl.set_enabled(true));
        assert!(ctrl.is_enabled());
        assert!(!ctrl.set_enabled(true));
        assert!(ctrl.is_enabled());

        // Disabling transitions cleanly; repeated disables are idempotent.
        assert!(ctrl.set_enabled(false));
        assert!(!ctrl.is_enabled());
        assert!(!ctrl.set_enabled(false));
        assert!(!ctrl.is_enabled());

        // Re-enable before Drop to verify drop runs cleanly without panicking.
        assert!(ctrl.set_enabled(true));
        assert!(ctrl.is_enabled());
        drop(ctrl);
    }

    #[test]
    fn default_controller_matches_new_and_cleanly_drops_from_enabled_state() {
        let mut ctrl = KeepAwakeController::default();
        assert!(!ctrl.is_enabled());
        assert!(ctrl.set_enabled(true));
        assert!(ctrl.is_enabled());
        drop(ctrl);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_inhibit_command_uses_expected_args_and_minimal_env_allowlist() {
        let cmd = linux_backend::build_systemd_inhibit_command("idle:sleep");
        assert_eq!(cmd.get_program(), "systemd-inhibit");
        let args: Vec<&str> = cmd.get_args().filter_map(|a| a.to_str()).collect();
        assert_eq!(
            args,
            vec![
                "--what=idle:sleep",
                "--who=Fabushi",
                "--why=Keep Fabushi and mini-apps running while locked or idle",
                "--mode=block",
                "cat",
            ]
        );
        for (key, _) in cmd.get_envs() {
            let key_str = key.to_str().expect("utf8 env key");
            assert!(
                linux_backend::LINUX_INHIBIT_ENV_ALLOWLIST.contains(&key_str),
                "unexpected env var leaked into systemd-inhibit: {key_str}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_terminate_and_reap_child_releases_process_group_cleanly() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn cat for reap test");
        let pid = child.id();
        linux_backend::terminate_and_reap_child(child);

        // Process should be reaped cleanly (no live PID or zombie entry in /proc).
        let proc_stat = format!("/proc/{pid}/stat");
        assert!(
            !std::path::Path::new(&proc_stat).exists(),
            "child pid {pid} was not cleanly reaped"
        );
    }
}
