//! Bounded NDJSON subprocess management, process-group teardown, and driver dispatcher.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use super::acp::AcpDriver;
use super::claude::ClaudeDriver;
use super::codex::CodexDriver;
use super::probe::{default_search_dirs, find_driver_binary_in_dirs, resolve_binary_in_dirs};
use super::types::{CodingDriverKind, DriverContext, DriverTurnOutput, DriverTurnRequest};

/// Maximum single NDJSON frame accepted from a CLI driver (16 MiB).
pub const MAX_NDJSON_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Grace period after `SIGTERM` before `SIGKILL` during cancellation.
pub const GRACEFUL_CANCEL_TIMEOUT: Duration = Duration::from_millis(500);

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

/// Dispatches a turn request to the matching CLI driver implementation.
pub async fn execute_driver_turn(
    req: &DriverTurnRequest,
    ctx: &mut DriverContext,
) -> Result<DriverTurnOutput, String> {
    match req.provider_kind {
        CodingDriverKind::ClaudeCode => ClaudeDriver.run_turn(req, ctx).await,
        CodingDriverKind::Codex => CodexDriver.run_turn(req, ctx).await,
        CodingDriverKind::OpenCode
        | CodingDriverKind::CursorCli
        | CodingDriverKind::Antigravity
        | CodingDriverKind::AcpCustom => AcpDriver::new(req.provider_kind).run_turn(req, ctx).await,
    }
}

/// Resolves the target executable for a driver turn (`executable_override` first, then `PATH`).
pub fn resolve_driver_program(
    kind: CodingDriverKind,
    override_bin: Option<&str>,
) -> Result<PathBuf, String> {
    let dirs = default_search_dirs();
    if let Some(raw) = override_bin.map(str::trim).filter(|s| !s.is_empty()) {
        return resolve_binary_in_dirs(raw, &dirs).ok_or_else(|| {
            format!("Configured executable `{raw}` was not found or is not executable")
        });
    }
    find_driver_binary_in_dirs(kind, &dirs).ok_or_else(|| {
        format!(
            "{} CLI binary not found on PATH. Install it or configure `executable_override`.",
            kind.display_name()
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

/// Drains child stderr concurrently in a bounded ring so pipes never block on 64 KiB OS buffers.
pub fn spawn_bounded_stderr_drain(stderr: tokio::process::ChildStderr) -> JoinHandle<Vec<String>> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut tail = Vec::with_capacity(32);
        while let Ok(Some((bytes, _))) =
            crate::mcp::read_line_bounded_or_discard(&mut reader, 4096).await
        {
            let line = String::from_utf8_lossy(&bytes).trim().to_string();
            if !line.is_empty() {
                if tail.len() >= 32 {
                    tail.remove(0);
                }
                tail.push(line);
            }
        }
        tail
    })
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
