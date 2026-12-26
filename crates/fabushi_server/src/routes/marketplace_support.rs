//! Self-contained Fabushi Marketplace catalog, HTTP MCP JSON-RPC probe/call helpers, PKCE S256,
//! secret redaction, and live native connector drivers (`slack`, `discord`, `telegram`,
//! `whatsapp`, `github`, `x`, `onepassword`, `bitwarden`, `protonpass`).
//!
//! Severed cleanly from legacy `openbot_runtime` / `openbot_storage` crates.

use std::collections::BTreeMap;
use std::fmt;
use std::process::Command;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use sha2::{Digest, Sha256};

pub const MCP_OAUTH_PREFERRED_PORT: u16 = 28_417;
pub const MCP_OAUTH_REDIRECT_PATH: &str = "/mcp-auth";
pub const GITHUB_CONNECTOR_MCP_SERVER_URL: &str = "https://api.githubcopilot.com/mcp/";
pub use fabushi_harness::marketplace::{
    DEFAULT_GITHUB_APP_SLUG, DEFAULT_GITHUB_DEVICE_CLIENT_ID, DISCORD_BOT_PERMISSIONS,
    GITHUB_ACCESS_TOKEN_URL, GITHUB_OAUTH_AUTHORIZE_URL, GitHubRepoSummary, McpDiscoveredTool,
    McpKeyValue, SLACK_BOT_SCOPES, fabushi_marketplace_catalog,
};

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
    pub refresh_token_expires_in: Option<u64>,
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
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '&' | ')' | '}')
                })
                .unwrap_or(tail.len());
            if tok_len >= 6 {
                out.push_str("[REDACTED]");
                rest = &tail[tok_len..];
                continue;
            }
        }
        const PREFIXES: &[&str] = &[
            "ghp_",
            "ghu_",
            "gho_",
            "ghs_",
            "ghr_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "xoxa-",
            "xoxr-",
            "xapp-",
            "sk_live_",
            "sk_test_",
            "sk-ant-",
            "sk-proj-",
            "sk-",
            "eyj",
        ];
        if let Some(matched_prefix) = PREFIXES.iter().find(|p| lower.starts_with(*p)) {
            let tok_len = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '&' | ')' | '}' | ']')
                })
                .unwrap_or(rest.len());
            if tok_len >= matched_prefix.len() + 8 {
                out.push_str("[REDACTED]");
                rest = &rest[tok_len..];
                continue;
            }
        }
        const KV_KEYS: &[&str] = &[
            "access_token=",
            "refresh_token=",
            "client_secret=",
            "api_key=",
            "apikey=",
            "password=",
            "passwd=",
            "secret=",
            "token=",
            "authorization=",
        ];
        if let Some(kv) = KV_KEYS.iter().find(|k| lower.starts_with(*k)) {
            let klen = kv.len();
            out.push_str(&rest[..klen]);
            let tail = &rest[klen..];
            let vlen = tail
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';' | ')' | '}')
                })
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
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params, })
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
        let code = err_obj
            .get("code")
            .and_then(JsonValue::as_i64)
            .unwrap_or(-32000);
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
            "clientInfo": { "name": "fabushi", "version": env!("CARGO_PKG_VERSION") }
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

    if init_status.as_u16() == 401 || init_status.as_u16() == 403 {
        return Err((
            MarketplaceDriverError::Unauthorized(format!(
                "MCP HTTP server '{}' rejected authorization (HTTP {})",
                server_name,
                init_status.as_u16(),
            )),
            init_www_auth,
        ));
    }

    let _ = crate::security::ssrf::read_response_bytes_bounded(init_resp, 256 * 1024)
        .await
        .map_err(|e| (MarketplaceDriverError::Http(e), init_www_auth.clone()))?;

    if init_status.is_success() {
        // Send best-effort `notifications/initialized` notification if session was established.
        let notif_body =
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} });
        let _ = build_post(session_id.as_deref())
            .json(&notif_body)
            .send()
            .await;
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

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err((
            MarketplaceDriverError::Unauthorized(format!(
                "MCP HTTP server '{}' rejected authorization (HTTP {})",
                server_name,
                status.as_u16(),
            )),
            www_auth,
        ));
    }
    if !status.is_success() {
        return Err((
            MarketplaceDriverError::Http(format!(
                "MCP HTTP server '{}' returned HTTP {}",
                server_name,
                status.as_u16(),
            )),
            www_auth,
        ));
    }

    let body_bytes = crate::security::ssrf::read_response_bytes_bounded(resp, 4 * 1024 * 1024)
        .await
        .map_err(|e| (MarketplaceDriverError::Http(e), www_auth.clone()))?;
    let text = String::from_utf8(body_bytes).map_err(|e| {
        (
            MarketplaceDriverError::Execution(format!("Invalid UTF-8 MCP response: {e}")),
            www_auth.clone(),
        )
    })?;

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
    let resolved = fabushi_core::shell_env::resolve_executable(bin)
        .unwrap_or_else(|| std::path::PathBuf::from(bin));
    let mut cmd = Command::new(&resolved);
    fabushi_core::shell_env::apply_launch_env_to_std_command(&mut cmd, Some(&resolved), &[]);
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

pub(crate) fn tool_def(
    name: &str,
    description: &str,
    required: &[&str],
    properties: JsonValue,
) -> McpDiscoveredTool {
    let mut schema = json!({ "type": "object", "properties": properties });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    McpDiscoveredTool {
        name: name.into(),
        description: description.into(),
        input_schema: schema,
    }
}

/// Returns the real executable MCP tool schemas exposed by each verified native connector.
pub fn native_connector_tools(connector_id: &str) -> Vec<McpDiscoveredTool> {
    let s = || json!({ "type": "string" });
    let i = || json!({ "type": "integer" });
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "slack" => vec![
            tool_def(
                "slack_list_channels",
                "List public and private Slack channels accessible to the connected workspace token.",
                &[],
                json!({ "limit": { "type": "integer", "description": "Maximum channels to return (1-200)" } }),
            ),
            tool_def(
                "slack_read_history",
                "Read recent messages from a Slack channel by channel_id.",
                &["channel"],
                json!({
                    "channel": { "type": "string", "description": "Slack channel ID (e.g. C01234567)" },
                    "limit": { "type": "integer", "description": "Message count (default 20)" }
                }),
            ),
            tool_def(
                "slack_post_message",
                "Post a message to a Slack channel or thread via chat.postMessage.",
                &["channel", "text"],
                json!({ "channel": s(), "text": s(), "thread_ts": s() }),
            ),
            tool_def(
                "slack_list_users",
                "List members in the connected Slack workspace.",
                &[],
                json!({ "limit": i() }),
            ),
        ],
        "discord" => vec![
            tool_def(
                "discord_list_guilds",
                "List Discord servers (guilds) joined by the connected Discord bot.",
                &[],
                json!({}),
            ),
            tool_def(
                "discord_list_channels",
                "List channels inside a Discord server (guild_id).",
                &["guild_id"],
                json!({ "guild_id": s() }),
            ),
            tool_def(
                "discord_read_messages",
                "Read recent messages from a Discord channel.",
                &["channel_id"],
                json!({ "channel_id": s(), "limit": i() }),
            ),
            tool_def(
                "discord_send_message",
                "Send a message to a Discord channel.",
                &["channel_id", "content"],
                json!({ "channel_id": s(), "content": s() }),
            ),
        ],
        "telegram" => vec![
            tool_def(
                "telegram_get_me",
                "Fetch live identity and profile of the connected Bot via getMe.",
                &[],
                json!({}),
            ),
            tool_def(
                "telegram_get_updates",
                "Poll recent incoming messages/updates for the connected Bot.",
                &[],
                json!({ "limit": i() }),
            ),
            tool_def(
                "telegram_send_message",
                "Send a text message through the connected Bot to a chat_id.",
                &["chat_id", "text"],
                json!({ "chat_id": s(), "text": s() }),
            ),
            tool_def(
                "telegram_get_chat",
                "Inspect metadata of a chat or group by chat_id.",
                &["chat_id"],
                json!({ "chat_id": s() }),
            ),
        ],
        "whatsapp" => vec![
            tool_def(
                "whatsapp_get_profile",
                "Fetch the verified WhatsApp Business phone number metadata from Meta Graph API.",
                &[],
                json!({}),
            ),
            tool_def(
                "whatsapp_send_text",
                "Send a WhatsApp text message via WhatsApp Cloud API.",
                &["to", "body"],
                json!({ "to": { "type": "string", "description": "Recipient phone number in E.164 digits" }, "body": s() }),
            ),
        ],
        "github" => crate::routes::github_connector::github_connector_tools(),
        "x" => vec![
            tool_def(
                "x_search_recent_posts",
                "Search recent posts on X using X API v2.",
                &["query"],
                json!({ "query": s(), "max_results": i() }),
            ),
            tool_def(
                "x_get_user",
                "Look up an X user profile by username.",
                &["username"],
                json!({ "username": s() }),
            ),
            tool_def(
                "x_get_post",
                "Fetch a single X post by its numeric post ID.",
                &["id"],
                json!({ "id": s() }),
            ),
        ],
        "onepassword" => vec![
            tool_def(
                "onepassword_list_vaults",
                "List shared 1Password vaults via local `op` CLI.",
                &[],
                json!({}),
            ),
            tool_def(
                "onepassword_list_items",
                "List item summaries in a 1Password vault (redacting secret values).",
                &[],
                json!({ "vault": s() }),
            ),
        ],
        "bitwarden" => vec![
            tool_def(
                "bitwarden_status",
                "Inspect live Bitwarden CLI vault unlock status.",
                &[],
                json!({}),
            ),
            tool_def(
                "bitwarden_search_items",
                "Search Bitwarden login titles and domains via `bw` CLI (redacting raw passwords).",
                &["query"],
                json!({ "query": s() }),
            ),
        ],
        "protonpass" => vec![
            tool_def(
                "protonpass_list_vaults",
                "List shared Proton Pass vaults via local `pass-cli`.",
                &[],
                json!({}),
            ),
            tool_def(
                "protonpass_list_items",
                "List Proton Pass item titles inside a vault.",
                &[],
                json!({ "vault": s() }),
            ),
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

pub(crate) fn api_base<'a>(metadata: &'a BTreeMap<String, String>, default: &'a str) -> String {
    metadata
        .get("api_base_url")
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

/// Resolves the exact outbound HTTP base URL used by `verify_native_connector` and
/// `execute_native_connector_tool` so callers can enforce SSRF validation before dispatch.
/// Returns `None` for local CLI vault connectors (`onepassword`, `bitwarden`, `protonpass`).
pub fn resolve_native_connector_base_url(
    connector_id: &str,
    metadata: &BTreeMap<String, String>,
) -> Option<String> {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "telegram" => Some(self_hosted_bot_api_base(metadata)),
        "slack" => Some(api_base(metadata, "https://slack.com/api")),
        "discord" => Some(api_base(metadata, "https://discord.com/api/v10")),
        "github" => Some(api_base(metadata, "https://api.github.com")),
        "x" => Some(api_base(metadata, "https://api.x.com/2")),
        "whatsapp" => Some(api_base(metadata, "https://graph.facebook.com/v21.0")),
        "onepassword" | "bitwarden" | "protonpass" => None,
        _ => metadata
            .get("api_base_url")
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty()),
    }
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
                .map_err(|e| {
                    MarketplaceDriverError::Http(redact_secrets(&format!(
                        "Slack API unreachable: {e}"
                    )))
                })?;
            let status = resp.status();
            let val: JsonValue = resp.json().await.map_err(|e| {
                MarketplaceDriverError::Http(format!("Invalid Slack auth.test JSON: {e}"))
            })?;
            if !status.is_success() || val.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                let err_code = val
                    .get("error")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("invalid_auth");
                return Err(MarketplaceDriverError::Unauthorized(format!(
                    "Slack auth.test failed: {err_code}"
                )));
            }
            let team = val
                .get("team")
                .and_then(JsonValue::as_str)
                .unwrap_or("Slack");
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
                .header(
                    "User-Agent",
                    "Fabushi (https://github.com/bhrumom/gpui-fabushi, 1.0)",
                )
                .send()
                .await
                .map_err(|e| {
                    MarketplaceDriverError::Http(redact_secrets(&format!(
                        "Discord API unreachable: {e}"
                    )))
                })?;
            let status = resp.status();
            let val: JsonValue = resp.json().await.map_err(|e| {
                MarketplaceDriverError::Http(format!("Invalid Discord /users/@me JSON: {e}"))
            })?;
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
                .map_err(|e| {
                    MarketplaceDriverError::Http(redact_secrets(&format!(
                        "GitHub API unreachable: {e}"
                    )))
                })?;
            let status = resp.status();
            let raw_body = resp.text().await.map_err(|e| {
                MarketplaceDriverError::Http(redact_secrets(&format!(
                    "Failed reading GitHub /user response (HTTP {}): {e}",
                    status.as_u16()
                )))
            })?;
            let val: JsonValue = serde_json::from_str(&raw_body).unwrap_or_else(|_| {
                json!({ "message": redact_secrets(raw_body.trim()) })
            });
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(if status == reqwest::StatusCode::UNAUTHORIZED {
                        "Bad credentials"
                    } else {
                        "GitHub API request failed"
                    });
                let detail = format!(
                    "GitHub verification failed (HTTP {}): {}",
                    status.as_u16(),
                    redact_secrets(msg)
                );
                return Err(match status {
                    reqwest::StatusCode::UNAUTHORIZED => {
                        MarketplaceDriverError::Unauthorized(detail)
                    }
                    reqwest::StatusCode::FORBIDDEN => MarketplaceDriverError::Forbidden(detail),
                    _ => MarketplaceDriverError::Http(detail),
                });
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
            match fetch_github_repositories_from_base(http, &base, token).await {
                Ok(repos) => {
                    if let Ok(encoded) = serde_json::to_string(&repos) {
                        out_meta.insert("github_repos_json".into(), encoded);
                        out_meta.insert("github_repo_count".into(), repos.len().to_string());
                    }
                }
                Err(MarketplaceDriverError::Unauthorized(msg)) => {
                    return Err(MarketplaceDriverError::Unauthorized(msg));
                }
                Err(_) => {
                    // Keep previously cached repo metadata on transient non-401 list failure.
                    if !out_meta.contains_key("github_repos_json") {
                        out_meta.insert("github_repos_json".into(), "[]".into());
                        out_meta.insert("github_repo_count".into(), "0".into());
                    }
                }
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
                    tools: Vec::new(),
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
                .map_err(|e| {
                    MarketplaceDriverError::Http(redact_secrets(&format!("X API unreachable: {e}")))
                })?;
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
                    .map_err(|e| {
                        MarketplaceDriverError::Http(redact_secrets(&format!(
                            "X API probe failed: {e}"
                        )))
                    })?;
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
                    "Enter your WhatsApp Cloud API Phone Number ID (numeric) and Access Token."
                        .into(),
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
                .map_err(|e| {
                    MarketplaceDriverError::Http(redact_secrets(&format!(
                        "WhatsApp Graph API unreachable: {e}"
                    )))
                })?;
            let status = resp.status();
            let val: JsonValue = resp.json().await.map_err(|e| {
                MarketplaceDriverError::Http(format!("Invalid WhatsApp Graph JSON: {e}"))
            })?;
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
            let verified_name = val
                .get("verified_name")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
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
            let token_opt = credential
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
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
            }).await.map_err(|e| MarketplaceDriverError::Execution(format!("1Password probe failed: {e}")))??;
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
            let session_opt = credential
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let check = tokio::task::spawn_blocking(move || -> DriverResult<String> {
                let mut cmd = resolved_cli_command("bw");
                if let Some(ref sess) = session_opt { cmd.env("BW_SESSION", sess); }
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
                let email = val.get("userEmail").and_then(JsonValue::as_str).unwrap_or("Bitwarden Vault");
                Ok(email.to_string())
            }).await.map_err(|e| MarketplaceDriverError::Execution(format!("Bitwarden probe failed: {e}")))??;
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
                let out = resolved_cli_command("pass-cli").args(["vault", "list"]).output().map_err(|e| {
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
            }).await.map_err(|e| MarketplaceDriverError::Execution(format!("Proton Pass probe failed: {e}")))??;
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
            let resp = http
                .get(format!("{base}/bot{credential}/getMe"))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Telegram", resp, true).await
        }
        ("telegram", "telegram_get_updates") => {
            let base = self_hosted_bot_api_base(metadata);
            let limit = args
                .get("limit")
                .and_then(JsonValue::as_u64)
                .unwrap_or(20)
                .clamp(1, 100);
            let resp = http
                .get(format!("{base}/bot{credential}/getUpdates?limit={limit}"))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Telegram", resp, true).await
        }
        ("telegram", "telegram_send_message") => {
            let base = self_hosted_bot_api_base(metadata);
            let chat_id = args
                .get("chat_id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("chat_id is required".into()))?;
            let text = args
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("text is required".into()))?;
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
            let chat_id = args
                .get("chat_id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("chat_id is required".into()))?;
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
            let limit = args
                .get("limit")
                .and_then(JsonValue::as_u64)
                .unwrap_or(50)
                .clamp(1, 200);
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
                            if let Some(priv_f) = ch.get("is_private").and_then(JsonValue::as_bool)
                            {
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
                                obj.insert(
                                    "topic".into(),
                                    JsonValue::String(cap_preview_chars(topic, 160)),
                                );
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
            let channel = args
                .get("channel")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("channel is required".into()))?;
            let limit = args
                .get("limit")
                .and_then(JsonValue::as_u64)
                .unwrap_or(20)
                .clamp(1, 200);
            let resp = http
                .get(format!(
                    "{base}/conversations.history?channel={channel}&limit={limit}"
                ))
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
                            if let Some(user) = m
                                .get("user")
                                .or_else(|| m.get("bot_id"))
                                .and_then(JsonValue::as_str)
                            {
                                obj.insert("user".into(), JsonValue::String(user.to_string()));
                            }
                            if let Some(text) = m.get("text").and_then(JsonValue::as_str) {
                                obj.insert(
                                    "text".into(),
                                    JsonValue::String(cap_preview_chars(text, 2_000)),
                                );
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
            let channel = args
                .get("channel")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("channel is required".into()))?;
            let text = args
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("text is required".into()))?;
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
            let limit = args
                .get("limit")
                .and_then(JsonValue::as_u64)
                .unwrap_or(50)
                .clamp(1, 200);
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
                            if let Some(real) = u
                                .get("real_name")
                                .and_then(JsonValue::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                obj.insert("real_name".into(), JsonValue::String(real.to_string()));
                            }
                            if let Some(disp) = u
                                .pointer("/profile/display_name")
                                .and_then(JsonValue::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                obj.insert(
                                    "display_name".into(),
                                    JsonValue::String(disp.to_string()),
                                );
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
            Ok(json!({ "ok": true, "count": members.len(), "members": members, }))
        }
        ("discord", "discord_list_guilds") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http
                .get(format!("{base}/users/@me/guilds"))
                .header("Authorization", auth)
                .send()
                .await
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
            let gid = args
                .get("guild_id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("guild_id is required".into()))?;
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http
                .get(format!("{base}/guilds/{gid}/channels"))
                .header("Authorization", auth)
                .send()
                .await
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
                            if let Some(topic) = c
                                .get("topic")
                                .and_then(JsonValue::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                obj.insert(
                                    "topic".into(),
                                    JsonValue::String(cap_preview_chars(topic, 160)),
                                );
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
            let ch = args
                .get("channel_id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| {
                    MarketplaceDriverError::Validation("channel_id is required".into())
                })?;
            let limit = args
                .get("limit")
                .and_then(JsonValue::as_u64)
                .unwrap_or(20)
                .clamp(1, 100);
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http
                .get(format!("{base}/channels/{ch}/messages?limit={limit}"))
                .header("Authorization", auth)
                .send()
                .await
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
                            if let Some(author) =
                                m.pointer("/author/username").and_then(JsonValue::as_str)
                            {
                                obj.insert("author".into(), JsonValue::String(author.to_string()));
                            }
                            if let Some(ts) = m.get("timestamp").and_then(JsonValue::as_str) {
                                obj.insert("timestamp".into(), JsonValue::String(ts.to_string()));
                            }
                            if let Some(content) = m.get("content").and_then(JsonValue::as_str) {
                                obj.insert(
                                    "content".into(),
                                    JsonValue::String(cap_preview_chars(content, 2_000)),
                                );
                            }
                            if let Some(att_len) = m
                                .get("attachments")
                                .and_then(JsonValue::as_array)
                                .map(Vec::len)
                                .filter(|&n| n > 0)
                            {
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
            let ch = args
                .get("channel_id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| {
                    MarketplaceDriverError::Validation("channel_id is required".into())
                })?;
            let content = args
                .get("content")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("content is required".into()))?;
            let auth = format_discord_auth_header(credential, metadata);
            let resp = http
                .post(format!("{base}/channels/{ch}/messages"))
                .header("Authorization", auth)
                .json(&json!({ "content": content }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("Discord", resp, false).await
        }
        ("github", gh_tool) => {
            crate::routes::github_connector::execute_github_connector_tool(http, credential, metadata, gh_tool, args).await
        }
        ("x", "x_search_recent_posts") => {
            if credential.trim().is_empty() {
                return Err(MarketplaceDriverError::Unauthorized(
                    "X API Bearer token is not configured (connector is in browser/assistant mode). Add an X API Bearer token in Marketplace > Apps > X, or use browser tools to inspect X.".into(),
                ));
            }
            let base = api_base(metadata, "https://api.x.com/2");
            let q = args
                .get("query")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("query is required".into()))?;
            let max_r = args
                .get("max_results")
                .and_then(JsonValue::as_u64)
                .unwrap_or(10)
                .clamp(10, 100);
            let resp = http
                .get(format!("{base}/tweets/search/recent"))
                .query(&[("query", q), ("max_results", &max_r.to_string())])
                .bearer_auth(credential)
                .send()
                .await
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
            let uname = args
                .get("username")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("username is required".into()))?
                .trim_start_matches('@');
            let resp = http
                .get(format!("{base}/users/by/username/{uname}"))
                .bearer_auth(credential)
                .send()
                .await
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
            let id = args
                .get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("id is required".into()))?;
            let resp = http
                .get(format!("{base}/tweets/{id}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("X", resp, false).await
        }
        ("whatsapp", "whatsapp_get_profile") => {
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let pid = metadata
                .get("phone_number_id")
                .map(String::as_str)
                .unwrap_or("");
            let resp = http
                .get(format!(
                    "{base}/{pid}?fields=display_phone_number,verified_name"
                ))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("WhatsApp", resp, false).await
        }
        ("whatsapp", "whatsapp_send_text") => {
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let pid = metadata
                .get("phone_number_id")
                .map(String::as_str)
                .unwrap_or("");
            let to = args
                .get("to")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("to is required".into()))?;
            let body = args
                .get("body")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| MarketplaceDriverError::Validation("body is required".into()))?;
            let resp = http
                .post(format!("{base}/{pid}/messages"))
                .bearer_auth(credential)
                .json(&json!({
                    "messaging_product": "whatsapp",
                    "to": to,
                    "type": "text",
                    "text": { "body": body }
                }))
                .send()
                .await
                .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
            parse_native_api_json("WhatsApp", resp, false).await
        }
        ("onepassword", "onepassword_list_vaults") => {
            let tok = credential.to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("op");
                if !tok.is_empty() {
                    cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok);
                }
                let out = cmd
                    .args(["vault", "list", "--format=json"])
                    .output()
                    .map_err(|e| {
                        MarketplaceDriverError::Execution(format!("op CLI failed: {e}"))
                    })?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() {
                            "1Password CLI returned non-zero status"
                        } else {
                            &err
                        },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt)
                    .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("onepassword", "onepassword_list_items") => {
            let tok = credential.to_string();
            let vault = args
                .get("vault")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("op");
                if !tok.is_empty() {
                    cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok);
                }
                cmd.args(["item", "list", "--format=json"]);
                if let Some(v) = vault {
                    cmd.args(["--vault", &v]);
                }
                let out = cmd.output().map_err(|e| {
                    MarketplaceDriverError::Execution(format!("op CLI failed: {e}"))
                })?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() {
                            "1Password CLI returned non-zero status"
                        } else {
                            &err
                        },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt)
                    .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("bitwarden", "bitwarden_status") => {
            let tok = credential.to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("bw");
                if !tok.is_empty() {
                    cmd.env("BW_SESSION", tok);
                }
                let out = cmd.arg("status").output().map_err(|e| {
                    MarketplaceDriverError::Execution(format!("bw CLI failed: {e}"))
                })?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Execution(redact_secrets(
                        if err.is_empty() {
                            "Bitwarden CLI returned non-zero status"
                        } else {
                            &err
                        },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt)
                    .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("bitwarden", "bitwarden_search_items") => {
            let tok = credential.to_string();
            let query = args
                .get("search")
                .or_else(|| args.get("query"))
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("bw");
                if !tok.is_empty() {
                    cmd.env("BW_SESSION", tok);
                }
                cmd.args(["list", "items"]);
                if !query.is_empty() {
                    cmd.args(["--search", &query]);
                }
                let out = cmd.output().map_err(|e| {
                    MarketplaceDriverError::Execution(format!("bw CLI failed: {e}"))
                })?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() {
                            "Bitwarden CLI returned non-zero status (vault may be locked)"
                        } else {
                            &err
                        },
                    )));
                }
                let txt = String::from_utf8_lossy(&out.stdout);
                let mut items: JsonValue = serde_json::from_str(&txt)
                    .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?;
                // Redact raw passwords/secrets from search results (return safe item metadata only).
                if let Some(arr) = items.as_array_mut() {
                    for item in arr {
                        if let Some(obj) = item.as_object_mut() {
                            if let Some(login) =
                                obj.get_mut("login").and_then(JsonValue::as_object_mut)
                            {
                                login.remove("password");
                                login.remove("totp");
                            }
                            obj.remove("fields");
                        }
                    }
                }
                Ok(items)
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
        }
        ("protonpass", "protonpass_list_vaults") => tokio::task::spawn_blocking(move || {
            let out = resolved_cli_command("pass-cli")
                .args(["vault", "list"])
                .output()
                .map_err(|e| MarketplaceDriverError::Execution(format!("pass-cli failed: {e}")))?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                    if err.is_empty() {
                        "Proton Pass CLI returned non-zero status"
                    } else {
                        &err
                    },
                )));
            }
            Ok(json!({ "stdout": String::from_utf8_lossy(&out.stdout).trim() }))
        })
        .await
        .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?,
        ("protonpass", "protonpass_list_items") => {
            let vault = args
                .get("vault")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("pass-cli");
                cmd.args(["item", "list"]);
                if let Some(v) = vault {
                    cmd.args(["--vault", &v]);
                }
                let out = cmd.output().map_err(|e| {
                    MarketplaceDriverError::Execution(format!("pass-cli failed: {e}"))
                })?;
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(MarketplaceDriverError::Unauthorized(redact_secrets(
                        if err.is_empty() {
                            "Proton Pass CLI returned non-zero status"
                        } else {
                            &err
                        },
                    )));
                }
                Ok(json!({ "stdout": String::from_utf8_lossy(&out.stdout).trim() }))
            })
            .await
            .map_err(|e| MarketplaceDriverError::Execution(e.to_string()))?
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
    let val: JsonValue =
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": redact_secrets(&text) }));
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

pub(crate) fn encode_github_path_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

pub(crate) fn encode_github_repo_path(path: &str) -> String {
    path.trim()
        .trim_start_matches('/')
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(encode_github_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn github_api_request(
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
    let base_err = format!(
        "GitHub API HTTP {}: {}",
        status.as_u16(),
        redact_secrets(raw_msg)
    );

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

pub(crate) async fn parse_github_response(
    resp: reqwest::Response,
    repo_hint: Option<&str>,
) -> DriverResult<JsonValue> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| MarketplaceDriverError::Http(redact_secrets(&e.to_string())))?;
    let val: JsonValue =
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": redact_secrets(&text) }));
    if !status.is_success() {
        return Err(format_github_api_error(status, repo_hint, &val));
    }
    Ok(val)
}

pub(crate) fn require_gh_owner_repo<'a>(args: &'a JsonValue) -> DriverResult<(&'a str, &'a str, String)> {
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

pub(crate) fn cap_preview_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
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

/// Returns `true` when a GitHub OAuth `error` code represents a permanent credential or grant
/// failure (revoked/expired refresh token, invalid client credentials, suspended app) rather than
/// a transient rate-limit or upstream availability hiccup.
pub fn is_permanent_github_oauth_error(err_code: &str) -> bool {
    matches!(
        err_code.trim().to_ascii_lowercase().as_str(),
        "bad_refresh_token"
            | "invalid_grant"
            | "incorrect_client_credentials"
            | "unauthorized_client"
            | "access_denied"
            | "unsupported_grant_type"
            | "application_suspended"
            | "bad_verification_code"
    )
}

fn parse_github_token_body(status: reqwest::StatusCode, raw_body: &str) -> DriverResult<JsonValue> {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(MarketplaceDriverError::Http(format!(
            "GitHub OAuth endpoint returned transient HTTP {}",
            status.as_u16()
        )));
    }
    if let Ok(val) = serde_json::from_str::<JsonValue>(raw_body) {
        return Ok(val);
    }
    // Defensive fallback if an intermediary strips `Accept: application/json` and GitHub returns
    // `application/x-www-form-urlencoded` (`access_token=...&refresh_token=...&expires_in=...`).
    let trimmed = raw_body.trim();
    if trimmed.contains('=') && !trimmed.starts_with('<') {
        let mut map = serde_json::Map::new();
        for (k, v) in url::form_urlencoded::parse(trimmed.as_bytes()) {
            let key = k.into_owned();
            let val_str = v.into_owned();
            if matches!(key.as_str(), "expires_in" | "refresh_token_expires_in") {
                if let Ok(num) = val_str.parse::<u64>() {
                    map.insert(key, JsonValue::from(num));
                    continue;
                }
            }
            map.insert(key, JsonValue::String(val_str));
        }
        if map.contains_key("access_token") || map.contains_key("error") {
            return Ok(JsonValue::Object(map));
        }
    }
    Err(MarketplaceDriverError::Http(format!(
        "Invalid JSON from GitHub OAuth endpoint (HTTP {})",
        status.as_u16()
    )))
}

fn parse_github_token_response(val: &JsonValue) -> DriverResult<GitHubDeviceTokenSet> {
    if let Some(err_code) = val.get("error").and_then(JsonValue::as_str) {
        let desc = val
            .get("error_description")
            .and_then(JsonValue::as_str)
            .unwrap_or(err_code);
        let msg = redact_secrets(&format!("GitHub OAuth error ({err_code}): {desc}"));
        return if is_permanent_github_oauth_error(err_code) {
            Err(MarketplaceDriverError::Unauthorized(msg))
        } else {
            Err(MarketplaceDriverError::Http(msg))
        };
    }
    let access_token = val
        .get("access_token")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MarketplaceDriverError::Http(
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
        refresh_token_expires_in: val
            .get("refresh_token_expires_in")
            .and_then(JsonValue::as_u64),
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
    let mut form: Vec<(&str, &str)> =
        vec![("client_id", cid), ("client_secret", csec), ("code", c)];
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
    let raw_body = resp.text().await.map_err(|e| {
        MarketplaceDriverError::Http(redact_secrets(&format!(
            "Failed reading GitHub OAuth token response (HTTP {}): {e}",
            status.as_u16()
        )))
    })?;
    let val = parse_github_token_body(status, &raw_body)?;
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
    let raw_body = resp.text().await.map_err(|e| {
        MarketplaceDriverError::Http(redact_secrets(&format!(
            "Failed reading GitHub OAuth refresh response (HTTP {}): {e}",
            status.as_u16()
        )))
    })?;
    let val = parse_github_token_body(status, &raw_body)?;
    parse_github_token_response(&val)
}

/// Builds an authentic Slack OAuth v2 authorization URL (`https://slack.com/oauth/v2/authorize`).
pub fn build_slack_oauth_authorize_url(client_id: &str, redirect_uri: &str, state: &str) -> String {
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

pub(crate) fn response_has_next_link(headers: &reqwest::header::HeaderMap) -> Option<bool> {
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
            .get(format!(
                "{base}/user/installations?per_page={PER_PAGE}&page={page}"
            ))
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
            return Err(parse_github_response(resp, None).await.err().unwrap_or_else(|| {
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
                page_len >= PER_PAGE && total_count.map_or(true, |tc| installation_ids.len() < tc)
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
                .get(format!("{base}/user/installations/{inst_id}/repositories?per_page={PER_PAGE}&page={page}"))
                .bearer_auth(token).header("User-Agent", "Fabushi").header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28").send().await
            else { break; };
            if r2.status() == reqwest::StatusCode::UNAUTHORIZED {
                return Err(parse_github_response(r2, None).await.err().unwrap_or_else(|| {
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
                    page_len >= PER_PAGE && total_count.map_or(true, |tc| fetched_for_inst < tc)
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
                return Err(parse_github_response(resp, None).await.err().unwrap_or_else(|| {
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
