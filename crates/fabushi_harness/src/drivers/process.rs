//! Bounded NDJSON subprocess management, process-group teardown, and driver dispatcher.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncBufRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use super::acp::AcpDriver;
use super::claude::ClaudeDriver;
use super::codex::CodexDriver;
use super::probe::{
    candidate_binaries, default_search_dirs, find_driver_binary_in_dirs, login_hint_for,
    resolve_binary_in_dirs,
};
use super::types::{CodingDriverKind, DriverContext, DriverTurnOutput, DriverTurnRequest};

/// Maximum single NDJSON frame accepted from a CLI driver (16 MiB).
pub const MAX_NDJSON_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Grace period after `SIGTERM` before `SIGKILL` during cancellation.
pub const GRACEFUL_CANCEL_TIMEOUT: Duration = Duration::from_millis(500);

/// Default wait budget for a driver subprocess to exit after closing stdout.
pub const POST_EOF_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Trait implemented by concrete local coding CLI drivers (`ClaudeDriver`, `CodexDriver`, `AcpDriver`).
#[async_trait]
pub trait CodingDriver: Send + Sync {
    fn kind(&self) -> CodingDriverKind;
    async fn run_turn(
        &self,
        req: &DriverTurnRequest,
        ctx: &mut DriverContext,
    ) -> Result<DriverTurnOutput, String>;
}

/// Dispatches a turn request to the matching CLI driver implementation with step-1 validation
/// and structured 3 AM P0 observability events.
pub async fn execute_driver_turn(
    req: &DriverTurnRequest,
    ctx: &mut DriverContext,
) -> Result<DriverTurnOutput, String> {
    req.validate()?;
    ctx.timeouts.validate()?;
    let started = Instant::now();
    let provider = req.provider_kind.as_str();
    tracing::info!(
        turn_id = %req.turn_id,
        turn_idx = req.turn_idx,
        provider,
        phase = "driver_turn_start",
        "Starting local coding CLI driver turn"
    );
    let res = match req.provider_kind {
        CodingDriverKind::ClaudeCode => ClaudeDriver.run_turn(req, ctx).await,
        CodingDriverKind::Codex => CodexDriver.run_turn(req, ctx).await,
        CodingDriverKind::OpenCode
        | CodingDriverKind::CursorCli
        | CodingDriverKind::Antigravity
        | CodingDriverKind::AcpCustom => AcpDriver::new(req.provider_kind).run_turn(req, ctx).await,
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &res {
        Ok(out) if out.ok => tracing::info!(
            turn_id = %req.turn_id,
            provider,
            phase = "driver_turn_complete",
            elapsed_ms,
            "Local coding CLI driver turn succeeded"
        ),
        Ok(out) => tracing::warn!(
            turn_id = %req.turn_id,
            provider,
            cancelled = out.cancelled,
            phase = "driver_turn_failed",
            elapsed_ms,
            error_code = if out.cancelled { "driver_turn_cancelled" } else { "driver_turn_error" },
            error = %crate::engine::p0::bounded_diag_snippet(out.error.as_deref().unwrap_or("unknown"), 300),
            "Local coding CLI driver turn did not succeed"
        ),
        Err(err) => tracing::error!(
            turn_id = %req.turn_id,
            provider,
            phase = "driver_turn_spawn_or_protocol_error",
            elapsed_ms,
            error_code = "driver_turn_failed",
            error = %crate::engine::p0::bounded_diag_snippet(err, 300),
            "Local coding CLI driver turn returned fatal error"
        ),
    }
    res
}

/// Resolves the target executable for a driver turn (`executable_override` first, then `PATH`).
pub fn resolve_driver_program(
    kind: CodingDriverKind,
    override_bin: Option<&str>,
) -> Result<PathBuf, String> {
    let dirs = default_search_dirs();
    if let Some(raw) = override_bin.map(str::trim).filter(|s| !s.is_empty()) {
        return resolve_binary_in_dirs(raw, &dirs).ok_or_else(|| {
            format!(
                "Configured executable `{raw}` for {} was not found or is not executable. Fix: verify the binary path and execute permission (`chmod +x`), or clear `executable_override` to auto-discover on PATH.",
                kind.display_name()
            )
        });
    }
    find_driver_binary_in_dirs(kind, &dirs).ok_or_else(|| {
        let candidates = candidate_binaries(kind).join(", ");
        format!(
            "{} CLI binary (searched: [{}]) not found on PATH. Fix: install the CLI or configure `executable_override`. {}",
            kind.display_name(),
            candidates,
            login_hint_for(kind)
        )
    })
}

/// Builds a supervised `tokio::process::Command` with piped stdio, `kill_on_drop(true)`, and
/// Unix `process_group(0)` isolation.
pub fn build_driver_command(program: &PathBuf, cwd: &PathBuf) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd
}

/// True byte-bounded NDJSON line reader enforcing `max_bytes` BEFORE allocation.
pub async fn read_ndjson_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    match crate::mcp::read_line_bounded_or_discard(reader, max_bytes).await? {
        None => Ok(None),
        Some((_, true)) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("NDJSON line exceeded maximum byte budget ({max_bytes} bytes)"),
        )),
        Some((bytes, false)) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
    }
}

/// Writes a single newline-delimited JSON line to child stdin and flushes.
pub async fn write_json_line<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
) -> Result<(), String> {
    let mut line = serde_json::to_string(value).map_err(|e| format!("JSON encode error: {e}"))?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("stdin write failed: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("stdin flush failed: {e}"))
}

/// Drains child stderr concurrently in a bounded ring (with secret redaction) so pipes never block.
pub fn spawn_bounded_stderr_drain(stderr: tokio::process::ChildStderr) -> JoinHandle<Vec<String>> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut tail = VecDeque::with_capacity(32);
        while let Ok(Some((bytes, _))) =
            crate::mcp::read_line_bounded_or_discard(&mut reader, 4096).await
        {
            let raw = String::from_utf8_lossy(&bytes);
            let line = crate::engine::p0::bounded_diag_snippet(&raw, 1024);
            if !line.is_empty() {
                if tail.len() >= 32 {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        }
        tail.into_iter().collect()
    })
}

/// Waits up to `timeout` for `child` to exit after EOF, escalating to graceful process-group kill
/// so a stuck child that closed stdout can never hang a turn indefinitely.
pub async fn wait_child_exit_bounded(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => Some(status),
        Ok(Err(err)) => {
            tracing::warn!(
                phase = "driver_child_wait",
                error_code = "driver_wait_io_error",
                error = %err,
                "Failed waiting for driver child process exit"
            );
            None
        }
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout.as_millis() as u64,
                phase = "driver_child_wait",
                error_code = "driver_post_eof_hang",
                "Driver child closed stdout but did not exit within timeout; terminating process group"
            );
            terminate_child_gracefully(child).await;
            None
        }
    }
}

/// Gracefully signals `SIGTERM` to a child's process group, then escalates to `SIGKILL` after grace.
pub async fn terminate_child_gracefully(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        if let Ok(pgid) = libc::pid_t::try_from(pid) {
            if pgid > 0 {
                // SAFETY: child spawned with `process_group(0)`.
                unsafe {
                    let _ = libc::killpg(pgid, libc::SIGTERM);
                }
            }
        }
    }
    if tokio::time::timeout(GRACEFUL_CANCEL_TIMEOUT, child.wait())
        .await
        .is_err()
    {
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            if let Ok(pgid) = libc::pid_t::try_from(pid) {
                if pgid > 0 {
                    // SAFETY: child spawned with `process_group(0)`.
                    unsafe {
                        let _ = libc::killpg(pgid, libc::SIGKILL);
                    }
                }
            }
        }
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(250), child.wait()).await;
    }
}
