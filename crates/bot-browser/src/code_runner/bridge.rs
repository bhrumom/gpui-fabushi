//! Node.js subprocess lifecycle, Unix process-group cleanup, bounded streaming NDJSON framing,
//! concurrent `Promise.all` RPC multiplexing, `HardStopQuarantine`, and round-end status assembly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

use super::dispatch::{
    BorrowedSpaceState, DispatchHost, RoundSharedState, RpcDispatchReply, dispatch_rpc_method,
    record_touched_space,
};
use super::runtime_js::EMBEDDED_CODE_RUNNER_JS;
use super::{
    BrowserCodeHost, BrowserCodeRequest, BrowserCodeResult, BrowserCodeRunner,
    CodeRunnerProcessTracker, DEFAULT_CODE_RUNNER_TIMEOUT_MS, MAX_CODE_RUNNER_OUTPUT_BYTES,
    MAX_CODE_RUNNER_RPC_CALLS, MAX_CODE_RUNNER_RPC_LINE_BYTES, MAX_CODE_RUNNER_SCRIPT_BYTES,
    MAX_CODE_RUNNER_TIMEOUT_MS,
};
use crate::backend::BrowserSessionBackend;
use crate::browser_run::{BrowserRunGuard, QuarantineOutput};
use crate::host_facts::HostFactsCollector;
use crate::round_status::{
    RoundSpaceState, RoundSpaceStatus, RoundStatusPage, format_unhandled_page_notices,
};
use crate::types::BotBrowserError;

const MAX_STDERR_BYTES: usize = 32 * 1024;
const ROUND_STATUS_REFRESH_TIMEOUT_MS: u64 = 1_500;

static NODE_PERMISSION_SUPPORT: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();

pub(crate) fn kill_process_group_pid(pid: u32) {
    #[cfg(unix)]
    if let Ok(pgid) = libc::pid_t::try_from(pid) {
        if pgid > 0 {
            // SAFETY: sends SIGKILL to our dedicated child process group created via `process_group(0)`.
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

struct ChildProcessGroupGuard {
    child: Option<Child>,
    pid: Option<u32>,
    tracker: Option<Arc<CodeRunnerProcessTracker>>,
}

impl ChildProcessGroupGuard {
    fn new(child: Child, tracker: Option<Arc<CodeRunnerProcessTracker>>) -> Self {
        let pid = child.id();
        if let (Some(p), Some(tr)) = (pid, tracker.as_ref()) {
            tr.register(p);
        }
        Self {
            child: Some(child),
            pid,
            tracker,
        }
    }

    fn kill_now(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_process_group_pid(pid);
            if let Some(ref tr) = self.tracker {
                tr.unregister(pid);
            }
        }
        if let Some(ref mut ch) = self.child {
            let _ = ch.start_kill();
        }
    }

    async fn finish_or_kill(mut self) {
        if let Some(mut ch) = self.child.take() {
            let exited = tokio::time::timeout(Duration::from_millis(250), ch.wait())
                .await
                .is_ok();
            if !exited {
                if let Some(pid) = self.pid.take() {
                    kill_process_group_pid(pid);
                    if let Some(ref tr) = self.tracker {
                        tr.unregister(pid);
                    }
                }
                let _ = ch.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(250), ch.wait()).await;
            } else if let Some(pid) = self.pid.take() {
                if let Some(ref tr) = self.tracker {
                    tr.unregister(pid);
                }
            }
        }
    }
}

impl Drop for ChildProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

pub(crate) async fn run_code_on_borrowed_backend(
    runner: &BrowserCodeRunner,
    backend: &dyn BrowserSessionBackend,
    request: &BrowserCodeRequest,
    guard: &dyn BrowserRunGuard,
) -> Result<BrowserCodeResult, BotBrowserError> {
    let space_id = request.space_id.unwrap_or(1);
    let space_name = request
        .space_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let tab_label = request
        .tab_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("p1");

    let host = DispatchHost::Borrowed {
        backend,
        sandbox: runner.sandbox.clone(),
        host_facts: runner.host_facts.clone(),
        spaces: Mutex::new(BorrowedSpaceState::new(space_id, space_name, tab_label)),
    };
    execute_internal(runner, &host, request, guard).await
}

pub(crate) async fn run_code_on_host(
    runner: &BrowserCodeRunner,
    host: &dyn BrowserCodeHost,
    request: &BrowserCodeRequest,
    guard: &dyn BrowserRunGuard,
) -> Result<BrowserCodeResult, BotBrowserError> {
    let wrapped = DispatchHost::Owned(host);
    execute_internal(runner, &wrapped, request, guard).await
}

async fn execute_internal(
    runner: &BrowserCodeRunner,
    host: &DispatchHost<'_>,
    request: &BrowserCodeRequest,
    guard: &dyn BrowserRunGuard,
) -> Result<BrowserCodeResult, BotBrowserError> {
    let started = Instant::now();
    let trimmed_code = request.code.trim();
    if trimmed_code.is_empty() {
        return Err(BotBrowserError::ScriptValidation(
            "browser_code requires a non-empty JavaScript snippet".to_string(),
        ));
    }
    if request.code.len() > MAX_CODE_RUNNER_SCRIPT_BYTES {
        return Err(BotBrowserError::ScriptValidation(format!(
            "browser_code script size ({} bytes) exceeds limit ({MAX_CODE_RUNNER_SCRIPT_BYTES} bytes)",
            request.code.len()
        )));
    }

    let node_bin = resolve_node_binary(runner.node_binary.as_deref())?;
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(DEFAULT_CODE_RUNNER_TIMEOUT_MS)
        .clamp(500, MAX_CODE_RUNNER_TIMEOUT_MS);
    let max_rpc_calls = request
        .max_rpc_calls
        .unwrap_or(MAX_CODE_RUNNER_RPC_CALLS)
        .clamp(1, MAX_CODE_RUNNER_RPC_CALLS);

    let default_space = match host {
        DispatchHost::Owned(h) => {
            h.default_space(request.space_id, request.space_name.as_deref())
                .await?
        }
        DispatchHost::Borrowed {
            backend, spaces, ..
        } => {
            let title = backend.page_title().await.unwrap_or_default();
            let space_id = request.space_id.unwrap_or(1);
            let mut st = spaces.lock();
            let info = st.spaces.get_mut(&space_id).expect("default space exists");
            for p in &mut info.pages {
                if p.title.is_empty() {
                    p.title = title.clone();
                }
            }
            info.clone()
        }
    };
    let default_page = request
        .tab_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("p1")
        .to_string();

    let session_id = request
        .session_id
        .as_deref()
        .unwrap_or("browser_code_session");
    let shared = Mutex::new(RoundSharedState::new(session_id, request.record_trace));
    record_touched_space(&shared, &default_space, false);

    let mut cmd = Command::new(&node_bin);
    cmd.env_clear();
    apply_minimal_node_env(&mut cmd);
    if node_supports_permission_flag(&node_bin) {
        cmd.arg("--permission");
    }
    cmd.arg("--no-warnings")
        .arg("--max-old-space-size=256")
        .arg("--input-type=module")
        .arg("-e")
        .arg(EMBEDDED_CODE_RUNNER_JS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            BotBrowserError::Unavailable(format!(
                "Node.js runtime not found at '{}'; install Node.js 20+ to use browser_code.",
                node_bin.display()
            ))
        } else {
            BotBrowserError::SidecarStartFailed(format!(
                "failed to spawn Node.js code runner '{}': {err}",
                node_bin.display()
            ))
        }
    })?;

    let mut stdin = child.stdin.take().ok_or_else(|| {
        BotBrowserError::SidecarStartFailed("code runner missing stdin pipe".to_string())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        BotBrowserError::SidecarStartFailed("code runner missing stdout pipe".to_string())
    })?;
    let stderr = child.stderr.take();
    let mut proc_guard = ChildProcessGroupGuard::new(child, runner.process_tracker.clone());

    let stderr_task = tokio::spawn(async move {
        match stderr {
            Some(err_pipe) => read_bounded_bytes(err_pipe, MAX_STDERR_BYTES).await,
            None => Vec::new(),
        }
    });

    // Send initial `init` message containing user code and default space metadata.
    let init_frame = json!({
        "type": "init",
        "code": request.code,
        "defaultSpace": default_space,
        "defaultPage": default_page,
    });
    let mut init_line = serde_json::to_string(&init_frame)
        .map_err(|e| BotBrowserError::ScriptValidation(format!("init serialization failed: {e}")))?;
    init_line.push('\n');
    stdin
        .write_all(init_line.as_bytes())
        .await
        .map_err(|e| BotBrowserError::Io(format!("failed writing init frame to code runner: {e}")))?;
    stdin
        .flush()
        .await
        .map_err(|e| BotBrowserError::Io(format!("failed flushing init frame: {e}")))?;

    let mut stdout_reader = BufReader::new(stdout);
    let mut done_ok = false;
    let mut done_error: Option<String> = None;
    let mut return_value: Option<Value> = None;
    let mut timed_out = false;

    let loop_res = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        run_rpc_event_loop(
            &mut stdout_reader,
            &mut stdin,
            host,
            guard,
            &shared,
            max_rpc_calls,
            &mut done_ok,
            &mut done_error,
            &mut return_value,
        ),
    )
    .await;

    match loop_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            if done_error.is_none() {
                done_error = Some(err.to_string());
            }
        }
        Err(_) => {
            timed_out = true;
            proc_guard.kill_now();
        }
    }

    drop(stdin);
    proc_guard.finish_or_kill().await;
    let stderr_bytes = stderr_task.await.unwrap_or_default();

    if timed_out {
        return Err(BotBrowserError::SidecarTimeout {
            method: "browser_code".to_string(),
            timeout_ms,
        });
    }

    let is_hard_stopped = shared.lock().quarantine.is_hard_stopped();
    if !is_hard_stopped {
        refresh_round_status_for_host(host, &shared).await;
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    let facts_snapshot = host_facts_from_dispatch(host, runner.host_facts.as_ref())
        .map(|f| f.snapshot());

    let mut st = shared.into_inner();
    match st.quarantine.into_output() {
        QuarantineOutput::HardStopped(hs) => Ok(BrowserCodeResult {
            ok: false,
            duration_ms,
            rpc_calls: st.rpc_calls,
            output_lines: Vec::new(),
            output: hs.guidance.clone(),
            return_value: None,
            round_status_line: None,
            hard_stop: Some(hs),
            receipts: Vec::new(),
            final_snapshot: None,
            final_screenshot_png_base64: None,
            recorded_trace: None,
            host_facts: facts_snapshot,
            error: None,
        }),
        QuarantineOutput::Completed { receipts, .. } => {
            if !done_ok && done_error.is_none() {
                let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
                done_error = Some(if stderr_text.is_empty() {
                    "browser_code subprocess exited before reporting completion".to_string()
                } else {
                    stderr_text
                });
            }
            let formatted_status = st.tracker.format_consuming_notices();
            let round_status_line = (!formatted_status.line.is_empty())
                .then(|| formatted_status.line.clone());

            let mut full_output = String::new();
            for line in &st.output_lines {
                full_output.push_str(line);
                full_output.push('\n');
            }
            if !formatted_status.remaining_notices.is_empty() {
                full_output.push_str(&format_unhandled_page_notices(
                    &formatted_status.remaining_notices,
                ));
            }
            if let Some(ref status_line) = round_status_line {
                full_output.push_str(status_line);
                full_output.push('\n');
            }

            if let Some(ref mut tr) = st.trace {
                tr.mark_completed();
            }

            Ok(BrowserCodeResult {
                ok: done_ok && done_error.is_none(),
                duration_ms,
                rpc_calls: st.rpc_calls,
                output_lines: st.output_lines,
                output: full_output.trim_end_matches('\n').to_string(),
                return_value,
                round_status_line,
                hard_stop: None,
                receipts,
                final_snapshot: st.last_snapshot,
                final_screenshot_png_base64: st.last_screenshot_b64,
                recorded_trace: if done_ok && done_error.is_none() {
                    st.trace
                } else {
                    None
                },
                host_facts: facts_snapshot,
                error: done_error,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_rpc_event_loop<R: AsyncRead + Unpin>(
    stdout_reader: &mut BufReader<R>,
    stdin: &mut tokio::process::ChildStdin,
    host: &DispatchHost<'_>,
    guard: &dyn BrowserRunGuard,
    shared: &Mutex<RoundSharedState>,
    max_rpc_calls: usize,
    done_ok: &mut bool,
    done_error: &mut Option<String>,
    return_value: &mut Option<Value>,
) -> Result<(), BotBrowserError> {
    let mut in_flight = FuturesUnordered::new();
    let mut stdout_eof = false;

    loop {
        tokio::select! {
            line_res = read_bounded_line(stdout_reader, MAX_CODE_RUNNER_RPC_LINE_BYTES), if !stdout_eof => {
                match line_res? {
                    None => {
                        stdout_eof = true;
                        if in_flight.is_empty() {
                            break;
                        }
                    }
                    Some(raw_bytes) => {
                        let line = String::from_utf8_lossy(&raw_bytes);
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        match frame.get("type").and_then(Value::as_str).unwrap_or("") {
                            "log" => {
                                let level = frame.get("level").and_then(Value::as_str).unwrap_or("log");
                                let text = frame.get("text").and_then(Value::as_str).unwrap_or("");
                                let formatted = match level {
                                    "warn" => format!("[warn] {text}"),
                                    "error" => format!("[error] {text}"),
                                    _ => text.to_string(),
                                };
                                let mut st = shared.lock();
                                if !st.quarantine.is_hard_stopped()
                                    && st.output_bytes.saturating_add(formatted.len()) <= MAX_CODE_RUNNER_OUTPUT_BYTES
                                {
                                    st.output_bytes += formatted.len();
                                    st.quarantine.push_log(formatted.clone());
                                    st.output_lines.push(formatted);
                                }
                            }
                            "rpc_req" => {
                                let id = frame.get("id").and_then(Value::as_u64).unwrap_or(0);
                                let method = frame
                                    .get("method")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let params = frame
                                    .get("params")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                in_flight.push(async move {
                                    let reply = dispatch_rpc_method(
                                        host,
                                        guard,
                                        shared,
                                        max_rpc_calls,
                                        &method,
                                        &params,
                                    )
                                    .await;
                                    (id, reply)
                                });
                            }
                            "done" => {
                                *done_ok = frame.get("ok").and_then(Value::as_bool).unwrap_or(false);
                                if let Some(val) = frame.get("returnValue").filter(|v| !v.is_null()) {
                                    *return_value = Some(val.clone());
                                }
                                if let Some(err) = frame.get("error").and_then(Value::as_str) {
                                    *done_error = Some(err.to_string());
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
            Some((id, reply)) = in_flight.next(), if !in_flight.is_empty() => {
                let (res_frame, is_hard_stop) = match reply {
                    RpcDispatchReply::Ok(val) => (
                        json!({ "type": "rpc_res", "id": id, "ok": true, "result": val }),
                        false,
                    ),
                    RpcDispatchReply::Err { code, message, hard_stop } => (
                        json!({
                            "type": "rpc_res",
                            "id": id,
                            "ok": false,
                            "error": {
                                "code": code,
                                "message": message,
                                "guidance": message,
                                "hardStop": hard_stop,
                            }
                        }),
                        hard_stop,
                    ),
                };
                if let Ok(mut encoded) = serde_json::to_string(&res_frame) {
                    encoded.push('\n');
                    let _ = stdin.write_all(encoded.as_bytes()).await;
                    let _ = stdin.flush().await;
                }
                if is_hard_stop {
                    let abort_line = "{\"type\":\"abort\",\"hardStop\":true,\"code\":\"HARD_STOP\"}\n";
                    let _ = stdin.write_all(abort_line.as_bytes()).await;
                    let _ = stdin.flush().await;
                    break;
                }
                if stdout_eof && in_flight.is_empty() {
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn refresh_round_status_for_host(
    host: &DispatchHost<'_>,
    shared: &Mutex<RoundSharedState>,
) {
    let space_ids = shared.lock().tracker.touched_space_ids();
    if space_ids.is_empty() {
        return;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ROUND_STATUS_REFRESH_TIMEOUT_MS);
    for space_id in space_ids {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            shared
                .lock()
                .tracker
                .record_refresh_failure(space_id, "round status deadline reached");
            continue;
        }
        let rem = deadline.saturating_duration_since(now);
        match host {
            DispatchHost::Owned(h) => {
                match tokio::time::timeout(rem, h.refresh_space_status(space_id)).await {
                    Ok(Ok(status)) => shared.lock().tracker.record_space_status(space_id, status),
                    Ok(Err(_)) => shared
                        .lock()
                        .tracker
                        .record_refresh_failure(space_id, "status check failed"),
                    Err(_) => shared
                        .lock()
                        .tracker
                        .record_refresh_failure(space_id, "round status deadline reached"),
                }
            }
            DispatchHost::Borrowed {
                backend, spaces, ..
            } => {
                let title = tokio::time::timeout(rem, backend.page_title())
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                let maybe_status = {
                    let guard = spaces.lock();
                    guard.spaces.get(&space_id).map(|info| {
                        let pages = matches!(
                            info.state,
                            RoundSpaceState::Ready | RoundSpaceState::Finished
                        )
                        .then(|| {
                            info.pages
                                .iter()
                                .map(|p| RoundStatusPage {
                                    label: p.label.clone(),
                                    title: if title.is_empty() {
                                        p.title.clone()
                                    } else {
                                        title.clone()
                                    },
                                    target_id: p.target_id.clone(),
                                    opened_by: p.opened_by,
                                    created_in_task: p.created_in_task,
                                })
                                .collect()
                        });
                        RoundSpaceStatus {
                            state: info.state,
                            pages,
                            created_by_user: info.created_by_user,
                        }
                    })
                };
                if let Some(status) = maybe_status {
                    shared.lock().tracker.record_space_status(space_id, status);
                }
            }
        }
    }
}

fn host_facts_from_dispatch(
    host: &DispatchHost<'_>,
    runner_facts: Option<&Arc<HostFactsCollector>>,
) -> Option<Arc<HostFactsCollector>> {
    match host {
        DispatchHost::Owned(h) => h.host_facts().or_else(|| runner_facts.cloned()),
        DispatchHost::Borrowed { host_facts, .. } => {
            host_facts.clone().or_else(|| runner_facts.cloned())
        }
    }
}

/// True streaming bounded line reader (never calls unbounded `read_line`/`read_until`).
async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, BotBrowserError> {
    let mut out = Vec::new();
    loop {
        let buf = reader
            .fill_buf()
            .await
            .map_err(|e| BotBrowserError::Io(format!("code runner stdout read failed: {e}")))?;
        if buf.is_empty() {
            return Ok((!out.is_empty()).then_some(out));
        }
        if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
            if out.len().saturating_add(nl_pos) > max_bytes {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "code runner RPC line exceeded bounded limit ({max_bytes} bytes)"
                )));
            }
            out.extend_from_slice(&buf[..nl_pos]);
            reader.consume(nl_pos + 1);
            return Ok(Some(out));
        }
        if out.len().saturating_add(buf.len()) > max_bytes {
            return Err(BotBrowserError::ScriptReplay(format!(
                "code runner RPC line exceeded bounded limit ({max_bytes} bytes)"
            )));
        }
        let len = buf.len();
        out.extend_from_slice(buf);
        reader.consume(len);
    }
}

async fn read_bounded_bytes<R: AsyncRead + Unpin>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    let mut scratch = [0u8; 4096];
    loop {
        match reader.read(&mut scratch).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&scratch[..n.min(remaining)]);
                }
            }
        }
    }
    out
}

fn apply_minimal_node_env(cmd: &mut Command) {
    cmd.env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("NO_COLOR", "1")
        .env("NODE_NO_WARNINGS", "1")
        .env("TZ", "UTC");
    #[cfg(windows)]
    {
        for key in ["SYSTEMROOT", "WINDIR"] {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
    }
}

pub(crate) fn resolve_node_binary(override_path: Option<&Path>) -> Result<PathBuf, BotBrowserError> {
    if let Some(explicit) = override_path {
        if explicit.is_file() {
            return Ok(explicit.to_path_buf());
        }
        return Err(BotBrowserError::Unavailable(format!(
            "Configured Node.js binary '{}' does not exist; Code-Mode browser scripts require Node.js.",
            explicit.display()
        )));
    }

    let names: &[&str] = if cfg!(windows) {
        &["node.exe", "node"]
    } else {
        &["node"]
    };
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for name in names {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Ok(cand);
                }
            }
        }
    }
    Err(BotBrowserError::Unavailable(
        "Node.js runtime (`node`) was not found on PATH; install Node.js 20+ to execute Code-Mode browser scripts."
            .to_string(),
    ))
}

fn node_supports_permission_flag(node_bin: &Path) -> bool {
    let cache = NODE_PERMISSION_SUPPORT.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&cached) = cache.lock().get(node_bin) {
        return cached;
    }
    let supported = std::process::Command::new(node_bin)
        .env_clear()
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|ver| parse_node_version_supports_permission(&ver));
    cache.lock().insert(node_bin.to_path_buf(), supported);
    supported
}

fn parse_node_version_supports_permission(raw: &str) -> bool {
    let trimmed = raw.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    major > 22 || (major == 22 && minor >= 13)
}
