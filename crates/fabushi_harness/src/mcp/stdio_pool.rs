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

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

/// Standard MCP protocol version advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Default per-RPC timeout.
pub const DEFAULT_MCP_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Failed-start debounce window (10 seconds).
pub const FAILED_START_WINDOW: Duration = Duration::from_secs(10);

const STDERR_RING_MAX_LINES: usize = 64;
const STDERR_RING_MAX_BYTES: usize = 16 * 1024;
const MAX_JSONRPC_LINE_BYTES: usize = 4 * 1024 * 1024;

const BLOCKED_INHERITED_PREFIXES: &[&str] = &["ORCA_", "FABUSHI_", "GPUI_TELEGRAM_", "GPUI_TG_"];
const SAFE_BASELINE_ENV_KEYS: &[&str] = &[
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
                "command cannot be empty".to_string(),
            ));
        }
        for key in self.env.keys() {
            let valid = !key.is_empty()
                && !key.starts_with(|c: char| c.is_ascii_digit())
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid {
                return Err(StdioMcpError::InvalidConfig(format!(
                    "invalid POSIX environment variable name `{key}`"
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

/// Bounded diagnostic ring buffer capturing child `stderr` (up to 64 lines / 16 KiB).
#[derive(Debug, Default)]
pub struct StderrRingBuffer {
    lines: VecDeque<String>,
    total_bytes: usize,
}

impl StderrRingBuffer {
    pub fn push_line(&mut self, raw: &str) {
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return;
        }
        let line = if trimmed.len() > 1024 {
            let safe = crate::atomic_io::truncate_utf8_bytes(trimmed, 1024);
            format!("{safe}...[truncated]")
        } else {
            trimmed.to_string()
        };
        self.total_bytes += line.len();
        self.lines.push_back(line);
        while self.lines.len() > STDERR_RING_MAX_LINES || self.total_bytes > STDERR_RING_MAX_BYTES {
            if let Some(evicted) = self.lines.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
            } else {
                break;
            }
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.lines.iter().cloned().collect()
    }

    pub fn format_error_suffix(&self) -> String {
        if self.lines.is_empty() {
            String::new()
        } else {
            let tail = self.lines.iter().cloned().collect::<Vec<_>>().join(" | ");
            format!(" [stderr: {tail}]")
        }
    }
}

struct LiveStdioProcess {
    pid: Option<u32>,
    writer_tx: mpsc::Sender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, StdioMcpError>>>>>,
    stderr_ring: Arc<Mutex<StderrRingBuffer>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    child: AsyncMutex<Child>,
    _isolated_home: tempfile::TempDir,
}

impl LiveStdioProcess {
    async fn spawn_and_handshake(
        config: &StdioMcpServerConfig,
    ) -> Result<Arc<Self>, StdioMcpError> {
        let isolated_home = tempfile::Builder::new()
            .prefix("fabushi-mcp-home-")
            .tempdir()
            .map_err(|e| StdioMcpError::SpawnFailed {
                command: config.command.clone(),
                reason: format!("failed creating isolated HOME: {e}"),
            })?;

        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();

        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        }

        for key in SAFE_BASELINE_ENV_KEYS {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        cmd.env("HOME", isolated_home.path());
        for (key, val) in &config.env {
            let blocked = BLOCKED_INHERITED_PREFIXES
                .iter()
                .any(|p| key.to_ascii_uppercase().starts_with(p));
            if !blocked {
                cmd.env(key, val);
            }
        }

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|e| StdioMcpError::SpawnFailed {
            command: config.command.clone(),
            reason: e.to_string(),
        })?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| StdioMcpError::SpawnFailed {
                command: config.command.clone(),
                reason: "child stdin pipe unavailable".to_string(),
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| StdioMcpError::SpawnFailed {
                command: config.command.clone(),
                reason: "child stdout pipe unavailable".to_string(),
            })?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| StdioMcpError::SpawnFailed {
                command: config.command.clone(),
                reason: "child stderr pipe unavailable".to_string(),
            })?;

        let (writer_tx, mut writer_rx) = mpsc::channel::<String>(128);
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, StdioMcpError>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stderr_ring = Arc::new(Mutex::new(StderrRingBuffer::default()));
        let alive = Arc::new(AtomicBool::new(true));

        // Writer task
        let writer_alive = Arc::clone(&alive);
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = writer_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
            writer_alive.store(false, Ordering::SeqCst);
        });

        // Stderr true byte-bounded ring reader task (never allocates unbounded line buffers).
        let stderr_ring_c = Arc::clone(&stderr_ring);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            loop {
                match crate::mcp::read_line_bounded_or_discard(&mut reader, 2048).await {
                    Ok(Some((bytes, _))) => {
                        let line = String::from_utf8_lossy(&bytes);
                        stderr_ring_c.lock().push_line(&line);
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        });

        // Stdout true byte-bounded JSON-RPC dispatcher task (enforces MAX_JSONRPC_LINE_BYTES before alloc).
        let pending_c = Arc::clone(&pending);
        let stderr_for_eof = Arc::clone(&stderr_ring);
        let reader_alive = Arc::clone(&alive);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                match crate::mcp::read_line_bounded_or_discard(&mut reader, MAX_JSONRPC_LINE_BYTES)
                    .await
                {
                    Ok(None) | Err(_) => break,
                    Ok(Some((buf, overflowed))) => {
                        if overflowed {
                            continue;
                        }
                        let Ok(text) = std::str::from_utf8(&buf) else {
                            continue;
                        };
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        let Some(id) = msg.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        if let Some(tx) = pending_c.lock().remove(&id) {
                            if let Some(err_obj) = msg.get("error") {
                                let code = err_obj
                                    .get("code")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(-32000);
                                let message = err_obj
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown JSON-RPC error")
                                    .to_string();
                                let _ = tx
                                    .send(Err(StdioMcpError::RemoteJsonRpcError { code, message }));
                            } else {
                                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(Ok(result));
                            }
                        }
                    }
                }
            }
            reader_alive.store(false, Ordering::SeqCst);
            let suffix = stderr_for_eof.lock().format_error_suffix();
            let drained: Vec<_> = pending_c.lock().drain().collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(StdioMcpError::RpcFailed {
                    method: "rpc".to_string(),
                    reason: "MCP server closed stdout unexpectedly".to_string(),
                    stderr_suffix: suffix.clone(),
                }));
            }
        });

        let proc_handle = Arc::new(Self {
            pid,
            writer_tx,
            pending,
            stderr_ring,
            next_id: AtomicU64::new(1),
            alive,
            child: AsyncMutex::new(child),
            _isolated_home: isolated_home,
        });

        if config.require_handshake {
            let init_params = json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "fabushi_harness",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            });
            if let Err(err) = proc_handle
                .send_request("initialize", init_params, config.rpc_timeout())
                .await
            {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let suffix = proc_handle.stderr_ring.lock().format_error_suffix();
                proc_handle.terminate().await;
                return Err(StdioMcpError::HandshakeFailed {
                    reason: err.to_string(),
                    stderr_suffix: suffix,
                });
            }
            proc_handle
                .send_notification("notifications/initialized", json!({}))
                .await?;
        }

        Ok(proc_handle)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<(), StdioMcpError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        })
        .to_string();
        self.writer_tx
            .send(payload)
            .await
            .map_err(|_| StdioMcpError::RpcFailed {
                method: method.to_string(),
                reason: "MCP server stdin closed".to_string(),
                stderr_suffix: self.stderr_ring.lock().format_error_suffix(),
            })
    }

    async fn send_request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, StdioMcpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();

        if self.writer_tx.send(payload).await.is_err() {
            self.pending.lock().remove(&id);
            return Err(StdioMcpError::RpcFailed {
                method: method.to_string(),
                reason: "MCP server stdin closed".to_string(),
                stderr_suffix: self.stderr_ring.lock().format_error_suffix(),
            });
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(StdioMcpError::RpcFailed {
                method: method.to_string(),
                reason: "MCP response channel dropped".to_string(),
                stderr_suffix: self.stderr_ring.lock().format_error_suffix(),
            }),
            Err(_) => {
                self.pending.lock().remove(&id);
                Err(StdioMcpError::RpcTimeout {
                    method: method.to_string(),
                    timeout_ms: timeout.as_millis() as u64,
                    stderr_suffix: self.stderr_ring.lock().format_error_suffix(),
                })
            }
        }
    }

    async fn terminate(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(pid) = self.pid {
            kill_process_group(pid, false);
        }
        let mut child = self.child.lock().await;
        if tokio::time::timeout(Duration::from_millis(120), child.wait())
            .await
            .is_err()
        {
            if let Some(pid) = self.pid {
                kill_process_group(pid, true);
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(200), child.wait()).await;
        }
    }
}

impl Drop for LiveStdioProcess {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_process_group(pid, true);
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32, force: bool) {
    if pid == 0 {
        return;
    }
    let pgid = pid as libc::pid_t;
    if pgid > 0 {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        // SAFETY: child was spawned with `process_group(0)`.
        unsafe {
            let _ = libc::killpg(pgid, sig);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32, _force: bool) {}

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
        let proc_handle = self.ensure_process(logical_id, config).await?;
        proc_handle
            .send_request(method, params, config.rpc_timeout())
            .await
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

        let mut old_to_reap: Option<Arc<LiveStdioProcess>> = None;
        {
            let mut guard = self.state.lock().await;

            // Check failed-start debounce cache.
            if let Some(failed) = guard.failed_starts.get(&fp) {
                let elapsed = failed.failed_at.elapsed();
                if elapsed < FAILED_START_WINDOW {
                    return Err(StdioMcpError::FailedStartDebounced {
                        logical_id: logical_id.to_string(),
                        retry_after_ms: (FAILED_START_WINDOW - elapsed).as_millis() as u64,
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
                        old_to_reap = guard.by_fingerprint.remove(&prev_fp);
                    }
                }
            }

            // Reuse existing live process sharing the exact same fingerprint.
            if let Some(existing) = guard.by_fingerprint.get(&fp).cloned() {
                if existing.is_alive() {
                    guard.logical_to_fp.insert(logical_id.to_string(), fp);
                    return Ok(existing);
                }
                old_to_reap = guard.by_fingerprint.remove(&fp);
            }
        }

        if let Some(old) = old_to_reap {
            old.terminate().await;
        }

        match LiveStdioProcess::spawn_and_handshake(config).await {
            Ok(live) => {
                let mut guard = self.state.lock().await;
                guard.failed_starts.remove(&fp);
                guard
                    .logical_to_fp
                    .insert(logical_id.to_string(), fp.clone());
                guard.by_fingerprint.insert(fp, Arc::clone(&live));
                Ok(live)
            }
            Err(err) => {
                let mut guard = self.state.lock().await;
                guard.failed_starts.insert(
                    fp,
                    FailedStartEntry {
                        failed_at: Instant::now(),
                        last_error: err.to_string(),
                    },
                );
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_fingerprint_is_deterministic_across_env_insertion_orders() {
        let mut cfg_a = StdioMcpServerConfig::new("node", ["server.js"]);
        cfg_a.env.insert("B".into(), "2".into());
        cfg_a.env.insert("A".into(), "1".into());

        let mut cfg_b = StdioMcpServerConfig::new("node", ["server.js"]);
        cfg_b.env.insert("A".into(), "1".into());
        cfg_b.env.insert("B".into(), "2".into());

        assert_eq!(
            compute_server_fingerprint(&cfg_a),
            compute_server_fingerprint(&cfg_b)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_pool_performs_mcp_handshake_deduplicates_and_captures_stderr() {
        let pool = StdioMcpPool::new();
        // Minimal POSIX shell JSON-RPC mock implementing `initialize`, `notifications/initialized`,
        // and `tools/list`, while emitting a diagnostic line on stderr.
        let mock_script = r#"
echo "mock-mcp-boot-diag" >&2
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"demo_ping"}]}}\n' "$id"
      ;;
  esac
done
"#;
        let cfg = StdioMcpServerConfig::new("/bin/sh", ["-c", mock_script]);

        let resp1 = pool
            .call_jsonrpc("srv-a", &cfg, "tools/list", json!({}))
            .await
            .expect("first tools/list");
        assert_eq!(resp1["tools"][0]["name"], "demo_ping");

        // Second logical ID with identical config deduplicates onto the exact same child process.
        let resp2 = pool
            .call_jsonrpc("srv-b", &cfg, "tools/list", json!({}))
            .await
            .expect("dedup tools/list");
        assert_eq!(resp2["tools"][0]["name"], "demo_ping");
        assert_eq!(pool.active_process_count().await, 1);

        tokio::time::sleep(Duration::from_millis(30)).await;
        let stderr = pool.stderr_tail("srv-a").await;
        assert!(stderr.iter().any(|l| l.contains("mock-mcp-boot-diag")));

        pool.shutdown_all().await;
        assert_eq!(pool.active_process_count().await, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_pool_attaches_stderr_on_crash_and_debounces_failed_start() {
        let pool = StdioMcpPool::new();
        let crash_cfg =
            StdioMcpServerConfig::new("/bin/sh", ["-c", "echo 'fatal-boot-boom' >&2; exit 2"]);

        let err1 = pool
            .call_jsonrpc("bad-srv", &crash_cfg, "tools/list", json!({}))
            .await
            .expect_err("crash must fail handshake");
        assert!(err1.to_string().contains("fatal-boot-boom"));

        // Immediate retry hits 10s failed-start debounce cache.
        let err2 = pool
            .call_jsonrpc("bad-srv", &crash_cfg, "tools/list", json!({}))
            .await
            .expect_err("second call debounced");
        assert!(matches!(err2, StdioMcpError::FailedStartDebounced { .. }));
    }
}
