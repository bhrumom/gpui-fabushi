//! Real HTTP API Router & Standalone Server for Global Fabushi MiniApp (`com.fabushi.global-dharma`).
//!
//! Exposes [`build_miniapp_api_router`] so all `/api/v1/fabushi-miniapp/*` endpoints can be mounted
//! directly in-process inside `gpui_telegram_server` (backed by a real in-process
//! [`FabushiPlatformBridge`]) or hosted standalone via `fabushi_miniapp_server`.
//!
//! Zero fake states:
//! - Auth requires real verified Fabushi identity (ES256 `init_data`, PKCE `code2session`, or
//!   strictly HMAC-verified legacy `WebAppData`) and mints expiring HMAC-signed session tokens.
//! - Broadcasts require real chunked binary streaming (`POST /broadcast/sessions` ->
//!   `PUT /chunks/{idx}` -> `POST /commit`) with incremental O(chunk_size) SHA-256 verification.
//! - VIP & merit fulfillment requires real platform payment order creation + verified `paid` status.
//! - Legacy free-VIP `/membership` returns `403`; legacy unverified `/transfer` returns `410`;
//!   unconfigured `/ai-chat` returns `503`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path as AxumPath, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::flagship_fapp::FLAGSHIP_APP_ID;
use crate::manifest::{
    fabushi_miniapp_capability_manifest, find_sutra_fuzzy, normalize_scripture_query,
    resolve_broadcast_config, resolve_country_targets,
};
use crate::platform_bridge::{
    ct_eq_bytes, hmac_sha256, AuthSessionExchangeRequest, CreatePlatformOrderRequest,
    FabushiPlatformBridge, HttpFabushiPlatformBridge, HttpFabushiPlatformBridgeConfig,
    PlatformBridgeError, VerifiedFabushiIdentity,
};
use crate::state::{
    default_payment_plans, normalize_payment_sku_id, payment_plan_by_sku, AiChatMessage,
    BroadcastNodeDto, HttpResponsePayload, LockedPractice, PaymentOrderDto, UserProfileDto,
};
use crate::storage::{self, now_epoch_ms, now_epoch_secs, MiniAppStorage};
use crate::sutras::{all_dharma_packages, all_sutras, format_leaderboard_bytes, sutra_by_title};

const DEFAULT_AI_SYSTEM_PROMPT: &str = "你是一位温和、慈悲、博学的佛教修行助手，结合佛陀经典教义给予简明、清净、正向的回答。";
const AGENT_ACTION_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const BROADCAST_CHUNK_BODY_LIMIT: usize = 4 * 1024 * 1024;
pub const BROADCAST_CHUNK_SIZE_BYTES: u64 = 512 * 1024;
/// Effectively unlimited file size ceiling (bounded only by signed 64-bit SQLite integer max).
pub const BROADCAST_MAX_TOTAL_BYTES: u64 = i64::MAX as u64;
const BROADCAST_SESSION_TTL_SECS: i64 = 1_800;
const BROADCAST_MAX_CONCURRENT_SESSIONS: usize = 64;
const SESSION_TTL_SECS: i64 = 7 * 86_400;

#[derive(Debug, Clone)]
pub struct MiniAppServerConfig {
    pub app_id: String,
    pub im_server_url: String,
    pub public_node_name: String,
    pub public_node_region: String,
    pub bot_token: String,
    pub bot_username: String,
    pub short_name: String,
    pub session_secret: Option<String>,
    pub relay_nodes_json: Option<String>,
    pub ai_base_url: Option<String>,
    pub ai_api_key: Option<String>,
    pub ai_model: Option<String>,
}

impl Default for MiniAppServerConfig {
    fn default() -> Self {
        Self {
            app_id: FLAGSHIP_APP_ID.to_string(),
            im_server_url: "http://127.0.0.1:8080".to_string(),
            public_node_name: "Fabushi Primary Relay".to_string(),
            public_node_region: "global".to_string(),
            bot_token: String::new(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            session_secret: None,
            relay_nodes_json: None,
            ai_base_url: None,
            ai_api_key: None,
            ai_model: None,
        }
    }
}

#[derive(Debug, Clone)]
struct ConfiguredRelayNode {
    id: String,
    name: String,
    region: String,
    country_code: String,
    endpoint_url: String,
}

#[derive(Debug, Deserialize)]
struct RawRelayNodeConfig {
    id: String,
    name: String,
    #[serde(default = "default_region")]
    region: String,
    #[serde(default = "default_country_code")]
    country_code: String,
    endpoint_url: String,
}

fn default_region() -> String {
    "global".to_string()
}

fn default_country_code() -> String {
    "GLOBAL".to_string()
}

fn parse_and_validate_relay_nodes(raw_json: Option<&str>) -> Vec<ConfiguredRelayNode> {
    let env_fallback = std::env::var("FABUSHI_RELAY_NODES_JSON").ok();
    let source = raw_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            env_fallback
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let Some(json_str) = source else {
        return Vec::new();
    };
    let parsed: Vec<RawRelayNodeConfig> = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "Ignoring malformed FABUSHI_RELAY_NODES_JSON");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for item in parsed {
        let endpoint = item.endpoint_url.trim().trim_end_matches('/').to_string();
        if !endpoint.starts_with("https://") || !browser_policy::is_public_http_url(&endpoint) {
            tracing::warn!(
                node_id = %item.id,
                endpoint = %endpoint,
                "Rejected non-HTTPS or non-public relay node URL via browser_policy"
            );
            continue;
        }
        let clean_id = item.id.trim().to_string();
        let clean_name = item.name.trim().to_string();
        if clean_id.is_empty() || clean_name.is_empty() {
            continue;
        }
        out.push(ConfiguredRelayNode {
            id: clean_id,
            name: clean_name,
            region: item.region.trim().to_string(),
            country_code: item.country_code.trim().to_ascii_uppercase(),
            endpoint_url: endpoint,
        });
    }
    out
}

fn parse_https_host_port(endpoint_url: &str) -> Option<(String, u16)> {
    let rest = endpoint_url.trim().strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let (host, tail) = after_open.split_once(']')?;
        let port = if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>().ok()?
        } else if tail.is_empty() {
            443
        } else {
            return None;
        };
        return (!host.is_empty()).then(|| (host.to_string(), port));
    }
    match authority.split_once(':') {
        Some((h, p)) if !h.is_empty() => p.parse::<u16>().ok().map(|port| (h.to_string(), port)),
        None if !authority.is_empty() => Some((authority.to_string(), 443)),
        _ => None,
    }
}

fn select_verified_public_addr(addrs: &[std::net::SocketAddr]) -> Option<std::net::SocketAddr> {
    if addrs.is_empty() {
        return None;
    }
    if addrs
        .iter()
        .all(|addr| browser_policy::is_public_ip(addr.ip()))
    {
        addrs.first().copied()
    } else {
        None
    }
}

async fn resolve_verified_public_relay_client(endpoint_url: &str) -> Option<reqwest::Client> {
    if !endpoint_url.starts_with("https://") || !browser_policy::is_public_http_url(endpoint_url) {
        return None;
    }
    let (host, port) = parse_https_host_port(endpoint_url)?;
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .ok()?
        .collect();
    let pinned_addr = select_verified_public_addr(&addrs)?;
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .resolve(&host, pinned_addr)
        .build()
        .ok()
}

struct ActiveBroadcastSession {
    session_id: String,
    user_id: i64,
    content_title: String,
    content_kind: String,
    target_countries: Vec<String>,
    total_bytes: u64,
    total_chunks: u32,
    next_chunk_index: u32,
    received_bytes: u64,
    hasher: Sha256,
    expected_sha256: Option<String>,
    created_at_ms: i64,
    expires_at_unix: i64,
    relay_acked_counts: HashMap<String, u32>,
}

struct MiniAppApiState {
    config: MiniAppServerConfig,
    storage: Arc<MiniAppStorage>,
    bridge: Arc<dyn FabushiPlatformBridge>,
    http: reqwest::Client,
    session_secret: [u8; 32],
    relay_nodes: Vec<ConfiguredRelayNode>,
    broadcast_sessions: Mutex<HashMap<String, ActiveBroadcastSession>>,
}

impl MiniAppApiState {
    fn new(
        storage: Arc<MiniAppStorage>,
        bridge: Arc<dyn FabushiPlatformBridge>,
        config: MiniAppServerConfig,
    ) -> Result<Self, String> {
        let session_secret = resolve_session_secret(&storage, config.session_secret.as_deref())?;
        let relay_nodes = parse_and_validate_relay_nodes(config.relay_nodes_json.as_deref());
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| format!("init miniapp reqwest client: {e}"))?;
        Ok(Self {
            config,
            storage,
            bridge,
            http,
            session_secret,
            relay_nodes,
            broadcast_sessions: Mutex::new(HashMap::new()),
        })
    }

    fn active_nodes(&self) -> Vec<BroadcastNodeDto> {
        let mut nodes = vec![BroadcastNodeDto {
            id: "primary".to_string(),
            name: self.config.public_node_name.clone(),
            region: self.config.public_node_region.clone(),
            country_code: "GLOBAL".to_string(),
            status: "online".to_string(),
            latency_ms: Some(0),
            relay_kind: "primary_server".to_string(),
        }];
        for relay in &self.relay_nodes {
            nodes.push(BroadcastNodeDto {
                id: relay.id.clone(),
                name: relay.name.clone(),
                region: relay.region.clone(),
                country_code: relay.country_code.clone(),
                status: "configured".to_string(),
                latency_ms: None,
                relay_kind: "https_relay".to_string(),
            });
        }
        nodes
    }

    fn mint_session_token(&self, user_id: i64, openid: &str) -> Result<(String, i64), String> {
        let mut nonce = [0u8; 16];
        getrandom::getrandom(&mut nonce).map_err(|e| format!("csprng session nonce: {e}"))?;
        let expires_at_unix = now_epoch_secs().saturating_add(SESSION_TTL_SECS);
        let payload = format!(
            "{user_id}:{openid}:{expires_at_unix}:{}",
            hex::encode(nonce)
        );
        let sig = hex::encode(hmac_sha256(&self.session_secret, payload.as_bytes()));
        let token = format!("fbms_{}.{}", hex::encode(payload.as_bytes()), sig);
        let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
        let conn = self.storage.conn();
        storage::create_session(&conn, &token_hash, user_id, openid, expires_at_unix)
            .map_err(|e| format!("persist miniapp session: {e}"))?;
        Ok((token, expires_at_unix))
    }

    fn verify_session_token(&self, token: &str) -> Option<MiniAppAuth> {
        let trimmed = token.trim();
        let rest = trimmed.strip_prefix("fbms_")?;
        let (payload_hex, sig_hex) = rest.split_once('.')?;
        if sig_hex.len() != 64 || !sig_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let payload_bytes = hex::decode(payload_hex).ok()?;
        let expected_sig = hex::encode(hmac_sha256(&self.session_secret, &payload_bytes));
        if !ct_eq_bytes(
            expected_sig.as_bytes(),
            sig_hex.to_ascii_lowercase().as_bytes(),
        ) {
            return None;
        }
        let payload_str = std::str::from_utf8(&payload_bytes).ok()?;
        let parts: Vec<&str> = payload_str.split(':').collect();
        if parts.len() < 4 {
            return None;
        }
        let expires_at_unix: i64 = parts[parts.len() - 2].parse().ok()?;
        let now = now_epoch_secs();
        if expires_at_unix <= now {
            return None;
        }
        let token_hash = hex::encode(Sha256::digest(trimmed.as_bytes()));
        let conn = self.storage.conn();
        let (user_id, openid) = storage::lookup_active_session(&conn, &token_hash, now)
            .ok()
            .flatten()?;
        let profile = storage::get_profile(&conn, user_id).ok()?;
        let host_user_id = storage::get_host_user_id(&conn, user_id).ok().flatten();
        Some(MiniAppAuth {
            user_id,
            openid,
            username: profile.username,
            display_name: profile.display_name,
            host_user_id,
        })
    }
}

fn resolve_session_secret(
    storage: &MiniAppStorage,
    configured: Option<&str>,
) -> Result<[u8; 32], String> {
    if let Some(raw) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        let digest = Sha256::digest(raw.as_bytes());
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        return Ok(out);
    }
    if let Ok(env_secret) = std::env::var("FABUSHI_MINIAPP_SESSION_SECRET") {
        let trimmed = env_secret.trim();
        if !trimmed.is_empty() {
            let digest = Sha256::digest(trimmed.as_bytes());
            let mut out = [0u8; 32];
            out.copy_from_slice(&digest);
            return Ok(out);
        }
    }
    if storage.db_path() == std::path::Path::new(":memory:") {
        let mut key = [0u8; 32];
        getrandom::getrandom(&mut key).map_err(|e| format!("csprng memory session key: {e}"))?;
        return Ok(key);
    }

    let mut key_path = storage.db_path().as_os_str().to_os_string();
    key_path.push(".session.key");
    let key_file = PathBuf::from(key_path);
    if key_file.exists() {
        let content = std::fs::read_to_string(&key_file)
            .map_err(|e| format!("read session keyfile {}: {e}", key_file.display()))?;
        let decoded = hex::decode(content.trim())
            .map_err(|e| format!("decode session keyfile {}: {e}", key_file.display()))?;
        if decoded.len() != 32 {
            return Err(format!(
                "invalid session keyfile length in {}",
                key_file.display()
            ));
        }
        let mut out = [0u8; 32];
        out.copy_from_slice(&decoded);
        return Ok(out);
    }

    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key).map_err(|e| format!("csprng session key: {e}"))?;
    let hex_key = hex::encode(key);
    write_secret_file_0600(&key_file, &hex_key)?;
    Ok(key)
}

fn write_secret_file_0600(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create key dir {}: {e}", parent.display()))?;
        }
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("create 0600 keyfile {}: {e}", path.display()))?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("write keyfile {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, content)
            .map_err(|e| format!("write keyfile {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Authenticated user identity extracted from signed MiniApp session Bearer token or verified legacy initData.
#[derive(Debug, Clone)]
pub struct MiniAppAuth {
    pub user_id: i64,
    pub openid: String,
    pub username: String,
    pub display_name: String,
    pub host_user_id: Option<i64>,
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    if let Some(tok) = header_str(headers, "x-fabushi-session") {
        return Some(tok);
    }
    let auth = header_str(headers, "authorization")?;
    auth.strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_legacy_init_data(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = header_str(headers, "x-telegram-init-data") {
        return Some(v.to_string());
    }
    let auth = header_str(headers, "authorization")?;
    auth.strip_prefix("tma ")
        .or_else(|| auth.strip_prefix("TMA "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

async fn resolve_request_auth(
    headers: &HeaderMap,
    state: &MiniAppApiState,
) -> Result<Option<MiniAppAuth>, Response> {
    if let Some(bearer) = extract_bearer_token(headers) {
        if bearer.starts_with("fbms_") {
            return match state.verify_session_token(bearer) {
                Some(auth) => Ok(Some(auth)),
                None => Err(err_response(
                    StatusCode::UNAUTHORIZED,
                    "invalid_session",
                    "Session token is invalid, expired, or revoked",
                )),
            };
        }
    }

    if let Some(raw_init_data) = extract_legacy_init_data(headers) {
        // Delegate through `state.bridge.verify_identity` so legacy initData resolves to the
        // exact same canonical per-app `openid` as `/auth/session` (zero two-account split).
        let req = AuthSessionExchangeRequest {
            legacy_webapp_init_data: Some(raw_init_data),
            ..AuthSessionExchangeRequest::default()
        };
        let identity = state
            .bridge
            .verify_identity(&req)
            .await
            .map_err(bridge_err_response)?;
        let conn = state.storage.conn();
        let profile = storage::upsert_verified_identity(&conn, &identity)
            .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()))?;
        let host_user_id = identity
            .host_user_id
            .filter(|&id| id > 0)
            .or_else(|| storage::get_host_user_id(&conn, profile.user_id).ok().flatten());
        return Ok(Some(MiniAppAuth {
            user_id: profile.user_id,
            openid: profile.openid,
            username: profile.username,
            display_name: profile.display_name,
            host_user_id,
        }));
    }

    Ok(None)
}

impl FromRequestParts<Arc<MiniAppApiState>> for MiniAppAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<MiniAppApiState>,
    ) -> Result<Self, Self::Rejection> {
        match resolve_request_auth(&parts.headers, state).await? {
            Some(auth) => Ok(auth),
            None => Err(err_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Authentication required: sign in via POST /api/v1/fabushi-miniapp/auth/session",
            )),
        }
    }
}

struct OptionalMiniAppAuth(Option<MiniAppAuth>);

impl FromRequestParts<Arc<MiniAppApiState>> for OptionalMiniAppAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<MiniAppApiState>,
    ) -> Result<Self, Self::Rejection> {
        match resolve_request_auth(&parts.headers, state).await {
            Ok(opt) => Ok(OptionalMiniAppAuth(opt)),
            Err(_) => Ok(OptionalMiniAppAuth(None)),
        }
    }
}

fn err_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error": code, "message": message })),
    )
        .into_response()
}

fn bridge_err_response(err: PlatformBridgeError) -> Response {
    let status = StatusCode::from_u16(err.status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    err_response(status, &err.code, &err.message)
}

fn ok_payload(payload: HttpResponsePayload) -> Response {
    (StatusCode::OK, Json(json!({ "ok": true, "payload": payload }))).into_response()
}

async fn send_bot_api_dm_receipt(state: &MiniAppApiState, chat_id: i64, text: &str) {
    let base = state.config.im_server_url.trim().trim_end_matches('/');
    let tok = state.config.bot_token.trim();
    if base.is_empty() || tok.is_empty() || chat_id <= 0 {
        return;
    }
    let url = format!("{base}/bot{tok}/sendMessage");
    let _ = state
        .http
        .post(&url)
        .json(&json!({ "chat_id": chat_id, "text": text, "parse_mode": "Markdown" }))
        .send()
        .await;
}

// ---------------------------------------------------------------------------
// Core Endpoints: Health, Nodes, Auth, Bootstrap
// ---------------------------------------------------------------------------

async fn health_handler(State(state): State<Arc<MiniAppApiState>>) -> Response {
    let nodes = state.active_nodes();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "service": "fabushi_miniapp",
            "app_id": state.config.app_id,
            "version": crate::flagship_fapp::FLAGSHIP_APP_VERSION,
            "active_nodes": nodes.len(),
            "chunk_size_bytes": BROADCAST_CHUNK_SIZE_BYTES,
            "max_total_bytes": BROADCAST_MAX_TOTAL_BYTES,
        })),
    )
        .into_response()
}

async fn nodes_handler(State(state): State<Arc<MiniAppApiState>>) -> Response {
    let nodes = state.active_nodes();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "nodes": nodes,
            "global_country_count": crate::countries::all_countries().len(),
            "direct_transports": ["https_no_cors", "udp_direct"],
            "payload": HttpResponsePayload::NodesLoaded { nodes: state.active_nodes() },
        })),
    )
        .into_response()
}

async fn auth_session_handler(
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<AuthSessionExchangeRequest>,
) -> Response {
    let identity = match state.bridge.verify_identity(&req).await {
        Ok(id) => id,
        Err(err) => return bridge_err_response(err),
    };
    let profile = {
        let conn = state.storage.conn();
        match storage::upsert_verified_identity(&conn, &identity) {
            Ok(p) => p,
            Err(e) => {
                return err_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    &format!("Failed to persist verified identity: {e}"),
                );
            }
        }
    };
    let (session_token, expires_at_unix) =
        match state.mint_session_token(profile.user_id, &profile.openid) {
            Ok(v) => v,
            Err(e) => {
                return err_response(StatusCode::INTERNAL_SERVER_ERROR, "session_mint_failed", &e);
            }
        };
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ok": true,
            "authenticated": true,
            "session_token": session_token,
            "expires_at_unix": expires_at_unix,
            "profile": profile.clone(),
            "payload": HttpResponsePayload::AuthSession { profile },
        })),
    )
        .into_response()
}

async fn auth_logout_handler(
    headers: HeaderMap,
    State(state): State<Arc<MiniAppApiState>>,
) -> Response {
    let revoked = if let Some(bearer) = extract_bearer_token(&headers) {
        let token_hash = hex::encode(Sha256::digest(bearer.as_bytes()));
        let conn = state.storage.conn();
        storage::revoke_session(&conn, &token_hash).unwrap_or(false)
    } else {
        false
    };
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "logged_out": true, "revoked": revoked })),
    )
        .into_response()
}

async fn bootstrap_handler(
    OptionalMiniAppAuth(auth_opt): OptionalMiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
) -> Response {
    let nodes = state.active_nodes();
    let res = {
        let conn = state.storage.conn();
        match auth_opt {
            Some(auth) => storage::get_bootstrap_bundle_authenticated(&conn, auth.user_id, nodes),
            None => storage::get_bootstrap_bundle_unauthenticated(&conn, nodes),
        }
    };
    match res {
        Ok(b) => {
            let payload = HttpResponsePayload::Bootstrap {
                authenticated: b.authenticated,
                profile: b.profile.clone(),
                locked_practice: b.locked_practice.clone(),
                leaderboard: b.leaderboard.clone(),
                practice_leaderboard: b.practice_leaderboard.clone(),
                practice_records: b.practice_records.clone(),
                practice_stats: b.practice_stats.clone(),
                unlocked_achievement_ids: b.unlocked_achievement_ids.clone(),
                online_global_sending_count: b.online_global_sending_count,
                online_zen_room_count: b.online_zen_room_count,
                nodes: b.nodes.clone(),
                payment_plans: b.payment_plans.clone(),
            };
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "authenticated": b.authenticated,
                    "profile": b.profile,
                    "locked_practice": b.locked_practice,
                    "leaderboard": b.leaderboard,
                    "practice_leaderboard": b.practice_leaderboard,
                    "practice_records": b.practice_records,
                    "practice_stats": b.practice_stats,
                    "unlocked_achievement_ids": b.unlocked_achievement_ids,
                    "online_global_sending_count": b.online_global_sending_count,
                    "online_zen_room_count": b.online_zen_room_count,
                    "nodes": b.nodes,
                    "payment_plans": b.payment_plans,
                    "payload": payload,
                })),
            )
                .into_response()
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", &e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Real Chunked Streaming Broadcast Endpoints
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateBroadcastSessionRequest {
    pub content_title: String,
    #[serde(default = "default_content_kind")]
    pub content_kind: String,
    #[serde(default)]
    pub target_countries: Vec<String>,
    pub total_bytes: u64,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
}

fn default_content_kind() -> String {
    "本机文件".to_string()
}

#[derive(Debug, Default, Deserialize)]
pub struct CommitBroadcastSessionRequest {
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BroadcastCommitReceipt {
    pub session_id: String,
    pub content_title: String,
    pub content_kind: String,
    pub verified_bytes: u64,
    pub sha256: String,
    pub delivered_nodes: Vec<String>,
    pub target_countries: Vec<String>,
    pub committed_at: String,
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn create_broadcast_session_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<CreateBroadcastSessionRequest>,
) -> Response {
    let title = req.content_title.trim();
    if title.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_content_title",
            "content_title must not be empty",
        );
    }
    if req.total_bytes == 0 || req.total_bytes > BROADCAST_MAX_TOTAL_BYTES {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_total_bytes",
            &format!(
                "total_bytes must be between 1 and {} bytes",
                BROADCAST_MAX_TOTAL_BYTES
            ),
        );
    }
    let expected_sha = match req
        .expected_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(hex_str) if is_valid_sha256_hex(hex_str) => Some(hex_str.to_ascii_lowercase()),
        Some(_) => {
            return err_response(
                StatusCode::BAD_REQUEST,
                "invalid_expected_sha256",
                "expected_sha256 must be a 64-character hex string",
            );
        }
        None => None,
    };

    let targets = if req.target_countries.is_empty() {
        vec!["ALL".to_string()]
    } else {
        let joined = req.target_countries.join(",");
        match resolve_country_targets(&joined) {
            Ok(t) => t,
            Err(msg) => {
                return err_response(StatusCode::BAD_REQUEST, "invalid_target_countries", &msg);
            }
        }
    };

    let mut rand_bytes = [0u8; 16];
    if let Err(e) = getrandom::getrandom(&mut rand_bytes) {
        return err_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "rng_error",
            &format!("Failed to generate session_id: {e}"),
        );
    }
    let session_id = format!("bs_{}", hex::encode(rand_bytes));
    let total_chunks = req.total_bytes.div_ceil(BROADCAST_CHUNK_SIZE_BYTES) as u32;
    let now_ms = now_epoch_ms();
    let now_secs = now_ms.div_euclid(1_000);
    let expires_at_unix = now_secs.saturating_add(BROADCAST_SESSION_TTL_SECS);
    let _ = req.mime_type;

    {
        let mut guard = state
            .broadcast_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, s| s.expires_at_unix > now_secs);
        if guard.len() >= BROADCAST_MAX_CONCURRENT_SESSIONS {
            return err_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_broadcast_sessions",
                "Too many concurrent streaming broadcast sessions; retry shortly",
            );
        }
        guard.insert(
            session_id.clone(),
            ActiveBroadcastSession {
                session_id: session_id.clone(),
                user_id: auth.user_id,
                content_title: title.to_string(),
                content_kind: if req.content_kind.trim().is_empty() {
                    default_content_kind()
                } else {
                    req.content_kind.trim().to_string()
                },
                target_countries: targets,
                total_bytes: req.total_bytes,
                total_chunks,
                next_chunk_index: 0,
                received_bytes: 0,
                hasher: Sha256::new(),
                expected_sha256: expected_sha,
                created_at_ms: now_ms,
                expires_at_unix,
                relay_acked_counts: HashMap::new(),
            },
        );
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "session_id": session_id,
            "chunk_size_bytes": BROADCAST_CHUNK_SIZE_BYTES,
            "total_bytes": req.total_bytes,
            "total_chunks": total_chunks,
            "target_nodes": state.active_nodes(),
            "expires_at_unix": expires_at_unix,
        })),
    )
        .into_response()
}

async fn upload_broadcast_chunk_handler(
    auth: MiniAppAuth,
    headers: HeaderMap,
    State(state): State<Arc<MiniAppApiState>>,
    AxumPath((session_id, chunk_index)): AxumPath<(String, u32)>,
    body: Bytes,
) -> Response {
    let chunk_bytes = body.len() as u64;
    if chunk_bytes == 0 {
        return err_response(
            StatusCode::BAD_REQUEST,
            "empty_chunk",
            "Chunk body must not be empty",
        );
    }
    if chunk_bytes > BROADCAST_CHUNK_SIZE_BYTES {
        return err_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "chunk_too_large",
            &format!(
                "Chunk size {chunk_bytes} exceeds maximum {BROADCAST_CHUNK_SIZE_BYTES} bytes"
            ),
        );
    }

    let chunk_sha256 = hex::encode(Sha256::digest(&body));
    if let Some(provided_sha) = header_str(&headers, "x-chunk-sha256") {
        if !is_valid_sha256_hex(provided_sha)
            || !ct_eq_bytes(
                chunk_sha256.as_bytes(),
                provided_sha.to_ascii_lowercase().as_bytes(),
            )
        {
            return err_response(
                StatusCode::BAD_REQUEST,
                "chunk_sha256_mismatch",
                "X-Chunk-Sha256 header does not match received chunk bytes",
            );
        }
    }

    let now_ms = now_epoch_ms();
    let now_secs = now_ms.div_euclid(1_000);

    let (received_bytes, total_bytes, created_at_ms) = {
        let mut guard = state
            .broadcast_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(sess) = guard.get_mut(&session_id) else {
            return err_response(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "Broadcast session not found or already closed",
            );
        };
        if sess.user_id != auth.user_id {
            return err_response(
                StatusCode::FORBIDDEN,
                "session_forbidden",
                "Broadcast session belongs to a different user",
            );
        }
        if sess.expires_at_unix <= now_secs {
            guard.remove(&session_id);
            return err_response(
                StatusCode::GONE,
                "session_expired",
                "Broadcast session has expired",
            );
        }
        if chunk_index != sess.next_chunk_index {
            return err_response(
                StatusCode::CONFLICT,
                "out_of_order_chunk",
                &format!(
                    "Expected chunk_index {}, received {chunk_index}",
                    sess.next_chunk_index
                ),
            );
        }
        if sess.received_bytes.saturating_add(chunk_bytes) > sess.total_bytes {
            return err_response(
                StatusCode::BAD_REQUEST,
                "chunk_overflow",
                "Received chunk exceeds declared session total_bytes",
            );
        }
        sess.hasher.update(&body);
        sess.received_bytes = sess.received_bytes.saturating_add(chunk_bytes);
        sess.next_chunk_index = sess.next_chunk_index.saturating_add(1);
        (sess.received_bytes, sess.total_bytes, sess.created_at_ms)
    };

    // Forward chunk to any configured SSRF-verified HTTPS downstream relays (DNS public-IP pinned + zero redirects).
    if !state.relay_nodes.is_empty() {
        let mut acked_ids = Vec::new();
        for relay in &state.relay_nodes {
            let Some(relay_client) =
                resolve_verified_public_relay_client(&relay.endpoint_url).await
            else {
                tracing::warn!(
                    node_id = %relay.id,
                    endpoint = %relay.endpoint_url,
                    "Blocked relay chunk forward: DNS resolution failed or resolved to non-public IP"
                );
                continue;
            };
            let url = format!("{}/chunks/{chunk_index}", relay.endpoint_url);
            if let Ok(resp) = relay_client
                .put(&url)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header("X-Chunk-Sha256", &chunk_sha256)
                .header("X-Broadcast-Session", &session_id)
                .body(body.clone())
                .send()
                .await
            {
                if resp.status().is_success() {
                    acked_ids.push(relay.id.clone());
                }
            }
        }
        if !acked_ids.is_empty() {
            let mut guard = state
                .broadcast_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = guard.get_mut(&session_id) {
                for id in acked_ids {
                    *sess.relay_acked_counts.entry(id).or_insert(0) += 1;
                }
            }
        }
    }

    let elapsed_ms = now_ms.saturating_sub(created_at_ms).max(1) as u64;
    let progress_pct = ((received_bytes as f64 / total_bytes.max(1) as f64) * 100.0).clamp(0.0, 100.0);
    let throughput_bps = received_bytes.saturating_mul(1_000) / elapsed_ms;

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "session_id": session_id,
            "chunk_index": chunk_index,
            "chunk_bytes": chunk_bytes,
            "chunk_sha256": chunk_sha256,
            "received_bytes": received_bytes,
            "total_bytes": total_bytes,
            "progress_pct": (progress_pct * 100.0).round() / 100.0,
            "elapsed_ms": elapsed_ms,
            "throughput_bps": throughput_bps,
        })),
    )
        .into_response()
}

async fn commit_broadcast_session_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    AxumPath(session_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let req: CommitBroadcastSessionRequest = if body.is_empty() {
        CommitBroadcastSessionRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed commit JSON: {e}"),
                );
            }
        }
    };

    let now_secs = now_epoch_secs();
    let sess = {
        let mut guard = state
            .broadcast_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(existing) = guard.get(&session_id) else {
            return err_response(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "Broadcast session not found",
            );
        };
        if existing.user_id != auth.user_id {
            return err_response(
                StatusCode::FORBIDDEN,
                "session_forbidden",
                "Broadcast session belongs to a different user",
            );
        }
        if existing.expires_at_unix <= now_secs {
            guard.remove(&session_id);
            return err_response(
                StatusCode::GONE,
                "session_expired",
                "Broadcast session has expired",
            );
        }
        if existing.received_bytes != existing.total_bytes {
            return err_response(
                StatusCode::BAD_REQUEST,
                "incomplete_upload",
                &format!(
                    "Upload incomplete: received {} of {} bytes",
                    existing.received_bytes, existing.total_bytes
                ),
            );
        }
        guard.remove(&session_id).expect("verified present")
    };

    let computed_sha256 = hex::encode(sess.hasher.finalize());
    let expected = req
        .expected_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .or(sess.expected_sha256);
    if let Some(exp_sha) = expected {
        if !is_valid_sha256_hex(&exp_sha)
            || !ct_eq_bytes(computed_sha256.as_bytes(), exp_sha.as_bytes())
        {
            return err_response(
                StatusCode::BAD_REQUEST,
                "sha256_mismatch",
                &format!(
                    "Verified stream SHA-256 ({computed_sha256}) does not match expected SHA-256 ({exp_sha}); zero bytes credited"
                ),
            );
        }
    }

    let mut delivered_nodes = vec!["primary".to_string()];
    for (relay_id, count) in &sess.relay_acked_counts {
        if *count >= sess.total_chunks {
            delivered_nodes.push(relay_id.clone());
        }
    }

    let recorded = {
        let conn = state.storage.conn();
        storage::record_verified_transfer(
            &conn,
            auth.user_id,
            &sess.session_id,
            &sess.content_title,
            &sess.content_kind,
            &sess.target_countries,
            &delivered_nodes,
            sess.received_bytes,
            &computed_sha256,
        )
    };

    match recorded {
        Ok(tr) => {
            let receipt = BroadcastCommitReceipt {
                session_id: tr.session_id.clone(),
                content_title: sess.content_title.clone(),
                content_kind: sess.content_kind.clone(),
                verified_bytes: tr.verified_bytes,
                sha256: tr.sha256.clone(),
                delivered_nodes: tr.delivered_nodes.clone(),
                target_countries: sess.target_countries.clone(),
                committed_at: tr.committed_at.clone(),
            };
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "receipt": receipt,
                    "total_transfer_bytes": tr.total_transfer_bytes,
                    "total_transfer_count": tr.total_transfer_count,
                    "profile": tr.profile,
                    "leaderboard": tr.leaderboard.clone(),
                    "payload": HttpResponsePayload::TransferRecorded {
                        total_transfer_bytes: tr.total_transfer_bytes,
                        total_transfer_count: tr.total_transfer_count,
                        leaderboard: Some(tr.leaderboard),
                    },
                })),
            )
                .into_response()
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

async fn cancel_broadcast_session_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    let mut guard = state
        .broadcast_sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(existing) = guard.get(&session_id) else {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "cancelled": false, "session_id": session_id })),
        )
            .into_response();
    };
    if existing.user_id != auth.user_id {
        return err_response(
            StatusCode::FORBIDDEN,
            "session_forbidden",
            "Broadcast session belongs to a different user",
        );
    }
    guard.remove(&session_id);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "cancelled": true, "session_id": session_id })),
    )
        .into_response()
}

const DIRECT_RECEIPT_MAX_BYTES: u64 = i64::MAX as u64;
const DIRECT_RECEIPT_MAX_COUNTRY_REPEATS: u64 = 9;
const DIRECT_RECEIPT_MAX_LOCAL_UNITS: u64 = 10_000;

#[derive(Debug, Deserialize)]
pub struct DirectBroadcastReceiptRequest {
    pub receipt_id: String,
    pub transport: String,
    pub content_title: String,
    #[serde(default = "default_content_kind")]
    pub content_kind: String,
    pub content_sha256: String,
    pub content_bytes: u64,
    pub delivered_bytes: u64,
    #[serde(default)]
    pub delivered_countries: Vec<String>,
    #[serde(default)]
    pub target_countries: Vec<String>,
    #[serde(default)]
    pub country_repeats: Option<u64>,
    #[serde(default)]
    pub loopback_rounds: u64,
    #[serde(default)]
    pub field_pulses: u64,
    #[serde(default)]
    pub include_leaderboard: Option<bool>,
}

async fn record_direct_broadcast_receipt_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<DirectBroadcastReceiptRequest>,
) -> Response {
    let receipt_id = req.receipt_id.trim();
    if receipt_id.is_empty()
        || receipt_id.len() > 128
        || !receipt_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
    {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_receipt_id",
            "receipt_id must be 1..=128 safe ASCII characters",
        );
    }
    let transport = req.transport.trim().to_ascii_lowercase();
    if !matches!(
        transport.as_str(),
        "https_no_cors"
            | "udp_direct"
            | "udp_loopback"
            | "udp_lan_broadcast"
            | "udp_multicast"
            | "web_loopback"
            | "web_field"
            | "hybrid_direct"
    ) {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_transport",
            "transport must be a valid direct global or local broadcast transport",
        );
    }
    let title = req.content_title.trim();
    if title.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_content_title",
            "content_title must not be empty",
        );
    }
    let sha_clean = req.content_sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&sha_clean) {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_content_sha256",
            "content_sha256 must be a 64-character hex string",
        );
    }
    if req.content_bytes == 0 || req.content_bytes > BROADCAST_MAX_TOTAL_BYTES {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_content_bytes",
            &format!(
                "content_bytes must be between 1 and {} bytes",
                BROADCAST_MAX_TOTAL_BYTES
            ),
        );
    }
    let mut delivered_countries: Vec<String> = Vec::new();
    let mut seen_countries = std::collections::HashSet::new();
    let mut iso_country_count: u64 = 0;
    for raw in &req.delivered_countries {
        let code = raw.trim().to_ascii_uppercase();
        let is_iso = crate::countries::country_name_zh_fast(&code).is_some();
        let is_local_marker = matches!(code.as_str(), "LOCAL_LOOPBACK" | "LOCAL_FIELD");
        if (is_iso || is_local_marker) && seen_countries.insert(code.clone()) {
            if is_iso {
                iso_country_count += 1;
            }
            delivered_countries.push(code);
        }
    }
    if delivered_countries.is_empty() || delivered_countries.len() > 262 {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_delivered_countries",
            "delivered_countries must contain 1..=262 valid ISO country codes or local channel markers",
        );
    }
    let country_repeats = req
        .country_repeats
        .unwrap_or(1)
        .clamp(1, DIRECT_RECEIPT_MAX_COUNTRY_REPEATS);
    let capped_local_units = req
        .loopback_rounds
        .min(DIRECT_RECEIPT_MAX_LOCAL_UNITS)
        .saturating_add(req.field_pulses.min(DIRECT_RECEIPT_MAX_LOCAL_UNITS));
    let effective_units = iso_country_count
        .saturating_mul(country_repeats)
        .saturating_add(capped_local_units)
        .max(delivered_countries.len() as u64);
    let max_allowed = req
        .content_bytes
        .saturating_mul(effective_units)
        .min(DIRECT_RECEIPT_MAX_BYTES);
    if req.delivered_bytes == 0 || req.delivered_bytes > max_allowed {
        return err_response(
            StatusCode::BAD_REQUEST,
            "invalid_delivered_bytes",
            &format!("delivered_bytes must be between 1 and {max_allowed} bytes"),
        );
    }
    let target_countries = if req.target_countries.is_empty() {
        delivered_countries.clone()
    } else {
        let joined = req.target_countries.join(",");
        resolve_country_targets(&joined).unwrap_or_else(|_| delivered_countries.clone())
    };
    let content_kind = if req.content_kind.trim().is_empty() {
        default_content_kind()
    } else {
        req.content_kind.trim().to_string()
    };
    let include_leaderboard = req.include_leaderboard.unwrap_or(true);
    let session_id = format!("direct:{transport}:{receipt_id}");

    let storage_arc = Arc::clone(&state.storage);
    let uid = auth.user_id;
    let session_id_for_db = session_id.clone();
    let title_for_db = title.to_string();
    let content_kind_for_db = content_kind.clone();
    let targets_for_db = target_countries.clone();
    let delivered_for_db = delivered_countries.clone();
    let delivered_bytes = req.delivered_bytes;
    let sha_for_db = sha_clean.clone();

    let recorded = match tokio::task::spawn_blocking(move || {
        let conn = storage_arc.conn();
        storage::record_verified_transfer_with_options(
            &conn,
            uid,
            &session_id_for_db,
            &title_for_db,
            &content_kind_for_db,
            &targets_for_db,
            &delivered_for_db,
            delivered_bytes,
            &sha_for_db,
            include_leaderboard,
        )
    })
    .await
    {
        Ok(res) => res,
        Err(err) => {
            return err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_worker_error",
                &format!("storage task join failed: {err}"),
            );
        }
    };

    match recorded {
        Ok(tr) => {
            let receipt = BroadcastCommitReceipt {
                session_id: tr.session_id.clone(),
                content_title: title.to_string(),
                content_kind,
                verified_bytes: tr.verified_bytes,
                sha256: tr.sha256.clone(),
                delivered_nodes: tr.delivered_nodes.clone(),
                target_countries,
                committed_at: tr.committed_at.clone(),
            };
            let leaderboard_opt = include_leaderboard.then_some(tr.leaderboard);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "transport": transport,
                    "receipt": receipt,
                    "total_transfer_bytes": tr.total_transfer_bytes,
                    "total_transfer_count": tr.total_transfer_count,
                    "profile": tr.profile,
                    "leaderboard": leaderboard_opt.clone(),
                    "payload": HttpResponsePayload::TransferRecorded {
                        total_transfer_bytes: tr.total_transfer_bytes,
                        total_transfer_count: tr.total_transfer_count,
                        leaderboard: leaderboard_opt,
                    },
                })),
            )
                .into_response()
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

async fn legacy_unverified_transfer_disabled() -> Response {
    err_response(
        StatusCode::GONE,
        "legacy_unverified_transfer_disabled",
        "Blind transfer telemetry is disabled; use direct global HTTPS/UDP delivery with /api/v1/fabushi-miniapp/broadcast/direct-receipt or stream bytes via /api/v1/fabushi-miniapp/broadcast/sessions",
    )
}

// ---------------------------------------------------------------------------
// Real Dual-Rail Payments Endpoints (Zero Free-VIP Bypass)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateMiniAppPaymentOrderBody {
    pub sku_id: String,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default, alias = "preferredRail")]
    pub preferred_rail: Option<String>,
    #[serde(default, alias = "idempotencyKey")]
    pub idempotency_key: Option<String>,
}

async fn payment_plans_handler() -> Response {
    let plans = default_payment_plans();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "plans": plans,
            "payload": HttpResponsePayload::PlansLoaded { plans: default_payment_plans() },
        })),
    )
        .into_response()
}

async fn create_payment_order_handler(
    auth: MiniAppAuth,
    headers: HeaderMap,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<CreateMiniAppPaymentOrderBody>,
) -> Response {
    let norm_sku = normalize_payment_sku_id(&req.sku_id);
    let Some(plan) = payment_plan_by_sku(&norm_sku) else {
        return err_response(
            StatusCode::BAD_REQUEST,
            "unknown_sku",
            &format!("Unknown payment SKU: {}", req.sku_id),
        );
    };

    let rail_hint = req
        .preferred_rail
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let raw_currency = req
        .currency
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .unwrap_or_else(|| match rail_hint.as_deref() {
            Some("alipay") | Some("wechat") => "CNY".to_string(),
            Some("stripe") => "USD".to_string(),
            _ => "XTR".to_string(),
        });

    let (currency, amount_minor, allowed_rails): (String, i64, Vec<String>) =
        match raw_currency.as_str() {
            "XTR" | "STARS" => ("XTR".to_string(), plan.price_stars, vec!["stars".to_string()]),
            "CNY" => (
                "CNY".to_string(),
                plan.price_cny_minor,
                vec![
                    "alipay".to_string(),
                    "wechat".to_string(),
                    "stripe".to_string(),
                ],
            ),
            "USD" => (
                "USD".to_string(),
                plan.price_usd_minor,
                vec!["stripe".to_string()],
            ),
            other => {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "unsupported_currency",
                    &format!("Unsupported currency `{other}`; use XTR, CNY, or USD"),
                );
            }
        };

    let raw_idempotency_key = req
        .idempotency_key
        .as_deref()
        .or_else(|| header_str(&headers, "idempotency-key"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            let mut rnd = [0u8; 8];
            let _ = getrandom::getrandom(&mut rnd);
            format!(
                "gd_{}_{}_{}",
                auth.user_id,
                now_epoch_ms(),
                hex::encode(rnd)
            )
        });
    let buyer_scope = hex::encode(Sha256::digest(auth.openid.as_bytes()));
    let idempotency_key = format!("{}_{raw_idempotency_key}", &buyer_scope[..16]);

    let created = match state
        .bridge
        .create_payment_order(&CreatePlatformOrderRequest {
            openid: auth.openid.clone(),
            sku_id: plan.sku_id.clone(),
            title: plan.name.clone(),
            description: plan.description.clone(),
            amount_minor,
            currency: currency.clone(),
            allowed_rails: allowed_rails.clone(),
            idempotency_key,
        })
        .await
    {
        Ok(c) => c,
        Err(err) => return bridge_err_response(err),
    };

    let stored = {
        let conn = state.storage.conn();
        storage::insert_payment_order(
            &conn,
            &created.order_id,
            auth.user_id,
            &auth.openid,
            &plan.sku_id,
            &plan.kind,
            plan.plan_id.as_deref(),
            &plan.name,
            created.amount_minor,
            &created.currency,
            &created.allowed_rails,
            Some(&created.pay_token),
            created.expires_at_unix,
        )
    };

    match stored {
        Ok(ord) => {
            if ord.user_id != auth.user_id {
                return err_response(
                    StatusCode::FORBIDDEN,
                    "order_forbidden",
                    "Idempotency key collided with another user's payment order",
                );
            }
            let dto: PaymentOrderDto = ord.to_dto();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "order_id": created.order_id,
                    "pay_token": created.pay_token,
                    "sku_id": plan.sku_id,
                    "title": plan.name,
                    "amount_minor": created.amount_minor,
                    "currency": created.currency,
                    "allowed_rails": created.allowed_rails,
                    "expires_at_unix": created.expires_at_unix,
                    "order": dto.clone(),
                    "payload": HttpResponsePayload::PaymentOrderCreated { order: dto },
                })),
            )
                .into_response()
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

async fn verify_payment_order_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    AxumPath(order_id): AxumPath<String>,
) -> Response {
    let clean_id = order_id.trim();
    let stored = {
        let conn = state.storage.conn();
        match storage::get_payment_order(&conn, clean_id) {
            Ok(Some(o)) => o,
            Ok(None) => {
                return err_response(
                    StatusCode::NOT_FOUND,
                    "order_not_found",
                    "Payment order not found",
                );
            }
            Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
        }
    };
    if stored.user_id != auth.user_id {
        return err_response(
            StatusCode::FORBIDDEN,
            "order_forbidden",
            "Payment order belongs to another user",
        );
    }

    let remote = match state.bridge.get_payment_order_status(clean_id).await {
        Ok(s) => s,
        Err(err) => return bridge_err_response(err),
    };

    if remote.app_id != state.config.app_id {
        return err_response(
            StatusCode::FORBIDDEN,
            "order_app_mismatch",
            "Order app_id does not match com.fabushi.global-dharma",
        );
    }
    if remote.openid.trim().is_empty() || remote.openid.trim() != auth.openid {
        return err_response(
            StatusCode::FORBIDDEN,
            "order_buyer_mismatch",
            "Order buyer openid is missing or does not match authenticated session",
        );
    }
    if remote.amount_minor != stored.amount_minor
        || !remote.currency.eq_ignore_ascii_case(&stored.currency)
    {
        return err_response(
            StatusCode::CONFLICT,
            "order_amount_mismatch",
            "Platform order amount or currency does not match local SKU record",
        );
    }

    if !remote.status.eq_ignore_ascii_case("paid") {
        let conn = state.storage.conn();
        let _ = storage::update_payment_order_status(
            &conn,
            clean_id,
            &remote.status,
            remote.rail.as_deref(),
        );
        let refreshed = storage::get_payment_order(&conn, clean_id)
            .ok()
            .flatten()
            .map(|o| o.to_dto());
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "verified": false,
                "error": "payment_not_completed",
                "message": format!("支付尚未完成（当前状态：{}）", remote.status),
                "status": remote.status,
                "order": refreshed,
            })),
        )
            .into_response();
    }

    let fulfilled = {
        let conn = state.storage.conn();
        storage::fulfill_verified_payment_order(
            &conn,
            clean_id,
            auth.user_id,
            remote.rail.as_deref(),
            remote.paid_at_unix,
        )
    };

    match fulfilled {
        Ok((order, profile)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "verified": true,
                "order": order.clone(),
                "profile": profile.clone(),
                "payload": HttpResponsePayload::PaymentVerified {
                    order,
                    profile,
                },
            })),
        )
            .into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

async fn list_payment_orders_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
) -> Response {
    let conn = state.storage.conn();
    match storage::list_payment_orders(&conn, auth.user_id, 50) {
        Ok(orders) => (StatusCode::OK, Json(json!({ "ok": true, "orders": orders }))).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

async fn legacy_membership_forbidden_handler() -> Response {
    err_response(
        StatusCode::FORBIDDEN,
        "payment_required",
        "Direct membership activation is disabled; complete verified payment via /api/v1/fabushi-miniapp/payments/orders",
    )
}

// ---------------------------------------------------------------------------
// Practice, Profile, Follow, Leaderboard, Heartbeat, AI Chat
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct PracticeSessionRequest {
    pub sutra: String,
    #[serde(default)]
    pub duration_minutes: u32,
    #[serde(default)]
    pub chant_count: u32,
    #[serde(default)]
    pub start_time_ms: Option<i64>,
    #[serde(default)]
    pub end_time_ms: Option<i64>,
    #[serde(default)]
    pub notes: Option<String>,
}

async fn practice_session_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<PracticeSessionRequest>,
) -> Response {
    let sutra = req.sutra.trim();
    if sutra.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "bad_request", "sutra must not be empty");
    }
    let saved = {
        let conn = state.storage.conn();
        storage::record_practice_session(
            &conn,
            auth.user_id,
            sutra,
            req.duration_minutes,
            req.chant_count,
            req.start_time_ms,
            req.end_time_ms,
            req.notes.as_deref(),
        )
    };
    match saved {
        Ok(res) => ok_payload(HttpResponsePayload::PracticeSessionSaved {
            record: res.record,
            practice_stats: res.practice_stats,
            profile: res.profile,
            synced_to_cloud: true,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct PracticeRecordsQuery {
    #[serde(default = "default_records_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

fn default_records_limit() -> usize {
    100
}

#[derive(Debug, Deserialize)]
pub struct ManualPracticeRecordRequest {
    #[serde(default)]
    pub id: Option<i64>,
    pub sutra_name: String,
    #[serde(default)]
    pub chant_count: u32,
    #[serde(default)]
    pub duration_minutes: u32,
    #[serde(default)]
    pub record_date: String,
    #[serde(default)]
    pub local_time: String,
    #[serde(default)]
    pub notes: Option<String>,
}

fn practice_records_response(
    res: rusqlite::Result<
        Option<(
            Vec<crate::state::PracticeRecordDto>,
            crate::state::PracticeStatsDto,
        )>,
    >,
) -> Response {
    match res {
        Ok(Some((practice_records, practice_stats))) => {
            ok_payload(HttpResponsePayload::PracticeRecordsRefreshed {
                practice_records,
                practice_stats,
            })
        }
        Ok(None) => err_response(StatusCode::NOT_FOUND, "not_found", "Practice record not found"),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

async fn list_practice_records_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Query(q): Query<PracticeRecordsQuery>,
) -> Response {
    let conn = state.storage.conn();
    let res = storage::list_practice_records(&conn, auth.user_id, q.limit.clamp(1, 500), q.offset)
        .and_then(|records| {
            Ok(Some((
                records,
                storage::compute_practice_stats(&conn, auth.user_id)?,
            )))
        });
    practice_records_response(res)
}

async fn create_practice_record_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<ManualPracticeRecordRequest>,
) -> Response {
    let sutra = req.sutra_name.trim();
    if sutra.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "sutra_name must not be empty",
        );
    }
    let conn = state.storage.conn();
    let res = storage::create_manual_practice_record(
        &conn,
        auth.user_id,
        sutra,
        req.chant_count,
        req.duration_minutes,
        &req.record_date,
        &req.local_time,
        req.notes.as_deref(),
    )
    .and_then(|(_, stats)| {
        Ok(Some((
            storage::list_practice_records(&conn, auth.user_id, 100, 0)?,
            stats,
        )))
    });
    practice_records_response(res)
}

async fn update_practice_record_by_id(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    AxumPath(id): AxumPath<i64>,
    Json(req): Json<ManualPracticeRecordRequest>,
) -> Response {
    update_practice_record_impl(&auth, &state, id, req)
}

async fn update_practice_record_body(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<ManualPracticeRecordRequest>,
) -> Response {
    let Some(id) = req.id else {
        return err_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "record id is required",
        );
    };
    update_practice_record_impl(&auth, &state, id, req)
}

fn update_practice_record_impl(
    auth: &MiniAppAuth,
    state: &MiniAppApiState,
    id: i64,
    req: ManualPracticeRecordRequest,
) -> Response {
    let sutra = req.sutra_name.trim();
    if sutra.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "sutra_name must not be empty",
        );
    }
    let conn = state.storage.conn();
    let res = storage::update_practice_record(
        &conn,
        auth.user_id,
        id,
        sutra,
        req.chant_count,
        req.duration_minutes,
        &req.record_date,
        &req.local_time,
        req.notes.as_deref(),
    )
    .and_then(|updated| match updated {
        None => Ok(None),
        Some((_, stats)) => Ok(Some((
            storage::list_practice_records(&conn, auth.user_id, 100, 0)?,
            stats,
        ))),
    });
    practice_records_response(res)
}

async fn delete_practice_record_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let conn = state.storage.conn();
    let res = storage::delete_practice_record(&conn, auth.user_id, id).and_then(
        |(deleted, stats)| {
            if !deleted {
                return Ok(None);
            }
            Ok(Some((
                storage::list_practice_records(&conn, auth.user_id, 100, 0)?,
                stats,
            )))
        },
    );
    practice_records_response(res)
}

async fn get_profile_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
) -> Response {
    let conn = state.storage.conn();
    let profile = match storage::get_profile(&conn, auth.user_id) {
        Ok(p) => p,
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    };
    let locked_practice = storage::get_locked_practice(&conn, auth.user_id)
        .ok()
        .flatten();
    ok_payload(HttpResponsePayload::ProfileUpdated {
        profile,
        locked_practice,
    })
}

#[derive(Debug, Deserialize)]
pub struct UpdateProfileRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub locked_practice: Option<LockedPractice>,
    #[serde(default)]
    pub locale: Option<String>,
}

async fn update_profile_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<UpdateProfileRequest>,
) -> Response {
    let conn = state.storage.conn();
    match storage::update_profile(
        &conn,
        auth.user_id,
        req.display_name.as_deref(),
        req.bio.as_deref(),
        req.locked_practice.as_ref(),
        req.locale.as_deref(),
    ) {
        Ok((profile, locked_practice)) => ok_payload(HttpResponsePayload::ProfileUpdated {
            profile,
            locked_practice,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct FollowRequest {
    pub target_username: String,
}

async fn follow_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<FollowRequest>,
) -> Response {
    let target = req.target_username.trim();
    if target.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "target_username must not be empty",
        );
    }
    let conn = state.storage.conn();
    match storage::toggle_follow(&conn, auth.user_id, target) {
        Ok(f) => ok_payload(HttpResponsePayload::FollowToggled {
            target_username: f.target_username,
            is_following: f.is_following,
            follower_count: f.follower_count,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct LeaderboardQuery {
    #[serde(default = "default_leaderboard_kind")]
    pub kind: String,
    #[serde(default = "default_leaderboard_limit")]
    pub limit: usize,
}

fn default_leaderboard_kind() -> String {
    "global".to_string()
}

fn default_leaderboard_limit() -> usize {
    50
}

async fn leaderboard_handler(
    OptionalMiniAppAuth(auth_opt): OptionalMiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Query(q): Query<LeaderboardQuery>,
) -> Response {
    let limit = q.limit.clamp(1, 100);
    let is_practice = q.kind.trim().eq_ignore_ascii_case("practice");
    let viewer_id = auth_opt.map(|a| a.user_id);
    let res = {
        let conn = state.storage.conn();
        if is_practice {
            storage::get_practice_leaderboard(&conn, viewer_id, limit)
        } else {
            storage::get_global_leaderboard(&conn, viewer_id, limit)
        }
    };
    match res {
        Ok(entries) => ok_payload(HttpResponsePayload::LeaderboardFetched {
            kind: if is_practice { "practice" } else { "global" }.to_string(),
            entries,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct HeartbeatRequest {
    #[serde(default = "default_activity_type")]
    pub activity_type: String,
}

fn default_activity_type() -> String {
    "global_sending".to_string()
}

async fn heartbeat_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<HeartbeatRequest>,
) -> Response {
    let activity = if req.activity_type.trim() == "zen_room" {
        "zen_room"
    } else {
        "global_sending"
    };
    let conn = state.storage.conn();
    match storage::upsert_online_heartbeat(&conn, auth.user_id, activity) {
        Ok(online_count) => ok_payload(HttpResponsePayload::HeartbeatAck {
            activity_type: activity.to_string(),
            online_count,
        }),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, "db_error", &e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct AiChatRequest {
    #[serde(alias = "prompt")]
    pub message: String,
    #[serde(default)]
    pub history: Vec<AiChatMessage>,
}

async fn call_external_ai_chat(
    state: &MiniAppApiState,
    base_url: &str,
    locked_title: Option<&str>,
    history: &[AiChatMessage],
    question: &str,
) -> Result<String, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let endpoint = if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    };
    let model = state
        .config
        .ai_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("gpt-4o-mini");
    let mut sys = DEFAULT_AI_SYSTEM_PROMPT.to_string();
    if let Some(lp) = locked_title {
        sys.push_str(&format!("\n用户当前一门深入的主修功课：《{lp}》。"));
    }
    let mut msgs = vec![json!({ "role": "system", "content": sys })];
    for m in history.iter().rev().take(6).rev() {
        msgs.push(json!({
            "role": if m.is_user { "user" } else { "assistant" },
            "content": m.text.trim()
        }));
    }
    msgs.push(json!({ "role": "user", "content": question }));

    let mut req = state
        .http
        .post(&endpoint)
        .json(&json!({ "model": model, "messages": msgs }));
    if let Some(key) = state
        .config
        .ai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.bearer_auth(key);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("AI upstream request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "AI upstream returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid AI upstream JSON: {e}"))?;
    val.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| "AI upstream returned empty completion".to_string())
}

async fn ai_chat_handler(
    auth: MiniAppAuth,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<AiChatRequest>,
) -> Response {
    let question = req.message.trim().to_string();
    if question.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "message must not be empty",
        );
    }
    let locked_title = {
        let conn = state.storage.conn();
        storage::get_locked_practice(&conn, auth.user_id)
            .ok()
            .flatten()
            .map(|lp| lp.title)
    };
    let Some(base_url) = state
        .config
        .ai_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "ai_unavailable",
                "message": "AI 服务未配置（FABUSHI_AI_BASE_URL 未设置）",
                "payload": HttpResponsePayload::AiChatUnavailable {
                    message: "AI 服务未配置，请联系管理员配置真实模型接口。".to_string(),
                }
            })),
        )
            .into_response();
    };

    match call_external_ai_chat(&state, base_url, locked_title.as_deref(), &req.history, &question)
        .await
    {
        Ok(reply) => ok_payload(HttpResponsePayload::AiChatReply { reply }),
        Err(reason) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "ai_unavailable",
                "message": reason,
                "payload": HttpResponsePayload::AiChatUnavailable {
                    message: "AI 服务暂时不可用，请稍后重试。".to_string(),
                }
            })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Manifest, Static Assets & Agent-Action Endpoint (Zero Synthetic Credits)
// ---------------------------------------------------------------------------

fn infer_request_base_url(headers: &HeaderMap) -> Option<String> {
    if let Ok(public) = std::env::var("FABUSHI_MINIAPP_PUBLIC_URL") {
        let trimmed = public.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let host = header_str(headers, "x-forwarded-host")
        .or_else(|| header_str(headers, "host"))
        .filter(|s| {
            s.len() <= 255
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
        })?;
    let proto = header_str(headers, "x-forwarded-proto")
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    Some(format!("{proto}://{host}"))
}

async fn serve_capability_manifest(headers: HeaderMap) -> Response {
    let base_url = infer_request_base_url(&headers);
    let manifest = fabushi_miniapp_capability_manifest(base_url.as_deref());
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(manifest),
    )
        .into_response()
}

async fn serve_app_wasm() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/wasm"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        crate::app_wasm_bytes(),
    )
        .into_response()
}

async fn serve_asset(AxumPath(name): AxumPath<String>) -> Response {
    match crate::asset_bytes(&name) {
        Some((bytes, mime)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            bytes,
        )
            .into_response(),
        None => err_response(StatusCode::NOT_FOUND, "asset_not_found", "Asset not found"),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct AgentActionUser {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AgentActionRequest {
    #[serde(default, alias = "tool_name", alias = "action", alias = "name")]
    pub tool: String,
    #[serde(default, alias = "args", alias = "params", alias = "input")]
    pub arguments: Value,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub user: Option<AgentActionUser>,
    #[serde(default)]
    pub resource_uri: Option<String>,
}

fn open_miniapp_button(state: &MiniAppApiState, text: &str) -> Value {
    json!({
        "text": text,
        "action_type": "open_miniapp",
        "payload": format!("gpui-miniapp://{}/{}", state.config.bot_username, state.config.short_name)
    })
}

fn rich_tool_response(
    status: StatusCode,
    ok: bool,
    summary: impl Into<String>,
    data: Value,
    state_summary: Option<Value>,
    buttons: Vec<Value>,
) -> Response {
    (
        status,
        Json(json!({
            "ok": ok,
            "summary": summary.into(),
            "data": data,
            "state_summary": state_summary,
            "buttons": buttons,
            "media_urls": []
        })),
    )
        .into_response()
}

fn rich_tool_error(
    status: StatusCode,
    code: &str,
    summary: impl Into<String>,
    extra_data: Value,
) -> Response {
    (
        status,
        Json(json!({
            "ok": false,
            "error": code,
            "summary": summary.into(),
            "data": extra_data,
            "state_summary": Value::Null,
            "buttons": [],
            "media_urls": []
        })),
    )
        .into_response()
}

fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn arg_u32(args: &Value, keys: &[&str]) -> Option<u32> {
    keys.iter().find_map(|k| {
        args.get(*k).and_then(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
        })
    })
}

async fn authenticate_agent_action(
    headers: &HeaderMap,
    state: &MiniAppApiState,
    req: &AgentActionRequest,
) -> Result<Option<MiniAppAuth>, Response> {
    if let Some(auth) = resolve_request_auth(headers, state).await? {
        return Ok(Some(auth));
    }
    if let Some(provided_token) = header_str(headers, "x-fabushi-bot-token") {
        let configured = state.config.bot_token.trim();
        if configured.is_empty() || !ct_eq_bytes(provided_token.as_bytes(), configured.as_bytes()) {
            return Err(rich_tool_error(
                StatusCode::UNAUTHORIZED,
                "invalid_bot_token",
                "Invalid X-Fabushi-Bot-Token secret",
                json!({ "error": "invalid_bot_token" }),
            ));
        }
        let uid = req
            .user_id
            .or_else(|| req.user.as_ref().and_then(|u| u.id))
            .or_else(|| header_str(headers, "x-fabushi-user-id").and_then(|s| s.parse().ok()))
            .filter(|&id| id > 0);
        if let Some(host_uid) = uid {
            let username = req
                .username
                .as_deref()
                .or_else(|| req.user.as_ref().and_then(|u| u.username.as_deref()))
                .or_else(|| header_str(headers, "x-fabushi-username"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("user_{host_uid}"));
            let display_name = req
                .display_name
                .as_deref()
                .or_else(|| req.user.as_ref().and_then(|u| u.display_name.as_deref()))
                .or_else(|| header_str(headers, "x-fabushi-display-name"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| username.clone());
            let identity = VerifiedFabushiIdentity {
                openid: format!("legacy_uid_{host_uid}"),
                unionid: None,
                display_name,
                username,
                avatar_url: String::new(),
                host_user_id: Some(host_uid),
            };
            let conn = state.storage.conn();
            let profile = storage::upsert_verified_identity(&conn, &identity).map_err(|e| {
                rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    e.to_string(),
                    json!({ "error": "db_error" }),
                )
            })?;
            return Ok(Some(MiniAppAuth {
                user_id: profile.user_id,
                openid: profile.openid,
                username: profile.username,
                display_name: profile.display_name,
                host_user_id: Some(host_uid),
            }));
        }
        return Ok(None);
    }

    Err(rich_tool_error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Missing Authorization Bearer session, X-Telegram-Init-Data, or X-Fabushi-Bot-Token",
        json!({ "error": "unauthorized" }),
    ))
}

fn require_agent_user(auth: Option<MiniAppAuth>) -> Result<MiniAppAuth, Response> {
    auth.ok_or_else(|| {
        rich_tool_error(
            StatusCode::BAD_REQUEST,
            "missing_user",
            "Missing authenticated user context",
            json!({ "error": "missing_user" }),
        )
    })
}

fn query_user_status_snapshot(
    state: &MiniAppApiState,
    auth: &MiniAppAuth,
) -> Result<(UserProfileDto, Option<LockedPractice>, crate::state::PracticeStatsDto, Value), String> {
    let conn = state.storage.conn();
    let profile = storage::get_profile(&conn, auth.user_id).map_err(|e| e.to_string())?;
    let locked = storage::get_locked_practice(&conn, auth.user_id).map_err(|e| e.to_string())?;
    let stats = storage::compute_practice_stats(&conn, auth.user_id).map_err(|e| e.to_string())?;
    let online_global = storage::get_online_count(&conn, "global_sending").unwrap_or(0);
    let online_zen = storage::get_online_count(&conn, "zen_room").unwrap_or(0);
    let transfer_fmt = format_leaderboard_bytes(profile.total_transfer_bytes);
    let status_text = format!(
        "已校验法布施 {}（{} 次）· 禅室共修 {} 次 / {} 遍 / 连续 {} 天",
        transfer_fmt,
        profile.total_transfer_count,
        profile.total_practice_sessions,
        profile.total_practice_chants,
        profile.consecutive_days,
    );
    let state_summary = json!({
        "active_tab": "headless",
        "execution_surface": "server_action",
        "authenticated": true,
        "is_transferring": false,
        "is_looping": false,
        "locked_practice": locked,
        "total_transfer_bytes": profile.total_transfer_bytes,
        "total_transfer_bytes_formatted": transfer_fmt,
        "total_transfer_count": profile.total_transfer_count,
        "total_practice_sessions": profile.total_practice_sessions,
        "total_practice_minutes": profile.total_practice_minutes,
        "total_practice_chants": profile.total_practice_chants,
        "consecutive_days": profile.consecutive_days,
        "online_global_sending_count": online_global,
        "online_zen_room_count": online_zen,
        "active_nodes": state.active_nodes().len(),
        "status_text": status_text,
    });
    Ok((profile, locked, stats, state_summary))
}

async fn agent_action_handler(
    headers: HeaderMap,
    State(state): State<Arc<MiniAppApiState>>,
    Json(req): Json<AgentActionRequest>,
) -> Response {
    let auth_opt = match authenticate_agent_action(&headers, &state, &req).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let tool = req.tool.trim();
    if tool == "read_resource"
        || tool == "webmcp_read_resource"
        || (tool.is_empty() && req.resource_uri.is_some())
    {
        let uri = req
            .resource_uri
            .as_deref()
            .or_else(|| arg_str(&req.arguments, &["uri", "resource_uri"]))
            .unwrap_or("");
        return match uri {
            "miniapp://fabushi/sutras" => rich_tool_response(
                StatusCode::OK,
                true,
                format!("已读取 {} 部规范佛经目录。", all_sutras().len()),
                json!({ "uri": uri, "sutras": all_sutras(), "count": all_sutras().len() }),
                None,
                vec![open_miniapp_button(&state, "📖 打开藏经阁")],
            ),
            "miniapp://fabushi/packages" => rich_tool_response(
                StatusCode::OK,
                true,
                format!("已读取 {} 个法宝包目录元数据。", all_dharma_packages().len()),
                json!({
                    "uri": uri,
                    "dharma_packages": all_dharma_packages(),
                    "count": all_dharma_packages().len()
                }),
                None,
                vec![open_miniapp_button(&state, "🌍 打开 全球法布施")],
            ),
            "miniapp://fabushi/state" => {
                let auth = match require_agent_user(auth_opt) {
                    Ok(a) => a,
                    Err(resp) => return resp,
                };
                match query_user_status_snapshot(&state, &auth) {
                    Ok((profile, locked, stats, state_summary)) => {
                        let status_text = state_summary["status_text"]
                            .as_str()
                            .unwrap_or("已读取用户状态")
                            .to_string();
                        rich_tool_response(
                            StatusCode::OK,
                            true,
                            status_text,
                            json!({
                                "uri": uri,
                                "profile": profile,
                                "locked_practice": locked,
                                "practice_stats": stats,
                                "nodes": state.active_nodes(),
                            }),
                            Some(state_summary),
                            vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
                        )
                    }
                    Err(e) => rich_tool_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        e,
                        json!({ "error": "internal_error" }),
                    ),
                }
            }
            _ => rich_tool_error(
                StatusCode::OK,
                "unknown_resource",
                format!("未知小程序资源 URI：{uri}"),
                json!({ "error": "unknown_resource", "uri": uri }),
            ),
        };
    }

    match tool {
        "fabushi_list_sutras" => {
            let titles: Vec<&str> = all_sutras().iter().map(|s| s.title.as_str()).collect();
            rich_tool_response(
                StatusCode::OK,
                true,
                format!(
                    "全球法布施内置 {} 部规范佛经（{}）。",
                    all_sutras().len(),
                    titles.join("、")
                ),
                json!({
                    "sutras": all_sutras(),
                    "dharma_packages": all_dharma_packages(),
                    "total_sutras": all_sutras().len(),
                    "total_packages": all_dharma_packages().len(),
                }),
                None,
                vec![open_miniapp_button(&state, "📖 打开藏经阁")],
            )
        }
        "fabushi_read_sutra" => {
            let raw = arg_str(&req.arguments, &["sutra", "title", "name", "id"]).unwrap_or("");
            if let Some(sutra) = find_sutra_fuzzy(raw) {
                rich_tool_response(
                    StatusCode::OK,
                    true,
                    format!(
                        "《{}》（{}）原文，共 {} 字。",
                        sutra.title,
                        sutra.category,
                        sutra.content.chars().count()
                    ),
                    json!({
                        "id": sutra.id,
                        "title": sutra.title,
                        "category": sutra.category,
                        "content": sutra.content,
                        "char_count": sutra.content.chars().count(),
                        "byte_len": sutra.content.len(),
                    }),
                    None,
                    vec![open_miniapp_button(
                        &state,
                        &format!("📖 在小程序中诵读《{}》", sutra.title),
                    )],
                )
            } else {
                let available: Vec<&str> = all_sutras().iter().map(|s| s.title.as_str()).collect();
                rich_tool_error(
                    StatusCode::OK,
                    "sutra_not_found",
                    format!("未找到经典「{raw}」。内置 8 部规范佛经：{}。", available.join("、")),
                    json!({ "error": "sutra_not_found", "available_sutras": available }),
                )
            }
        }
        "fabushi_get_status" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            match query_user_status_snapshot(&state, &auth) {
                Ok((profile, locked, stats, state_summary)) => {
                    let status_text = state_summary["status_text"]
                        .as_str()
                        .unwrap_or("已读取修行状态")
                        .to_string();
                    rich_tool_response(
                        StatusCode::OK,
                        true,
                        status_text,
                        json!({
                            "profile": profile,
                            "locked_practice": locked,
                            "practice_stats": stats,
                            "nodes": state.active_nodes(),
                            "execution_surface": "server_action",
                        }),
                        Some(state_summary),
                        vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
                    )
                }
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    e,
                    json!({ "error": "internal_error" }),
                ),
            }
        }
        "fabushi_send_dharma" | "dedicate_merit" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            if arg_str(
                &req.arguments,
                &["dharma_package", "dharmaPackage", "package", "package_key"],
            )
            .is_some()
            {
                return rich_tool_error(
                    StatusCode::OK,
                    "remote_package_unavailable",
                    "远程 R2 法宝包未配置下载源，严禁虚计字节；请发送内置佛经、自定义正文或通过分片上传接口发送真实本机文件。",
                    json!({ "error": "remote_package_unavailable" }),
                );
            }

            let raw_target = arg_str(
                &req.arguments,
                &["target_country", "targetCountry", "country", "region"],
            )
            .unwrap_or("ALL");
            let targets = match resolve_country_targets(raw_target) {
                Ok(t) => t,
                Err(msg) => {
                    return rich_tool_error(
                        StatusCode::OK,
                        "invalid_target_country",
                        msg,
                        json!({ "error": "invalid_target_country" }),
                    );
                }
            };

            // Only credit ACTUAL verified payload bytes received by the server (zero multiplier!).
            let (content_title, content_kind, payload_bytes): (String, &'static str, Vec<u8>) =
                if let Some(txt) = arg_str(&req.arguments, &["file_text", "fileText"]) {
                    let name = arg_str(&req.arguments, &["file_name", "fileName"])
                        .unwrap_or("custom.txt")
                        .to_string();
                    (name, "本机文件", txt.as_bytes().to_vec())
                } else if let Some(b64) = arg_str(&req.arguments, &["file_base64", "fileBase64"]) {
                    use base64::engine::general_purpose::STANDARD;
                    use base64::Engine as _;
                    let Ok(decoded) = STANDARD.decode(b64.trim()) else {
                        return rich_tool_error(
                            StatusCode::OK,
                            "invalid_file_base64",
                            "无效的 Base64 文件内容编码",
                            json!({ "error": "invalid_file_base64" }),
                        );
                    };
                    if decoded.is_empty() {
                        return rich_tool_error(
                            StatusCode::OK,
                            "empty_payload",
                            "文件内容不能为空",
                            json!({ "error": "empty_payload" }),
                        );
                    }
                    let name = arg_str(&req.arguments, &["file_name", "fileName"])
                        .unwrap_or("attachment.bin")
                        .to_string();
                    (name, "本机文件", decoded)
                } else if let Some(text) =
                    arg_str(&req.arguments, &["custom_text", "customText", "text"])
                {
                    let title = arg_str(&req.arguments, &["custom_title", "customTitle", "title"])
                        .map(normalize_scripture_query)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "自定义经文".to_string());
                    (title, "佛典经文", text.as_bytes().to_vec())
                } else if let Some(sutra_q) =
                    arg_str(&req.arguments, &["sutra", "title", "scripture"])
                {
                    let Some(sutra) = find_sutra_fuzzy(sutra_q) else {
                        let avail: Vec<&str> =
                            all_sutras().iter().map(|s| s.title.as_str()).collect();
                        return rich_tool_error(
                            StatusCode::OK,
                            "sutra_not_found",
                            format!("未找到内置经典「{sutra_q}」。可用：{}。", avail.join("、")),
                            json!({ "error": "sutra_not_found", "available_sutras": avail }),
                        );
                    };
                    (
                        sutra.title.clone(),
                        "佛典经文",
                        sutra.content.as_bytes().to_vec(),
                    )
                } else {
                    let default_sutra = sutra_by_title("心经").unwrap_or(&all_sutras()[0]);
                    (
                        default_sutra.title.clone(),
                        "佛典经文",
                        default_sutra.content.as_bytes().to_vec(),
                    )
                };

            let sha256 = hex::encode(Sha256::digest(&payload_bytes));
            let verified_bytes = payload_bytes.len() as u64;
            let mut rnd = [0u8; 12];
            let _ = getrandom::getrandom(&mut rnd);
            let session_id = format!("bs_agent_{}", hex::encode(rnd));
            let delivered_nodes = vec!["primary".to_string()];

            let recorded = {
                let conn = state.storage.conn();
                storage::record_verified_transfer(
                    &conn,
                    auth.user_id,
                    &session_id,
                    &content_title,
                    content_kind,
                    &targets,
                    &delivered_nodes,
                    verified_bytes,
                    &sha256,
                )
            };

            let bcfg = resolve_broadcast_config(&req.arguments, None);
            match recorded {
                Ok(tr) => {
                    let bytes_fmt = format_leaderboard_bytes(verified_bytes);
                    let total_fmt = format_leaderboard_bytes(tr.total_transfer_bytes);
                    let summary = format!(
                        "已完成真实校验法布施：《{}》（{}，档位 {}，SHA-256 {}…），累计已校验 {}（共 {} 次）。",
                        content_title,
                        bytes_fmt,
                        bcfg.speed_preset_label,
                        &sha256[..12],
                        total_fmt,
                        tr.total_transfer_count
                    );
                    if let Some(host_uid) = auth.host_user_id {
                        send_bot_api_dm_receipt(&state, host_uid, &summary).await;
                    }
                    rich_tool_response(
                        StatusCode::OK,
                        true,
                        summary,
                        json!({
                            "dispatched": true,
                            "session_id": session_id,
                            "content_title": content_title,
                            "content_kind": content_kind,
                            "verified_bytes": verified_bytes,
                            "sha256": sha256,
                            "delivered_nodes": delivered_nodes,
                            "target_countries": targets,
                            "speed_preset": bcfg.speed_preset,
                            "speed_preset_label": bcfg.speed_preset_label,
                            "broadcast_config": bcfg,
                            "total_transfer_bytes": tr.total_transfer_bytes,
                            "total_transfer_count": tr.total_transfer_count,
                        }),
                        None,
                        vec![open_miniapp_button(&state, "🌍 打开 全球法布施")],
                    )
                }
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    e.to_string(),
                    json!({ "error": "db_error" }),
                ),
            }
        }
        "fabushi_configure_broadcast" | "configure_broadcast" => {
            let bcfg = resolve_broadcast_config(&req.arguments, None);
            let speed_desc = bcfg.format_speed_limit();
            let summary = format!(
                "已解析发送参数（{}）：发送网速 {}、全球并发 {} 国、续传 {} 次、转经轮 {} 圈/{}ms、场能脉冲 {}ms、循环间隔 {}s。",
                bcfg.speed_preset_label,
                speed_desc,
                bcfg.global_concurrency,
                bcfg.sustain_bursts,
                bcfg.wheel_rounds_per_burst,
                bcfg.wheel_interval_ms,
                bcfg.field_interval_ms,
                bcfg.loop_interval_secs
            );
            rich_tool_response(
                StatusCode::OK,
                true,
                summary,
                json!({
                    "configured": true,
                    "speed_preset": bcfg.speed_preset,
                    "speed_preset_label": bcfg.speed_preset_label,
                    "broadcast_config": bcfg,
                }),
                None,
                vec![open_miniapp_button(&state, "🎛️ 打开 全球法布施")],
            )
        }
        "fabushi_stop_dharma" | "stop_dharma" => rich_tool_response(
            StatusCode::OK,
            true,
            "后台模拟循环已移除；若正在流式上传文件，请在小程序界面点击取消传输。",
            json!({ "stopped": false }),
            None,
            vec![open_miniapp_button(&state, "🪷 打开 全球法布施")],
        ),
        "fabushi_record_practice" => {
            let auth = match require_agent_user(auth_opt) {
                Ok(a) => a,
                Err(resp) => return resp,
            };
            let raw_sutra = arg_str(&req.arguments, &["sutra", "sutra_name", "title"]);
            let chant_count = arg_u32(&req.arguments, &["chant_count", "count"])
                .unwrap_or(108)
                .clamp(1, 100_000);
            let duration_minutes = arg_u32(&req.arguments, &["duration_minutes", "minutes"])
                .unwrap_or(15)
                .clamp(0, 1_440);
            let note = arg_str(&req.arguments, &["note", "notes"]);
            let saved = {
                let conn = state.storage.conn();
                let resolved_sutra = raw_sutra
                    .map(|r| {
                        find_sutra_fuzzy(r)
                            .map(|s| s.title.clone())
                            .unwrap_or_else(|| normalize_scripture_query(r))
                    })
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        storage::get_locked_practice(&conn, auth.user_id)
                            .ok()
                            .flatten()
                            .map(|lp| lp.title)
                    })
                    .unwrap_or_else(|| "心经".to_string());
                storage::record_practice_session(
                    &conn,
                    auth.user_id,
                    &resolved_sutra,
                    duration_minutes,
                    chant_count,
                    None,
                    None,
                    note,
                )
            };
            match saved {
                Ok(ps) => rich_tool_response(
                    StatusCode::OK,
                    true,
                    format!(
                        "已记录《{}》共修：{} 遍、{} 分钟（连续 {} 天）。",
                        ps.record.sutra_name,
                        ps.record.chant_count,
                        ps.record.duration_minutes,
                        ps.profile.consecutive_days
                    ),
                    json!({
                        "record": ps.record,
                        "practice_stats": ps.practice_stats,
                        "profile": ps.profile,
                    }),
                    None,
                    vec![open_miniapp_button(&state, "🧘 打开净心禅室")],
                ),
                Err(e) => rich_tool_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "db_error",
                    e.to_string(),
                    json!({ "error": "db_error" }),
                ),
            }
        }
        "fabushi_start_zen_practice" | "fabushi_switch_tab" | "fabushi_open_sheet" => {
            rich_tool_error(
                StatusCode::OK,
                "requires_webview_surface",
                format!("工具 `{tool}` 需要前台小程序界面（web_mcp）。"),
                json!({ "error": "requires_webview_surface", "tool": tool }),
            )
        }
        _ => rich_tool_error(
            StatusCode::OK,
            "unknown_tool",
            format!("未知小程序工具：{tool}"),
            json!({ "error": "unknown_tool", "tool": tool }),
        ),
    }
}

// ---------------------------------------------------------------------------
// CORS & Router Builders
// ---------------------------------------------------------------------------

async fn miniapp_cors(req: Request, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\r') && !s.contains('\n'))
        .map(ToString::to_string);

    let mut resp = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };

    let h = resp.headers_mut();
    let allow_origin = origin
        .as_deref()
        .and_then(|o| HeaderValue::from_str(o).ok())
        .unwrap_or_else(|| HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, allow_origin);
    h.insert(header::VARY, HeaderValue::from_static("Origin"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS"),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, X-Telegram-Init-Data, X-Fabushi-Session, X-Chunk-Sha256, Idempotency-Key, X-Fabushi-Bot-Token, X-Fabushi-User-Id, X-Fabushi-Username, X-Fabushi-Display-Name",
        ),
    );
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("*"),
    );
    resp
}

/// Builds the complete `/api/v1/fabushi-miniapp/*` Axum router suitable for mounting directly
/// inside `gpui_telegram_server` (in-process bridge) or running standalone.
pub fn build_miniapp_api_router(
    storage: Arc<MiniAppStorage>,
    bridge: Arc<dyn FabushiPlatformBridge>,
    config: MiniAppServerConfig,
) -> Router {
    let state = Arc::new(
        MiniAppApiState::new(storage, bridge, config)
            .expect("initialize MiniAppApiState"),
    );
    Router::new()
        .route("/api/v1/fabushi-miniapp/health", get(health_handler))
        .route("/api/v1/fabushi-miniapp/nodes", get(nodes_handler))
        .route("/api/v1/fabushi-miniapp/auth/session", post(auth_session_handler))
        .route("/api/v1/fabushi-miniapp/auth/logout", post(auth_logout_handler))
        .route("/api/v1/fabushi-miniapp/bootstrap", get(bootstrap_handler))
        .route(
            "/api/v1/fabushi-miniapp/broadcast/sessions",
            post(create_broadcast_session_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/{chunk_index}",
            put(upload_broadcast_chunk_handler)
                .layer(DefaultBodyLimit::max(BROADCAST_CHUNK_BODY_LIMIT)),
        )
        .route(
            "/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/commit",
            post(commit_broadcast_session_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}",
            delete(cancel_broadcast_session_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/broadcast/direct-receipt",
            post(record_direct_broadcast_receipt_handler),
        )
        .route("/api/v1/fabushi-miniapp/payments/plans", get(payment_plans_handler))
        .route(
            "/api/v1/fabushi-miniapp/payments/orders",
            get(list_payment_orders_handler).post(create_payment_order_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify",
            post(verify_payment_order_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/membership",
            post(legacy_membership_forbidden_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/transfer",
            post(legacy_unverified_transfer_disabled),
        )
        .route(
            "/api/v1/fabushi-miniapp/practice/session",
            post(practice_session_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/practice/record",
            get(list_practice_records_handler)
                .post(create_practice_record_handler)
                .put(update_practice_record_body),
        )
        .route(
            "/api/v1/fabushi-miniapp/practice/record/{id}",
            put(update_practice_record_by_id).delete(delete_practice_record_handler),
        )
        .route(
            "/api/v1/fabushi-miniapp/profile",
            get(get_profile_handler)
                .put(update_profile_handler)
                .post(update_profile_handler),
        )
        .route("/api/v1/fabushi-miniapp/follow", post(follow_handler))
        .route("/api/v1/fabushi-miniapp/leaderboard", get(leaderboard_handler))
        .route("/api/v1/fabushi-miniapp/heartbeat", post(heartbeat_handler))
        .route("/api/v1/fabushi-miniapp/ai-chat", post(ai_chat_handler))
        .route(
            "/api/v1/fabushi-miniapp/manifest.json",
            get(serve_capability_manifest),
        )
        .route(
            "/api/v1/fabushi-miniapp/agent-action",
            post(agent_action_handler).layer(DefaultBodyLimit::max(AGENT_ACTION_MAX_BODY_BYTES)),
        )
        .route("/api/v1/fabushi-miniapp/app.wasm", get(serve_app_wasm))
        .route("/api/v1/fabushi-miniapp/assets/{*name}", get(serve_asset))
        .layer(middleware::from_fn(miniapp_cors))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Standalone Server Wrapper (used by `src/bin/fabushi_miniapp_server.rs`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FabushiServerConfig {
    pub im_server_url: String,
    pub bot_token: String,
    pub bot_username: String,
    pub short_name: String,
    pub db_path: PathBuf,
    pub app_secret: Option<String>,
    pub session_secret: Option<String>,
    pub relay_nodes_json: Option<String>,
    pub ai_base_url: Option<String>,
    pub ai_api_key: Option<String>,
    pub ai_model: Option<String>,
}

pub struct FabushiServerState {
    pub config: FabushiServerConfig,
    pub storage: Arc<MiniAppStorage>,
    pub bridge: Arc<dyn FabushiPlatformBridge>,
    http: reqwest::Client,
}

impl FabushiServerState {
    pub fn open(config: FabushiServerConfig) -> Result<Self, String> {
        let storage = Arc::new(MiniAppStorage::open(&config.db_path)?);
        let bridge = Arc::new(HttpFabushiPlatformBridge::new(
            HttpFabushiPlatformBridgeConfig {
                platform_base_url: config.im_server_url.clone(),
                app_id: FLAGSHIP_APP_ID.to_string(),
                app_secret: config.app_secret.clone(),
                bot_token: (!config.bot_token.trim().is_empty())
                    .then(|| config.bot_token.clone()),
            },
        )?);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("init standalone reqwest: {e}"))?;
        Ok(Self {
            config,
            storage,
            bridge,
            http,
        })
    }
}

async fn serve_index() -> Html<&'static str> {
    Html(crate::hosted_bundle_html())
}

async fn serve_standalone_health() -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "service": "fabushi_miniapp_server",
            "version": crate::flagship_fapp::FLAGSHIP_APP_VERSION,
        })),
    )
        .into_response()
}

async fn serve_telegram_sdk_proxy(State(state): State<Arc<FabushiServerState>>) -> Response {
    let base = state.config.im_server_url.trim().trim_end_matches('/');
    if !base.is_empty() {
        let url = format!("{base}/js/telegram-web-app.js");
        if let Ok(resp) = state.http.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    return (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
                        text,
                    )
                        .into_response();
                }
            }
        }
    }
    err_response(
        StatusCode::BAD_GATEWAY,
        "sdk_proxy_unavailable",
        "Unable to fetch telegram-web-app.js from IM server",
    )
}

pub fn build_router(state: Arc<FabushiServerState>) -> Router {
    let api_cfg = MiniAppServerConfig {
        app_id: FLAGSHIP_APP_ID.to_string(),
        im_server_url: state.config.im_server_url.clone(),
        public_node_name: "Fabushi Primary Relay".to_string(),
        public_node_region: "global".to_string(),
        bot_token: state.config.bot_token.clone(),
        bot_username: state.config.bot_username.clone(),
        short_name: state.config.short_name.clone(),
        session_secret: state.config.session_secret.clone(),
        relay_nodes_json: state.config.relay_nodes_json.clone(),
        ai_base_url: state.config.ai_base_url.clone(),
        ai_api_key: state.config.ai_api_key.clone(),
        ai_model: state.config.ai_model.clone(),
    };
    let api_router = build_miniapp_api_router(
        Arc::clone(&state.storage),
        Arc::clone(&state.bridge),
        api_cfg,
    );
    Router::new()
        .route("/health", get(serve_standalone_health))
        .route("/", get(serve_index))
        .route("/index.html", get(serve_index))
        .route(
            "/.well-known/fabushi-miniapp.json",
            get(serve_capability_manifest),
        )
        .route("/js/telegram-web-app.js", get(serve_telegram_sdk_proxy))
        .with_state(state)
        .merge(api_router)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform_bridge::{
        BoxFuture, CreatedPlatformOrder, PlatformOrderStatus, VerifiedFabushiIdentity,
    };
    use std::path::Path;

    struct TestPlatformBridge {
        orders: Mutex<HashMap<String, PlatformOrderStatus>>,
    }

    impl TestPlatformBridge {
        fn new() -> Self {
            Self {
                orders: Mutex::new(HashMap::new()),
            }
        }

        fn mark_paid(&self, order_id: &str, rail: &str) {
            if let Some(o) = self.orders.lock().unwrap().get_mut(order_id) {
                o.status = "paid".to_string();
                o.rail = Some(rail.to_string());
                o.paid_at_unix = Some(now_epoch_secs());
            }
        }
    }

    impl FabushiPlatformBridge for TestPlatformBridge {
        fn verify_identity<'a>(
            &'a self,
            req: &'a AuthSessionExchangeRequest,
        ) -> BoxFuture<'a, Result<VerifiedFabushiIdentity, PlatformBridgeError>> {
            Box::pin(async move {
                match req.init_data.as_deref() {
                    Some("valid_alice_init_data") => Ok(VerifiedFabushiIdentity {
                        openid: "oid_alice_001".to_string(),
                        unionid: Some("uid_union_1".to_string()),
                        display_name: "莲心居士".to_string(),
                        username: "alice_real".to_string(),
                        avatar_url: String::new(),
                        host_user_id: Some(777),
                    }),
                    _ => Err(PlatformBridgeError::unauthorized(
                        "invalid_credentials",
                        "Rejected test credentials",
                    )),
                }
            })
        }

        fn create_payment_order<'a>(
            &'a self,
            req: &'a CreatePlatformOrderRequest,
        ) -> BoxFuture<'a, Result<CreatedPlatformOrder, PlatformBridgeError>> {
            Box::pin(async move {
                let order_id = format!("ord_mapp_{}", req.idempotency_key);
                let status = PlatformOrderStatus {
                    order_id: order_id.clone(),
                    app_id: FLAGSHIP_APP_ID.to_string(),
                    openid: req.openid.clone(),
                    status: "created".to_string(),
                    amount_minor: req.amount_minor,
                    currency: req.currency.clone(),
                    rail: None,
                    paid_at_unix: None,
                };
                self.orders
                    .lock()
                    .unwrap()
                    .entry(order_id.clone())
                    .or_insert(status);
                Ok(CreatedPlatformOrder {
                    order_id,
                    pay_token: "es256_test_pay_token".to_string(),
                    amount_minor: req.amount_minor,
                    currency: req.currency.clone(),
                    allowed_rails: req.allowed_rails.clone(),
                    expires_at_unix: now_epoch_secs() + 900,
                })
            })
        }

        fn get_payment_order_status<'a>(
            &'a self,
            order_id: &'a str,
        ) -> BoxFuture<'a, Result<PlatformOrderStatus, PlatformBridgeError>> {
            Box::pin(async move {
                self.orders
                    .lock()
                    .unwrap()
                    .get(order_id)
                    .cloned()
                    .ok_or_else(|| PlatformBridgeError::new(404, "order_not_found", "Not found"))
            })
        }
    }

    async fn spawn_test_server(
        bridge: Arc<TestPlatformBridge>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let storage = Arc::new(MiniAppStorage::open(Path::new(":memory:")).expect("mem db"));
        let app = build_miniapp_api_router(storage, bridge, MiniAppServerConfig::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn full_real_auth_chunked_broadcast_and_verified_payment_flow() {
        let bridge = Arc::new(TestPlatformBridge::new());
        let (base, server_task) = spawn_test_server(bridge.clone()).await;
        let client = reqwest::Client::new();

        // 0. CORS preflight allows fabushi-app://com.fabushi.global-dharma and X-Chunk-Sha256
        let cors_resp = client
            .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/fabushi-miniapp/nodes"))
            .header("Origin", "fabushi-app://com.fabushi.global-dharma")
            .send()
            .await
            .unwrap();
        assert_eq!(cors_resp.status().as_u16(), 204);
        assert_eq!(
            cors_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("fabushi-app://com.fabushi.global-dharma")
        );

        // 1. Unauthenticated bootstrap returns authenticated=false & empty leaderboard (zero fake seeds!)
        let boot_resp = client
            .get(format!("{base}/api/v1/fabushi-miniapp/bootstrap"))
            .send()
            .await
            .unwrap();
        assert_eq!(boot_resp.status().as_u16(), 200);
        let boot_unauth: Value = boot_resp.json().await.unwrap();
        assert_eq!(boot_unauth["payload"]["authenticated"], false);
        assert_eq!(boot_unauth["payload"]["leaderboard"].as_array().unwrap().len(), 0);
        assert_eq!(boot_unauth["payload"]["online_global_sending_count"], 0);

        // 2. Real auth session exchange
        let auth_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/auth/session"))
            .json(&json!({ "init_data": "valid_alice_init_data" }))
            .send()
            .await
            .unwrap();
        assert_eq!(auth_resp.status().as_u16(), 200);
        let auth_body: Value = auth_resp.json().await.unwrap();
        let token = auth_body["session_token"].as_str().unwrap().to_string();
        assert!(token.starts_with("fbms_"));
        assert_eq!(auth_body["profile"]["username"], "alice_real");
        assert_eq!(auth_body["profile"]["is_vip"], false);

        // 3. Legacy free-VIP /membership returns 403; legacy /transfer returns 410; unconfigured /ai-chat returns 503
        let vip_bypass = client
            .post(format!("{base}/api/v1/fabushi-miniapp/membership"))
            .bearer_auth(&token)
            .json(&json!({ "plan": "yearly" }))
            .send()
            .await
            .unwrap();
        assert_eq!(vip_bypass.status().as_u16(), 403);

        let legacy_tx = client
            .post(format!("{base}/api/v1/fabushi-miniapp/transfer"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(legacy_tx.status().as_u16(), 410);

        let ai_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/ai-chat"))
            .bearer_auth(&token)
            .json(&json!({ "message": "金刚经" }))
            .send()
            .await
            .unwrap();
        assert_eq!(ai_resp.status().as_u16(), 503);
        let ai_body: Value = ai_resp.json().await.unwrap();
        assert_eq!(ai_body["error"], "ai_unavailable");

        // 4. Real multi-chunk streaming broadcast with SHA-256 verification
        let chunk0 = vec![0x42u8; 512 * 1024];
        let chunk1 = vec![0x99u8; 128 * 1024];
        let mut full_hasher = Sha256::new();
        full_hasher.update(&chunk0);
        full_hasher.update(&chunk1);
        let full_sha = hex::encode(full_hasher.finalize());
        let total_bytes = (chunk0.len() + chunk1.len()) as u64;

        let sess_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/sessions"))
            .bearer_auth(&token)
            .json(&json!({
                "content_title": "demo_video.mp4",
                "content_kind": "本机文件",
                "target_countries": ["ALL"],
                "total_bytes": total_bytes,
                "expected_sha256": full_sha
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(sess_resp.status().as_u16(), 200);
        let sess_body: Value = sess_resp.json().await.unwrap();
        let sid = sess_body["session_id"].as_str().unwrap().to_string();
        assert_eq!(sess_body["total_chunks"], 2);

        // Wrong chunk SHA-256 rejected!
        let bad_chunk = client
            .put(format!("{base}/api/v1/fabushi-miniapp/broadcast/sessions/{sid}/chunks/0"))
            .bearer_auth(&token)
            .header("X-Chunk-Sha256", "0".repeat(64))
            .body(chunk0.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(bad_chunk.status().as_u16(), 400);

        // Valid chunks 0 & 1
        let sha0 = hex::encode(Sha256::digest(&chunk0));
        let c0_resp = client
            .put(format!("{base}/api/v1/fabushi-miniapp/broadcast/sessions/{sid}/chunks/0"))
            .bearer_auth(&token)
            .header("X-Chunk-Sha256", sha0)
            .body(chunk0)
            .send()
            .await
            .unwrap();
        assert_eq!(c0_resp.status().as_u16(), 200);
        let c0_body: Value = c0_resp.json().await.unwrap();
        assert_eq!(c0_body["received_bytes"], 512 * 1024);

        let sha1 = hex::encode(Sha256::digest(&chunk1));
        let c1_resp = client
            .put(format!("{base}/api/v1/fabushi-miniapp/broadcast/sessions/{sid}/chunks/1"))
            .bearer_auth(&token)
            .header("X-Chunk-Sha256", sha1)
            .body(chunk1)
            .send()
            .await
            .unwrap();
        assert_eq!(c1_resp.status().as_u16(), 200);
        let c1_body: Value = c1_resp.json().await.unwrap();
        assert_eq!(c1_body["received_bytes"], total_bytes);

        let commit_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/sessions/{sid}/commit"))
            .bearer_auth(&token)
            .json(&json!({ "expected_sha256": full_sha }))
            .send()
            .await
            .unwrap();
        assert_eq!(commit_resp.status().as_u16(), 200);
        let commit_body: Value = commit_resp.json().await.unwrap();
        assert_eq!(commit_body["receipt"]["verified_bytes"], total_bytes);
        assert_eq!(commit_body["receipt"]["sha256"], full_sha);
        assert_eq!(commit_body["total_transfer_bytes"], total_bytes);
        assert_eq!(commit_body["total_transfer_count"], 1);

        // 5. Real payment order creation -> unpaid verify returns 409 -> paid verify activates VIP
        let ord_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/payments/orders"))
            .bearer_auth(&token)
            .json(&json!({
                "sku_id": "vip_monthly",
                "currency": "XTR",
                "idempotency_key": "k_test_1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ord_resp.status().as_u16(), 200);
        let ord_body: Value = ord_resp.json().await.unwrap();
        let order_id = ord_body["order_id"].as_str().unwrap().to_string();

        let unpaid_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(unpaid_resp.status().as_u16(), 409);

        bridge.mark_paid(&order_id, "stars");
        let paid_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(paid_resp.status().as_u16(), 200);
        let paid_body: Value = paid_resp.json().await.unwrap();
        assert_eq!(paid_body["verified"], true);
        assert_eq!(paid_body["profile"]["is_vip"], true);
        assert_eq!(paid_body["profile"]["vip_plan"], "monthly");
        let vip_exp_first = paid_body["profile"]["vip_expires_at"].clone();

        // P0 Regression: replaying POST /payments/orders with the same idempotency_key
        // followed by /verify MUST NOT reset fulfilled=0 or extend vip_expires_at!
        let replay_ord = client
            .post(format!("{base}/api/v1/fabushi-miniapp/payments/orders"))
            .bearer_auth(&token)
            .json(&json!({
                "sku_id": "vip_monthly",
                "currency": "XTR",
                "idempotency_key": "k_test_1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(replay_ord.status().as_u16(), 200);
        let replay_ord_body: Value = replay_ord.json().await.unwrap();
        assert_eq!(replay_ord_body["order_id"], order_id);
        assert_eq!(replay_ord_body["order"]["status"], "paid");

        let replay_verify = client
            .post(format!("{base}/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(replay_verify.status().as_u16(), 200);
        let replay_verify_body: Value = replay_verify.json().await.unwrap();
        assert_eq!(replay_verify_body["profile"]["vip_expires_at"], vip_exp_first);

        // 6. Logout revokes session token immediately
        let out_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/auth/logout"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(out_resp.status().as_u16(), 200);

        let revoked_resp = client
            .get(format!("{base}/api/v1/fabushi-miniapp/profile"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(revoked_resp.status().as_u16(), 401);

        server_task.abort();
    }

    #[test]
    fn relay_node_parser_and_dns_ip_filter_block_ssrf_targets() {
        let raw = r#"[
            {"id":"good","name":"SG Edge","region":"ap-southeast","country_code":"SG","endpoint_url":"https://relay-sg.ombhrum.com"},
            {"id":"bad_http","name":"Insecure","endpoint_url":"http://relay.ombhrum.com"},
            {"id":"bad_loopback","name":"Local","endpoint_url":"https://127.0.0.1:8443"},
            {"id":"bad_imds","name":"IMDS","endpoint_url":"https://169.254.169.254/latest"}
        ]"#;
        let nodes = parse_and_validate_relay_nodes(Some(raw));
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, "good");

        assert_eq!(
            parse_https_host_port("https://relay-sg.ombhrum.com/v1"),
            Some(("relay-sg.ombhrum.com".to_string(), 443))
        );
        assert_eq!(
            parse_https_host_port("https://relay-sg.ombhrum.com:8443/v1"),
            Some(("relay-sg.ombhrum.com".to_string(), 8443))
        );
        assert!(parse_https_host_port("http://relay-sg.ombhrum.com").is_none());

        // DNS-resolved public IP check rejects empty, private, loopback, IMDS, and mixed lists
        let pub_addr: std::net::SocketAddr = "1.1.1.1:443".parse().unwrap();
        let loopback: std::net::SocketAddr = "127.0.0.1:443".parse().unwrap();
        let private_10: std::net::SocketAddr = "10.0.0.5:443".parse().unwrap();
        let imds: std::net::SocketAddr = "169.254.169.254:443".parse().unwrap();
        assert_eq!(select_verified_public_addr(&[pub_addr]), Some(pub_addr));
        assert!(select_verified_public_addr(&[]).is_none());
        assert!(select_verified_public_addr(&[loopback]).is_none());
        assert!(select_verified_public_addr(&[private_10]).is_none());
        assert!(select_verified_public_addr(&[imds]).is_none());
        assert!(select_verified_public_addr(&[pub_addr, loopback]).is_none());
    }

    #[tokio::test]
    async fn direct_global_broadcast_receipt_syncs_merit_idempotently_without_uploading_file_chunks()
    {
        let bridge = Arc::new(TestPlatformBridge::new());
        let (base, server_task) = spawn_test_server(bridge.clone()).await;
        let client = reqwest::Client::new();

        // /nodes advertises 249+ global countries and both direct transports
        let nodes_resp = client
            .get(format!("{base}/api/v1/fabushi-miniapp/nodes"))
            .send()
            .await
            .unwrap();
        assert_eq!(nodes_resp.status().as_u16(), 200);
        let nodes_body: Value = nodes_resp.json().await.unwrap();
        assert!(nodes_body["global_country_count"].as_u64().unwrap() >= 249);
        assert_eq!(
            nodes_body["direct_transports"],
            json!(["https_no_cors", "udp_direct"])
        );

        let sha = "a".repeat(64);
        let payload = json!({
            "receipt_id": "gd_round_1_abc",
            "transport": "udp_direct",
            "content_title": "僧伽吒经.txt",
            "content_kind": "本机文件",
            "content_sha256": sha,
            "content_bytes": 80_691,
            "delivered_bytes": 80_691 * 3,
            "delivered_countries": ["CN", "JP", "US"],
            "target_countries": ["ALL"]
        });

        // Unauthenticated caller -> 401
        let unauth = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // Authenticate
        let auth_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/auth/session"))
            .json(&json!({ "init_data": "valid_alice_init_data" }))
            .send()
            .await
            .unwrap();
        let token = auth_resp.json::<Value>().await.unwrap()["session_token"]
            .as_str()
            .unwrap()
            .to_string();

        // Reject invalid transport or overstated delivered_bytes
        let bad_transport = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "bad_1",
                "transport": "fake_timer",
                "content_title": "心经",
                "content_sha256": sha,
                "content_bytes": 1000,
                "delivered_bytes": 1000,
                "delivered_countries": ["CN"]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_transport.status().as_u16(), 400);

        let overstated = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "bad_2",
                "transport": "https_no_cors",
                "content_title": "心经",
                "content_sha256": sha,
                "content_bytes": 1000,
                "delivered_bytes": 999_999,
                "delivered_countries": ["CN", "JP"]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(overstated.status().as_u16(), 400);

        // Valid UDP direct receipt -> 200 & credits exact delivered_bytes
        let ok_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status().as_u16(), 200);
        let ok_body: Value = ok_resp.json().await.unwrap();
        assert_eq!(ok_body["transport"], "udp_direct");
        assert_eq!(ok_body["total_transfer_bytes"], 80_691 * 3);
        assert_eq!(ok_body["total_transfer_count"], 1);
        assert_eq!(
            ok_body["receipt"]["delivered_nodes"],
            json!(["CN", "JP", "US"])
        );

        // Idempotent replay with same receipt_id must NOT double-credit
        let replay = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status().as_u16(), 200);
        let replay_body: Value = replay.json().await.unwrap();
        assert_eq!(replay_body["total_transfer_bytes"], 80_691 * 3);
        assert_eq!(replay_body["total_transfer_count"], 1);

        // Local Prayer Wheel + Field Energy receipt (udp_loopback) -> 200 & credits exact rounds
        let local_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "gd_local_1",
                "transport": "udp_loopback",
                "content_title": "心经",
                "content_kind": "佛典经文",
                "content_sha256": sha,
                "content_bytes": 1_000,
                "delivered_bytes": 12_000,
                "delivered_countries": ["LOCAL_LOOPBACK", "LOCAL_FIELD"],
                "loopback_rounds": 8,
                "field_pulses": 4
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(local_resp.status().as_u16(), 200);
        let local_body: Value = local_resp.json().await.unwrap();
        assert_eq!(local_body["transport"], "udp_loopback");
        assert_eq!(local_body["total_transfer_bytes"], 80_691 * 3 + 12_000);
        assert_eq!(local_body["total_transfer_count"], 2);

        // Background loop receipt with `include_leaderboard: false` -> skips leaderboard query
        // (returns null so client retains cached list) while still crediting exact verified bytes.
        let bg_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_bg_noleaderboard_1",
                "transport": "udp_direct",
                "content_title": "僧伽吒经",
                "content_sha256": sha,
                "content_bytes": 1_000,
                "delivered_bytes": 2_000,
                "delivered_countries": ["CN", "JP"],
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bg_resp.status().as_u16(), 200);
        let bg_body: Value = bg_resp.json().await.unwrap();
        assert_eq!(bg_body["total_transfer_bytes"], 80_691 * 3 + 12_000 + 2_000);
        assert_eq!(bg_body["total_transfer_count"], 3);
        assert!(bg_body["leaderboard"].is_null());

        // Full-file large payload (20.5 MiB x 250 countries = 5.125 GiB) & sustain repeat receipts
        // MUST be accepted (previously silently rejected by 512 MiB cap / missing country_repeats).
        let all_iso: Vec<String> = crate::countries::COUNTRY_NAMES
            .iter()
            .map(|(code, _)| (*code).to_string())
            .collect();
        let file_20_5m: u64 = 20 * 1024 * 1024 + 512 * 1024;
        let full_250_bytes = file_20_5m * (all_iso.len() as u64);
        let big_full_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_full_250_big",
                "transport": "udp_direct",
                "content_title": "大般若经音频.mp3",
                "content_kind": "佛法音视频",
                "content_sha256": sha,
                "content_bytes": file_20_5m,
                "delivered_bytes": full_250_bytes,
                "delivered_countries": all_iso,
                "country_repeats": 1,
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(big_full_resp.status().as_u16(), 200);
        let big_body: Value = big_full_resp.json().await.unwrap();
        assert_eq!(
            big_body["total_transfer_bytes"],
            80_691 * 3 + 12_000 + 2_000 + full_250_bytes
        );

        // Small scripture with balanced preset sustain repeats (`country_repeats: 3`) -> 200,
        // while claiming > 3x still fails closed with 400.
        let rep_ok = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_rep_ok",
                "transport": "udp_direct",
                "content_title": "金刚经",
                "content_sha256": sha,
                "content_bytes": 78_800,
                "delivered_bytes": 78_800 * 3 * 2,
                "delivered_countries": ["CN", "JP"],
                "country_repeats": 3,
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(rep_ok.status().as_u16(), 200);

        let rep_over = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_rep_over",
                "transport": "udp_direct",
                "content_title": "金刚经",
                "content_sha256": sha,
                "content_bytes": 78_800,
                "delivered_bytes": 78_800 * 3 * 2 + 1,
                "delivered_countries": ["CN", "JP"],
                "country_repeats": 3,
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(rep_over.status().as_u16(), 400);

        // AI tool: `fabushi_configure_broadcast` resolves speed gears + free bandwidth custom overrides
        let cfg_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/agent-action"))
            .bearer_auth(&token)
            .json(&json!({
                "tool_name": "fabushi_configure_broadcast",
                "arguments": {
                    "speed_preset": "swift",
                    "global_concurrency": 12,
                    "speed_limit_kbps": 5120,
                    "wheel_rounds_per_burst": 16
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cfg_resp.status().as_u16(), 200);
        let cfg_body: Value = cfg_resp.json().await.unwrap();
        assert_eq!(cfg_body["ok"], true);
        assert_eq!(cfg_body["data"]["configured"], true);
        assert_eq!(cfg_body["data"]["speed_preset"], "custom");
        assert_eq!(cfg_body["data"]["broadcast_config"]["global_concurrency"], 12);
        assert_eq!(cfg_body["data"]["broadcast_config"]["speed_limit_kbps"], 5120);
        assert_eq!(cfg_body["data"]["broadcast_config"]["wheel_rounds_per_burst"], 16);

        // AI tool: `fabushi_send_dharma` with one-shot `speed_preset: "turbo"`
        let send_resp = client
            .post(format!("{base}/api/v1/fabushi-miniapp/agent-action"))
            .bearer_auth(&token)
            .json(&json!({
                "tool_name": "fabushi_send_dharma",
                "arguments": {
                    "sutra": "心经",
                    "target_country": "CN",
                    "speed_preset": "turbo"
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(send_resp.status().as_u16(), 200);
        let send_body: Value = send_resp.json().await.unwrap();
        assert_eq!(send_body["ok"], true);
        assert_eq!(send_body["data"]["dispatched"], true);
        assert_eq!(send_body["data"]["speed_preset"], "turbo");
        assert_eq!(send_body["data"]["broadcast_config"]["global_concurrency"], 16);
        assert_eq!(send_body["data"]["broadcast_config"]["speed_limit_kbps"], 0);

        // Unlimited file-size direct broadcast receipts (> 100 MiB and > 64 GiB) succeed when
        // delivered_bytes <= content_bytes * effective_units, and inflated receipts still fail closed.
        let five_hundred_mb: u64 = 500 * 1024 * 1024;
        let big_ok = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_big_500mb_x10",
                "transport": "udp_direct",
                "content_title": "超清佛法开示_500MB.mp4",
                "content_sha256": sha,
                "content_bytes": five_hundred_mb,
                "delivered_bytes": five_hundred_mb * 10,
                "delivered_countries": ["CN", "JP", "US", "GB", "DE", "FR", "IN", "TH", "SG", "AU"],
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(big_ok.status().as_u16(), 200);

        let hundred_gb: u64 = 100 * 1024 * 1024 * 1024;
        let huge_ok = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_huge_100gb_x1",
                "transport": "udp_direct",
                "content_title": "大藏经全集_100GB.tar",
                "content_sha256": sha,
                "content_bytes": hundred_gb,
                "delivered_bytes": hundred_gb,
                "delivered_countries": ["CN"],
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(huge_ok.status().as_u16(), 200);

        let huge_inflated = client
            .post(format!("{base}/api/v1/fabushi-miniapp/broadcast/direct-receipt"))
            .bearer_auth(&token)
            .json(&json!({
                "receipt_id": "udp_huge_100gb_inflated",
                "transport": "udp_direct",
                "content_title": "大藏经全集_100GB.tar",
                "content_sha256": sha,
                "content_bytes": hundred_gb,
                "delivered_bytes": hundred_gb + 1,
                "delivered_countries": ["CN"],
                "include_leaderboard": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(huge_inflated.status().as_u16(), 400);

        server_task.abort();
    }
}
