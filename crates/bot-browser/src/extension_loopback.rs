//! Local loopback WebSocket server (`127.0.0.1:<port>/v1/fabushi/ext`), `0600` discovery file
//! (`~/.fabushi/extension_bridge.json`), and Chrome Native Messaging manifest generator
//! (`com.fabushi.extension_host`).

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use zeroize::Zeroizing;

use crate::extension_hub::{ExtensionHub, ExtensionSessionRegistration};
use crate::extension_protocol::{
    EXTENSION_CLIENT_KIND, EXTENSION_DEFAULT_HEARTBEAT_MS, EXTENSION_DEFAULT_PRESENCE_TTL_MS,
    EXTENSION_HOST_CAPABILITIES, EXTENSION_LOOPBACK_WS_PATH, EXTENSION_MAX_WIRE_FRAME_BYTES,
    EXTENSION_NATIVE_HOST_NAME, EXTENSION_PROTOCOL_NAME, EXTENSION_PROTOCOL_VERSION, ExtAuthProof,
    ExtWireFrame, OriginValidationPolicy, ValidatedWsOrigin, generate_random_hex_bytes,
    is_valid_extension_id, validate_extension_ws_origin, validate_ws_request_no_query_tokens,
    verify_extension_hmac_hex,
};
use crate::types::BotBrowserError;

const DEFAULT_AUTH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVERY_FILE_NAME: &str = "extension_bridge.json";

/// JSON structure persisted to `~/.fabushi/extension_bridge.json` (mode `0600` on Unix).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionBridgeDiscovery {
    pub port: u16,
    pub ws_url: String,
    pub host_id: String,
    pub session_secret: String,
    pub updated_at: String,
}

impl std::fmt::Debug for ExtensionBridgeDiscovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionBridgeDiscovery")
            .field("port", &self.port)
            .field("ws_url", &self.ws_url)
            .field("host_id", &self.host_id)
            .field("session_secret", &"[REDACTED]")
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// Chrome/Chromium Native Messaging host manifest (`com.fabushi.extension_host`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeMessagingManifest {
    pub name: String,
    pub description: String,
    pub path: String,
    #[serde(rename = "type")]
    pub host_type: String,
    pub allowed_origins: Vec<String>,
}

/// Builds a Chrome/Chromium Native Messaging host manifest for `com.fabushi.extension_host`.
pub fn build_native_messaging_manifest(
    host_path: impl AsRef<Path>,
    allowed_extension_ids: &[String],
) -> Result<NativeMessagingManifest, BotBrowserError> {
    let path_str = host_path.as_ref().to_string_lossy().trim().to_string();
    if path_str.is_empty() {
        return Err(BotBrowserError::InvalidOrigin("native messaging host_path cannot be empty".into()));
    }
    let mut seen = HashSet::new();
    let mut allowed_origins = Vec::new();
    for raw in allowed_extension_ids {
        let stripped = raw.trim().strip_prefix("chrome-extension://").unwrap_or(raw.trim()).trim_end_matches('/');
        if !is_valid_extension_id(stripped) {
            return Err(BotBrowserError::InvalidOrigin(format!("invalid extension id '{raw}'")));
        }
        let origin = format!("chrome-extension://{stripped}/");
        if seen.insert(origin.clone()) {
            allowed_origins.push(origin);
        }
    }
    if allowed_origins.is_empty() {
        return Err(BotBrowserError::InvalidOrigin("native messaging requires >= 1 extension id".into()));
    }
    Ok(NativeMessagingManifest {
        name: EXTENSION_NATIVE_HOST_NAME.to_string(),
        description: "Fabushi local Chrome extension bridge discovery host".to_string(),
        path: path_str,
        host_type: "stdio".to_string(),
        allowed_origins,
    })
}

/// Resolves `~/.fabushi/extension_bridge.json` (honoring `FABUSHI_CONFIG_DIR` / `FABUSHI_HOME`).
pub fn default_extension_bridge_discovery_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("FABUSHI_CONFIG_DIR")
        .or_else(|| std::env::var_os("FABUSHI_HOME"))
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir).join(DISCOVERY_FILE_NAME));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|s| !s.is_empty())?;
    Some(PathBuf::from(home).join(".fabushi").join(DISCOVERY_FILE_NAME))
}

/// Writes `discovery` atomically with `0600` file permissions (`0700` parent dir) on Unix.
pub fn write_extension_bridge_discovery(
    path: &Path,
    discovery: &ExtensionBridgeDiscovery,
) -> Result<(), BotBrowserError> {
    let parent = path
        .parent()
        .ok_or_else(|| BotBrowserError::Io(format!("discovery path '{}' has no parent", path.display())))?;
    ensure_private_dir(parent)?;
    let payload = serde_json::to_vec_pretty(discovery)
        .map_err(|e| BotBrowserError::Io(format!("serialize discovery JSON failed: {e}")))?;
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or(DISCOVERY_FILE_NAME),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    {
        let mut file = open_private_file(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(BotBrowserError::Io(format!("install discovery file failed: {err}")));
    }
    enforce_private_file_mode(path)
}

pub fn read_extension_bridge_discovery(path: &Path) -> Result<ExtensionBridgeDiscovery, BotBrowserError> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes)
        .map_err(|e| BotBrowserError::Io(format!("invalid discovery JSON in '{}': {e}", path.display())))
}

pub fn remove_extension_bridge_discovery(path: &Path) -> Result<(), BotBrowserError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BotBrowserError::Io(e.to_string())),
    }
}

/// Handles a single Chrome Native Messaging JSON request (`get_bridge_config` / `ping`).
pub fn handle_native_messaging_request(discovery_path: &Path, request: &serde_json::Value) -> serde_json::Value {
    let op = request
        .get("type")
        .or_else(|| request.get("op"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("get_bridge_config");
    match op {
        "ping" => serde_json::json!({
            "ok": true,
            "protocol": EXTENSION_PROTOCOL_NAME,
            "protocol_version": EXTENSION_PROTOCOL_VERSION,
        }),
        "get_bridge_config" => match read_extension_bridge_discovery(discovery_path) {
            Ok(d) => serde_json::json!({
                "ok": true,
                "protocol": EXTENSION_PROTOCOL_NAME,
                "protocol_version": EXTENSION_PROTOCOL_VERSION,
                "port": d.port,
                "ws_url": d.ws_url,
                "host_id": d.host_id,
                "session_secret": d.session_secret,
                "updated_at": d.updated_at,
            }),
            Err(e) => serde_json::json!({ "ok": false, "error": "bridge_unavailable", "message": e.to_string() }),
        },
        other => serde_json::json!({ "ok": false, "error": "unsupported_op", "message": format!("unsupported op '{other}'") }),
    }
}

#[derive(Debug, Clone)]
pub struct ExtensionLoopbackConfig {
    pub bind_port: u16,
    pub host_id: String,
    pub local_member_id: String,
    pub discovery_path: Option<PathBuf>,
    pub write_discovery_file: bool,
    pub origin_policy: OriginValidationPolicy,
    pub auth_timeout: Duration,
}

impl Default for ExtensionLoopbackConfig {
    fn default() -> Self {
        Self {
            bind_port: 0,
            host_id: format!("fabushi-host-{}", uuid::Uuid::new_v4().simple()),
            local_member_id: "local".to_string(),
            discovery_path: default_extension_bridge_discovery_path(),
            write_discovery_file: true,
            origin_policy: OriginValidationPolicy::default(),
            auth_timeout: DEFAULT_AUTH_HANDSHAKE_TIMEOUT,
        }
    }
}

/// Running local loopback WebSocket server bridging Chrome extension <-> [`ExtensionHub`].
pub struct ExtensionLoopbackServer {
    local_addr: SocketAddr,
    ws_url: String,
    host_id: String,
    local_member_id: String,
    hub: Arc<ExtensionHub>,
    session_secret: Arc<RwLock<Zeroizing<String>>>,
    discovery_path: Option<PathBuf>,
    write_discovery_file: bool,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for ExtensionLoopbackServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionLoopbackServer")
            .field("local_addr", &self.local_addr)
            .field("ws_url", &self.ws_url)
            .field("host_id", &self.host_id)
            .field("local_member_id", &self.local_member_id)
            .finish()
    }
}

impl ExtensionLoopbackServer {
    pub async fn start(hub: Arc<ExtensionHub>, config: ExtensionLoopbackConfig) -> Result<Self, BotBrowserError> {
        let listener = TcpListener::bind(("127.0.0.1", config.bind_port)).await.map_err(|e| {
            BotBrowserError::Io(format!("failed to bind 127.0.0.1:{}: {e}", config.bind_port))
        })?;
        let local_addr = listener.local_addr()?;
        let ws_url = format!("ws://127.0.0.1:{}{}", local_addr.port(), EXTENSION_LOOPBACK_WS_PATH);
        let session_secret = Arc::new(RwLock::new(Zeroizing::new(generate_random_hex_bytes(32)?)));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let server = Self {
            local_addr,
            ws_url,
            host_id: config.host_id.clone(),
            local_member_id: config.local_member_id.clone(),
            hub: hub.clone(),
            session_secret: session_secret.clone(),
            discovery_path: config.discovery_path.clone(),
            write_discovery_file: config.write_discovery_file,
            shutdown_tx,
            accept_task: Mutex::new(None),
        };
        if server.write_discovery_file {
            if let Some(ref path) = server.discovery_path {
                write_extension_bridge_discovery(path, &server.discovery_snapshot())?;
            }
        }
        let ctx = Arc::new(AcceptContext {
            hub,
            host_id: config.host_id,
            local_member_id: config.local_member_id,
            session_secret,
            origin_policy: config.origin_policy,
            auth_timeout: config.auth_timeout,
        });
        *server.accept_task.lock() = Some(tokio::spawn(run_accept_loop(listener, ctx, shutdown_rx)));
        Ok(server)
    }

    pub fn local_addr(&self) -> SocketAddr { self.local_addr }
    pub fn port(&self) -> u16 { self.local_addr.port() }
    pub fn ws_url(&self) -> &str { &self.ws_url }
    pub fn host_id(&self) -> &str { &self.host_id }
    pub fn local_member_id(&self) -> &str { &self.local_member_id }
    pub fn hub(&self) -> &Arc<ExtensionHub> { &self.hub }
    pub fn discovery_path(&self) -> Option<&Path> { self.discovery_path.as_deref() }

    pub fn discovery_snapshot(&self) -> ExtensionBridgeDiscovery {
        ExtensionBridgeDiscovery {
            port: self.local_addr.port(),
            ws_url: self.ws_url.clone(),
            host_id: self.host_id.clone(),
            session_secret: self.session_secret.read().as_str().to_string(),
            updated_at: Utc::now().to_rfc3339(),
        }
    }

    /// Rotates the HMAC session secret atomically, updates the `0600` discovery file, and
    /// optionally disconnects existing local sessions so extensions must re-authenticate.
    pub fn rotate_secret(&self, disconnect_existing: bool) -> Result<ExtensionBridgeDiscovery, BotBrowserError> {
        *self.session_secret.write() = Zeroizing::new(generate_random_hex_bytes(32)?);
        let discovery = self.discovery_snapshot();
        if self.write_discovery_file {
            if let Some(ref path) = self.discovery_path {
                write_extension_bridge_discovery(path, &discovery)?;
            }
        }
        if disconnect_existing {
            self.hub.disconnect_member_sessions(&self.local_member_id);
        }
        Ok(discovery)
    }

    pub async fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        let handle = self.accept_task.lock().take();
        if let Some(h) = handle {
            let _ = h.await;
        }
        self.hub.disconnect_member_sessions(&self.local_member_id);
        if self.write_discovery_file {
            if let Some(ref path) = self.discovery_path {
                let _ = remove_extension_bridge_discovery(path);
            }
        }
    }
}

impl Drop for ExtensionLoopbackServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(h) = self.accept_task.lock().take() {
            h.abort();
        }
    }
}

struct AcceptContext {
    hub: Arc<ExtensionHub>,
    host_id: String,
    local_member_id: String,
    session_secret: Arc<RwLock<Zeroizing<String>>>,
    origin_policy: OriginValidationPolicy,
    auth_timeout: Duration,
}

async fn run_accept_loop(
    listener: TcpListener,
    ctx: Arc<AcceptContext>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() { break; }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let c = ctx.clone();
                        let s = shutdown_rx.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(stream, c, s).await {
                                tracing::debug!(error = %err, "extension loopback connection closed");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "extension loopback accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn handle_connection(
    stream: TcpStream,
    ctx: Arc<AcceptContext>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), BotBrowserError> {
    let validated_origin = Arc::new(Mutex::new(None::<ValidatedWsOrigin>));
    let origin_slot = validated_origin.clone();
    let origin_policy = ctx.origin_policy.clone();

    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(EXTENSION_MAX_WIRE_FRAME_BYTES);
    ws_config.max_frame_size = Some(EXTENSION_MAX_WIRE_FRAME_BYTES);

    let ws_stream = accept_hdr_async_with_config(
        stream,
        move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            if req.uri().path() != EXTENSION_LOOPBACK_WS_PATH {
                return Err(http_err(StatusCode::NOT_FOUND, "extension bridge endpoint not found"));
            }
            if let Err(err) = validate_ws_request_no_query_tokens(req.uri().query()) {
                return Err(http_err(StatusCode::BAD_REQUEST, &err.to_string()));
            }
            let origin_hdr = req.headers().get("origin").and_then(|v| v.to_str().ok());
            match validate_extension_ws_origin(origin_hdr, &origin_policy) {
                Ok(valid) => {
                    *origin_slot.lock() = Some(valid);
                    Ok(resp)
                }
                Err(err) => Err(http_err(StatusCode::FORBIDDEN, &err.to_string())),
            }
        },
        Some(ws_config),
    )
    .await
    .map_err(|e| BotBrowserError::Cdp(format!("extension WS handshake failed: {e}")))?;

    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let nonce = generate_random_hex_bytes(32)?;
    let challenge = ExtWireFrame::AuthChallenge {
        nonce: nonce.clone(),
        protocol_version: EXTENSION_PROTOCOL_VERSION,
        host_id: ctx.host_id.clone(),
    };
    ws_sink
        .send(Message::Text(challenge.to_json_bounded()?.into()))
        .await
        .map_err(|e| BotBrowserError::Cdp(format!("send auth_challenge failed: {e}")))?;

    let first_msg = tokio::time::timeout(ctx.auth_timeout, ws_source.next())
        .await
        .map_err(|_| BotBrowserError::PermissionDenied("extension auth handshake timed out".into()))?;
    let raw_hello = match first_msg {
        Some(Ok(Message::Text(text))) => text.to_string(),
        Some(Ok(_)) => {
            send_auth_error(&mut ws_sink, "invalid_frame", "expected text auth_hello frame").await;
            return Err(BotBrowserError::PermissionDenied("expected text auth_hello frame".into()));
        }
        _ => return Err(BotBrowserError::PermissionDenied("connection closed before auth_hello".into())),
    };

    let hello = match ExtWireFrame::parse_bounded(&raw_hello) {
        Ok(f) => f,
        Err(err) => {
            send_auth_error(&mut ws_sink, "invalid_frame", &err.to_string()).await;
            return Err(err);
        }
    };
    let origin_snapshot = validated_origin.lock().clone();
    let reg = match verify_hello(&ctx, &nonce, origin_snapshot.as_ref(), hello) {
        Ok(reg) => reg,
        Err((code, msg)) => {
            send_auth_error(&mut ws_sink, code, &msg).await;
            return Err(BotBrowserError::PermissionDenied(msg));
        }
    };

    let (session_id, mut outbound_rx) = ctx.hub.register_session(reg);
    let auth_ok = ExtWireFrame::AuthOk {
        session_id: session_id.clone(),
        host_capabilities: EXTENSION_HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
        heartbeat_ms: EXTENSION_DEFAULT_HEARTBEAT_MS,
        presence_ttl_ms: EXTENSION_DEFAULT_PRESENCE_TTL_MS,
    };
    if let Err(err) = ws_sink.send(Message::Text(auth_ok.to_json_bounded()?.into())).await {
        ctx.hub.unregister_session(&session_id);
        return Err(BotBrowserError::Cdp(format!("send auth_ok failed: {err}")));
    }

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    break;
                }
            }
            outbound = outbound_rx.recv() => {
                let Some(frame) = outbound else { break; };
                if let Ok(text) = frame.to_json_bounded() {
                    if ws_sink.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
            }
            inbound = ws_source.next() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(frame) = ExtWireFrame::parse_bounded(&text) {
                            let _ = ctx.hub.handle_incoming_frame(&session_id, frame);
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_sink.send(Message::Pong(payload)).await.is_err() { break; }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    ctx.hub.unregister_session(&session_id);
    Ok(())
}

fn verify_hello(
    ctx: &AcceptContext,
    nonce: &str,
    origin: Option<&ValidatedWsOrigin>,
    frame: ExtWireFrame,
) -> Result<ExtensionSessionRegistration, (&'static str, String)> {
    let ExtWireFrame::AuthHello {
        extension_id,
        extension_version,
        device_id,
        protocol_version,
        capabilities,
        client_kind,
        auth,
    } = frame
    else {
        return Err(("expected_auth_hello", "first frame must be auth_hello".into()));
    };
    if protocol_version != EXTENSION_PROTOCOL_VERSION {
        return Err(("unsupported_version", format!("unsupported protocol_version {protocol_version}")));
    }
    if client_kind != EXTENSION_CLIENT_KIND {
        return Err(("invalid_client_kind", "client_kind must be extension".into()));
    }
    if !is_valid_extension_id(&extension_id) || device_id.trim().is_empty() {
        return Err(("invalid_identity", "invalid extension_id or device_id".into()));
    }
    if let Some(ValidatedWsOrigin::ChromeExtension(origin_ext_id)) = origin {
        if origin_ext_id != &extension_id {
            return Err(("origin_identity_mismatch", "Origin extension_id mismatches auth_hello".into()));
        }
    }
    if !ctx.origin_policy.allowed_extension_ids.is_empty()
        && !ctx.origin_policy.allowed_extension_ids.iter().any(|id| id == &extension_id)
    {
        return Err(("extension_not_allowed", format!("extension_id '{extension_id}' not allowlisted")));
    }
    let secret = ctx.session_secret.read().as_str().to_string();
    let ok = matches!(auth, ExtAuthProof::HmacSha256 { ref mac } if verify_extension_hmac_hex(&secret, nonce, &extension_id, &device_id, mac));
    if !ok {
        return Err(("invalid_auth", "HMAC-SHA256 verification failed".into()));
    }
    Ok(ExtensionSessionRegistration {
        member_id: ctx.local_member_id.clone(),
        device_id,
        extension_id,
        extension_version,
        capabilities,
    })
}

async fn send_auth_error<S: futures::Sink<Message> + Unpin>(ws_sink: &mut S, code: &str, message: &str) {
    let frame = ExtWireFrame::AuthError { code: code.into(), message: message.into() };
    if let Ok(text) = frame.to_json_bounded() {
        let _ = ws_sink.send(Message::Text(text.into())).await;
    }
    let _ = ws_sink.send(Message::Close(None)).await;
}

fn http_err(status: StatusCode, body: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(body.to_string()))
        .unwrap_or_else(|_| ErrorResponse::new(Some(body.to_string())))
}

fn ensure_private_dir(dir: &Path) -> Result<(), BotBrowserError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn open_private_file(path: &Path) -> Result<fs::File, BotBrowserError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(BotBrowserError::from)
}

fn enforce_private_file_mode(path: &Path) -> Result<(), BotBrowserError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
