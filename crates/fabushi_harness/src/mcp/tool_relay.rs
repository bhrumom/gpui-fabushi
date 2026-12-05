//! Loopback HTTP/1.1 Tool Relay (`LoopbackToolRelay`) with strict security gates.
//!
//! Security guarantees:
//! - True bounded line reading (`read_line_bounded`) that aborts immediately when byte budget
//!   is exceeded without allocating unbounded buffers (prevents OOM).
//! - Rejects any `Origin` header (`403`) and missing/duplicate/non-loopback `Host` header (`403`).
//! - Allows only `POST`, `GET`, `DELETE` (`405` otherwise).
//! - Constant-time per-bot Bearer token verification (`subtle::ConstantTimeEq`) -> `401`.
//! - Cross-bot `mcp-session-id` ownership isolation (refuses hijacking/overwriting another bot's session).
//! - Per-bot/owner rate & concurrency admission (never hardcoding a shared `"local-owner"` bucket).
//! - Enforces [`SafeHttpPolicy`] on upstream HTTP targets to block SSRF / internal IP access.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use super::relay_http::read_line_bounded;
use super::relay_http::{
    is_valid_loopback_host_header, read_http_request_head, write_simple_response,
};
use crate::security::http_client::SafeHttpClient;
use crate::security::policy::{HttpPolicyError, SafeHttpConfig, SafeHttpPolicy};

pub const DEFAULT_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_REQUEST_HEADERS: usize = 128;
pub const MAX_REQUEST_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const MCP_SESSION_MAP_CAP: usize = 1_000;
const MAX_TRACKED_OWNERS: usize = 4_096;

/// Errors returned by [`LoopbackToolRelay`].
#[derive(Debug, Error)]
pub enum RelayError {
    #[error("failed to bind loopback relay listener: {0}")]
    BindFailed(String),
    #[error("line or header exceeded maximum byte budget ({limit} bytes)")]
    LineTooLong { limit: usize },
    #[error("unexpected EOF while reading HTTP stream")]
    UnexpectedEof,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid grant: bot_id, owner_id, and token must be non-empty")]
    InvalidGrant,
    #[error("upstream tool URL `{url}` rejected by SafeHttpPolicy: {reason}")]
    UpstreamPolicyRejected { url: String, reason: String },
}

/// Host-side credential injection strategy for an upstream tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayToolAuth {
    None,
    StaticHeaders(BTreeMap<String, String>),
}

/// Registered upstream tool behind the loopback relay.
///
/// Empty `allowed_folders` is FAIL-CLOSED unless trusted host code explicitly sets `allow_all_folders = true`.
#[derive(Debug, Clone)]
pub struct RelayToolRegistration {
    pub tool_handle: String,
    pub upstream_url: String,
    pub allowed_folders: HashSet<String>,
    pub allow_all_folders: bool,
    pub auth: RelayToolAuth,
}

/// Per-bot authentication and authorization grant.
///
/// Empty `allowed_tools` is FAIL-CLOSED unless trusted host code explicitly sets `allow_all_tools = true`.
#[derive(Debug, Clone)]
pub struct BotRelayGrant {
    pub bot_id: String,
    pub owner_id: String,
    pub token: String,
    pub folder: String,
    pub allowed_tools: HashSet<String>,
    pub allow_all_tools: bool,
}

/// Configuration for [`LoopbackToolRelay`].
#[derive(Debug, Clone)]
pub struct LoopbackToolRelayConfig {
    pub header_read_timeout: Duration,
    pub body_read_timeout: Duration,
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
    pub per_owner_max_concurrent: usize,
    pub per_owner_rate_limit: usize,
    pub rate_window: Duration,
}

impl Default for LoopbackToolRelayConfig {
    fn default() -> Self {
        Self {
            header_read_timeout: DEFAULT_HEADER_READ_TIMEOUT,
            body_read_timeout: DEFAULT_BODY_READ_TIMEOUT,
            max_header_bytes: MAX_REQUEST_HEADER_BYTES,
            max_body_bytes: MAX_REQUEST_BODY_BYTES,
            per_owner_max_concurrent: 16,
            per_owner_rate_limit: 120,
            rate_window: Duration::from_secs(60),
        }
    }
}

struct SessionBinding {
    bot_id: String,
    tool_handle: String,
}

#[derive(Default)]
struct RelayState {
    grants: HashMap<String, (BotRelayGrant, CancellationToken)>,
    tools: HashMap<String, RelayToolRegistration>,
    sessions: HashMap<String, SessionBinding>,
    session_order: VecDeque<String>,
    owner_semaphores: HashMap<String, Arc<Semaphore>>,
    owner_rate_windows: HashMap<String, VecDeque<Instant>>,
}

impl RelayState {
    fn authenticate_token(&self, bearer: &str) -> Option<(BotRelayGrant, CancellationToken)> {
        let presented_hash = Sha256::digest(bearer.as_bytes());
        let mut matched: Option<(BotRelayGrant, CancellationToken)> = None;
        for (grant, cancel) in self.grants.values() {
            let expected_hash = Sha256::digest(grant.token.as_bytes());
            if bool::from(expected_hash.as_slice().ct_eq(presented_hash.as_slice()))
                && matched.is_none()
            {
                matched = Some((grant.clone(), cancel.clone()));
            }
        }
        matched
    }

    fn verify_or_bind_session(
        &mut self,
        session_id: &str,
        bot_id: &str,
        tool_handle: &str,
    ) -> bool {
        if let Some(existing) = self.sessions.get(session_id) {
            return existing.bot_id == bot_id && existing.tool_handle == tool_handle;
        }
        while self.sessions.len() >= MCP_SESSION_MAP_CAP {
            if let Some(oldest) = self.session_order.pop_front() {
                self.sessions.remove(&oldest);
            } else {
                break;
            }
        }
        self.sessions.insert(
            session_id.to_string(),
            SessionBinding {
                bot_id: bot_id.to_string(),
                tool_handle: tool_handle.to_string(),
            },
        );
        self.session_order.push_back(session_id.to_string());
        true
    }

    fn prune_idle_owners(&mut self, now: Instant, rate_window: Duration) {
        self.owner_rate_windows.retain(|owner, window| {
            while let Some(&front) = window.front() {
                if now.duration_since(front) >= rate_window {
                    window.pop_front();
                } else {
                    break;
                }
            }
            if !window.is_empty() {
                return true;
            }
            // Drop rate window and idle semaphore together once no active request holds a clone.
            if let Some(sem) = self.owner_semaphores.get(owner) {
                if Arc::strong_count(sem) == 1 {
                    self.owner_semaphores.remove(owner);
                    return false;
                }
                return true;
            }
            false
        });
        self.owner_semaphores.retain(|owner, sem| {
            Arc::strong_count(sem) > 1 || self.owner_rate_windows.contains_key(owner)
        });
    }

    fn admit_owner(
        &mut self,
        owner_id: &str,
        cfg: &LoopbackToolRelayConfig,
    ) -> Option<Arc<Semaphore>> {
        let now = Instant::now();
        if self.owner_rate_windows.len() >= MAX_TRACKED_OWNERS
            || self.owner_semaphores.len() >= MAX_TRACKED_OWNERS
        {
            self.prune_idle_owners(now, cfg.rate_window);
            if !self.owner_rate_windows.contains_key(owner_id)
                && self.owner_rate_windows.len() >= MAX_TRACKED_OWNERS
            {
                return None;
            }
        }
        let window = self
            .owner_rate_windows
            .entry(owner_id.to_string())
            .or_default();
        while let Some(&front) = window.front() {
            if now.duration_since(front) >= cfg.rate_window {
                window.pop_front();
            } else {
                break;
            }
        }
        if window.len() >= cfg.per_owner_rate_limit {
            return None;
        }
        window.push_back(now);

        let sem = self
            .owner_semaphores
            .entry(owner_id.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(cfg.per_owner_max_concurrent.max(1))));
        Some(Arc::clone(sem))
    }
}

/// Pure-Rust loopback HTTP/1.1 tool relay with strict credential & session isolation.
pub struct LoopbackToolRelay {
    addr: SocketAddr,
    state: Arc<Mutex<RelayState>>,
    shutdown: CancellationToken,
    server_task: JoinHandle<()>,
}

impl LoopbackToolRelay {
    /// Starts the loopback relay bound strictly to `127.0.0.1:0` with a shared pooled [`SafeHttpClient`].
    pub async fn start(config: LoopbackToolRelayConfig) -> Result<Self, RelayError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| RelayError::BindFailed(e.to_string()))?;
        let addr = listener
            .local_addr()
            .map_err(|e| RelayError::BindFailed(e.to_string()))?;
        let state = Arc::new(Mutex::new(RelayState::default()));
        let shutdown = CancellationToken::new();
        let http_client = Arc::new(
            SafeHttpClient::new(SafeHttpConfig {
                max_redirects: 0,
                max_response_bytes: config.max_body_bytes,
                ..SafeHttpConfig::default()
            })
            .map_err(|e| RelayError::BindFailed(e.to_string()))?,
        );

        let loop_state = Arc::clone(&state);
        let loop_shutdown = shutdown.clone();
        let cfg = Arc::new(config);
        let server_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = loop_shutdown.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            break;
                        };
                        let s = Arc::clone(&loop_state);
                        let c = Arc::clone(&cfg);
                        let client = Arc::clone(&http_client);
                        tokio::spawn(async move {
                            let _ = handle_connection(stream, s, c, client).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            state,
            shutdown,
            server_task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn register_bot_grant(&self, grant: BotRelayGrant) -> Result<(), RelayError> {
        if grant.bot_id.trim().is_empty()
            || grant.owner_id.trim().is_empty()
            || grant.token.trim().is_empty()
        {
            return Err(RelayError::InvalidGrant);
        }
        let mut guard = self.state.lock();
        guard
            .grants
            .insert(grant.bot_id.clone(), (grant, CancellationToken::new()));
        Ok(())
    }

    /// Registers an upstream HTTP tool after validating its URL against [`SafeHttpPolicy`].
    pub fn register_tool(&self, reg: RelayToolRegistration) -> Result<(), RelayError> {
        SafeHttpPolicy::validate_url_syntax(&reg.upstream_url).map_err(|e| {
            RelayError::UpstreamPolicyRejected {
                url: reg.upstream_url.clone(),
                reason: e.to_string(),
            }
        })?;
        self.state.lock().tools.insert(reg.tool_handle.clone(), reg);
        Ok(())
    }

    /// Immediately revokes `bot_id`, cancels its in-flight token, drops its session bindings,
    /// and prunes idle owner rate/concurrency entries when no grants remain for that owner.
    pub fn revoke_bot(&self, bot_id: &str) {
        let mut guard = self.state.lock();
        let revoked_owner = if let Some((grant, cancel)) = guard.grants.remove(bot_id) {
            cancel.cancel();
            Some(grant.owner_id)
        } else {
            None
        };
        guard.sessions.retain(|_, b| b.bot_id != bot_id);
        let live: HashSet<String> = guard.sessions.keys().cloned().collect();
        guard.session_order.retain(|id| live.contains(id));
        if let Some(owner_id) = revoked_owner {
            let owner_still_granted = guard.grants.values().any(|(g, _)| g.owner_id == owner_id);
            if !owner_still_granted {
                guard.owner_rate_windows.remove(&owner_id);
                if guard
                    .owner_semaphores
                    .get(&owner_id)
                    .is_some_and(|s| Arc::strong_count(s) == 1)
                {
                    guard.owner_semaphores.remove(&owner_id);
                }
            }
        }
    }

    pub async fn shutdown(self) {
        self.shutdown.cancel();
        self.server_task.abort();
        let _ = self.server_task.await;
    }
}

async fn handle_connection(
    stream: TcpStream,
    state: Arc<Mutex<RelayState>>,
    cfg: Arc<LoopbackToolRelayConfig>,
    http_client: Arc<SafeHttpClient>,
) -> Result<(), RelayError> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // Bounded header read under timeout.
    let parsed = tokio::time::timeout(
        cfg.header_read_timeout,
        read_http_request_head(&mut reader, cfg.max_header_bytes),
    )
    .await;

    let head = match parsed {
        Ok(Ok(head)) => head,
        Ok(Err(RelayError::LineTooLong { .. })) => {
            write_simple_response(
                &mut write_half,
                413,
                "Payload Too Large",
                "Header too large",
            )
            .await?;
            return Ok(());
        }
        Ok(Err(_)) | Err(_) => {
            write_simple_response(&mut write_half, 400, "Bad Request", "Malformed request").await?;
            return Ok(());
        }
    };

    // Gate 1: Reject ANY Origin header.
    if head.has_origin {
        write_simple_response(&mut write_half, 403, "Forbidden", "Not allowed.").await?;
        return Ok(());
    }

    // Gate 2: Require single valid loopback Host header.
    if head.host_count != 1
        || !head
            .host
            .as_deref()
            .is_some_and(is_valid_loopback_host_header)
    {
        write_simple_response(&mut write_half, 403, "Forbidden", "Not allowed.").await?;
        return Ok(());
    }

    // Gate 3: Allow ONLY POST, GET, DELETE.
    if !matches!(head.method.as_str(), "POST" | "GET" | "DELETE") {
        write_simple_response(
            &mut write_half,
            405,
            "Method Not Allowed",
            "Method not allowed",
        )
        .await?;
        return Ok(());
    }

    // Gate 4: Constant-time Bearer verification.
    let Some(bearer) = head
        .authorization
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        write_simple_response(&mut write_half, 401, "Unauthorized", "Missing bearer token").await?;
        return Ok(());
    };

    let tool_handle = head
        .path
        .trim_start_matches('/')
        .split(['/', '?'])
        .next()
        .unwrap_or("")
        .to_string();

    let auth_result: Result<
        (
            BotRelayGrant,
            CancellationToken,
            RelayToolRegistration,
            Arc<Semaphore>,
        ),
        (u16, &'static str, &'static str),
    > = {
        let mut guard = state.lock();
        if let Some((grant, cancel)) = guard.authenticate_token(bearer) {
            if cancel.is_cancelled() {
                Err((401, "Unauthorized", "Bot grant revoked"))
            } else if head.mcp_session_id.as_deref().is_some_and(|sess_id| {
                !guard.verify_or_bind_session(sess_id, &grant.bot_id, &tool_handle)
            }) {
                // Gate 5: Cross-bot `mcp-session-id` ownership isolation.
                Err((403, "Forbidden", "mcp-session-id belongs to another bot"))
            } else {
                // Gate 6: Fail-closed tool grant & folder authorization.
                let tool_allowed =
                    grant.allow_all_tools || grant.allowed_tools.contains(&tool_handle);
                match guard.tools.get(&tool_handle).cloned() {
                    Some(tool_reg)
                        if tool_allowed
                            && (tool_reg.allow_all_folders
                                || tool_reg.allowed_folders.contains(&grant.folder)) =>
                    {
                        // Gate 7: Per-owner rate & concurrency admission (using real owner_id).
                        match guard.admit_owner(&grant.owner_id, &cfg) {
                            Some(sem) => Ok((grant, cancel, tool_reg, sem)),
                            None => Err((429, "Too Many Requests", "Rate limited")),
                        }
                    }
                    _ => Err((404, "Not Found", "CREDENTIAL_ENDED")),
                }
            }
        } else {
            Err((401, "Unauthorized", "Invalid bearer token"))
        }
    };

    let (grant, cancel, tool_reg, sem) = match auth_result {
        Ok(tuple) => tuple,
        Err((status, reason, body)) => {
            write_simple_response(&mut write_half, status, reason, body).await?;
            return Ok(());
        }
    };

    let Ok(_permit) = sem.try_acquire_owned() else {
        write_simple_response(
            &mut write_half,
            429,
            "Too Many Requests",
            "Concurrency limit",
        )
        .await?;
        return Ok(());
    };

    // Bounded, timed streaming body read (avoids upfront 4 MiB allocation & Slowloris hangs).
    if head.content_length > cfg.max_body_bytes {
        write_simple_response(&mut write_half, 413, "Payload Too Large", "Body too large").await?;
        return Ok(());
    }
    let mut body = Vec::with_capacity(head.content_length.min(16 * 1024));
    if head.content_length > 0 {
        let mut limited = (&mut reader).take(head.content_length as u64);
        match tokio::time::timeout(cfg.body_read_timeout, limited.read_to_end(&mut body)).await {
            Ok(Ok(n)) if n == head.content_length => {}
            Ok(Ok(_)) => {
                write_simple_response(&mut write_half, 400, "Bad Request", "Incomplete body")
                    .await?;
                return Ok(());
            }
            Ok(Err(_)) => {
                write_simple_response(&mut write_half, 400, "Bad Request", "Body read failed")
                    .await?;
                return Ok(());
            }
            Err(_) => {
                write_simple_response(&mut write_half, 408, "Request Timeout", "Body read timeout")
                    .await?;
                return Ok(());
            }
        }
    }

    // Gate 8: Forward via shared pooled SafeHttpClient (connect-time DNS SSRF validation + bounded body stream).
    let method = match head.method.as_str() {
        "GET" => Method::GET,
        "DELETE" => Method::DELETE,
        _ => Method::POST,
    };
    let mut upstream_headers = HeaderMap::new();
    if let RelayToolAuth::StaticHeaders(headers) = &tool_reg.auth {
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                upstream_headers.insert(name, val);
            }
        }
    }
    if let Some(sess_id) = head.mcp_session_id {
        if let Ok(val) = HeaderValue::from_str(&sess_id) {
            upstream_headers.insert(HeaderName::from_static("mcp-session-id"), val);
        }
    }
    let body_opt = if matches!(method, Method::POST) {
        Some(body)
    } else {
        None
    };

    let upstream_res = tokio::select! {
        _ = cancel.cancelled() => {
            write_simple_response(&mut write_half, 499, "Client Closed Request", "Bot revoked").await?;
            return Ok(());
        }
        res = http_client.send_once(
            method,
            &tool_reg.upstream_url,
            Some(upstream_headers),
            body_opt,
            cfg.max_body_bytes,
        ) => res,
    };

    let _ = grant.bot_id;
    match upstream_res {
        Ok(resp) => {
            let status = resp.status.as_u16();
            let reason = resp.status.canonical_reason().unwrap_or("OK");
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp.body.len()
            );
            write_half.write_all(header.as_bytes()).await?;
            write_half.write_all(&resp.body).await?;
            write_half.flush().await?;
        }
        Err(HttpPolicyError::UrlNotPublic { .. } | HttpPolicyError::NonPublicResolvedIp { .. }) => {
            write_simple_response(
                &mut write_half,
                403,
                "Forbidden",
                "Upstream blocked by SafeHttpPolicy",
            )
            .await?;
        }
        Err(HttpPolicyError::ResponseTooLarge { .. }) => {
            write_simple_response(
                &mut write_half,
                502,
                "Bad Gateway",
                "Upstream response exceeded size limit",
            )
            .await?;
        }
        Err(_) => {
            write_simple_response(
                &mut write_half,
                502,
                "Bad Gateway",
                "Upstream request failed",
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn raw_http_call(addr: SocketAddr, request: &[u8]) -> String {
        let mut stream = TcpStream::connect(addr).await.expect("connect relay");
        stream.write_all(request).await.expect("write req");
        stream.flush().await.expect("flush req");
        let mut resp = Vec::new();
        let _ = stream.read_to_end(&mut resp).await;
        String::from_utf8_lossy(&resp).into_owned()
    }

    #[tokio::test]
    async fn bounded_line_reader_aborts_immediately_without_oom() {
        let oversized = vec![b'A'; 128 * 1024];
        let mut reader = BufReader::new(oversized.as_slice());
        let err = read_line_bounded(&mut reader, 1024)
            .await
            .expect_err("must reject oversized line");
        assert!(matches!(err, RelayError::LineTooLong { limit: 1024 }));
    }

    #[tokio::test]
    async fn relay_enforces_origin_host_bearer_session_isolation_fail_closed_and_ssrf_gates() {
        let relay = LoopbackToolRelay::start(LoopbackToolRelayConfig {
            max_header_bytes: 2048,
            ..Default::default()
        })
        .await
        .expect("start relay");

        // SSRF upstream rejected at registration.
        let ssrf_err = relay
            .register_tool(RelayToolRegistration {
                tool_handle: "internal".into(),
                upstream_url: "http://169.254.169.254/latest/meta-data/".into(),
                allowed_folders: HashSet::new(),
                allow_all_folders: false,
                auth: RelayToolAuth::None,
            })
            .expect_err("SSRF upstream must fail");
        assert!(matches!(
            ssrf_err,
            RelayError::UpstreamPolicyRejected { .. }
        ));

        relay
            .register_tool(RelayToolRegistration {
                tool_handle: "github".into(),
                upstream_url: "https://api.github.com/mcp".into(),
                allowed_folders: ["ws-a".to_string()].into_iter().collect(),
                allow_all_folders: false,
                auth: RelayToolAuth::None,
            })
            .expect("register public tool");

        relay
            .register_bot_grant(BotRelayGrant {
                bot_id: "bot-a".into(),
                owner_id: "owner-a".into(),
                token: "tok-secret-a".into(),
                folder: "ws-a".into(),
                allowed_tools: ["github".to_string()].into_iter().collect(),
                allow_all_tools: false,
            })
            .expect("grant bot-a");
        relay
            .register_bot_grant(BotRelayGrant {
                bot_id: "bot-b".into(),
                owner_id: "owner-b".into(),
                token: "tok-secret-b".into(),
                folder: "ws-a".into(),
                allowed_tools: ["github".to_string()].into_iter().collect(),
                allow_all_tools: false,
            })
            .expect("grant bot-b");
        relay
            .register_bot_grant(BotRelayGrant {
                bot_id: "bot-empty".into(),
                owner_id: "owner-empty".into(),
                token: "tok-secret-empty".into(),
                folder: "ws-a".into(),
                allowed_tools: HashSet::new(),
                allow_all_tools: false,
            })
            .expect("grant bot-empty");

        let addr = relay.addr();

        // 1. Oversized header rejected with 413.
        let huge_hdr = format!(
            "POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: {}\r\n\r\n",
            "X".repeat(4096)
        );
        let r_413 = raw_http_call(addr, huge_hdr.as_bytes()).await;
        assert!(
            r_413.starts_with("HTTP/1.1 413"),
            "expected 413, got: {r_413}"
        );

        // 2. Origin header rejected with 403.
        let r_origin = raw_http_call(
            addr,
            b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\n\r\n",
        )
        .await;
        assert!(r_origin.starts_with("HTTP/1.1 403"));

        // 3. Invalid Bearer rejected with 401.
        let r_401 = raw_http_call(
            addr,
            b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\n\r\n",
        )
        .await;
        assert!(r_401.starts_with("HTTP/1.1 401"));

        // 4. Empty allowed_tools is FAIL-CLOSED (returns 404 CREDENTIAL_ENDED).
        let r_empty = raw_http_call(
            addr,
            b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok-secret-empty\r\n\r\n",
        )
        .await;
        assert!(
            r_empty.starts_with("HTTP/1.1 404"),
            "expected 404 fail-closed, got: {r_empty}"
        );

        // 5. Cross-bot mcp-session-id hijacking blocked with 403.
        {
            let mut guard = relay.state.lock();
            assert!(guard.verify_or_bind_session("sess-shared-1", "bot-a", "github"));
        }
        let r_hijack = raw_http_call(
            addr,
            b"POST /github HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok-secret-b\r\nMcp-Session-Id: sess-shared-1\r\n\r\n",
        )
        .await;
        assert!(
            r_hijack.starts_with("HTTP/1.1 403"),
            "expected 403, got: {r_hijack}"
        );

        relay.shutdown().await;
    }
}
