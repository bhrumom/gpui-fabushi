use crate::auth::verify_password;
use crate::db::mcp_oauth_store::{
    MCP_AUTH_CODE_TTL_MS, McpCodeExchangeOutcome, McpOAuthClientRecord, McpOAuthCodeRecord,
    McpRefreshOutcome, ct_str_eq, random_b64url, random_hex, sha256_hex,
};
use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Json, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use chrono::Utc;
use fabushi_core::types::UserId;
use fabushi_proto::remote_control_contracts::{
    McpOAuthGrantSummaryDto, McpOAuthGrantsResponse,
};
use parking_lot::RwLock;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use url::{Host, Url};

pub const MCP_NON_VAULT_SCOPES: &[&str] = &[
    "devices:read",
    "devices:connect",
    "screen:view",
    "input:control",
    "terminal:exec",
    "files:read",
    "files:write",
    "assist:manage",
    "power:control",
    "messaging:read",
    "messaging:write",
    "chats:read",
    "miniapp:control",
    "tasks:manage",
    "connectors:read",
    "connectors:use",
];

pub const MCP_SUPPORTED_SCOPES: &[&str] = &[
    "devices:read",
    "devices:connect",
    "screen:view",
    "input:control",
    "terminal:exec",
    "files:read",
    "files:write",
    "assist:manage",
    "power:control",
    "messaging:read",
    "messaging:write",
    "chats:read",
    "miniapp:control",
    "tasks:manage",
    "connectors:read",
    "connectors:use",
    "vault:read_meta",
    "vault:inject",
    "vault:manage",
];

/// Default OAuth scopes advertised in `401 WWW-Authenticate` and used when an MCP client
/// omits `scope` on `/oauth/authorize`.
///
/// Security invariant: `vault:*` scopes are NEVER included in `MCP_DEFAULT_SCOPES` (default-off).
pub const MCP_DEFAULT_SCOPES: &[&str] = MCP_NON_VAULT_SCOPES;

pub fn default_mcp_oauth_scope_string() -> String {
    MCP_DEFAULT_SCOPES.join(" ")
}

fn is_legacy_minimal_scope_request(scopes: &[String]) -> bool {
    scopes.len() == 2
        && scopes.iter().any(|s| s == "devices:read")
        && scopes.iter().any(|s| s == "devices:connect")
}

const OAUTH_TX_COOKIE_NAME: &str = "fbmcp_oauth_sess";
const OAUTH_USER_COOKIE_NAME: &str = "fbmcp_user_sess";
const OAUTH_TX_TTL_MS: i64 = 15 * 60_000;
const OAUTH_USER_COOKIE_TTL_MS: i64 = 24 * 3_600_000;

#[derive(Debug, Clone)]
pub struct PendingOAuthTx {
    pub tx_id: String,
    pub cookie_secret_hash: String,
    pub csrf_token: String,
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub issuer: String,
    pub resource: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub requested_scopes: Vec<String>,
    pub state_param: Option<String>,
    pub authenticated_user_id: Option<u64>,
    pub qr_pair_token: Option<String>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Default)]
pub struct McpOAuthRuntimeState {
    pending_txs: RwLock<HashMap<String, PendingOAuthTx>>,
    user_cookies: RwLock<HashMap<String, (u64, i64)>>,
}

impl McpOAuthRuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prune_expired(&self, now_ms: i64) {
        let mut txs = self.pending_txs.write();
        if txs.len() > 256 {
            txs.retain(|_, v| v.expires_at_ms > now_ms);
        }
        let mut cookies = self.user_cookies.write();
        if cookies.len() > 256 {
            cookies.retain(|_, (_, exp)| *exp > now_ms);
        }
    }
}

fn parse_cf_visitor_scheme(headers: &HeaderMap) -> Option<&'static str> {
    let raw = headers.get("cf-visitor")?.to_str().ok()?;
    let parsed: Value = serde_json::from_str(raw).ok()?;
    match parsed.get("scheme")?.as_str()? {
        "https" => Some("https"),
        "http" => Some("http"),
        _ => None,
    }
}

fn extract_host_and_port(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('@')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (ip, tail) = rest.split_once(']')?;
        let port = if let Some(port_s) = tail.strip_prefix(':') {
            Some(port_s.parse::<u16>().ok()?)
        } else if tail.is_empty() {
            None
        } else {
            return None;
        };
        return Some((ip.to_ascii_lowercase(), port));
    }
    let (host_part, port) = if let Some((h, port_s)) = trimmed.rsplit_once(':') {
        (h, Some(port_s.parse::<u16>().ok()?))
    } else {
        (trimmed, None)
    };
    let clean = host_part.trim_end_matches('.').to_ascii_lowercase();
    (!clean.is_empty()).then_some((clean, port))
}

fn extract_hostname_only(raw: &str) -> Option<String> {
    extract_host_and_port(raw).map(|(h, _)| h)
}

fn url_host_and_port(raw_url: &str) -> Option<(String, Option<u16>)> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| !h.is_empty())?;
    Some((host, parsed.port()))
}

fn url_hostname_lower(raw_url: &str) -> Option<String> {
    url_host_and_port(raw_url).map(|(h, _)| h)
}

fn default_public_scheme(state: &AppState) -> &'static str {
    if let Ok(parsed) = url::Url::parse(state.atproto.public_url.trim()) {
        if parsed.scheme() == "https" {
            return "https";
        }
        if parsed.scheme() == "http" {
            return "http";
        }
    }
    if let Ok(parsed) = url::Url::parse(state.config.normalized_public_base_url())
        && parsed.scheme() == "https"
    {
        return "https";
    }
    "http"
}

fn is_trusted_public_host(candidate: &str, proto: &str, state: &AppState) -> bool {
    let Some((host_only, opt_port)) = extract_host_and_port(candidate) else {
        return false;
    };

    let allow_local = state.atproto.dev_mode
        || state.config.is_in_memory()
        || matches!(
            state.config.host.as_str(),
            "127.0.0.1" | "localhost" | "::1"
        );

    let is_local_host =
        allow_local && matches!(host_only.as_str(), "localhost" | "127.0.0.1" | "::1");

    let host_trusted = is_local_host
        || matches!(
            host_only.as_str(),
            "connect.ombhrum.com" | "mcp.ombhrum.com"
        )
        || {
            let pds_host = state
                .atproto
                .pds_hostname
                .trim()
                .trim_end_matches('.')
                .to_ascii_lowercase();
            !pds_host.is_empty() && host_only == pds_host
        }
        || [
            Some(state.atproto.public_url.as_str()),
            Some(state.config.normalized_public_base_url()),
        ]
        .into_iter()
        .flatten()
        .any(|u| url_hostname_lower(u).as_deref() == Some(host_only.as_str()))
        || ["PDS_PUBLIC_URL", "PUBLIC_BASE_URL", "MCP_PUBLIC_BASE_URL"]
            .into_iter()
            .any(|k| {
                std::env::var(k)
                    .ok()
                    .and_then(|v| url_hostname_lower(&v))
                    .as_deref()
                    == Some(host_only.as_str())
            })
        || std::env::var("PDS_HOSTNAME").ok().is_some_and(|env_host| {
            env_host
                .trim()
                .trim_end_matches('.')
                .eq_ignore_ascii_case(&host_only)
        })
        || std::env::var("TRUSTED_PUBLIC_HOSTS")
            .ok()
            .is_some_and(|extra| {
                extra
                    .split(',')
                    .any(|item| extract_hostname_only(item).as_deref() == Some(host_only.as_str()))
            });

    if !host_trusted {
        return false;
    }

    let Some(port) = opt_port else {
        return true;
    };
    if is_local_host {
        return true;
    }

    let is_canonical_port = (proto == "https" && port == 443) || (proto == "http" && port == 80);
    if is_canonical_port {
        return true;
    }

    let port_explicitly_configured = [
        Some(state.atproto.public_url.as_str()),
        Some(state.config.normalized_public_base_url()),
    ]
    .into_iter()
    .flatten()
    .filter_map(url_host_and_port)
    .any(|(h, p)| h == host_only && p == Some(port))
        || ["PDS_PUBLIC_URL", "PUBLIC_BASE_URL", "MCP_PUBLIC_BASE_URL"]
            .into_iter()
            .filter_map(|k| std::env::var(k).ok())
            .filter_map(|v| url_host_and_port(&v))
            .any(|(h, p)| h == host_only && p == Some(port));

    port_explicitly_configured
}

pub fn resolve_public_base_url(headers: &HeaderMap, state: &AppState) -> String {
    // Prefer X-Fabushi-Forwarded-Proto because Cloudflare Workers overwrites X-Forwarded-Proto
    // when fetching a plaintext HTTP origin.
    let forwarded_proto = headers
        .get("x-fabushi-forwarded-proto")
        .or_else(|| headers.get("x-forwarded-proto"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| matches!(*s, "http" | "https"))
        .or_else(|| parse_cf_visitor_scheme(headers));

    let proto = forwarded_proto.unwrap_or_else(|| default_public_scheme(state));

    let forwarded_host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| is_trusted_public_host(s, proto, state));

    if let Some(fh) = forwarded_host {
        return format!("{proto}://{fh}");
    }

    if let Ok(env_val) = std::env::var("MCP_PUBLIC_BASE_URL") {
        let trimmed = env_val.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| is_trusted_public_host(s, proto, state));
    if let Some(h) = host {
        format!("{proto}://{h}")
    } else if !state.atproto.public_url.trim().is_empty() {
        state.atproto.public_url.trim_end_matches('/').to_string()
    } else if let Ok(env_pub) = std::env::var("PUBLIC_BASE_URL") {
        let trimmed = env_pub.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            state.config.normalized_public_base_url().to_string()
        }
    } else {
        state.config.normalized_public_base_url().to_string()
    }
}

pub fn is_supported_scope(scope: &str) -> bool {
    MCP_SUPPORTED_SCOPES.contains(&scope.trim())
}

pub fn parse_scopes(raw: Option<&str>) -> std::result::Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(s) = raw {
        for part in s.split_whitespace() {
            let clean = part.trim();
            if clean.is_empty() {
                continue;
            }
            if !is_supported_scope(clean) {
                return Err(format!("Unsupported OAuth scope: `{clean}`"));
            }
            if seen.insert(clean.to_string()) {
                out.push(clean.to_string());
            }
        }
    }
    Ok(out)
}

pub fn validate_redirect_uri(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(|c| c.is_control()) {
        return Err("Redirect URI is empty or contains invalid characters".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid redirect URI: {e}"))?;
    if parsed.fragment().is_some() {
        return Err("Redirect URI must not contain a fragment".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Redirect URI must not contain userinfo".to_string());
    }

    match parsed.scheme() {
        "https" => {
            let Some(host) = parsed.host() else {
                return Err("HTTPS redirect URI requires a host".to_string());
            };
            if matches!(host, Host::Ipv4(ip) if ip == Ipv4Addr::UNSPECIFIED)
                || matches!(host, Host::Ipv6(ip) if ip == Ipv6Addr::UNSPECIFIED)
            {
                return Err("Unspecified IP host is not permitted".to_string());
            }
            Ok(trimmed.to_string())
        }
        "http" => {
            let Some(host) = parsed.host() else {
                return Err("HTTP redirect URI requires a loopback host".to_string());
            };
            let is_loopback = match host {
                Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
                Host::Ipv4(ip) => ip == Ipv4Addr::LOCALHOST,
                Host::Ipv6(ip) => ip == Ipv6Addr::LOCALHOST,
            };
            if !is_loopback {
                return Err(
                    "Non-loopback http:// redirect URIs are rejected; use https:// or loopback (127.0.0.1 / localhost / [::1])".to_string(),
                );
            }
            Ok(trimmed.to_string())
        }
        "cursor" | "vscode" | "antigravity" | "claude" => {
            if parsed.host_str().is_none() && parsed.path().is_empty() {
                return Err("IDE custom scheme redirect URI requires authority or path".to_string());
            }
            if parsed.path().contains("..") {
                return Err("Path traversal is not permitted in redirect URI".to_string());
            }
            Ok(trimmed.to_string())
        }
        other => Err(format!("Unsupported redirect_uri scheme `{other}`")),
    }
}

pub fn validate_target_resource(
    raw: Option<&str>,
    base_url: &str,
) -> std::result::Result<String, String> {
    let expected_mcp = format!("{}/mcp", base_url.trim_end_matches('/'));
    let Some(r) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(expected_mcp);
    };
    let r_norm = r.trim_end_matches('/');
    let base_norm = base_url.trim_end_matches('/');
    if r_norm == expected_mcp || r_norm == base_norm {
        return Ok(r_norm.to_string());
    }
    Err(format!(
        "Invalid resource audience `{r}`; expected `{expected_mcp}`"
    ))
}

async fn resolve_oauth_client(
    state: &AppState,
    client_id: &str,
) -> std::result::Result<McpOAuthClientRecord, String> {
    let trimmed = client_id.trim();
    if trimmed.is_empty() {
        return Err("client_id is required".to_string());
    }
    if let Ok(Some(rec)) = state.db.get_mcp_oauth_client(trimmed) {
        return Ok(rec);
    }

    if trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid CIMD client_id URL: {e}"))?;
        if parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("CIMD URL must not contain fragments or userinfo".to_string());
        }
        // Syntactic check first so offline mode still rejects private/internal hosts deterministically.
        crate::security::ssrf::validate_url_syntax(trimmed, state.config.ssrf_allow_private_nets)
            .map_err(|e| format!("CIMD URL blocked by SSRF policy: {e}"))?;

        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return Err("Unknown CIMD client in offline mode".to_string());
        }

        // Full DNS-resolved SSRF validation + DNS-pinned client (defeats DNS rebinding & redirect SSRF).
        let validated = crate::security::ssrf::validate_outbound_url(
            trimmed,
            state.config.ssrf_allow_private_nets,
        )
        .await
        .map_err(|e| format!("CIMD URL blocked by SSRF policy: {e}"))?;
        let client = crate::security::ssrf::ssrf_http_client_for(
            &validated,
            false,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(5),
        )
        .map_err(|e| format!("HTTP client error: {e}"))?;
        let resp = client
            .get(trimmed)
            .header(axum::http::header::USER_AGENT, "Fabushi-MCP-OAuth/1.0")
            .send()
            .await
            .map_err(|e| format!("Failed fetching CIMD metadata: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("CIMD endpoint returned HTTP {}", resp.status()));
        }
        let body = crate::security::ssrf::read_response_bytes_bounded(resp, 64 * 1024)
            .await
            .map_err(|_| "CIMD metadata document exceeds 64KB limit".to_string())?;
        let meta: Value = serde_json::from_slice(&body)
            .map_err(|e| format!("Malformed CIMD JSON document: {e}"))?;
        let doc_cid = meta.get("client_id").and_then(|v| v.as_str()).unwrap_or("");
        if doc_cid != trimmed {
            return Err("CIMD client_id field does not match document URL".to_string());
        }
        let client_name = meta
            .get("client_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("MCP Client")
            .to_string();
        let raw_uris = meta
            .get("redirect_uris")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "CIMD metadata missing redirect_uris array".to_string())?;
        let mut redirect_uris = Vec::with_capacity(raw_uris.len());
        for u in raw_uris {
            let s = u
                .as_str()
                .ok_or_else(|| "redirect_uris must be strings".to_string())?;
            redirect_uris.push(validate_redirect_uri(s)?);
        }
        if redirect_uris.is_empty() {
            return Err("CIMD metadata must specify at least one redirect_uri".to_string());
        }
        // MCP SEP-3149: support plural token_endpoint_auth_methods_supported (e.g. ChatGPT CIMD)
        // alongside legacy singular token_endpoint_auth_method.
        let allows_none = meta
            .get("token_endpoint_auth_methods_supported")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().any(|m| m.as_str() == Some("none")))
            .unwrap_or_else(|| {
                meta.get("token_endpoint_auth_method")
                    .and_then(|v| v.as_str())
                    .map(|m| m == "none")
                    .unwrap_or(true)
            });
        if !allows_none {
            return Err("CIMD client does not permit token_endpoint_auth_method=none".to_string());
        }
        let rec = McpOAuthClientRecord {
            client_id: trimmed.to_string(),
            client_name,
            redirect_uris,
            token_endpoint_auth_method: "none".to_string(),
            client_secret_hash: None,
            is_cimd: true,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        let _ = state.db.upsert_mcp_oauth_client(&rec);
        return Ok(rec);
    }

    Err(format!("Unknown OAuth client_id `{trimmed}`"))
}

// ============================================================================
// Discovery Endpoints (RFC 9728, RFC 8414, OpenID Connect Discovery)
// ============================================================================

pub async fn oauth_protected_resource_metadata(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let base = resolve_public_base_url(&headers, &state);
    let body = json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
        "scopes_supported": MCP_SUPPORTED_SCOPES,
        "resource_name": "Fabushi Official MCP Server",
        "resource_documentation": format!("{base}/.well-known/oauth-authorization-server"),
    });
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

pub async fn oauth_authorization_server_metadata(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let base = resolve_public_base_url(&headers, &state);
    let body = json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "scopes_supported": MCP_SUPPORTED_SCOPES,
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
        "code_challenge_methods_supported": ["S256"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
    });
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

// ============================================================================
// RFC 7591 Dynamic Client Registration
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct DynamicRegisterRequest {
    #[serde(default)]
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
}

pub async fn oauth_register(
    State(state): State<Arc<AppState>>,
    Json(req): Json<DynamicRegisterRequest>,
) -> Response {
    if req.redirect_uris.is_empty() {
        return oauth_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris must be a non-empty array",
        );
    }

    let mut validated_uris = Vec::with_capacity(req.redirect_uris.len());
    for raw in &req.redirect_uris {
        match validate_redirect_uri(raw) {
            Ok(u) => validated_uris.push(u),
            Err(reason) => {
                return oauth_json_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", &reason);
            }
        }
    }

    let auth_method = req
        .token_endpoint_auth_method
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    if !matches!(
        auth_method,
        "none" | "client_secret_post" | "client_secret_basic"
    ) {
        return oauth_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "token_endpoint_auth_method must be 'none', 'client_secret_post', or 'client_secret_basic'",
        );
    }

    let client_name = req
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MCP AI Client")
        .chars()
        .take(128)
        .collect::<String>();

    let now_ms = Utc::now().timestamp_millis();
    let client_id = format!("fbmcp_cli_{}", random_hex(12));
    let (plain_secret, secret_hash) =
        if matches!(auth_method, "client_secret_post" | "client_secret_basic") {
            let sec = format!("fbmcp_cs_{}", random_b64url(24));
            let h = sha256_hex(&sec);
            (Some(sec), Some(h))
        } else {
            (None, None)
        };

    let rec = McpOAuthClientRecord {
        client_id: client_id.clone(),
        client_name: client_name.clone(),
        redirect_uris: validated_uris.clone(),
        token_endpoint_auth_method: auth_method.to_string(),
        client_secret_hash: secret_hash,
        is_cimd: false,
        created_at_ms: now_ms,
    };

    if let Err(e) = state.db.upsert_mcp_oauth_client(&rec) {
        return err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            &e.to_string(),
        );
    }

    let mut resp_json = json!({
        "client_id": client_id,
        "client_name": client_name,
        "redirect_uris": validated_uris,
        "token_endpoint_auth_method": auth_method,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "client_id_issued_at": now_ms / 1000,
    });
    if let Some(sec) = plain_secret {
        if let Some(obj) = resp_json.as_object_mut() {
            obj.insert("client_secret".into(), Value::String(sec));
            obj.insert("client_secret_expires_at".into(), json!(0));
        }
    }

    (
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(resp_json),
    )
        .into_response()
}

// ============================================================================
// Authorization UI, Login & Consent (GitHub MCP UX)
// ============================================================================

#[derive(Debug, Deserialize, Default)]
pub struct AuthorizeQuery {
    #[serde(default)]
    pub response_type: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub redirect_uri: String,
    #[serde(default)]
    pub code_challenge: String,
    #[serde(default)]
    pub code_challenge_method: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
}

fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw_cookies = headers.get_all(header::COOKIE);
    for hv in raw_cookies {
        let Ok(s) = hv.to_str() else { continue };
        for part in s.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == name {
                    let val = v.trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

fn build_set_cookie(name: &str, value: &str, max_age_secs: i64, is_https: bool) -> String {
    let secure_attr = if is_https { "; Secure" } else { "" };
    format!(
        "{name}={value}; HttpOnly; SameSite=Lax; Path=/oauth; Max-Age={max_age_secs}{secure_attr}"
    )
}

fn is_https_request(headers: &HeaderMap, state: &AppState) -> bool {
    resolve_public_base_url(headers, state).starts_with("https://")
}

fn redirect_with_oauth_error(
    redirect_uri: &str,
    error: &str,
    description: &str,
    state_param: Option<&str>,
    issuer: &str,
) -> Response {
    let Ok(mut url) = Url::parse(redirect_uri) else {
        return oauth_json_error(StatusCode::BAD_REQUEST, error, description);
    };
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("error", error);
        qp.append_pair("error_description", description);
        if let Some(st) = state_param.filter(|s| !s.is_empty()) {
            qp.append_pair("state", st);
        }
        if !issuer.is_empty() {
            qp.append_pair("iss", issuer);
        }
    }
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, url.as_str().to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
    )
        .into_response()
}

fn redirect_with_code(
    redirect_uri: &str,
    code: &str,
    state_param: Option<&str>,
    issuer: &str,
) -> Response {
    let Ok(mut url) = Url::parse(redirect_uri) else {
        return oauth_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "Bad redirect_uri",
        );
    };
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("code", code);
        if let Some(st) = state_param.filter(|s| !s.is_empty()) {
            qp.append_pair("state", st);
        }
        if !issuer.is_empty() {
            qp.append_pair("iss", issuer);
        }
    }
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, url.as_str().to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
    )
        .into_response()
}

pub async fn oauth_authorize_get(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.mcp_oauth_state.prune_expired(now_ms);
    let base_url = resolve_public_base_url(&headers, &state);
    let is_https = base_url.starts_with("https://");

    let client = match resolve_oauth_client(&state, &q.client_id).await {
        Ok(c) => c,
        Err(msg) => {
            return html_error_page(
                StatusCode::BAD_REQUEST,
                "无效的客户端 / Invalid OAuth Client",
                &msg,
            );
        }
    };

    let redirect_uri = q.redirect_uri.trim();
    if redirect_uri.is_empty() || !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return html_error_page(
            StatusCode::BAD_REQUEST,
            "回调地址未注册 / Unregistered Redirect URI",
            "The provided redirect_uri is not registered for this client_id.",
        );
    }

    if q.response_type.trim() != "code" {
        return redirect_with_oauth_error(
            redirect_uri,
            "unsupported_response_type",
            "Only response_type=code is supported",
            q.state.as_deref(),
            &base_url,
        );
    }

    if q.code_challenge.trim().is_empty() || q.code_challenge_method.trim() != "S256" {
        return redirect_with_oauth_error(
            redirect_uri,
            "invalid_request",
            "PKCE with code_challenge_method=S256 is mandatory",
            q.state.as_deref(),
            &base_url,
        );
    }

    let mut requested_scopes = match parse_scopes(q.scope.as_deref()) {
        Ok(s) => s,
        Err(reason) => {
            return redirect_with_oauth_error(
                redirect_uri,
                "invalid_scope",
                &reason,
                q.state.as_deref(),
                &base_url,
            );
        }
    };
    if requested_scopes.is_empty() {
        requested_scopes = MCP_DEFAULT_SCOPES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
    }

    let resource = match validate_target_resource(q.resource.as_deref(), &base_url) {
        Ok(r) => r,
        Err(reason) => {
            return redirect_with_oauth_error(
                redirect_uri,
                "invalid_target",
                &reason,
                q.state.as_deref(),
                &base_url,
            );
        }
    };

    // Reuse existing authenticated OAuth browser cookie if valid
    let existing_user_id = extract_cookie(&headers, OAUTH_USER_COOKIE_NAME).and_then(|raw| {
        let hash = sha256_hex(&raw);
        let cookies = state.mcp_oauth_state.user_cookies.read();
        cookies
            .get(&hash)
            .and_then(|(uid, exp)| if *exp > now_ms { Some(*uid) } else { None })
    });

    let tx_id = format!("otx_{}", random_hex(16));
    let cookie_secret = random_b64url(24);
    let cookie_secret_hash = sha256_hex(&cookie_secret);
    let csrf_token = random_b64url(24);

    let qr_pair_token = if existing_user_id.is_none() {
        let pt = format!("pair_{}", random_hex(16));
        let _ = state.db.create_qr_session(&pt, now_ms + 300_000);
        Some(pt)
    } else {
        None
    };

    let tx = PendingOAuthTx {
        tx_id: tx_id.clone(),
        cookie_secret_hash,
        csrf_token,
        client_id: client.client_id.clone(),
        client_name: client.client_name.clone(),
        redirect_uri: redirect_uri.to_string(),
        issuer: base_url.clone(),
        resource,
        code_challenge: q.code_challenge.trim().to_string(),
        code_challenge_method: "S256".to_string(),
        requested_scopes,
        state_param: q.state.clone(),
        authenticated_user_id: existing_user_id,
        qr_pair_token,
        expires_at_ms: now_ms + OAUTH_TX_TTL_MS,
    };

    state
        .mcp_oauth_state
        .pending_txs
        .write()
        .insert(tx_id, tx.clone());

    let set_cookie = build_set_cookie(
        OAUTH_TX_COOKIE_NAME,
        &cookie_secret,
        OAUTH_TX_TTL_MS / 1000,
        is_https,
    );
    let html = if let Some(uid) = existing_user_id {
        render_consent_html(&state, &tx, uid, None)
    } else {
        render_login_html(&tx, None)
    };

    let mut resp = (StatusCode::OK, Html(html)).into_response();
    if let Ok(hv) = HeaderValue::from_str(&set_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("x-frame-options", HeaderValue::from_static("DENY"));
    resp
}

fn parse_form_or_json_map(headers: &HeaderMap, bytes: &Bytes) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"))
        || bytes.starts_with(b"{");

    if is_json {
        if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(bytes) {
            for (k, v) in obj {
                match v {
                    Value::String(s) => map.entry(k).or_default().push(s),
                    Value::Bool(b) => map.entry(k).or_default().push(b.to_string()),
                    Value::Number(n) => map.entry(k).or_default().push(n.to_string()),
                    Value::Array(arr) => {
                        let entry = map.entry(k).or_default();
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                entry.push(s.to_string());
                            }
                        }
                    }
                    Value::Null => {}
                    other => map.entry(k).or_default().push(other.to_string()),
                }
            }
        }
    } else {
        for (k, v) in url::form_urlencoded::parse(bytes) {
            map.entry(k.into_owned()).or_default().push(v.into_owned());
        }
    }
    map
}

fn first_param<'a>(map: &'a HashMap<String, Vec<String>>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(|v| v.first())
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn verify_tx_cookie_and_csrf(
    headers: &HeaderMap,
    tx: &PendingOAuthTx,
    csrf_token: &str,
    now_ms: i64,
) -> std::result::Result<(), &'static str> {
    if now_ms > tx.expires_at_ms {
        return Err("Authorization session expired");
    }
    let Some(cookie_val) = extract_cookie(headers, OAUTH_TX_COOKIE_NAME) else {
        return Err("Missing OAuth session cookie");
    };
    let cookie_hash = sha256_hex(&cookie_val);
    if !ct_str_eq(&cookie_hash, &tx.cookie_secret_hash) {
        return Err("Invalid OAuth session cookie");
    }
    if !ct_str_eq(csrf_token.trim(), &tx.csrf_token) {
        return Err("Invalid CSRF token");
    }
    Ok(())
}

const OAUTH_UI_JS_ASSET: &str = include_str!("../../assets/oauth_ui.js");

pub async fn oauth_ui_js_asset() -> Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "public, max-age=3600"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        OAUTH_UI_JS_ASSET,
    )
        .into_response()
}

fn authenticate_user_for_oauth(
    state: &AppState,
    username: &str,
    password: &str,
    auth_verifier_b64: Option<&str>,
    cloud_password: Option<&str>,
) -> std::result::Result<u64, String> {
    let uname = username.trim();
    let verifier_opt = auth_verifier_b64.map(str::trim).filter(|s| !s.is_empty());
    if uname.is_empty() || (password.is_empty() && verifier_opt.is_none()) {
        return Err("用户名和密码不能为空 / Username and password are required".to_string());
    }
    if password.len() > crate::auth::MAX_PASSWORD_BYTES
        || verifier_opt.is_some_and(|v| v.len() > crate::auth::MAX_PASSWORD_BYTES)
    {
        return Err("用户名或密码错误 / Invalid username or password".to_string());
    }

    if let Ok(Some(db_user)) = state.db.get_user_split_key_auth_by_identifier(uname) {
        let verified = if db_user.auth_version == 2 {
            match db_user.password_hash.as_deref() {
                Some(hash) => {
                    if let Some(verifier) = verifier_opt {
                        verify_password(verifier, hash)
                    } else if !password.is_empty() && verify_password(password, hash) {
                        true
                    } else if !password.is_empty() {
                        db_user
                            .auth_salt_b64
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .and_then(|salt_b64| {
                                let kdf = bot_browser::e2ee_sync::Argon2KdfParams {
                                    m_cost_kib: db_user.kdf_params.m_cost_kib,
                                    t_cost: db_user.kdf_params.t_cost,
                                    p_cost: db_user.kdf_params.p_cost,
                                };
                                bot_browser::e2ee_sync::derive_split_key(password, salt_b64, &kdf)
                                    .ok()
                            })
                            .is_some_and(|bundle| {
                                verify_password(bundle.auth_verifier_b64.as_str(), hash)
                            })
                    } else {
                        false
                    }
                }
                None => false,
            }
        } else {
            db_user
                .password_hash
                .as_deref()
                .is_some_and(|h| !password.is_empty() && verify_password(password, h))
        };
        if verified {
            if let Ok(tfa) = state.db.get_two_factor_status(db_user.user_id) {
                if tfa.has_password {
                    let cpw = cloud_password.unwrap_or("");
                    let ok_2fa = state
                        .db
                        .get_two_factor_hash(db_user.user_id)
                        .ok()
                        .flatten()
                        .is_some_and(|h| verify_password(cpw, &h));
                    if !ok_2fa {
                        return Err("需要两步验证云密码 / 2FA cloud password required".to_string());
                    }
                }
            }
            return Ok(db_user.user_id.0);
        }
        return Err("用户名或密码错误 / Invalid username or password".to_string());
    }

    if password.is_empty() {
        return Err("用户名或密码错误 / Invalid username or password".to_string());
    }

    match state
        .session_manager
        .login(uname, password, "Fabushi OAuth Web")
    {
        Ok((u, sess, _tok)) => {
            state.session_manager.revoke_session(&sess.session_id);
            Ok(u.user_id.0)
        }
        Err(_) => Err("用户名或密码错误 / Invalid username or password".to_string()),
    }
}

pub async fn oauth_authorize_login(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let params = parse_form_or_json_map(&headers, &body);
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("application/json"))
        || headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("application/json"));

    let tx_id = first_param(&params, "tx_id").unwrap_or("");
    let csrf = first_param(&params, "csrf_token").unwrap_or("");

    let tx_snap = { state.mcp_oauth_state.pending_txs.read().get(tx_id).cloned() };
    let Some(mut tx) = tx_snap else {
        return if wants_json {
            oauth_json_error(StatusCode::BAD_REQUEST, "invalid_request", "Unknown tx_id")
        } else {
            html_error_page(
                StatusCode::BAD_REQUEST,
                "会话无效 / Invalid Session",
                "Unknown or expired authorization transaction.",
            )
        };
    };

    if let Err(reason) = verify_tx_cookie_and_csrf(&headers, &tx, csrf, now_ms) {
        return if wants_json {
            oauth_json_error(StatusCode::FORBIDDEN, "access_denied", reason)
        } else {
            html_error_page(
                StatusCode::FORBIDDEN,
                "安全校验失败 / Security Check Failed",
                reason,
            )
        };
    }

    let user_id_res = if let Some(pair_tok) = first_param(&params, "pair_token") {
        match state.db.get_qr_session_row(pair_tok) {
            Ok(Some((status, uid_opt, _, exp_ms))) if status == "confirmed" && exp_ms > now_ms => {
                uid_opt
                    .map(|u| u.0)
                    .ok_or_else(|| "QR pairing confirmed without user".to_string())
            }
            Ok(Some((status, _, _, exp_ms)))
                if status == "expired" || (status != "verified" && exp_ms <= now_ms) =>
            {
                Err("二维码已过期，请刷新页面 / QR code expired".to_string())
            }
            Ok(Some(_)) => {
                Err("请先在 Fabushi 客户端扫描并确认登录 / Waiting for QR confirmation".to_string())
            }
            _ => Err("无效的配对二维码 / Invalid QR pairing token".to_string()),
        }
    } else {
        let username = first_param(&params, "username").unwrap_or("").to_string();
        let password = params
            .get("password")
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default();
        let auth_verifier_b64 = first_param(&params, "auth_verifier_b64").map(str::to_string);
        let cloud_pw = first_param(&params, "cloud_password").map(str::to_string);
        let state_clone = Arc::clone(&state);
        tokio::task::spawn_blocking(move || {
            authenticate_user_for_oauth(
                &state_clone,
                &username,
                &password,
                auth_verifier_b64.as_deref(),
                cloud_pw.as_deref(),
            )
        })
        .await
        .unwrap_or_else(|_| Err("内部认证错误 / Internal authentication error".to_string()))
    };

    let user_id = match user_id_res {
        Ok(uid) => uid,
        Err(err_msg) => {
            if wants_json {
                return oauth_json_error(StatusCode::UNAUTHORIZED, "access_denied", &err_msg);
            }
            return (
                StatusCode::UNAUTHORIZED,
                [(header::CACHE_CONTROL, "no-store")],
                Html(render_login_html(&tx, Some(&err_msg))),
            )
                .into_response();
        }
    };

    tx.authenticated_user_id = Some(user_id);
    // Rotate CSRF token for the consent step
    tx.csrf_token = random_b64url(24);
    state
        .mcp_oauth_state
        .pending_txs
        .write()
        .insert(tx.tx_id.clone(), tx.clone());

    let user_cookie = random_b64url(24);
    state.mcp_oauth_state.user_cookies.write().insert(
        sha256_hex(&user_cookie),
        (user_id, now_ms + OAUTH_USER_COOKIE_TTL_MS),
    );
    let is_https = is_https_request(&headers, &state);
    let set_user_cookie = build_set_cookie(
        OAUTH_USER_COOKIE_NAME,
        &user_cookie,
        OAUTH_USER_COOKIE_TTL_MS / 1000,
        is_https,
    );

    if wants_json {
        let nodes = state
            .db
            .list_computer_nodes(user_id, None, now_ms)
            .unwrap_or_default();
        let connectors: Vec<Value> = state
            .db
            .list_marketplace_user_connections(UserId(user_id))
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                let tool_count = crate::routes::marketplace::effective_tools_for_connection(&c).len();
                let remote_executable =
                    crate::routes::marketplace::is_remote_executable_connector_for_server(
                        &c,
                        state.config.ssrf_allow_private_nets,
                    );
                json!({
                    "app_id": c.app_id,
                    "base_app_id": crate::routes::marketplace::base_app_id_for(&c.app_id),
                    "account_alias": crate::routes::marketplace::account_alias_for(&c),
                    "is_default": crate::routes::marketplace::is_default_account_connection(&c),
                    "name": c.name,
                    "kind": c.kind,
                    "status": c.status,
                    "account_label": c.account_label,
                    "transport": c.transport,
                    "remote_executable": remote_executable,
                    "tool_count": tool_count,
                })
            })
            .collect();
        let mut resp = Json(json!({
            "ok": true,
            "user_id": user_id,
            "tx_id": tx.tx_id,
            "csrf_token": tx.csrf_token,
            "client_name": tx.client_name,
            "requested_scopes": tx.requested_scopes,
            "devices": nodes,
            "connectors": connectors,
        }))
        .into_response();
        if let Ok(hv) = HeaderValue::from_str(&set_user_cookie) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
        return resp;
    }

    let mut resp = (
        StatusCode::OK,
        Html(render_consent_html(&state, &tx, user_id, None)),
    )
        .into_response();
    if let Ok(hv) = HeaderValue::from_str(&set_user_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("x-frame-options", HeaderValue::from_static("DENY"));
    resp
}

#[derive(Debug, Deserialize)]
pub struct QrPollQuery {
    pub tx_id: String,
    pub pair_token: String,
}

pub async fn oauth_authorize_qr_poll(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Query(q): Query<QrPollQuery>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let tx_opt = state
        .mcp_oauth_state
        .pending_txs
        .read()
        .get(q.tx_id.trim())
        .cloned();
    let Some(mut tx) = tx_opt else {
        return oauth_json_error(StatusCode::NOT_FOUND, "invalid_request", "Unknown tx_id");
    };
    if now_ms > tx.expires_at_ms {
        return oauth_json_error(
            StatusCode::BAD_REQUEST,
            "expired",
            "Authorization session expired",
        );
    }
    let Some(cookie_val) = extract_cookie(&headers, OAUTH_TX_COOKIE_NAME) else {
        return oauth_json_error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Missing OAuth session cookie",
        );
    };
    if !ct_str_eq(&sha256_hex(&cookie_val), &tx.cookie_secret_hash) {
        return oauth_json_error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Invalid OAuth session cookie",
        );
    }
    if tx.qr_pair_token.as_deref() != Some(q.pair_token.trim()) {
        return oauth_json_error(StatusCode::FORBIDDEN, "forbidden", "pair_token mismatch");
    }

    match state.db.get_qr_session_row(q.pair_token.trim()) {
        Ok(Some((status, uid_opt, _, exp_ms))) if status == "confirmed" && exp_ms > now_ms => {
            let Some(uid) = uid_opt else {
                return Json(json!({ "status": "pending" })).into_response();
            };
            tx.authenticated_user_id = Some(uid.0);
            state
                .mcp_oauth_state
                .pending_txs
                .write()
                .insert(tx.tx_id.clone(), tx);

            let user_cookie = random_b64url(24);
            state.mcp_oauth_state.user_cookies.write().insert(
                sha256_hex(&user_cookie),
                (uid.0, now_ms + OAUTH_USER_COOKIE_TTL_MS),
            );
            let set_user_cookie = build_set_cookie(
                OAUTH_USER_COOKIE_NAME,
                &user_cookie,
                OAUTH_USER_COOKIE_TTL_MS / 1000,
                is_https_request(&headers, &state),
            );
            let mut resp =
                Json(json!({ "status": "confirmed", "user_id": uid.0, })).into_response();
            if let Ok(hv) = HeaderValue::from_str(&set_user_cookie) {
                resp.headers_mut().append(header::SET_COOKIE, hv);
            }
            resp
        }
        Ok(Some((status, _, _, exp_ms))) => {
            let eff = if status != "verified" && exp_ms <= now_ms {
                "expired"
            } else {
                status.as_str()
            };
            Json(json!({ "status": eff })).into_response()
        }
        Ok(None) => oauth_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "QR pair session not found",
        ),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

pub async fn oauth_authorize_approve(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let params = parse_form_or_json_map(&headers, &body);
    let tx_id = first_param(&params, "tx_id").unwrap_or("");
    let csrf = first_param(&params, "csrf_token").unwrap_or("");

    let tx_opt = state.mcp_oauth_state.pending_txs.read().get(tx_id).cloned();
    let Some(tx) = tx_opt else {
        return html_error_page(
            StatusCode::BAD_REQUEST,
            "授权请求已失效 / Authorization Request Expired",
            "Unknown or already completed OAuth transaction.",
        );
    };

    if let Err(reason) = verify_tx_cookie_and_csrf(&headers, &tx, csrf, now_ms) {
        return html_error_page(
            StatusCode::FORBIDDEN,
            "安全校验失败 / Security Check Failed",
            reason,
        );
    }

    let Some(user_id) = tx.authenticated_user_id else {
        return (
            StatusCode::UNAUTHORIZED,
            Html(render_login_html(
                &tx,
                Some("请先登录 / Please sign in first"),
            )),
        )
            .into_response();
    };

    // Consume pending transaction so approval is single-use
    state.mcp_oauth_state.pending_txs.write().remove(&tx.tx_id);

    let decision = first_param(&params, "decision").unwrap_or("approve");
    if decision.eq_ignore_ascii_case("deny") || decision.eq_ignore_ascii_case("cancel") {
        return redirect_with_oauth_error(
            &tx.redirect_uri,
            "access_denied",
            "User denied the authorization request",
            tx.state_param.as_deref(),
            &tx.issuer,
        );
    }

    // Collect granted scopes
    let mut granted_scopes = Vec::new();
    let mut seen_scopes = BTreeSet::new();
    if let Some(raw_scopes) = params.get("scopes").or_else(|| params.get("scope")) {
        for raw in raw_scopes {
            for part in raw.split(|c: char| c.is_whitespace() || c == ',') {
                let s = part.trim();
                if !s.is_empty() && is_supported_scope(s) && seen_scopes.insert(s.to_string()) {
                    granted_scopes.push(s.to_string());
                }
            }
        }
    }
    if granted_scopes.is_empty() {
        granted_scopes = tx
            .requested_scopes
            .iter()
            .filter(|s| !crate::routes::mcp_vault_policy::is_vault_oauth_scope(s))
            .cloned()
            .collect();
        if granted_scopes.is_empty() {
            granted_scopes = vec!["devices:read".to_string()];
        }
    }

    // Collect allowed_node_ids (all vs selected)
    let device_scope = first_param(&params, "device_scope").unwrap_or("");
    let submitted_nodes: Vec<String> = params
        .get("allowed_node_ids")
        .map(|vals| {
            vals.iter()
                .flat_map(|v| v.split(','))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let allowed_node_ids = if device_scope.eq_ignore_ascii_case("all")
        || submitted_nodes.iter().any(|n| n == "*")
    {
        vec!["*".to_string()]
    } else {
        let mut owned = Vec::new();
        let mut seen = BTreeSet::new();
        for nid in submitted_nodes {
            let exists = state
                .db
                .get_computer_node(user_id, &nid, None, now_ms)
                .ok()
                .flatten()
                .is_some();
            if exists && seen.insert(nid.clone()) {
                owned.push(nid);
            }
        }
        owned
    };

    // Collect allowed_connector_ids (all vs selected)
    let connector_scope = first_param(&params, "connector_scope").unwrap_or("");
    let submitted_connectors: Vec<String> = params
        .get("allowed_connector_ids")
        .map(|vals| {
            vals.iter()
                .flat_map(|v| v.split(','))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let allowed_connector_ids = if connector_scope.eq_ignore_ascii_case("all")
        || submitted_connectors.iter().any(|c| c == "*")
        || (connector_scope.is_empty() && submitted_connectors.is_empty())
    {
        vec!["*".to_string()]
    } else {
        let owned_app_ids: BTreeSet<String> = state
            .db
            .list_marketplace_user_connections(UserId(user_id))
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.app_id)
            .collect();
        let mut owned = Vec::new();
        let mut seen = BTreeSet::new();
        for cid in submitted_connectors {
            if owned_app_ids.contains(&cid) && seen.insert(cid.clone()) {
                owned.push(cid);
            }
        }
        if owned.is_empty() {
            owned.push("__none__".to_string());
        }
        owned
    };

    let raw_code = format!("fbmcp_code_{}", random_b64url(24));
    let code_rec = McpOAuthCodeRecord {
        code_hash: sha256_hex(&raw_code),
        client_id: tx.client_id.clone(),
        user_id,
        redirect_uri: tx.redirect_uri.clone(),
        resource: tx.resource.clone(),
        code_challenge: tx.code_challenge.clone(),
        code_challenge_method: tx.code_challenge_method.clone(),
        scopes: granted_scopes,
        allowed_node_ids,
        allowed_connector_ids,
        issued_family_id: None,
        expires_at_ms: now_ms + MCP_AUTH_CODE_TTL_MS,
        consumed_at_ms: None,
    };

    if let Err(e) = state.db.create_mcp_oauth_code(&code_rec) {
        return redirect_with_oauth_error(
            &tx.redirect_uri,
            "server_error",
            &format!("Failed to persist authorization code: {e}"),
            tx.state_param.as_deref(),
            &tx.issuer,
        );
    }

    redirect_with_code(
        &tx.redirect_uri,
        &raw_code,
        tx.state_param.as_deref(),
        &tx.issuer,
    )
}

// ============================================================================
// Token Exchange, Refresh Rotation & Revocation (RFC 6749, 7009, 7636, 8707)
// ============================================================================

fn decode_basic_component(raw: &str) -> String {
    url::form_urlencoded::parse(format!("v={raw}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| raw.to_string())
}

fn extract_basic_auth_client(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let b64 = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))?
        .trim();
    if b64.is_empty() {
        return None;
    }
    let bytes = BASE64_STANDARD.decode(b64).ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let (id, secret) = decoded.split_once(':')?;
    Some((decode_basic_component(id), decode_basic_component(secret)))
}

pub async fn oauth_token(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let base_url = resolve_public_base_url(&headers, &state);
    let params = parse_form_or_json_map(&headers, &body);
    let basic_creds = extract_basic_auth_client(&headers);

    let grant_type = first_param(&params, "grant_type").unwrap_or("");
    let client_id = first_param(&params, "client_id")
        .or_else(|| basic_creds.as_ref().map(|(id, _)| id.as_str()))
        .unwrap_or("");
    let client_secret = first_param(&params, "client_secret")
        .or_else(|| basic_creds.as_ref().map(|(_, sec)| sec.as_str()));

    match grant_type {
        "authorization_code" => {
            if client_id.is_empty() {
                return oauth_json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "client_id is required",
                );
            }
            let client = match resolve_oauth_client(&state, client_id).await {
                Ok(c) => c,
                Err(msg) => {
                    return oauth_json_error(StatusCode::UNAUTHORIZED, "invalid_client", &msg);
                }
            };
            if matches!(
                client.token_endpoint_auth_method.as_str(),
                "client_secret_post" | "client_secret_basic"
            ) {
                let expected = client.client_secret_hash.as_deref().unwrap_or("");
                let provided_hash = client_secret.map(sha256_hex).unwrap_or_default();
                if expected.is_empty() || !ct_str_eq(&provided_hash, expected) {
                    return oauth_json_error(
                        StatusCode::UNAUTHORIZED,
                        "invalid_client",
                        "Invalid client_secret",
                    );
                }
            }

            let code = match first_param(&params, "code") {
                Some(c) => c,
                None => {
                    return oauth_json_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "code is required",
                    );
                }
            };
            let redirect_uri = match first_param(&params, "redirect_uri") {
                Some(u) => u,
                None => {
                    return oauth_json_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "redirect_uri is required",
                    );
                }
            };
            let code_verifier = match first_param(&params, "code_verifier") {
                Some(v) => v,
                None => {
                    return oauth_json_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "code_verifier (PKCE S256) is mandatory",
                    );
                }
            };

            let req_resource = match first_param(&params, "resource") {
                Some(r) => match validate_target_resource(Some(r), &base_url) {
                    Ok(norm) => Some(norm),
                    Err(msg) => {
                        return oauth_json_error(StatusCode::BAD_REQUEST, "invalid_target", &msg);
                    }
                },
                None => None,
            };

            match state.db.exchange_mcp_oauth_code(
                code,
                &client.client_id,
                redirect_uri,
                code_verifier,
                req_resource.as_deref(),
                now_ms,
            ) {
                Ok(McpCodeExchangeOutcome::Issued(pair)) => oauth_token_success_response(&pair),
                Ok(McpCodeExchangeOutcome::InvalidGrant(msg)) => {
                    oauth_json_error(StatusCode::BAD_REQUEST, "invalid_grant", &msg)
                }
                Ok(McpCodeExchangeOutcome::InvalidClient(msg)) => {
                    oauth_json_error(StatusCode::UNAUTHORIZED, "invalid_client", &msg)
                }
                Ok(McpCodeExchangeOutcome::InvalidTarget(msg)) => {
                    oauth_json_error(StatusCode::BAD_REQUEST, "invalid_target", &msg)
                }
                Err(e) => oauth_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &e.to_string(),
                ),
            }
        }
        "refresh_token" => {
            let refresh_token = match first_param(&params, "refresh_token") {
                Some(rt) => rt,
                None => {
                    return oauth_json_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_request",
                        "refresh_token is required",
                    );
                }
            };
            if !client_id.is_empty() {
                if let Ok(client) = resolve_oauth_client(&state, client_id).await {
                    if matches!(
                        client.token_endpoint_auth_method.as_str(),
                        "client_secret_post" | "client_secret_basic"
                    ) {
                        let expected = client.client_secret_hash.as_deref().unwrap_or("");
                        let provided_hash = client_secret.map(sha256_hex).unwrap_or_default();
                        if expected.is_empty() || !ct_str_eq(&provided_hash, expected) {
                            return oauth_json_error(
                                StatusCode::UNAUTHORIZED,
                                "invalid_client",
                                "Invalid client_secret",
                            );
                        }
                    }
                }
            }

            let req_scopes = match first_param(&params, "scope") {
                Some(s) => match parse_scopes(Some(s)) {
                    Ok(list) => Some(list),
                    Err(msg) => {
                        return oauth_json_error(StatusCode::BAD_REQUEST, "invalid_scope", &msg);
                    }
                },
                None => None,
            };
            let req_resource = match first_param(&params, "resource") {
                Some(r) => match validate_target_resource(Some(r), &base_url) {
                    Ok(norm) => Some(norm),
                    Err(msg) => {
                        return oauth_json_error(StatusCode::BAD_REQUEST, "invalid_target", &msg);
                    }
                },
                None => None,
            };

            match state.db.rotate_mcp_refresh_token(
                refresh_token,
                if client_id.is_empty() {
                    None
                } else {
                    Some(client_id)
                },
                req_scopes.as_deref(),
                req_resource.as_deref(),
                now_ms,
            ) {
                Ok(McpRefreshOutcome::Rotated(pair)) => oauth_token_success_response(&pair),
                Ok(McpRefreshOutcome::InvalidGrant(msg)) => {
                    oauth_json_error(StatusCode::BAD_REQUEST, "invalid_grant", &msg)
                }
                Ok(McpRefreshOutcome::InvalidClient(msg)) => {
                    oauth_json_error(StatusCode::UNAUTHORIZED, "invalid_client", &msg)
                }
                Ok(McpRefreshOutcome::InvalidScope(msg)) => {
                    oauth_json_error(StatusCode::BAD_REQUEST, "invalid_scope", &msg)
                }
                Ok(McpRefreshOutcome::InvalidTarget(msg)) => {
                    oauth_json_error(StatusCode::BAD_REQUEST, "invalid_target", &msg)
                }
                Err(e) => oauth_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &e.to_string(),
                ),
            }
        }
        _ => oauth_json_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "Only authorization_code and refresh_token grant types are supported",
        ),
    }
}

fn oauth_token_success_response(pair: &crate::db::mcp_oauth_store::McpIssuedTokenPair) -> Response {
    let scope_str = pair.scopes.join(" ");
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(json!({
            "access_token": pair.access_token,
            "token_type": "Bearer",
            "expires_in": pair.expires_in_secs,
            "refresh_token": pair.refresh_token,
            "scope": scope_str,
        })),
    )
        .into_response()
}

pub async fn oauth_revoke(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let params = parse_form_or_json_map(&headers, &body);
    let now_ms = Utc::now().timestamp_millis();
    if let Some(tok) = first_param(&params, "token") {
        let _ = state.db.revoke_mcp_token(tok, now_ms);
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "revoked": true })),
    )
        .into_response()
}

// ============================================================================
// Authenticated MCP Grant & Audit Management API
// ============================================================================

pub async fn mcp_grants_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match state.db.list_mcp_oauth_grants(auth.user_id.0, now_ms) {
        Ok(list) => {
            let grants: Vec<McpOAuthGrantSummaryDto> = list
                .into_iter()
                .map(|g| McpOAuthGrantSummaryDto {
                    family_id: g.family_id,
                    client_id: g.client_id,
                    client_name: g.client_name,
                    scopes: g.scopes,
                    allowed_node_ids: g.allowed_node_ids,
                    allowed_connector_ids: g.allowed_connector_ids,
                    created_at_ms: g.created_at_ms,
                    last_used_ms: g.last_used_ms,
                    expires_at_ms: g.expires_at_ms,
                })
                .collect();
            (StatusCode::OK, Json(McpOAuthGrantsResponse { grants })).into_response()
        }
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

pub async fn mcp_grant_revoke(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(family_id): Path<String>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    match state
        .db
        .revoke_mcp_grant_family(auth.user_id.0, &family_id, now_ms)
    {
        Ok(true) => {
            state.remote_sessions.disconnect_by_family_id(
                &state,
                auth.user_id.0,
                &family_id,
                "oauth_grant_revoked",
            );
            (
                StatusCode::OK,
                Json(json!({ "revoked": true, "family_id": family_id })),
            )
                .into_response()
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "OAuth grant not found"),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

pub async fn mcp_audit_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    match state.db.list_mcp_tool_audit(auth.user_id.0, limit) {
        Ok(entries) => (
            StatusCode::OK,
            Json(json!({ "entries": entries, "total": entries.len() })),
        )
            .into_response(),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
            &e.to_string(),
        ),
    }
}

// ============================================================================
// Bilingual (ZH/EN) HTML Templates
// ============================================================================

fn oauth_json_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(json!({
            "error": error,
            "error_description": description,
        })),
    )
        .into_response()
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn scope_label(scope: &str) -> (&'static str, &'static str) {
    match scope {
        "vault:read_meta" => (
            "读取保险库条目摘要元数据（不含明文密码/CVV · 默认关闭）",
            "Read Vault item metadata only (no secrets/CVV; default off)",
        ),
        "vault:inject" => (
            "受控盲注保险库凭据至白名单站点（单批单次审批 · 默认关闭）",
            "Brokered blind-fill of Vault credentials to allowlisted origins (default off)",
        ),
        "vault:manage" => (
            "管理保险库托管账号与加密资产（高敏 · 默认关闭）",
            "Manage Vault managed accounts and encrypted assets (Sensitivity: Vault; default off)",
        ),
        "devices:read" => ("查看设备列表与状态", "View device inventory and status"),
        "devices:connect" => (
            "连接控制设备与发起接管请求",
            "Connect devices and request human takeover",
        ),
        "screen:view" => (
            "查看屏幕截图与无障碍元素树",
            "Capture screen and read accessibility tree",
        ),
        "input:control" => (
            "模拟鼠标、键盘与语义界面操作",
            "Control mouse, keyboard, and semantic UI",
        ),
        "terminal:exec" => (
            "打开与执行远程终端命令",
            "Open and execute remote terminal sessions",
        ),
        "files:read" => (
            "读取远程目录、文件与剪贴板",
            "Read remote directories, files, and clipboard",
        ),
        "files:write" => (
            "写入远程文件与设置剪贴板",
            "Write remote files and update clipboard",
        ),
        "assist:manage" => (
            "管理远程协助识别码与开关",
            "Manage Remote Assist ID, code, and toggle",
        ),
        "power:control" => (
            "锁屏、睡眠、重启、关机与远程唤醒",
            "Lock, sleep, reboot, shutdown, and Wake-on-LAN",
        ),
        "messaging:read" => (
            "读取聊天记录与搜索消息",
            "Read chat history and search messages",
        ),
        "messaging:write" => ("发送聊天消息", "Send messages to authorized chats"),
        "chats:read" => ("查看会话与联系人列表", "List chat dialogs"),
        "miniapp:control" => ("查看与管理 Bot 及小程序", "Inspect bots and mini apps"),
        "tasks:manage" => ("查看与创建后台任务", "List and create background tasks"),
        "connectors:read" => (
            "查看账号已连接的 MCP 连接器与可用工具",
            "View connected account MCP connectors and exposed tools",
        ),
        "connectors:use" => (
            "统一调用账号已连接的 MCP 连接器工具（如 GitHub、Slack 等）",
            "Invoke tools from connected account MCP connectors (e.g. GitHub, Slack)",
        ),
        _ => ("访问受保护资源", "Access protected resource"),
    }
}

const FABUSHI_ROBOT_SVG: &str = r##"<svg width="38" height="38" viewBox="0 0 24 24" fill="none" stroke="#FFFFFF" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v3"/><circle cx="12" cy="2.5" r="1" fill="#FFFFFF" stroke="none"/><rect x="4" y="6.5" width="16" height="12.5" rx="4"/><circle cx="9.2" cy="12.5" r="1.4" fill="#FFFFFF" stroke="none"/><circle cx="14.8" cy="12.5" r="1.4" fill="#FFFFFF" stroke="none"/><path d="M9.5 16h5"/><path d="M2.2 11.5v2.5"/><path d="M21.8 11.5v2.5"/></svg>"##;

const BASE_CSS: &str = r#"
<style>
  :root {
    color-scheme: dark light;
    --bg: #121212;
    --card: #1a1a1d;
    --card-border: rgba(255, 255, 255, 0.10);
    --card-shadow: 0 20px 56px rgba(0, 0, 0, 0.45);
    --surface: #222226;
    --surface-hover: #2c2c30;
    --pill-active: #2e2e34;
    --pill-shadow: 0 2px 6px rgba(0, 0, 0, 0.30);
    --input-bg: #161619;
    --input-border: rgba(255, 255, 255, 0.12);
    --fg: #f5f5f5;
    --muted: #a3a3a8;
    --accent: #1e6bff;
    --accent-hover: #1884fc;
    --alipay: #1677ff;
    --alipay-hover: #1065e8;
    --danger: #ff6463;
    --danger-bg: rgba(255, 100, 99, 0.12);
    --danger-border: rgba(255, 100, 99, 0.36);
    --ok: #00ba69;
    --mono: #6ca6ff;
  }
  @media (prefers-color-scheme: light) {
    :root:not([data-theme="dark"]) {
      --bg: #f3f4f6;
      --card: #ffffff;
      --card-border: rgba(28, 28, 30, 0.08);
      --card-shadow: 0 18px 48px rgba(15, 23, 42, 0.10);
      --surface: #f2f3f5;
      --surface-hover: #e7e9ee;
      --pill-active: #ffffff;
      --pill-shadow: 0 2px 6px rgba(15, 23, 42, 0.08);
      --input-bg: #f7f8fa;
      --input-border: rgba(28, 28, 30, 0.12);
      --fg: #1c1c1e;
      --muted: #6e6e73;
      --accent: #1e6bff;
      --accent-hover: #155ce0;
      --danger: #e53935;
      --danger-bg: rgba(229, 57, 53, 0.09);
      --danger-border: rgba(229, 57, 53, 0.32);
      --mono: #1e6bff;
    }
  }
  :root[data-theme="light"] {
    --bg: #f3f4f6;
    --card: #ffffff;
    --card-border: rgba(28, 28, 30, 0.08);
    --card-shadow: 0 18px 48px rgba(15, 23, 42, 0.10);
    --surface: #f2f3f5;
    --surface-hover: #e7e9ee;
    --pill-active: #ffffff;
    --pill-shadow: 0 2px 6px rgba(15, 23, 42, 0.08);
    --input-bg: #f7f8fa;
    --input-border: rgba(28, 28, 30, 0.12);
    --fg: #1c1c1e;
    --muted: #6e6e73;
    --accent: #1e6bff;
    --accent-hover: #155ce0;
    --danger: #e53935;
    --danger-bg: rgba(229, 57, 53, 0.09);
    --danger-border: rgba(229, 57, 53, 0.32);
    --mono: #1e6bff;
  }
  * { box-sizing: border-box; }
  html, body { height: 100%; margin: 0; }
  body {
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Segoe UI", Roboto, "Microsoft YaHei", sans-serif;
    background: var(--bg);
    color: var(--fg);
    display: flex;
    min-height: 100vh;
    align-items: center;
    justify-content: center;
    padding: 20px;
    -webkit-font-smoothing: antialiased;
  }
  .fb-card {
    width: 100%;
    max-width: 436px;
    background: var(--card);
    border: 1px solid var(--card-border);
    border-radius: 16px;
    padding: 26px 32px 30px;
    box-shadow: var(--card-shadow);
    display: flex;
    flex-direction: column;
    align-items: center;
  }
  .fb-top { width: 100%; display: flex; align-items: center; justify-content: space-between; margin-bottom: 18px; }
  .fb-brand { font-size: 12px; font-weight: 500; color: var(--muted); letter-spacing: 0.01em; }
  .fb-top-actions { display: flex; align-items: center; gap: 6px; }
  .fb-pill-btn {
    display: inline-flex; align-items: center; gap: 5px;
    padding: 5px 10px; border-radius: 999px; background: var(--surface);
    border: 1px solid var(--card-border); color: var(--fg);
    font-size: 11.5px; font-weight: 500; cursor: pointer; transition: background 0.15s ease;
  }
  .fb-pill-btn:hover { background: var(--surface-hover); }
  .fb-hero {
    width: 74px; height: 74px; border-radius: 20px; background: var(--accent);
    box-shadow: 0 8px 20px rgba(30, 107, 255, 0.30);
    display: flex; align-items: center; justify-content: center; margin: 2px auto 14px;
  }
  .fb-hero--sm { width: 52px; height: 52px; border-radius: 14px; margin: 0 auto 12px; }
  .fb-hero--sm svg { width: 28px; height: 28px; }
  .fb-title { margin: 0 0 8px; font-size: 19px; font-weight: 650; text-align: center; letter-spacing: -0.01em; }
  .fb-client-bar {
    width: 100%; display: flex; align-items: center; justify-content: center; gap: 6px;
    padding: 7px 12px; border-radius: 10px; background: var(--surface);
    border: 1px solid var(--card-border); font-size: 12.5px; color: var(--muted); margin-bottom: 14px;
  }
  .fb-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--ok); flex-shrink: 0; }
  .fb-client-name { color: var(--fg); font-weight: 600; }
  .fb-tabs {
    width: 100%; display: grid; grid-template-columns: repeat(3, 1fr); gap: 3px; padding: 3px;
    border-radius: 10px; background: var(--surface); border: 1px solid var(--card-border); margin-bottom: 14px;
  }
  .fb-tab {
    height: 32px; border: none; border-radius: 8px; background: transparent;
    color: var(--muted); font-size: 12.5px; font-weight: 500; cursor: pointer;
    transition: all 0.15s ease; white-space: nowrap;
  }
  .fb-tab:hover { color: var(--fg); }
  .fb-tab.is-active { background: var(--pill-active); color: var(--fg); font-weight: 600; box-shadow: var(--pill-shadow); }
  .fb-err {
    width: 100%; display: flex; align-items: flex-start; gap: 8px;
    padding: 9px 11px; border-radius: 10px; background: var(--danger-bg);
    border: 1px solid var(--danger-border); color: var(--danger);
    font-size: 12.5px; line-height: 1.45; margin-bottom: 12px;
  }
  .fb-err[hidden] { display: none; }
  .fb-panel { width: 100%; }
  .fb-panel[hidden] { display: none; }
  .fb-field { position: relative; margin-bottom: 10px; }
  .fb-input {
    width: 100%; height: 42px; padding: 0 38px 0 14px; border-radius: 10px;
    border: 1px solid var(--input-border); background: var(--input-bg); color: var(--fg);
    font-size: 13.5px; outline: none; transition: border-color 0.15s ease, box-shadow 0.15s ease;
  }
  .fb-input::placeholder { color: var(--muted); }
  .fb-input:focus { border-color: var(--accent); box-shadow: 0 0 0 3px rgba(30, 107, 255, 0.18); }
  .fb-input-icon {
    position: absolute; right: 11px; top: 50%; transform: translateY(-50%);
    color: var(--muted); display: inline-flex; align-items: center; justify-content: center;
    background: none; border: none; padding: 4px; cursor: default;
  }
  .fb-input-icon--btn { cursor: pointer; border-radius: 6px; }
  .fb-input-icon--btn:hover { color: var(--fg); background: var(--surface); }
  .fb-tfa-link {
    display: inline-flex; align-items: center; gap: 4px; background: none; border: none;
    padding: 2px 0; margin: 2px 0 8px; color: var(--muted); font-size: 12px; cursor: pointer;
  }
  .fb-tfa-link:hover { color: var(--fg); }
  .fb-btn {
    width: 100%; height: 42px; border: none; border-radius: 10px; background: var(--accent);
    color: #ffffff; font-size: 14px; font-weight: 600; cursor: pointer;
    display: inline-flex; align-items: center; justify-content: center; gap: 8px;
    text-decoration: none; transition: background 0.15s ease, opacity 0.15s ease; margin-top: 6px;
  }
  .fb-btn:hover { background: var(--accent-hover); }
  .fb-btn:disabled, .fb-btn.is-disabled { opacity: 0.58; cursor: not-allowed; pointer-events: none; }
  .fb-btn--alipay { background: var(--alipay); }
  .fb-btn--alipay:hover { background: var(--alipay-hover); }
  .fb-btn--sec {
    background: var(--surface); color: var(--fg); border: 1px solid var(--card-border);
    height: 38px; font-size: 13px; font-weight: 500;
  }
  .fb-btn--sec:hover { background: var(--surface-hover); }
  .fb-qr-wrap { display: flex; flex-direction: column; align-items: center; text-align: center; }
  .fb-qr-card {
    width: 204px; height: 204px; border-radius: 14px; background: #ffffff;
    border: 1px solid rgba(0, 0, 0, 0.08); box-shadow: 0 6px 18px rgba(0, 0, 0, 0.14);
    display: flex; align-items: center; justify-content: center; padding: 10px;
    margin: 4px auto 12px; overflow: hidden;
  }
  .fb-qr-card svg { width: 184px; height: 184px; display: block; }
  .qr-placeholder { width: 100%; height: 100%; display: flex; align-items: center; justify-content: center; }
  .alipay-badge-lg {
    width: 44px; height: 44px; border-radius: 12px; background: #1677ff; color: #fff;
    font-size: 22px; font-weight: 700; display: inline-flex; align-items: center; justify-content: center;
  }
  .fb-qr-hint { font-size: 12.5px; color: var(--muted); line-height: 1.5; margin: 0 0 12px; }
  .fb-foot { margin-top: 16px; font-size: 11px; color: var(--muted); text-align: center; word-break: break-all; opacity: 0.85; }
  .card { width:100%; max-width:500px; background:var(--card); border:1px solid var(--card-border); border-radius:16px; padding:26px 30px; box-shadow:var(--card-shadow); }
  .badge { display:inline-flex; align-items:center; gap:6px; background:rgba(30,107,255,.14); color:#6ca6ff; border:1px solid rgba(30,107,255,.32); padding:4px 10px; border-radius:999px; font-size:12px; font-weight:600; }
  h1 { font-size:19px; font-weight:650; margin:12px 0 6px; letter-spacing:-0.01em; }
  .sub { color:var(--muted); font-size:13px; margin:0 0 16px; line-height:1.55; }
  .err { background:var(--danger-bg); border:1px solid var(--danger-border); color:var(--danger); border-radius:10px; padding:10px 12px; font-size:13px; margin-bottom:14px; }
  .box { border:1px solid var(--card-border); border-radius:12px; padding:12px 14px; margin-top:12px; background:var(--surface); }
  .chk { display:flex; align-items:flex-start; gap:10px; padding:8px 0; border-bottom:1px solid var(--card-border); font-size:13px; cursor:pointer; }
  .chk:last-child { border-bottom:none; padding-bottom:2px; }
  .chk input { margin-top:2px; accent-color:var(--accent); }
  .mono { font-family:ui-monospace,SFMono-Regular,Menlo,monospace; font-size:11.5px; color:var(--mono); word-break:break-all; }
  .btn-row { display:flex; gap:10px; margin-top:18px; }
  .btn-sec { flex:1; height:42px; padding:0 16px; border:1px solid var(--card-border); border-radius:10px; background:var(--surface); color:var(--fg); font-size:14px; font-weight:600; cursor:pointer; }
  .btn-sec:hover { background:var(--surface-hover); }
  .btn-pri { flex:2; height:42px; padding:0 16px; border:none; border-radius:10px; background:var(--accent); color:#fff; font-size:14px; font-weight:600; cursor:pointer; }
  .btn-pri:hover { background:var(--accent-hover); }
</style>
"#;

fn render_login_html(tx: &PendingOAuthTx, error_msg: Option<&str>) -> String {
    let client_name = html_escape(&tx.client_name);
    let client_id = html_escape(&tx.client_id);
    let tx_id = html_escape(&tx.tx_id);
    let csrf = html_escape(&tx.csrf_token);
    let pair_esc = tx
        .qr_pair_token
        .as_deref()
        .map(html_escape)
        .unwrap_or_default();
    let has_pair = tx.qr_pair_token.is_some();
    let err_hidden = if error_msg.is_some() { "" } else { " hidden" };
    let err_text = error_msg.map(html_escape).unwrap_or_default();

    let tabs_html = if has_pair {
        r#"<div class="fb-tabs" role="tablist">
        <button type="button" class="fb-tab is-active" role="tab" aria-selected="true" data-fb-tab="password" data-i18n="tabPwd">密码登录</button>
        <button type="button" class="fb-tab" role="tab" aria-selected="false" data-fb-tab="alipay" data-i18n="tabAlipay">支付宝扫码</button>
        <button type="button" class="fb-tab" role="tab" aria-selected="false" data-fb-tab="qr" data-i18n="tabQr">客户端扫码</button>
      </div>"#
    } else {
        ""
    };

    let alipay_and_qr_panels = if has_pair {
        format!(
            r##"
      <div class="fb-panel" data-fb-panel="alipay" hidden>
        <div class="fb-qr-wrap">
          <div id="fb-alipay-qr" class="fb-qr-card"><div class="qr-placeholder"><span class="alipay-badge-lg">支</span></div></div>
          <p id="fb-alipay-status" class="fb-qr-hint" data-i18n="alipayWait">请使用手机支付宝 App 扫码登录</p>
          <a id="fb-alipay-open" class="fb-btn fb-btn--alipay is-disabled" href="#" target="_blank" rel="noopener noreferrer" data-i18n="alipayOpen">在浏览器打开支付宝授权</a>
          <button id="fb-alipay-refresh" type="button" class="fb-btn fb-btn--sec" data-i18n="alipayRefresh">刷新二维码</button>
        </div>
      </div>

      <div class="fb-panel" data-fb-panel="qr" hidden>
        <div class="fb-qr-wrap">
          <div id="fb-app-qr" class="fb-qr-card"><div class="qr-placeholder"><span class="alipay-badge-lg" style="background:#1E6BFF">F</span></div></div>
          <p id="fb-app-status" class="fb-qr-hint" data-i18n="qrHint">在已登录的 Fabushi 桌面/手机端扫描二维码或确认配对码</p>
          <form id="fb-qr-form" method="post" action="/oauth/authorize/login" style="width:100%;">
            <input type="hidden" name="tx_id" value="{tx_id}" />
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input type="hidden" name="pair_token" value="{pair_esc}" />
            <button type="submit" class="fb-btn" data-i18n="qrConfirmBtn">我已在 Fabushi 确认</button>
          </form>
          <button id="fb-app-copy" type="button" class="fb-btn fb-btn--sec" data-i18n="qrCopy">复制配对链接</button>
        </div>
      </div>"##
        )
    } else {
        String::new()
    };

    let foot_html = if tx.client_id.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="fb-foot">Client ID: {client_id}</div>"#)
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN" data-fabushi-oauth-ui="v2">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>Fabushi 登录 / Sign In</title>
  {BASE_CSS}
</head>
<body>
  <main id="fb-oauth-root" class="fb-card" data-tx-id="{tx_id}" data-csrf-token="{csrf}" data-pair-token="{pair_esc}">
    <div class="fb-top">
      <span class="fb-brand">Fabushi • Official MCP</span>
      <div class="fb-top-actions">
        <button id="fb-theme-btn" type="button" class="fb-pill-btn" aria-label="Toggle theme">
          <svg id="fb-icon-sun" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>
          <svg id="fb-icon-moon" style="display:none" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>
          <span id="fb-theme-label">日间</span>
        </button>
        <button id="fb-lang-btn" type="button" class="fb-pill-btn">EN</button>
      </div>
    </div>

    <div class="fb-hero">{FABUSHI_ROBOT_SVG}</div>
    <h1 class="fb-title" data-i18n="pwdTitle">登录 Fabushi 账号</h1>

    <div class="fb-client-bar" title="{client_id}">
      <span class="fb-dot"></span>
      <span data-i18n="badge">授权给</span>
      <span class="fb-client-name">{client_name}</span>
    </div>

    {tabs_html}

    <div id="fb-error-box" class="fb-err" role="alert"{err_hidden}>
      <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" style="flex-shrink:0;margin-top:2px" aria-hidden="true"><circle cx="12" cy="12" r="10"/><path d="m15 9-6 6M9 9l6 6"/></svg>
      <span id="fb-error-text">{err_text}</span>
    </div>

    <div class="fb-panel" data-fb-panel="password">
      <form id="fb-login-form" method="post" action="/oauth/authorize/login" novalidate>
        <input type="hidden" name="tx_id" value="{tx_id}" />
        <input type="hidden" name="csrf_token" value="{csrf}" />
        <input id="fb-password-hidden" type="hidden" name="password" value="" disabled />
        <input id="fb-verifier-hidden" type="hidden" name="auth_verifier_b64" value="" disabled />

        <div class="fb-field">
          <input id="fb-username" class="fb-input" type="text" name="username" required autocomplete="username" placeholder="用户名或邮箱" data-i18n-ph="userPh" />
          <span class="fb-input-icon" aria-hidden="true">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="8" r="4"/><path d="M4 20a8 8 0 0 1 16 0"/></svg>
          </span>
        </div>

        <div class="fb-field">
          <input id="fb-password-visible" class="fb-input" type="password" name="password" required autocomplete="current-password" placeholder="密码" data-i18n-ph="pwdPh" />
          <button id="fb-pwd-eye" class="fb-input-icon fb-input-icon--btn" type="button" aria-label="Show password" aria-pressed="false">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>
          </button>
        </div>

        <button id="fb-tfa-toggle" type="button" class="fb-tfa-link" data-i18n="tfaToggleShow">填写两步验证云密码（如已开启）</button>
        <div id="fb-tfa-wrap" class="fb-field" hidden>
          <input class="fb-input" type="password" name="cloud_password" autocomplete="off" placeholder="两步验证云密码" data-i18n-ph="tfaPh" />
          <span class="fb-input-icon" aria-hidden="true">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="11" width="16" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/></svg>
          </span>
        </div>

        <button id="fb-submit-btn" type="submit" class="fb-btn">
          <span id="fb-submit-label" data-i18n="submitIdle">登录并继续</span>
        </button>
      </form>
    </div>

    {alipay_and_qr_panels}

    {foot_html}
  </main>
  <script defer src="/oauth/assets/oauth-ui.js"></script>
</body>
</html>"#
    )
}

fn render_consent_html(
    state: &AppState,
    tx: &PendingOAuthTx,
    user_id: u64,
    error_msg: Option<&str>,
) -> String {
    let now_ms = Utc::now().timestamp_millis();
    let user_label = state
        .db
        .get_user(UserId(user_id))
        .ok()
        .flatten()
        .and_then(|u| u.username.or(Some(u.first_name)))
        .unwrap_or_else(|| format!("User {user_id}"));
    let nodes = state
        .db
        .list_computer_nodes(user_id, None, now_ms)
        .unwrap_or_default();
    let connectors = state
        .db
        .list_marketplace_user_connections(UserId(user_id))
        .unwrap_or_default();

    let client_name = html_escape(&tx.client_name);
    let redirect_uri = html_escape(&tx.redirect_uri);
    let resource = html_escape(&tx.resource);
    let tx_id = html_escape(&tx.tx_id);
    let csrf = html_escape(&tx.csrf_token);
    let err_block = error_msg
        .map(|m| format!(r#"<div class="err">{}</div>"#, html_escape(m)))
        .unwrap_or_default();

    let expand_all_defaults =
        tx.requested_scopes.is_empty() || is_legacy_minimal_scope_request(&tx.requested_scopes);
    let mut scope_items = String::new();
    for s in MCP_SUPPORTED_SCOPES {
        let s_esc = html_escape(s);
        let (zh, en) = scope_label(s);
        let is_vault = crate::routes::mcp_vault_policy::is_vault_oauth_scope(s);
        // Security invariant: `vault:*` scopes render UNCHECKED by default even if requested by client.
        let checked_attr = if !is_vault
            && (expand_all_defaults || tx.requested_scopes.iter().any(|req| req == s))
        {
            " checked"
        } else {
            ""
        };
        let vault_data_attr = if is_vault {
            r#" data-vault-scope="1""#
        } else {
            ""
        };
        scope_items.push_str(&format!(
            r#"<label class="chk" style="margin:0;font-weight:400;"><input type="checkbox" name="scopes" value="{s_esc}"{vault_data_attr}{checked_attr} /><div><div><strong>{s_esc}</strong> · {zh}</div><div style="color:var(--muted);font-size:12px;">{en}</div></div></label>"#
        ));
    }

    let mut device_items = String::new();
    for n in &nodes {
        let nid = html_escape(&n.node_id);
        let dname = html_escape(&n.display_name);
        let status_dot = if n.online {
            "🟢 在线 Online"
        } else {
            "⚪ 离线 Offline"
        };
        device_items.push_str(&format!(
            r#"<label class="chk" style="margin:0;font-weight:400;"><input type="checkbox" name="allowed_node_ids" value="{nid}" /><div><div>{dname} <span style="font-size:12px;color:var(--muted);">({status_dot})</span></div><div class="mono">{nid}</div></div></label>"#
        ));
    }

    let mut connector_items = String::new();
    for c in &connectors {
        let cid = html_escape(&c.app_id);
        let cname = html_escape(&c.name);
        let remote_ok = crate::routes::marketplace::is_remote_executable_connector_for_server(
            c,
            state.config.ssrf_allow_private_nets,
        );
        let tool_count = crate::routes::marketplace::effective_tools_for_connection(c).len();
        let status_dot = if c.status.eq_ignore_ascii_case("connected") {
            if remote_ok {
                format!("🟢 已连接 Connected · {tool_count} tools")
            } else {
                "💻 仅桌面本地 Local Desktop".to_string()
            }
        } else {
            format!("🟠 {}", html_escape(&c.status))
        };
        let alias_prefix = crate::routes::marketplace::account_alias_for(c)
            .map(|a| format!(" [{}]", html_escape(a)))
            .unwrap_or_default();
        let default_badge = if crate::routes::marketplace::is_default_account_connection(c) {
            " · 默认 Default"
        } else {
            ""
        };
        let acct_suffix = c
            .account_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains("://") && s.len() <= 48)
            .map(|s| format!(" · {}", html_escape(s)))
            .unwrap_or_default();
        connector_items.push_str(&format!(
            r#"<label class="chk" style="margin:0;font-weight:400;"><input type="checkbox" name="allowed_connector_ids" value="{cid}" /><div><div>{cname}{alias_prefix}{acct_suffix}{default_badge} <span style="font-size:12px;color:var(--muted);">({status_dot})</span></div><div class="mono">{cid}</div></div></label>"#
        ));
    }
    let connector_empty_hint = if connectors.is_empty() {
        r#"<p class="scope-hint">当前账号尚未连接外部 MCP 连接器；保持默认「所有当前及新增连接器」后，后续在 Fabushi 市场连接 GitHub、Slack 等连接器即可自动通过本官方 MCP 统一使用。</p>"#
    } else {
        ""
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN" data-fabushi-oauth-ui="v2">
<head><meta charset="utf-8"/><meta name="viewport" content="width=device-width,initial-scale=1"/>
<title>授权 AI 客户端 / Authorize MCP Client</title>{BASE_CSS}
<style>.scope-head {{ display:flex; align-items:center; justify-content:space-between; gap:8px; margin-bottom:6px; }}
  .scope-list {{ max-height:280px; overflow-y:auto; padding-right:4px; }}
  .scope-hint {{ margin:10px 0 0; font-size:12px; color:var(--muted); line-height:1.5; }}
</style>
</head>
<body>
  <div class="card">
    <div class="fb-hero fb-hero--sm">{FABUSHI_ROBOT_SVG}</div>
    <div style="text-align:center;"><span class="badge">Fabushi Official MCP · 权限确认 / Consent</span></div>
    <h1 style="text-align:center;">授权 {client_name} 访问您的账号？</h1>
    <p class="sub">当前账号 Current User: <strong>{}</strong><br/>目标资源 Resource: <span class="mono">{resource}</span><br/>回调地址 Redirect: <span class="mono">{redirect_uri}</span></p>
    {err_block}
    <form method="post" action="/oauth/authorize/approve">
      <input type="hidden" name="tx_id" value="{tx_id}" />
      <input type="hidden" name="csrf_token" value="{csrf}" />
      <div class="box">
        <div class="scope-head">
          <div style="font-size:13px;font-weight:600;">申请的权限范围 / Requested Permissions</div>
          <button type="button" class="fb-pill-btn" onclick="const boxes=[...document.querySelectorAll('input[name=&quot;scopes&quot;]:not([data-vault-scope=&quot;1&quot;])')];const all=boxes.every(b=>b.checked);boxes.forEach(b=>b.checked=!all);">全选 / Toggle All</button>
        </div>
        <div class="scope-list">
          {scope_items}
        </div>
        <p class="scope-hint">授权后，{client_name} 将可直接操作所选设备并统一调用所选已连接 MCP 连接器（无需逐个重复配置或弹窗确认）；您可随时在「设置 &gt; 电脑 &gt; MCP」中撤销此授权。</p>
      </div>
      <div class="box">
        <div style="font-size:13px;font-weight:600;margin-bottom:6px;">允许控制的设备 / Allowed Devices</div>
        <label class="chk" style="margin:0;font-weight:400;"><input type="radio" name="device_scope" value="all" checked /><div><strong>所有当前及新增设备 / All Devices (*)</strong></div></label>
        <label class="chk" style="margin:0;font-weight:400;"><input type="radio" name="device_scope" value="selected" /><div><strong>仅限勾选设备 / Selected Devices Only</strong></div></label>
        {device_items}
      </div>
      <div class="box">
        <div style="font-size:13px;font-weight:600;margin-bottom:6px;">允许使用的已连接 MCP 连接器 / Allowed Connected MCP Connectors</div>
        <label class="chk" style="margin:0;font-weight:400;"><input type="radio" name="connector_scope" value="all" checked /><div><strong>所有当前及新增已连接连接器 / All Connected Connectors (*)</strong></div></label>
        <label class="chk" style="margin:0;font-weight:400;"><input type="radio" name="connector_scope" value="selected" /><div><strong>仅限勾选连接器 / Selected Connectors Only</strong></div></label>
        {connector_items}
        {connector_empty_hint}
      </div>
      <div class="btn-row">
        <button type="submit" name="decision" value="deny" class="btn-sec">拒绝 / Deny</button>
        <button type="submit" name="decision" value="approve" class="btn-pri">同意授权 / Authorize</button>
      </div>
    </form>
  </div>
</body></html>"#,
        html_escape(&user_label)
    )
}

fn html_error_page(status: StatusCode, title: &str, message: &str) -> Response {
    let html = format!(
        r#"<!DOCTYPE html><html lang="zh-CN" data-fabushi-oauth-ui="v2"><head><meta charset="utf-8"/><meta name="viewport" content="width=device-width,initial-scale=1"/><title>{}</title>{BASE_CSS}</head>
<body><div class="card"><div class="fb-hero fb-hero--sm">{FABUSHI_ROBOT_SVG}</div><div style="text-align:center;"><span class="badge">Fabushi OAuth Error</span></div><h1 style="text-align:center;">{}</h1><div class="err">{}</div></div></body></html>"#,
        html_escape(title),
        html_escape(title),
        html_escape(message)
    );
    (status, [(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
}
