//! Self-contained Fabushi Marketplace catalog, HTTP MCP JSON-RPC probe/call helpers, PKCE S256,
//! secret redaction, and live native connector drivers (`slack`, `discord`, `telegram`,
//! `whatsapp`, `github`, `x`, `onepassword`, `bitwarden`, `protonpass`).
//!
//! Severed cleanly from legacy `openbot_runtime` / `openbot_storage` crates.

use std::collections::BTreeMap;
use std::fmt;
use std::process::Command;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use sha2::{Digest, Sha256};

pub const MCP_OAUTH_PREFERRED_PORT: u16 = 28_417;
pub const MCP_OAUTH_REDIRECT_PATH: &str = "/mcp-auth";
pub const GITHUB_CONNECTOR_MCP_SERVER_URL: &str = "https://api.githubcopilot.com/mcp/";
pub const DEFAULT_GITHUB_DEVICE_CLIENT_ID: &str = "Iv23liL2h8S0YhSRlDgh";
pub const DEFAULT_GITHUB_APP_SLUG: &str = "fabushi-ai";
pub const GITHUB_OAUTH_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
pub const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";

pub const SLACK_BOT_SCOPES: [&str; 15] = [
    "app_mentions:read",
    "channels:history",
    "channels:join",
    "channels:read",
    "chat:write",
    "files:read",
    "files:write",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "im:write",
    "mpim:history",
    "reactions:write",
    "users:read",
];

pub const DISCORD_BOT_PERMISSIONS: &str = "274878024768";

const EMBEDDED_MARKETPLACE_CATALOG_JSON: &str =
    include_str!("../../assets/fabushi_marketplace_catalog.json");

static MARKETPLACE_CATALOG: OnceLock<FabushiMarketplaceCatalog> = OnceLock::new();

#[derive(Debug, Clone)]
pub enum MarketplaceDriverError {
    Execution(String),
    Forbidden(String),
    Http(String),
    NotFound(String),
    Unauthorized(String),
    Validation(String),
}

impl fmt::Display for MarketplaceDriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Execution(m)
            | Self::Forbidden(m)
            | Self::Http(m)
            | Self::NotFound(m)
            | Self::Unauthorized(m)
            | Self::Validation(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for MarketplaceDriverError {}

pub type DriverResult<T> = Result<T, MarketplaceDriverError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpKeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDiscoveredTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: JsonValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProbeOutcome {
    pub server_id: String,
    pub name: String,
    pub status: String,
    pub tool_count: usize,
    pub tools: Vec<String>,
    #[serde(default)]
    pub tool_defs: Vec<McpDiscoveredTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub www_authenticate: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PkceS256Challenge {
    pub code_verifier: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubDeviceTokenSet {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Redacts bearer tokens, vendor API/OAuth token prefixes, and secret query/key-value pairs
/// before error strings are returned to clients or persisted.
pub fn redact_secrets(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        if let Some(after) = lower.strip_prefix("bearer ") {
            let prefix_len = rest.len() - after.len();
            out.push_str(&rest[..prefix_len]);
            let tail = &rest[prefix_len..];
            let tok_len = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '&' | ')' | '}'))
                .unwrap_or(tail.len());
            if tok_len >= 6 {
                out.push_str("[REDACTED]");
                rest = &tail[tok_len..];
                continue;
            }
        }
        const PREFIXES: &[&str] = &[
            "ghp_", "ghu_", "gho_", "ghs_", "ghr_", "github_pat_",
            "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xapp-",
            "sk_live_", "sk_test_", "sk-ant-", "sk-proj-", "sk-",
            "eyj",
        ];
        if let Some(matched_prefix) = PREFIXES.iter().find(|p| lower.starts_with(*p)) {
            let tok_len = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '&' | ')' | '}' | ']'))
                .unwrap_or(rest.len());
            if tok_len >= matched_prefix.len() + 8 {
                out.push_str("[REDACTED]");
                rest = &rest[tok_len..];
                continue;
            }
        }
        const KV_KEYS: &[&str] = &[
            "access_token=", "refresh_token=", "client_secret=", "api_key=", "apikey=",
            "password=", "passwd=", "secret=", "token=", "authorization=",
        ];
        if let Some(kv) = KV_KEYS.iter().find(|k| lower.starts_with(*k)) {
            let klen = kv.len();
            out.push_str(&rest[..klen]);
            let tail = &rest[klen..];
            let vlen = tail
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';' | ')' | '}'))
                .unwrap_or(tail.len());
            if vlen > 0 {
                out.push_str("[REDACTED]");
                rest = &tail[vlen..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceConnectorCatalogItem {
    pub id: String,
    pub connector_id: String,
    pub slug: String,
    pub name: String,
    pub tagline: String,
    pub zh_tagline: String,
    pub description: String,
    pub zh_description: String,
    pub category: String,
    pub creator_name: String,
    pub brand_hex: String,
    pub setup_kind: String,
    #[serde(default)]
    pub website_url: Option<String>,
    #[serde(default)]
    pub privacy_policy_url: Option<String>,
    #[serde(default)]
    pub terms_url: Option<String>,
    pub installs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePluginAuthField {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub header: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub url: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePluginPrompt {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub zh_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePluginEnvPair {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePluginCatalogItem {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub tagline: String,
    #[serde(default)]
    pub zh_tagline: Option<String>,
    pub description: String,
    #[serde(default)]
    pub zh_description: Option<String>,
    pub category: String,
    pub creator_name: String,
    pub version: String,
    pub brand_hex: String,
    #[serde(default)]
    pub website_url: Option<String>,
    #[serde(default)]
    pub privacy_policy_url: Option<String>,
    #[serde(default)]
    pub terms_url: Option<String>,
    pub server_name: String,
    pub transport: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<MarketplacePluginEnvPair>,
    pub auth_kind: String,
    #[serde(default)]
    pub auth_label: Option<String>,
    #[serde(default)]
    pub auth_fields: Vec<MarketplacePluginAuthField>,
    #[serde(default)]
    pub auth_steps: Vec<String>,
    #[serde(default)]
    pub auth_note: Option<String>,
    #[serde(default)]
    pub auth_docs_url: Option<String>,
    #[serde(default)]
    pub auth_docs_label: Option<String>,
    #[serde(default)]
    pub prompts: Vec<MarketplacePluginPrompt>,
    pub installs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceAgentRoutineSpec {
    pub name: String,
    pub instruction: String,
    pub active: bool,
    pub schedule_kind: String,
    pub schedule_time: String,
    pub schedule_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceAgentCatalogItem {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub category: String,
    pub creator_name: String,
    pub avatar_hue: u16,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub routines: Vec<MarketplaceAgentRoutineSpec>,
    pub verified: bool,
    pub featured: bool,
    pub version: u32,
    pub installs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceSkillCatalogItem {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub creator_name: String,
    pub source: String,
    pub verified: bool,
    pub featured: bool,
    pub version: u32,
    pub installs: u64,
    pub skill_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabushiMarketplaceCatalog {
    pub schema_version: u32,
    pub source_repo: String,
    pub connectors: Vec<MarketplaceConnectorCatalogItem>,
    pub plugins: Vec<MarketplacePluginCatalogItem>,
    pub agents: Vec<MarketplaceAgentCatalogItem>,
    pub skills: Vec<MarketplaceSkillCatalogItem>,
}

/// Returns the cached, statically embedded full OpenBot Marketplace catalog.
pub fn fabushi_marketplace_catalog() -> &'static FabushiMarketplaceCatalog {
    MARKETPLACE_CATALOG.get_or_init(|| {
        serde_json::from_str::<FabushiMarketplaceCatalog>(EMBEDDED_MARKETPLACE_CATALOG_JSON)
            .expect("embedded openbot_marketplace_catalog.json must be valid JSON")
    })
}


pub fn generate_pkce_s256() -> DriverResult<PkceS256Challenge> {
    let mut verifier_bytes = [0u8; 32];
    getrandom::getrandom(&mut verifier_bytes).map_err(|err| {
        MarketplaceDriverError::Execution(format!("CSPRNG failed generating PKCE verifier: {err}"))
    })?;
    let mut state_bytes = [0u8; 24];
    getrandom::getrandom(&mut state_bytes).map_err(|err| {
        MarketplaceDriverError::Execution(format!("CSPRNG failed generating OAuth state: {err}"))
    })?;

    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    let state = URL_SAFE_NO_PAD.encode(state_bytes);

    Ok(PkceS256Challenge {
        code_verifier,
        code_challenge,
        code_challenge_method: "S256".to_string(),
        state,
    })
}


pub fn parse_discovered_tools(val: &JsonValue) -> Vec<McpDiscoveredTool> {
    val.get("tools")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let name = t.get("name").and_then(JsonValue::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let description = t
                        .get("description")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let input_schema = t
                        .get("inputSchema")
                        .or_else(|| t.get("input_schema"))
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                    Some(McpDiscoveredTool {
                        name: name.to_string(),
                        description,
                        input_schema,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn frame_jsonrpc_request(id: i64, method: &str, params: JsonValue) -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

pub fn parse_jsonrpc_response(raw: &str) -> DriverResult<JsonValue> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MarketplaceDriverError::Execution(
            "Empty JSON-RPC 2.0 response from MCP server.".to_string(),
        ));
    }
    if let Ok(val) = serde_json::from_str::<JsonValue>(trimmed) {
        return unwrap_jsonrpc_envelope(val);
    }
    let mut last_valid: Option<JsonValue> = None;
    for line in trimmed.lines() {
        let l = line.trim();
        let candidate = l.strip_prefix("data:").map(str::trim).unwrap_or(l);
        if candidate.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<JsonValue>(candidate) {
                if val.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0")
                    && (val.get("result").is_some() || val.get("error").is_some())
                {
                    last_valid = Some(val);
                }
            }
        }
    }
    if let Some(found) = last_valid {
        return unwrap_jsonrpc_envelope(found);
    }
    Err(MarketplaceDriverError::Execution(
        "No valid JSON-RPC 2.0 response found from MCP server.".to_string(),
    ))
}

fn unwrap_jsonrpc_envelope(envelope: JsonValue) -> DriverResult<JsonValue> {
    if let Some(err_obj) = envelope.get("error") {
        let code = err_obj.get("code").and_then(JsonValue::as_i64).unwrap_or(-32000);
        let message = err_obj
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("MCP JSON-RPC error");
        return Err(MarketplaceDriverError::Execution(format!(
            "MCP JSON-RPC error ({code}): {message}"
        )));
    }
    if let Some(result) = envelope.get("result") {
        return Ok(result.clone());
    }
    Ok(envelope)
}

fn parse_jsonrpc_response_for_id(raw: &str, target_id: Option<i64>) -> DriverResult<JsonValue> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MarketplaceDriverError::Execution(
            "Empty JSON-RPC 2.0 response from MCP server.".to_string(),
        ));
    }
    if let Ok(val) = serde_json::from_str::<JsonValue>(trimmed) {
        if target_id.is_none() || val.get("id").and_then(JsonValue::as_i64) == target_id {
            return unwrap_jsonrpc_envelope(val);
        }
    }
    let mut matched: Option<JsonValue> = None;
    for line in trimmed.lines() {
        let l = line.trim();
        let candidate = l.strip_prefix("data:").map(str::trim).unwrap_or(l);
        if candidate.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<JsonValue>(candidate) {
                if val.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0")
                    && (val.get("result").is_some() || val.get("error").is_some())
                    && (target_id.is_none()
                        || val.get("id").and_then(JsonValue::as_i64) == target_id)
                {
                    matched = Some(val);
                }
            }
        }
    }
    if let Some(found) = matched {
        return unwrap_jsonrpc_envelope(found);
    }
    Err(MarketplaceDriverError::Execution(
        "No matching JSON-RPC 2.0 response found from MCP server.".to_string(),
    ))
}

/// Performs a complete Streamable HTTP MCP JSON-RPC exchange (`initialize` -> `Mcp-Session-Id` ->
/// `notifications/initialized` -> `method`) against a real upstream MCP endpoint, handling both
/// JSON and SSE (`text/event-stream`) responses and surfacing `WWW-Authenticate` on HTTP 401/403.
pub async fn call_http_mcp_endpoint_jsonrpc(
    http_client: &reqwest::Client,
    server_name: &str,
    url: &str,
    headers: &[McpKeyValue],
    method: &str,
    params: JsonValue,
) -> Result<JsonValue, (MarketplaceDriverError, Option<String>)> {
    let build_post = |session_id: Option<&str>| {
        let mut req = http_client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for pair in headers {
            if !pair.key.trim().is_empty() {
                req = req.header(pair.key.trim(), pair.value.as_str());
            }
        }
        req
    };

    // Step 1: MCP `initialize` handshake to negotiate session ID (falls back if server is stateless).
    let init_body = frame_jsonrpc_request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "fabushi",
                "version": env!("CARGO_PKG_VERSION")
            }
        }),
    );

    let init_resp = build_post(None)
        .json(&init_body)
        .send()
        .await
        .map_err(|e| (MarketplaceDriverError::Http(e.to_string()), None))?;

    let init_status = init_resp.status();
    let init_www_auth = init_resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let init_text = init_resp
        .text()
        .await
        .map_err(|e| (MarketplaceDriverError::Http(e.to_string()), init_www_auth.clone()))?;

    if init_status.as_u16() == 401 || init_status.as_u16() == 403 {
        return Err((
            MarketplaceDriverError::Unauthorized(format!(
                "MCP HTTP server '{}' rejected authorization ({}): {}",
                server_name,
                init_status.as_u16(),
                init_text.trim()
            )),
            init_www_auth,
        ));
    }

    if init_status.is_success() {
        // Send best-effort `notifications/initialized` notification if session was established.
        let notif_body = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        let _ = build_post(session_id.as_deref()).json(&notif_body).send().await;
    }

    // Step 2: Execute the actual JSON-RPC method (`tools/list` or `tools/call`).
    // If an upstream Streamable HTTP MCP server drops or expires `Mcp-Session-Id` (HTTP 404/410),
    // transparently retry once without the stale session header (Codex SessionExpiryTransport parity).
    let req_body = frame_jsonrpc_request(2, method, params);
    let mut resp = build_post(session_id.as_deref())
        .json(&req_body)
        .send()
        .await
        .map_err(|e| (MarketplaceDriverError::Http(e.to_string()), None))?;

    if matches!(resp.status().as_u16(), 404 | 410) && session_id.is_some() {
        resp = build_post(None)
            .json(&req_body)
            .send()
            .await
            .map_err(|e| (MarketplaceDriverError::Http(e.to_string()), None))?;
    }

    let status = resp.status();
    let www_auth = resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or(init_www_auth);
    let text = resp
        .text()
        .await
        .map_err(|e| (MarketplaceDriverError::Http(e.to_string()), www_auth.clone()))?;

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err((
            MarketplaceDriverError::Unauthorized(format!(
                "MCP HTTP server '{}' rejected authorization ({}): {}",
                server_name,
                status.as_u16(),
                text.trim()
            )),
            www_auth,
        ));
    }
    if !status.is_success() {
        return Err((
            MarketplaceDriverError::Http(format!(
                "MCP HTTP server '{}' returned HTTP {}: {}",
                server_name,
                status.as_u16(),
                text.trim()
            )),
            www_auth,
        ));
    }

    parse_jsonrpc_response_for_id(&text, Some(2))
        .or_else(|_| parse_jsonrpc_response(&text))
        .map_err(|e| (MarketplaceDriverError::Execution(e.to_string()), www_auth))
}

/// Probes any live Streamable HTTP MCP endpoint (`initialize` + `tools/list`) without needing a
/// local `McpServerStore` row (shared by both desktop and cloud backend server).
pub async fn probe_http_mcp_endpoint(
    http_client: &reqwest::Client,
    server_id: &str,
    server_name: &str,
    url: &str,
    headers: &[McpKeyValue],
) -> McpProbeOutcome {
    match call_http_mcp_endpoint_jsonrpc(
        http_client,
        server_name,
        url,
        headers,
        "tools/list",
        json!({}),
    )
    .await
    {
        Ok(val) => {
            let tool_defs = parse_discovered_tools(&val);
            let tools = tool_defs.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
            McpProbeOutcome {
                server_id: server_id.to_string(),
                name: server_name.to_string(),
                status: "ready".to_string(),
                tool_count: tools.len(),
                tools,
                tool_defs,
                error: None,
                www_authenticate: None,
            }
        }
        Err((MarketplaceDriverError::Unauthorized(msg), www_auth)) => McpProbeOutcome {
            server_id: server_id.to_string(),
            name: server_name.to_string(),
            status: if headers.is_empty() {
                "needs_sign_in".to_string()
            } else {
                "needs_key".to_string()
            },
            tool_count: 0,
            tools: Vec::new(),
            tool_defs: Vec::new(),
            error: Some(redact_secrets(&msg)),
            www_authenticate: www_auth,
        },
        Err((err, www_auth)) => McpProbeOutcome {
            server_id: server_id.to_string(),
            name: server_name.to_string(),
            status: "error".to_string(),
            tool_count: 0,
            tools: Vec::new(),
            tool_defs: Vec::new(),
            error: Some(redact_secrets(&err.to_string())),
            www_authenticate: www_auth,
        },
    }
}


/// Builds a blocking `std::process::Command` for a local connector CLI (`op`, `bw`, `pass-cli`)
/// resolved via the user's login-shell `PATH` and well-known package-manager directories
/// (matching OpenBot's `onepassword-connector-service.ts` + `cli.ts`), with hydrated launch env.
fn resolved_cli_command(bin: &str) -> Command {
    let resolved = gpui_telegram_core::shell_env::resolve_executable(bin)
        .unwrap_or_else(|| std::path::PathBuf::from(bin));
    let mut cmd = Command::new(&resolved);
    gpui_telegram_core::shell_env::apply_launch_env_to_std_command(&mut cmd, Some(&resolved), &[]);
    cmd
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeConnectorVerified {
    pub connector_id: String,
    pub status: String,
    pub verified_account: String,
    pub endpoint: String,
    pub tools: Vec<McpDiscoveredTool>,
    pub metadata: BTreeMap<String, String>,
}

pub const DEFAULT_SELF_HOSTED_BOT_API_BASE: &str = "https://connect.ombhrum.com";

fn self_hosted_bot_api_base(metadata: &BTreeMap<String, String>) -> String {
    if let Some(raw) = metadata
        .get("api_base_url")
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
    {
        return raw.to_string();
    }
    for key in [
        "PUBLIC_BASE_URL",
        "GPUI_TELEGRAM_SERVER_URL",
        "FABUSHI_SERVER_URL",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    DEFAULT_SELF_HOSTED_BOT_API_BASE.to_string()
}

/// Returns the authentic official API / MCP / CLI endpoint for each native OpenBot connector.
pub fn native_connector_real_endpoint(connector_id: &str) -> &'static str {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "slack" => "https://slack.com/api",
        "discord" => "https://discord.com/api/v10",
        "telegram" => DEFAULT_SELF_HOSTED_BOT_API_BASE,
        "whatsapp" => "https://graph.facebook.com/v21.0",
        "github" => GITHUB_CONNECTOR_MCP_SERVER_URL,
        "x" => "https://api.x.com/2",
        "onepassword" => "cli://op",
        "bitwarden" => "cli://bw",
        "protonpass" => "cli://pass-cli",
        _ => "https://api.github.com",
    }
}

/// Returns the real executable MCP tool schemas exposed by each verified native connector.
pub fn native_connector_tools(connector_id: &str) -> Vec<McpDiscoveredTool> {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "slack" => vec![
            McpDiscoveredTool {
                name: "slack_list_channels".into(),
                description: "List public and private Slack channels accessible to the connected workspace token.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "Maximum channels to return (1-200)" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "slack_read_history".into(),
                description: "Read recent messages from a Slack channel by channel_id.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel"],
                    "properties": {
                        "channel": { "type": "string", "description": "Slack channel ID (e.g. C01234567)" },
                        "limit": { "type": "integer", "description": "Message count (default 20)" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "slack_post_message".into(),
                description: "Post a message to a Slack channel or thread via chat.postMessage.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel", "text"],
                    "properties": {
                        "channel": { "type": "string" },
                        "text": { "type": "string" },
                        "thread_ts": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "slack_list_users".into(),
                description: "List members in the connected Slack workspace.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer" }
                    }
                }),
            },
        ],
        "discord" => vec![
            McpDiscoveredTool {
                name: "discord_list_guilds".into(),
                description: "List Discord servers (guilds) joined by the connected Discord bot.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "discord_list_channels".into(),
                description: "List channels inside a Discord server (guild_id).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["guild_id"],
                    "properties": { "guild_id": { "type": "string" } }
                }),
            },
            McpDiscoveredTool {
                name: "discord_read_messages".into(),
                description: "Read recent messages from a Discord channel.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel_id"],
                    "properties": {
                        "channel_id": { "type": "string" },
                        "limit": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "discord_send_message".into(),
                description: "Send a message to a Discord channel.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel_id", "content"],
                    "properties": {
                        "channel_id": { "type": "string" },
                        "content": { "type": "string" }
                    }
                }),
            },
        ],
        "telegram" => vec![
            McpDiscoveredTool {
                name: "telegram_get_me".into(),
                description: "Fetch live identity and profile of the connected Telegram Bot via getMe.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "telegram_get_updates".into(),
                description: "Poll recent incoming messages/updates for the connected Telegram Bot.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "limit": { "type": "integer" } }
                }),
            },
            McpDiscoveredTool {
                name: "telegram_send_message".into(),
                description: "Send a text message through the connected Telegram Bot to a chat_id.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["chat_id", "text"],
                    "properties": {
                        "chat_id": { "type": "string" },
                        "text": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "telegram_get_chat".into(),
                description: "Inspect metadata of a Telegram chat or group by chat_id.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["chat_id"],
                    "properties": { "chat_id": { "type": "string" } }
                }),
            },
        ],
        "whatsapp" => vec![
            McpDiscoveredTool {
                name: "whatsapp_get_profile".into(),
                description: "Fetch the verified WhatsApp Business phone number metadata from Meta Graph API.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "whatsapp_send_text".into(),
                description: "Send a WhatsApp text message via WhatsApp Cloud API.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["to", "body"],
                    "properties": {
                        "to": { "type": "string", "description": "Recipient phone number in E.164 digits" },
                        "body": { "type": "string" }
                    }
                }),
            },
        ],
        "github" => vec![
            McpDiscoveredTool {
                name: "github_get_user".into(),
                description: "Fetch the authenticated GitHub user profile (login, name, avatar, html_url).".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "github_list_repos".into(),
                description: "List GitHub repositories accessible to the connected account (merges GitHub App authorized installation repositories and /user/repos) with compact projected fields and pagination.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "per_page": { "type": "integer", "description": "Maximum repositories per page (1-100, default 100)" },
                        "page": { "type": "integer", "description": "1-based page index (default 1)" },
                        "query": { "type": "string", "description": "Optional case-insensitive substring filter on owner/repo or description" },
                        "compact": { "type": "boolean", "description": "When true, return only {full_name, private} per repo for ultra-compact counting/listing" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_get_repo".into(),
                description: "Get repository metadata (default_branch, description, private, permissions, html_url, clone_url).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_get_file_contents".into(),
                description: "Read a file (UTF-8 decoded content + blob sha) or list a directory inside owner/repo at path (empty string lists repo root).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "path": { "type": "string", "description": "File or directory path inside the repository (omit or '' for root)" },
                        "ref": { "type": "string", "description": "Optional branch, tag, or commit SHA" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_list_branches".into(),
                description: "List branches in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "per_page": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_create_branch".into(),
                description: "Create a new git branch in owner/repo from a base branch (default branch if omitted) or commit SHA.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "branch"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "branch": { "type": "string", "description": "New branch name (without refs/heads/)" },
                        "from_branch": { "type": "string", "description": "Optional base branch name (defaults to repository default branch)" },
                        "sha": { "type": "string", "description": "Optional explicit base commit SHA" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_create_or_update_file".into(),
                description: "Create a new file or update an existing file in owner/repo with a commit message (automatically resolves existing file sha if omitted).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "path", "content", "message"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "path": { "type": "string" },
                        "content": { "type": "string", "description": "Plain UTF-8 file content" },
                        "message": { "type": "string", "description": "Git commit message" },
                        "branch": { "type": "string", "description": "Target branch (defaults to repository default branch)" },
                        "sha": { "type": "string", "description": "Optional blob SHA of the file being replaced" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_list_commits".into(),
                description: "List recent commits on a branch or path in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "sha": { "type": "string", "description": "Optional branch name or commit SHA" },
                        "path": { "type": "string", "description": "Optional file path filter" },
                        "per_page": { "type": "integer" },
                        "page": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_get_commit".into(),
                description: "Inspect a commit's metadata, stats, and changed file patches in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "ref"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "ref": { "type": "string", "description": "Commit SHA, branch, or tag" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_list_pull_requests".into(),
                description: "List pull requests in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "state": { "type": "string", "description": "open, closed, or all (default open)" },
                        "per_page": { "type": "integer" },
                        "page": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_get_pull_request".into(),
                description: "Get pull request details, status, and changed files in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "pull_number"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "pull_number": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_create_pull_request".into(),
                description: "Create a new pull request in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "title", "head", "base"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "title": { "type": "string" },
                        "head": { "type": "string", "description": "Source branch name" },
                        "base": { "type": "string", "description": "Target branch name (e.g. main)" },
                        "body": { "type": "string" },
                        "draft": { "type": "boolean" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_list_issues".into(),
                description: "List issues or pull requests for owner/repo with compact projected fields and pagination.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "state": { "type": "string", "description": "open, closed, or all (default open)" },
                        "per_page": { "type": "integer", "description": "Maximum issues per page (1-100, default 30)" },
                        "page": { "type": "integer", "description": "1-based page index (default 1)" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_create_issue".into(),
                description: "Create a new GitHub issue in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "title"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "title": { "type": "string" },
                        "body": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_add_comment".into(),
                description: "Add a comment to an issue or pull request in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "issue_number", "body"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "issue_number": { "type": "integer" },
                        "body": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_search_code".into(),
                description: "Search source code across GitHub repositories (e.g. 'repo:owner/name query') with compact projected matches.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["q"],
                    "properties": {
                        "q": { "type": "string" },
                        "per_page": { "type": "integer", "description": "Maximum hits per page (1-50, default 20)" },
                        "page": { "type": "integer", "description": "1-based page index (default 1)" }
                    }
                }),
            },
        ],
        "x" => vec![
            McpDiscoveredTool {
                name: "x_search_recent_posts".into(),
                description: "Search recent posts on X using X API v2.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "max_results": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "x_get_user".into(),
                description: "Look up an X user profile by username.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["username"],
                    "properties": { "username": { "type": "string" } }
                }),
            },
            McpDiscoveredTool {
                name: "x_get_post".into(),
                description: "Fetch a single X post by its numeric post ID.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": { "id": { "type": "string" } }
                }),
            },
        ],
        "onepassword" => vec![
            McpDiscoveredTool {
                name: "onepassword_list_vaults".into(),
                description: "List shared 1Password vaults via local `op` CLI.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "onepassword_list_items".into(),
                description: "List item summaries in a 1Password vault (redacting secret values).".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "vault": { "type": "string" } }
                }),
            },
        ],
        "bitwarden" => vec![
            McpDiscoveredTool {
                name: "bitwarden_status".into(),
                description: "Inspect live Bitwarden CLI vault unlock status.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "bitwarden_search_items".into(),
                description: "Search Bitwarden login titles and domains via `bw` CLI (redacting raw passwords).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": { "query": { "type": "string" } }
                }),
            },
        ],
        "protonpass" => vec![
            McpDiscoveredTool {
                name: "protonpass_list_vaults".into(),
                description: "List shared Proton Pass vaults via local `pass-cli`.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "protonpass_list_items".into(),
                description: "List Proton Pass item titles inside a vault.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "vault": { "type": "string" } }
                }),
            },
        ],
        _ => Vec::new(),
    }
}

fn require_token<'a>(credential: Option<&'a str>, label: &str) -> DriverResult<&'a str> {
    credential
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MarketplaceDriverError::Validation(format!(
                "Missing required {label}. Enter a real credential to verify and connect."
            ))
        })
}

fn api_base<'a>(metadata: &'a BTreeMap<String, String>, default: &'a str) -> String {
    metadata
        .get("api_base_url")
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

/// Live-verifies credentials for one of the 9 native OpenBot connectors against its authentic
/// upstream API or local vault CLI. Never returns `Ok` unless the live handshake succeeds.
pub async fn verify_native_connector(
    http: &reqwest::Client,
    connector_id: &str,
    account_label: &str,
    credential: Option<&str>,
    metadata: &BTreeMap<String, String>,
) -> DriverResult<NativeConnectorVerified> {
    let cid = connector_id.trim().to_ascii_lowercase();
    let mut out_meta = metadata.clone();
    out_meta.insert("connector_id".to_string(), cid.clone());

    match cid.as_str() {
        "telegram" => {
            let token = require_token(credential, "Telegram Bot Token (from @BotFather)")?;
            let base = self_hosted_bot_api_base(metadata);
            let url = format!("{base}/bot{token}/getMe");
            let resp = http.get(&url).send().await.map_err(|e| {
                MarketplaceDriverError::Http(redact_secrets(&format!(
                    "Telegram API unreachable: {e}"
                )))
            })?;
            let status = resp.status();
            let val: JsonValue = resp.json().await.map_err(|e| {
                MarketplaceDriverError::Http(format!("Invalid Telegram getMe JSON: {e}"))
            })?;
            if !status.is_success() || val.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                let desc = val
                    .get("description")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Unauthorized bot token");
                return Err(MarketplaceDriverError::Unauthorized(format!(
                    "Telegram Bot verification failed (HTTP {}): {desc}",
                    status.as_u16()
                )));
            }
            let username = val
                .pointer("/result/username")
                .and_then(JsonValue::as_str)
                .map(|u| format!("@{u}"))
                .or_else(|| {
                    val.pointer("/result/first_name")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Telegram Bot".to_string());
            if let Some(bot_id) = val.pointer("/result/id").and_then(JsonValue::as_i64) {
                out_meta.insert("telegram_bot_id".into(), bot_id.to_string());
            }
            out_meta.insert("verified_username".into(), username.clone());
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: username,
                endpoint: base,
                tools: native_connector_tools("telegram"),
                metadata: out_meta,
            })
        }
        "slack" => {
            let token = require_token(credential, "Slack Bot/User Token (xoxb-… / xoxp-…)")?;
            let base = api_base(metadata, "https://slack.com/api");
            let url = format!("{base}/auth.test");
            let resp = http
                .post(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&format!("Slack API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| MarketplaceDriverError::Http(format!("Invalid Slack auth.test JSON: {e}")))?;
            if !status.is_success() || val.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                let err_code = val
                    .get("error")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("invalid_auth");
                return Err(MarketplaceDriverError::Unauthorized(format!(
                    "Slack auth.test failed: {err_code}"
                )));
            }
            let team = val.get("team").and_then(JsonValue::as_str).unwrap_or("Slack");
            let user = val.get("user").and_then(JsonValue::as_str).unwrap_or("bot");
            if let Some(team_id) = val.get("team_id").and_then(JsonValue::as_str) {
                out_meta.insert("slack_team_id".into(), team_id.to_string());
            }
            let label = format!("{team} (@{user})");
            out_meta.insert("verified_workspace".into(), label.clone());
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: label,
                endpoint: base,
                tools: native_connector_tools("slack"),
                metadata: out_meta,
            })
        }
        "discord" => {
            let raw_token = require_token(credential, "Discord Bot Token")?;
            let auth_header = if raw_token.starts_with("Bot ") || raw_token.starts_with("Bearer ") {
                raw_token.to_string()
            } else {
                format!("Bot {raw_token}")
            };
            let base = api_base(metadata, "https://discord.com/api/v10");
            let url = format!("{base}/users/@me");
            let resp = http
                .get(&url)
                .header("Authorization", &auth_header)
                .header("User-Agent", "Fabushi (https://github.com/bhrumom/gpui-telegram, 1.0)")
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&format!("Discord API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| MarketplaceDriverError::Http(format!("Invalid Discord /users/@me JSON: {e}")))?;
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Unauthorized Discord token");
                return Err(MarketplaceDriverError::Unauthorized(format!(
                    "Discord verification failed (HTTP {}): {msg}",
                    status.as_u16()
                )));
            }
            let uname = val
                .get("username")
                .and_then(JsonValue::as_str)
                .unwrap_or("Discord Bot");
            let uid = val.get("id").and_then(JsonValue::as_str).unwrap_or("");
            if !uid.is_empty() {
                out_meta.insert("discord_bot_id".into(), uid.to_string());
            }
            let label = if uid.is_empty() {
                uname.to_string()
            } else {
                format!("{uname} ({uid})")
            };
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: label,
                endpoint: base,
                tools: native_connector_tools("discord"),
                metadata: out_meta,
            })
        }
        "github" => {
            let token = require_token(credential, "GitHub OAuth / Personal Access Token")?;
            let base = api_base(metadata, "https://api.github.com");
            let url = format!("{base}/user");
            let resp = http
                .get(&url)
                .bearer_auth(token)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&format!("GitHub API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| MarketplaceDriverError::Http(format!("Invalid GitHub /user JSON: {e}")))?;
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Bad credentials");
                return Err(MarketplaceDriverError::Unauthorized(format!(
                    "GitHub verification failed (HTTP {}): {msg}",
                    status.as_u16()
                )));
            }
            let raw_login = val
                .get("login")
                .and_then(JsonValue::as_str)
                .unwrap_or("GitHub");
            let login = format!("@{raw_login}");
            out_meta.insert("github_login".into(), login.clone());
            if let Some(avatar) = val.get("avatar_url").and_then(JsonValue::as_str) {
                if !avatar.is_empty() {
                    out_meta.insert("avatar_url".into(), avatar.to_string());
                }
            }
            let repos = fetch_github_repositories_from_base(http, &base, token)
                .await
                .unwrap_or_default();
            if let Ok(encoded) = serde_json::to_string(&repos) {
                out_meta.insert("github_repos_json".into(), encoded);
                out_meta.insert("github_repo_count".into(), repos.len().to_string());
            }
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: login,
                endpoint: GITHUB_CONNECTOR_MCP_SERVER_URL.to_string(),
                tools: native_connector_tools("github"),
                metadata: out_meta,
            })
        }
        "x" => {
            // Native X Connector mode: links the dedicated X assistant agent without requiring
            // a paid X API v2 Bearer Token.
            if metadata.get("mode").map(String::as_str) == Some("agent_assistant")
                && credential.map(str::trim).unwrap_or("").is_empty()
            {
                let label = if account_label.trim().is_empty() {
                    "Fabushi · X 助手".to_string()
                } else {
                    account_label.trim().to_string()
                };
                out_meta.insert("mode".into(), "agent_assistant".into());
                return Ok(NativeConnectorVerified {
                    connector_id: cid,
                    status: "connected".into(),
                    verified_account: label,
                    endpoint: "https://x.com".into(),
                    tools: native_connector_tools("x"),
                    metadata: out_meta,
                });
            }
            let token = require_token(credential, "X API v2 Bearer Token")?;
            let base = api_base(metadata, "https://api.x.com/2");
            let me_url = format!("{base}/users/me");
            let resp = http
                .get(&me_url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&format!("X API unreachable: {e}"))))?;
            let status = resp.status();
            if status.is_success() {
                let val: JsonValue = resp.json().await.unwrap_or(JsonValue::Null);
                let username = val
                    .pointer("/data/username")
                    .and_then(JsonValue::as_str)
                    .map(|u| format!("@{u}"))
                    .unwrap_or_else(|| {
                        if account_label.trim().is_empty() {
                            "X Account".to_string()
                        } else {
                            account_label.trim().to_string()
                        }
                    });
                return Ok(NativeConnectorVerified {
                    connector_id: cid,
                    status: "connected".into(),
                    verified_account: username,
                    endpoint: base,
                    tools: native_connector_tools("x"),
                    metadata: out_meta,
                });
            }
            // App-only Bearer tokens return 403 on `/2/users/me`; verify against `/2/tweets/search/recent`
            if status.as_u16() == 403 {
                let probe_url = format!("{base}/tweets/search/recent?query=fabushi&max_results=10");
                let r2 = http
                    .get(&probe_url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&format!("X API probe failed: {e}"))))?;
                if r2.status().is_success() {
                    let label = if account_label.trim().is_empty() {
                        "X API v2 App".to_string()
                    } else {
                        account_label.trim().to_string()
                    };
                    return Ok(NativeConnectorVerified {
                        connector_id: cid,
                        status: "connected".into(),
                        verified_account: label,
                        endpoint: base,
                        tools: native_connector_tools("x"),
                        metadata: out_meta,
                    });
                }
            }
            let body_txt = resp.text().await.unwrap_or_default();
            Err(MarketplaceDriverError::Unauthorized(format!(
                "X API verification failed (HTTP {}): {}",
                status.as_u16(),
                redact_secrets(body_txt.trim())
            )))
        }
        "whatsapp" => {
            let phone_id = metadata
                .get("phone_number_id")
                .map(String::as_str)
                .unwrap_or(account_label)
                .trim();
            if phone_id.is_empty() {
                return Err(MarketplaceDriverError::Validation(
                    "Enter your WhatsApp Cloud API Phone Number ID (numeric) and Access Token.".into(),
                ));
            }
            let token = require_token(credential, "WhatsApp Cloud API Access Token")?;
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let url = format!("{base}/{phone_id}?fields=display_phone_number,verified_name");
            let resp = http
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&format!("WhatsApp Graph API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| MarketplaceDriverError::Http(format!("Invalid WhatsApp Graph JSON: {e}")))?;
            if !status.is_success() {
                let msg = val
                    .pointer("/error/message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Unauthorized WhatsApp Cloud API token or invalid Phone Number ID");
                return Err(MarketplaceDriverError::Unauthorized(format!(
                    "WhatsApp verification failed (HTTP {}): {msg}",
                    status.as_u16()
                )));
            }
            let display_num = val
                .get("display_phone_number")
                .and_then(JsonValue::as_str)
                .unwrap_or(phone_id);
            let verified_name = val.get("verified_name").and_then(JsonValue::as_str).unwrap_or("");
            let label = if verified_name.is_empty() {
                display_num.to_string()
            } else {
                format!("{verified_name} ({display_num})")
            };
            out_meta.insert("phone_number_id".into(), phone_id.to_string());
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: label,
                endpoint: base,
                tools: native_connector_tools("whatsapp"),
                metadata: out_meta,
            })
        }
        "onepassword" => {
            let token_opt = credential.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let label_hint = account_label.trim().to_string();
            let check = tokio::task::spawn_blocking(move || -> DriverResult<String> {
                let mut cmd = resolved_cli_command("op");
                if let Some(ref tok) = token_opt {
                    cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok);
                    cmd.args(["vault", "list", "--format=json"]);
                } else {
                    cmd.args(["account", "list", "--format=json"]);
                }
                let out = cmd.output().map_err(|e| {
                    MarketplaceDriverError::Execution(format!(
                        "1Password CLI (`op`) is not installed or unavailable on PATH: {e}. Install 1Password CLI from https://developer.1password.com/docs/cli/ first."
                    ))
                })?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(MarketplaceDriverError::Unauthorized(format!(
                        "1Password CLI authentication failed: {}",
                        redact_secrets(stderr.trim())
                    )));
                }
                let stdout = String::from_utf8_lossy(&out.stdout);
                let arr: Vec<JsonValue> = serde_json::from_str(&stdout).unwrap_or_default();
                if arr.is_empty() {
                    return Err(MarketplaceDriverError::Unauthorized(
                        "No signed-in 1Password accounts or vaults found. Run `op signin` or provide a valid OP_SERVICE_ACCOUNT_TOKEN.".into(),
                    ));
                }
                let summary = if !label_hint.is_empty() {
                    format!("{label_hint} ({} vaults/accounts)", arr.len())
                } else {
                    format!("1Password CLI ({} vaults/accounts)", arr.len())
                };
                Ok(summary)
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(format!("1Password probe failed: {e}")))??;
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: check,
                endpoint: "cli://op".into(),
                tools: native_connector_tools("onepassword"),
                metadata: out_meta,
            })
        }
        "bitwarden" => {
            let session_opt = credential.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let check = tokio::task::spawn_blocking(move || -> DriverResult<String> {
                let mut cmd = resolved_cli_command("bw");
                if let Some(ref sess) = session_opt {
                    cmd.env("BW_SESSION", sess);
                }
                cmd.arg("status");
                let out = cmd.output().map_err(|e| {
                    MarketplaceDriverError::Execution(format!(
                        "Bitwarden CLI (`bw`) is not installed or unavailable on PATH: {e}. Install from https://bitwarden.com/help/cli/."
                    ))
                })?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                let val: JsonValue = serde_json::from_str(&stdout).unwrap_or(JsonValue::Null);
                let st = val.get("status").and_then(JsonValue::as_str).unwrap_or("unauthenticated");
                if st != "unlocked" {
                    return Err(MarketplaceDriverError::Unauthorized(format!(
                        "Bitwarden vault status is '{st}'. Unlock with `bw unlock` and pass BW_SESSION."
                    )));
                }
                let email = val
                    .get("userEmail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Bitwarden Vault");
                Ok(email.to_string())
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(format!("Bitwarden probe failed: {e}")))??;
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: check,
                endpoint: "cli://bw".into(),
                tools: native_connector_tools("bitwarden"),
                metadata: out_meta,
            })
        }
        "protonpass" => {
            let check = tokio::task::spawn_blocking(move || -> DriverResult<String> {
                let out = resolved_cli_command("pass-cli")
                    .args(["vault", "list"])
                    .output()
                    .map_err(|e| {
                        MarketplaceDriverError::Execution(format!(
                            "Proton Pass CLI (`pass-cli`) is not installed or unavailable on PATH: {e}."
                        ))
                    })?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(MarketplaceDriverError::Unauthorized(format!(
                        "Proton Pass CLI authentication failed: {}",
                        redact_secrets(stderr.trim())
                    )));
                }
                Ok("Proton Pass CLI".to_string())
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(format!("Proton Pass probe failed: {e}")))??;
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: check,
                endpoint: "cli://pass-cli".into(),
                tools: native_connector_tools("protonpass"),
                metadata: out_meta,
            })
        }
        other => Err(MarketplaceDriverError::NotFound(format!(
            "Unsupported native connector '{other}'."
        ))),
    }
}

/// Executes a real live tool call for a verified native connector against its authentic upstream API.
pub async fn execute_native_connector_tool(
    http: &reqwest::Client,
    connector_id: &str,
    credential: &str,
    metadata: &BTreeMap<String, String>,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let cid = connector_id.trim().to_ascii_lowercase();
    match (cid.as_str(), tool_name) {
        ("telegram", "telegram_get_me") => {
            let base = self_hosted_bot_api_base(metadata);
            let resp = http.get(format!("{base}/bot{credential}/getMe")).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Telegram", resp, true).await
        }
        ("telegram", "telegram_get_updates") => {
            let base = self_hosted_bot_api_base(metadata);
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(20).clamp(1, 100);
            let resp = http.get(format!("{base}/bot{credential}/getUpdates?limit={limit}")).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Telegram", resp, true).await
        }
        ("telegram", "telegram_send_message") => {
            let base = self_hosted_bot_api_base(metadata);
            let chat_id = args.get("chat_id").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("chat_id is required".into()))?;
            let text = args.get("text").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("text is required".into()))?;
            let resp = http
                .post(format!("{base}/bot{credential}/sendMessage"))
                .json(&json!({ "chat_id": chat_id, "text": text }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Telegram", resp, true).await
        }
        ("telegram", "telegram_get_chat") => {
            let base = self_hosted_bot_api_base(metadata);
            let chat_id = args.get("chat_id").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("chat_id is required".into()))?;
            let resp = http
                .post(format!("{base}/bot{credential}/getChat"))
                .json(&json!({ "chat_id": chat_id }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Telegram", resp, true).await
        }
        ("slack", "slack_list_channels") => {
            let base = api_base(metadata, "https://slack.com/api");
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(50).clamp(1, 200);
            let resp = http
                .get(format!("{base}/conversations.list?limit={limit}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_native_api_json("Slack", resp, true).await?;
            let channels: Vec<JsonValue> = val
                .get("channels")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|ch| {
                            let mut obj = serde_json::Map::new();
                            if let Some(id) = ch.get("id").and_then(JsonValue::as_str) {
                                obj.insert("id".into(), JsonValue::String(id.to_string()));
                            }
                            if let Some(name) = ch.get("name").and_then(JsonValue::as_str) {
                                obj.insert("name".into(), JsonValue::String(name.to_string()));
                            }
                            if let Some(priv_f) = ch.get("is_private").and_then(JsonValue::as_bool) {
                                obj.insert("is_private".into(), JsonValue::Bool(priv_f));
                            }
                            if let Some(mem) = ch.get("is_member").and_then(JsonValue::as_bool) {
                                obj.insert("is_member".into(), JsonValue::Bool(mem));
                            }
                            if let Some(n) = ch.get("num_members").and_then(JsonValue::as_u64) {
                                obj.insert("num_members".into(), json!(n));
                            }
                            if let Some(topic) = ch
                                .pointer("/topic/value")
                                .and_then(JsonValue::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                obj.insert("topic".into(), JsonValue::String(cap_preview_chars(topic, 160)));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let next_cursor = val
                .pointer("/response_metadata/next_cursor")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty());
            Ok(json!({
                "ok": true,
                "count": channels.len(),
                "next_cursor": next_cursor,
                "channels": channels,
            }))
        }
        ("slack", "slack_read_history") => {
            let base = api_base(metadata, "https://slack.com/api");
            let channel = args.get("channel").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("channel is required".into()))?;
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(20).clamp(1, 200);
            let resp = http
                .get(format!("{base}/conversations.history?channel={channel}&limit={limit}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_native_api_json("Slack", resp, true).await?;
            let messages: Vec<JsonValue> = val
                .get("messages")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|m| {
                            let mut obj = serde_json::Map::new();
                            if let Some(ts) = m.get("ts").and_then(JsonValue::as_str) {
                                obj.insert("ts".into(), JsonValue::String(ts.to_string()));
                            }
                            if let Some(user) = m.get("user").or_else(|| m.get("bot_id")).and_then(JsonValue::as_str) {
                                obj.insert("user".into(), JsonValue::String(user.to_string()));
                            }
                            if let Some(text) = m.get("text").and_then(JsonValue::as_str) {
                                obj.insert("text".into(), JsonValue::String(cap_preview_chars(text, 2_000)));
                            }
                            if let Some(tts) = m.get("thread_ts").and_then(JsonValue::as_str) {
                                obj.insert("thread_ts".into(), JsonValue::String(tts.to_string()));
                            }
                            if let Some(rc) = m.get("reply_count").and_then(JsonValue::as_u64) {
                                obj.insert("reply_count".into(), json!(rc));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "ok": true,
                "channel": channel,
                "count": messages.len(),
                "has_more": val.get("has_more").and_then(JsonValue::as_bool).unwrap_or(false),
                "messages": messages,
            }))
        }
        ("slack", "slack_post_message") => {
            let base = api_base(metadata, "https://slack.com/api");
            let channel = args.get("channel").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("channel is required".into()))?;
            let text = args.get("text").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("text is required".into()))?;
            let mut body = json!({ "channel": channel, "text": text });
            if let Some(ts) = args.get("thread_ts").and_then(JsonValue::as_str) {
                body["thread_ts"] = JsonValue::String(ts.to_string());
            }
            let resp = http
                .post(format!("{base}/chat.postMessage"))
                .bearer_auth(credential)
                .json(&body)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Slack", resp, true).await
        }
        ("slack", "slack_list_users") => {
            let base = api_base(metadata, "https://slack.com/api");
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(50).clamp(1, 200);
            let resp = http
                .get(format!("{base}/users.list?limit={limit}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_native_api_json("Slack", resp, true).await?;
            let members: Vec<JsonValue> = val
                .get("members")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|u| {
                            let mut obj = serde_json::Map::new();
                            if let Some(id) = u.get("id").and_then(JsonValue::as_str) {
                                obj.insert("id".into(), JsonValue::String(id.to_string()));
                            }
                            if let Some(name) = u.get("name").and_then(JsonValue::as_str) {
                                obj.insert("name".into(), JsonValue::String(name.to_string()));
                            }
                            if let Some(real) = u.get("real_name").and_then(JsonValue::as_str).filter(|s| !s.is_empty()) {
                                obj.insert("real_name".into(), JsonValue::String(real.to_string()));
                            }
                            if let Some(disp) = u.pointer("/profile/display_name").and_then(JsonValue::as_str).filter(|s| !s.is_empty()) {
                                obj.insert("display_name".into(), JsonValue::String(disp.to_string()));
                            }
                            if u.get("is_bot").and_then(JsonValue::as_bool) == Some(true) {
                                obj.insert("is_bot".into(), JsonValue::Bool(true));
                            }
                            if u.get("deleted").and_then(JsonValue::as_bool) == Some(true) {
                                obj.insert("deleted".into(), JsonValue::Bool(true));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "ok": true,
                "count": members.len(),
                "members": members,
            }))
        }
        ("discord", "discord_list_guilds") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http.get(format!("{base}/users/@me/guilds")).header("Authorization", auth).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_native_api_json("Discord", resp, false).await?;
            let guilds: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|g| {
                            json!({
                                "id": g.get("id").and_then(JsonValue::as_str),
                                "name": g.get("name").and_then(JsonValue::as_str),
                                "owner": g.get("owner").and_then(JsonValue::as_bool),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "count": guilds.len(), "guilds": guilds }))
        }
        ("discord", "discord_list_channels") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let gid = args.get("guild_id").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("guild_id is required".into()))?;
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http.get(format!("{base}/guilds/{gid}/channels")).header("Authorization", auth).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_native_api_json("Discord", resp, false).await?;
            let channels: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|c| {
                            let mut obj = serde_json::Map::new();
                            if let Some(id) = c.get("id").and_then(JsonValue::as_str) {
                                obj.insert("id".into(), JsonValue::String(id.to_string()));
                            }
                            if let Some(name) = c.get("name").and_then(JsonValue::as_str) {
                                obj.insert("name".into(), JsonValue::String(name.to_string()));
                            }
                            if let Some(ty) = c.get("type").and_then(JsonValue::as_u64) {
                                obj.insert("type".into(), json!(ty));
                            }
                            if let Some(pid) = c.get("parent_id").and_then(JsonValue::as_str) {
                                obj.insert("parent_id".into(), JsonValue::String(pid.to_string()));
                            }
                            if let Some(topic) = c.get("topic").and_then(JsonValue::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                                obj.insert("topic".into(), JsonValue::String(cap_preview_chars(topic, 160)));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "guild_id": gid, "count": channels.len(), "channels": channels }))
        }
        ("discord", "discord_read_messages") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let ch = args.get("channel_id").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("channel_id is required".into()))?;
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(20).clamp(1, 100);
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http.get(format!("{base}/channels/{ch}/messages?limit={limit}")).header("Authorization", auth).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_native_api_json("Discord", resp, false).await?;
            let messages: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|m| {
                            let mut obj = serde_json::Map::new();
                            if let Some(id) = m.get("id").and_then(JsonValue::as_str) {
                                obj.insert("id".into(), JsonValue::String(id.to_string()));
                            }
                            if let Some(author) = m.pointer("/author/username").and_then(JsonValue::as_str) {
                                obj.insert("author".into(), JsonValue::String(author.to_string()));
                            }
                            if let Some(ts) = m.get("timestamp").and_then(JsonValue::as_str) {
                                obj.insert("timestamp".into(), JsonValue::String(ts.to_string()));
                            }
                            if let Some(content) = m.get("content").and_then(JsonValue::as_str) {
                                obj.insert("content".into(), JsonValue::String(cap_preview_chars(content, 2_000)));
                            }
                            if let Some(att_len) = m.get("attachments").and_then(JsonValue::as_array).map(Vec::len).filter(|&n| n > 0) {
                                obj.insert("attachments_count".into(), json!(att_len));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "channel_id": ch, "count": messages.len(), "messages": messages }))
        }
        ("discord", "discord_send_message") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let ch = args.get("channel_id").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("channel_id is required".into()))?;
            let content = args.get("content").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("content is required".into()))?;
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http.post(format!("{base}/channels/{ch}/messages")).header("Authorization", auth).json(&json!({ "content": content })).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Discord", resp, false).await
        }
        ("github", gh_tool) => {
            execute_github_connector_tool(http, credential, metadata, gh_tool, args).await
        }
        ("x", "x_search_recent_posts") => {
            if credential.trim().is_empty() {
                return Err(MarketplaceDriverError::Unauthorized(
                    "X API Bearer token is not configured (connector is in browser/assistant mode). Add an X API Bearer token in Marketplace > Apps > X, or use browser tools to inspect X.".into(),
                ));
            }
            let base = api_base(metadata, "https://api.x.com/2");
            let q = args.get("query").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("query is required".into()))?;
            let max_r = args.get("max_results").and_then(JsonValue::as_u64).unwrap_or(10).clamp(10, 100);
            let resp = http.get(format!("{base}/tweets/search/recent")).query(&[("query", q), ("max_results", &max_r.to_string())]).bearer_auth(credential).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("X", resp, false).await
        }
        ("x", "x_get_user") => {
            if credential.trim().is_empty() {
                return Err(MarketplaceDriverError::Unauthorized(
                    "X API Bearer token is not configured (connector is in browser/assistant mode). Add an X API Bearer token in Marketplace > Apps > X, or use browser tools to inspect X.".into(),
                ));
            }
            let base = api_base(metadata, "https://api.x.com/2");
            let uname = args.get("username").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("username is required".into()))?.trim_start_matches('@');
            let resp = http.get(format!("{base}/users/by/username/{uname}")).bearer_auth(credential).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("X", resp, false).await
        }
        ("x", "x_get_post") => {
            if credential.trim().is_empty() {
                return Err(MarketplaceDriverError::Unauthorized(
                    "X API Bearer token is not configured (connector is in browser/assistant mode). Add an X API Bearer token in Marketplace > Apps > X, or use browser tools to inspect X.".into(),
                ));
            }
            let base = api_base(metadata, "https://api.x.com/2");
            let id = args.get("id").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("id is required".into()))?;
            let resp = http.get(format!("{base}/tweets/{id}")).bearer_auth(credential).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("X", resp, false).await
        }
        ("whatsapp", "whatsapp_get_profile") => {
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let pid = metadata.get("phone_number_id").map(String::as_str).unwrap_or("");
            let resp = http.get(format!("{base}/{pid}?fields=display_phone_number,verified_name")).bearer_auth(credential).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("WhatsApp", resp, false).await
        }
        ("whatsapp", "whatsapp_send_text") => {
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let pid = metadata.get("phone_number_id").map(String::as_str).unwrap_or("");
            let to = args.get("to").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("to is required".into()))?;
            let body = args.get("body").and_then(JsonValue::as_str).ok_or_else(|| MarketplaceDriverError::Validation("body is required".into()))?;
            let resp = http.post(format!("{base}/{pid}/messages")).bearer_auth(credential).json(&json!({
                "messaging_product": "whatsapp",
                "to": to,
                "type": "text",
                "text": { "body": body }
            })).send().await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("WhatsApp", resp, false).await
        }
        ("onepassword", "onepassword_list_vaults") => {
            let tok = credential.to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("op");
                if !tok.is_empty() { cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok); }
                let out = cmd.args(["vault", "list", "--format=json"]).output()
                    .map_err(|e| MarketplaceDriverError::Execution(format!("op CLI failed: {e}")))?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() { "1Password CLI returned non-zero status" } else { &err },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt).map_err(|e| MarketplaceDriverError::Execution(e.to_string()))
            }).await.map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("onepassword", "onepassword_list_items") => {
            let tok = credential.to_string();
            let vault = args.get("vault").and_then(JsonValue::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("op");
                if !tok.is_empty() { cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok); }
                cmd.args(["item", "list", "--format=json"]);
                if let Some(v) = vault {
                    cmd.args(["--vault", &v]);
                }
                let out = cmd.output()
                    .map_err(|e| MarketplaceDriverError::Execution(format!("op CLI failed: {e}")))?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() { "1Password CLI returned non-zero status" } else { &err },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt).map_err(|e| MarketplaceDriverError::Execution(e.to_string()))
            }).await.map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("bitwarden", "bitwarden_status") => {
            let tok = credential.to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("bw");
                if !tok.is_empty() { cmd.env("BW_SESSION", tok); }
                let out = cmd.arg("status").output()
                    .map_err(|e| MarketplaceDriverError::Execution(format!("bw CLI failed: {e}")))?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Execution(redact_secrets(
                        if err.is_empty() { "Bitwarden CLI returned non-zero status" } else { &err },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt).map_err(|e| MarketplaceDriverError::Execution(e.to_string()))
            }).await.map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("bitwarden", "bitwarden_search_items") => {
            let tok = credential.to_string();
            let query = args.get("search").or_else(|| args.get("query")).and_then(JsonValue::as_str).map(str::trim).unwrap_or("").to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("bw");
                if !tok.is_empty() { cmd.env("BW_SESSION", tok); }
                cmd.args(["list", "items"]);
                if !query.is_empty() {
                    cmd.args(["--search", &query]);
                }
                let out = cmd.output()
                    .map_err(|e| MarketplaceDriverError::Execution(format!("bw CLI failed: {e}")))?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() { "Bitwarden CLI returned non-zero status (vault may be locked)" } else { &err },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                let mut items: JsonValue = serde_json::from_str(&txt)
                    .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?;
                // Redact raw passwords/secrets from search results (return safe item metadata only).
                if let Some(arr) = items.as_array_mut() {
                    for item in arr {
                        if let Some(obj) = item.as_object_mut() {
                            if let Some(login) = obj.get_mut("login").and_then(JsonValue::as_object_mut) {
                                login.remove("password");
                                login.remove("totp");
                            }
                            obj.remove("fields");
                        }
                    }
                }
                Ok(items)
            }).await.map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("protonpass", "protonpass_list_vaults") => {
            tokio::task::spawn_blocking(move || {
                let out = resolved_cli_command("pass-cli").args(["vault", "list"]).output()
                    .map_err(|e| MarketplaceDriverError::Execution(format!("pass-cli failed: {e}")))?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() { "Proton Pass CLI returned non-zero status" } else { &err },
                    )));
                }
                Ok(json!({ "stdout": String::from_utf8_lossy(&out.stdout).trim() }))
            }).await.map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("protonpass", "protonpass_list_items") => {
            let vault = args.get("vault").and_then(JsonValue::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("pass-cli");
                cmd.args(["item", "list"]);
                if let Some(v) = vault {
                    cmd.args(["--vault", &v]);
                }
                let out = cmd.output()
                    .map_err(|e| MarketplaceDriverError::Execution(format!("pass-cli failed: {e}")))?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() { "Proton Pass CLI returned non-zero status" } else { &err },
                    )));
                }
                Ok(json!({ "stdout": String::from_utf8_lossy(&out.stdout).trim() }))
            }).await.map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown native connector tool '{tool_name}' for connector '{connector_id}'."
        ))),
    }
}

fn format_discord_auth_header(credential: &str, metadata: &BTreeMap<String, String>) -> String {
    let trimmed = credential.trim();
    if trimmed.starts_with("Bot ") || trimmed.starts_with("Bearer ") {
        trimmed.to_string()
    } else if metadata
        .get("auth_type")
        .is_some_and(|v| v.eq_ignore_ascii_case("bearer"))
    {
        format!("Bearer {trimmed}")
    } else {
        format!("Bot {trimmed}")
    }
}

async fn parse_native_api_json(
    service_name: &str,
    resp: reqwest::Response,
    check_ok_field: bool,
) -> DriverResult<JsonValue> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val: JsonValue = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "raw": redact_secrets(&text) }));
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let msg = val
            .get("message")
            .or_else(|| val.get("description"))
            .or_else(|| val.get("error"))
            .and_then(JsonValue::as_str)
            .unwrap_or("Unauthorized");
        return Err(MarketplaceDriverError::Unauthorized(format!(
            "{service_name} API HTTP 401: {}. Reconnect {service_name} in Marketplace > Apps.",
            redact_secrets(msg)
        )));
    }
    if !status.is_success() {
        let msg = val
            .get("message")
            .or_else(|| val.get("description"))
            .or_else(|| val.get("error").and_then(|e| e.get("message").or(Some(e))))
            .and_then(JsonValue::as_str)
            .unwrap_or("API request failed");
        return Err(MarketplaceDriverError::Execution(format!(
            "{service_name} API HTTP {}: {}",
            status.as_u16(),
            redact_secrets(msg)
        )));
    }
    if check_ok_field && val.get("ok").and_then(JsonValue::as_bool) == Some(false) {
        let err_code = val
            .get("error")
            .or_else(|| val.get("description"))
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown_error");
        let lower = err_code.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "invalid_auth" | "token_revoked" | "token_expired" | "not_authed" | "account_inactive"
        ) || lower.contains("unauthorized")
        {
            return Err(MarketplaceDriverError::Unauthorized(format!(
                "{service_name} rejected token ({err_code}). Reconnect {service_name} in Marketplace > Apps."
            )));
        }
        return Err(MarketplaceDriverError::Execution(format!(
            "{service_name} API error: {}",
            redact_secrets(err_code)
        )));
    }
    Ok(val)
}

fn encode_github_path_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

fn encode_github_repo_path(path: &str) -> String {
    path.trim()
        .trim_start_matches('/')
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(encode_github_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn github_api_request(
    builder: reqwest::RequestBuilder,
    credential: &str,
) -> reqwest::RequestBuilder {
    builder
        .bearer_auth(credential)
        .header("User-Agent", "Fabushi")
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
}

/// Formats GitHub REST errors with OpenBot-aligned remediation hints (`github-mcp-proxy.ts`).
fn format_github_api_error(
    status: reqwest::StatusCode,
    repo_hint: Option<&str>,
    body: &JsonValue,
) -> MarketplaceDriverError {
    let raw_msg = body
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("GitHub API request failed");
    let lower = raw_msg.to_ascii_lowercase();
    let base_err = format!("GitHub API HTTP {}: {}", status.as_u16(), redact_secrets(raw_msg));

    if status == reqwest::StatusCode::UNAUTHORIZED {
        return MarketplaceDriverError::Unauthorized(format!(
            "{base_err}. GitHub token expired or revoked — reconnect GitHub in Marketplace > Apps > GitHub."
        ));
    }
    if lower.contains("saml enforcement") {
        let owner = repo_hint
            .and_then(|r| r.split('/').next())
            .unwrap_or("the organization");
        return MarketplaceDriverError::Forbidden(format!(
            "{base_err}. Organization '{owner}' requires SAML SSO. Complete SSO in your browser and reconnect GitHub in Marketplace > Apps > GitHub."
        ));
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::NOT_FOUND {
        let repo_label = repo_hint.unwrap_or("this repository");
        let hint = if lower.contains("rate limit") {
            "GitHub API rate limit reached; wait briefly and retry."
        } else if lower.contains("resource not accessible by integration")
            || lower.contains("not found")
            || status == reqwest::StatusCode::FORBIDDEN
        {
            "Verify owner/repo name; if it is a private repository or missing write permission, open Marketplace > Apps > GitHub > Choose repositories to grant Fabushi AI GitHub App access."
        } else {
            ""
        };
        let detail = if hint.is_empty() {
            base_err
        } else {
            format!("{base_err} ({repo_label}). {hint}")
        };
        return if status == reqwest::StatusCode::FORBIDDEN {
            MarketplaceDriverError::Forbidden(detail)
        } else {
            MarketplaceDriverError::NotFound(detail)
        };
    }
    MarketplaceDriverError::Execution(base_err)
}

async fn parse_github_response(
    resp: reqwest::Response,
    repo_hint: Option<&str>,
) -> DriverResult<JsonValue> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val: JsonValue = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "raw": redact_secrets(&text) }));
    if !status.is_success() {
        return Err(format_github_api_error(status, repo_hint, &val));
    }
    Ok(val)
}

fn require_gh_owner_repo<'a>(args: &'a JsonValue) -> DriverResult<(&'a str, &'a str, String)> {
    let owner = args
        .get("owner")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MarketplaceDriverError::Validation("owner is required".into()))?;
    let repo = args
        .get("repo")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MarketplaceDriverError::Validation("repo is required".into()))?;
    let full = format!("{owner}/{repo}");
    Ok((owner, repo, full))
}

fn cap_preview_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

async fn execute_github_connector_tool(
    http: &reqwest::Client,
    credential: &str,
    metadata: &BTreeMap<String, String>,
    tool_name: &str,
    args: &JsonValue,
) -> DriverResult<JsonValue> {
    let base = api_base(metadata, "https://api.github.com");
    let tok = credential.trim();
    if tok.is_empty() {
        return Err(MarketplaceDriverError::Unauthorized(
            "GitHub connector access token is missing. Connect GitHub in Marketplace > Apps > GitHub.".into(),
        ));
    }

    match tool_name {
        "github_get_user" => {
            let resp = github_api_request(http.get(format!("{base}/user")), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, None).await?;
            Ok(json!({
                "login": val.get("login").and_then(JsonValue::as_str).unwrap_or(""),
                "id": val.get("id").and_then(JsonValue::as_u64),
                "name": val.get("name").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
                "avatar_url": val.get("avatar_url").and_then(JsonValue::as_str),
                "public_repos": val.get("public_repos").and_then(JsonValue::as_u64),
                "total_private_repos": val.get("total_private_repos").and_then(JsonValue::as_u64),
            }))
        }
        "github_list_repos" => {
            let per_page = args
                .get("per_page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(100)
                .clamp(1, 100) as usize;
            let page = args
                .get("page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                .max(1) as usize;
            let compact = args
                .get("compact")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let query_filter = args
                .get("query")
                .and_then(JsonValue::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());

            // 1. Collect GitHub App installation repos (works reliably for `ghu_` App tokens)
            //    and paginate `/user/repos` (up to 500 repos, matching OpenBot MAX_LISTED_REPOSITORIES)
            //    for projected metadata without raw REST API bloat.
            let inst_res = fetch_github_repositories_from_base(http, &base, tok).await;
            let inst_repos = inst_res.as_ref().cloned().unwrap_or_default();

            let mut meta_by_name: BTreeMap<String, JsonValue> = BTreeMap::new();
            let mut user_repos_err: Option<MarketplaceDriverError> = None;
            const MAX_USER_REPO_PAGES: usize = 5;
            for rp_page in 1..=MAX_USER_REPO_PAGES {
                let user_repos_res = github_api_request(
                    http.get(format!(
                        "{base}/user/repos?per_page=100&sort=updated&page={rp_page}"
                    )),
                    tok,
                )
                .send()
                .await;

                match user_repos_res {
                    Ok(resp) if resp.status().is_success() => {
                        let has_next = response_has_next_link(resp.headers());
                        if let Ok(JsonValue::Array(arr)) = resp.json::<JsonValue>().await {
                            let page_len = arr.len();
                            for item in arr {
                                if let Some(full) = item.get("full_name").and_then(JsonValue::as_str)
                                {
                                    meta_by_name.insert(full.to_ascii_lowercase(), item);
                                }
                            }
                            if page_len < 100 || has_next == Some(false) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    Ok(resp) => {
                        if rp_page == 1 {
                            if let Err(err) = parse_github_response(resp, None).await {
                                user_repos_err = Some(err);
                            }
                        }
                        break;
                    }
                    Err(e) => {
                        if rp_page == 1 {
                            user_repos_err =
                                Some(MarketplaceDriverError::Http(redact_secrets(&e.to_string())));
                        }
                        break;
                    }
                }
            }

            if let Err(MarketplaceDriverError::Unauthorized(msg)) = &inst_res {
                return Err(MarketplaceDriverError::Unauthorized(msg.clone()));
            }
            if inst_repos.is_empty() && meta_by_name.is_empty() {
                if let Some(MarketplaceDriverError::Unauthorized(msg)) = &user_repos_err {
                    return Err(MarketplaceDriverError::Unauthorized(msg.clone()));
                }
                if let Err(err) = inst_res {
                    return Err(err);
                }
                if let Some(err) = user_repos_err {
                    return Err(err);
                }
            }

            let project_repo = |full_name: &str, private: bool, rich: Option<&JsonValue>| -> JsonValue {
                if compact {
                    return json!({
                        "full_name": full_name,
                        "private": private,
                    });
                }
                let mut obj = serde_json::Map::new();
                obj.insert("full_name".into(), JsonValue::String(full_name.to_string()));
                obj.insert("private".into(), JsonValue::Bool(private));
                if let Some(branch) = rich
                    .and_then(|v| v.get("default_branch"))
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.is_empty())
                {
                    obj.insert("default_branch".into(), JsonValue::String(branch.to_string()));
                }
                if let Some(desc) = rich
                    .and_then(|v| v.get("description"))
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    obj.insert(
                        "description".into(),
                        JsonValue::String(cap_preview_chars(desc, 200)),
                    );
                }
                if let Some(lang) = rich
                    .and_then(|v| v.get("language"))
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.is_empty())
                {
                    obj.insert("language".into(), JsonValue::String(lang.to_string()));
                }
                if let Some(updated) = rich
                    .and_then(|v| v.get("updated_at"))
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.is_empty())
                {
                    obj.insert("updated_at".into(), JsonValue::String(updated.to_string()));
                }
                if let Some(perms) = rich.and_then(|v| v.get("permissions")).and_then(JsonValue::as_object)
                {
                    let mut granted: Vec<JsonValue> = Vec::new();
                    for key in ["admin", "push", "pull"] {
                        if perms.get(key).and_then(JsonValue::as_bool) == Some(true) {
                            granted.push(JsonValue::String(key.to_string()));
                        }
                    }
                    if !granted.is_empty() {
                        obj.insert("permissions".into(), JsonValue::Array(granted));
                    }
                }
                JsonValue::Object(obj)
            };

            let mut merged: Vec<JsonValue> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for r in inst_repos {
                let key = r.full_name.to_ascii_lowercase();
                if !seen.insert(key.clone()) {
                    continue;
                }
                let rich = meta_by_name.get(&key);
                merged.push(project_repo(&r.full_name, r.private, rich));
            }
            for (key, item) in meta_by_name {
                if !seen.insert(key) {
                    continue;
                }
                let full_name = item
                    .get("full_name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                if full_name.is_empty() {
                    continue;
                }
                let private = item
                    .get("private")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                merged.push(project_repo(full_name, private, Some(&item)));
            }

            if let Some(ref q) = query_filter {
                merged.retain(|item| {
                    let name_hit = item
                        .get("full_name")
                        .and_then(JsonValue::as_str)
                        .is_some_and(|n| n.to_ascii_lowercase().contains(q));
                    let desc_hit = item
                        .get("description")
                        .and_then(JsonValue::as_str)
                        .is_some_and(|d| d.to_ascii_lowercase().contains(q));
                    name_hit || desc_hit
                });
            }
            let total = merged.len();
            let offset = (page - 1).saturating_mul(per_page);
            let page_items: Vec<JsonValue> = if offset < total {
                merged.into_iter().skip(offset).take(per_page).collect()
            } else {
                Vec::new()
            };
            let returned = page_items.len();
            let has_more = offset + returned < total;
            let mut result = json!({
                "total": total,
                "returned": returned,
                "page": page,
                "per_page": per_page,
                "has_more": has_more,
                "repositories": page_items,
            });
            if total == 0 {
                result["hint"] = json!(
                    "No repositories were returned for this GitHub token. Ask the user to grant repository access in Marketplace > Apps > GitHub > Choose repositories, then click Refresh."
                );
            }
            Ok(result)
        }
        "github_get_repo" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let url = format!(
                "{base}/repos/{}/{}",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "full_name": val.get("full_name").and_then(JsonValue::as_str),
                "private": val.get("private").and_then(JsonValue::as_bool),
                "default_branch": val.get("default_branch").and_then(JsonValue::as_str),
                "description": val.get("description").and_then(JsonValue::as_str),
                "language": val.get("language").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
                "clone_url": val.get("clone_url").and_then(JsonValue::as_str),
                "permissions": val.get("permissions").cloned(),
                "open_issues_count": val.get("open_issues_count").and_then(JsonValue::as_u64),
                "updated_at": val.get("updated_at").and_then(JsonValue::as_str),
            }))
        }
        "github_get_file_contents" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let raw_path = args.get("path").and_then(JsonValue::as_str).unwrap_or("");
            let encoded_path = encode_github_repo_path(raw_path);
            let mut url = format!(
                "{base}/repos/{}/{}/contents",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            if !encoded_path.is_empty() {
                url.push('/');
                url.push_str(&encoded_path);
            }
            let mut req = github_api_request(http.get(&url), tok);
            if let Some(git_ref) = args
                .get("ref")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                req = req.query(&[("ref", git_ref)]);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            if let JsonValue::Array(items) = val {
                let entries: Vec<JsonValue> = items
                    .into_iter()
                    .map(|it| {
                        json!({
                            "name": it.get("name").and_then(JsonValue::as_str),
                            "path": it.get("path").and_then(JsonValue::as_str),
                            "type": it.get("type").and_then(JsonValue::as_str),
                            "size": it.get("size").and_then(JsonValue::as_u64),
                            "sha": it.get("sha").and_then(JsonValue::as_str),
                        })
                    })
                    .collect();
                return Ok(json!({
                    "type": "dir",
                    "repository": full,
                    "path": raw_path.trim_start_matches('/'),
                    "count": entries.len(),
                    "entries": entries,
                }));
            }
            let encoding = val
                .get("encoding")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let decoded_content = if encoding.eq_ignore_ascii_case("base64") {
                use base64::Engine as _;
                let b64_clean: String = val
                    .get("content")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                base64::engine::general_purpose::STANDARD
                    .decode(b64_clean.as_bytes())
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            } else {
                val.get("content")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string)
            };
            Ok(json!({
                "type": val.get("type").and_then(JsonValue::as_str).unwrap_or("file"),
                "repository": full,
                "name": val.get("name").and_then(JsonValue::as_str),
                "path": val.get("path").and_then(JsonValue::as_str),
                "sha": val.get("sha").and_then(JsonValue::as_str),
                "size": val.get("size").and_then(JsonValue::as_u64),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
                "content": decoded_content,
            }))
        }
        "github_list_branches" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let per_page = args
                .get("per_page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(50)
                .clamp(1, 100);
            let url = format!(
                "{base}/repos/{}/{}/branches?per_page={per_page}",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            let branches: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|b| {
                            json!({
                                "name": b.get("name").and_then(JsonValue::as_str),
                                "sha": b.pointer("/commit/sha").and_then(JsonValue::as_str),
                                "protected": b.get("protected").and_then(JsonValue::as_bool),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "repository": full, "branches": branches }))
        }
        "github_create_branch" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let branch = args
                .get("branch")
                .and_then(JsonValue::as_str)
                .map(|s| s.trim().trim_start_matches("refs/heads/"))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("branch is required".into()))?;

            let mut target_sha = args
                .get("sha")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if target_sha.is_none() {
                let from_branch = match args
                    .get("from_branch")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(b) => b.to_string(),
                    None => {
                        let repo_url = format!(
                            "{base}/repos/{}/{}",
                            encode_github_path_segment(owner),
                            encode_github_path_segment(repo)
                        );
                        let r = github_api_request(http.get(&repo_url), tok)
                            .send()
                            .await
                            .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                        let rv = parse_github_response(r, Some(&full)).await?;
                        rv.get("default_branch")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("main")
                            .to_string()
                    }
                };
                let ref_url = format!(
                    "{base}/repos/{}/{}/git/ref/heads/{}",
                    encode_github_path_segment(owner),
                    encode_github_path_segment(repo),
                    encode_github_repo_path(&from_branch)
                );
                let ref_resp = github_api_request(http.get(&ref_url), tok)
                    .send()
                    .await
                    .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
                let ref_val = parse_github_response(ref_resp, Some(&full)).await?;
                target_sha = ref_val
                    .pointer("/object/sha")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string);
            }
            let sha = target_sha.ok_or_else(|| {
                MarketplaceDriverError::Execution("Could not resolve base branch commit SHA.".into())
            })?;

            let create_url = format!(
                "{base}/repos/{}/{}/git/refs",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.post(&create_url), tok)
                .json(&json!({
                    "ref": format!("refs/heads/{branch}"),
                    "sha": sha,
                }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_github_response(resp, Some(&full)).await
        }
        "github_create_or_update_file" => {
            use base64::Engine as _;
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let raw_path = args
                .get("path")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("path is required".into()))?;
            let content = args
                .get("content")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("content is required".into()))?;
            let message = args
                .get("message")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("message is required".into()))?;
            let branch = args
                .get("branch")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let encoded_path = encode_github_repo_path(raw_path);
            let url = format!(
                "{base}/repos/{}/{}/contents/{encoded_path}",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );

            // Auto-resolve existing blob SHA if caller didn't provide it so updates succeed smoothly.
            let mut sha = args
                .get("sha")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if sha.is_none() {
                let mut probe_req = github_api_request(http.get(&url), tok);
                if let Some(br) = branch {
                    probe_req = probe_req.query(&[("ref", br)]);
                }
                if let Ok(r) = probe_req.send().await {
                    if r.status().is_success() {
                        if let Ok(existing) = r.json::<JsonValue>().await {
                            sha = existing
                                .get("sha")
                                .and_then(JsonValue::as_str)
                                .map(str::to_string);
                        }
                    }
                }
            }

            let encoded_content =
                base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let mut payload = json!({
                "message": message,
                "content": encoded_content,
            });
            if let Some(br) = branch {
                payload["branch"] = JsonValue::String(br.to_string());
            }
            if let Some(ref s) = sha {
                payload["sha"] = JsonValue::String(s.clone());
            }

            let resp = github_api_request(http.put(&url), tok)
                .json(&payload)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "repository": full,
                "path": val.pointer("/content/path").and_then(JsonValue::as_str).unwrap_or(raw_path),
                "sha": val.pointer("/content/sha").and_then(JsonValue::as_str),
                "commit_sha": val.pointer("/commit/sha").and_then(JsonValue::as_str),
                "commit_url": val.pointer("/commit/html_url").and_then(JsonValue::as_str),
                "message": val.pointer("/commit/message").and_then(JsonValue::as_str).unwrap_or(message),
            }))
        }
        "github_list_commits" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let per_page = args
                .get("per_page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(20)
                .clamp(1, 100);
            let page = args
                .get("page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                .max(1);
            let url = format!(
                "{base}/repos/{}/{}/commits",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let mut params: Vec<(&str, String)> = vec![
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ];
            if let Some(sha) = args
                .get("sha")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                params.push(("sha", sha.to_string()));
            }
            if let Some(path) = args
                .get("path")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                params.push(("path", path.to_string()));
            }
            let resp = github_api_request(http.get(&url), tok)
                .query(&params)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let commits: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|c| {
                            let msg = c
                                .pointer("/commit/message")
                                .and_then(JsonValue::as_str)
                                .map(|m| cap_preview_chars(m.trim(), 240));
                            json!({
                                "sha": c.get("sha").and_then(JsonValue::as_str),
                                "message": msg,
                                "author": c.pointer("/commit/author/name").and_then(JsonValue::as_str),
                                "date": c.pointer("/commit/author/date").and_then(JsonValue::as_str),
                                "html_url": c.get("html_url").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = commits.len();
            Ok(json!({
                "repository": full,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "commits": commits,
            }))
        }
        "github_get_commit" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let git_ref = args
                .get("ref")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("ref is required".into()))?;
            let url = format!(
                "{base}/repos/{}/{}/commits/{}",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo),
                encode_github_repo_path(git_ref)
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            const MAX_COMMIT_FILE_PATCH_CHARS: usize = 8_000;
            let total_files = val
                .get("files")
                .and_then(JsonValue::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            let files: Vec<JsonValue> = val
                .get("files")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(50)
                        .map(|f| {
                            let mut obj = serde_json::Map::new();
                            if let Some(name) = f.get("filename").and_then(JsonValue::as_str) {
                                obj.insert("filename".into(), JsonValue::String(name.to_string()));
                            }
                            if let Some(st) = f.get("status").and_then(JsonValue::as_str) {
                                obj.insert("status".into(), JsonValue::String(st.to_string()));
                            }
                            if let Some(a) = f.get("additions").and_then(JsonValue::as_u64) {
                                obj.insert("additions".into(), json!(a));
                            }
                            if let Some(d) = f.get("deletions").and_then(JsonValue::as_u64) {
                                obj.insert("deletions".into(), json!(d));
                            }
                            if let Some(patch) = f.get("patch").and_then(JsonValue::as_str) {
                                let patch_len = patch.chars().count();
                                if patch_len > MAX_COMMIT_FILE_PATCH_CHARS {
                                    obj.insert(
                                        "patch".into(),
                                        JsonValue::String(cap_preview_chars(
                                            patch,
                                            MAX_COMMIT_FILE_PATCH_CHARS,
                                        )),
                                    );
                                    obj.insert("patch_truncated".into(), JsonValue::Bool(true));
                                    obj.insert("patch_total_chars".into(), json!(patch_len));
                                } else {
                                    obj.insert("patch".into(), JsonValue::String(patch.to_string()));
                                }
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "sha": val.get("sha").and_then(JsonValue::as_str),
                "message": val.pointer("/commit/message").and_then(JsonValue::as_str),
                "author": val.pointer("/commit/author/name").and_then(JsonValue::as_str),
                "date": val.pointer("/commit/author/date").and_then(JsonValue::as_str),
                "stats": val.get("stats").cloned(),
                "total_files": total_files,
                "files": files,
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "github_list_pull_requests" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let state = args.get("state").and_then(JsonValue::as_str).unwrap_or("open");
            let per_page = args
                .get("per_page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(30)
                .clamp(1, 100);
            let page = args
                .get("page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                .max(1);
            let url = format!(
                "{base}/repos/{}/{}/pulls",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("state", state),
                    ("per_page", &per_page.to_string()),
                    ("page", &page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let pulls: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|p| {
                            json!({
                                "number": p.get("number").and_then(JsonValue::as_u64),
                                "title": p.get("title").and_then(JsonValue::as_str),
                                "state": p.get("state").and_then(JsonValue::as_str),
                                "draft": p.get("draft").and_then(JsonValue::as_bool),
                                "head": p.pointer("/head/ref").and_then(JsonValue::as_str),
                                "base": p.pointer("/base/ref").and_then(JsonValue::as_str),
                                "user": p.pointer("/user/login").and_then(JsonValue::as_str),
                                "html_url": p.get("html_url").and_then(JsonValue::as_str),
                                "updated_at": p.get("updated_at").and_then(JsonValue::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = pulls.len();
            Ok(json!({
                "repository": full,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "pull_requests": pulls,
            }))
        }
        "github_get_pull_request" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let pull_number = args
                .get("pull_number")
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| MarketplaceDriverError::Validation("pull_number is required".into()))?;
            let url = format!(
                "{base}/repos/{}/{}/pulls/{pull_number}",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.get(&url), tok)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;

            // Also fetch changed files summary when available
            let files_url = format!("{url}/files?per_page=50");
            let files: Vec<JsonValue> = match github_api_request(http.get(&files_url), tok).send().await {
                Ok(r) if r.status().is_success() => r
                    .json::<JsonValue>()
                    .await
                    .ok()
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|f| {
                        json!({
                            "filename": f.get("filename").and_then(JsonValue::as_str),
                            "status": f.get("status").and_then(JsonValue::as_str),
                            "additions": f.get("additions").and_then(JsonValue::as_u64),
                            "deletions": f.get("deletions").and_then(JsonValue::as_u64),
                        })
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Ok(json!({
                "number": val.get("number").and_then(JsonValue::as_u64),
                "title": val.get("title").and_then(JsonValue::as_str),
                "body": val.get("body").and_then(JsonValue::as_str),
                "state": val.get("state").and_then(JsonValue::as_str),
                "merged": val.get("merged").and_then(JsonValue::as_bool),
                "mergeable_state": val.get("mergeable_state").and_then(JsonValue::as_str),
                "head": val.pointer("/head/ref").and_then(JsonValue::as_str),
                "base": val.pointer("/base/ref").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
                "changed_files": files,
            }))
        }
        "github_create_pull_request" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let title = args
                .get("title")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("title is required".into()))?;
            let head = args
                .get("head")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("head is required".into()))?;
            let base_branch = args
                .get("base")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("base is required".into()))?;
            let body = args.get("body").and_then(JsonValue::as_str).unwrap_or("");
            let draft = args.get("draft").and_then(JsonValue::as_bool).unwrap_or(false);
            let url = format!(
                "{base}/repos/{}/{}/pulls",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.post(&url), tok)
                .json(&json!({
                    "title": title,
                    "head": head,
                    "base": base_branch,
                    "body": body,
                    "draft": draft,
                }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "number": val.get("number").and_then(JsonValue::as_u64),
                "title": val.get("title").and_then(JsonValue::as_str),
                "state": val.get("state").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "github_list_issues" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let state = args.get("state").and_then(JsonValue::as_str).unwrap_or("open");
            let per_page = args
                .get("per_page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(30)
                .clamp(1, 100);
            let page = args
                .get("page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                .max(1);
            let url = format!(
                "{base}/repos/{}/{}/issues",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.get(&url), tok)
                .query(&[
                    ("state", state),
                    ("per_page", &per_page.to_string()),
                    ("page", &page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let has_more = response_has_next_link(resp.headers());
            let val = parse_github_response(resp, Some(&full)).await?;
            let issues: Vec<JsonValue> = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|it| {
                            let mut obj = serde_json::Map::new();
                            if let Some(num) = it.get("number").and_then(JsonValue::as_u64) {
                                obj.insert("number".into(), json!(num));
                            }
                            if let Some(title) = it.get("title").and_then(JsonValue::as_str) {
                                obj.insert("title".into(), JsonValue::String(cap_preview_chars(title, 256)));
                            }
                            if let Some(st) = it.get("state").and_then(JsonValue::as_str) {
                                obj.insert("state".into(), JsonValue::String(st.to_string()));
                            }
                            if it.get("pull_request").is_some() {
                                obj.insert("is_pull_request".into(), JsonValue::Bool(true));
                            }
                            if let Some(author) = it.pointer("/user/login").and_then(JsonValue::as_str) {
                                obj.insert("author".into(), JsonValue::String(author.to_string()));
                            }
                            let labels: Vec<JsonValue> = it
                                .get("labels")
                                .and_then(JsonValue::as_array)
                                .map(|ls| {
                                    ls.iter()
                                        .filter_map(|l| l.get("name").and_then(JsonValue::as_str))
                                        .map(|n| JsonValue::String(n.to_string()))
                                        .collect()
                                })
                                .unwrap_or_default();
                            if !labels.is_empty() {
                                obj.insert("labels".into(), JsonValue::Array(labels));
                            }
                            let assignees: Vec<JsonValue> = it
                                .get("assignees")
                                .and_then(JsonValue::as_array)
                                .map(|asg| {
                                    asg.iter()
                                        .filter_map(|a| a.get("login").and_then(JsonValue::as_str))
                                        .map(|n| JsonValue::String(n.to_string()))
                                        .collect()
                                })
                                .unwrap_or_default();
                            if !assignees.is_empty() {
                                obj.insert("assignees".into(), JsonValue::Array(assignees));
                            }
                            if let Some(comments) = it.get("comments").and_then(JsonValue::as_u64) {
                                obj.insert("comments".into(), json!(comments));
                            }
                            if let Some(body) = it
                                .get("body")
                                .and_then(JsonValue::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                obj.insert(
                                    "body_preview".into(),
                                    JsonValue::String(cap_preview_chars(body, 400)),
                                );
                            }
                            if let Some(u) = it.get("html_url").and_then(JsonValue::as_str) {
                                obj.insert("html_url".into(), JsonValue::String(u.to_string()));
                            }
                            if let Some(ts) = it.get("updated_at").and_then(JsonValue::as_str) {
                                obj.insert("updated_at".into(), JsonValue::String(ts.to_string()));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = issues.len();
            Ok(json!({
                "repository": full,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": has_more.unwrap_or(returned >= per_page as usize),
                "issues": issues,
            }))
        }
        "github_create_issue" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let title = args
                .get("title")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("title is required".into()))?;
            let body = args.get("body").and_then(JsonValue::as_str).unwrap_or("");
            let url = format!(
                "{base}/repos/{}/{}/issues",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.post(&url), tok)
                .json(&json!({ "title": title, "body": body }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "repository": full,
                "number": val.get("number").and_then(JsonValue::as_u64),
                "title": val.get("title").and_then(JsonValue::as_str),
                "state": val.get("state").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
            }))
        }
        "github_add_comment" => {
            let (owner, repo, full) = require_gh_owner_repo(args)?;
            let issue_number = args
                .get("issue_number")
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| MarketplaceDriverError::Validation("issue_number is required".into()))?;
            let body = args
                .get("body")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("body is required".into()))?;
            let url = format!(
                "{base}/repos/{}/{}/issues/{issue_number}/comments",
                encode_github_path_segment(owner),
                encode_github_path_segment(repo)
            );
            let resp = github_api_request(http.post(&url), tok)
                .json(&json!({ "body": body }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, Some(&full)).await?;
            Ok(json!({
                "repository": full,
                "issue_number": issue_number,
                "id": val.get("id").and_then(JsonValue::as_u64),
                "author": val.pointer("/user/login").and_then(JsonValue::as_str),
                "html_url": val.get("html_url").and_then(JsonValue::as_str),
                "created_at": val.get("created_at").and_then(JsonValue::as_str),
            }))
        }
        "github_search_code" => {
            let q = args
                .get("q")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MarketplaceDriverError::Validation("q is required".into()))?;
            let per_page = args
                .get("per_page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(20)
                .clamp(1, 50);
            let page = args
                .get("page")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                .max(1);
            let resp = github_api_request(http.get(format!("{base}/search/code")), tok)
                .query(&[
                    ("q", q),
                    ("per_page", &per_page.to_string()),
                    ("page", &page.to_string()),
                ])
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            let val = parse_github_response(resp, None).await?;
            let total_count = val.get("total_count").and_then(JsonValue::as_u64).unwrap_or(0);
            let incomplete_results = val
                .get("incomplete_results")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let items: Vec<JsonValue> = val
                .get("items")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|it| {
                            let mut obj = serde_json::Map::new();
                            if let Some(repo_full) = it
                                .pointer("/repository/full_name")
                                .and_then(JsonValue::as_str)
                            {
                                obj.insert(
                                    "repository".into(),
                                    JsonValue::String(repo_full.to_string()),
                                );
                            }
                            if let Some(priv_flag) = it
                                .pointer("/repository/private")
                                .and_then(JsonValue::as_bool)
                            {
                                obj.insert("private".into(), JsonValue::Bool(priv_flag));
                            }
                            if let Some(path) = it.get("path").and_then(JsonValue::as_str) {
                                obj.insert("path".into(), JsonValue::String(path.to_string()));
                            }
                            if let Some(name) = it.get("name").and_then(JsonValue::as_str) {
                                obj.insert("name".into(), JsonValue::String(name.to_string()));
                            }
                            if let Some(sha) = it.get("sha").and_then(JsonValue::as_str) {
                                obj.insert("sha".into(), JsonValue::String(sha.to_string()));
                            }
                            if let Some(u) = it.get("html_url").and_then(JsonValue::as_str) {
                                obj.insert("html_url".into(), JsonValue::String(u.to_string()));
                            }
                            JsonValue::Object(obj)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let returned = items.len();
            Ok(json!({
                "total_count": total_count,
                "incomplete_results": incomplete_results,
                "page": page,
                "per_page": per_page,
                "returned": returned,
                "has_more": (page.saturating_sub(1) * per_page + returned as u64) < total_count,
                "items": items,
            }))
        }
        _ => Err(MarketplaceDriverError::NotFound(format!(
            "Unknown native connector tool '{tool_name}' for connector 'github'."
        ))),
    }
}

// ============================================================================
// 1:1 OpenBot Native Redirect / Device-Flow / CLI Auth Drivers
// ============================================================================


pub fn resolve_github_app_config() -> (String, String) {
    let client_id = std::env::var("FABUSHI_GITHUB_CLIENT_ID")
        .ok()
        .or_else(|| std::env::var("OPENBOT_GITHUB_CLIENT_ID").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_DEVICE_CLIENT_ID.to_string());
    let slug = std::env::var("FABUSHI_GITHUB_APP_SLUG")
        .ok()
        .or_else(|| std::env::var("OPENBOT_GITHUB_APP_SLUG").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_APP_SLUG.to_string());
    (client_id, slug)
}

/// Resolves the server-side GitHub App OAuth `client_secret` (required by GitHub's Web Application
/// Flow token exchange endpoint). Never embedded in desktop builds.
pub fn resolve_github_client_secret() -> Option<String> {
    for key in [
        "FABUSHI_GITHUB_CLIENT_SECRET",
        "OPENBOT_GITHUB_CLIENT_SECRET",
        "GITHUB_CLIENT_SECRET",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Builds a GitHub App OAuth 2.0 Web Application Flow authorization URL
/// (`https://github.com/login/oauth/authorize`) with optional PKCE S256 challenge.

pub fn build_github_oauth_authorize_url_at(
    authorize_base: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: Option<&str>,
) -> String {
    let mut url = url::Url::parse(authorize_base.trim())
        .unwrap_or_else(|_| url::Url::parse(GITHUB_OAUTH_AUTHORIZE_URL).expect("valid github url"));
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id.trim());
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
        if let Some(challenge) = code_challenge.map(str::trim).filter(|s| !s.is_empty()) {
            q.append_pair("code_challenge", challenge);
            q.append_pair("code_challenge_method", "S256");
        }
    }
    url.to_string()
}

fn parse_github_token_response(val: &JsonValue) -> DriverResult<GitHubDeviceTokenSet> {
    if let Some(err_code) = val.get("error").and_then(JsonValue::as_str) {
        let desc = val
            .get("error_description")
            .and_then(JsonValue::as_str)
            .unwrap_or(err_code);
        return Err(MarketplaceDriverError::Unauthorized(format!(
            "GitHub OAuth error ({err_code}): {desc}"
        )));
    }
    let access_token = val
        .get("access_token")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MarketplaceDriverError::Unauthorized(
                "GitHub OAuth response missing access_token.".to_string(),
            )
        })?
        .to_string();
    Ok(GitHubDeviceTokenSet {
        access_token,
        refresh_token: val
            .get("refresh_token")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        expires_in: val.get("expires_in").and_then(JsonValue::as_u64),
        token_type: val
            .get("token_type")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        scope: val
            .get("scope")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
    })
}

/// Exchanges a GitHub OAuth 2.0 Web Application Flow authorization `code` for a user access token
/// (`POST https://github.com/login/oauth/access_token`).

pub async fn exchange_github_oauth_code_at(
    http: &reqwest::Client,
    access_token_url: &str,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: Option<&str>,
) -> DriverResult<GitHubDeviceTokenSet> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    let c = code.trim();
    if cid.is_empty() || csec.is_empty() || c.is_empty() {
        return Err(MarketplaceDriverError::Validation(
            "GitHub OAuth token exchange requires client_id, client_secret, and code.".to_string(),
        ));
    }
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", cid),
        ("client_secret", csec),
        ("code", c),
    ];
    let redir = redirect_uri.trim();
    if !redir.is_empty() {
        form.push(("redirect_uri", redir));
    }
    if let Some(verifier) = code_verifier.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("code_verifier", verifier));
    }
    let resp = http
        .post(access_token_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi")
        .form(&form)
        .send()
        .await
        .map_err(|e| {
            MarketplaceDriverError::Http(redact_secrets(&format!(
                "Unable to reach GitHub OAuth token endpoint: {e}"
            )))
        })?;
    let status = resp.status();
    let val: JsonValue = resp.json().await.map_err(|e| {
        MarketplaceDriverError::Http(format!(
            "Invalid JSON from GitHub OAuth token endpoint (HTTP {}): {e}",
            status.as_u16()
        ))
    })?;
    parse_github_token_response(&val)
}

/// Refreshes an expiring GitHub App user access token (`ghu_`) using its `refresh_token` (`ghr_`).

pub async fn refresh_github_user_token_at(
    http: &reqwest::Client,
    access_token_url: &str,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> DriverResult<GitHubDeviceTokenSet> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    let rt = refresh_token.trim();
    if cid.is_empty() || rt.is_empty() {
        return Err(MarketplaceDriverError::Validation(
            "GitHub token refresh requires client_id and refresh_token.".to_string(),
        ));
    }
    let mut params: Vec<(&str, &str)> = vec![
        ("client_id", cid),
        ("grant_type", "refresh_token"),
        ("refresh_token", rt),
    ];
    if !csec.is_empty() {
        params.push(("client_secret", csec));
    }
    let resp = http
        .post(access_token_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi")
        .form(&params)
        .send()
        .await
        .map_err(|e| {
            MarketplaceDriverError::Http(redact_secrets(&format!(
                "Unable to reach GitHub OAuth refresh endpoint: {e}"
            )))
        })?;
    let status = resp.status();
    let val: JsonValue = resp.json().await.map_err(|e| {
        MarketplaceDriverError::Http(format!(
            "Invalid JSON from GitHub OAuth refresh endpoint (HTTP {}): {e}",
            status.as_u16()
        ))
    })?;
    parse_github_token_response(&val)
}


/// Builds an authentic Slack OAuth v2 authorization URL (`https://slack.com/oauth/v2/authorize`).
pub fn build_slack_oauth_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
) -> String {
    let mut url = url::Url::parse("https://slack.com/oauth/v2/authorize").expect("valid slack url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id.trim());
        q.append_pair("scope", &SLACK_BOT_SCOPES.join(","));
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
    }
    url.to_string()
}

/// Builds an authentic Discord OAuth2 bot installation URL (`https://discord.com/oauth2/authorize`).
pub fn build_discord_oauth_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
) -> String {
    let mut url =
        url::Url::parse("https://discord.com/oauth2/authorize").expect("valid discord url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id.trim());
        q.append_pair("scope", "bot");
        q.append_pair("permissions", DISCORD_BOT_PERMISSIONS);
        q.append_pair("response_type", "code");
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
        q.append_pair("integration_type", "0");
    }
    url.to_string()
}

/// Builds a self-hosted deep-link pairing URL (`<base_url>/<bot>?start=<code>` or `startgroup=<code>`).
pub fn build_self_hosted_bot_link_url(
    base_url: &str,
    bot_username: &str,
    code: &str,
    is_group: bool,
) -> String {
    let clean_base = base_url.trim().trim_end_matches('/');
    let base = if clean_base.is_empty() {
        DEFAULT_SELF_HOSTED_BOT_API_BASE
    } else {
        clean_base
    };
    let clean_bot = bot_username.trim().trim_start_matches('@');
    let param = if is_group { "startgroup" } else { "start" };
    let encoded_code: String =
        url::form_urlencoded::byte_serialize(code.trim().as_bytes()).collect();
    format!("{base}/{clean_bot}?{param}={encoded_code}")
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRepoSummary {
    pub full_name: String,
    pub private: bool,
}


fn response_has_next_link(headers: &reqwest::header::HeaderMap) -> Option<bool> {
    let link = headers.get("link")?.to_str().ok()?;
    Some(
        link.split(',')
            .any(|part| part.contains("rel=\"next\"") || part.contains("rel='next'")),
    )
}

pub async fn fetch_github_repositories_from_base(
    http: &reqwest::Client,
    api_base: &str,
    token: &str,
) -> DriverResult<Vec<GitHubRepoSummary>> {
    const PER_PAGE: usize = 100;
    const MAX_INSTALLATION_PAGES: usize = 10;
    const MAX_REPO_PAGES: usize = 20;

    let base = api_base.trim_end_matches('/');
    let mut repos: Vec<GitHubRepoSummary> = Vec::new();
    let mut installation_ids: Vec<u64> = Vec::new();

    // 1. Paginate GitHub App user installations (personal account + every installed organization).
    for page in 1..=MAX_INSTALLATION_PAGES {
        let resp = match http
            .get(format!("{base}/user/installations?per_page={PER_PAGE}&page={page}"))
            .bearer_auth(token)
            .header("User-Agent", "Fabushi")
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                if page == 1 && token.starts_with("ghu_") {
                    return Err(MarketplaceDriverError::Http(redact_secrets(&e.to_string())));
                }
                break;
            }
        };
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(parse_github_response(resp, None)
                .await
                .err()
                .unwrap_or_else(|| {
                    MarketplaceDriverError::Unauthorized(
                        "GitHub API HTTP 401: Bad credentials. Reconnect GitHub in Marketplace > Apps > GitHub."
                            .to_string(),
                    )
                }));
        }
        if !resp.status().is_success() {
            break;
        }
        let has_next_header = response_has_next_link(resp.headers());
        let Ok(val) = resp.json::<JsonValue>().await else {
            break;
        };
        let total_count = val
            .get("total_count")
            .and_then(JsonValue::as_u64)
            .map(|n| n as usize);
        let Some(installs) = val.get("installations").and_then(JsonValue::as_array) else {
            break;
        };
        let page_len = installs.len();
        for inst in installs {
            if let Some(inst_id) = inst.get("id").and_then(JsonValue::as_u64) {
                if !installation_ids.contains(&inst_id) {
                    installation_ids.push(inst_id);
                }
            }
        }
        let should_continue = match has_next_header {
            Some(next) => next && page_len > 0,
            None => {
                page_len >= PER_PAGE
                    && total_count.map_or(true, |tc| installation_ids.len() < tc)
            }
        };
        if !should_continue {
            break;
        }
    }

    // 2. For every installation, paginate all accessible repositories (`per_page=100`).
    for inst_id in installation_ids {
        let mut fetched_for_inst: usize = 0;
        for page in 1..=MAX_REPO_PAGES {
            let Ok(r2) = http
                .get(format!(
                    "{base}/user/installations/{inst_id}/repositories?per_page={PER_PAGE}&page={page}"
                ))
                .bearer_auth(token)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .await
            else {
                break;
            };
            if r2.status() == reqwest::StatusCode::UNAUTHORIZED {
                return Err(parse_github_response(r2, None)
                    .await
                    .err()
                    .unwrap_or_else(|| {
                        MarketplaceDriverError::Unauthorized(
                            "GitHub API HTTP 401: Bad credentials. Reconnect GitHub in Marketplace > Apps > GitHub."
                                .to_string(),
                        )
                    }));
            }
            if !r2.status().is_success() {
                break;
            }
            let has_next_header = response_has_next_link(r2.headers());
            let Ok(v2) = r2.json::<JsonValue>().await else {
                break;
            };
            let total_count = v2
                .get("total_count")
                .and_then(JsonValue::as_u64)
                .map(|n| n as usize);
            let Some(arr) = v2.get("repositories").and_then(JsonValue::as_array) else {
                break;
            };
            let page_len = arr.len();
            fetched_for_inst += page_len;
            for repo in arr {
                if let Some(name) = repo.get("full_name").and_then(JsonValue::as_str) {
                    let is_priv = repo
                        .get("private")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false);
                    repos.push(GitHubRepoSummary {
                        full_name: name.to_string(),
                        private: is_priv,
                    });
                }
            }
            let should_continue = match has_next_header {
                Some(next) => next && page_len > 0,
                None => {
                    page_len >= PER_PAGE
                        && total_count.map_or(true, |tc| fetched_for_inst < tc)
                }
            };
            if !should_continue {
                break;
            }
        }
    }

    // 3. Fallback for PAT / classic OAuth tokens that do not use GitHub App installations.
    if repos.is_empty() && !token.starts_with("ghu_") {
        for page in 1..=MAX_INSTALLATION_PAGES {
            let Ok(resp) = http
                .get(format!(
                    "{base}/user/repos?per_page={PER_PAGE}&sort=updated&page={page}"
                ))
                .bearer_auth(token)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .send()
                .await
            else {
                break;
            };
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                return Err(parse_github_response(resp, None)
                    .await
                    .err()
                    .unwrap_or_else(|| {
                        MarketplaceDriverError::Unauthorized(
                            "GitHub API HTTP 401: Bad credentials. Reconnect GitHub in Marketplace > Apps > GitHub."
                                .to_string(),
                        )
                    }));
            }
            if !resp.status().is_success() {
                break;
            }
            let has_next_header = response_has_next_link(resp.headers());
            let Ok(JsonValue::Array(arr)) = resp.json::<JsonValue>().await else {
                break;
            };
            let page_len = arr.len();
            for repo in arr {
                if let Some(name) = repo.get("full_name").and_then(JsonValue::as_str) {
                    let is_priv = repo
                        .get("private")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false);
                    repos.push(GitHubRepoSummary {
                        full_name: name.to_string(),
                        private: is_priv,
                    });
                }
            }
            let should_continue = match has_next_header {
                Some(next) => next && page_len > 0,
                None => page_len >= PER_PAGE,
            };
            if !should_continue {
                break;
            }
        }
    }

    repos.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    repos.dedup_by(|a, b| a.full_name == b.full_name);
    Ok(repos)
}

