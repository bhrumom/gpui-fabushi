//! Managed stdio MCP child process wrapper (`LiveStdioProcess`) and bounded stderr ring buffer.

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::stdio_pool::{
    BLOCKED_INHERITED_PREFIXES, MAX_JSONRPC_LINE_BYTES, MCP_PROTOCOL_VERSION,
    SAFE_BASELINE_ENV_KEYS, STDERR_RING_MAX_BYTES, STDERR_RING_MAX_LINES, StdioMcpError,
    StdioMcpServerConfig,
};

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
        let redacted = crate::engine::p0::redact_sensitive_text(trimmed);
        let line = if redacted.len() > 1024 {
            let safe = crate::atomic_io::truncate_utf8_bytes(&redacted, 1024);
            format!("{safe}...[truncated]")
        } else {
            redacted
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

pub(super) struct LiveStdioProcess {
    pub(super) pid: Option<u32>,
    writer_tx: mpsc::Sender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, StdioMcpError>>>>>,
    pub(super) stderr_ring: Arc<Mutex<StderrRingBuffer>>,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    child: AsyncMutex<Child>,
    _isolated_home: tempfile::TempDir,
}

impl LiveStdioProcess {
    pub(super) async fn spawn_and_handshake(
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

        let pending_c = Arc::clone(&pending);
        let stderr_for_eof = Arc::clone(&stderr_ring);
        let reader_alive = Arc::clone(&alive);
        let reader_cmd = config.command.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                match crate::mcp::read_line_bounded_or_discard(&mut reader, MAX_JSONRPC_LINE_BYTES)
                    .await
                {
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(
                            command = %reader_cmd,
                            pid = pid.unwrap_or(0),
                            phase = "mcp_stdio_stdout_read",
                            error_code = "mcp_stdout_io_error",
                            error = %err,
                            "Stdio MCP stdout reader hit I/O error"
                        );
                        break;
                    }
                    Ok(Some((buf, overflowed))) => {
                        if overflowed {
                            tracing::warn!(
                                command = %reader_cmd,
                                pid = pid.unwrap_or(0),
                                max_bytes = MAX_JSONRPC_LINE_BYTES,
                                phase = "mcp_stdio_stdout_read",
                                error_code = "mcp_jsonrpc_frame_too_large",
                                "Discarded oversized JSON-RPC frame from stdio MCP server"
                            );
                            continue;
                        }
                        let Ok(text) = std::str::from_utf8(&buf) else {
                            tracing::warn!(
                                command = %reader_cmd,
                                pid = pid.unwrap_or(0),
                                phase = "mcp_stdio_stdout_read",
                                error_code = "mcp_stdout_invalid_utf8",
                                "Skipped non-UTF-8 line on stdio MCP stdout"
                            );
                            continue;
                        };
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                            tracing::debug!(
                                command = %reader_cmd,
                                pid = pid.unwrap_or(0),
                                phase = "mcp_stdio_stdout_read",
                                snippet = %crate::engine::p0::bounded_diag_snippet(trimmed, 120),
                                "Ignored non-JSON stdout line from stdio MCP server"
                            );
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
                                let message = crate::engine::p0::bounded_diag_snippet(
                                    err_obj
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("unknown JSON-RPC error"),
                                    512,
                                );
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
            if !drained.is_empty() {
                tracing::warn!(
                    command = %reader_cmd,
                    pid = pid.unwrap_or(0),
                    aborted_rpcs = drained.len(),
                    phase = "mcp_stdio_stdout_eof",
                    error_code = "mcp_stdout_closed_unexpectedly",
                    "Stdio MCP server closed stdout with pending in-flight RPCs"
                );
            }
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

    pub(super) fn is_alive(&self) -> bool {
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

    pub(super) async fn send_request(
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

    pub(super) async fn terminate(&self) {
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
