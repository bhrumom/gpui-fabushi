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
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tempfile::TempDir;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

const DEFAULT_MAX_STREAM_BYTES: usize = 256 * 1024;
const STREAM_CHUNK_BYTES: usize = 4096;
const STREAM_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Safe environment variable names allowed to pass through from the host.
/// Crucially excludes `HOME`, `USERPROFILE`, cloud keys, and API tokens.
const SAFE_ENV_PASSTHROUGH: &[&str] = &["PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ"];

/// Environment variables that callers must never override via `extra_env` because they
/// bypass `HOME`/`TMPDIR` isolation or inject shared libraries into sandboxed processes.
const FORBIDDEN_EXTRA_ENV_KEYS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
];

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
    /// Canonical directories/files that MUST be read-denied at the OS sandbox layer
    /// (e.g. protected installed `.fapp` plugin directories and `entitlements.json`).
    pub denied_read_paths: Vec<PathBuf>,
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
        let denied_read_paths =
            crate::apps::InstalledAppSourceGuard::detect_default().protected_app_directories();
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
            denied_read_paths,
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
    build_seatbelt_profile_with_denied_reads(profile, workspace_root, isolated_home, &[])
}

/// Builds a macOS Seatbelt profile string with explicit kernel-level `file-read*` denials
/// (used to block subprocess reads of protected installed `.fapp` plugins and entitlement stores).
pub fn build_seatbelt_profile_with_denied_reads(
    profile: SandboxProfile,
    workspace_root: &Path,
    isolated_home: &Path,
    denied_read_paths: &[PathBuf],
) -> Option<String> {
    if profile == SandboxProfile::UnsandboxedApproved {
        return None;
    }
    let canon_home =
        std::fs::canonicalize(isolated_home).unwrap_or_else(|_| isolated_home.to_path_buf());
    let home_escaped = escape_sbpl_path(&canon_home);
    let mut sbpl = match profile {
        SandboxProfile::ReadOnly => format!(
            "(version 1)\n\
             (allow default)\n\
             (deny file-write*)\n\
             (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"))\n\
             (allow file-write* (subpath \"{home_escaped}\"))\n"
        ),
        SandboxProfile::WorkspaceWrite => {
            let canon_ws = std::fs::canonicalize(workspace_root)
                .unwrap_or_else(|_| workspace_root.to_path_buf());
            let ws_escaped = escape_sbpl_path(&canon_ws);
            format!(
                "(version 1)\n\
                 (allow default)\n\
                 (deny file-write*)\n\
                 (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"))\n\
                 (allow file-write* (subpath \"{ws_escaped}\"))\n\
                 (allow file-write* (subpath \"{home_escaped}\"))\n"
            )
        }
        SandboxProfile::UnsandboxedApproved => return None,
    };
    for path in dedup_denied_paths(denied_read_paths) {
        let escaped = escape_sbpl_path(&path);
        let clause = if path.is_file() { "literal" } else { "subpath" };
        sbpl.push_str(&format!("(deny file-read* ({clause} \"{escaped}\"))\n"));
    }
    Some(sbpl)
}

/// Returns Bubblewrap CLI flags masking existing denied read paths (`--tmpfs` for dirs,
/// `--ro-bind /dev/null` for files).
pub fn bwrap_denied_read_args(denied_read_paths: &[PathBuf]) -> Vec<String> {
    let mut args = Vec::new();
    for path in dedup_denied_paths(denied_read_paths) {
        let rendered = path.to_string_lossy().into_owned();
        if path.is_dir() {
            args.push("--tmpfs".to_string());
            args.push(rendered);
        } else if path.is_file() {
            args.push("--ro-bind".to_string());
            args.push("/dev/null".to_string());
            args.push(rendered);
        }
    }
    args
}

fn dedup_denied_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for raw in paths {
        if !out.contains(raw) {
            out.push(raw.clone());
        }
        if let Ok(canon) = std::fs::canonicalize(raw) {
            if !out.contains(&canon) {
                out.push(canon);
            }
        }
    }
    out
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
    reaped: bool,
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
        if spec.program.contains('\0') {
            return Err(SandboxError::SpawnFailed {
                program: spec.program.clone(),
                reason: "program name contains embedded NUL byte".to_string(),
            });
        }
        if spec.total_timeout.is_zero() {
            return Err(SandboxError::SpawnFailed {
                program: spec.program.clone(),
                reason: "total_timeout must be greater than zero".to_string(),
            });
        }
        if !spec.cwd.is_dir() {
            return Err(SandboxError::SpawnFailed {
                program: spec.program.clone(),
                reason: format!(
                    "working directory `{}` does not exist or is not a directory",
                    spec.cwd.display()
                ),
            });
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
            // Never permit overriding isolated HOME/TMPDIR or injecting dynamic linker preloads.
            if FORBIDDEN_EXTRA_ENV_KEYS
                .iter()
                .any(|blocked| k.eq_ignore_ascii_case(blocked))
            {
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
            reaped: false,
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

        let stdout_buf = Arc::new(Mutex::new((
            Vec::with_capacity(max_out.min(8192)),
            false,
        )));
        let stderr_buf = Arc::new(Mutex::new((
            Vec::with_capacity(max_err.min(8192)),
            false,
        )));

        let out_buf_c = Arc::clone(&stdout_buf);
        let stdout_task = tokio::spawn(async move {
            if let Some(reader) = stdout_pipe {
                read_stream_bounded(reader, max_out, Some(fb_tx_out), out_buf_c).await;
            }
        });
        let err_buf_c = Arc::clone(&stderr_buf);
        let stderr_task = tokio::spawn(async move {
            if let Some(reader) = stderr_pipe {
                read_stream_bounded(reader, max_err, Some(fb_tx_err), err_buf_c).await;
            }
        });

        let pid = self.pid;
        let mut timed_out: Option<TimeoutReason> = None;
        let mut reaped_child = false;
        let total_deadline = tokio::time::Instant::now() + self.total_timeout;
        let total_sleep = tokio::time::sleep_until(total_deadline);
        tokio::pin!(total_sleep);

        let exit_status = if let Some(fb_dur) = self.first_byte_timeout {
            let fb_sleep = tokio::time::sleep(fb_dur);
            tokio::pin!(fb_sleep);

            let wait_fut = self.child.wait();
            tokio::pin!(wait_fut);

            let first_byte_fut = await_any_first_byte(fb_rx_out, fb_rx_err);
            tokio::pin!(first_byte_fut);

            let mut finished_status = None;

            tokio::select! {
                res = &mut wait_fut => {
                    reaped_child = true;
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
                if tokio::time::timeout(STREAM_DRAIN_TIMEOUT, &mut wait_fut)
                    .await
                    .is_ok()
                {
                    reaped_child = true;
                }
                None
            } else if let Some(status) = finished_status {
                Some(status)
            } else {
                // At least 1 byte arrived on stdout or stderr; wait for exit or total timeout.
                tokio::select! {
                    res = &mut wait_fut => {
                        reaped_child = true;
                        Some(res.map_err(|e| SandboxError::WaitFailed(e.to_string()))?)
                    }
                    _ = &mut total_sleep => {
                        timed_out = Some(TimeoutReason::Total);
                        if let Some(pgid) = pid {
                            kill_pid_group(pgid);
                        }
                        if tokio::time::timeout(STREAM_DRAIN_TIMEOUT, &mut wait_fut)
                            .await
                            .is_ok()
                        {
                            reaped_child = true;
                        }
                        None
                    }
                }
            }
        } else {
            let wait_fut = self.child.wait();
            tokio::pin!(wait_fut);
            tokio::select! {
                res = &mut wait_fut => {
                    reaped_child = true;
                    Some(res.map_err(|e| SandboxError::WaitFailed(e.to_string()))?)
                }
                _ = &mut total_sleep => {
                    timed_out = Some(TimeoutReason::Total);
                    if let Some(pgid) = pid {
                        kill_pid_group(pgid);
                    }
                    if tokio::time::timeout(STREAM_DRAIN_TIMEOUT, &mut wait_fut)
                        .await
                        .is_ok()
                    {
                        reaped_child = true;
                    }
                    None
                }
            }
        };

        if timed_out.is_some() {
            self.kill_process_tree();
        }
        self.reaped = reaped_child;

        let (stdout, stdout_truncated) =
            drain_bounded_task(stdout_task, &stdout_buf, pid).await;
        let (stderr, stderr_truncated) =
            drain_bounded_task(stderr_task, &stderr_buf, pid).await;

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
        if !self.reaped {
            if let Some(pid) = self.pid {
                kill_pid_group(pid);
            }
        }
    }
}

/// Resolves ONLY when at least one pipe actually emits a first byte (`Ok(())`).
/// If one or both pipes close with EOF (0 bytes), this future remains pending so `wait_fut`,
/// `first_byte_timeout`, or `total_timeout` decides cleanly.
async fn await_any_first_byte(
    mut rx_out: oneshot::Receiver<()>,
    mut rx_err: oneshot::Receiver<()>,
) {
    tokio::select! {
        res = &mut rx_out => {
            if res.is_ok() {
                return;
            }
            if rx_err.await.is_ok() {
                return;
            }
        }
        res = &mut rx_err => {
            if res.is_ok() {
                return;
            }
            if rx_out.await.is_ok() {
                return;
            }
        }
    }
    std::future::pending::<()>().await;
}

async fn drain_bounded_task(
    mut handle: tokio::task::JoinHandle<()>,
    shared: &Arc<Mutex<(Vec<u8>, bool)>>,
    pgid: Option<u32>,
) -> (Vec<u8>, bool) {
    let mut drain_timed_out = false;
    match tokio::time::timeout(STREAM_DRAIN_TIMEOUT, &mut handle).await {
        Ok(Ok(())) => {}
        Ok(Err(join_err)) => {
            tracing::warn!(error = %join_err, "sandbox stream reader task failed");
            drain_timed_out = true;
        }
        Err(_) => {
            // An orphaned descendant may still be holding the pipe open; kill pgid and abort task.
            if let Some(pid) = pgid {
                kill_pid_group(pid);
            }
            handle.abort();
            drain_timed_out = true;
        }
    }
    let mut guard = shared.lock();
    let bytes = std::mem::take(&mut guard.0);
    let truncated = guard.1 || drain_timed_out;
    (bytes, truncated)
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
            if let Some(sbpl) = build_seatbelt_profile_with_denied_reads(
                spec.profile,
                &spec.workspace_root,
                isolated_home,
                &spec.denied_read_paths,
            ) {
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
            let canon_home = std::fs::canonicalize(isolated_home)
                .unwrap_or_else(|_| isolated_home.to_path_buf());
            let mut cmd = Command::new(binary_path);
            cmd.args(["--die-with-parent", "--ro-bind", "/", "/"]);
            if spec.profile == SandboxProfile::WorkspaceWrite {
                let canon_ws = std::fs::canonicalize(&spec.workspace_root)
                    .unwrap_or_else(|_| spec.workspace_root.clone());
                cmd.arg("--bind").arg(&canon_ws).arg(&canon_ws);
            }
            cmd.args(bwrap_denied_read_args(&spec.denied_read_paths));
            cmd.arg("--bind")
                .arg(&canon_home)
                .arg(&canon_home)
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
    shared: Arc<Mutex<(Vec<u8>, bool)>>,
) {
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if let Some(tx) = first_byte_tx.take() {
                    let _ = tx.send(());
                }
                let mut guard = shared.lock();
                if guard.0.len() < max_bytes {
                    let remaining = max_bytes - guard.0.len();
                    let take = n.min(remaining);
                    guard.0.extend_from_slice(&chunk[..take]);
                    if take < n {
                        guard.1 = true;
                    }
                } else {
                    guard.1 = true;
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "sandbox stream read ended with IO error");
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
