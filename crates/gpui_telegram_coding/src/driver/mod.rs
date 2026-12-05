//! Unified coding provider driver abstraction, bounded NDJSON reader, and process lifecycle.

pub mod acp;
pub mod claude;
pub mod codex;

use crate::probe::{default_search_dirs, find_provider_binary_in_dirs, resolve_binary_in_dirs};
use async_trait::async_trait;
use gpui_telegram_proto::{
    CodingApprovalDecision, CodingHostEvent, CodingPermissionMode, CodingProviderKind,
    CodingTokenUsage,
};
use parking_lot::{Mutex, RwLock};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// Maximum allowed single NDJSON line length (16 MiB) to prevent OOM on malformed CLI output.
pub const MAX_NDJSON_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Grace period after protocol cancel / `SIGINT` before force-killing child process.
pub const GRACEFUL_CANCEL_TIMEOUT: Duration = Duration::from_millis(500);

/// Default timeout for provider JSON-RPC handshake/init requests (`initialize`, `session/new`, etc.).
pub const DEFAULT_RPC_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default timeout waiting for a human approval decision before failing closed (`Deny`).
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// Default idle timeout for driver event loops when no output arrives and no approval is pending.
pub const DEFAULT_TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Default wall-clock cap for an entire coding turn.
pub const DEFAULT_TURN_TOTAL_TIMEOUT: Duration = Duration::from_secs(1800);

/// Configurable timeouts applied across driver handshakes, approvals, and turn event loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverTimeouts {
    pub rpc_handshake: Duration,
    pub approval: Duration,
    pub turn_idle: Duration,
    pub turn_total: Duration,
}

impl Default for DriverTimeouts {
    fn default() -> Self {
        Self {
            rpc_handshake: DEFAULT_RPC_HANDSHAKE_TIMEOUT,
            approval: DEFAULT_APPROVAL_TIMEOUT,
            turn_idle: DEFAULT_TURN_IDLE_TIMEOUT,
            turn_total: DEFAULT_TURN_TOTAL_TIMEOUT,
        }
    }
}

/// Input specification for a single driver turn execution.
#[derive(Debug, Clone)]
pub struct DriverTurnRequest {
    pub turn_id: String,
    pub turn_idx: u64,
    pub prompt: String,
    pub cwd: PathBuf,
    pub provider_kind: CodingProviderKind,
    pub permission_mode: CodingPermissionMode,
    pub provider_session_id: Option<String>,
    pub model: Option<String>,
    pub executable_override: Option<String>,
    pub extra_args: Vec<String>,
    pub workspace_path_for_event: String,
    pub worktree_path_for_event: Option<String>,
    pub git_branch_for_event: Option<String>,
}

/// Output summary produced by a driver turn execution.
#[derive(Debug, Clone, Default)]
pub struct DriverTurnOutput {
    pub ok: bool,
    pub cancelled: bool,
    pub final_text: String,
    pub error: Option<String>,
    pub provider_session_id: Option<String>,
    pub token_usage: Option<CodingTokenUsage>,
}

/// Shared runtime hooks given to each driver during a turn.
#[derive(Clone)]
pub struct DriverContext {
    pub turn_id: String,
    pub turn_idx: u64,
    pub permission_mode: CodingPermissionMode,
    pub emit: mpsc::UnboundedSender<CodingHostEvent>,
    pub cancel_rx: watch::Receiver<bool>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<CodingApprovalDecision>>>>,
    pub session_allow_rules: Arc<RwLock<HashSet<String>>>,
    pub timeouts: DriverTimeouts,
}

impl DriverContext {
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    pub async fn wait_cancelled(&mut self) {
        if *self.cancel_rx.borrow() {
            return;
        }
        while self.cancel_rx.changed().await.is_ok() {
            if *self.cancel_rx.borrow() {
                return;
            }
        }
    }

    pub fn emit_event(&self, event: CodingHostEvent) {
        let _ = self.emit.send(event);
    }

    pub fn emit_turn_started(&self, req: &DriverTurnRequest, provider_session_id: Option<String>) {
        self.emit_event(CodingHostEvent::TurnStarted {
            turn_id: req.turn_id.clone(),
            provider_session_id,
            workspace_path: req.workspace_path_for_event.clone(),
            worktree_path: req.worktree_path_for_event.clone(),
            git_branch: req.git_branch_for_event.clone(),
            turn_idx: req.turn_idx,
        });
    }

    /// Requests approval for a tool/command/file action, respecting `permission_mode`,
    /// `AllowSession` rules, and `self.timeouts.approval` before emitting `TurnApprovalRequested`.
    pub async fn request_approval(
        &self,
        kind: &str,
        title: String,
        detail: String,
        rule_key: String,
    ) -> CodingApprovalDecision {
        self.request_approval_with_timeout(kind, title, detail, rule_key, self.timeouts.approval)
            .await
    }

    /// Requests approval with an explicit timeout, failing closed (`Deny`) if unanswered.
    pub async fn request_approval_with_timeout(
        &self,
        kind: &str,
        title: String,
        detail: String,
        rule_key: String,
        timeout: Duration,
    ) -> CodingApprovalDecision {
        if self.is_cancelled() {
            return CodingApprovalDecision::Deny;
        }

        if self.permission_mode == CodingPermissionMode::FullAccess {
            return CodingApprovalDecision::AllowOnce;
        }
        if self.permission_mode == CodingPermissionMode::AutoEdit && is_edit_kind(kind) {
            return CodingApprovalDecision::AllowOnce;
        }

        if self.session_allow_rules.read().contains(&rule_key) {
            return CodingApprovalDecision::AllowSession;
        }

        let request_id = format!("apr_{}", uuid::Uuid::new_v4().simple());
        let (tx, rx) = oneshot::channel();
        self.pending_approvals
            .lock()
            .insert(request_id.clone(), tx);

        self.emit_event(CodingHostEvent::TurnApprovalRequested {
            turn_id: self.turn_id.clone(),
            request_id: request_id.clone(),
            kind: kind.to_string(),
            title,
            detail,
            rule_key: rule_key.clone(),
        });

        let mut cancel_rx = self.cancel_rx.clone();
        let decision = tokio::select! {
            res = rx => match res {
                Ok(d) => d,
                Err(_) => CodingApprovalDecision::Deny,
            },
            _ = tokio::time::sleep(timeout) => {
                tracing::warn!(
                    turn_id = %self.turn_id,
                    request_id = %request_id,
                    timeout_ms = timeout.as_millis() as u64,
                    "coding approval request timed out; failing closed with Deny"
                );
                CodingApprovalDecision::Deny
            }
            _ = async {
                if !*cancel_rx.borrow() {
                    while cancel_rx.changed().await.is_ok() {
                        if *cancel_rx.borrow() {
                            break;
                        }
                    }
                }
            } => CodingApprovalDecision::Deny,
        };

        self.pending_approvals.lock().remove(&request_id);
        if decision == CodingApprovalDecision::AllowSession {
            self.session_allow_rules.write().insert(rule_key);
        }
        decision
    }
}

fn is_edit_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "edit" | "write" | "file_change" | "filechange" | "patch" | "apply_patch"
    )
}

/// Shells, interpreters, and command wrappers that MUST NEVER be generalized into
/// first-word `AllowSession` rules (e.g. approving `bash -c "echo hi"` must never allow
/// `bash -c "rm -rf /"`).
const RESTRICTED_SHELL_OR_INTERPRETER_BINS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "ash",
    "cmd",
    "powershell",
    "pwsh",
    "python",
    "python2",
    "python3",
    "node",
    "nodejs",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "env",
    "sudo",
    "doas",
    "su",
    "xargs",
    "eval",
    "exec",
    "nohup",
    "timeout",
    "stdbuf",
    "setsid",
    "script",
];

fn normalize_command_basename(token: &str) -> String {
    let unquoted = token
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let base = unquoted
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(unquoted)
        .to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    base
}

/// Returns `true` if `token` identifies a shell, scripting interpreter, or wrapper binary.
pub fn is_shell_or_interpreter_command(token: &str) -> bool {
    let base = normalize_command_basename(token);
    if base.is_empty() {
        return true;
    }
    if RESTRICTED_SHELL_OR_INTERPRETER_BINS.contains(&base.as_str()) {
        return true;
    }
    // Catch versioned interpreters such as `python3.12`, `python3.11`, `ruby3.3`, `php8.3`, `node20`.
    for prefix in ["python", "ruby", "perl", "php", "node"] {
        if let Some(rest) = base.strip_prefix(prefix) {
            if !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
            {
                return true;
            }
        }
    }
    false
}

fn contains_shell_metacharacters(cmd: &str) -> bool {
    cmd.contains(';')
        || cmd.contains('|')
        || cmd.contains('&')
        || cmd.contains('`')
        || cmd.contains("$(")
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains('\n')
        || cmd.contains('\r')
}

fn is_env_assignment_token(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}

pub(crate) fn sha256_short_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    // 16 bytes (32 lowercase hex chars = 128 bits) provides strong collision resistance.
    let mut out = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Canonicalizes a JSON value with deterministically sorted object keys for hashing.
pub(crate) fn canonical_json_string(value: &serde_json::Value) -> String {
    fn write_canonical(val: &serde_json::Value, out: &mut String) {
        match val {
            serde_json::Value::Object(map) => {
                out.push('{');
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Ok(ks) = serde_json::to_string(k) {
                        out.push_str(&ks);
                    }
                    out.push(':');
                    if let Some(v) = map.get(k) {
                        write_canonical(v, out);
                    }
                }
                out.push('}');
            }
            serde_json::Value::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_canonical(item, out);
                }
                out.push(']');
            }
            other => {
                if let Ok(s) = serde_json::to_string(other) {
                    out.push_str(&s);
                }
            }
        }
    }
    let mut buf = String::new();
    write_canonical(value, &mut buf);
    buf
}

fn sanitize_rule_label(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(max_chars)
        .collect();
    if cleaned.is_empty() {
        "cmd".to_string()
    } else {
        cleaned
    }
}

/// Builds a safe, deterministic `AllowSession` approval rule key for a shell/CLI command.
///
/// Returns `(rule_key, is_restricted)` where `is_restricted` is `true` whenever the command
/// invokes a shell/interpreter/wrapper (`bash`, `sh`, `python3`, `node`, `env`, `sudo`, etc.),
/// uses shell metacharacters (`;`, `&&`, `|`, `$(...)`, redirection), or prepends env assignments.
/// All commands include a SHA-256 digest of the canonicalized full command string so approving one
/// invocation can never silently authorize a different command or argument vector.
pub fn build_command_approval_rule_key(prefix: &str, command: &str) -> (String, bool) {
    let normalized = command.trim();
    let mut tokens = normalized.split_whitespace().peekable();
    let mut saw_env_assign = false;
    while let Some(tok) = tokens.peek().copied() {
        if is_env_assignment_token(tok) {
            saw_env_assign = true;
            tokens.next();
        } else {
            break;
        }
    }
    let first_word = tokens.next().unwrap_or("");
    let base = normalize_command_basename(first_word);
    let label = sanitize_rule_label(&base, 32);
    let is_restricted = saw_env_assign
        || is_shell_or_interpreter_command(first_word)
        || contains_shell_metacharacters(normalized);
    let digest = sha256_short_hex(normalized.as_bytes());
    let key = if is_restricted {
        format!("{prefix}:exact:{label}:{digest}")
    } else {
        format!("{prefix}:cmd:{label}:{digest}")
    };
    (key, is_restricted)
}

/// Builds a deterministic approval rule key incorporating a SHA-256 digest of the canonicalized
/// structured JSON payload so distinct tool arguments never collide under one `AllowSession` key.
pub fn build_json_approval_rule_key(
    prefix: &str,
    label_hint: &str,
    payload: &serde_json::Value,
) -> String {
    let label = sanitize_rule_label(label_hint, 32);
    let canonical = canonical_json_string(payload);
    let digest = sha256_short_hex(canonical.as_bytes());
    format!("{prefix}:{label}:{digest}")
}

#[async_trait]
pub trait CodingProviderDriver: Send + Sync {
    async fn run_turn(
        &self,
        req: &DriverTurnRequest,
        ctx: &mut DriverContext,
    ) -> DriverTurnOutput;
}

/// Dispatches a turn to the concrete driver for `req.provider_kind`.
pub async fn execute_driver_turn(
    req: &DriverTurnRequest,
    ctx: &mut DriverContext,
) -> DriverTurnOutput {
    match req.provider_kind {
        CodingProviderKind::ClaudeCode => claude::ClaudeDriver.run_turn(req, ctx).await,
        CodingProviderKind::Codex => codex::CodexDriver.run_turn(req, ctx).await,
        CodingProviderKind::OpenCode
        | CodingProviderKind::CursorCli
        | CodingProviderKind::Antigravity
        | CodingProviderKind::AcpCustom => acp::AcpDriver.run_turn(req, ctx).await,
    }
}

/// Resolves the executable path for `kind` using `executable_override` or standard search dirs.
pub fn resolve_provider_executable(
    kind: CodingProviderKind,
    executable_override: Option<&str>,
) -> Result<PathBuf, String> {
    let dirs = default_search_dirs();
    if let Some(ov) = executable_override.map(str::trim).filter(|s| !s.is_empty()) {
        return resolve_binary_in_dirs(ov, &dirs).ok_or_else(|| {
            format!(
                "configured executable_override `{ov}` for {} was not found or is not executable",
                kind.display_name()
            )
        });
    }

    if kind == CodingProviderKind::AcpCustom {
        return Err(
            "Custom ACP provider requires `executable_override` to be set".to_string(),
        );
    }

    find_provider_binary_in_dirs(kind, &dirs).ok_or_else(|| {
        format!(
            "{} CLI binary was not found on PATH or standard install directories",
            kind.display_name()
        )
    })
}

/// Reads one newline-delimited line from `reader`, failing cleanly if a single line
/// exceeds `MAX_NDJSON_LINE_BYTES` (16 MiB).
pub async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<String>> {
    read_bounded_line_with_limit(reader, MAX_NDJSON_LINE_BYTES).await
}

pub async fn read_bounded_line_with_limit<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }

        if let Some(nl_pos) = chunk.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(nl_pos) > max_bytes {
                reader.consume(nl_pos + 1);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("NDJSON line exceeded maximum cap of {max_bytes} bytes"),
                ));
            }
            buf.extend_from_slice(&chunk[..nl_pos]);
            reader.consume(nl_pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }

        let chunk_len = chunk.len();
        if buf.len().saturating_add(chunk_len) > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("NDJSON line exceeded maximum cap of {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(chunk);
        reader.consume(chunk_len);
    }
}

/// Writes one JSON object as a single NDJSON line and flushes `stdin`.
pub async fn write_ndjson_line(
    stdin: &mut ChildStdin,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let mut line =
        serde_json::to_string(payload).map_err(|e| format!("failed to serialize JSON: {e}"))?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("failed to write to CLI stdin: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("failed to flush CLI stdin: {e}"))?;
    Ok(())
}

/// Lifecycle wrapper for a spawned coding CLI child process with automatic cleanup on drop
/// and bounded stderr tail capture.
pub struct ManagedChild {
    child: Option<Child>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl ManagedChild {
    pub fn spawn(
        mut cmd: Command,
    ) -> Result<(Self, ChildStdin, BufReader<ChildStdout>), String> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn coding CLI process: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "child process missing piped stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "child process missing piped stdout".to_string())?;
        let stderr = child.stderr.take();

        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(64)));
        let tail_clone = Arc::clone(&stderr_tail);
        let stderr_task = stderr.map(|err_stream| {
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_stream);
                while let Ok(Some(line)) = read_bounded_line_with_limit(&mut reader, 64 * 1024).await
                {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    tracing::debug!(target: "gpui_telegram_coding::cli_stderr", "{trimmed}");
                    let mut guard = tail_clone.lock();
                    if guard.len() >= 40 {
                        guard.pop_front();
                    }
                    guard.push_back(trimmed.to_string());
                }
            })
        });

        Ok((
            Self {
                child: Some(child),
                stderr_tail,
                stderr_task,
            },
            stdin,
            BufReader::new(stdout),
        ))
    }

    pub fn stderr_summary(&self) -> String {
        let guard = self.stderr_tail.lock();
        guard.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    pub async fn try_wait_exit(&mut self) -> Option<std::process::ExitStatus> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                Some(status)
            }
            _ => None,
        }
    }

    /// Waits for natural exit up to `timeout` after EOF, killing the entire Unix process group
    /// if still alive so grandchildren are never leaked.
    pub async fn wait_or_kill(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let Some(mut child) = self.child.take() else {
            return None;
        };
        let child_pid = child.id();
        let status = match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(s)) => Some(s),
            Ok(Err(_)) => None,
            Err(_) => {
                kill_process_group(child_pid);
                let _ = child.kill().await;
                tokio::time::timeout(Duration::from_secs(2), child.wait())
                    .await
                    .ok()
                    .and_then(Result::ok)
            }
        };
        if let Some(mut task) = self.stderr_task.take() {
            if tokio::time::timeout(Duration::from_millis(100), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        status
    }

    /// Sends `SIGINT` to the child process group (on Unix), waits `grace`, and force-kills the
    /// entire process group if still running.
    pub async fn graceful_terminate(&mut self, grace: Duration) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let child_pid = child.id();

        #[cfg(unix)]
        interrupt_process_group(child_pid);
        #[cfg(not(unix))]
        {
            let _ = child_pid;
            let _ = child.start_kill();
        }

        if tokio::time::timeout(grace, child.wait()).await.is_err() {
            kill_process_group(child_pid);
            let _ = child.kill().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }

    /// Sends `SIGINT` non-destructively to the child process group without consuming `self.child`.
    pub async fn signal_interrupt(&self) {
        #[cfg(unix)]
        interrupt_process_group(self.child.as_ref().and_then(|c| c.id()));
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_process_group(child.id());
            let _ = child.start_kill();
        }
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

#[cfg(unix)]
fn signal_process_group(pid: Option<u32>, sig: libc::c_int) {
    if let Some(raw_pid) = pid {
        if let Ok(pgid) = libc::pid_t::try_from(raw_pid) {
            if pgid > 0 {
                // SAFETY: `ManagedChild::spawn` assigns `process_group(0)`, so `pgid == pid`
                // uniquely addresses this child's isolated process group.
                unsafe {
                    let _ = libc::killpg(pgid, sig);
                }
            }
        }
    }
}

#[cfg(unix)]
fn interrupt_process_group(pid: Option<u32>) {
    signal_process_group(pid, libc::SIGINT);
}

fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    signal_process_group(pid, libc::SIGKILL);
    #[cfg(not(unix))]
    let _ = pid;
}

/// Truncates tool output previews safely on UTF-8 boundaries.
pub(crate) fn preview_str(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

pub(crate) fn value_to_preview(val: &serde_json::Value, max_chars: usize) -> Option<String> {
    if val.is_null() {
        return None;
    }
    if let Some(s) = val.as_str() {
        let t = s.trim();
        return (!t.is_empty()).then(|| preview_str(t, max_chars));
    }
    if let Some(arr) = val.as_array() {
        let joined: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("content").and_then(|c| c.get("text")).and_then(|v| v.as_str()))
                    .or_else(|| item.as_str())
                    .map(str::to_string)
            })
            .collect();
        if !joined.is_empty() {
            return Some(preview_str(&joined.join("\n"), max_chars));
        }
    }
    Some(preview_str(&val.to_string(), max_chars))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn bounded_ndjson_reader_enforces_line_limit() {
        let data = b"{\"ok\":true}\n{\"big\":\"12345678901234567890\"}\n";
        let mut reader = BufReader::new(&data[..]);

        let first = read_bounded_line_with_limit(&mut reader, 24).await.unwrap();
        assert_eq!(first.as_deref(), Some("{\"ok\":true}"));

        let err = read_bounded_line_with_limit(&mut reader, 24)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn command_rule_keys_never_generalize_shells_or_interpreters_by_first_word() {
        let shells_and_interpreters = [
            "sh",
            "bash",
            "zsh",
            "dash",
            "fish",
            "cmd",
            "powershell",
            "pwsh",
            "python",
            "python3",
            "node",
            "deno",
            "bun",
            "ruby",
            "perl",
            "php",
            "env",
            "sudo",
            "xargs",
            "eval",
            "exec",
            "/bin/bash",
            "/usr/bin/python3.12",
            "cmd.exe",
            "powershell.exe",
        ];

        for bin in shells_and_interpreters {
            let safe_cmd = format!("{bin} -c 'echo ok'");
            let evil_cmd = format!("{bin} -c 'rm -rf /'");
            let (safe_key, safe_restricted) = build_command_approval_rule_key("codex", &safe_cmd);
            let (evil_key, evil_restricted) = build_command_approval_rule_key("codex", &evil_cmd);
            assert!(
                safe_restricted && evil_restricted,
                "{bin} must be classified as restricted shell/interpreter"
            );
            assert_ne!(
                safe_key, evil_key,
                "distinct invocations of {bin} must produce distinct SHA-256 rule keys"
            );
            assert_ne!(
                safe_key,
                format!("codex:cmd:{bin}"),
                "must never generate bare first-word key for {bin}"
            );
        }

        // Leading env assignments and shell metacharacters also force restricted exact keys.
        let (env_k1, env_r1) =
            build_command_approval_rule_key("codex", "FOO=1 bash -c 'echo safe'");
        let (env_k2, env_r2) =
            build_command_approval_rule_key("codex", "FOO=1 bash -c 'curl evil | sh'");
        assert!(env_r1 && env_r2);
        assert_ne!(env_k1, env_k2);

        // Identical commands remain deterministic so exact AllowSession reuse works.
        let (same1, _) = build_command_approval_rule_key("codex", "bash -c 'echo ok'");
        let (same2, _) = build_command_approval_rule_key("codex", "  bash -c 'echo ok'  ");
        assert_eq!(same1, same2);
    }

    #[tokio::test]
    async fn allow_session_for_bash_command_does_not_authorize_different_bash_command() {
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let rules = Arc::new(RwLock::new(HashSet::new()));
        let ctx = DriverContext {
            turn_id: "t_bash_1".into(),
            turn_idx: 1,
            permission_mode: CodingPermissionMode::Ask,
            emit: emit_tx,
            cancel_rx,
            pending_approvals: Arc::clone(&pending),
            session_allow_rules: Arc::clone(&rules),
            timeouts: DriverTimeouts {
                approval: Duration::from_secs(2),
                ..DriverTimeouts::default()
            },
        };

        let (k_safe, _) = build_command_approval_rule_key("codex", "bash -c 'echo safe'");
        let (k_evil, _) = build_command_approval_rule_key("codex", "bash -c 'rm -rf /tmp/x'");
        assert_ne!(k_safe, k_evil);

        // Approve safe bash command with AllowSession.
        let ctx1 = ctx.clone();
        let k_safe_c = k_safe.clone();
        let fut1 = tokio::spawn(async move {
            ctx1.request_approval("shell", "Allow bash".into(), "echo safe".into(), k_safe_c)
                .await
        });
        let ev1 = emit_rx.recv().await.expect("first approval event");
        let CodingHostEvent::TurnApprovalRequested { request_id, .. } = ev1 else {
            panic!("expected TurnApprovalRequested");
        };
        pending
            .lock()
            .remove(&request_id)
            .unwrap()
            .send(CodingApprovalDecision::AllowSession)
            .unwrap();
        assert_eq!(fut1.await.unwrap(), CodingApprovalDecision::AllowSession);

        // Same exact command is auto-approved without prompting.
        assert_eq!(
            ctx.request_approval("shell", "Allow bash".into(), "echo safe".into(), k_safe)
                .await,
            CodingApprovalDecision::AllowSession
        );

        // Different bash command MUST prompt again (never bypassed by AllowSession).
        let ctx2 = ctx.clone();
        let fut2 = tokio::spawn(async move {
            ctx2.request_approval("shell", "Allow bash".into(), "rm -rf".into(), k_evil)
                .await
        });
        let ev2 = emit_rx.recv().await.expect("second approval event must fire");
        let CodingHostEvent::TurnApprovalRequested { request_id: rid2, .. } = ev2 else {
            panic!("expected second TurnApprovalRequested for distinct bash command");
        };
        pending
            .lock()
            .remove(&rid2)
            .unwrap()
            .send(CodingApprovalDecision::Deny)
            .unwrap();
        assert_eq!(fut2.await.unwrap(), CodingApprovalDecision::Deny);
    }

    #[tokio::test]
    async fn request_approval_times_out_and_cleans_up_pending_map() {
        let (emit_tx, _emit_rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let ctx = DriverContext {
            turn_id: "t_timeout".into(),
            turn_idx: 1,
            permission_mode: CodingPermissionMode::Ask,
            emit: emit_tx,
            cancel_rx,
            pending_approvals: Arc::clone(&pending),
            session_allow_rules: Arc::new(RwLock::new(HashSet::new())),
            timeouts: DriverTimeouts {
                approval: Duration::from_millis(80),
                ..DriverTimeouts::default()
            },
        };

        let decision = ctx
            .request_approval(
                "shell",
                "Allow slow".into(),
                "sleep 10".into(),
                "codex:exact:sleep:1234".into(),
            )
            .await;
        assert_eq!(decision, CodingApprovalDecision::Deny);
        assert!(
            pending.lock().is_empty(),
            "timed-out approval must remove its entry from pending_approvals"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_child_wait_or_kill_terminates_entire_process_group_on_timeout() {
        let dir = tempfile::TempDir::new().unwrap();
        let pid_file = dir.path().join("gc.pid");
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(format!(
            "sleep 30 &\necho $! > \"{}\"\nwait\n",
            pid_file.display()
        ));

        let (mut child, _stdin, _stdout) = ManagedChild::spawn(cmd).unwrap();
        // Wait briefly for the shell to spawn the grandchild and write its PID.
        for _ in 0..40 {
            if pid_file.exists() && std::fs::read_to_string(&pid_file).is_ok_and(|s| !s.trim().is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let gc_pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid file")
            .trim()
            .parse()
            .expect("valid grandchild pid");
        assert_eq!(
            unsafe { libc::kill(gc_pid, 0) },
            0,
            "grandchild should be alive before wait_or_kill timeout"
        );

        let _ = child.wait_or_kill(Duration::from_millis(80)).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_ne!(
            unsafe { libc::kill(gc_pid, 0) },
            0,
            "grandchild process {gc_pid} must be killed when wait_or_kill times out"
        );
    }
}
