use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, oneshot};

/// Reads from an async stream in fixed chunks, retaining at most `max_bytes` in memory while
/// draining any excess output to prevent unbounded OOM allocations or pipe deadlocks.
async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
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

/// Reads a single newline-delimited line while strictly capping in-memory bytes per line to
/// `max_line_bytes` (draining any remainder up to `\n`/EOF) so a huge single-line stream cannot OOM.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_line_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut line_bytes = Vec::new();
    let mut saw_any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            break;
        }
        saw_any = true;
        let (consume_len, found_nl) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        let slice = if found_nl {
            let mut end = consume_len - 1;
            if end > 0 && available[end - 1] == b'\r' {
                end -= 1;
            }
            &available[..end]
        } else {
            &available[..consume_len]
        };
        if line_bytes.len() < max_line_bytes {
            let take = slice.len().min(max_line_bytes - line_bytes.len());
            line_bytes.extend_from_slice(&slice[..take]);
        }
        reader.consume(consume_len);
        if found_nl {
            break;
        }
    }
    if !saw_any {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&line_bytes).into_owned()))
}

/// Force-terminates an entire Unix process group (`-pid`) created via `Command::process_group(0)`
/// directly via `libc::kill` so background/grandchild processes are never leaked and no `/bin/kill`
/// subprocess is forked inside async tasks.
fn kill_process_group_unix(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        if let Ok(pgid) = libc::pid_t::try_from(pid) {
            if pgid > 0 {
                // SAFETY: Background children are spawned with `Command::process_group(0)`,
                // so `-pgid` signals only this child's process group.
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

use super::security::{evaluate_command_risk_detailed, scan_content_for_injection};
use super::toolsets::{
    BoxFuture, HermesInlineButton, HermesToolContext, HermesToolExecutor, HermesToolResult,
};
use super::watch_runtime::{RegisterBackgroundProcessRequest, TurnSuspendSpec};

/// All 6 supported Hermes terminal execution backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TerminalBackendKind {
    #[default]
    Local,
    Docker,
    Ssh,
    Singularity,
    Modal,
    Daytona,
}

impl TerminalBackendKind {
    pub const ALL: [TerminalBackendKind; 6] = [
        Self::Local,
        Self::Docker,
        Self::Ssh,
        Self::Singularity,
        Self::Modal,
        Self::Daytona,
    ];

    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "docker" => Some(Self::Docker),
            "ssh" => Some(Self::Ssh),
            "singularity" | "apptainer" => Some(Self::Singularity),
            "modal" => Some(Self::Modal),
            "daytona" => Some(Self::Daytona),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Docker => "docker",
            Self::Ssh => "ssh",
            Self::Singularity => "singularity",
            Self::Modal => "modal",
            Self::Daytona => "daytona",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalBackendConfig {
    pub kind: TerminalBackendKind,
    #[serde(default)]
    pub local_desktop_mode: bool,
    pub docker_container: Option<String>,
    pub docker_image: Option<String>,
    pub docker_user: Option<String>,
    pub ssh_host: Option<String>,
    pub ssh_user: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_key_path: Option<PathBuf>,
    pub singularity_image: Option<String>,
    pub modal_app: Option<String>,
    pub modal_sandbox_id: Option<String>,
    pub daytona_workspace: Option<String>,
    pub daytona_api_url: Option<String>,
}

impl Default for TerminalBackendConfig {
    fn default() -> Self {
        Self {
            kind: TerminalBackendKind::Local,
            local_desktop_mode: false,
            docker_container: std::env::var("HERMES_DOCKER_CONTAINER").ok(),
            docker_image: std::env::var("HERMES_DOCKER_IMAGE").ok(),
            docker_user: std::env::var("HERMES_DOCKER_USER").ok(),
            ssh_host: std::env::var("HERMES_SSH_HOST").ok(),
            ssh_user: std::env::var("HERMES_SSH_USER").ok(),
            ssh_port: std::env::var("HERMES_SSH_PORT")
                .ok()
                .and_then(|p| p.parse().ok()),
            ssh_key_path: std::env::var("HERMES_SSH_KEY_PATH").ok().map(PathBuf::from),
            singularity_image: std::env::var("HERMES_SINGULARITY_IMAGE").ok(),
            modal_app: std::env::var("HERMES_MODAL_APP").ok(),
            modal_sandbox_id: std::env::var("HERMES_MODAL_SANDBOX_ID").ok(),
            daytona_workspace: std::env::var("HERMES_DAYTONA_WORKSPACE").ok(),
            daytona_api_url: std::env::var("HERMES_DAYTONA_API_URL").ok(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendCommandSpec {
    pub backend: TerminalBackendKind,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExecOutput {
    pub backend: TerminalBackendKind,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
}

/// Unified trait implemented across all 6 Hermes terminal backends.
pub trait TerminalBackend: Send + Sync {
    fn kind(&self) -> TerminalBackendKind;
    fn build_command_spec(&self, cmd: &str, cwd: &Path) -> Result<BackendCommandSpec, String>;
    fn execute<'a>(
        &'a self,
        cmd: &'a str,
        cwd: &'a Path,
        timeout_ms: u64,
        max_output_bytes: usize,
        env_scrub: bool,
    ) -> BoxFuture<'a, Result<TerminalExecOutput, String>>;
}

pub struct ConfiguredTerminalBackend {
    pub config: TerminalBackendConfig,
}

impl ConfiguredTerminalBackend {
    pub fn new(config: TerminalBackendConfig) -> Self {
        Self { config }
    }
}

impl TerminalBackend for ConfiguredTerminalBackend {
    fn kind(&self) -> TerminalBackendKind {
        self.config.kind
    }

    fn build_command_spec(&self, cmd: &str, cwd: &Path) -> Result<BackendCommandSpec, String> {
        match self.config.kind {
            TerminalBackendKind::Local => {
                let shell = gpui_telegram_core::shell_env::resolve_local_exec_shell();
                let args = shell.args_for_command(cmd);
                Ok(BackendCommandSpec {
                    backend: TerminalBackendKind::Local,
                    program: shell.program,
                    args,
                    cwd: Some(cwd.to_path_buf()),
                })
            }
            TerminalBackendKind::Docker => {
                if let Some(container) = self
                    .config
                    .docker_container
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    let mut args = vec!["exec".into()];
                    if let Some(user) = self.config.docker_user.as_deref().filter(|s| !s.is_empty()) {
                        args.push("-u".into());
                        args.push(user.into());
                    }
                    args.push(container.into());
                    args.push("/bin/sh".into());
                    args.push("-c".into());
                    args.push(cmd.to_string());
                    Ok(BackendCommandSpec {
                        backend: TerminalBackendKind::Docker,
                        program: "docker".into(),
                        args,
                        cwd: None,
                    })
                } else if let Some(image) = self
                    .config
                    .docker_image
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    let mut args = vec![
                        "run".into(),
                        "--rm".into(),
                        "-v".into(),
                        format!("{}:/workspace", cwd.display()),
                        "-w".into(),
                        "/workspace".into(),
                    ];
                    if let Some(user) = self.config.docker_user.as_deref().filter(|s| !s.is_empty()) {
                        args.push("-u".into());
                        args.push(user.into());
                    }
                    args.push(image.into());
                    args.push("/bin/sh".into());
                    args.push("-c".into());
                    args.push(cmd.to_string());
                    Ok(BackendCommandSpec {
                        backend: TerminalBackendKind::Docker,
                        program: "docker".into(),
                        args,
                        cwd: None,
                    })
                } else {
                    Err("Docker terminal backend is not configured: set docker_container (HERMES_DOCKER_CONTAINER) or docker_image (HERMES_DOCKER_IMAGE)".into())
                }
            }
            TerminalBackendKind::Ssh => {
                let host = self
                    .config
                    .ssh_host
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        "SSH terminal backend is not configured: set ssh_host (HERMES_SSH_HOST)"
                            .to_string()
                    })?;
                let mut args = vec![
                    "-o".into(),
                    "BatchMode=yes".into(),
                    "-o".into(),
                    "StrictHostKeyChecking=accept-new".into(),
                ];
                if let Some(port) = self.config.ssh_port {
                    args.push("-p".into());
                    args.push(port.to_string());
                }
                if let Some(key) = &self.config.ssh_key_path {
                    args.push("-i".into());
                    args.push(key.display().to_string());
                }
                let target = match self.config.ssh_user.as_deref().filter(|s| !s.is_empty()) {
                    Some(u) => format!("{u}@{host}"),
                    None => host.to_string(),
                };
                args.push(target);
                args.push(cmd.to_string());
                Ok(BackendCommandSpec {
                    backend: TerminalBackendKind::Ssh,
                    program: "ssh".into(),
                    args,
                    cwd: None,
                })
            }
            TerminalBackendKind::Singularity => {
                let image = self
                    .config
                    .singularity_image
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        "Singularity backend is not configured: set singularity_image (HERMES_SINGULARITY_IMAGE)".to_string()
                    })?;
                Ok(BackendCommandSpec {
                    backend: TerminalBackendKind::Singularity,
                    program: "singularity".into(),
                    args: vec![
                        "exec".into(),
                        image.into(),
                        "/bin/sh".into(),
                        "-c".into(),
                        cmd.to_string(),
                    ],
                    cwd: Some(cwd.to_path_buf()),
                })
            }
            TerminalBackendKind::Modal => {
                if let Some(sandbox) = self
                    .config
                    .modal_sandbox_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    Ok(BackendCommandSpec {
                        backend: TerminalBackendKind::Modal,
                        program: "modal".into(),
                        args: vec![
                            "shell".into(),
                            sandbox.into(),
                            "--cmd".into(),
                            cmd.to_string(),
                        ],
                        cwd: None,
                    })
                } else if let Some(app) = self
                    .config
                    .modal_app
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    Ok(BackendCommandSpec {
                        backend: TerminalBackendKind::Modal,
                        program: "modal".into(),
                        args: vec![
                            "run".into(),
                            app.into(),
                            "--command".into(),
                            cmd.to_string(),
                        ],
                        cwd: None,
                    })
                } else {
                    Err("Modal terminal backend is not configured: set modal_sandbox_id (HERMES_MODAL_SANDBOX_ID) or modal_app (HERMES_MODAL_APP)".into())
                }
            }
            TerminalBackendKind::Daytona => {
                let workspace = self
                    .config
                    .daytona_workspace
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        "Daytona terminal backend is not configured: set daytona_workspace (HERMES_DAYTONA_WORKSPACE)".to_string()
                    })?;
                Ok(BackendCommandSpec {
                    backend: TerminalBackendKind::Daytona,
                    program: "daytona".into(),
                    args: vec![
                        "exec".into(),
                        workspace.into(),
                        "--".into(),
                        "/bin/sh".into(),
                        "-c".into(),
                        cmd.to_string(),
                    ],
                    cwd: None,
                })
            }
        }
    }

    fn execute<'a>(
        &'a self,
        cmd: &'a str,
        cwd: &'a Path,
        timeout_ms: u64,
        max_output_bytes: usize,
        env_scrub: bool,
    ) -> BoxFuture<'a, Result<TerminalExecOutput, String>> {
        Box::pin(async move {
            let spec = self.build_command_spec(cmd, cwd)?;
            let started = Instant::now();
            let mut command =
                build_tokio_command(&spec, env_scrub, self.config.local_desktop_mode);
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            #[cfg(unix)]
            {
                command.process_group(0);
            }

            let mut child = command.spawn().map_err(|e| {
                format!(
                    "Failed to spawn {} backend ('{}'): {e}",
                    spec.backend.as_str(),
                    spec.program
                )
            })?;
            let child_pid = child.id();

            let stdout_pipe = child.stdout.take();
            let stderr_pipe = child.stderr.take();

            let stdout_task = tokio::spawn(async move {
                if let Some(r) = stdout_pipe {
                    read_bounded_stream(r, max_output_bytes).await
                } else {
                    (Vec::new(), false)
                }
            });
            let stderr_task = tokio::spawn(async move {
                if let Some(r) = stderr_pipe {
                    read_bounded_stream(r, max_output_bytes).await
                } else {
                    (Vec::new(), false)
                }
            });

            let mut timed_out = false;
            let exit_code = match tokio::time::timeout(
                Duration::from_millis(timeout_ms.max(100)),
                child.wait(),
            )
            .await
            {
                Ok(Ok(status)) => status.code().unwrap_or(-1),
                Ok(Err(e)) => {
                    return Err(format!("Failed waiting for process: {e}"));
                }
                Err(_) => {
                    timed_out = true;
                    kill_process_group_unix(child_pid);
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    124
                }
            };

            let (raw_out, out_stream_trunc) =
                tokio::time::timeout(Duration::from_millis(500), stdout_task)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
            let (raw_err, err_stream_trunc) =
                tokio::time::timeout(Duration::from_millis(500), stderr_task)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
            let (stdout, out_trunc) = truncate_lossy(&raw_out, max_output_bytes);
            let (stderr, err_trunc) = truncate_lossy(&raw_err, max_output_bytes);

            Ok(TerminalExecOutput {
                backend: spec.backend,
                exit_code,
                stdout,
                stderr,
                truncated: out_stream_trunc || err_stream_trunc || out_trunc || err_trunc,
                timed_out,
                duration_ms: started.elapsed().as_millis() as u64,
            })
        })
    }
}

/// Non-secret user CLI configuration/profile/path env vars that must NEVER be scrubbed so
/// `gcloud`, `aws`, `kubectl`, `docker`, and corporate TLS bundles keep working everywhere.
fn is_safe_user_cli_config_var(upper: &str) -> bool {
    matches!(
        upper,
        "GOOGLE_APPLICATION_CREDENTIALS"
            | "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE"
            | "CLOUDSDK_CORE_PROJECT"
            | "CLOUDSDK_CONFIG"
            | "CLOUDSDK_PYTHON"
            | "CLOUDSDK_ACTIVE_CONFIG_NAME"
            | "AWS_PROFILE"
            | "AWS_DEFAULT_PROFILE"
            | "AWS_REGION"
            | "AWS_DEFAULT_REGION"
            | "AWS_CONFIG_FILE"
            | "AWS_SHARED_CREDENTIALS_FILE"
            | "AWS_CA_BUNDLE"
            | "AWS_SDK_LOAD_CONFIG"
            | "KUBECONFIG"
            | "DOCKER_HOST"
            | "DOCKER_CONTEXT"
            | "DOCKER_CONFIG"
            | "DOCKER_CERT_PATH"
            | "DOCKER_TLS_VERIFY"
            | "SSL_CERT_FILE"
            | "SSL_CERT_DIR"
            | "REQUESTS_CA_BUNDLE"
            | "NODE_EXTRA_CA_CERTS"
            | "GH_CONFIG_DIR"
            | "GIT_CONFIG_COUNT"
            | "GIT_CONFIG_PARAMETERS"
    ) || upper.starts_with("GIT_CONFIG_KEY_")
        || upper.starts_with("GIT_CONFIG_VALUE_")
}

/// Internal host/LLM/database secret env vars scrubbed in ALL modes (including local desktop).
fn is_internal_host_secret_var(upper: &str) -> bool {
    if matches!(
        upper,
        "OPENAI_API_KEY"
            | "OPENAI_ADMIN_KEY"
            | "ANTHROPIC_API_KEY"
            | "DEEPSEEK_API_KEY"
            | "OPENROUTER_API_KEY"
            | "GEMINI_API_KEY"
            | "XAI_API_KEY"
            | "GROK_API_KEY"
            | "DATABASE_URL"
            | "TELEGRAM_BOT_TOKEN"
            | "JWT_SECRET"
            | "SESSION_SECRET"
    ) {
        return true;
    }
    let is_app_prefix = upper.starts_with("FABUSHI_")
        || upper.starts_with("HERMES_")
        || upper.starts_with("MAGPIE_");
    is_app_prefix
        && (upper.contains("KEY")
            || upper.contains("SECRET")
            || upper.contains("TOKEN")
            || upper.contains("PASSWORD")
            || upper.contains("CREDENTIAL"))
}

fn is_sensitive_env_var(name: &str, local_desktop_mode: bool) -> bool {
    let upper = name.to_ascii_uppercase();
    if is_safe_user_cli_config_var(&upper) {
        return false;
    }
    if is_internal_host_secret_var(&upper) {
        return true;
    }
    if local_desktop_mode {
        // On the user's own local desktop machine, preserve the user's local CLI toolchain auth
        // env (e.g. `CLOUDSDK_*`, `GH_TOKEN`, `AWS_*`) just like OpenBot / Dot; stdout/stderr
        // still pass through `scan_content_for_injection` secret redaction before reaching the LLM.
        return false;
    }
    upper.contains("KEY")
        || upper.contains("SECRET")
        || upper.contains("TOKEN")
        || upper.contains("PASSWORD")
        || upper.contains("CREDENTIAL")
        || upper.starts_with("AWS_")
        || upper.starts_with("OPENAI_")
        || upper.starts_with("ANTHROPIC_")
        || upper.starts_with("DEEPSEEK_")
        || upper.starts_with("OPENROUTER_")
        || upper == "DATABASE_URL"
}

fn build_tokio_command(
    spec: &BackendCommandSpec,
    env_scrub: bool,
    local_desktop_mode: bool,
) -> Command {
    let resolved_program = if spec.backend == TerminalBackendKind::Local {
        PathBuf::from(&spec.program)
    } else {
        gpui_telegram_core::shell_env::resolve_executable(&spec.program)
            .unwrap_or_else(|| PathBuf::from(&spec.program))
    };
    let mut command = Command::new(&resolved_program);
    command.args(&spec.args);
    if let Some(dir) = &spec.cwd {
        if dir.is_dir() {
            command.current_dir(dir);
        } else if let Some(home) = gpui_telegram_core::shell_env::user_home_dir().filter(|h| h.is_dir()) {
            command.current_dir(home);
        }
    }

    // Hydrate login-shell PATH and safe user CLI environment variables (macOS/Linux/Windows)
    // so GUI-launched desktop apps find `gcloud`, `gh`, `brew`, `kubectl`, `docker`, etc.
    for (k, v) in gpui_telegram_core::shell_env::launch_env_pairs(Some(&resolved_program), &[]) {
        if !env_scrub || !is_sensitive_env_var(&k, local_desktop_mode) {
            command.env(k, v);
        }
    }

    if env_scrub {
        for (k, _) in std::env::vars() {
            if is_sensitive_env_var(&k, local_desktop_mode) {
                command.env_remove(&k);
            }
        }
    }
    command
}

fn truncate_lossy(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if bytes.len() <= max_bytes {
        (String::from_utf8_lossy(bytes).into_owned(), false)
    } else {
        let mut s = String::from_utf8_lossy(&bytes[..max_bytes]).into_owned();
        s.push_str("\n...[output truncated]...");
        (s, true)
    }
}

/// Real-time push events emitted by background processes in [`ProcessRegistry`].
#[derive(Debug, Clone)]
pub enum ProcessEvent {
    StdoutChunk {
        process_id: String,
        chunk: String,
    },
    StderrChunk {
        process_id: String,
        chunk: String,
    },
    Exited {
        process_id: String,
        exit_code: Option<i32>,
        stdout_tail: String,
        stderr_tail: String,
    },
}

/// Non-destructive full snapshot of a background process (does not advance `poll()` cursors).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessFullSnapshot {
    pub process_id: String,
    pub pid: Option<u32>,
    pub command: String,
    pub cwd: String,
    pub backend: TerminalBackendKind,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub last_output_at_ms: i64,
    pub stdout: String,
    pub stderr: String,
}

/// Decodes a raw pipe byte chunk into UTF-8 while buffering any trailing incomplete multi-byte
/// UTF-8 sequence (1-3 bytes) in `pending` until the next read, preventing `U+FFFD` corruption
/// when CJK/emoji characters straddle 4096-byte pipe read boundaries.
fn decode_utf8_stream_chunk(pending: &mut Vec<u8>, chunk: &[u8], flush_eof: bool) -> String {
    if pending.is_empty() && !flush_eof {
        if let Ok(valid) = std::str::from_utf8(chunk) {
            return valid.to_owned();
        }
    }
    let mut combined = Vec::with_capacity(pending.len() + chunk.len());
    combined.extend_from_slice(pending);
    combined.extend_from_slice(chunk);
    pending.clear();

    let mut out = String::with_capacity(combined.len());
    let mut idx = 0usize;
    while idx < combined.len() {
        match std::str::from_utf8(&combined[idx..]) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    if let Ok(valid) = std::str::from_utf8(&combined[idx..idx + valid_up_to]) {
                        out.push_str(valid);
                    }
                }
                idx += valid_up_to;
                match err.error_len() {
                    Some(bad_len) => {
                        out.push('\u{FFFD}');
                        idx += bad_len;
                    }
                    None => {
                        if flush_eof {
                            out.push('\u{FFFD}');
                        } else {
                            pending.extend_from_slice(&combined[idx..]);
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

/// O(1)-eviction chunked ring buffer replacing O(N) `String::drain(..)` memmoves on 512KB logs.
#[derive(Default)]
struct ChunkedOutputRing {
    chunks: VecDeque<String>,
    total_bytes: usize,
    dropped_bytes: usize,
    read_cursor: usize,
}

impl ChunkedOutputRing {
    fn push(&mut self, text: &str, cap: usize) {
        if text.is_empty() || cap == 0 {
            return;
        }
        if text.len() > cap {
            let mut start = text.len() - cap;
            while start < text.len() && !text.is_char_boundary(start) {
                start += 1;
            }
            let tail = &text[start..];
            self.dropped_bytes = self
                .dropped_bytes
                .saturating_add(self.total_bytes)
                .saturating_add(start);
            self.chunks.clear();
            self.total_bytes = tail.len();
            if !tail.is_empty() {
                self.chunks.push_back(tail.to_owned());
            }
        } else {
            self.total_bytes = self.total_bytes.saturating_add(text.len());
            self.chunks.push_back(text.to_owned());
            while self.total_bytes > cap && self.chunks.len() > 1 {
                if let Some(evicted) = self.chunks.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
                    self.dropped_bytes = self.dropped_bytes.saturating_add(evicted.len());
                } else {
                    break;
                }
            }
        }
        if self.read_cursor < self.dropped_bytes {
            self.read_cursor = self.dropped_bytes;
        }
    }

    fn len(&self) -> usize {
        self.total_bytes
    }

    fn to_full_string(&self) -> String {
        let mut out = String::with_capacity(self.total_bytes);
        for chunk in &self.chunks {
            out.push_str(chunk);
        }
        out
    }

    fn tail_chars(&self, max_chars: usize) -> String {
        if max_chars == 0 || self.chunks.is_empty() {
            return String::new();
        }
        let mut rev_parts: Vec<&str> = Vec::new();
        let mut remaining = max_chars;
        for chunk in self.chunks.iter().rev() {
            let count = chunk.chars().count();
            if count <= remaining {
                rev_parts.push(chunk.as_str());
                remaining -= count;
                if remaining == 0 {
                    break;
                }
            } else {
                let skip = count - remaining;
                if let Some((byte_idx, _)) = chunk.char_indices().nth(skip) {
                    rev_parts.push(&chunk[byte_idx..]);
                }
                break;
            }
        }
        let cap: usize = rev_parts.iter().map(|s| s.len()).sum();
        let mut out = String::with_capacity(cap);
        for part in rev_parts.into_iter().rev() {
            out.push_str(part);
        }
        out
    }

    fn take_delta(&mut self) -> String {
        let end_cursor = self.dropped_bytes.saturating_add(self.total_bytes);
        let start_cursor = self.read_cursor.max(self.dropped_bytes).min(end_cursor);
        if start_cursor >= end_cursor {
            self.read_cursor = end_cursor;
            return String::new();
        }
        let mut out = String::with_capacity(end_cursor - start_cursor);
        let mut offset = self.dropped_bytes;
        for chunk in &self.chunks {
            let chunk_end = offset.saturating_add(chunk.len());
            if chunk_end > start_cursor {
                let mut rel_start = start_cursor.saturating_sub(offset);
                while rel_start < chunk.len() && !chunk.is_char_boundary(rel_start) {
                    rel_start += 1;
                }
                if rel_start < chunk.len() {
                    out.push_str(&chunk[rel_start..]);
                }
            }
            offset = chunk_end;
        }
        self.read_cursor = end_cursor;
        out
    }
}

/// Live background process state tracked in `ProcessRegistry`.
struct ManagedProcess {
    process_id: String,
    os_pid: Option<u32>,
    command: String,
    cwd: PathBuf,
    backend: TerminalBackendKind,
    started_at: DateTime<Utc>,
    last_output_at_ms: Arc<AtomicI64>,
    buffer: Arc<Mutex<ProcessIoBuffer>>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    kill_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    event_tx: broadcast::Sender<ProcessEvent>,
}

#[derive(Default)]
struct ProcessIoBuffer {
    stdout: ChunkedOutputRing,
    stderr: ChunkedOutputRing,
    running: bool,
    exit_code: Option<i32>,
}

impl ProcessIoBuffer {
    fn push_out(&mut self, chunk: &str) {
        const CAP: usize = 512 * 1024;
        self.stdout.push(chunk, CAP);
    }

    fn push_err(&mut self, chunk: &str) {
        const CAP: usize = 256 * 1024;
        self.stderr.push(chunk, CAP);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSummary {
    pub process_id: String,
    pub pid: Option<u32>,
    pub command: String,
    pub cwd: String,
    pub backend: TerminalBackendKind,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessPollResult {
    pub process_id: String,
    pub pid: Option<u32>,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub stdout_delta: String,
    pub stderr_delta: String,
}

/// Default maximum number of exited background processes retained in `ProcessRegistry`.
const DEFAULT_MAX_EXITED_PROCESSES: usize = 64;

/// Live registry of persistent background child processes keyed by `process_id` / handle.
pub struct ProcessRegistry {
    next_id: AtomicU64,
    processes: Arc<Mutex<HashMap<String, Arc<ManagedProcess>>>>,
    max_exited: usize,
}

impl Default for ProcessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessRegistry {
    pub fn new() -> Self {
        Self::with_max_exited(DEFAULT_MAX_EXITED_PROCESSES)
    }

    pub fn with_max_exited(max_exited: usize) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            processes: Arc::new(Mutex::new(HashMap::new())),
            max_exited,
        }
    }

    fn prune_exited_map(map: &mut HashMap<String, Arc<ManagedProcess>>, max_exited: usize) {
        let mut exited: Vec<(DateTime<Utc>, String)> = map
            .iter()
            .filter_map(|(id, proc_entry)| {
                let is_running = proc_entry.buffer.lock().map(|b| b.running).unwrap_or(false);
                if !is_running {
                    Some((proc_entry.started_at, id.clone()))
                } else {
                    None
                }
            })
            .collect();
        if exited.len() <= max_exited {
            return;
        }
        exited.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let to_remove = exited.len() - max_exited;
        for (_, id) in exited.into_iter().take(to_remove) {
            map.remove(&id);
        }
    }

    pub async fn spawn_background(
        &self,
        backend_cfg: &TerminalBackendConfig,
        cmd: &str,
        cwd: &Path,
        env_scrub: bool,
    ) -> Result<ProcessSummary, String> {
        let backend = ConfiguredTerminalBackend::new(backend_cfg.clone());
        let spec = backend.build_command_spec(cmd, cwd)?;
        let mut command = build_tokio_command(&spec, env_scrub, backend_cfg.local_desktop_mode);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            command.process_group(0);
        }

        let mut child: Child = command.spawn().map_err(|e| {
            format!(
                "Failed to spawn background process via {}: {e}",
                spec.backend.as_str()
            )
        })?;
        let os_pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let id_num = self.next_id.fetch_add(1, Ordering::SeqCst);
        let process_id = format!("proc_{id_num}");
        let started_at = Utc::now();
        let last_output_at_ms = Arc::new(AtomicI64::new(started_at.timestamp_millis()));
        let buffer = Arc::new(Mutex::new(ProcessIoBuffer {
            running: true,
            ..Default::default()
        }));
        let (event_tx, _) = broadcast::channel::<ProcessEvent>(256);
        let (kill_tx, kill_rx) = oneshot::channel::<()>();

        let out_join = stdout.map(|mut out_reader| {
            let buf_ref = Arc::clone(&buffer);
            let ev_tx = event_tx.clone();
            let pid_str = process_id.clone();
            let ts_ref = Arc::clone(&last_output_at_ms);
            tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                let mut utf8_pending = Vec::new();
                while let Ok(n) = out_reader.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    let text = decode_utf8_stream_chunk(&mut utf8_pending, &tmp[..n], false);
                    if text.is_empty() {
                        continue;
                    }
                    ts_ref.store(Utc::now().timestamp_millis(), Ordering::Relaxed);
                    if let Ok(mut b) = buf_ref.lock() {
                        b.push_out(&text);
                    }
                    let _ = ev_tx.send(ProcessEvent::StdoutChunk {
                        process_id: pid_str.clone(),
                        chunk: text,
                    });
                }
                if !utf8_pending.is_empty() {
                    let tail = decode_utf8_stream_chunk(&mut utf8_pending, &[], true);
                    if !tail.is_empty() {
                        if let Ok(mut b) = buf_ref.lock() {
                            b.push_out(&tail);
                        }
                        let _ = ev_tx.send(ProcessEvent::StdoutChunk {
                            process_id: pid_str,
                            chunk: tail,
                        });
                    }
                }
            })
        });

        let err_join = stderr.map(|mut err_reader| {
            let buf_ref = Arc::clone(&buffer);
            let ev_tx = event_tx.clone();
            let pid_str = process_id.clone();
            let ts_ref = Arc::clone(&last_output_at_ms);
            tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                let mut utf8_pending = Vec::new();
                while let Ok(n) = err_reader.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    let text = decode_utf8_stream_chunk(&mut utf8_pending, &tmp[..n], false);
                    if text.is_empty() {
                        continue;
                    }
                    ts_ref.store(Utc::now().timestamp_millis(), Ordering::Relaxed);
                    if let Ok(mut b) = buf_ref.lock() {
                        b.push_err(&text);
                    }
                    let _ = ev_tx.send(ProcessEvent::StderrChunk {
                        process_id: pid_str.clone(),
                        chunk: text,
                    });
                }
                if !utf8_pending.is_empty() {
                    let tail = decode_utf8_stream_chunk(&mut utf8_pending, &[], true);
                    if !tail.is_empty() {
                        if let Ok(mut b) = buf_ref.lock() {
                            b.push_err(&tail);
                        }
                        let _ = ev_tx.send(ProcessEvent::StderrChunk {
                            process_id: pid_str,
                            chunk: tail,
                        });
                    }
                }
            })
        });

        // Eager child reaper: immediately detects process exit with zero polling, waits briefly
        // for stdout/stderr readers to flush final bytes, updates buffer, and pushes `Exited`.
        {
            let buf_ref = Arc::clone(&buffer);
            let ev_tx = event_tx.clone();
            let pid_str = process_id.clone();
            let processes_weak = Arc::downgrade(&self.processes);
            let max_exited = self.max_exited;
            tokio::spawn(async move {
                let exit_code = tokio::select! {
                    status_res = child.wait() => {
                        status_res.ok().and_then(|s| s.code())
                    }
                    _ = kill_rx => {
                        kill_process_group_unix(os_pid);
                        let _ = child.kill().await;
                        child.wait().await.ok().and_then(|s| s.code()).or(Some(-9))
                    }
                };
                let _ = tokio::time::timeout(Duration::from_millis(200), async {
                    if let Some(h) = out_join {
                        let _ = h.await;
                    }
                    if let Some(h) = err_join {
                        let _ = h.await;
                    }
                })
                .await;
                let (stdout_tail, stderr_tail) = if let Ok(mut b) = buf_ref.lock() {
                    b.running = false;
                    b.exit_code = exit_code;
                    (b.stdout.tail_chars(3500), b.stderr.tail_chars(2000))
                } else {
                    (String::new(), String::new())
                };
                if let Some(map_arc) = processes_weak.upgrade() {
                    if let Ok(mut map) = map_arc.lock() {
                        Self::prune_exited_map(&mut map, max_exited);
                    }
                }
                let _ = ev_tx.send(ProcessEvent::Exited {
                    process_id: pid_str,
                    exit_code,
                    stdout_tail,
                    stderr_tail,
                });
            });
        }

        let proc_arc = Arc::new(ManagedProcess {
            process_id: process_id.clone(),
            os_pid,
            command: cmd.to_string(),
            cwd: cwd.to_path_buf(),
            backend: spec.backend,
            started_at,
            last_output_at_ms,
            buffer,
            stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
            kill_tx: Arc::new(Mutex::new(Some(kill_tx))),
            event_tx,
        });

        let summary = Self::summarize_entry(&proc_arc).await;
        if let Ok(mut map) = self.processes.lock() {
            Self::prune_exited_map(&mut map, self.max_exited);
            map.insert(process_id, proc_arc);
        }
        Ok(summary)
    }

    async fn summarize_entry(proc_entry: &ManagedProcess) -> ProcessSummary {
        let (running, exit_code, stdout_bytes, stderr_bytes) = proc_entry
            .buffer
            .lock()
            .map(|b| (b.running, b.exit_code, b.stdout.len(), b.stderr.len()))
            .unwrap_or((false, None, 0, 0));
        ProcessSummary {
            process_id: proc_entry.process_id.clone(),
            pid: proc_entry.os_pid,
            command: proc_entry.command.clone(),
            cwd: proc_entry.cwd.display().to_string(),
            backend: proc_entry.backend,
            running,
            exit_code,
            started_at: proc_entry.started_at,
            stdout_bytes,
            stderr_bytes,
        }
    }

    fn get(&self, process_id: &str) -> Result<Arc<ManagedProcess>, String> {
        self.processes
            .lock()
            .map_err(|_| "ProcessRegistry lock poisoned".to_string())?
            .get(process_id)
            .cloned()
            .ok_or_else(|| format!("Process '{process_id}' not found"))
    }

    /// Subscribes to real-time stdout/stderr chunks and eager process exit notifications.
    pub fn subscribe(&self, process_id: &str) -> Result<broadcast::Receiver<ProcessEvent>, String> {
        let entry = self.get(process_id)?;
        Ok(entry.event_tx.subscribe())
    }

    /// Captures a non-destructive full snapshot of a background process without moving `poll()` cursors.
    pub fn snapshot_full(&self, process_id: &str) -> Result<ProcessFullSnapshot, String> {
        let entry = self.get(process_id)?;
        let buf = entry
            .buffer
            .lock()
            .map_err(|_| "Process buffer lock poisoned".to_string())?;
        Ok(ProcessFullSnapshot {
            process_id: entry.process_id.clone(),
            pid: entry.os_pid,
            command: entry.command.clone(),
            cwd: entry.cwd.display().to_string(),
            backend: entry.backend,
            running: buf.running,
            exit_code: buf.exit_code,
            started_at: entry.started_at,
            last_output_at_ms: entry.last_output_at_ms.load(Ordering::Relaxed),
            stdout: buf.stdout.to_full_string(),
            stderr: buf.stderr.to_full_string(),
        })
    }

    pub async fn list(&self) -> Vec<ProcessSummary> {
        let entries: Vec<Arc<ManagedProcess>> = self
            .processes
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        let mut summaries = Vec::with_capacity(entries.len());
        for entry in entries {
            summaries.push(Self::summarize_entry(&entry).await);
        }
        summaries.sort_by(|a, b| a.process_id.cmp(&b.process_id));
        summaries
    }

    pub async fn poll(&self, process_id: &str, wait_ms: u64) -> Result<ProcessPollResult, String> {
        let entry = self.get(process_id)?;
        if wait_ms > 0 {
            let mut rx = entry.event_tx.subscribe();
            let still_running = entry.buffer.lock().map(|b| b.running).unwrap_or(false);
            if still_running {
                let deadline = tokio::time::Instant::now()
                    + Duration::from_millis(wait_ms.min(5000));
                loop {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match tokio::time::timeout(deadline - now, rx.recv()).await {
                        Ok(Ok(ProcessEvent::Exited { .. })) => break,
                        Ok(Ok(_)) => {
                            // Continue waiting briefly or return once exit/timeout reached.
                        }
                        Ok(Err(broadcast::error::RecvError::Closed)) => break,
                        Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                        Err(_) => break,
                    }
                }
            }
        }

        let mut buf = entry
            .buffer
            .lock()
            .map_err(|_| "Process buffer lock poisoned".to_string())?;
        let stdout_delta = buf.stdout.take_delta();
        let stderr_delta = buf.stderr.take_delta();

        Ok(ProcessPollResult {
            process_id: entry.process_id.clone(),
            pid: entry.os_pid,
            running: buf.running,
            exit_code: buf.exit_code,
            stdout_delta,
            stderr_delta,
        })
    }

    pub async fn write(&self, process_id: &str, input: &str, eof: bool) -> Result<usize, String> {
        let entry = self.get(process_id)?;
        let mut stdin_guard = entry.stdin.lock().await;
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err(format!("Stdin for process '{process_id}' is already closed"));
        };
        stdin
            .write_all(input.as_bytes())
            .await
            .map_err(|e| format!("Failed writing to stdin of '{process_id}': {e}"))?;
        let _ = stdin.flush().await;
        if eof {
            *stdin_guard = None;
        }
        Ok(input.len())
    }

    pub async fn kill(&self, process_id: &str) -> Result<ProcessSummary, String> {
        let entry = self.get(process_id)?;
        {
            let mut stdin_guard = entry.stdin.lock().await;
            *stdin_guard = None;
        }
        let mut rx = entry.event_tx.subscribe();
        let sent_kill = entry
            .kill_tx
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .is_some_and(|tx| tx.send(()).is_ok());
        if sent_kill {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while entry.buffer.lock().map(|b| b.running).unwrap_or(false)
                && tokio::time::Instant::now() < deadline
            {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(rem, rx.recv()).await {
                    Ok(Ok(ProcessEvent::Exited { .. }))
                    | Ok(Err(broadcast::error::RecvError::Closed))
                    | Err(_) => break,
                    _ => {}
                }
            }
        }
        Ok(Self::summarize_entry(&entry).await)
    }
}

pub async fn execute_terminal_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match name {
        "terminal" => tool_terminal(args, ctx).await,
        "process_list" => tool_process_list(ctx).await,
        "process_poll" => tool_process_poll(args, ctx).await,
        "process_write" => tool_process_write(args, ctx).await,
        "process_kill" => tool_process_kill(args, ctx).await,
        "execute_code" => tool_execute_code(args, ctx).await,
        _ => HermesToolResult::err(name, format!("Unknown terminal tool '{name}'")),
    }
}

async fn check_danger_gate(
    tool_name: &str,
    command_text: &str,
    ctx: &HermesToolContext,
) -> Result<Option<HermesToolResult>, String> {
    let detailed = evaluate_command_risk_detailed(command_text);
    let check_res = {
        let mut sec = ctx
            .security
            .write()
            .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
        match sec
            .approvals
            .check_execution(&ctx.session_id, tool_name, command_text, &detailed)
        {
            Ok(true) => Ok(None),
            Ok(false) => {
                let pending = sec.approvals.enqueue(
                    &ctx.session_id,
                    tool_name,
                    command_text,
                    &detailed,
                );
                if let Some(cb) = &ctx.approval_callback {
                    if let Some(action) = cb(&pending) {
                        let decided = sec.approvals.decide(&pending.id, action, "callback")?;
                        if !matches!(decided.status, super::security::ApprovalStatus::Denied) {
                            return Ok(None);
                        }
                        return Err(format!("Command denied by approval callback: {}", pending.reason));
                    }
                }
                Ok(Some(pending))
            }
            Err(denied) => Err(denied),
        }
    }?;

    if let Some(pending) = check_res {
        if let Some(bridge) = &ctx.state_bridge {
            let _ = bridge.record_approval(pending.clone()).await;
        }
        let buttons = vec![
            HermesInlineButton {
                label: "Approve Once".into(),
                callback_data: format!("/approve {}", pending.id),
            },
            HermesInlineButton {
                label: "Deny".into(),
                callback_data: format!("/deny {}", pending.id),
            },
            HermesInlineButton {
                label: "YOLO Session".into(),
                callback_data: "/yolo".into(),
            },
        ];
        return Ok(Some(
            HermesToolResult::err(
                tool_name,
                format!(
                    "Approval required ({}) [{}]: {}",
                    pending.risk_level, pending.id, pending.reason
                ),
            )
            .with_inline_buttons(buttons),
        ));
    }

    Ok(None)
}

async fn tool_terminal(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(cmd) = args.get("command").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("terminal", "Missing required 'command' parameter");
    };

    match check_danger_gate("terminal", cmd, ctx).await {
        Ok(Some(approval_prompt_res)) => return approval_prompt_res,
        Ok(None) => {}
        Err(denied_msg) => return HermesToolResult::err("terminal", denied_msg),
    }

    let cwd = if let Some(wd) = args.get("workdir").or_else(|| args.get("cwd")).and_then(|v| v.as_str()) {
        let Ok(sec) = ctx.security.read() else {
            return HermesToolResult::err("terminal", "SecurityEngine lock poisoned");
        };
        match sec.validate_path(Path::new(wd)) {
            Ok(p) => p,
            Err(e) => return HermesToolResult::err("terminal", e),
        }
    } else {
        ctx.workspace_root.clone()
    };

    let mut backend_cfg = ctx.terminal_backend.clone();
    if let Some(b_str) = args.get("backend").and_then(|v| v.as_str()) {
        match TerminalBackendKind::from_str(b_str) {
            Some(kind) => backend_cfg.kind = kind,
            None => {
                return HermesToolResult::err(
                    "terminal",
                    format!("Unsupported terminal backend '{b_str}'"),
                )
            }
        }
    }

    let background = args
        .get("background")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if background {
        let label = args
            .get("label")
            .or_else(|| args.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let auto_watch = args
            .get("auto_watch")
            .or_else(|| args.get("watch"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let resume_goal = args
            .get("resume_goal")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let watch_timeout_secs = args
            .get("watch_timeout_secs")
            .or_else(|| args.get("timeout_secs"))
            .and_then(|v| v.as_u64())
            .unwrap_or(900);
        let stall_timeout_secs = args
            .get("stall_timeout_secs")
            .and_then(|v| v.as_u64());

        return match ctx.processes.spawn_background(&backend_cfg, cmd, &cwd, true).await {
            Ok(summary) => {
                let mut watch_id_opt: Option<String> = None;
                let mut suspend_opt: Option<TurnSuspendSpec> = None;
                if let Some(ref rt) = ctx.watch_runtime {
                    if let Ok(task) = rt.register_background_process(
                        RegisterBackgroundProcessRequest {
                            chat_id: ctx.chat_id,
                            bot_id: ctx.bot_id,
                            bound_agent_id: ctx.bound_agent_id.clone(),
                            session_id: ctx.session_id.clone(),
                            process_id: summary.process_id.clone(),
                            command: summary.command.clone(),
                            cwd: summary.cwd.clone(),
                            title: label.clone(),
                            auto_wake: auto_watch,
                            resume_goal: resume_goal.clone(),
                            timeout_secs: watch_timeout_secs,
                            stall_timeout_secs,
                        },
                        Arc::clone(&ctx.processes),
                    ) {
                        watch_id_opt = Some(task.watch_id.clone());
                        if auto_watch {
                            let goal = task.resume_goal.clone();
                            let title = task.title.clone();
                            let targets_summary = task.target_summary.clone();
                            let timeout_secs = task.timeout_secs;
                            suspend_opt = Some(TurnSuspendSpec {
                                watch_id: task.watch_id.clone(),
                                label: title.clone(),
                                resume_goal: goal.clone(),
                                targets_summary: targets_summary.clone(),
                                timeout_secs,
                                user_message: format!(
                                    "已在后台启动任务并进入自动监听：**{}**\n- 命令：`{}`\n- 完成后自动唤醒继续：{}\n\n无需手动盯守或回复「继续」。",
                                    title, summary.command, goal
                                ),
                            });
                        }
                    }
                }

                let mut structured = serde_json::to_value(&summary).unwrap_or_default();
                if let (Some(wid), Some(obj)) = (watch_id_opt.as_ref(), structured.as_object_mut()) {
                    obj.insert("watch_id".into(), json!(wid));
                    obj.insert("auto_watch".into(), json!(auto_watch));
                }
                let output = if auto_watch && suspend_opt.is_some() {
                    format!(
                        "Started background process '{}' (pid={:?}, watch_id={}) via {} and entered Active Sleep — you will be woken automatically when it exits.",
                        summary.process_id,
                        summary.pid,
                        watch_id_opt.as_deref().unwrap_or(""),
                        summary.backend.as_str()
                    )
                } else {
                    format!(
                        "Started background process '{}' (pid={:?}) via {}. Tip: To wait for completion without polling loops, call `sleep_and_watch` targeting process_id='{}' with a `resume_goal`.",
                        summary.process_id,
                        summary.pid,
                        summary.backend.as_str(),
                        summary.process_id
                    )
                };
                let mut res = HermesToolResult::ok("terminal", output, Some(structured));
                if let Some(spec) = suspend_opt {
                    res = res.with_suspend_turn(spec);
                }
                res
            }
            Err(e) => HermesToolResult::err("terminal", e),
        };
    }

    let timeout_ms = args
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(30_000);
    // Default to 1 MiB raw capture (matching OpenBot `DEFAULT_MAX_BUFFER_BYTES`) so full output
    // reaches the lossless spill-to-disk pipeline instead of being destructively dropped at 64 KB.
    let max_output_bytes = args
        .get("max_output_bytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(1_048_576)
        .clamp(4_096, 4 * 1_048_576) as usize;

    let backend = ConfiguredTerminalBackend::new(backend_cfg);
    match backend.execute(cmd, &cwd, timeout_ms, max_output_bytes, true).await {
        Ok(out) => {
            let clean_stdout = scan_content_for_injection(&out.stdout).sanitized_text;
            let clean_stderr = scan_content_for_injection(&out.stderr).sanitized_text;
            let mut summary = format!(
                "[backend={} exit_code={} duration_ms={}]",
                out.backend.as_str(),
                out.exit_code,
                out.duration_ms
            );
            if out.timed_out {
                summary.push_str(" [TIMED OUT]");
            }
            if !clean_stdout.is_empty() {
                summary.push('\n');
                summary.push_str(&clean_stdout);
            }
            if !clean_stderr.is_empty() {
                summary.push_str("\n[stderr]\n");
                summary.push_str(&clean_stderr);
            }

            let structured = json!({
                "backend": out.backend.as_str(),
                "exit_code": out.exit_code,
                "stdout": clean_stdout,
                "stderr": clean_stderr,
                "truncated": out.truncated,
                "timed_out": out.timed_out,
                "duration_ms": out.duration_ms,
            });
            let mut res = HermesToolResult::ok("terminal", summary, Some(structured));
            if out.exit_code != 0 {
                res.success = false;
                res.error = Some(format!("Command exited with code {}", out.exit_code));
            }
            res
        }
        Err(e) => HermesToolResult::err("terminal", e),
    }
}

async fn tool_process_list(ctx: &HermesToolContext) -> HermesToolResult {
    let list = ctx.processes.list().await;
    let text = if list.is_empty() {
        "No background processes tracked.".into()
    } else {
        serde_json::to_string_pretty(&list).unwrap_or_default()
    };
    HermesToolResult::ok("process_list", text, Some(json!({ "processes": list })))
}

async fn tool_process_poll(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(pid) = args.get("process_id").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("process_poll", "Missing required 'process_id'");
    };
    let wait_ms = args.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(0);
    match ctx.processes.poll(pid, wait_ms).await {
        Ok(poll) => {
            let text = format!(
                "process={} running={} exit_code={:?}\nstdout:\n{}\nstderr:\n{}",
                poll.process_id, poll.running, poll.exit_code, poll.stdout_delta, poll.stderr_delta
            );
            HermesToolResult::ok(
                "process_poll",
                text,
                Some(serde_json::to_value(&poll).unwrap_or_default()),
            )
        }
        Err(e) => HermesToolResult::err("process_poll", e),
    }
}

async fn tool_process_write(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(pid) = args.get("process_id").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("process_write", "Missing required 'process_id'");
    };
    let Some(input) = args.get("input").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("process_write", "Missing required 'input'");
    };
    let eof = args.get("eof").and_then(|v| v.as_bool()).unwrap_or(false);

    match ctx.processes.write(pid, input, eof).await {
        Ok(written) => HermesToolResult::ok(
            "process_write",
            format!("Wrote {written} bytes to process '{pid}'"),
            Some(json!({ "process_id": pid, "bytes_written": written, "eof": eof })),
        ),
        Err(e) => HermesToolResult::err("process_write", e),
    }
}

async fn tool_process_kill(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(pid) = args.get("process_id").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("process_kill", "Missing required 'process_id'");
    };
    match ctx.processes.kill(pid).await {
        Ok(summary) => HermesToolResult::ok(
            "process_kill",
            format!("Killed process '{}' (exit_code={:?})", summary.process_id, summary.exit_code),
            Some(serde_json::to_value(&summary).unwrap_or_default()),
        ),
        Err(e) => HermesToolResult::err("process_kill", e),
    }
}

/// Sandboxed `execute_code` tool:
/// - Evaluates restricted safe expressions directly in pure Rust (`expr` / `math` / `rust_expr` / `json`).
/// - Runs bounded subprocess interpreters (`python3` / `node` / `sh`) with scrubbed env and RPC tool bridge.
async fn tool_execute_code(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let language = args
        .get("language")
        .and_then(|v| v.as_str())
        .unwrap_or("expr")
        .trim()
        .to_ascii_lowercase();
    let Some(code) = args.get("code").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("execute_code", "Missing required 'code' parameter");
    };
    let input_val = args.get("input").cloned().unwrap_or(Value::Null);

    match language.as_str() {
        "expr" | "math" | "rust_expr" => match eval_safe_expression(code, &input_val) {
            Ok(val) => HermesToolResult::ok(
                "execute_code",
                format!("{val}"),
                Some(json!({ "language": language, "sandbox": "pure_rust", "result": val })),
            ),
            Err(e) => HermesToolResult::err("execute_code", e),
        },
        "json" => match serde_json::from_str::<Value>(code) {
            Ok(v) => HermesToolResult::ok(
                "execute_code",
                serde_json::to_string_pretty(&v).unwrap_or_default(),
                Some(json!({ "language": "json", "sandbox": "pure_rust", "result": v })),
            ),
            Err(e) => HermesToolResult::err("execute_code", format!("Invalid JSON: {e}")),
        },
        "python" | "python3" | "node" | "javascript" | "js" | "sh" | "bash" => {
            run_subprocess_sandbox(&language, code, &args, &input_val, ctx).await
        }
        _ => HermesToolResult::err(
            "execute_code",
            format!("Unsupported execute_code language '{language}'"),
        ),
    }
}

async fn run_subprocess_sandbox(
    language: &str,
    code: &str,
    args: &Value,
    input_val: &Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match check_danger_gate("execute_code", code, ctx).await {
        Ok(Some(approval_res)) => return approval_res,
        Ok(None) => {}
        Err(denied) => return HermesToolResult::err("execute_code", denied),
    }

    let timeout_ms = args
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(10_000)
        .min(60_000);
    let allowed_tools: Vec<String> = args
        .get("allowed_tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();

    let (program, prog_args): (PathBuf, Vec<&str>) = match language {
        "python" | "python3" => (
            gpui_telegram_core::shell_env::resolve_executable("python3")
                .unwrap_or_else(|| PathBuf::from("python3")),
            vec!["-I", "-c", code],
        ),
        "node" | "javascript" | "js" => (
            gpui_telegram_core::shell_env::resolve_executable("node")
                .unwrap_or_else(|| PathBuf::from("node")),
            vec!["-e", code],
        ),
        "sh" | "bash" => {
            let shell = gpui_telegram_core::shell_env::resolve_local_exec_shell();
            let flag = if cfg!(windows) { "/c" } else { "-c" };
            (PathBuf::from(shell.program), vec![flag, code])
        }
        _ => return HermesToolResult::err("execute_code", "Unsupported interpreter"),
    };

    let sandbox_dir = std::env::temp_dir().join(format!(
        "hermes_sandbox_{}",
        uuid::Uuid::new_v4().simple()
    ));
    let _ = std::fs::create_dir_all(&sandbox_dir);
    struct SandboxDirGuard(PathBuf);
    impl Drop for SandboxDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _guard = SandboxDirGuard(sandbox_dir.clone());

    let resolved_path =
        gpui_telegram_core::shell_env::resolved_launch_path_string(Some(&program), &[]);
    let effective_path = if resolved_path.trim().is_empty() {
        "/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin".to_string()
    } else {
        resolved_path
    };

    let sandbox_str = sandbox_dir.to_string_lossy().into_owned();
    let mut cmd = Command::new(&program);
    cmd.args(&prog_args)
        .current_dir(&sandbox_dir)
        .env_clear()
        .env("PATH", effective_path)
        .env("HOME", &sandbox_str)
        .env("USERPROFILE", &sandbox_str)
        .env("XDG_CONFIG_HOME", sandbox_dir.join(".config").to_string_lossy().as_ref())
        .env("XDG_CACHE_HOME", sandbox_dir.join(".cache").to_string_lossy().as_ref())
        .env("TMPDIR", &sandbox_str)
        .env("LANG", "C.UTF-8")
        .env("HERMES_INPUT_JSON", input_val.to_string())
        .env("HERMES_ALLOWED_TOOLS", allowed_tools.join(","))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return HermesToolResult::err(
                "execute_code",
                format!("Failed to launch sandboxed '{}': {e}", program.display()),
            )
        }
    };
    let child_pid = child.id();

    let mut child_stdin = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        if let Some(r) = stderr_pipe {
            read_bounded_stream(r, 32_768).await.0
        } else {
            Vec::new()
        }
    });

    let mut stdout_collected = String::new();
    let mut rpc_calls = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);

    if let Some(out_pipe) = stdout_pipe {
        let mut reader = BufReader::new(out_pipe);
        loop {
            let next_line =
                tokio::time::timeout_at(deadline, read_bounded_line(&mut reader, 256 * 1024)).await;
            match next_line {
                Ok(Ok(Some(line))) => {
                    if let Some(rpc_json_str) = line.strip_prefix("__HERMES_RPC__:") {
                        rpc_calls += 1;
                        let reply = handle_rpc_bridge_call(rpc_json_str, &allowed_tools, ctx).await;
                        if let Some(stdin) = child_stdin.as_mut() {
                            let _ = stdin.write_all(format!("{reply}\n").as_bytes()).await;
                            let _ = stdin.flush().await;
                        }
                    } else if stdout_collected.len() < 65_536 {
                        stdout_collected.push_str(&line);
                        stdout_collected.push('\n');
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(_)) => break,
                Err(_) => {
                    kill_process_group_unix(child_pid);
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stderr_task.abort();
                    return HermesToolResult::err(
                        "execute_code",
                        format!("Sandboxed {language} execution timed out after {timeout_ms}ms"),
                    );
                }
            }
        }
    }

    drop(child_stdin);
    let status = match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(Ok(s)) => s,
        _ => {
            kill_process_group_unix(child_pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_task.abort();
            return HermesToolResult::err("execute_code", "Sandboxed process timed out on exit");
        }
    };
    let err_bytes = tokio::time::timeout(Duration::from_millis(500), stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let (stderr_str, _) = truncate_lossy(&err_bytes, 32_768);
    let exit_code = status.code().unwrap_or(-1);

    let mut res = HermesToolResult::ok(
        "execute_code",
        if stderr_str.is_empty() {
            stdout_collected.trim_end().to_string()
        } else {
            format!("{}\n[stderr]\n{}", stdout_collected.trim_end(), stderr_str.trim_end())
        },
        Some(json!({
            "language": language,
            "sandbox": "subprocess_env_cleared",
            "exit_code": exit_code,
            "stdout": stdout_collected,
            "stderr": stderr_str,
            "rpc_calls": rpc_calls,
        })),
    );
    if exit_code != 0 {
        res.success = false;
        res.error = Some(format!("Sandboxed {language} exited with code {exit_code}"));
    }
    res
}

async fn handle_rpc_bridge_call(
    raw_json: &str,
    allowed_tools: &[String],
    ctx: &HermesToolContext,
) -> String {
    let Ok(req) = serde_json::from_str::<Value>(raw_json) else {
        return json!({ "ok": false, "error": "Invalid RPC JSON" }).to_string();
    };
    let tool = req.get("tool").and_then(|v| v.as_str()).unwrap_or("");
    let args = req.get("args").cloned().unwrap_or(json!({}));
    if tool == "execute_code" || !allowed_tools.iter().any(|t| t == tool) {
        return json!({
            "ok": false,
            "error": format!("Tool '{tool}' is not in execute_code allowed_tools whitelist")
        })
        .to_string();
    }
    let result = Box::pin(HermesToolExecutor::execute(tool, args, ctx)).await;
    json!({
        "ok": result.success,
        "output": result.output,
        "structured": result.structured,
        "error": result.error,
    })
    .to_string()
}

/// Pure-Rust restricted safe expression evaluator (numbers, strings, booleans, arithmetic, math functions).
pub fn eval_safe_expression(expr: &str, input: &Value) -> Result<Value, String> {
    let tokens = tokenize_expr(expr)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        input,
    };
    let val = parser.parse_or()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!("Unexpected trailing token {:?}", parser.tokens[parser.pos]));
    }
    Ok(val)
}

#[derive(Debug, Clone, PartialEq)]
enum ExprTok {
    Num(f64),
    Str(String),
    Bool(bool),
    Ident(String),
    LParen,
    RParen,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Bang,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
}

fn tokenize_expr(s: &str) -> Result<Vec<ExprTok>, String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                out.push(ExprTok::LParen);
                i += 1;
            }
            ')' => {
                out.push(ExprTok::RParen);
                i += 1;
            }
            ',' => {
                out.push(ExprTok::Comma);
                i += 1;
            }
            '+' => {
                out.push(ExprTok::Plus);
                i += 1;
            }
            '-' => {
                out.push(ExprTok::Minus);
                i += 1;
            }
            '*' => {
                out.push(ExprTok::Star);
                i += 1;
            }
            '/' => {
                out.push(ExprTok::Slash);
                i += 1;
            }
            '%' => {
                out.push(ExprTok::Percent);
                i += 1;
            }
            '^' => {
                out.push(ExprTok::Caret);
                i += 1;
            }
            '=' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(ExprTok::EqEq);
                i += 2;
            }
            '!' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(ExprTok::NotEq);
                i += 2;
            }
            '!' => {
                out.push(ExprTok::Bang);
                i += 1;
            }
            '<' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(ExprTok::Le);
                i += 2;
            }
            '<' => {
                out.push(ExprTok::Lt);
                i += 1;
            }
            '>' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                out.push(ExprTok::Ge);
                i += 2;
            }
            '>' => {
                out.push(ExprTok::Gt);
                i += 1;
            }
            '&' if i + 1 < chars.len() && chars[i + 1] == '&' => {
                out.push(ExprTok::AndAnd);
                i += 2;
            }
            '|' if i + 1 < chars.len() && chars[i + 1] == '|' => {
                out.push(ExprTok::OrOr);
                i += 2;
            }
            '"' | '\'' => {
                let quote = c;
                i += 1;
                let mut lit = String::new();
                while i < chars.len() && chars[i] != quote {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    lit.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    return Err("Unterminated string literal".into());
                }
                i += 1;
                out.push(ExprTok::Str(lit));
            }
            d if d.is_ascii_digit() => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let num_str: String = chars[start..i].iter().collect();
                let n: f64 = num_str
                    .parse()
                    .map_err(|_| format!("Invalid number '{num_str}'"))?;
                out.push(ExprTok::Num(n));
            }
            a if a.is_ascii_alphabetic() || a == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                match word.as_str() {
                    "true" => out.push(ExprTok::Bool(true)),
                    "false" => out.push(ExprTok::Bool(false)),
                    _ => out.push(ExprTok::Ident(word)),
                }
            }
            other => return Err(format!("Unsupported character '{other}' in expression")),
        }
    }
    Ok(out)
}

struct ExprParser<'a> {
    tokens: &'a [ExprTok],
    pos: usize,
    input: &'a Value,
}

impl<'a> ExprParser<'a> {
    fn peek(&self) -> Option<&ExprTok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<ExprTok> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_or(&mut self) -> Result<Value, String> {
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(ExprTok::OrOr)) {
            self.next();
            let rhs = self.parse_and()?;
            lhs = Value::Bool(as_bool(&lhs) || as_bool(&rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Value, String> {
        let mut lhs = self.parse_cmp()?;
        while matches!(self.peek(), Some(ExprTok::AndAnd)) {
            self.next();
            let rhs = self.parse_cmp()?;
            lhs = Value::Bool(as_bool(&lhs) && as_bool(&rhs));
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Value, String> {
        let lhs = self.parse_add()?;
        match self.peek() {
            Some(ExprTok::EqEq) => {
                self.next();
                let rhs = self.parse_add()?;
                Ok(Value::Bool(values_eq(&lhs, &rhs)))
            }
            Some(ExprTok::NotEq) => {
                self.next();
                let rhs = self.parse_add()?;
                Ok(Value::Bool(!values_eq(&lhs, &rhs)))
            }
            Some(ExprTok::Lt) => {
                self.next();
                Ok(Value::Bool(as_f64(&lhs)? < as_f64(&self.parse_add()?)?))
            }
            Some(ExprTok::Le) => {
                self.next();
                Ok(Value::Bool(as_f64(&lhs)? <= as_f64(&self.parse_add()?)?))
            }
            Some(ExprTok::Gt) => {
                self.next();
                Ok(Value::Bool(as_f64(&lhs)? > as_f64(&self.parse_add()?)?))
            }
            Some(ExprTok::Ge) => {
                self.next();
                Ok(Value::Bool(as_f64(&lhs)? >= as_f64(&self.parse_add()?)?))
            }
            _ => Ok(lhs),
        }
    }

    fn parse_add(&mut self) -> Result<Value, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            match self.peek() {
                Some(ExprTok::Plus) => {
                    self.next();
                    let rhs = self.parse_mul()?;
                    lhs = match (&lhs, &rhs) {
                        (Value::String(a), Value::String(b)) => Value::String(format!("{a}{b}")),
                        _ => num_to_val(as_f64(&lhs)? + as_f64(&rhs)?)?,
                    };
                }
                Some(ExprTok::Minus) => {
                    self.next();
                    let rhs = self.parse_mul()?;
                    lhs = num_to_val(as_f64(&lhs)? - as_f64(&rhs)?)?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Value, String> {
        let mut lhs = self.parse_pow()?;
        loop {
            match self.peek() {
                Some(ExprTok::Star) => {
                    self.next();
                    let rhs = self.parse_pow()?;
                    lhs = num_to_val(as_f64(&lhs)? * as_f64(&rhs)?)?;
                }
                Some(ExprTok::Slash) => {
                    self.next();
                    let rhs = as_f64(&self.parse_pow()?)?;
                    if rhs == 0.0 {
                        return Err("Division by zero".into());
                    }
                    lhs = num_to_val(as_f64(&lhs)? / rhs)?;
                }
                Some(ExprTok::Percent) => {
                    self.next();
                    let rhs = as_f64(&self.parse_pow()?)?;
                    if rhs == 0.0 {
                        return Err("Modulo by zero".into());
                    }
                    lhs = num_to_val(as_f64(&lhs)? % rhs)?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_pow(&mut self) -> Result<Value, String> {
        let lhs = self.parse_unary()?;
        if matches!(self.peek(), Some(ExprTok::Caret)) {
            self.next();
            let rhs = self.parse_pow()?;
            return num_to_val(as_f64(&lhs)?.powf(as_f64(&rhs)?));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Value, String> {
        match self.peek() {
            Some(ExprTok::Minus) => {
                self.next();
                num_to_val(-as_f64(&self.parse_unary()?)?)
            }
            Some(ExprTok::Bang) => {
                self.next();
                Ok(Value::Bool(!as_bool(&self.parse_unary()?)))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Value, String> {
        match self.next() {
            Some(ExprTok::Num(n)) => num_to_val(n),
            Some(ExprTok::Str(s)) => Ok(Value::String(s)),
            Some(ExprTok::Bool(b)) => Ok(Value::Bool(b)),
            Some(ExprTok::LParen) => {
                let v = self.parse_or()?;
                if !matches!(self.next(), Some(ExprTok::RParen)) {
                    return Err("Missing closing ')'".into());
                }
                Ok(v)
            }
            Some(ExprTok::Ident(name)) => {
                if matches!(self.peek(), Some(ExprTok::LParen)) {
                    self.next();
                    let mut fn_args = Vec::new();
                    if !matches!(self.peek(), Some(ExprTok::RParen)) {
                        loop {
                            fn_args.push(self.parse_or()?);
                            if matches!(self.peek(), Some(ExprTok::Comma)) {
                                self.next();
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.next(), Some(ExprTok::RParen)) {
                        return Err(format!("Missing ')' after call to '{name}'"));
                    }
                    eval_builtin_fn(&name, &fn_args)
                } else if name == "pi" || name == "PI" {
                    num_to_val(std::f64::consts::PI)
                } else if name == "e" || name == "E" {
                    num_to_val(std::f64::consts::E)
                } else if name == "input" {
                    Ok(self.input.clone())
                } else if let Some(field) = name.strip_prefix("input.") {
                    let mut cur = self.input;
                    for seg in field.split('.') {
                        cur = cur.get(seg).unwrap_or(&Value::Null);
                    }
                    Ok(cur.clone())
                } else if let Some(v) = self.input.get(&name) {
                    Ok(v.clone())
                } else {
                    Err(format!("Unknown identifier '{name}'"))
                }
            }
            other => Err(format!("Unexpected token in expression: {other:?}")),
        }
    }
}

fn eval_builtin_fn(name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "sqrt" => num_to_val(as_f64(args.first().ok_or("sqrt needs 1 arg")?)?.sqrt()),
        "abs" => num_to_val(as_f64(args.first().ok_or("abs needs 1 arg")?)?.abs()),
        "floor" => num_to_val(as_f64(args.first().ok_or("floor needs 1 arg")?)?.floor()),
        "ceil" => num_to_val(as_f64(args.first().ok_or("ceil needs 1 arg")?)?.ceil()),
        "round" => num_to_val(as_f64(args.first().ok_or("round needs 1 arg")?)?.round()),
        "sin" => num_to_val(as_f64(args.first().ok_or("sin needs 1 arg")?)?.sin()),
        "cos" => num_to_val(as_f64(args.first().ok_or("cos needs 1 arg")?)?.cos()),
        "pow" => {
            if args.len() != 2 {
                return Err("pow requires 2 arguments".into());
            }
            num_to_val(as_f64(&args[0])?.powf(as_f64(&args[1])?))
        }
        "min" => {
            let mut m = f64::INFINITY;
            for a in args {
                m = m.min(as_f64(a)?);
            }
            num_to_val(m)
        }
        "max" => {
            let mut m = f64::NEG_INFINITY;
            for a in args {
                m = m.max(as_f64(a)?);
            }
            num_to_val(m)
        }
        "len" => match args.first() {
            Some(Value::String(s)) => Ok(json!(s.chars().count())),
            Some(Value::Array(a)) => Ok(json!(a.len())),
            Some(Value::Object(o)) => Ok(json!(o.len())),
            _ => Err("len expects string, array, or object".into()),
        },
        _ => Err(format!("Unknown sandbox function '{name}'")),
    }
}

fn as_f64(v: &Value) -> Result<f64, String> {
    v.as_f64()
        .ok_or_else(|| format!("Expected number, got {v}"))
}

fn as_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn values_eq(a: &Value, b: &Value) -> bool {
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
        (fa - fb).abs() < 1e-12
    } else {
        a == b
    }
}

fn num_to_val(n: f64) -> Result<Value, String> {
    if !n.is_finite() {
        return Err("Numeric result is non-finite".into());
    }
    if (n - n.trunc()).abs() < 1e-12 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        Ok(json!(n as i64))
    } else {
        Ok(json!(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::security::ApprovalMode;

    #[test]
    fn test_all_6_terminal_backend_command_builders() {
        let cwd = Path::new("/tmp/ws");
        for kind in TerminalBackendKind::ALL {
            let mut cfg = TerminalBackendConfig::default();
            cfg.kind = kind;
            cfg.docker_container = Some("hermes-box".into());
            cfg.ssh_host = Some("example.internal".into());
            cfg.singularity_image = Some("/opt/img.sif".into());
            cfg.modal_sandbox_id = Some("sb_123".into());
            cfg.daytona_workspace = Some("ws_abc".into());

            let backend = ConfiguredTerminalBackend::new(cfg);
            let spec = backend.build_command_spec("echo ok", cwd).unwrap();
            assert_eq!(spec.backend, kind);
            assert!(!spec.program.is_empty());
        }

        // Unconfigured docker returns clean diagnostic error rather than panicking
        let mut unconf = TerminalBackendConfig::default();
        unconf.kind = TerminalBackendKind::Docker;
        unconf.docker_container = None;
        unconf.docker_image = None;
        assert!(ConfiguredTerminalBackend::new(unconf)
            .build_command_spec("echo ok", cwd)
            .is_err());
    }

    #[tokio::test]
    async fn test_terminal_danger_gate_and_background_process_registry() {
        let tmp = std::env::temp_dir().join(format!("hermes_term_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let ctx = HermesToolContext::new(&tmp).with_approval_mode(ApprovalMode::Prompt);

        // Dangerous command blocked pending approval
        let danger = HermesToolExecutor::execute(
            "terminal",
            json!({ "command": "rm -rf /tmp/never_run" }),
            &ctx,
        )
        .await;
        assert!(!danger.success);
        assert!(!danger.inline_buttons.is_empty());

        // Safe foreground command runs
        let fg = HermesToolExecutor::execute(
            "terminal",
            json!({ "command": "echo hermes_live_ok" }),
            &ctx,
        )
        .await;
        assert!(fg.success, "{}", fg.output);
        assert!(fg.output.contains("hermes_live_ok"));

        // Live background process poll + write + kill
        let bg = HermesToolExecutor::execute(
            "terminal",
            json!({ "command": "cat", "background": true }),
            &ctx,
        )
        .await;
        assert!(bg.success, "{}", bg.output);
        let pid = bg.structured.unwrap()["process_id"].as_str().unwrap().to_string();

        let wr = HermesToolExecutor::execute(
            "process_write",
            json!({ "process_id": pid, "input": "ping_bg\n" }),
            &ctx,
        )
        .await;
        assert!(wr.success);

        let poll = HermesToolExecutor::execute(
            "process_poll",
            json!({ "process_id": pid, "wait_ms": 80 }),
            &ctx,
        )
        .await;
        assert!(poll.success);
        assert!(poll.output.contains("ping_bg"));

        let kill = HermesToolExecutor::execute(
            "process_kill",
            json!({ "process_id": pid }),
            &ctx,
        )
        .await;
        assert!(kill.success);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_execute_code_pure_rust_eval() {
        let ctx = HermesToolContext::new(".");
        let res = HermesToolExecutor::execute(
            "execute_code",
            json!({
                "language": "expr",
                "code": "sqrt(144) + pow(2, 5) + input.x",
                "input": { "x": 6 }
            }),
            &ctx,
        )
        .await;
        assert!(res.success, "{}", res.output);
        assert_eq!(res.output, "50");
    }

    #[test]
    fn test_sensitive_env_var_preserves_cloud_cli_vars_and_scrubs_internal_secrets() {
        // Cloud CLI config/path/profile vars MUST NEVER be scrubbed in either mode
        for safe_cli_var in [
            "GOOGLE_APPLICATION_CREDENTIALS",
            "CLOUDSDK_CORE_PROJECT",
            "CLOUDSDK_CONFIG",
            "CLOUDSDK_PYTHON",
            "AWS_PROFILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "KUBECONFIG",
            "DOCKER_HOST",
            "SSL_CERT_FILE",
        ] {
            assert!(
                !is_sensitive_env_var(safe_cli_var, true),
                "{safe_cli_var} must be preserved in local desktop mode"
            );
            assert!(
                !is_sensitive_env_var(safe_cli_var, false),
                "{safe_cli_var} must be preserved in server mode"
            );
        }

        // User CLI auth vars are kept on local desktop, scrubbed in shared server mode
        for user_cli_auth in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "CLOUDSDK_AUTH_ACCESS_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(
                !is_sensitive_env_var(user_cli_auth, true),
                "{user_cli_auth} must be preserved in local desktop mode"
            );
            assert!(
                is_sensitive_env_var(user_cli_auth, false),
                "{user_cli_auth} must be scrubbed in server mode"
            );
        }

        // OpenBot-style GitHub CLI/git credential helper config vars (non-secret file pointers)
        for github_cli_var in [
            "GH_CONFIG_DIR",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
        ] {
            assert!(
                !is_sensitive_env_var(github_cli_var, true),
                "{github_cli_var} must be preserved in local desktop mode"
            );
            assert!(
                !is_sensitive_env_var(github_cli_var, false),
                "{github_cli_var} is non-secret CLI config and should not be scrubbed"
            );
        }

        // Internal app/LLM/DB secrets MUST ALWAYS be scrubbed in both modes
        for internal_secret in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "DATABASE_URL",
            "FABUSHI_SECRET_KEY",
            "TELEGRAM_BOT_TOKEN",
        ] {
            assert!(
                is_sensitive_env_var(internal_secret, true),
                "{internal_secret} must always be scrubbed in local desktop mode"
            );
            assert!(
                is_sensitive_env_var(internal_secret, false),
                "{internal_secret} must always be scrubbed in server mode"
            );
        }
    }

    #[tokio::test]
    async fn test_local_desktop_terminal_executes_with_hydrated_path_and_user_shell() {
        let tmp = std::env::temp_dir().join(format!("hermes_gcloud_{}", uuid::Uuid::new_v4().simple()));
        let gcloud_bin = tmp.join("google-cloud-sdk").join("bin");
        std::fs::create_dir_all(&gcloud_bin).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = gcloud_bin.join("gcloud");
            std::fs::write(&script, "#!/bin/sh\necho \"mock-gcloud-ok:$1\"\n").unwrap();
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();

            let mut cfg = TerminalBackendConfig::default();
            cfg.local_desktop_mode = true;
            let backend = ConfiguredTerminalBackend::new(cfg);

            // Execute using PATH extended with mock google-cloud-sdk/bin and verify PATH is hydrated
            let cmd = format!(
                "PATH=\"{}:$PATH\" gcloud --version",
                gcloud_bin.display()
            );
            let out = backend
                .execute(&cmd, &tmp, 5_000, 64 * 1024, true)
                .await
                .expect("execute mock gcloud");
            assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
            assert!(
                out.stdout.contains("mock-gcloud-ok:--version"),
                "unexpected stdout: {}",
                out.stdout
            );

            // Also verify hydrated PATH is non-empty when running without manual export
            let path_out = backend
                .execute("printf '%s' \"$PATH\"", &tmp, 5_000, 64 * 1024, true)
                .await
                .expect("inspect hydrated PATH");
            assert_eq!(path_out.exit_code, 0);
            assert!(!path_out.stdout.trim().is_empty());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_sec08_foreground_streaming_cap_bounds_output() {
        let tmp = std::env::temp_dir().join(format!(
            "hermes_sec08_cap_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        #[cfg(unix)]
        {
            let backend = ConfiguredTerminalBackend::new(TerminalBackendConfig::default());
            // Emit ~128 KiB to stdout while capping capture to 2048 bytes
            let out = backend
                .execute(
                    "dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'A'",
                    &tmp,
                    5_000,
                    2048,
                    true,
                )
                .await
                .expect("bounded foreground exec");
            assert_eq!(out.exit_code, 0);
            assert!(out.truncated, "oversized stdout must set truncated=true");
            assert!(
                out.stdout.len() <= 2048,
                "stdout exceeded cap: {} > 2048",
                out.stdout.len()
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_sec08_background_process_group_kill_and_exited_pruning() {
        let tmp = std::env::temp_dir().join(format!(
            "hermes_sec08_bg_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        #[cfg(unix)]
        {
            let reg = ProcessRegistry::with_max_exited(2);
            let cfg = TerminalBackendConfig::default();

            // 1. Spawn background shell that spawns a grandchild `sleep 30`, then kill the group
            let bg = reg
                .spawn_background(&cfg, "sleep 30 & echo CHILD_PID:$!; wait", &tmp, true)
                .await
                .expect("spawn bg with child");
            let mut grandchild_pid: Option<u32> = None;
            for _ in 0..20 {
                let poll = reg.poll(&bg.process_id, 100).await.unwrap();
                if let Some(idx) = poll.stdout_delta.find("CHILD_PID:") {
                    let rest = &poll.stdout_delta[idx + "CHILD_PID:".len()..];
                    let num_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(p) = num_str.parse::<u32>() {
                        grandchild_pid = Some(p);
                        break;
                    }
                }
            }
            let gpid = grandchild_pid.expect("should capture grandchild pid");
            let killed = reg.kill(&bg.process_id).await.expect("kill bg");
            assert!(!killed.running);

            // Give OS a brief moment to reap the SIGKILLed grandchild in the killed process group
            let mut still_alive = true;
            for _ in 0..20 {
                let status = std::process::Command::new("/bin/kill")
                    .args(["-0", &gpid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                if !status.is_ok_and(|s| s.success()) {
                    still_alive = false;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(
                !still_alive,
                "grandchild pid {gpid} must be terminated when background process group is killed"
            );

            // 2. Exited process pruning keeps at most `max_exited` (2) exited entries
            for i in 0..4 {
                let p = reg
                    .spawn_background(&cfg, &format!("echo done_{i}"), &tmp, true)
                    .await
                    .unwrap();
                let _ = reg.poll(&p.process_id, 1000).await;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            let remaining = reg.list().await;
            let exited_count = remaining.iter().filter(|p| !p.running).count();
            assert!(
                exited_count <= 2,
                "exited process count ({exited_count}) must be pruned to <= 2"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_sec08_execute_code_isolates_home_and_kills_group_on_timeout() {
        let tmp = std::env::temp_dir().join(format!(
            "hermes_sec08_sandbox_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        #[cfg(unix)]
        {
            let ctx = HermesToolContext::new(&tmp);
            let res = HermesToolExecutor::execute(
                "execute_code",
                json!({
                    "language": "sh",
                    "code": "printf '%s' \"$HOME\""
                }),
                &ctx,
            )
            .await;
            assert!(res.success, "execute_code failed: {}", res.output);
            let reported_home = res.output.trim();
            assert!(
                reported_home.contains("hermes_sandbox_"),
                "sandbox HOME should point to isolated temp sandbox_dir, got: '{reported_home}'"
            );
            if let Some(real_home) = gpui_telegram_core::shell_env::user_home_dir() {
                assert_ne!(
                    Path::new(reported_home),
                    real_home.as_path(),
                    "execute_code must NEVER pass real host HOME into sandbox"
                );
            }

            // Timeout kills entire process group including spawned grandchild
            let pid_file = tmp.join("sandbox_child.pid");
            let timeout_res = HermesToolExecutor::execute(
                "execute_code",
                json!({
                    "language": "sh",
                    "timeout_ms": 350,
                    "code": format!("sleep 30 & echo $! > \"{}\"; wait", pid_file.display())
                }),
                &ctx,
            )
            .await;
            assert!(!timeout_res.success, "timed out sandbox must return error");
            assert!(timeout_res.output.contains("timed out"));
            if let Ok(raw_pid) = std::fs::read_to_string(&pid_file) {
                if let Ok(gpid) = raw_pid.trim().parse::<u32>() {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let alive = std::process::Command::new("/bin/kill")
                        .args(["-0", &gpid.to_string()])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    assert!(
                        !alive,
                        "sandbox grandchild {gpid} must be terminated on timeout via killpg"
                    );
                }
            }
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
