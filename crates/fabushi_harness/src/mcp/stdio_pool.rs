//! Shared stdio MCP child-process multiplexer (`StdioMcpPool`).
//!
//! Features:
//! - Canonical SHA-256 fingerprint deduplication across `[command, args, sorted_env, cwd]`.
//! - Safe environment filtering (`env_clear()` + safe baseline, blocking `ORCA_*`/`FABUSHI_*`/
//!   `GPUI_TELEGRAM_*`/`GPUI_TG_*` identity leakage).
//! - Standard MCP `initialize` + `notifications/initialized` protocol handshake.
//! - Piped `stderr` drained into a bounded ring buffer (64 lines / 16 KiB) attached to errors.
//! - 10s failed-start debounce cache.
//! - Unix `process_group(0)` + `kill_on_drop(true)` + `libc::killpg` whole-tree cleanup.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;

pub use super::stdio_process::StderrRingBuffer;
use super::stdio_process::LiveStdioProcess;

/// Standard MCP protocol version advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Default per-RPC timeout.
pub const DEFAULT_MCP_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Failed-start debounce window (10 seconds).
pub const FAILED_START_WINDOW: Duration = Duration::from_secs(10);

pub(super) const STDERR_RING_MAX_LINES: usize = 64;
pub(super) const STDERR_RING_MAX_BYTES: usize = 16 * 1024;
pub(super) const MAX_JSONRPC_LINE_BYTES: usize = 4 * 1024 * 1024;

pub(super) const BLOCKED_INHERITED_PREFIXES: &[&str] =
    &["ORCA_", "FABUSHI_", "GPUI_TELEGRAM_", "GPUI_TG_"];
pub(super) const SAFE_BASELINE_ENV_KEYS: &[&str] = &[
    "PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR", "TEMP", "TMP", "TZ", "NO_COLOR",
];

/// Errors produced by [`StdioMcpPool`].
#[derive(Debug, Error)]
pub enum StdioMcpError {
    #[error("invalid MCP server configuration: {0}")]
    InvalidConfig(String),
    #[error(
        "MCP server `{logical_id}` recently failed to start (retry in {retry_after_ms}ms): {last_error}"
    )]
    FailedStartDebounced {
        logical_id: String,
        retry_after_ms: u64,
        last_error: String,
    },
    #[error("failed to spawn MCP server `{command}`: {reason}")]
    SpawnFailed { command: String, reason: String },
    #[error("MCP handshake failed: {reason}{stderr_suffix}")]
    HandshakeFailed {
        reason: String,
        stderr_suffix: String,
    },
    #[error("MCP RPC `{method}` failed: {reason}{stderr_suffix}")]
    RpcFailed {
        method: String,
        reason: String,
        stderr_suffix: String,
    },
    #[error("MCP RPC `{method}` timed out after {timeout_ms}ms{stderr_suffix}")]
    RpcTimeout {
        method: String,
        timeout_ms: u64,
        stderr_suffix: String,
    },
    #[error("MCP server returned JSON-RPC error ({code}): {message}")]
    RemoteJsonRpcError { code: i64, message: String },
}

/// Configuration for a shared stdio MCP child process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StdioMcpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default = "default_rpc_timeout_ms")]
    pub rpc_timeout_ms: u64,
    #[serde(default = "default_require_handshake")]
    pub require_handshake: bool,
}

fn default_rpc_timeout_ms() -> u64 {
    DEFAULT_MCP_RPC_TIMEOUT.as_millis() as u64
}

fn default_require_handshake() -> bool {
    true
}

impl StdioMcpServerConfig {
    pub fn new(
        command: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            command: command.into(),
            args: args.into_iter().map(Into::into).collect(),
            env: BTreeMap::new(),
            cwd: None,
            rpc_timeout_ms: default_rpc_timeout_ms(),
            require_handshake: true,
        }
    }

    pub fn validate(&self) -> Result<(), StdioMcpError> {
        if self.command.trim().is_empty() {
            return Err(StdioMcpError::InvalidConfig(
                "command cannot be empty. Fix: provide an executable path or binary name (e.g. `npx` or `/usr/local/bin/mcp-server`)".to_string(),
            ));
        }
        if self.command.contains('\0') {
            return Err(StdioMcpError::InvalidConfig(
                "command contains NUL byte. Fix: pass a clean executable path".to_string(),
            ));
        }
        if self.args.iter().any(|a| a.contains('\0')) {
            return Err(StdioMcpError::InvalidConfig(
                "args contain a NUL byte. Fix: remove embedded NUL characters from MCP server args"
                    .to_string(),
            ));
        }
        if let Some(cwd) = &self.cwd {
            if !cwd.is_dir() {
                return Err(StdioMcpError::InvalidConfig(format!(
                    "cwd `{}` does not exist or is not a directory. Fix: create the directory or omit `cwd`",
                    cwd.display()
                )));
            }
        }
        for key in self.env.keys() {
            let valid = !key.is_empty()
                && !key.starts_with(|c: char| c.is_ascii_digit())
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid {
                return Err(StdioMcpError::InvalidConfig(format!(
                    "invalid POSIX environment variable name `{key}` (expected `^[A-Za-z_][A-Za-z0-9_]*$`). Fix: rename or remove the invalid env key"
                )));
            }
        }
        Ok(())
    }

    pub fn rpc_timeout(&self) -> Duration {
        Duration::from_millis(self.rpc_timeout_ms.max(100))
    }
}

/// Computes the canonical lowercase SHA-256 hex fingerprint of `[command, args, sorted_env, cwd]`.
pub fn compute_server_fingerprint(config: &StdioMcpServerConfig) -> String {
    let sorted_env: Vec<(&str, &str)> = config
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let canonical = match &config.cwd {
        Some(cwd) => json!([
            &config.command,
            &config.args,
            sorted_env,
            cwd.to_string_lossy()
        ]),
        None => json!([&config.command, &config.args, sorted_env]),
    };
    hex::encode(Sha256::digest(canonical.to_string().as_bytes()))
}

#[derive(Debug, Clone)]
struct FailedStartEntry {
    failed_at: Instant,
    last_error: String,
}

#[derive(Default)]
struct PoolState {
    logical_to_fp: HashMap<String, String>,
    by_fingerprint: HashMap<String, Arc<LiveStdioProcess>>,
    failed_starts: HashMap<String, FailedStartEntry>,
}

/// Multiplexing pool of shared stdio MCP child processes keyed by canonical SHA-256 fingerprint.
#[derive(Default)]
pub struct StdioMcpPool {
    state: AsyncMutex<PoolState>,
}

impl StdioMcpPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures a live, handshaked process exists for `(logical_id, config)` and sends a JSON-RPC call.
    pub async fn call_jsonrpc(
        &self,
        logical_id: &str,
        config: &StdioMcpServerConfig,
        method: &str,
        params: Value,
    ) -> Result<Value, StdioMcpError> {
        let started = Instant::now();
        let logical_clean = logical_id.trim();
        let method_clean = method.trim();
        if logical_clean.is_empty() {
            return Err(StdioMcpError::InvalidConfig(
                "logical_id cannot be empty. Fix: pass the MCP server identifier (e.g. `github`)"
                    .to_string(),
            ));
        }
        if method_clean.is_empty() {
            return Err(StdioMcpError::InvalidConfig(
                "JSON-RPC method cannot be empty. Fix: pass a method such as `tools/list` or `tools/call`"
                    .to_string(),
            ));
        }
        let proc_handle = self.ensure_process(logical_clean, config).await?;
        let res = proc_handle
            .send_request(method_clean, params, config.rpc_timeout())
            .await;
        match &res {
            Ok(_) => tracing::debug!(
                server_id = %logical_clean,
                method = %method_clean,
                pid = proc_handle.pid.unwrap_or(0),
                phase = "mcp_stdio_rpc_complete",
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Stdio MCP JSON-RPC call completed"
            ),
            Err(err) => tracing::warn!(
                server_id = %logical_clean,
                method = %method_clean,
                pid = proc_handle.pid.unwrap_or(0),
                phase = "mcp_stdio_rpc_failed",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = match err {
                    StdioMcpError::RpcTimeout { .. } => "mcp_rpc_timeout",
                    StdioMcpError::RemoteJsonRpcError { .. } => "mcp_remote_jsonrpc_error",
                    _ => "mcp_rpc_failed",
                },
                error = %crate::engine::p0::bounded_diag_snippet(&err.to_string(), 300),
                "Stdio MCP JSON-RPC call failed"
            ),
        }
        res
    }

    /// Returns the number of currently live pooled child processes.
    pub async fn active_process_count(&self) -> usize {
        self.state.lock().await.by_fingerprint.len()
    }

    /// Returns captured stderr tail lines for a logical server, if running.
    pub async fn stderr_tail(&self, logical_id: &str) -> Vec<String> {
        let guard = self.state.lock().await;
        let Some(fp) = guard.logical_to_fp.get(logical_id) else {
            return Vec::new();
        };
        guard
            .by_fingerprint
            .get(fp)
            .map(|p| p.stderr_ring.lock().snapshot())
            .unwrap_or_default()
    }

    /// Shuts down and reaps the process mapped to `logical_id` if no other logical ID shares it.
    pub async fn shutdown_server(&self, logical_id: &str) {
        let to_kill = {
            let mut guard = self.state.lock().await;
            let Some(fp) = guard.logical_to_fp.remove(logical_id) else {
                return;
            };
            let still_referenced = guard.logical_to_fp.values().any(|other| other == &fp);
            if still_referenced {
                None
            } else {
                guard.by_fingerprint.remove(&fp)
            }
        };
        if let Some(proc_handle) = to_kill {
            proc_handle.terminate().await;
        }
    }

    /// Shuts down all pooled stdio MCP child processes cleanly.
    pub async fn shutdown_all(&self) {
        let all: Vec<Arc<LiveStdioProcess>> = {
            let mut guard = self.state.lock().await;
            guard.logical_to_fp.clear();
            guard.by_fingerprint.drain().map(|(_, p)| p).collect()
        };
        for proc_handle in all {
            proc_handle.terminate().await;
        }
    }

    async fn ensure_process(
        &self,
        logical_id: &str,
        config: &StdioMcpServerConfig,
    ) -> Result<Arc<LiveStdioProcess>, StdioMcpError> {
        config.validate()?;
        let fp = compute_server_fingerprint(config);
        let fp_short = fp[..fp.len().min(12)].to_string();

        let mut old_to_reap: Vec<Arc<LiveStdioProcess>> = Vec::new();
        {
            let mut guard = self.state.lock().await;

            // Check failed-start debounce cache.
            if let Some(failed) = guard.failed_starts.get(&fp) {
                let elapsed = failed.failed_at.elapsed();
                if elapsed < FAILED_START_WINDOW {
                    let retry_after_ms = (FAILED_START_WINDOW - elapsed).as_millis() as u64;
                    tracing::warn!(
                        server_id = %logical_id,
                        fingerprint_prefix = %fp_short,
                        retry_after_ms,
                        phase = "mcp_stdio_debounce",
                        error_code = "mcp_failed_start_debounced",
                        "Skipped spawning stdio MCP process during failed-start debounce window"
                    );
                    return Err(StdioMcpError::FailedStartDebounced {
                        logical_id: logical_id.to_string(),
                        retry_after_ms,
                        last_error: failed.last_error.clone(),
                    });
                }
                guard.failed_starts.remove(&fp);
            }

            // Reap previous process if this logical_id switched to a different fingerprint.
            if let Some(prev_fp) = guard.logical_to_fp.get(logical_id).cloned() {
                if prev_fp != fp {
                    guard
                        .logical_to_fp
                        .insert(logical_id.to_string(), fp.clone());
                    let still_used = guard.logical_to_fp.values().any(|v| v == &prev_fp);
                    if !still_used {
                        if let Some(old) = guard.by_fingerprint.remove(&prev_fp) {
                            old_to_reap.push(old);
                        }
                    }
                }
            }

            // Reuse existing live process sharing the exact same fingerprint.
            if let Some(existing) = guard.by_fingerprint.get(&fp).cloned() {
                if existing.is_alive() {
                    guard.logical_to_fp.insert(logical_id.to_string(), fp);
                    return Ok(existing);
                }
                if let Some(dead) = guard.by_fingerprint.remove(&fp) {
                    old_to_reap.push(dead);
                }
            }
        }

        for old in old_to_reap {
            old.terminate().await;
        }

        let spawn_started = Instant::now();
        match LiveStdioProcess::spawn_and_handshake(config).await {
            Ok(live) => {
                // Re-check under lock so concurrent spawns for the same fingerprint never leak an orphan.
                let (winner, redundant) = {
                    let mut guard = self.state.lock().await;
                    guard.failed_starts.remove(&fp);
                    guard
                        .logical_to_fp
                        .insert(logical_id.to_string(), fp.clone());
                    if let Some(existing) = guard.by_fingerprint.get(&fp).cloned() {
                        if existing.is_alive() {
                            (existing, Some(live))
                        } else {
                            let replaced = guard.by_fingerprint.insert(fp, Arc::clone(&live));
                            (live, replaced)
                        }
                    } else {
                        guard.by_fingerprint.insert(fp, Arc::clone(&live));
                        (live, None)
                    }
                };
                if let Some(extra) = redundant {
                    extra.terminate().await;
                }
                tracing::info!(
                    server_id = %logical_id,
                    fingerprint_prefix = %fp_short,
                    command = %config.command,
                    pid = winner.pid.unwrap_or(0),
                    phase = "mcp_stdio_spawned",
                    elapsed_ms = spawn_started.elapsed().as_millis() as u64,
                    "Stdio MCP server process ready"
                );
                Ok(winner)
            }
            Err(err) => {
                let safe_err = crate::engine::p0::bounded_diag_snippet(&err.to_string(), 512);
                tracing::error!(
                    server_id = %logical_id,
                    fingerprint_prefix = %fp_short,
                    command = %config.command,
                    phase = "mcp_stdio_spawn_failed",
                    elapsed_ms = spawn_started.elapsed().as_millis() as u64,
                    error_code = "mcp_spawn_failed",
                    error = %safe_err,
                    "Stdio MCP server spawn/handshake failed; entering debounce window"
                );
                let mut guard = self.state.lock().await;
                guard.failed_starts.insert(
                    fp,
                    FailedStartEntry {
                        failed_at: Instant::now(),
                        last_error: safe_err,
                    },
                );
                Err(err)
            }
        }
    }
}

#[cfg(test)]
#[path = "stdio_pool_tests.rs"]
mod tests;
