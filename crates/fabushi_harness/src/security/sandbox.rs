//! OS sandbox capability probing and supervised subprocess execution.
//!
//! Provides:
//! - [`SandboxProfile`] (`ReadOnly`, `WorkspaceWrite`, `UnsandboxedApproved`)
//! - Platform capability probing (`sandbox-exec` on macOS, `bwrap` on Linux, explicit
//!   [`SandboxCapability::Degraded`] reporting when absent)
//! - [`SupervisedChild`]: isolated `HOME` (never forwards real host `HOME`), Unix
//!   `process_group(0)` + `kill_on_drop(true)`, whole-process-tree termination via `libc::killpg`,
//!   first-byte and total execution timeouts, and bounded streaming stdout/stderr collection.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

const DEFAULT_MAX_STREAM_BYTES: usize = 256 * 1024;
const STREAM_CHUNK_BYTES: usize = 4096;

/// Safe environment variable names allowed to pass through from the host.
/// Crucially excludes `HOME`, `USERPROFILE`, cloud keys, and API tokens.
const SAFE_ENV_PASSTHROUGH: &[&str] = &["PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ"];

/// Filesystem/process isolation profile for supervised subprocesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxProfile {
    /// Strict read-only workspace access; writes are denied (except process-local temp home if needed).
    ReadOnly,
    /// Writes restricted to the explicit `workspace_root` and isolated temporary home.
    WorkspaceWrite,
    /// Explicitly user-approved unsandboxed execution (still supervised with process group & timeouts).
    UnsandboxedApproved,
}

/// Native OS sandboxing mechanism detected on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxBackend {
    MacOsSeatbelt,
    LinuxBubblewrap,
    None,
}

/// Result of probing platform OS sandboxing availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxCapability {
    Enforced {
        backend: SandboxBackend,
        binary_path: PathBuf,
    },
    Degraded {
        reason: String,
    },
}

impl SandboxCapability {
    pub fn is_enforced(&self) -> bool {
        matches!(self, Self::Enforced { .. })
    }
}

/// Why a supervised child process was forcibly terminated due to a timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutReason {
    FirstByte,
    Total,
}

/// Errors produced by [`SupervisedChild`].
#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("program name cannot be empty")]
    EmptyProgram,
    #[error("sandbox enforcement required for profile {profile:?} but unavailable: {reason}")]
    SandboxUnavailable {
        profile: SandboxProfile,
        reason: String,
    },
    #[error("failed to create isolated temporary HOME directory: {0}")]
    TempHomeCreate(String),
    #[error("failed to spawn supervised process `{program}`: {reason}")]
    SpawnFailed { program: String, reason: String },
    #[error("failed waiting on supervised process: {0}")]
    WaitFailed(String),
}

/// Specification for launching a [`SupervisedChild`].
#[derive(Debug, Clone)]
pub struct SupervisedCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub workspace_root: PathBuf,
    pub profile: SandboxProfile,
    pub first_byte_timeout: Option<Duration>,
    pub total_timeout: Duration,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    pub extra_env: Vec<(String, String)>,
    /// When `false`, refuses to spawn `ReadOnly` / `WorkspaceWrite` commands if no OS sandbox exists.
    pub allow_degraded_fallback: bool,
}

impl SupervisedCommandSpec {
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
        workspace_root: impl Into<PathBuf>,
        profile: SandboxProfile,
    ) -> Self {
        let root = workspace_root.into();
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: root.clone(),
            workspace_root: root,
            profile,
            first_byte_timeout: None,
            total_timeout: Duration::from_secs(30),
            max_stdout_bytes: DEFAULT_MAX_STREAM_BYTES,
            max_stderr_bytes: DEFAULT_MAX_STREAM_BYTES,
            extra_env: Vec::new(),
            allow_degraded_fallback: true,
        }
    }
}

/// Bounded execution result of a [`SupervisedChild`].
#[derive(Debug, Clone)]
pub struct SupervisedOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: Option<TimeoutReason>,
    pub sandbox_capability: SandboxCapability,
    pub elapsed: Duration,
}

/// Probes native OS sandboxing support (`sandbox-exec` on macOS, `bwrap` on Linux).
pub fn probe_sandbox_capability() -> SandboxCapability {
    #[cfg(target_os = "macos")]
    {
        if let Some(bin) = find_executable(&["/usr/bin/sandbox-exec"], "sandbox-exec") {
            return SandboxCapability::Enforced {
                backend: SandboxBackend::MacOsSeatbelt,
                binary_path: bin,
            };
        }
        SandboxCapability::Degraded {
            reason: "macOS `sandbox-exec` binary not found".to_string(),
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(bin) = find_executable(&["/usr/bin/bwrap", "/bin/bwrap"], "bwrap") {
            return SandboxCapability::Enforced {
                backend: SandboxBackend::LinuxBubblewrap,
                binary_path: bin,
            };
        }
        SandboxCapability::Degraded {
            reason: "Linux `bwrap` (bubblewrap) binary not found".to_string(),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        SandboxCapability::Degraded {
            reason: format!(
                "no native OS sandbox backend configured for platform `{}`",
                std::env::consts::OS
            ),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn find_executable(absolute_candidates: &[&str], path_name: &str) -> Option<PathBuf> {
    for candidate in absolute_candidates {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join(path_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Builds a macOS Seatbelt profile string for `ReadOnly` or `WorkspaceWrite`.
pub fn build_seatbelt_profile(
    profile: SandboxProfile,
    workspace_root: &Path,
    isolated_home: &Path,
) -> Option<String> {
    if profile == SandboxProfile::UnsandboxedApproved {
        return None;
    }
    let canon_home =
        std::fs::canonicalize(isolated_home).unwrap_or_else(|_| isolated_home.to_path_buf());
    let home_escaped = escape_sbpl_path(&canon_home);

    match profile {
        SandboxProfile::ReadOnly => Some(format!(
            "(version 1)\n\
             (allow default)\n\
             (deny file-write*)\n\
             (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"))\n\
             (allow file-write* (subpath \"{home_escaped}\"))\n"
        )),
        SandboxProfile::WorkspaceWrite => {
            let canon_ws = std::fs::canonicalize(workspace_root)
                .unwrap_or_else(|_| workspace_root.to_path_buf());
            let ws_escaped = escape_sbpl_path(&canon_ws);
            Some(format!(
                "(version 1)\n\
                 (allow default)\n\
                 (deny file-write*)\n\
                 (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"))\n\
                 (allow file-write* (subpath \"{ws_escaped}\"))\n\
                 (allow file-write* (subpath \"{home_escaped}\"))\n"
            ))
        }
        SandboxProfile::UnsandboxedApproved => None,
    }
}

fn escape_sbpl_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// Supervised subprocess handle guaranteeing isolated `HOME`, process-group isolation,
/// bounded streaming output, timeouts, and whole-process-tree kill on drop or timeout.
pub struct SupervisedChild {
    child: Child,
    pid: Option<u32>,
    _isolated_home: TempDir,
    sandbox_capability: SandboxCapability,
    first_byte_timeout: Option<Duration>,
    total_timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    started_at: Instant,
}

impl SupervisedChild {
    /// Spawns a supervised subprocess according to `spec`.
    pub fn spawn(spec: &SupervisedCommandSpec) -> Result<Self, SandboxError> {
        if spec.program.trim().is_empty() {
            return Err(SandboxError::EmptyProgram);
        }

        let capability = probe_sandbox_capability();
        if spec.profile != SandboxProfile::UnsandboxedApproved
            && !capability.is_enforced()
            && !spec.allow_degraded_fallback
        {
            let reason = match capability {
                SandboxCapability::Degraded { reason } => reason,
                SandboxCapability::Enforced { .. } => String::new(),
            };
            return Err(SandboxError::SandboxUnavailable {
                profile: spec.profile,
                reason,
            });
        }

        let isolated_home = tempfile::Builder::new()
            .prefix("fabushi-home-")
            .tempdir()
            .map_err(|e| SandboxError::TempHomeCreate(e.to_string()))?;
        let isolated_tmp = isolated_home.path().join("tmp");
        std::fs::create_dir_all(&isolated_tmp)
            .map_err(|e| SandboxError::TempHomeCreate(e.to_string()))?;

        let mut cmd = build_os_command(spec, &capability, isolated_home.path());
        cmd.current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();

        for key in SAFE_ENV_PASSTHROUGH {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        // Explicitly isolate HOME / TMPDIR so host secrets under real $HOME are never forwarded.
        cmd.env("HOME", isolated_home.path());
        cmd.env("USERPROFILE", isolated_home.path());
        cmd.env("TMPDIR", &isolated_tmp);
        cmd.env("TEMP", &isolated_tmp);
        cmd.env("TMP", &isolated_tmp);

        for (k, v) in &spec.extra_env {
            // Never permit overriding isolated HOME back to host HOME via extra_env.
            if k.eq_ignore_ascii_case("HOME") || k.eq_ignore_ascii_case("USERPROFILE") {
                continue;
            }
            cmd.env(k, v);
        }

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let child = cmd.spawn().map_err(|e| SandboxError::SpawnFailed {
            program: spec.program.clone(),
            reason: e.to_string(),
        })?;
        let pid = child.id();

        Ok(Self {
            child,
            pid,
            _isolated_home: isolated_home,
            sandbox_capability: capability,
            first_byte_timeout: spec.first_byte_timeout,
            total_timeout: spec.total_timeout,
            max_stdout_bytes: spec.max_stdout_bytes,
            max_stderr_bytes: spec.max_stderr_bytes,
            started_at: Instant::now(),
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn sandbox_capability(&self) -> &SandboxCapability {
        &self.sandbox_capability
    }

    /// Terminates the entire process group on Unix (`killpg`) or the child process on non-Unix.
    pub fn kill_process_tree(&mut self) {
        if let Some(pid) = self.pid {
            kill_pid_group(pid);
        }
        let _ = self.child.start_kill();
    }

    /// Runs the child to completion with bounded stdout/stderr collection and timeouts.
    pub async fn wait_with_bounded_output(mut self) -> Result<SupervisedOutput, SandboxError> {
        let stdout_pipe = self.child.stdout.take();
        let stderr_pipe = self.child.stderr.take();

        let (fb_tx_out, fb_rx_out) = oneshot::channel::<()>();
        let (fb_tx_err, fb_rx_err) = oneshot::channel::<()>();

        let max_out = self.max_stdout_bytes;
        let max_err = self.max_stderr_bytes;

        let stdout_task = tokio::spawn(async move {
            match stdout_pipe {
                Some(reader) => read_stream_bounded(reader, max_out, Some(fb_tx_out)).await,
                None => (Vec::new(), false),
            }
        });
        let stderr_task = tokio::spawn(async move {
            match stderr_pipe {
                Some(reader) => read_stream_bounded(reader, max_err, Some(fb_tx_err)).await,
                None => (Vec::new(), false),
            }
        });

        let pid = self.pid;
        let mut timed_out: Option<TimeoutReason> = None;
        let total_deadline = tokio::time::Instant::now() + self.total_timeout;
        let total_sleep = tokio::time::sleep_until(total_deadline);
        tokio::pin!(total_sleep);

        let exit_status = if let Some(fb_dur) = self.first_byte_timeout {
            let fb_sleep = tokio::time::sleep(fb_dur);
            tokio::pin!(fb_sleep);

            let wait_fut = self.child.wait();
            tokio::pin!(wait_fut);

            let first_byte_fut = async {
                tokio::select! {
                    r = fb_rx_out => r.is_ok(),
                    r = fb_rx_err => r.is_ok(),
                }
            };
            tokio::pin!(first_byte_fut);

            let mut finished_status = None;

            tokio::select! {
                res = &mut wait_fut => {
                    finished_status = Some(res.map_err(|e| SandboxError::WaitFailed(e.to_string()))?);
                }
                _ = &mut first_byte_fut => {}
                _ = &mut fb_sleep => {
                    timed_out = Some(TimeoutReason::FirstByte);
                }
                _ = &mut total_sleep => {
                    timed_out = Some(TimeoutReason::Total);
                }
            }

            if timed_out.is_some() {
                if let Some(pgid) = pid {
                    kill_pid_group(pgid);
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), &mut wait_fut).await;
                None
            } else if let Some(status) = finished_status {
                Some(status)
            } else {
                // First byte arrived (or pipes closed); wait for exit or total timeout.
                tokio::select! {
                    res = &mut wait_fut => Some(res.map_err(|e| SandboxError::WaitFailed(e.to_string()))?),
                    _ = &mut total_sleep => {
                        timed_out = Some(TimeoutReason::Total);
                        if let Some(pgid) = pid {
                            kill_pid_group(pgid);
                        }
                        let _ = tokio::time::timeout(Duration::from_secs(2), &mut wait_fut).await;
                        None
                    }
                }
            }
        } else {
            let wait_fut = self.child.wait();
            tokio::pin!(wait_fut);
            tokio::select! {
                res = &mut wait_fut => Some(res.map_err(|e| SandboxError::WaitFailed(e.to_string()))?),
                _ = &mut total_sleep => {
                    timed_out = Some(TimeoutReason::Total);
                    if let Some(pgid) = pid {
                        kill_pid_group(pgid);
                    }
                    let _ = tokio::time::timeout(Duration::from_secs(2), &mut wait_fut).await;
                    None
                }
            }
        };

        if timed_out.is_some() {
            self.kill_process_tree();
        }

        let (stdout, stdout_truncated) = tokio::time::timeout(Duration::from_secs(2), stdout_task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let (stderr, stderr_truncated) = tokio::time::timeout(Duration::from_secs(2), stderr_task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

        Ok(SupervisedOutput {
            exit_code: exit_status.and_then(|s| s.code()),
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            sandbox_capability: self.sandbox_capability.clone(),
            elapsed: self.started_at.elapsed(),
        })
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_pid_group(pid);
        }
    }
}

fn build_os_command(
    spec: &SupervisedCommandSpec,
    capability: &SandboxCapability,
    isolated_home: &Path,
) -> Command {
    match (spec.profile, capability) {
        (
            SandboxProfile::ReadOnly | SandboxProfile::WorkspaceWrite,
            SandboxCapability::Enforced {
                backend: SandboxBackend::MacOsSeatbelt,
                binary_path,
            },
        ) => {
            if let Some(sbpl) =
                build_seatbelt_profile(spec.profile, &spec.workspace_root, isolated_home)
            {
                let mut cmd = Command::new(binary_path);
                cmd.arg("-p").arg(sbpl).arg(&spec.program).args(&spec.args);
                return cmd;
            }
        }
        (
            SandboxProfile::ReadOnly | SandboxProfile::WorkspaceWrite,
            SandboxCapability::Enforced {
                backend: SandboxBackend::LinuxBubblewrap,
                binary_path,
            },
        ) => {
            let mut cmd = Command::new(binary_path);
            cmd.args(["--die-with-parent", "--ro-bind", "/", "/"]);
            if spec.profile == SandboxProfile::WorkspaceWrite {
                cmd.arg("--bind")
                    .arg(&spec.workspace_root)
                    .arg(&spec.workspace_root);
            }
            cmd.arg("--bind")
                .arg(isolated_home)
                .arg(isolated_home)
                .arg("--dev")
                .arg("/dev")
                .arg("--proc")
                .arg("/proc")
                .arg("--")
                .arg(&spec.program)
                .args(&spec.args);
            return cmd;
        }
        _ => {}
    }

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    cmd
}

#[cfg(unix)]
fn kill_pid_group(pid: u32) {
    if pid == 0 {
        return;
    }
    let pgid = pid as libc::pid_t;
    if pgid > 0 {
        // SAFETY: `pgid` was created with `process_group(0)` for this child process.
        unsafe {
            let _ = libc::killpg(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_pid_group(_pid: u32) {}

async fn read_stream_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
    mut first_byte_tx: Option<oneshot::Sender<()>>,
) -> (Vec<u8>, bool) {
    let mut buf = Vec::with_capacity(max_bytes.min(8192));
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];
    let mut truncated = false;

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if let Some(tx) = first_byte_tx.take() {
                    let _ = tx.send(());
                }
                if buf.len() < max_bytes {
                    let remaining = max_bytes - buf.len();
                    let take = n.min(remaining);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }

    (buf, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_sandbox_capability_returns_structured_status() {
        let cap = probe_sandbox_capability();
        #[cfg(target_os = "macos")]
        {
            if Path::new("/usr/bin/sandbox-exec").is_file() {
                assert!(matches!(
                    cap,
                    SandboxCapability::Enforced {
                        backend: SandboxBackend::MacOsSeatbelt,
                        ..
                    }
                ));
            }
        }
        let _ = cap.is_enforced();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervised_child_isolates_home_and_bounds_stdout() {
        let ws = tempfile::tempdir().expect("ws");
        let real_home = std::env::var("HOME").unwrap_or_default();

        // 1. Verify real HOME is never leaked to the child even if passed in extra_env.
        let mut spec = SupervisedCommandSpec::new(
            "/bin/sh",
            ["-c", "printf '%s' \"$HOME\""],
            ws.path(),
            SandboxProfile::UnsandboxedApproved,
        );
        spec.extra_env.push(("HOME".to_string(), real_home.clone()));
        let out = SupervisedChild::spawn(&spec)
            .expect("spawn")
            .wait_with_bounded_output()
            .await
            .expect("wait");
        assert_eq!(out.exit_code, Some(0));
        let child_home = String::from_utf8_lossy(&out.stdout);
        assert!(!child_home.is_empty());
        assert_ne!(child_home, real_home);

        // 2. Verify bounded stdout stops allocating beyond max_stdout_bytes.
        let mut flood_spec = SupervisedCommandSpec::new(
            "/bin/sh",
            [
                "-c",
                "dd if=/dev/zero bs=1024 count=64 2>/dev/null | tr '\\0' 'A'",
            ],
            ws.path(),
            SandboxProfile::UnsandboxedApproved,
        );
        flood_spec.max_stdout_bytes = 2048;
        let flood = SupervisedChild::spawn(&flood_spec)
            .expect("spawn flood")
            .wait_with_bounded_output()
            .await
            .expect("wait flood");
        assert_eq!(flood.stdout.len(), 2048);
        assert!(flood.stdout_truncated);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervised_child_timeout_kills_entire_process_tree() {
        let ws = tempfile::tempdir().expect("ws");
        let mut spec = SupervisedCommandSpec::new(
            "/bin/sh",
            ["-c", "sleep 30 & echo $!; wait"],
            ws.path(),
            SandboxProfile::UnsandboxedApproved,
        );
        spec.total_timeout = Duration::from_millis(350);

        let out = SupervisedChild::spawn(&spec)
            .expect("spawn tree")
            .wait_with_bounded_output()
            .await
            .expect("wait tree");
        assert_eq!(out.timed_out, Some(TimeoutReason::Total));

        let grandchild_pid: libc::pid_t = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("grandchild pid printed");
        // Allow brief kernel reap time then verify grandchild was killed via killpg.
        tokio::time::sleep(Duration::from_millis(80)).await;
        // SAFETY: kill(pid, 0) only probes process existence without sending a signal.
        let alive = unsafe { libc::kill(grandchild_pid, 0) } == 0;
        assert!(
            !alive,
            "grandchild process {grandchild_pid} leaked after killpg"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervised_child_enforces_first_byte_timeout() {
        let ws = tempfile::tempdir().expect("ws");
        let mut spec = SupervisedCommandSpec::new(
            "/bin/sh",
            ["-c", "sleep 5; echo late"],
            ws.path(),
            SandboxProfile::UnsandboxedApproved,
        );
        spec.first_byte_timeout = Some(Duration::from_millis(200));
        spec.total_timeout = Duration::from_secs(5);

        let out = SupervisedChild::spawn(&spec)
            .expect("spawn first byte")
            .wait_with_bounded_output()
            .await
            .expect("wait first byte");
        assert_eq!(out.timed_out, Some(TimeoutReason::FirstByte));
        assert!(out.stdout.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_seatbelt_readonly_blocks_workspace_writes() {
        if !probe_sandbox_capability().is_enforced() {
            return;
        }
        let ws = tempfile::tempdir().expect("ws");
        let target = ws.path().join("should_not_exist.txt");
        let spec = SupervisedCommandSpec::new(
            "/bin/sh",
            ["-c", &format!("echo blocked > '{}'", target.display())],
            ws.path(),
            SandboxProfile::ReadOnly,
        );
        let out = SupervisedChild::spawn(&spec)
            .expect("spawn seatbelt")
            .wait_with_bounded_output()
            .await
            .expect("wait seatbelt");
        assert_ne!(out.exit_code, Some(0));
        assert!(!target.exists());
    }
}
