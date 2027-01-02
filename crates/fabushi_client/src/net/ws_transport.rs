use crate::net::http_client::{HttpClientError, ensure_runtime_handle};
use crate::net::proxy::{ClientProxyConfig, open_tunneled_tcp};
use crate::net::ws_channel::WsChannel;
use futures::{SinkExt, StreamExt};
use fabushi_proto::ws::{WsClientFrame, WsServerFrame};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request as WsHandshakeRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderName, HeaderValue};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls_with_config, connect_async,
};
use tracing::{debug, info, warn};

/// Strips query strings, fragments, and embedded credentials from a WebSocket URL
/// so authentication tokens or secrets are never emitted to logs.
pub(crate) fn redact_ws_url_for_log(raw_url: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(raw_url) {
        parsed.set_query(None);
        parsed.set_fragment(None);
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.to_string();
    }
    let without_query = raw_url
        .split(['?', '#'])
        .next()
        .unwrap_or(raw_url);
    if let Some((scheme, rest)) = without_query.split_once("://") {
        if let Some((_, host_and_path)) = rest.split_once('@') {
            return format!("{scheme}://{host_and_path}");
        }
    }
    without_query.to_string()
}

pub(crate) fn build_ws_client_request(
    ws_url: &str,
    bearer_token: Option<&str>,
    device_id: Option<&str>,
) -> Result<WsHandshakeRequest, WsConnectError> {
    let mut req = ws_url
        .into_client_request()
        .map_err(|e| WsConnectError::Transport(format!("Invalid WebSocket request URL: {e}")))?;

    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        let auth_val = HeaderValue::from_str(&format!("Bearer {tok}")).map_err(|_| {
            WsConnectError::Transport("Invalid Authorization header value".to_string())
        })?;
        req.headers_mut().insert(AUTHORIZATION, auth_val);
    }

    if let Some(did) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
        let did_val = HeaderValue::from_str(did).map_err(|_| {
            WsConnectError::Transport("Invalid X-Device-Id header value".to_string())
        })?;
        req.headers_mut()
            .insert(HeaderName::from_static("x-device-id"), did_val);
    }

    Ok(req)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionStatus {
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
        next_retry_in_secs: u64,
    },
    Offline {
        reason: String,
    },
}

impl ConnectionStatus {
    pub fn is_connected(&self) -> bool {
        matches!(self, ConnectionStatus::Connected)
    }
}

pub const WS_HEARTBEAT_PING_INTERVAL: Duration = Duration::from_secs(45);
pub const WS_PONG_LIVENESS_TIMEOUT: Duration = Duration::from_secs(20);

pub type WsEgressGateFn = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

pub struct WsTransport {
    server_url: String,
    token: Arc<RwLock<Option<String>>>,
    token_notify: Arc<Notify>,
    device_id: Arc<RwLock<Option<String>>>,
    proxy: Arc<RwLock<Option<ClientProxyConfig>>>,
    egress_gate: Arc<RwLock<Option<WsEgressGateFn>>>,
    status_tx: watch::Sender<ConnectionStatus>,
    status_rx: watch::Receiver<ConnectionStatus>,
    ws_channel: WsChannel,
    is_running: Arc<RwLock<bool>>,
    generation: Arc<AtomicU64>,
    generation_tx: watch::Sender<u64>,
    active_task: Arc<Mutex<Option<AbortHandle>>>,
    lifecycle_lock: Mutex<()>,
    runtime_handle: Handle,
    max_reconnect_attempts: Arc<RwLock<u32>>,
    heartbeat_ping_interval: Arc<RwLock<Duration>>,
    pong_liveness_timeout: Arc<RwLock<Duration>>,
}

fn compute_jittered_delay(attempt: u32) -> Duration {
    // 1s * 2^attempt, capped at 30s
    let base_ms = 1000u64.saturating_mul(1u64 << attempt.min(5)).min(30_000);

    // Spread +/- 25% (range: 0.75 .. 1.25)
    let mut rand_bytes = [0u8; 4];
    let _ = getrandom::getrandom(&mut rand_bytes);
    let rand_val = u32::from_le_bytes(rand_bytes) as f64 / u32::MAX as f64;
    let jitter_factor = 0.75 + (rand_val * 0.50);
    let jittered_ms = ((base_ms as f64) * jitter_factor) as u64;

    Duration::from_millis(jittered_ms.max(500).min(30_000))
}

impl WsTransport {
    pub fn new(server_url: String, ws_channel: WsChannel) -> Self {
        Self::new_with_runtime(server_url, ws_channel, None)
    }

    pub fn new_with_runtime(
        server_url: String,
        ws_channel: WsChannel,
        runtime_handle: Option<Handle>,
    ) -> Self {
        Self::new_with_runtime_and_max_attempts(
            server_url,
            ws_channel,
            runtime_handle,
            crate::config::DEFAULT_MAX_RECONNECT_ATTEMPTS,
        )
    }

    pub fn new_with_runtime_and_max_attempts(
        server_url: String,
        ws_channel: WsChannel,
        runtime_handle: Option<Handle>,
        max_reconnect_attempts: u32,
    ) -> Self {
        let (status_tx, status_rx) = watch::channel(ConnectionStatus::Connecting);
        let (generation_tx, _) = watch::channel(0u64);
        Self {
            server_url,
            token: Arc::new(RwLock::new(None)),
            token_notify: Arc::new(Notify::new()),
            device_id: Arc::new(RwLock::new(None)),
            proxy: Arc::new(RwLock::new(None)),
            egress_gate: Arc::new(RwLock::new(None)),
            status_tx,
            status_rx,
            ws_channel,
            is_running: Arc::new(RwLock::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
            generation_tx,
            active_task: Arc::new(Mutex::new(None)),
            lifecycle_lock: Mutex::new(()),
            runtime_handle: ensure_runtime_handle(runtime_handle),
            max_reconnect_attempts: Arc::new(RwLock::new(max_reconnect_attempts)),
            heartbeat_ping_interval: Arc::new(RwLock::new(WS_HEARTBEAT_PING_INTERVAL)),
            pong_liveness_timeout: Arc::new(RwLock::new(WS_PONG_LIVENESS_TIMEOUT)),
        }
    }

    pub fn set_proxy(&self, proxy: Option<ClientProxyConfig>) {
        *self.proxy.write() = proxy;
    }

    pub fn proxy(&self) -> Option<ClientProxyConfig> {
        self.proxy.read().clone()
    }

    pub fn with_proxy(self, proxy: Option<ClientProxyConfig>) -> Self {
        self.set_proxy(proxy);
        self
    }

    pub fn set_egress_gate(&self, gate: Option<WsEgressGateFn>) {
        *self.egress_gate.write() = gate;
    }

    pub fn with_egress_gate(self, gate: Option<WsEgressGateFn>) -> Self {
        self.set_egress_gate(gate);
        self
    }

    pub fn set_device_id(&self, device_id: Option<String>) {
        let clean = device_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        *self.device_id.write() = clean;
    }

    pub fn device_id(&self) -> Option<String> {
        self.device_id.read().clone()
    }

    pub fn with_device_id(self, device_id: Option<String>) -> Self {
        self.set_device_id(device_id);
        self
    }

    pub fn max_reconnect_attempts(&self) -> u32 {
        *self.max_reconnect_attempts.read()
    }

    pub fn set_max_reconnect_attempts(&self, max: u32) {
        *self.max_reconnect_attempts.write() = max;
    }

    /// Configures client heartbeat ping interval and Pong liveness deadline.
    pub fn set_heartbeat_timeouts(&self, ping_interval: Duration, pong_timeout: Duration) {
        *self.heartbeat_ping_interval.write() = ping_interval.max(Duration::from_millis(50));
        *self.pong_liveness_timeout.write() = pong_timeout.max(Duration::from_millis(50));
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status_rx.borrow().clone()
    }

    pub fn is_connected(&self) -> bool {
        self.status().is_connected()
    }

    pub fn subscribe_status(&self) -> watch::Receiver<ConnectionStatus> {
        self.status_rx.clone()
    }

    pub fn set_token(&self, token: Option<String>) {
        *self.token.write() = token;
        self.token_notify.notify_waiters();
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().clone()
    }

    pub fn start(&self) {
        let _lifecycle = self.lifecycle_lock.lock();
        {
            let mut running = self.is_running.write();
            if *running {
                return;
            }
            *running = true;
        }

        if let Some(prev_abort) = self.active_task.lock().take() {
            prev_abort.abort();
        }

        let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.generation_tx.send(my_gen);
        let mut gen_rx = self.generation_tx.subscribe();
        let current_gen = Arc::clone(&self.generation);

        let server_url = self.server_url.clone();
        let token_slot = self.token.clone();
        let egress_gate_slot = self.egress_gate.clone();
        let token_notify = Arc::clone(&self.token_notify);
        let device_id_slot = self.device_id.clone();
        let proxy_slot = self.proxy.clone();
        let status_tx = self.status_tx.clone();
        let ws_channel = self.ws_channel.clone();
        let is_running = self.is_running.clone();
        let max_reconnect_attempts = self.max_reconnect_attempts.clone();
        let heartbeat_ping_interval = self.heartbeat_ping_interval.clone();
        let pong_liveness_timeout = self.pong_liveness_timeout.clone();

        let handle = Handle::try_current().unwrap_or_else(|_| self.runtime_handle.clone());
        let join_handle = handle.spawn(async move {
            let mut attempt = 0u32;
            let is_active = || *is_running.read() && current_gen.load(Ordering::SeqCst) == my_gen;

            while is_active() {
                let token = loop {
                    if !is_active() {
                        break None;
                    }
                    let token_notified = token_notify.notified();
                    tokio::pin!(token_notified);
                    token_notified.as_mut().enable();
                    if let Some(t) = token_slot
                        .read()
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                    {
                        break Some(t);
                    }
                    if is_active() {
                        let _ = status_tx.send(ConnectionStatus::Offline {
                            reason: "No authentication token configured".into(),
                        });
                    }
                    tokio::select! {
                        _ = token_notified => {}
                        _ = gen_rx.changed() => { break None; }
                    }
                };
                let Some(token) = token else {
                    break;
                };

                let ws_url = Self::format_ws_endpoint_url(&server_url);
                let redacted_url = redact_ws_url_for_log(&ws_url);
                let active_proxy = proxy_slot.read().clone();
                let active_device_id = device_id_slot.read().clone();
                if !is_active() { break; }
                let _ = status_tx.send(ConnectionStatus::Connecting);

                let maybe_gate = egress_gate_slot.read().clone();
                let gate_err = if let Some(gate) = maybe_gate {
                    tokio::select! {
                        res = (gate)() => res.err(),
                        _ = gen_rx.changed() => break,
                    }
                } else {
                    None
                };

                let connect_res = if let Some(reason) = gate_err {
                    Err(WsConnectError::Proxy(reason))
                } else {
                    tokio::select! {
                        res = connect_ws_with_proxy_and_headers(
                            &ws_url,
                            active_proxy.as_ref(),
                            Some(&token),
                            active_device_id.as_deref(),
                        ) => res,
                        _ = gen_rx.changed() => break,
                    }
                };

                match connect_res {
                    Ok(ws_stream) => {
                        if !is_active() { break; }
                        info!(
                            "WebSocket connected to {} (device_id={})",
                            redacted_url,
                            active_device_id.as_deref().unwrap_or("<none>")
                        );
                        attempt = 0;
                        let _ = status_tx.send(ConnectionStatus::Connected);

                        let (mut ws_write, mut ws_read) = ws_stream.split();
                        let (outbound_tx, mut outbound_rx) =
                            mpsc::unbounded_channel::<WsClientFrame>();
                        let (inbound_tx, inbound_rx) =
                            mpsc::unbounded_channel::<WsServerFrame>();
                        ws_channel.attach_channels(outbound_tx, inbound_rx);

                        let ping_every =
                            (*heartbeat_ping_interval.read()).max(Duration::from_millis(50));
                        let pong_timeout =
                            (*pong_liveness_timeout.read()).max(Duration::from_millis(50));
                        let mut ping_interval = tokio::time::interval_at(
                            tokio::time::Instant::now() + ping_every,
                            ping_every,
                        );
                        ping_interval
                            .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        let mut pending_ping_since: Option<tokio::time::Instant> = None;

                        loop {
                            if !is_active() { break; }
                            let pong_deadline_fut = async {
                                if let Some(sent_at) = pending_ping_since {
                                    tokio::time::sleep_until(sent_at + pong_timeout).await;
                                } else {
                                    std::future::pending::<()>().await;
                                }
                            };
                            tokio::select! {
                                _ = gen_rx.changed() => { break; }
                                _ = pong_deadline_fut => {
                                    warn!(
                                        timeout_ms = pong_timeout.as_millis() as u64,
                                        "WebSocket heartbeat Pong liveness timeout; closing stale socket to trigger reconnect"
                                    );
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(200),
                                        ws_write.close(),
                                    )
                                    .await;
                                    break;
                                }
                                _ = ping_interval.tick() => {
                                    let nonce = chrono::Utc::now().timestamp_millis() as u64;
                                    let ping_frame = WsClientFrame::Ping { nonce };
                                    if let Ok(json) = serde_json::to_string(&ping_frame) {
                                        if ws_write.send(Message::Text(json.into())).await.is_err() {
                                            warn!("Failed to send JSON ping frame; breaking socket loop");
                                            break;
                                        }
                                    }
                                    if ws_write.send(Message::Ping(Default::default())).await.is_err() {
                                        warn!("Failed to send WebSocket protocol ping frame; breaking socket loop");
                                        break;
                                    }
                                    if pending_ping_since.is_none() {
                                        pending_ping_since = Some(tokio::time::Instant::now());
                                    }
                                }
                                outbound_msg = outbound_rx.recv() => {
                                    match outbound_msg {
                                        Some(frame) => {
                                            if let Ok(json) = serde_json::to_string(&frame) {
                                                if ws_write.send(Message::Text(json.into())).await.is_err() {
                                                    if matches!(frame, WsClientFrame::MiniAppWebMcpResult(_)) {
                                                        ws_channel.requeue_webmcp_result(frame);
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                        None => break,
                                    }
                                }
                                inbound_msg = ws_read.next() => {
                                    match inbound_msg {
                                        Some(Ok(Message::Text(text))) => {
                                            pending_ping_since = None;
                                            match serde_json::from_str::<WsServerFrame>(&text) {
                                                Ok(frame) => {
                                                    let _ = inbound_tx.send(frame.clone());
                                                    ws_channel.dispatch_inbound(frame);
                                                }
                                                Err(e) => { warn!("Failed to decode WsServerFrame: {e}"); }
                                            }
                                        }
                                        Some(Ok(Message::Ping(payload))) => {
                                            pending_ping_since = None;
                                            if ws_write.send(Message::Pong(payload)).await.is_err() {
                                                break;
                                            }
                                        }
                                        Some(Ok(Message::Pong(_))) => {
                                            pending_ping_since = None;
                                        }
                                        Some(Ok(Message::Close(_))) | None => break,
                                        Some(Err(e)) => { debug!("WebSocket stream error: {e}"); break; }
                                        _ => {}
                                    }
                                }
                            }
                        }

                        ws_channel.detach_outbound();
                        while let Ok(unsent) = outbound_rx.try_recv() {
                            if matches!(unsent, WsClientFrame::MiniAppWebMcpResult(_)) {
                                ws_channel.requeue_webmcp_result(unsent);
                            }
                        }
                    }
                    Err(WsConnectError::Unauthorized) => {
                        warn!("WebSocket handshake rejected with HTTP 401 Unauthorized. Token revoked or invalid.");
                        if is_active() {
                            let _ = status_tx.send(ConnectionStatus::Offline {
                                reason: "Session unauthorized (401)".into(),
                            });
                            *is_running.write() = false;
                        }
                        break;
                    }
                    Err(e) => {
                        warn!("WebSocket connect failure for {}: {e}", redacted_url);
                        if matches!(e, WsConnectError::Proxy(_)) && is_active() {
                            let _ = status_tx.send(ConnectionStatus::Offline { reason: e.to_string() });
                        }
                    }
                }

                if !is_active() { break; }

                attempt += 1;
                let max_attempts = *max_reconnect_attempts.read();
                if max_attempts > 0 && attempt > max_attempts {
                    warn!("WebSocket reconnection exceeded max attempts ({}). Terminating loop.", max_attempts);
                    if is_active() {
                        let _ = status_tx.send(ConnectionStatus::Offline {
                            reason: "Max reconnection attempts exceeded".into(),
                        });
                        *is_running.write() = false;
                    }
                    break;
                }

                let retry_delay = compute_jittered_delay(attempt);
                let retry_secs = retry_delay.as_secs().max(1);
                if !is_active() { break; }
                let _ = status_tx.send(ConnectionStatus::Reconnecting { attempt, next_retry_in_secs: retry_secs });

                tokio::select! { _ = tokio::time::sleep(retry_delay) => {} _ = gen_rx.changed() => { break; } }
            }
        });
        *self.active_task.lock() = Some(join_handle.abort_handle());
    }

    pub fn stop(&self) {
        let _lifecycle = self.lifecycle_lock.lock();
        *self.is_running.write() = false;
        let next_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.generation_tx.send(next_gen);
        if let Some(abort) = self.active_task.lock().take() {
            abort.abort();
        }
        self.ws_channel.detach_outbound();
        let _ = self.status_tx.send(ConnectionStatus::Offline {
            reason: "Client disconnected".into(),
        });
    }

    /// Formats the canonical WebSocket endpoint URL without embedding any auth token in the query string.
    pub fn format_ws_endpoint_url(http_base: &str) -> String {
        let clean = http_base.trim().trim_end_matches('/');
        let base = if clean.starts_with("https://") {
            clean.replacen("https://", "wss://", 1)
        } else if clean.starts_with("http://") {
            clean.replacen("http://", "ws://", 1)
        } else {
            format!("ws://{}", clean)
        };
        format!("{}/api/v1/ws", base)
    }

    /// Preserved helper signature; returns the clean WebSocket endpoint URL without leaking `token`
    /// into URL query parameters (authentication is sent via the `Authorization: Bearer` header).
    pub fn format_ws_url(http_base: &str, _token: &str) -> String {
        Self::format_ws_endpoint_url(http_base)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WsConnectError {
    #[error("WebSocket unauthorized (401)")]
    Unauthorized,
    #[error("Proxy tunnel error: {0}")]
    Proxy(String),
    #[error("WebSocket handshake/transport error: {0}")]
    Transport(String),
}

impl From<tokio_tungstenite::tungstenite::Error> for WsConnectError {
    fn from(err: tokio_tungstenite::tungstenite::Error) -> Self {
        match &err {
            tokio_tungstenite::tungstenite::Error::Http(resp)
                if resp.status()
                    == tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED =>
            {
                WsConnectError::Unauthorized
            }
            _ => WsConnectError::Transport(err.to_string()),
        }
    }
}

pub async fn connect_ws_with_proxy(
    ws_url: &str,
    proxy: Option<&ClientProxyConfig>,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, WsConnectError> {
    connect_ws_with_proxy_and_headers(ws_url, proxy, None, None).await
}

pub async fn connect_ws_with_proxy_and_headers(
    ws_url: &str,
    proxy: Option<&ClientProxyConfig>,
    bearer_token: Option<&str>,
    device_id: Option<&str>,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, WsConnectError> {
    crate::ensure_rustls_crypto_provider();
    match proxy {
        None => {
            let req = build_ws_client_request(ws_url, bearer_token, device_id)?;
            let (stream, _) = connect_async(req).await?;
            Ok(stream)
        }
        Some(cfg) if cfg.is_direct() => {
            let req = build_ws_client_request(ws_url, bearer_token, device_id)?;
            let (stream, _) = connect_async(req).await?;
            Ok(stream)
        }
        Some(cfg) => {
            let parsed = reqwest::Url::parse(ws_url)
                .map_err(|e| WsConnectError::Proxy(format!("Invalid WebSocket URL: {e}")))?;
            let host = parsed
                .host_str()
                .ok_or_else(|| WsConnectError::Proxy("WebSocket URL missing host".into()))?
                .trim_matches(|c| c == '[' || c == ']')
                .to_string();
            let port = parsed.port_or_known_default().unwrap_or_else(|| {
                if parsed.scheme().eq_ignore_ascii_case("wss") {
                    443
                } else {
                    80
                }
            });
            match open_tunneled_tcp(&host, port, cfg).await {
                Ok(tcp) => {
                    let req = build_ws_client_request(ws_url, bearer_token, device_id)?;
                    let (ws_stream, _) =
                        client_async_tls_with_config(req, tcp, None, None).await?;
                    Ok(ws_stream)
                }
                Err(HttpClientError::Proxy(msg)) if cfg.fallback_to_direct => {
                    warn!("Proxy tunnel failed ({msg}); falling back to direct WS connection");
                    let req = build_ws_client_request(ws_url, bearer_token, device_id)?;
                    let (stream, _) = connect_async(req).await?;
                    Ok(stream)
                }
                Err(e) => Err(WsConnectError::Proxy(e.to_string())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{
        Request as ServerRequest, Response as ServerResponse,
    };

    #[test]
    fn ws_url_formatting_and_redaction_never_expose_tokens() {
        let url = WsTransport::format_ws_url("https://api.fabushi.example/", "super-secret-token");
        assert_eq!(url, "wss://api.fabushi.example/api/v1/ws");
        assert!(!url.contains("super-secret-token"));
        assert!(!url.contains("?token="));

        let redacted = redact_ws_url_for_log(
            "wss://user:pass@relay.fabushi.example:8443/api/v1/tailnet/derp?token=secret123&foo=bar#frag",
        );
        assert_eq!(
            redacted,
            "wss://relay.fabushi.example:8443/api/v1/tailnet/derp"
        );
        assert!(!redacted.contains("secret123"));
        assert!(!redacted.contains("pass"));
    }

    #[tokio::test]
    async fn ws_connect_sends_bearer_and_device_id_headers_without_query_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let (hdr_tx, hdr_rx) = tokio::sync::oneshot::channel::<(String, Option<String>, Option<String>)>();
        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut tx = Some(hdr_tx);
            let _ws = accept_hdr_async(stream, move |req: &ServerRequest, resp: ServerResponse| {
                let uri = req.uri().to_string();
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let did = req
                    .headers()
                    .get("x-device-id")
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                if let Some(ch) = tx.take() {
                    let _ = ch.send((uri, auth, did));
                }
                Ok(resp)
            })
            .await
            .expect("accept ws");
        });

        let ws_url = format!("ws://{addr}/api/v1/ws");
        let _client_ws = connect_ws_with_proxy_and_headers(
            &ws_url,
            None,
            Some("tok_live_98765"),
            Some("dev-ts-abcdef0123456789"),
        )
        .await
        .expect("ws connect");

        let (uri, auth, did) = hdr_rx.await.expect("headers received");
        assert_eq!(uri, "/api/v1/ws");
        assert!(!uri.contains("tok_live_98765"));
        assert_eq!(auth.as_deref(), Some("Bearer tok_live_98765"));
        assert_eq!(did.as_deref(), Some("dev-ts-abcdef0123456789"));

        let _ = server_task.await;
    }

    #[tokio::test]
    async fn ws_transport_heartbeat_is_45s_and_set_token_wakes_immediately() {
        assert_eq!(WS_HEARTBEAT_PING_INTERVAL, Duration::from_secs(45));
        assert!(WS_HEARTBEAT_PING_INTERVAL < Duration::from_secs(60));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let _ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept ws");
            tokio::time::sleep(Duration::from_millis(300)).await;
        });

        let transport = WsTransport::new_with_runtime(
            format!("http://{addr}"),
            WsChannel::new(),
            Some(Handle::current()),
        );
        let mut status_rx = transport.subscribe_status();
        transport.start();

        // Wait until parked in Offline (missing token).
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if matches!(status_rx.borrow().clone(), ConnectionStatus::Offline { .. }) {
                    break;
                }
                let _ = status_rx.changed().await;
            }
        })
        .await
        .expect("should report Offline while token is empty");

        // Providing a token must wake the parked task immediately (< 250ms, well below the old 500ms poll!).
        let t0 = std::time::Instant::now();
        transport.set_token(Some("tok_wake_fast".into()));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if status_rx.borrow().is_connected() {
                    break;
                }
                let _ = status_rx.changed().await;
            }
        })
        .await
        .expect("should connect promptly after set_token");
        assert!(
            t0.elapsed() < Duration::from_millis(450),
            "set_token should wake immediately via Notify, took {:?}",
            t0.elapsed()
        );

        transport.stop();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn ws_transport_pong_liveness_timeout_reconnects_and_flushes_webmcp_result() {
        use fabushi_proto::miniapp_contracts::MiniAppWebMcpResponse;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let (flushed_tx, flushed_rx) = tokio::sync::oneshot::channel::<MiniAppWebMcpResponse>();
        let server_task = tokio::spawn(async move {
            // Connection 1: accept handshake but never read/reply (simulates half-open blackhole).
            let (stream1, _) = listener.accept().await.expect("accept conn 1");
            let _ws1 = tokio_tungstenite::accept_async(stream1)
                .await
                .expect("accept ws 1");

            // Connection 2: after client Pong timeout triggers reconnect, receive flushed result.
            let (stream2, _) = listener.accept().await.expect("accept conn 2");
            let mut ws2 = tokio_tungstenite::accept_async(stream2)
                .await
                .expect("accept ws 2");
            while let Some(Ok(msg)) = ws2.next().await {
                if let Message::Text(text) = msg {
                    if let Ok(WsClientFrame::MiniAppWebMcpResult(resp)) =
                        serde_json::from_str::<WsClientFrame>(&text)
                    {
                        let _ = flushed_tx.send(resp);
                        break;
                    }
                }
            }
        });

        let ws_channel = WsChannel::new();
        let transport = WsTransport::new_with_runtime(
            format!("http://{addr}"),
            ws_channel.clone(),
            Some(Handle::current()),
        );
        transport.set_heartbeat_timeouts(Duration::from_millis(80), Duration::from_millis(120));
        transport.set_token(Some("tok_liveness_test".into()));
        let mut status_rx = transport.subscribe_status();
        transport.start();

        // Wait for initial connection.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if status_rx.borrow().is_connected() {
                    break;
                }
                let _ = status_rx.changed().await;
            }
        })
        .await
        .expect("initial ws connect");

        // Unresponsive server must trigger Pong liveness timeout -> Reconnecting promptly.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if matches!(
                    status_rx.borrow().clone(),
                    ConnectionStatus::Reconnecting { .. }
                ) {
                    break;
                }
                let _ = status_rx.changed().await;
            }
        })
        .await
        .expect("pong liveness timeout must trigger Reconnecting");

        // Send a WebMCP result during the reconnect window; it must buffer and flush on conn 2.
        assert!(ws_channel.send(WsClientFrame::MiniAppWebMcpResult(
            MiniAppWebMcpResponse {
                request_id: "wmcp_reconnect_flush_1".to_string(),
                ok: true,
                ..Default::default()
            }
        )));

        let flushed = tokio::time::timeout(Duration::from_secs(6), flushed_rx)
            .await
            .expect("flushed WebMCP result timeout")
            .expect("flushed WebMCP result channel");
        assert_eq!(flushed.request_id, "wmcp_reconnect_flush_1");
        assert!(flushed.ok);

        transport.stop();
        let _ = server_task.await;
    }
}
