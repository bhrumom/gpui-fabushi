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
use reqwest::header::{HeaderName, HeaderValue};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::relay_handler::handle_connection;
pub use super::relay_http::read_line_bounded;
use crate::engine::p0::{bounded_diag_snippet, redact_url_for_log, validate_safe_identifier};
use crate::security::http_client::SafeHttpClient;
use crate::security::policy::{SafeHttpConfig, SafeHttpPolicy};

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
    #[error("invalid loopback relay configuration: {0}")]
    InvalidConfiguration(String),
    #[error("line or header exceeded maximum byte budget ({limit} bytes)")]
    LineTooLong { limit: usize },
    #[error("malformed HTTP/1.1 request: {0}")]
    MalformedRequest(String),
    #[error("unexpected EOF while reading HTTP stream")]
    UnexpectedEof,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error(
        "invalid grant: bot_id, owner_id, and token must be non-empty. Fix: provide non-empty `bot_id`, `owner_id`, and a high-entropy bearer `token`"
    )]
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
pub(super) struct RelayState {
    grants: HashMap<String, (BotRelayGrant, CancellationToken)>,
    pub(super) tools: HashMap<String, RelayToolRegistration>,
    sessions: HashMap<String, SessionBinding>,
    session_order: VecDeque<String>,
    owner_semaphores: HashMap<String, Arc<Semaphore>>,
    owner_rate_windows: HashMap<String, VecDeque<Instant>>,
}

impl RelayState {
    pub(super) fn authenticate_token(
        &self,
        bearer: &str,
    ) -> Option<(BotRelayGrant, CancellationToken)> {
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

    pub(super) fn verify_or_bind_session(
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

    pub(super) fn admit_owner(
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
        if config.header_read_timeout.is_zero() {
            return Err(RelayError::InvalidConfiguration(
                "header_read_timeout must be > 0ms. Fix: use DEFAULT_HEADER_READ_TIMEOUT (10s)"
                    .into(),
            ));
        }
        if config.body_read_timeout.is_zero() {
            return Err(RelayError::InvalidConfiguration(
                "body_read_timeout must be > 0ms. Fix: use DEFAULT_BODY_READ_TIMEOUT (30s)".into(),
            ));
        }
        if config.max_header_bytes < 1024 {
            return Err(RelayError::InvalidConfiguration(format!(
                "max_header_bytes={} is too small (expected >= 1024). Fix: use MAX_REQUEST_HEADER_BYTES (65536)",
                config.max_header_bytes
            )));
        }
        if config.max_body_bytes == 0 {
            return Err(RelayError::InvalidConfiguration(
                "max_body_bytes must be > 0. Fix: use MAX_REQUEST_BODY_BYTES (4 MiB)".into(),
            ));
        }
        if config.per_owner_rate_limit == 0 || config.rate_window.is_zero() {
            return Err(RelayError::InvalidConfiguration(format!(
                "per_owner_rate_limit ({}) and rate_window ({:?}) must both be positive. Fix: set e.g. 120 requests per 60s",
                config.per_owner_rate_limit, config.rate_window
            )));
        }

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

        tracing::info!(
            listen_addr = %addr,
            phase = "relay_started",
            "Started Fabushi loopback tool relay"
        );

        let loop_state = Arc::clone(&state);
        let loop_shutdown = shutdown.clone();
        let cfg = Arc::new(config);
        let server_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = loop_shutdown.cancelled() => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let s = Arc::clone(&loop_state);
                                let c = Arc::clone(&cfg);
                                let client = Arc::clone(&http_client);
                                tokio::spawn(async move {
                                    if let Err(err) = handle_connection(stream, s, c, client).await {
                                        tracing::warn!(
                                            phase = "relay_connection_io",
                                            error_code = "relay_connection_error",
                                            error = %bounded_diag_snippet(&err.to_string(), 240),
                                            "Loopback tool relay connection terminated with I/O error"
                                        );
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!(
                                    phase = "relay_accept",
                                    error_code = "relay_accept_transient_error",
                                    error = %err,
                                    "Transient accept() error on loopback tool relay; backing off 50ms"
                                );
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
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
        let bot_id = grant.bot_id.clone();
        let owner_id = grant.owner_id.clone();
        let mut guard = self.state.lock();
        guard
            .grants
            .insert(grant.bot_id.clone(), (grant, CancellationToken::new()));
        tracing::info!(
            bot_id = %bot_id,
            owner_id = %owner_id,
            phase = "relay_grant_registered",
            "Registered loopback tool relay bot grant"
        );
        Ok(())
    }

    /// Registers an upstream HTTP tool after validating its handle, URL against [`SafeHttpPolicy`],
    /// and any static headers so misconfigurations fail fast at step 1 instead of silently dropping headers.
    pub fn register_tool(&self, reg: RelayToolRegistration) -> Result<(), RelayError> {
        validate_safe_identifier(
            "tool_handle",
            &reg.tool_handle,
            128,
            "use a URL path-segment identifier such as `github` or `linear-mcp`",
        )
        .map_err(RelayError::InvalidConfiguration)?;

        if let RelayToolAuth::StaticHeaders(ref headers) = reg.auth {
            for (k, v) in headers {
                HeaderName::from_bytes(k.as_bytes()).map_err(|_| {
                    RelayError::InvalidConfiguration(format!(
                        "invalid HTTP header name in StaticHeaders `{}` for tool `{}`. Fix: use RFC 7230 token characters without spaces or CRLF",
                        bounded_diag_snippet(k, 40),
                        reg.tool_handle
                    ))
                })?;
                HeaderValue::from_str(v).map_err(|_| {
                    RelayError::InvalidConfiguration(format!(
                        "invalid HTTP header value in StaticHeaders for header `{k}` on tool `{}`. Fix: remove CR/LF or non-visible control characters",
                        reg.tool_handle
                    ))
                })?;
            }
        }

        SafeHttpPolicy::validate_url_syntax(&reg.upstream_url).map_err(|e| {
            RelayError::UpstreamPolicyRejected {
                url: redact_url_for_log(&reg.upstream_url),
                reason: e.to_string(),
            }
        })?;
        let handle = reg.tool_handle.clone();
        let redacted_url = redact_url_for_log(&reg.upstream_url);
        self.state.lock().tools.insert(reg.tool_handle.clone(), reg);
        tracing::info!(
            tool = %handle,
            upstream_url = %redacted_url,
            phase = "relay_tool_registered",
            "Registered upstream tool in loopback relay"
        );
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
            tracing::info!(
                bot_id = %bot_id,
                owner_id = %owner_id,
                phase = "relay_grant_revoked",
                "Revoked bot grant and cancelled in-flight relay requests"
            );
        }
    }

    pub async fn shutdown(self) {
        self.shutdown.cancel();
        self.server_task.abort();
        let _ = self.server_task.await;
    }
}

#[cfg(test)]
#[path = "tool_relay_tests.rs"]
mod tests;
