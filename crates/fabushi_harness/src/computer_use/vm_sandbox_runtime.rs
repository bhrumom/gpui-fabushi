//! Internal runtime execution, loopback readiness probes, and JSON list parsers supporting
//! [`super::vm_sandbox::LocalSandboxManager`].

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::redirect::Policy as RedirectPolicy;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::vm_sandbox::{
    LocalSandboxInstance, LocalSandboxPhase, SandboxError, SandboxReadinessProbe,
    SandboxRuntimeKind,
};
use crate::engine::p0::{bounded_diag_snippet, redact_sensitive_text};
use crate::mcp::stdio_pool::kill_process_group;
use crate::security::http_client::read_body_bounded;

const MAX_CMD_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_PROBE_BODY_BYTES: usize = 64 * 1024;
const STREAM_CHUNK_BYTES: usize = 4096;

const SAFE_SANDBOX_CLI_ENV: &[&str] = &[
    "PATH", "HOME", "USER", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR", "TEMP", "TMP", "TZ",
    "DOCKER_HOST", "DOCKER_CONTEXT", "CONTAINER_HOST", "XDG_RUNTIME_DIR",
];

/// Runs a local sandbox runtime CLI shell-free under Unix `process_group(0)` + `kill_on_drop(true)`,
/// bounded streaming output collection, minimal environment whitelist, and hard timeout with `killpg`.
pub(super) async fn run_supervised_cli(
    binary: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<String, SandboxError> {
    let program_label = binary.to_string_lossy().into_owned();
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_clear();

    for key in SAFE_SANDBOX_CLI_ENV {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|err| SandboxError::CommandFailed {
        program: program_label.clone(),
        exit_code: None,
        stderr: redact_sensitive_text(&err.to_string()),
    })?;
    let pid = child.id().unwrap_or(0);

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let read_out = async move {
        match stdout_pipe {
            Some(r) => read_stream_capped(r, MAX_CMD_OUTPUT_BYTES).await,
            None => Vec::new(),
        }
    };
    let read_err = async move {
        match stderr_pipe {
            Some(r) => read_stream_capped(r, MAX_CMD_OUTPUT_BYTES).await,
            None => Vec::new(),
        }
    };

    let joined = async { tokio::join!(child.wait(), read_out, read_err) };
    match tokio::time::timeout(timeout, joined).await {
        Ok((Ok(status), out_bytes, err_bytes)) => {
            if status.success() {
                Ok(String::from_utf8_lossy(&out_bytes).into_owned())
            } else {
                let stderr = bounded_diag_snippet(
                    &redact_sensitive_text(&String::from_utf8_lossy(&err_bytes)),
                    512,
                );
                Err(SandboxError::CommandFailed {
                    program: program_label,
                    exit_code: status.code(),
                    stderr,
                })
            }
        }
        Ok((Err(err), _, _)) => Err(SandboxError::CommandFailed {
            program: program_label,
            exit_code: None,
            stderr: redact_sensitive_text(&err.to_string()),
        }),
        Err(_) => {
            kill_process_group(pid, true);
            let _ = child.kill().await;
            Err(SandboxError::CommandTimedOut {
                program: program_label,
                timeout_ms: timeout.as_millis() as u64,
            })
        }
    }
}

pub(super) async fn verify_loopback_tcp_probe(
    port: u16,
    timeout: Duration,
) -> Result<(), SandboxError> {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("connection not yet established");
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let attempt_timeout = remaining.min(Duration::from_millis(500));
        match tokio::time::timeout(
            attempt_timeout,
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await
        {
            Ok(Ok(_stream)) => return Ok(()),
            Ok(Err(err)) => last_err = err.to_string(),
            Err(_) => last_err = "connect attempt timed out".to_string(),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(SandboxError::ReadinessFailed {
        probe: format!("tcp://127.0.0.1:{port}"),
        reason: last_err,
    })
}

pub(super) async fn verify_loopback_http_probe(
    port: u16,
    path: &str,
    expected_status: u16,
    timeout: Duration,
) -> Result<(), SandboxError> {
    let url = SandboxReadinessProbe::build_loopback_http_url(port, path)?;
    let client = reqwest::Client::builder()
        .redirect(RedirectPolicy::none())
        .connect_timeout(timeout.min(Duration::from_secs(2)))
        .timeout(timeout.min(Duration::from_secs(5)))
        .build()
        .map_err(|err| SandboxError::ReadinessFailed {
            probe: url.to_string(),
            reason: err.to_string(),
        })?;

    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("endpoint did not return expected status");
    while Instant::now() < deadline {
        match client.get(url.clone()).send().await {
            Ok(mut resp) => {
                let status = resp.status().as_u16();
                let _ = read_body_bounded(&mut resp, MAX_PROBE_BODY_BYTES).await;
                if status == expected_status {
                    return Ok(());
                }
                last_err = format!("received HTTP {status} (expected {expected_status})");
            }
            Err(err) => {
                last_err = redact_sensitive_text(&err.to_string());
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    Err(SandboxError::ReadinessFailed {
        probe: url.to_string(),
        reason: last_err,
    })
}

pub(super) fn parse_lume_list_json_impl(
    raw: &str,
    runtime: SandboxRuntimeKind,
) -> Result<Vec<LocalSandboxInstance>, SandboxError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(trimmed)
        .map_err(|err| SandboxError::ParseError(format!("invalid lume JSON: {err}")))?;
    let items = val
        .as_array()
        .ok_or_else(|| SandboxError::ParseError("expected JSON array from lume ls".into()))?;
    let now_ms = Utc::now().timestamp_millis();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        let status_str = item
            .get("status")
            .or_else(|| item.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push(LocalSandboxInstance {
            id: item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(&name)
                .to_string(),
            name,
            runtime,
            phase: map_phase(status_str),
            ip_address: item
                .get("ipAddress")
                .or_else(|| item.get("ip_address"))
                .and_then(Value::as_str)
                .map(str::to_string),
            ssh_port: item
                .get("sshPort")
                .or_else(|| item.get("ssh_port"))
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok()),
            vnc_port: item
                .get("vncPort")
                .or_else(|| item.get("vnc_port"))
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok()),
            created_at_ms: now_ms,
        });
    }
    Ok(out)
}

pub(super) fn parse_container_list_json_impl(
    raw: &str,
    runtime: SandboxRuntimeKind,
) -> Result<Vec<LocalSandboxInstance>, SandboxError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let objects: Vec<Value> = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<Value>>(trimmed)
            .map_err(|err| SandboxError::ParseError(format!("invalid container JSON: {err}")))?
    } else {
        let mut rows = Vec::new();
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            let obj = serde_json::from_str::<Value>(l).map_err(|err| {
                SandboxError::ParseError(format!("invalid container NDJSON line: {err}"))
            })?;
            rows.push(obj);
        }
        rows
    };

    let now_ms = Utc::now().timestamp_millis();
    let mut out = Vec::with_capacity(objects.len());
    for item in objects {
        let id = item
            .get("ID")
            .or_else(|| item.get("Id"))
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let name = item
            .get("Names")
            .or_else(|| item.get("Name"))
            .and_then(|v| {
                v.as_str().map(str::to_string).or_else(|| {
                    v.as_array()
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            })
            .unwrap_or_else(|| id.clone());
        if name.is_empty() {
            continue;
        }
        let state = item
            .get("State")
            .or_else(|| item.get("Status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push(LocalSandboxInstance {
            id: if id.is_empty() { name.clone() } else { id },
            name,
            runtime,
            phase: map_phase(state),
            ip_address: Some("127.0.0.1".to_string()),
            ssh_port: None,
            vnc_port: None,
            created_at_ms: now_ms,
        });
    }
    Ok(out)
}

fn map_phase(raw: &str) -> LocalSandboxPhase {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("running") || lower.starts_with("up") {
        LocalSandboxPhase::Running
    } else if lower.starts_with("created") || lower.starts_with("starting") {
        LocalSandboxPhase::Created
    } else if lower.starts_with("stopped")
        || lower.starts_with("exited")
        || lower.starts_with("paused")
    {
        LocalSandboxPhase::Stopped
    } else {
        LocalSandboxPhase::Failed
    }
}

async fn read_stream_capped<R: AsyncRead + Unpin>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = n.min(max_bytes - out.len());
                    out.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    out
}

/// Hard response size cap for `fabushi-guestd` control-plane JSON responses (512 KiB).
pub(super) const MAX_GUESTD_HTTP_RESPONSE_BYTES: usize = 512 * 1024;
/// Default timeout for loopback HTTP calls to `fabushi-guestd`.
pub(super) const DEFAULT_GUESTD_HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Redacts a known sandbox secret token (plus general sensitive patterns) from diagnostics.
pub(super) fn redact_sandbox_secret(text: &str, secret: &str) -> String {
    let stripped = if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[REDACTED_SANDBOX_TOKEN]")
    };
    redact_sensitive_text(&stripped)
}

/// Builds a strictly loopback-only HTTP client (no proxies, no redirects, explicit timeouts).
pub(super) fn build_loopback_guestd_client(
    timeout: Duration,
) -> Result<reqwest::Client, SandboxError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(RedirectPolicy::none())
        .connect_timeout(timeout.min(Duration::from_secs(3)))
        .timeout(timeout)
        .build()
        .map_err(|err| SandboxError::GuestStreamError {
            sandbox_id: "loopback_client".to_string(),
            reason: err.to_string(),
        })
}

/// Sends a bounded loopback HTTP request with Bearer token auth to `127.0.0.1:<host_port><path>`.
pub(super) async fn send_guestd_loopback_request(
    sandbox_id: &str,
    method: reqwest::Method,
    host_port: u16,
    path: &str,
    token: &str,
    json_body: Option<&Value>,
    timeout: Duration,
) -> Result<(reqwest::StatusCode, Vec<u8>), SandboxError> {
    let url = SandboxReadinessProbe::build_loopback_http_url(host_port, path)?;
    let client = build_loopback_guestd_client(timeout)?;
    let mut req = client.request(method, url).bearer_auth(token);
    if let Some(payload) = json_body {
        req = req.json(payload);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|err| SandboxError::GuestStreamError {
            sandbox_id: sandbox_id.to_string(),
            reason: redact_sandbox_secret(&err.to_string(), token),
        })?;
    let status = resp.status();
    let body = read_body_bounded(&mut resp, MAX_GUESTD_HTTP_RESPONSE_BYTES)
        .await
        .map_err(|err| SandboxError::GuestStreamError {
            sandbox_id: sandbox_id.to_string(),
            reason: err.to_string(),
        })?;
    Ok((status, body))
}

