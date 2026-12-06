use crate::cli_parser::GlobalOptions;
use crate::error::CliError;
use crate::http_client::ActionHttpClient;
use crate::session_store::{CliSession, try_load_cli_session};
use fabushi_remote_engine::error::RemoteEngineError;
use fabushi_remote_engine::ipc::{LocalIpcClient, default_ipc_endpoint};
use gpui_telegram_proto::remote_control_contracts::LocalIpcResponse;
use reqwest::Method;
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendSource {
    LocalIpc,
    HttpServer,
}

pub struct FabushiBackendClient {
    ipc_endpoint: PathBuf,
    /// True when the caller explicitly passed `--socket` or `--socket-path` on the CLI.
    /// When set, the client MUST NEVER silently fall back to HTTP.
    ipc_explicit_flag: bool,
    /// True when an IPC socket path was configured via environment variable (`FABUSHI_IPC_SOCKET`).
    ipc_env_override: bool,
    force_remote: bool,
    server_url: String,
    server_explicit: bool,
    token: Option<String>,
    saved_session: Option<CliSession>,
    session_load_error: Option<String>,
}

/// Returns true ONLY when the IPC transport failed *before* connecting because the local socket
/// or named pipe does not exist or has no active listener (`NotFound` / `ConnectionRefused`).
/// Timeouts, broken pipes, truncated/malformed frames, closed connections, and permission errors
/// return `false` so callers never silently execute a duplicate request against HTTP.
fn is_pre_connect_ipc_offline(err: &RemoteEngineError, endpoint: &Path) -> bool {
    match err {
        RemoteEngineError::Timeout(_) | RemoteEngineError::PermissionDenied(_) => false,
        RemoteEngineError::Io(io_err) => {
            matches!(io_err.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused)
        }
        RemoteEngineError::Ipc(msg) => {
            let is_connect_err = msg.starts_with("failed to connect to IPC socket ")
                || msg.starts_with("failed to open Windows named pipe ");
            if !is_connect_err {
                return false;
            }
            let lower = msg.to_ascii_lowercase();
            if lower.contains("permission denied") || lower.contains("os error 13") {
                return false;
            }
            lower.contains("no such file")
                || lower.contains("connection refused")
                || lower.contains("cannot find the file")
                || lower.contains("os error 2)")
                || lower.contains("os error 111)")
                || lower.contains("os error 61)")
                || !endpoint.exists()
        }
        _ => false,
    }
}

impl FabushiBackendClient {
    pub fn from_options(opts: &GlobalOptions) -> Self {
        let (saved_session, session_load_error) = match try_load_cli_session() {
            Ok(sess) => (sess, None),
            Err(err) => (None, Some(err.to_string())),
        };
        let ipc_explicit_flag = opts.socket_explicit_flag;
        let ipc_env_override = !ipc_explicit_flag
            && (opts.socket_path.is_some()
                || std::env::var_os("FABUSHI_IPC_SOCKET")
                    .map(|v| !v.is_empty())
                    .unwrap_or(false));
        let ipc_endpoint = opts
            .socket_path
            .clone()
            .unwrap_or_else(default_ipc_endpoint);

        let server_url = if opts.server_explicit {
            opts.server_url.clone()
        } else if let Some(ref sess) = saved_session {
            if !sess.server_url.trim().is_empty() {
                sess.server_url.trim_end_matches('/').to_string()
            } else {
                opts.server_url.clone()
            }
        } else {
            opts.server_url.clone()
        };

        let token = opts
            .token
            .clone()
            .or_else(|| saved_session.as_ref().map(|s| s.token.clone()));

        Self {
            ipc_endpoint,
            ipc_explicit_flag,
            ipc_env_override,
            force_remote: opts.remote,
            server_url,
            server_explicit: opts.server_explicit,
            token,
            saved_session,
            session_load_error,
        }
    }

    pub fn ipc_endpoint(&self) -> &PathBuf {
        &self.ipc_endpoint
    }

    pub fn ipc_client(&self) -> LocalIpcClient {
        LocalIpcClient::new(self.ipc_endpoint.clone())
    }

    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub fn saved_session(&self) -> Option<&CliSession> {
        self.saved_session.as_ref()
    }

    pub fn session_load_error(&self) -> Option<&str> {
        self.session_load_error.as_deref()
    }

    pub fn http_client(&self) -> Result<ActionHttpClient, CliError> {
        ActionHttpClient::new(&self.server_url)
    }

    pub fn require_token(&self) -> Result<&str, CliError> {
        if let Some(tok) = self.token.as_deref() {
            return Ok(tok);
        }
        if let Some(ref load_err) = self.session_load_error {
            return Err(CliError::Execution(load_err.clone()));
        }
        Err(CliError::Unauthorized(
            "Authentication required: start Fabushi Desktop/Daemon for zero-config local IPC, run 'fabushi auth login', or pass '--token <TOKEN>' / FABUSHI_TOKEN.".into(),
        ))
    }

    /// Rejects silent HTTP fallback whenever `--socket` / `--socket-path` was passed explicitly.
    pub fn ensure_http_fallback_allowed(&self, method: &str) -> Result<(), CliError> {
        if self.ipc_explicit_flag {
            return Err(CliError::Execution(format!(
                "Explicit local Fabushi IPC endpoint '{}' does not support method '{method}'. Refusing to silently fall back to HTTP. Remediation: connect to a Fabushi Desktop/Daemon supporting '{method}', or omit '--socket'/'--socket-path' (or pass '--remote') to use the HTTP server.",
                self.ipc_endpoint.display()
            )));
        }
        Ok(())
    }

    /// Attempts local IPC call against running Fabushi Desktop or `fabushi-remote-daemon`.
    /// Returns:
    /// - `Ok(Some(resp))` when IPC responded with a handled result or domain error.
    /// - `Ok(None)` ONLY when IPC is skipped (`--remote` / explicit `--server-url`), when the
    ///   target explicitly reports `method_not_found`/`not_implemented`/`unsupported`, OR when
    ///   `--socket`/`--socket-path` was NOT passed explicitly and the socket is offline before
    ///   connecting (`NotFound` / `ConnectionRefused`).
    /// - `Err(CliError)` on ANY timeout, broken pipe, malformed frame, permission error, or
    ///   offline explicit `--socket`/`--socket-path` — preventing silent HTTP split-brain!
    pub async fn try_ipc(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Option<LocalIpcResponse>, CliError> {
        if self.force_remote && self.ipc_explicit_flag {
            return Err(CliError::Usage(
                "Conflicting flags: cannot combine '--remote' with explicit '--socket'/'--socket-path'. Remediation: pass either '--remote' (HTTP server) or '--socket-path <PATH>' (local Fabushi IPC).".into(),
            ));
        }
        if self.force_remote || (self.server_explicit && !self.ipc_explicit_flag && !self.ipc_env_override) {
            return Ok(None);
        }
        let client = LocalIpcClient::new(self.ipc_endpoint.clone());
        match client.call(method, params).await {
            Ok(resp) => {
                if !resp.success {
                    let code = resp.error.as_ref().map(|e| e.code.as_str()).unwrap_or("");
                    if matches!(code, "method_not_found" | "not_implemented" | "unsupported") {
                        return Ok(None);
                    }
                }
                Ok(Some(resp))
            }
            Err(err) => {
                if self.ipc_explicit_flag {
                    return Err(CliError::Execution(format!(
                        "Explicit local Fabushi IPC call '{method}' failed at '{}': {err}. Refusing to silently fall back to HTTP. Remediation: start Fabushi Desktop or run 'fabushi daemon start --socket {}', verify socket permissions, or omit '--socket'/'--socket-path' (or pass '--remote') to target HTTP.",
                        self.ipc_endpoint.display(),
                        self.ipc_endpoint.display()
                    )));
                }
                if is_pre_connect_ipc_offline(&err, &self.ipc_endpoint) {
                    return Ok(None);
                }
                Err(CliError::Execution(format!(
                    "Local Fabushi IPC call '{method}' failed after connecting to '{}': {err}. Refusing to silently fall back to HTTP to avoid duplicate/split-brain execution. Remediation: check 'fabushi daemon status', verify permissions on '{}', or pass '--remote' explicitly to use HTTP.",
                    self.ipc_endpoint.display(),
                    self.ipc_endpoint.display()
                )))
            }
        }
    }

    /// Executes an IPC method directly without HTTP fallback (used for local daemon / local PTY mux).
    pub async fn call_ipc_required(&self, method: &str, params: Value) -> Result<Value, CliError> {
        let client = LocalIpcClient::new(self.ipc_endpoint.clone());
        let resp = client.call(method, params).await.map_err(|e| {
            CliError::Execution(format!(
                "Local Fabushi IPC unavailable at '{}': {e}. Remediation: start Fabushi Desktop or run 'fabushi daemon start'.",
                self.ipc_endpoint.display()
            ))
        })?;
        map_ipc_response(resp)
    }

    /// Tries local IPC first (unless `--remote` / explicit `--server-url`), falling back cleanly
    /// to HTTP ONLY when IPC was not explicitly pinned via `--socket`/`--socket-path` and failed
    /// cleanly before connecting (or method unsupported).
    pub async fn call_ipc_or_http<F, Fut>(
        &self,
        ipc_method: &str,
        ipc_params: Value,
        http_fallback: F,
    ) -> Result<(BackendSource, Value), CliError>
    where
        F: FnOnce(ActionHttpClient, Option<String>) -> Fut,
        Fut: std::future::Future<Output = Result<Value, CliError>>,
    {
        if let Some(resp) = self.try_ipc(ipc_method, ipc_params).await? {
            let val = map_ipc_response(resp)?;
            return Ok((BackendSource::LocalIpc, val));
        }
        self.ensure_http_fallback_allowed(ipc_method)?;

        let http = self.http_client()?;
        let val = http_fallback(http, self.token.clone()).await?;
        Ok((BackendSource::HttpServer, val))
    }

    /// Like `call_ipc_or_http`, but enforces authentication on the HTTP fallback path and
    /// propagates saved-session corruption errors loudly instead of masking them as "logged out".
    pub async fn call_ipc_or_http_auth<F, Fut>(
        &self,
        cmd_label: &str,
        ipc_method: &str,
        ipc_params: Value,
        http_fallback: F,
    ) -> Result<(BackendSource, Value), CliError>
    where
        F: FnOnce(ActionHttpClient, String) -> Fut,
        Fut: std::future::Future<Output = Result<Value, CliError>>,
    {
        if let Some(resp) = self.try_ipc(ipc_method, ipc_params).await? {
            let val = map_ipc_response(resp)?;
            return Ok((BackendSource::LocalIpc, val));
        }
        self.ensure_http_fallback_allowed(ipc_method)?;

        let token = match self.token.clone() {
            Some(t) => t,
            None => {
                if let Some(ref load_err) = self.session_load_error {
                    return Err(CliError::Execution(load_err.clone()));
                }
                return Err(CliError::Unauthorized(format!(
                    "Bearer token required for '{cmd_label}'. Remediation: start Fabushi Desktop/Daemon, run 'fabushi auth login', or pass '--token <TOKEN>' / FABUSHI_TOKEN."
                )));
            }
        };
        let http = self.http_client()?;
        let val = http_fallback(http, token).await?;
        Ok((BackendSource::HttpServer, val))
    }

    /// Tries a primary IPC method, then a secondary daemon-alias IPC method on the same socket,
    /// and only falls back to HTTP when permitted (never on explicit `--socket`/`--socket-path`).
    pub async fn call_ipc_pair_or_http<F, Fut>(
        &self,
        primary_method: &str,
        primary_params: Value,
        secondary_method: &str,
        secondary_params: Value,
        http_fallback: F,
    ) -> Result<(BackendSource, Value), CliError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Value, CliError>>,
    {
        if let Some(resp) = self.try_ipc(primary_method, primary_params).await? {
            return Ok((BackendSource::LocalIpc, map_ipc_response(resp)?));
        }
        if let Some(resp) = self.try_ipc(secondary_method, secondary_params).await? {
            return Ok((BackendSource::LocalIpc, map_ipc_response(resp)?));
        }
        self.ensure_http_fallback_allowed(primary_method)?;
        let val = http_fallback().await?;
        Ok((BackendSource::HttpServer, val))
    }

    pub async fn http_authenticated_json(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        query: &[(&str, String)],
    ) -> Result<Value, CliError> {
        let token = self.require_token()?;
        let http = self.http_client()?;
        http.request_json(method, path, Some(token), body, query)
            .await
    }

    pub async fn probe_ipc_status(&self) -> Value {
        let client = LocalIpcClient::new(self.ipc_endpoint.clone());
        match client.call("status", json!({})).await {
            Ok(resp) if resp.success => json!({
                "connected": true,
                "endpoint": self.ipc_endpoint.display().to_string(),
                "status": resp.data.unwrap_or_else(|| json!({})),
            }),
            Ok(resp) => json!({
                "connected": false,
                "endpoint": self.ipc_endpoint.display().to_string(),
                "error": resp.error.map(|e| e.message).unwrap_or_else(|| "IPC error".into()),
            }),
            Err(e) => json!({
                "connected": false,
                "endpoint": self.ipc_endpoint.display().to_string(),
                "error": e.to_string(),
            }),
        }
    }
}

pub fn map_ipc_response(resp: LocalIpcResponse) -> Result<Value, CliError> {
    if resp.success {
        return Ok(resp.data.unwrap_or_else(|| json!({ "ok": true })));
    }
    let err = resp.error.unwrap_or_default();
    match err.code.as_str() {
        "unauthorized" => Err(CliError::Unauthorized(err.message)),
        "forbidden" | "recursive_mux_refused" => Err(CliError::Forbidden(err.message)),
        "invalid_input" | "invalid_argument" | "validation_error" => {
            Err(CliError::Validation(err.message))
        }
        "not_found" | "unknown_command" => Err(CliError::UnknownCommand(err.message)),
        _ => Err(CliError::Execution(if err.message.is_empty() {
            format!("IPC call failed ({})", err.code)
        } else {
            err.message
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    fn test_opts(socket: PathBuf, explicit_flag: bool) -> GlobalOptions {
        GlobalOptions {
            server_url: "http://127.0.0.1:18080".into(),
            server_explicit: false,
            token: Some("tok_test".into()),
            socket_path: Some(socket),
            socket_explicit_flag: explicit_flag,
            local: false,
            remote: false,
            user_id: None,
            approve: false,
            approval_token: None,
            non_interactive: true,
            output_format: None,
            pretty: true,
        }
    }

    #[tokio::test]
    async fn test_explicit_socket_path_offline_fails_loudly_without_http_fallback() {
        let dir = TempDir::new().unwrap();
        let dead_sock = dir.path().join("explicit-missing.sock");
        let backend = FabushiBackendClient::from_options(&test_opts(dead_sock, true));
        let fallback_called = Arc::new(AtomicBool::new(false));
        let fc = Arc::clone(&fallback_called);

        let err = backend
            .call_ipc_or_http("msg.send", json!({}), move |_http, _tok| async move {
                fc.store(true, Ordering::SeqCst);
                Ok(json!({ "from": "http" }))
            })
            .await
            .unwrap_err();

        assert!(
            !fallback_called.load(Ordering::SeqCst),
            "HTTP fallback must NEVER execute when --socket/--socket-path was explicitly passed"
        );
        let msg = err.to_string();
        assert!(msg.contains("Refusing to silently fall back to HTTP"), "{msg}");
        assert!(msg.contains("Remediation:"), "{msg}");
    }

    #[tokio::test]
    async fn test_non_explicit_offline_socket_falls_back_to_http() {
        let dir = TempDir::new().unwrap();
        let dead_sock = dir.path().join("env-missing.sock");
        let backend = FabushiBackendClient::from_options(&test_opts(dead_sock, false));

        let (src, val) = backend
            .call_ipc_or_http("chat.list", json!({}), |_http, _tok| async move {
                Ok(json!({ "from": "http" }))
            })
            .await
            .unwrap();
        assert_eq!(src, BackendSource::HttpServer);
        assert_eq!(val["from"], "http");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_post_connect_ipc_drop_or_corrupt_frame_never_falls_back_to_http() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixListener;

        let dir = TempDir::new().unwrap();
        let sock = dir.path().join("broken-ipc.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        // Accept connection (simulating server receiving request) and close without a valid response
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.write_all(&[0x00, 0x00, 0x00, 0x04, b'{', b'b', b'a', b'd']).await;
                let _ = stream.shutdown().await;
            }
        });

        // Even with explicit_flag = false (env/default socket), post-connect error MUST NOT fall back to HTTP!
        let backend = FabushiBackendClient::from_options(&test_opts(sock, false));
        let fallback_called = Arc::new(AtomicBool::new(false));
        let fc = Arc::clone(&fallback_called);

        let err = backend
            .call_ipc_or_http("msg.send", json!({}), move |_http, _tok| async move {
                fc.store(true, Ordering::SeqCst);
                Ok(json!({ "duplicate": true }))
            })
            .await
            .unwrap_err();

        assert!(
            !fallback_called.load(Ordering::SeqCst),
            "HTTP fallback must NEVER run after IPC connected and failed mid-flight (split-brain!)"
        );
        let msg = err.to_string();
        assert!(msg.contains("split-brain"), "{msg}");
        assert!(msg.contains("Remediation:"), "{msg}");
    }

    #[test]
    fn test_is_pre_connect_ipc_offline_classification() {
        let missing = PathBuf::from("/tmp/definitely-nonexistent-fabushi-test.sock");
        assert!(!is_pre_connect_ipc_offline(
            &RemoteEngineError::Timeout("30s".into()),
            &missing
        ));
        assert!(!is_pre_connect_ipc_offline(
            &RemoteEngineError::PermissionDenied("uid mismatch".into()),
            &missing
        ));
        assert!(!is_pre_connect_ipc_offline(
            &RemoteEngineError::Ipc("timed out reading IPC frame payload".into()),
            &missing
        ));
        assert!(!is_pre_connect_ipc_offline(
            &RemoteEngineError::Ipc("IPC server closed connection".into()),
            &missing
        ));
        assert!(!is_pre_connect_ipc_offline(
            &RemoteEngineError::Ipc(
                "failed to connect to IPC socket '/run/fabushi.sock': Permission denied (os error 13)"
                    .into()
            ),
            Path::new("/run/fabushi.sock")
        ));
        assert!(is_pre_connect_ipc_offline(
            &RemoteEngineError::Ipc(
                "failed to connect to IPC socket '/tmp/x.sock': No such file or directory (os error 2)"
                    .into()
            ),
            &missing
        ));
    }
}
