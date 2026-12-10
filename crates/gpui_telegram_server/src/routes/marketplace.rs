//! Live REST API and real executable `McpRegistry` bridge for the server-published
//! Fabushi Marketplace (`/api/v1/marketplace/*`).
//!
//! Zero mock responses:
//! - Catalog listings & real install counts are served from SQLite (`marketplace_apps`,
//!   `marketplace_agents`, `marketplace_skills`), seeded idempotently with all 266 OpenBot
//!   connectors/plugins (starting at 0 installs) plus any user-published connectors.
//! - Connecting a native connector (`Slack`, `Discord`, `Telegram`, `WhatsApp`, `GitHub`, `X`,
//!   `1Password`, `Bitwarden`, `Proton Pass`) or an HTTP MCP plugin executes real upstream
//!   verification (`auth.test`, `/users/@me`, `getMe`, `/user`, MCP `initialize` + `tools/list`),
//!   encrypts credentials at rest, and registers live executable `McpToolHandler`s directly into
//!   `AppState::mcp_registry` (shared live with every Fabushi Bot's `HermesEngine`).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::routes::marketplace_support::{
    GITHUB_ACCESS_TOKEN_URL, GITHUB_OAUTH_AUTHORIZE_URL, MCP_OAUTH_PREFERRED_PORT,
    MCP_OAUTH_REDIRECT_PATH, MarketplaceDriverError, McpDiscoveredTool, McpKeyValue,
    build_discord_oauth_authorize_url, build_github_oauth_authorize_url_at,
    build_self_hosted_bot_link_url, build_slack_oauth_authorize_url,
    call_http_mcp_endpoint_jsonrpc, exchange_github_oauth_code_at, execute_native_connector_tool,
    generate_pkce_s256, native_connector_tools, probe_http_mcp_endpoint, redact_secrets,
    refresh_github_user_token_at, resolve_github_app_config, resolve_github_client_secret,
    resolve_native_connector_base_url, verify_native_connector,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Json, Redirect, Response},
};
use chrono::Utc;
use gpui_telegram_agent::mcp::ConnectedIntegrationSummary;
use gpui_telegram_agent::{McpRegistry, McpToolDefinition, McpToolHandler, ToolRiskLevel};
use gpui_telegram_proto::marketplace::{
    CallMarketplaceToolRequest, CallMarketplaceToolResponse, ConnectMarketplaceAppRequest,
    ConnectMarketplaceAppResponse, ConnectorOAuthAttemptStatusResponse, MarketplaceCatalogResponse,
    MarketplaceConnectionDto, MarketplaceEnvPairDto, MarketplaceInstallResponse,
    MarketplaceOAuthConfigResponse, MarketplaceToolSchemaDto, PublishMarketplaceAppRequest,
    StartConnectorOAuthRequest, StartConnectorOAuthResponse,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::db::ServerDatabase;
use crate::db::marketplace_store::{HydratedMarketplaceConnection, StoredConnectorSecret};
use crate::routes::mcp_oauth::resolve_public_base_url;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

fn build_http_client() -> reqwest::Client {
    crate::security::ssrf::shared_http_client().clone()
}

async fn ssrf_client_for_url(
    raw_url: &str,
    allow_private_nets: bool,
) -> std::result::Result<reqwest::Client, String> {
    let validated =
        crate::security::ssrf::validate_outbound_url(raw_url, allow_private_nets).await?;
    crate::security::ssrf::ssrf_http_client_for(
        &validated,
        false,
        Duration::from_secs(10),
        Duration::from_secs(30),
    )
    .map_err(|e| format!("Failed to construct HTTP client: {e}"))
}

fn should_skip_native_connector_http_ssrf(
    connector_id: &str,
    credential: Option<&str>,
    metadata: &BTreeMap<String, String>,
) -> bool {
    let cid = connector_id.trim().to_ascii_lowercase();
    if matches!(cid.as_str(), "onepassword" | "bitwarden" | "protonpass") {
        return true;
    }
    cid == "x"
        && metadata.get("mode").map(String::as_str) == Some("agent_assistant")
        && credential.map(str::trim).unwrap_or("").is_empty()
        && metadata
            .get("api_base_url")
            .map(String::as_str)
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
}

pub fn connector_id_for_connection(conn: &MarketplaceConnectionDto) -> String {
    conn.metadata
        .get("connector_id")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            conn.app_id
                .strip_prefix("connector:")
                .unwrap_or(&conn.app_id)
                .to_string()
        })
        .trim()
        .to_ascii_lowercase()
}

pub fn is_http_mcp_transport(transport: &str) -> bool {
    matches!(
        transport.trim().to_ascii_lowercase().as_str(),
        "http" | "https" | "sse" | "streamable_http" | "streamable-http"
    )
}

/// Returns `true` if the connection can be safely executed from the cloud server
/// (cloud-API native connectors like GitHub/Slack/Discord/Telegram/WhatsApp/X with API token, or
/// remote HTTP/SSE/Streamable-HTTP MCP plugins). Desktop-local STDIO/CLI/loopback-HTTP connectors
/// return `false`.
pub fn is_remote_executable_connector(conn: &MarketplaceConnectionDto) -> bool {
    if conn.metadata.get("local_only").map(String::as_str) == Some("true")
        || conn.transport.eq_ignore_ascii_case("local_http")
    {
        return false;
    }
    if conn.kind.eq_ignore_ascii_case("connector") {
        let cid = connector_id_for_connection(conn);
        let is_local_vault_cli = matches!(cid.as_str(), "onepassword" | "bitwarden" | "protonpass");
        let is_tokenless_x_assistant = cid == "x"
            && conn.metadata.get("mode").map(String::as_str) == Some("agent_assistant")
            && conn.discovered_tools.is_empty();
        !is_local_vault_cli
            && !is_tokenless_x_assistant
            && !conn.transport.eq_ignore_ascii_case("stdio")
    } else {
        is_http_mcp_transport(&conn.transport)
            && conn.endpoint.as_deref().is_some_and(|ep| {
                let t = ep.trim();
                (t.starts_with("http://") || t.starts_with("https://"))
                    && !fabushi_harness::mcp::is_loopback_url_str(t)
            })
    }
}

/// Returns the canonical list of tools exposed by a user's marketplace connection.
/// For native connectors, merges built-in canonical tool definitions with persisted
/// `discovered_tools` so existing connections automatically inherit newly added tools.
pub fn effective_tools_for_connection(
    conn: &MarketplaceConnectionDto,
) -> Vec<MarketplaceToolSchemaDto> {
    if conn.kind.eq_ignore_ascii_case("connector") {
        let cid = connector_id_for_connection(conn);
        // X Assistant mode without a verified X API v2 Bearer Token must not advertise API tools
        // that immediately fail with HTTP 401.
        if cid == "x"
            && conn.metadata.get("mode").map(String::as_str) == Some("agent_assistant")
            && conn.discovered_tools.is_empty()
        {
            return Vec::new();
        }
        let mut merged: Vec<MarketplaceToolSchemaDto> = native_connector_tools(&cid)
            .into_iter()
            .map(|canonical| MarketplaceToolSchemaDto {
                name: canonical.name,
                description: canonical.description,
                input_schema: canonical.input_schema,
            })
            .collect();
        let mut seen: std::collections::HashSet<String> =
            merged.iter().map(|t| t.name.clone()).collect();
        for persisted in &conn.discovered_tools {
            if seen.insert(persisted.name.clone()) {
                merged.push(persisted.clone());
            }
        }
        merged
    } else {
        conn.discovered_tools.clone()
    }
}

fn to_proto_tools(tools: &[McpDiscoveredTool]) -> Vec<MarketplaceToolSchemaDto> {
    tools
        .iter()
        .map(|t| MarketplaceToolSchemaDto {
            name: t.name.clone(),
            description: t.description.clone(),
            input_schema: t.input_schema.clone(),
        })
        .collect()
}

fn mcp_server_id_for_user_app(user_id: u64, app_id: &str) -> String {
    let clean: String = app_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("mkt_u{user_id}_{clean}")
}

fn tool_risk_for_name(name: &str) -> ToolRiskLevel {
    let lower = name.to_ascii_lowercase();
    if lower.contains("delete") || lower.contains("remove") || lower.contains("destroy") {
        ToolRiskLevel::High
    } else if lower.contains("post")
        || lower.contains("send")
        || lower.contains("create")
        || lower.contains("update")
        || lower.contains("write")
    {
        ToolRiskLevel::Medium
    } else {
        ToolRiskLevel::ReadOnly
    }
}

/// Attempts to refresh an expiring GitHub App user token (`ghu_*`) in place using its stored
/// `refresh_token` (`ghr_*`). Works both with confidential OAuth web apps (`client_secret` set)
/// and public GitHub App Device Flow clients (no `client_secret`).
async fn try_refresh_github_token_in_place(
    client: &reqwest::Client,
    hydrated: &mut HydratedMarketplaceConnection,
) -> bool {
    let Some(refresh_tok) = hydrated
        .secret
        .refresh_token
        .clone()
        .filter(|s| !s.trim().is_empty())
    else {
        return false;
    };
    let (client_id, _) = resolve_github_app_config();
    let client_secret = resolve_github_client_secret().unwrap_or_default();
    let token_url = non_empty_env("GITHUB_OAUTH_TOKEN_URL")
        .unwrap_or_else(|| GITHUB_ACCESS_TOKEN_URL.to_string());
    match refresh_github_user_token_at(client, &token_url, &client_id, &client_secret, &refresh_tok)
        .await
    {
        Ok(refreshed) => {
            hydrated.secret.credential = refreshed.access_token;
            if let Some(new_rt) = refreshed.refresh_token.filter(|s| !s.trim().is_empty()) {
                hydrated.secret.refresh_token = Some(new_rt);
            }
            true
        }
        Err(_) => false,
    }
}

/// Refreshes a user's GitHub App token, persists the rotated access/refresh tokens to SQLite,
/// and updates live `McpRegistry` metadata without requiring manual user intervention.
async fn try_refresh_github_connection_and_persist(
    client: &reqwest::Client,
    db: &Arc<ServerDatabase>,
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    user_id: gpui_telegram_core::types::UserId,
    hydrated: &mut HydratedMarketplaceConnection,
    allow_private_nets: bool,
) -> bool {
    if !try_refresh_github_token_in_place(client, hydrated).await {
        return false;
    }
    let now_ms = Utc::now().timestamp_millis();
    let server_id = hydrated
        .dto
        .mcp_server_id
        .clone()
        .unwrap_or_else(|| mcp_server_id_for_user_app(user_id.0, &hydrated.dto.app_id));
    if let Ok(dto) = db.upsert_marketplace_user_connection(
        user_id,
        &hydrated.dto.app_id,
        &hydrated.dto.kind,
        &hydrated.dto.name,
        "connected",
        hydrated.dto.account_label.as_deref(),
        hydrated.dto.endpoint.as_deref(),
        &hydrated.dto.transport,
        Some(&server_id),
        &hydrated.secret,
        &hydrated.dto.metadata,
        &hydrated.dto.discovered_tools,
        None,
        Some(now_ms),
    ) {
        hydrated.dto = dto;
        sync_mcp_servers_db_row(db, user_id.0, &hydrated.dto, &server_id);
        register_live_connection_in_mcp_registry_with_policy(
            mcp_registry,
            Some(Arc::clone(db)),
            hydrated,
            allow_private_nets,
        );
    }
    true
}

const INTERNAL_OAUTH_CLIENT_SECRET_ENV_KEY: &str = "__FABUSHI_OAUTH_CLIENT_SECRET";

/// Attempts to refresh an expired OAuth 2.1 access token for a connected Streamable HTTP MCP
/// plugin using its encrypted `refresh_token` and discovered `oauth_token_endpoint` metadata.
async fn try_refresh_http_mcp_token_in_place(
    hydrated: &mut HydratedMarketplaceConnection,
    allow_private_nets: bool,
) -> bool {
    let Some(refresh_tok) = hydrated
        .secret
        .refresh_token
        .clone()
        .filter(|s| !s.trim().is_empty())
    else {
        return false;
    };
    let Some(token_ep) = hydrated
        .dto
        .metadata
        .get("oauth_token_endpoint")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(client_id) = hydrated
        .dto
        .metadata
        .get("oauth_client_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let client_secret = hydrated
        .secret
        .env
        .iter()
        .find(|p| p.key == INTERNAL_OAUTH_CLIENT_SECRET_ENV_KEY)
        .map(|p| p.value.clone())
        .filter(|s| !s.trim().is_empty());
    let resource = hydrated
        .dto
        .metadata
        .get("oauth_resource")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let Ok(client) = ssrf_client_for_url(&token_ep, allow_private_nets).await else {
        return false;
    };
    let Ok(refreshed) = fabushi_harness::mcp::oauth_client::refresh_mcp_oauth_token(
        &client,
        &token_ep,
        &client_id,
        client_secret.as_deref(),
        &refresh_tok,
        resource.as_deref(),
    )
    .await
    else {
        return false;
    };

    hydrated.secret.credential = refreshed.access_token.clone();
    let bearer_val = format!("Bearer {}", refreshed.access_token);
    if let Some(hdr) = hydrated
        .secret
        .headers
        .iter_mut()
        .find(|h| h.key.eq_ignore_ascii_case("authorization"))
    {
        hdr.value = bearer_val;
    } else {
        hydrated.secret.headers.push(MarketplaceEnvPairDto {
            key: "Authorization".to_string(),
            value: bearer_val,
        });
    }
    if let Some(new_rt) = refreshed.refresh_token.filter(|s| !s.trim().is_empty()) {
        hydrated.secret.refresh_token = Some(new_rt);
    }
    true
}

/// Refreshes a connected HTTP MCP plugin's OAuth 2.1 access token, persists rotated secrets to
/// SQLite, and updates live `McpRegistry` metadata.
async fn try_refresh_http_mcp_connection_and_persist(
    db: &Arc<ServerDatabase>,
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    user_id: gpui_telegram_core::types::UserId,
    hydrated: &mut HydratedMarketplaceConnection,
    allow_private_nets: bool,
) -> bool {
    if !try_refresh_http_mcp_token_in_place(hydrated, allow_private_nets).await {
        return false;
    }
    let now_ms = Utc::now().timestamp_millis();
    let server_id = hydrated
        .dto
        .mcp_server_id
        .clone()
        .unwrap_or_else(|| mcp_server_id_for_user_app(user_id.0, &hydrated.dto.app_id));
    if let Ok(dto) = db.upsert_marketplace_user_connection(
        user_id,
        &hydrated.dto.app_id,
        &hydrated.dto.kind,
        &hydrated.dto.name,
        "connected",
        hydrated.dto.account_label.as_deref(),
        hydrated.dto.endpoint.as_deref(),
        &hydrated.dto.transport,
        Some(&server_id),
        &hydrated.secret,
        &hydrated.dto.metadata,
        &hydrated.dto.discovered_tools,
        None,
        Some(now_ms),
    ) {
        hydrated.dto = dto;
        sync_mcp_servers_db_row(db, user_id.0, &hydrated.dto, &server_id);
        register_live_connection_in_mcp_registry_with_policy(
            mcp_registry,
            Some(Arc::clone(db)),
            hydrated,
            allow_private_nets,
        );
    }
    true
}

/// Registers real executable `McpToolHandler`s into `mcp_registry` for a verified connection so
/// both `/api/v1/mcp/call` and every Fabushi Bot's `mcp_list_tools`/`mcp_call` invoke live APIs.
pub fn register_live_connection_in_mcp_registry(
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    conn: &HydratedMarketplaceConnection,
) {
    register_live_connection_in_mcp_registry_with_db(mcp_registry, None, conn);
}

fn mark_connection_unhealthy_in_db_and_registry(
    db: &ServerDatabase,
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    user_id: gpui_telegram_core::types::UserId,
    app_id: &str,
    next_status: &str,
    error_code: Option<&str>,
    err_msg: &str,
) {
    let sanitized = redact_secrets(err_msg);
    let _ = db.update_marketplace_user_connection_status(
        user_id,
        app_id,
        next_status,
        Some(&sanitized),
    );
    let (health_state, requires_reauth) =
        ConnectedIntegrationSummary::derive_health(next_status, Some(&sanitized));
    let recovery_hint = if requires_reauth {
        Some("Open Marketplace > Apps to refresh or re-authorize this connector.".to_string())
    } else {
        Some("Open Marketplace > Apps to inspect connection health and retry.".to_string())
    };
    if let Ok(mut reg) = mcp_registry.write() {
        let _ = reg.record_integration_issue(
            app_id,
            next_status,
            &health_state,
            error_code.map(str::to_string),
            Some(sanitized),
            requires_reauth,
            recovery_hint,
        );
    }
}

/// Same as [`register_live_connection_in_mcp_registry`], plus dynamic DB credential lookup and
/// automatic GitHub 401 refresh + single retry (defaults to strict `allow_private_nets = false`).
pub fn register_live_connection_in_mcp_registry_with_db(
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    db_opt: Option<Arc<ServerDatabase>>,
    conn: &HydratedMarketplaceConnection,
) {
    register_live_connection_in_mcp_registry_with_policy(mcp_registry, db_opt, conn, false);
}

/// Registers live executable `McpToolHandler`s into `mcp_registry` with explicit SSRF policy.
pub fn register_live_connection_in_mcp_registry_with_policy(
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    db_opt: Option<Arc<ServerDatabase>>,
    conn: &HydratedMarketplaceConnection,
    allow_private_nets: bool,
) {
    let server_id = conn
        .dto
        .mcp_server_id
        .clone()
        .unwrap_or_else(|| mcp_server_id_for_user_app(conn.user_id, &conn.dto.app_id));

    let Ok(mut reg) = mcp_registry.write() else {
        return;
    };
    reg.remove_by_server_id(&server_id);
    if conn.dto.status.eq_ignore_ascii_case("disconnected") {
        reg.remove_integration(&conn.dto.app_id);
        return;
    }

    let is_native = conn.dto.kind == "connector";
    let connector_id = conn
        .dto
        .metadata
        .get("connector_id")
        .cloned()
        .unwrap_or_else(|| {
            conn.dto
                .app_id
                .strip_prefix("connector:")
                .unwrap_or(&conn.dto.app_id)
                .to_string()
        });
    let (health_state, requires_reauth) = ConnectedIntegrationSummary::derive_health(
        &conn.dto.status,
        conn.dto.last_error.as_deref(),
    );
    let error_code = if requires_reauth || health_state != "healthy" {
        let low = conn
            .dto
            .last_error
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        if low.contains("401")
            || low.contains("bad credentials")
            || low.contains("unauthorized")
            || low.contains("invalid_token")
        {
            Some("http_401_bad_credentials".to_string())
        } else if low.contains("403")
            || low.contains("forbidden")
            || low.contains("insufficient")
            || low.contains("scope")
        {
            Some("http_403_missing_scope".to_string())
        } else {
            Some(health_state.clone())
        }
    } else {
        None
    };
    let recovery_hint = if requires_reauth {
        Some(format!(
            "Open Marketplace > Apps > {} to refresh or re-authorize.",
            conn.dto.name
        ))
    } else if health_state != "healthy" {
        Some(format!(
            "Open Marketplace > Apps > {} to inspect connection health and retry.",
            conn.dto.name
        ))
    } else {
        None
    };

    let detail_summary = if connector_id.eq_ignore_ascii_case("github") {
        conn.dto
            .metadata
            .get("github_repos_json")
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
            .filter(|arr| !arr.is_empty())
            .map(|arr| {
                let total = arr.len();
                let names: Vec<String> = arr
                    .iter()
                    .take(8)
                    .filter_map(|r| {
                        r.get("full_name")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .collect();
                if total > names.len() {
                    format!("{total} authorized repos: {}, …", names.join(", "))
                } else {
                    format!("{total} authorized repos: {}", names.join(", "))
                }
            })
    } else {
        None
    };

    if conn.dto.status != "connected" {
        // Keep unhealthy connectors (`needs_reauth`, `needs_sign_in`, `error`, etc.) visible in
        // `McpRegistry` without exposing broken tool handlers so AI can diagnose them and prompt
        // the user with a reconnect card.
        reg.upsert_integration(ConnectedIntegrationSummary {
            app_id: conn.dto.app_id.clone(),
            name: conn.dto.name.clone(),
            provider: connector_id,
            kind: conn.dto.kind.clone(),
            status: conn.dto.status.clone(),
            account_label: conn.dto.account_label.clone(),
            endpoint: conn.dto.endpoint.clone(),
            transport: conn.dto.transport.clone(),
            tool_names: Vec::new(),
            detail_summary,
            updated_at_ms: conn.dto.verified_at_ms.unwrap_or(conn.dto.connected_at_ms),
            health_state,
            error_code,
            last_error: conn.dto.last_error.clone(),
            requires_reauth,
            recovery_hint,
        });
        return;
    }

    let endpoint = conn.dto.endpoint.clone().unwrap_or_default();
    let server_name = conn.dto.name.clone();
    let credential = conn.secret.credential.clone();
    let headers: Vec<McpKeyValue> = conn
        .secret
        .headers
        .iter()
        .map(|h| McpKeyValue {
            key: h.key.clone(),
            value: h.value.clone(),
        })
        .collect();
    let metadata = conn.dto.metadata.clone();

    // Merge canonical native connector tools (e.g. all 16 GitHub tools) with persisted
    // discovered_tools so previously connected accounts automatically gain newly added tools
    // AND upgraded parameter schemas (such as pagination & compact flags) without reconnecting.
    let effective_tools = effective_tools_for_connection(&conn.dto);

    let mut registered_tool_names: Vec<String> = Vec::with_capacity(effective_tools.len());
    for tool in &effective_tools {
        registered_tool_names.push(tool.name.clone());
        let schema_str =
            serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".to_string());
        let def = McpToolDefinition::new(
            tool.name.clone(),
            tool.description.clone(),
            schema_str,
            tool_risk_for_name(&tool.name),
        )
        .with_server_id(server_id.clone());

        if is_native {
            let cid = connector_id.clone();
            let fallback_cred = credential.clone();
            let fallback_meta = metadata.clone();
            let tname = tool.name.clone();
            let owner_uid = gpui_telegram_core::types::UserId(conn.user_id);
            let app_id = conn.dto.app_id.clone();
            let db_for_call = db_opt.clone();
            let reg_for_call = Arc::clone(mcp_registry);
            let handler: McpToolHandler = Arc::new(move |args: Value| {
                let cid = cid.clone();
                let fallback_cred = fallback_cred.clone();
                let fallback_meta = fallback_meta.clone();
                let tname = tname.clone();
                let app_id = app_id.clone();
                let db_for_call = db_for_call.clone();
                let reg_for_call = Arc::clone(&reg_for_call);
                run_async_blocking(async move {
                    let mut live_hydrated = db_for_call.as_ref().and_then(|db| {
                        db.get_marketplace_user_connection_with_secret(owner_uid, &app_id)
                            .ok()
                            .flatten()
                    });
                    let (cred, meta) = match &live_hydrated {
                        Some(h) => (h.secret.credential.clone(), h.dto.metadata.clone()),
                        None => (fallback_cred, fallback_meta),
                    };
                    let client = if should_skip_native_connector_http_ssrf(
                        &cid,
                        Some(cred.as_str()),
                        &meta,
                    ) {
                        build_http_client()
                    } else if let Some(base_url) = resolve_native_connector_base_url(&cid, &meta) {
                        ssrf_client_for_url(&base_url, allow_private_nets)
                            .await
                            .map_err(|reason| format!("SSRF blocked: {reason}"))?
                    } else {
                        build_http_client()
                    };
                    match execute_native_connector_tool(&client, &cid, &cred, &meta, &tname, &args)
                        .await
                    {
                        Ok(val) => Ok(val),
                        Err(MarketplaceDriverError::Unauthorized(err_detail)) => {
                            if cid == "github" {
                                if let (Some(db), Some(h)) = (&db_for_call, &mut live_hydrated) {
                                    if try_refresh_github_connection_and_persist(
                                        &client,
                                        db,
                                        &reg_for_call,
                                        owner_uid,
                                        h,
                                        allow_private_nets,
                                    )
                                    .await
                                    {
                                        return execute_native_connector_tool(
                                            &client,
                                            &cid,
                                            &h.secret.credential,
                                            &h.dto.metadata,
                                            &tname,
                                            &args,
                                        )
                                        .await
                                        .map_err(|e| redact_secrets(&e.to_string()));
                                    }
                                }
                            }
                            let msg = if cid == "github" {
                                "GitHub API HTTP 401: Bad credentials. Reconnect or click Refresh in Marketplace > Apps > GitHub."
                                    .to_string()
                            } else {
                                redact_secrets(&err_detail)
                            };
                            if let Some(db) = &db_for_call {
                                mark_connection_unhealthy_in_db_and_registry(
                                    db,
                                    &reg_for_call,
                                    owner_uid,
                                    &app_id,
                                    "needs_reauth",
                                    Some("http_401_bad_credentials"),
                                    &msg,
                                );
                            }
                            Err(msg)
                        }
                        Err(e) => Err(redact_secrets(&e.to_string())),
                    }
                })
            });
            reg.register_with_handler(def, handler);
        } else if is_http_mcp_transport(&conn.dto.transport)
            && conn.dto.metadata.get("local_only").map(String::as_str) != Some("true")
            && (endpoint.starts_with("http://") || endpoint.starts_with("https://"))
        {
            let fallback_ep = endpoint.clone();
            let sname = server_name.clone();
            let fallback_hdrs = headers.clone();
            let tname = tool.name.clone();
            let owner_uid = gpui_telegram_core::types::UserId(conn.user_id);
            let app_id = conn.dto.app_id.clone();
            let db_for_call = db_opt.clone();
            let reg_for_call = Arc::clone(mcp_registry);
            let handler: McpToolHandler = Arc::new(move |args: Value| {
                let fallback_ep = fallback_ep.clone();
                let sname = sname.clone();
                let fallback_hdrs = fallback_hdrs.clone();
                let tname = tname.clone();
                let app_id = app_id.clone();
                let db_for_call = db_for_call.clone();
                let reg_for_call = Arc::clone(&reg_for_call);
                run_async_blocking(async move {
                    let mut live_hydrated = db_for_call.as_ref().and_then(|db| {
                        db.get_marketplace_user_connection_with_secret(owner_uid, &app_id)
                            .ok()
                            .flatten()
                    });
                    let (ep, hdrs) = match &live_hydrated {
                        Some(h) => (
                            h.dto.endpoint.clone().unwrap_or(fallback_ep),
                            h.secret
                                .headers
                                .iter()
                                .map(|kv| McpKeyValue {
                                    key: kv.key.clone(),
                                    value: kv.value.clone(),
                                })
                                .collect(),
                        ),
                        None => (fallback_ep, fallback_hdrs),
                    };
                    let client = ssrf_client_for_url(&ep, allow_private_nets)
                        .await
                        .map_err(|reason| format!("SSRF blocked: {reason}"))?;
                    let args_obj = if args.is_object() { args } else { json!({}) };
                    let rpc_params = json!({ "name": tname, "arguments": args_obj });
                    match call_http_mcp_endpoint_jsonrpc(
                        &client,
                        &sname,
                        &ep,
                        &hdrs,
                        "tools/call",
                        rpc_params.clone(),
                    )
                    .await
                    {
                        Ok(val) => Ok(val),
                        Err((MarketplaceDriverError::Unauthorized(err_detail), _)) => {
                            if let (Some(db), Some(h)) = (&db_for_call, &mut live_hydrated) {
                                if try_refresh_http_mcp_connection_and_persist(
                                    db,
                                    &reg_for_call,
                                    owner_uid,
                                    h,
                                    allow_private_nets,
                                )
                                .await
                                {
                                    let refreshed_hdrs: Vec<McpKeyValue> = h
                                        .secret
                                        .headers
                                        .iter()
                                        .map(|kv| McpKeyValue {
                                            key: kv.key.clone(),
                                            value: kv.value.clone(),
                                        })
                                        .collect();
                                    return call_http_mcp_endpoint_jsonrpc(
                                        &client,
                                        &sname,
                                        &ep,
                                        &refreshed_hdrs,
                                        "tools/call",
                                        rpc_params,
                                    )
                                    .await
                                    .map_err(|(e, _)| redact_secrets(&e.to_string()));
                                }
                                let msg = redact_secrets(&err_detail);
                                mark_connection_unhealthy_in_db_and_registry(
                                    db,
                                    &reg_for_call,
                                    owner_uid,
                                    &app_id,
                                    "needs_reauth",
                                    Some("http_401_bad_credentials"),
                                    &msg,
                                );
                                return Err(msg);
                            }
                            Err(redact_secrets(&err_detail))
                        }
                        Err((e, _)) => Err(redact_secrets(&e.to_string())),
                    }
                })
            });
            reg.register_with_handler(def, handler);
        } else {
            // Locally-executed STDIO/local_http desktop MCP server: expose definition metadata cleanly.
            reg.register(def);
        }
    }

    reg.upsert_integration(ConnectedIntegrationSummary {
        app_id: conn.dto.app_id.clone(),
        name: conn.dto.name.clone(),
        provider: connector_id,
        kind: conn.dto.kind.clone(),
        status: conn.dto.status.clone(),
        account_label: conn.dto.account_label.clone(),
        endpoint: conn.dto.endpoint.clone(),
        transport: conn.dto.transport.clone(),
        tool_names: registered_tool_names,
        detail_summary,
        updated_at_ms: conn.dto.verified_at_ms.unwrap_or(conn.dto.connected_at_ms),
        health_state,
        error_code,
        last_error: conn.dto.last_error.clone(),
        requires_reauth,
        recovery_hint,
    });
}

fn run_async_blocking<F, T>(fut: F) -> std::result::Result<T, String>
where
    F: std::future::Future<Output = std::result::Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            return tokio::task::block_in_place(|| handle.block_on(fut));
        }
        return std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("Failed to construct runtime for MCP tool call: {e}"))?;
            rt.block_on(fut)
        })
        .join()
        .map_err(|_| "MCP tool worker thread panicked".to_string())?;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to construct runtime for MCP tool call: {e}"))?;
    rt.block_on(fut)
}

/// Restores all persisted marketplace connections (healthy AND unhealthy `needs_reauth`/`error`
/// rows) into `mcp_registry` on boot (defaults to strict `allow_private_nets = false`).
pub fn hydrate_marketplace_connections_into_mcp_registry(
    db: &Arc<ServerDatabase>,
    mcp_registry: &Arc<RwLock<McpRegistry>>,
) -> usize {
    hydrate_marketplace_connections_into_mcp_registry_with_ssrf(db, mcp_registry, false)
}

/// Restores all persisted marketplace connections into `mcp_registry` with explicit SSRF policy.
pub fn hydrate_marketplace_connections_into_mcp_registry_with_ssrf(
    db: &Arc<ServerDatabase>,
    mcp_registry: &Arc<RwLock<McpRegistry>>,
    allow_private_nets: bool,
) -> usize {
    let Ok(rows) = db.list_all_marketplace_connections_with_secrets() else {
        return 0;
    };
    let count = rows.len();
    for conn in &rows {
        register_live_connection_in_mcp_registry_with_policy(
            mcp_registry,
            Some(Arc::clone(db)),
            conn,
            allow_private_nets,
        );
    }
    count
}

fn sync_mcp_servers_db_row(
    db: &ServerDatabase,
    owner_user_id: u64,
    conn: &MarketplaceConnectionDto,
    server_id: &str,
) {
    let defs: Vec<McpToolDefinition> = conn
        .discovered_tools
        .iter()
        .map(|t| {
            McpToolDefinition::new(
                t.name.clone(),
                t.description.clone(),
                serde_json::to_string(&t.input_schema).unwrap_or_else(|_| "{}".into()),
                tool_risk_for_name(&t.name),
            )
            .with_server_id(server_id.to_string())
        })
        .collect();
    let endpoint = conn.endpoint.as_deref().unwrap_or("");
    let tools_val = serde_json::to_value(&defs).unwrap_or_else(|_| json!([]));
    let _ = db.upsert_mcp_server_for_user(
        owner_user_id,
        server_id,
        &conn.name,
        endpoint,
        &conn.status,
        &tools_val,
    );
}

/// `GET /api/v1/marketplace/catalog` — returns full server-published OpenBot Marketplace catalog
/// from SQLite along with real install counts and the caller's live verified connections.
pub async fn marketplace_catalog_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let apps = match state.db.list_marketplace_apps(None, None) {
        Ok(list) => list,
        Err(err) => return map_telegram_err(err),
    };
    let agents = match state.db.list_marketplace_agents() {
        Ok(list) => list,
        Err(err) => return map_telegram_err(err),
    };
    let skills = match state.db.list_marketplace_skills() {
        Ok(list) => list,
        Err(err) => return map_telegram_err(err),
    };
    let connections = match state.db.list_marketplace_user_connections(auth.user_id) {
        Ok(list) => list,
        Err(err) => return map_telegram_err(err),
    };

    let total_apps = apps.len();
    let total_connectors = apps.iter().filter(|a| a.kind == "connector").count();
    let total_plugins = apps.iter().filter(|a| a.kind == "plugin").count();
    let total_published_custom = apps.iter().filter(|a| a.kind == "custom_published").count();

    (
        StatusCode::OK,
        Json(MarketplaceCatalogResponse {
            apps,
            agents,
            skills,
            connections,
            total_apps,
            total_connectors,
            total_plugins,
            total_published_custom,
            synced_at_ms: Utc::now().timestamp_millis(),
        }),
    )
        .into_response()
}

/// `GET /api/v1/marketplace/apps` — search/filter published connectors & MCP plugins in SQLite.
pub async fn marketplace_apps_list(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let category = params.get("category").map(String::as_str);
    let q = params.get("q").map(String::as_str);
    match state.db.list_marketplace_apps(category, q) {
        Ok(apps) => (
            StatusCode::OK,
            Json(json!({ "apps": apps, "total": apps.len() })),
        )
            .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/marketplace/apps` — publishes a real new connector / MCP server into `marketplace_apps`.
pub async fn marketplace_apps_publish(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let req: PublishMarketplaceAppRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Malformed publish payload: {e}"),
            );
        }
    };

    if req.transport.eq_ignore_ascii_case("http") {
        if let Some(ref target_url) = req.url {
            let client =
                match ssrf_client_for_url(target_url, state.config.ssrf_allow_private_nets).await {
                    Ok(c) => c,
                    Err(reason) => return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason),
                };
            if req.verify_before_publish {
                let probe =
                    probe_http_mcp_endpoint(&client, "publish-probe", &req.name, target_url, &[])
                        .await;
                if probe.status == "error" {
                    return err_resp(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "mcp_unreachable",
                        probe.error.as_deref().unwrap_or(
                            "Failed to reach MCP server endpoint during pre-publish verification.",
                        ),
                    );
                }
            }
        } else if req.verify_before_publish {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_url",
                "HTTP MCP connector requires a valid url.",
            );
        }
    }

    let mut urls = Vec::new();
    if let Some(ref w) = req.website_url {
        if !w.trim().is_empty() {
            urls.push(w.trim().to_string());
        }
    }
    if let Some(ref u) = req.url {
        if !u.trim().is_empty() {
            urls.push(u.trim().to_string());
        }
    }
    let submission = fabushi_harness::moderation::ModerationSubmission {
        domain: gpui_telegram_proto::ModerationContentDomain::MarketplaceApp,
        target_id: req
            .slug
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| req.name.trim().to_string()),
        visibility: req.visibility,
        author_user_id: Some(auth.user_id.0 as i64),
        title: req.name.trim().to_string(),
        summary_or_body: format!(
            "{}\n\n{}",
            req.tagline.trim(),
            req.description.as_deref().unwrap_or("")
        ),
        urls,
        artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
            name: "mcp_config.json".to_string(),
            content: json!({
                "transport": req.transport,
                "url": req.url,
                "command": req.command,
                "args": req.args,
            })
            .to_string(),
        }],
        metadata_json: Some(json!({
            "category": req.category,
            "auth_kind": req.auth_kind,
        })),
    };
    let mod_outcome = match crate::routes::moderation::moderate_public_content(
        &state,
        auth.user_id,
        &submission,
    )
    .await
    {
        Ok(o) => o,
        Err(resp) => return resp,
    };

    let creator_name = state
        .db
        .get_user(auth.user_id)
        .ok()
        .flatten()
        .map(|u| {
            u.username
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(u.first_name)
        })
        .unwrap_or_else(|| format!("user_{}", auth.user_id.0));

    match state
        .db
        .publish_custom_marketplace_app_with_moderation(
            auth.user_id,
            &creator_name,
            &req,
            Some(mod_outcome.verdict()),
        )
    {
        Ok(listing) => (StatusCode::CREATED, Json(listing)).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `GET /api/v1/marketplace/connections` — lists caller's real connections from SQLite.
pub async fn marketplace_connections_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state.db.list_marketplace_user_connections(auth.user_id) {
        Ok(connections) => (
            StatusCode::OK,
            Json(json!({ "connections": connections, "total": connections.len() })),
        )
            .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/marketplace/connections/connect` — live-verifies a native connector or MCP server,
/// persists encrypted credentials, increments real `install_count`, and registers live executable
/// tools directly into `AppState::mcp_registry`.
pub async fn marketplace_connections_connect(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let req: ConnectMarketplaceAppRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Malformed connect payload: {e}"),
            );
        }
    };

    let app_id = req.app_id.trim();
    if app_id.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_app_id",
            "app_id is required.",
        );
    }

    let viewer_uid = Some(auth.user_id.0 as i64);
    let listing = state
        .db
        .get_marketplace_app_for_viewer(app_id, viewer_uid)
        .ok()
        .flatten()
        .or_else(|| {
            req.slug
                .as_deref()
                .and_then(|s| state.db.get_marketplace_app_for_viewer(s, viewer_uid).ok().flatten())
        });

    let effective_kind = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| listing.as_ref().map(|l| l.kind.as_str()))
        .unwrap_or(if app_id.starts_with("connector:") {
            "connector"
        } else if app_id.starts_with("custom:") {
            "custom"
        } else {
            "plugin"
        })
        .to_string();

    let effective_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| listing.as_ref().map(|l| l.name.as_str()))
        .unwrap_or(app_id)
        .to_string();

    let server_id = mcp_server_id_for_user_app(auth.user_id.0, app_id);
    let now_ms = Utc::now().timestamp_millis();

    // Branch A: Native OpenBot Connector (`Slack`, `Discord`, `Telegram`, `WhatsApp`, `GitHub`, `X`, Vault CLIs)
    if effective_kind == "connector" {
        let connector_id = app_id
            .strip_prefix("connector:")
            .or(req.slug.as_deref())
            .unwrap_or(app_id)
            .to_ascii_lowercase();
        let is_local_vault_cli = matches!(
            connector_id.as_str(),
            "onepassword" | "bitwarden" | "protonpass"
        );

        let (verified_account, status, endpoint, tools_proto, out_meta, verified_at_ms) =
            if is_local_vault_cli && !req.verify_live && !req.local_discovered_tools.is_empty() {
                let mut m = req.metadata.clone();
                m.insert("connector_id".into(), connector_id.clone());
                (
                    req.account_label
                        .clone()
                        .unwrap_or_else(|| effective_name.clone()),
                    "connected".to_string(),
                    format!("cli://{connector_id}"),
                    req.local_discovered_tools.clone(),
                    m,
                    Some(now_ms),
                )
            } else {
                let client = if should_skip_native_connector_http_ssrf(
                    &connector_id,
                    req.credential.as_deref(),
                    &req.metadata,
                ) {
                    build_http_client()
                } else if let Some(base_url) =
                    resolve_native_connector_base_url(&connector_id, &req.metadata)
                {
                    match ssrf_client_for_url(&base_url, state.config.ssrf_allow_private_nets).await
                    {
                        Ok(c) => c,
                        Err(reason) => {
                            return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason);
                        }
                    }
                } else {
                    build_http_client()
                };
                match verify_native_connector(
                    &client,
                    &connector_id,
                    req.account_label.as_deref().unwrap_or(""),
                    req.credential.as_deref(),
                    &req.metadata,
                )
                .await
                {
                    Ok(v) => (
                        v.verified_account,
                        v.status,
                        v.endpoint,
                        to_proto_tools(&v.tools),
                        v.metadata,
                        Some(now_ms),
                    ),
                    Err(err) => {
                        return err_resp(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "connector_verification_failed",
                            &redact_secrets(&err.to_string()),
                        );
                    }
                }
            };

        let existing_refresh_token = state
            .db
            .get_marketplace_user_connection_with_secret(auth.user_id, app_id)
            .ok()
            .flatten()
            .and_then(|prev| prev.secret.refresh_token)
            .filter(|s| !s.trim().is_empty());
        let effective_refresh_token = req
            .refresh_token
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or(existing_refresh_token);

        let secret = StoredConnectorSecret {
            credential: req.credential.clone().unwrap_or_default(),
            headers: Vec::new(),
            env: Vec::new(),
            command: None,
            args: Vec::new(),
            refresh_token: effective_refresh_token,
        };
        let transport = if is_local_vault_cli { "stdio" } else { "http" };
        let dto = match state.db.upsert_marketplace_user_connection(
            auth.user_id,
            app_id,
            "connector",
            &effective_name,
            &status,
            Some(&verified_account),
            Some(&endpoint),
            transport,
            Some(&server_id),
            &secret,
            &out_meta,
            &tools_proto,
            None,
            verified_at_ms,
        ) {
            Ok(d) => d,
            Err(err) => return map_telegram_err(err),
        };
        let install_count = state
            .db
            .increment_marketplace_app_installs(app_id)
            .unwrap_or(0);
        sync_mcp_servers_db_row(&state.db, auth.user_id.0, &dto, &server_id);
        register_live_connection_in_mcp_registry_with_policy(
            &state.mcp_registry,
            Some(Arc::clone(&state.db)),
            &HydratedMarketplaceConnection {
                user_id: auth.user_id.0,
                dto: dto.clone(),
                secret,
            },
            state.config.ssrf_allow_private_nets,
        );
        state
            .mcp_sessions
            .notify_tools_list_changed_for_user(auth.user_id.0);
        return (
            StatusCode::OK,
            Json(ConnectMarketplaceAppResponse {
                connection: dto,
                install_count,
                requires_oauth: false,
                www_authenticate: None,
                local_access_token: None,
            }),
        )
            .into_response();
    }

    // Branch B: Upstream Fabushi MCP Plugin, User-Published Connector, or Custom STDIO/HTTP MCP Server
    let effective_transport = req
        .transport
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| listing.as_ref().map(|l| l.transport.as_str()))
        .unwrap_or("http")
        .to_ascii_lowercase();

    let mut headers: Vec<MarketplaceEnvPairDto> = req.headers.clone();
    let mut env_pairs: Vec<MarketplaceEnvPairDto> =
        listing.as_ref().map(|l| l.env.clone()).unwrap_or_default();

    if let Some(ref l) = listing {
        for field in &l.auth_fields {
            let val = req
                .auth_values
                .get(&field.id)
                .map(|s| s.trim())
                .unwrap_or("");
            if val.is_empty() && !field.optional && req.verify_live {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "missing_credential",
                    &format!("Missing required credential field '{}'.", field.label),
                );
            }
            if val.is_empty() {
                continue;
            }
            let full_val = match &field.prefix {
                Some(pref) if !val.starts_with(pref) => format!("{pref}{val}"),
                _ => val.to_string(),
            };
            if let Some(ref hdr) = field.header {
                headers.push(MarketplaceEnvPairDto {
                    key: hdr.clone(),
                    value: full_val,
                });
            } else if let Some(ref env_k) = field.env {
                env_pairs.push(MarketplaceEnvPairDto {
                    key: env_k.clone(),
                    value: full_val,
                });
            }
        }
    }

    if let Some(sec) = req
        .auth_values
        .get("__oauth_client_secret")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        env_pairs.retain(|p| p.key != INTERNAL_OAUTH_CLIENT_SECRET_ENV_KEY);
        env_pairs.push(MarketplaceEnvPairDto {
            key: INTERNAL_OAUTH_CLIENT_SECRET_ENV_KEY.to_string(),
            value: sec.to_string(),
        });
    }

    if let Some(tok) = req
        .auth_values
        .get("oauth_token")
        .or(req.credential.as_ref())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !headers
            .iter()
            .any(|h| h.key.eq_ignore_ascii_case("authorization"))
        {
            headers.push(MarketplaceEnvPairDto {
                key: "Authorization".into(),
                value: if tok.to_ascii_lowercase().starts_with("bearer ") {
                    tok.to_string()
                } else {
                    format!("Bearer {tok}")
                },
            });
        }
    }

    let endpoint = req
        .override_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| listing.as_ref().and_then(|l| l.url.clone()))
        .or_else(|| req.command.clone())
        .or_else(|| listing.as_ref().and_then(|l| l.command.clone()));

    let mut out_metadata = req.metadata.clone();
    let is_local_http_listing = listing
        .as_ref()
        .is_some_and(|l| l.auth_kind.eq_ignore_ascii_case("local"));
    let is_local_http_request = effective_transport == "local_http"
        || (effective_transport == "http"
            && !req.verify_live
            && (is_local_http_listing
                || out_metadata.get("local_only").map(String::as_str) == Some("true")
                || endpoint
                    .as_deref()
                    .is_some_and(fabushi_harness::mcp::is_loopback_url_str)));
    let stored_transport = if is_local_http_request {
        out_metadata.insert("local_only".to_string(), "true".to_string());
        "local_http".to_string()
    } else {
        effective_transport.clone()
    };

    let mut status = "connected".to_string();
    let mut discovered_tools = req.local_discovered_tools.clone();
    let mut last_error: Option<String> = None;
    let mut requires_oauth = false;
    let mut www_authenticate: Option<String> = None;
    let mut verified_at_ms = (!discovered_tools.is_empty()).then_some(now_ms);
    let local_verified = out_metadata.get("local_verified").map(String::as_str) == Some("true");

    if stored_transport == "local_http" || stored_transport == "stdio" {
        if discovered_tools.is_empty() && !local_verified {
            return err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "local_verification_required",
                "Local desktop MCP servers must be probed on the desktop client before marking connected.",
            );
        }
        verified_at_ms = Some(now_ms);
    } else if is_http_mcp_transport(&stored_transport) {
        if !req.verify_live {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "verification_required",
                "Remote HTTP MCP plugins must be verified live against the upstream endpoint (verifyLive: true).",
            );
        }
        if let Some(ref target_url) = endpoint {
            let client =
                match ssrf_client_for_url(target_url, state.config.ssrf_allow_private_nets).await {
                    Ok(c) => c,
                    Err(reason) => return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason),
                };
            let kv_headers: Vec<McpKeyValue> = headers
                .iter()
                .map(|h| McpKeyValue {
                    key: h.key.clone(),
                    value: h.value.clone(),
                })
                .collect();
            let probe = probe_http_mcp_endpoint(
                &client,
                &server_id,
                &effective_name,
                target_url,
                &kv_headers,
            )
            .await;
            match probe.status.as_str() {
                "ready" => {
                    status = "connected".to_string();
                    discovered_tools = to_proto_tools(&probe.tool_defs);
                    last_error = None;
                    verified_at_ms = Some(now_ms);
                }
                "needs_sign_in" => {
                    status = "needs_sign_in".to_string();
                    discovered_tools.clear();
                    last_error = probe.error;
                    requires_oauth = true;
                    www_authenticate = probe.www_authenticate;
                    verified_at_ms = None;
                }
                "needs_key" => {
                    return err_resp(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "mcp_auth_failed",
                        probe
                            .error
                            .as_deref()
                            .unwrap_or("MCP server rejected the supplied API key or token."),
                    );
                }
                _ => {
                    return err_resp(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "mcp_probe_failed",
                        probe
                            .error
                            .as_deref()
                            .unwrap_or("Failed to handshake with MCP server."),
                    );
                }
            }
        } else {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "missing_endpoint",
                "HTTP MCP plugin is missing its endpoint URL.",
            );
        }
    }

    let existing_mcp_refresh = state
        .db
        .get_marketplace_user_connection_with_secret(auth.user_id, app_id)
        .ok()
        .flatten()
        .and_then(|prev| prev.secret.refresh_token)
        .filter(|s| !s.trim().is_empty());
    let secret = StoredConnectorSecret {
        credential: req.credential.clone().unwrap_or_default(),
        headers,
        env: env_pairs,
        command: req
            .command
            .clone()
            .or_else(|| listing.as_ref().and_then(|l| l.command.clone())),
        args: if !req.args.is_empty() {
            req.args.clone()
        } else {
            listing.as_ref().map(|l| l.args.clone()).unwrap_or_default()
        },
        refresh_token: req
            .refresh_token
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or(existing_mcp_refresh),
    };

    let account_label = req
        .account_label
        .clone()
        .or_else(|| endpoint.clone())
        .or_else(|| Some(effective_name.clone()));

    let dto = match state.db.upsert_marketplace_user_connection(
        auth.user_id,
        app_id,
        &effective_kind,
        &effective_name,
        &status,
        account_label.as_deref(),
        endpoint.as_deref(),
        &stored_transport,
        Some(&server_id),
        &secret,
        &out_metadata,
        &discovered_tools,
        last_error.as_deref(),
        verified_at_ms,
    ) {
        Ok(d) => d,
        Err(err) => return map_telegram_err(err),
    };

    let install_count = if status == "connected" {
        sync_mcp_servers_db_row(&state.db, auth.user_id.0, &dto, &server_id);
        register_live_connection_in_mcp_registry_with_policy(
            &state.mcp_registry,
            Some(Arc::clone(&state.db)),
            &HydratedMarketplaceConnection {
                user_id: auth.user_id.0,
                dto: dto.clone(),
                secret,
            },
            state.config.ssrf_allow_private_nets,
        );
        state
            .mcp_sessions
            .notify_tools_list_changed_for_user(auth.user_id.0);
        state
            .db
            .increment_marketplace_app_installs(app_id)
            .unwrap_or(0)
    } else {
        listing.map(|l| l.install_count).unwrap_or(0)
    };

    (
        StatusCode::OK,
        Json(ConnectMarketplaceAppResponse {
            connection: dto,
            install_count,
            requires_oauth,
            www_authenticate,
            local_access_token: None,
        }),
    )
        .into_response()
}

/// `POST /api/v1/marketplace/connections/{app_id}/probe` — live re-probes a stored connection.
pub async fn marketplace_connection_probe(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
) -> Response {
    let Some(mut hydrated) = (match state
        .db
        .get_marketplace_user_connection_with_secret(auth.user_id, &app_id)
    {
        Ok(v) => v,
        Err(err) => return map_telegram_err(err),
    }) else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Connection not found.");
    };

    let now_ms = Utc::now().timestamp_millis();
    let server_id = hydrated
        .dto
        .mcp_server_id
        .clone()
        .unwrap_or_else(|| mcp_server_id_for_user_app(auth.user_id.0, &app_id));

    if hydrated.dto.kind == "connector" {
        let connector_id = hydrated
            .dto
            .metadata
            .get("connector_id")
            .cloned()
            .unwrap_or_else(|| {
                app_id
                    .strip_prefix("connector:")
                    .unwrap_or(&app_id)
                    .to_string()
            });
        let cred_opt =
            (!hydrated.secret.credential.is_empty()).then_some(hydrated.secret.credential.as_str());
        let client = if should_skip_native_connector_http_ssrf(
            &connector_id,
            cred_opt,
            &hydrated.dto.metadata,
        ) {
            build_http_client()
        } else if let Some(base_url) =
            resolve_native_connector_base_url(&connector_id, &hydrated.dto.metadata)
        {
            match ssrf_client_for_url(&base_url, state.config.ssrf_allow_private_nets).await {
                Ok(c) => c,
                Err(reason) => return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason),
            }
        } else {
            build_http_client()
        };
        let mut verify_res = verify_native_connector(
            &client,
            &connector_id,
            hydrated.dto.account_label.as_deref().unwrap_or(""),
            cred_opt,
            &hydrated.dto.metadata,
        )
        .await;
        if verify_res.is_err() && connector_id == "github" {
            if try_refresh_github_token_in_place(&client, &mut hydrated).await {
                verify_res = verify_native_connector(
                    &client,
                    &connector_id,
                    hydrated.dto.account_label.as_deref().unwrap_or(""),
                    Some(hydrated.secret.credential.as_str()),
                    &hydrated.dto.metadata,
                )
                .await;
            }
        }
        match verify_res {
            Ok(v) => {
                let tools_proto = to_proto_tools(&v.tools);
                let dto = match state.db.upsert_marketplace_user_connection(
                    auth.user_id,
                    &app_id,
                    "connector",
                    &hydrated.dto.name,
                    &v.status,
                    Some(&v.verified_account),
                    Some(&v.endpoint),
                    &hydrated.dto.transport,
                    Some(&server_id),
                    &hydrated.secret,
                    &v.metadata,
                    &tools_proto,
                    None,
                    Some(now_ms),
                ) {
                    Ok(d) => d,
                    Err(err) => return map_telegram_err(err),
                };
                let synced_local_token = (connector_id == "github"
                    && !hydrated.secret.credential.trim().is_empty())
                .then(|| hydrated.secret.credential.clone());
                sync_mcp_servers_db_row(&state.db, auth.user_id.0, &dto, &server_id);
                register_live_connection_in_mcp_registry_with_policy(
                    &state.mcp_registry,
                    Some(Arc::clone(&state.db)),
                    &HydratedMarketplaceConnection {
                        user_id: auth.user_id.0,
                        dto: dto.clone(),
                        secret: hydrated.secret,
                    },
                    state.config.ssrf_allow_private_nets,
                );
                state
                    .mcp_sessions
                    .notify_tools_list_changed_for_user(auth.user_id.0);
                return (
                    StatusCode::OK,
                    Json(ConnectMarketplaceAppResponse {
                        connection: dto,
                        install_count: state
                            .db
                            .get_marketplace_app_for_viewer(&app_id, Some(auth.user_id.0 as i64))
                            .ok()
                            .flatten()
                            .map(|a| a.install_count)
                            .unwrap_or(0),
                        requires_oauth: false,
                        www_authenticate: None,
                        local_access_token: synced_local_token,
                    }),
                )
                    .into_response();
            }
            Err(err) => {
                let is_unauth = matches!(err, MarketplaceDriverError::Unauthorized(_));
                let next_status = if is_unauth { "needs_reauth" } else { "error" };
                let err_code = if is_unauth {
                    Some("http_401_bad_credentials")
                } else {
                    Some("probe_failed")
                };
                let sanitized = redact_secrets(&err.to_string());
                mark_connection_unhealthy_in_db_and_registry(
                    &state.db,
                    &state.mcp_registry,
                    auth.user_id,
                    &app_id,
                    next_status,
                    err_code,
                    &sanitized,
                );
                state
                    .mcp_sessions
                    .notify_tools_list_changed_for_user(auth.user_id.0);
                return err_resp(StatusCode::UNPROCESSABLE_ENTITY, "probe_failed", &sanitized);
            }
        }
    }

    if !is_http_mcp_transport(&hydrated.dto.transport) {
        return (
            StatusCode::OK,
            Json(ConnectMarketplaceAppResponse {
                connection: hydrated.dto,
                install_count: 0,
                requires_oauth: false,
                www_authenticate: None,
                local_access_token: None,
            }),
        )
            .into_response();
    }

    let endpoint = hydrated.dto.endpoint.clone().unwrap_or_default();
    let client = match ssrf_client_for_url(&endpoint, state.config.ssrf_allow_private_nets).await {
        Ok(c) => c,
        Err(reason) => return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", &reason),
    };
    let kv_headers: Vec<McpKeyValue> = hydrated
        .secret
        .headers
        .iter()
        .map(|h| McpKeyValue {
            key: h.key.clone(),
            value: h.value.clone(),
        })
        .collect();
    let mut probe = probe_http_mcp_endpoint(
        &client,
        &server_id,
        &hydrated.dto.name,
        &endpoint,
        &kv_headers,
    )
    .await;
    if matches!(probe.status.as_str(), "needs_sign_in" | "needs_key")
        && try_refresh_http_mcp_token_in_place(&mut hydrated, state.config.ssrf_allow_private_nets)
            .await
    {
        let refreshed_headers: Vec<McpKeyValue> = hydrated
            .secret
            .headers
            .iter()
            .map(|h| McpKeyValue {
                key: h.key.clone(),
                value: h.value.clone(),
            })
            .collect();
        probe = probe_http_mcp_endpoint(
            &client,
            &server_id,
            &hydrated.dto.name,
            &endpoint,
            &refreshed_headers,
        )
        .await;
    }
    let next_status = if probe.status == "ready" {
        "connected"
    } else {
        probe.status.as_str()
    };
    let tools_proto = to_proto_tools(&probe.tool_defs);
    let verified_at = (next_status == "connected").then_some(now_ms);
    let dto = match state.db.upsert_marketplace_user_connection(
        auth.user_id,
        &app_id,
        &hydrated.dto.kind,
        &hydrated.dto.name,
        next_status,
        hydrated.dto.account_label.as_deref(),
        hydrated.dto.endpoint.as_deref(),
        &hydrated.dto.transport,
        Some(&server_id),
        &hydrated.secret,
        &hydrated.dto.metadata,
        &tools_proto,
        probe.error.as_deref(),
        verified_at,
    ) {
        Ok(d) => d,
        Err(err) => return map_telegram_err(err),
    };
    sync_mcp_servers_db_row(&state.db, auth.user_id.0, &dto, &server_id);
    register_live_connection_in_mcp_registry_with_policy(
        &state.mcp_registry,
        Some(Arc::clone(&state.db)),
        &HydratedMarketplaceConnection {
            user_id: auth.user_id.0,
            dto: dto.clone(),
            secret: hydrated.secret,
        },
        state.config.ssrf_allow_private_nets,
    );
    state
        .mcp_sessions
        .notify_tools_list_changed_for_user(auth.user_id.0);

    (
        StatusCode::OK,
        Json(ConnectMarketplaceAppResponse {
            connection: dto,
            install_count: state
                .db
                .get_marketplace_app_for_viewer(&app_id, Some(auth.user_id.0 as i64))
                .ok()
                .flatten()
                .map(|a| a.install_count)
                .unwrap_or(0),
            requires_oauth: probe.status == "needs_sign_in",
            www_authenticate: probe.www_authenticate,
            local_access_token: None,
        }),
    )
        .into_response()
}

/// Executes a live tool call for a user's persisted Marketplace connection (native cloud connector
/// or remote Streamable HTTP MCP server), strictly scoped to `user_id` with encrypted credentials,
/// automatic GitHub App `ghu_*` / MCP OAuth 2.1 token refresh on HTTP 401, and optional SSRF/remote-only enforcement.
pub async fn execute_user_marketplace_connection_tool(
    state: &Arc<AppState>,
    user_id: gpui_telegram_core::types::UserId,
    app_id: &str,
    tool_name: &str,
    arguments: &Value,
    enforce_remote_ssrf: bool,
) -> std::result::Result<Value, String> {
    let mut hydrated = state
        .db
        .get_marketplace_user_connection_with_secret(user_id, app_id)
        .map_err(|e| redact_secrets(&e.to_string()))?
        .ok_or_else(|| format!("Connection `{app_id}` not found for this account."))?;

    if enforce_remote_ssrf && !hydrated.dto.status.eq_ignore_ascii_case("connected") {
        let hint = hydrated
            .dto
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| format!(" ({e})"))
            .unwrap_or_default();
        return Err(format!(
            "Connector `{}` is currently `{}`{hint}. Reconnect or refresh it in Fabushi Marketplace > Apps.",
            hydrated.dto.name, hydrated.dto.status
        ));
    }

    if hydrated.dto.kind == "connector" {
        let connector_id = connector_id_for_connection(&hydrated.dto);
        if enforce_remote_ssrf && !is_remote_executable_connector(&hydrated.dto) {
            return Err(format!(
                "Connector `{}` uses a local desktop CLI (`{}`) and cannot execute on the remote server.",
                hydrated.dto.name, hydrated.dto.transport
            ));
        }
        let client = if should_skip_native_connector_http_ssrf(
            &connector_id,
            Some(hydrated.secret.credential.as_str()),
            &hydrated.dto.metadata,
        ) {
            build_http_client()
        } else if let Some(base_url) =
            resolve_native_connector_base_url(&connector_id, &hydrated.dto.metadata)
        {
            ssrf_client_for_url(&base_url, state.config.ssrf_allow_private_nets)
                .await
                .map_err(|reason| format!("SSRF blocked: {reason}"))?
        } else {
            build_http_client()
        };

        match execute_native_connector_tool(
            &client,
            &connector_id,
            &hydrated.secret.credential,
            &hydrated.dto.metadata,
            tool_name,
            arguments,
        )
        .await
        {
            Ok(val) => Ok(val),
            Err(MarketplaceDriverError::Unauthorized(err_detail)) => {
                if connector_id == "github"
                    && try_refresh_github_connection_and_persist(
                        &client,
                        &state.db,
                        &state.mcp_registry,
                        user_id,
                        &mut hydrated,
                        state.config.ssrf_allow_private_nets,
                    )
                    .await
                {
                    execute_native_connector_tool(
                        &client,
                        &connector_id,
                        &hydrated.secret.credential,
                        &hydrated.dto.metadata,
                        tool_name,
                        arguments,
                    )
                    .await
                    .map_err(|e| redact_secrets(&e.to_string()))
                } else {
                    let msg = if connector_id == "github" {
                        "GitHub API HTTP 401: Bad credentials. Reconnect or click Refresh in Marketplace > Apps > GitHub."
                            .to_string()
                    } else {
                        redact_secrets(&err_detail)
                    };
                    mark_connection_unhealthy_in_db_and_registry(
                        &state.db,
                        &state.mcp_registry,
                        user_id,
                        app_id,
                        "needs_reauth",
                        Some("http_401_bad_credentials"),
                        &msg,
                    );
                    state
                        .mcp_sessions
                        .notify_tools_list_changed_for_user(user_id.0);
                    Err(msg)
                }
            }
            Err(e) => Err(redact_secrets(&e.to_string())),
        }
    } else if is_http_mcp_transport(&hydrated.dto.transport)
        && hydrated.dto.metadata.get("local_only").map(String::as_str) != Some("true")
    {
        let ep = hydrated
            .dto
            .endpoint
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        if ep.is_empty() {
            return Err(format!(
                "Connector `{}` is missing its HTTP MCP endpoint URL.",
                hydrated.dto.name
            ));
        }
        let client = ssrf_client_for_url(&ep, state.config.ssrf_allow_private_nets)
            .await
            .map_err(|reason| format!("SSRF blocked: {reason}"))?;
        let kv_headers: Vec<McpKeyValue> = hydrated
            .secret
            .headers
            .iter()
            .map(|h| McpKeyValue {
                key: h.key.clone(),
                value: h.value.clone(),
            })
            .collect();
        let args_obj = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        let rpc_params = json!({ "name": tool_name, "arguments": args_obj });
        let conn_name = hydrated.dto.name.clone();
        match call_http_mcp_endpoint_jsonrpc(
            &client,
            &conn_name,
            &ep,
            &kv_headers,
            "tools/call",
            rpc_params.clone(),
        )
        .await
        {
            Ok(val) => Ok(val),
            Err((MarketplaceDriverError::Unauthorized(err_detail), _)) => {
                if try_refresh_http_mcp_connection_and_persist(
                    &state.db,
                    &state.mcp_registry,
                    user_id,
                    &mut hydrated,
                    state.config.ssrf_allow_private_nets,
                )
                .await
                {
                    let refreshed_headers: Vec<McpKeyValue> = hydrated
                        .secret
                        .headers
                        .iter()
                        .map(|h| McpKeyValue {
                            key: h.key.clone(),
                            value: h.value.clone(),
                        })
                        .collect();
                    return call_http_mcp_endpoint_jsonrpc(
                        &client,
                        &conn_name,
                        &ep,
                        &refreshed_headers,
                        "tools/call",
                        rpc_params,
                    )
                    .await
                    .map_err(|(e, _)| redact_secrets(&e.to_string()));
                }
                let msg = redact_secrets(&err_detail);
                mark_connection_unhealthy_in_db_and_registry(
                    &state.db,
                    &state.mcp_registry,
                    user_id,
                    app_id,
                    "needs_reauth",
                    Some("http_401_bad_credentials"),
                    &msg,
                );
                state
                    .mcp_sessions
                    .notify_tools_list_changed_for_user(user_id.0);
                Err(msg)
            }
            Err((e, _)) => Err(redact_secrets(&e.to_string())),
        }
    } else {
        Err("Local desktop MCP servers (STDIO / local_http) execute directly on the user's desktop client.".to_string())
    }
}

/// `POST /api/v1/marketplace/connections/{app_id}/call` — executes a real live tool call against
/// the connected native API or Streamable HTTP MCP server, automatically refreshing expiring
/// GitHub App `ghu_*` tokens once on HTTP 401.
pub async fn marketplace_connection_call(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: CallMarketplaceToolRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Malformed tool call payload: {e}"),
            );
        }
    };
    let exists = match state
        .db
        .get_marketplace_user_connection_with_secret(auth.user_id, &app_id)
    {
        Ok(v) => v.is_some(),
        Err(err) => return map_telegram_err(err),
    };
    if !exists {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Connection not found.");
    }

    let res = execute_user_marketplace_connection_tool(
        &state,
        auth.user_id,
        &app_id,
        &req.tool_name,
        &req.arguments,
        false,
    )
    .await;

    match res {
        Ok(val) => (
            StatusCode::OK,
            Json(CallMarketplaceToolResponse {
                app_id,
                tool_name: req.tool_name,
                is_error: false,
                result: val,
            }),
        )
            .into_response(),
        Err(err_msg) => {
            if let Some(reason) = err_msg.strip_prefix("SSRF blocked: ") {
                return err_resp(StatusCode::BAD_REQUEST, "ssrf_blocked", reason);
            }
            (
                StatusCode::OK,
                Json(CallMarketplaceToolResponse {
                    app_id,
                    tool_name: req.tool_name,
                    is_error: true,
                    result: json!({ "error": err_msg }),
                }),
            )
                .into_response()
        }
    }
}

/// `DELETE /api/v1/marketplace/connections/{app_id}` — disconnects and unregisters live MCP tools.
pub async fn marketplace_connection_disconnect(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
) -> Response {
    match state
        .db
        .delete_marketplace_user_connection(auth.user_id, &app_id)
    {
        Ok(Some(mcp_server_id)) => {
            if !mcp_server_id.is_empty() {
                let _ = state
                    .db
                    .delete_mcp_server_for_user(auth.user_id.0, &mcp_server_id);
                if let Ok(mut reg) = state.mcp_registry.write() {
                    reg.remove_by_server_id(&mcp_server_id);
                    reg.remove_integration(&app_id);
                }
            } else if let Ok(mut reg) = state.mcp_registry.write() {
                reg.remove_integration(&app_id);
            }
            state
                .mcp_sessions
                .notify_tools_list_changed_for_user(auth.user_id.0);
            (
                StatusCode::OK,
                Json(json!({ "disconnected": true, "appId": app_id })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::OK,
            Json(json!({ "disconnected": false, "appId": app_id })),
        )
            .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/marketplace/agents/{slug}/install` — records a real agent install count increment.
pub async fn marketplace_agent_install(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    match state.db.increment_marketplace_agent_installs(&slug) {
        Ok(install_count) => (
            StatusCode::OK,
            Json(MarketplaceInstallResponse {
                slug,
                install_count,
            }),
        )
            .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/marketplace/skills/{slug}/install` — records a real skill install count increment.
pub async fn marketplace_skill_install(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Response {
    match state.db.increment_marketplace_skill_installs(&slug) {
        Ok(install_count) => (
            StatusCode::OK,
            Json(MarketplaceInstallResponse {
                slug,
                install_count,
            }),
        )
            .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

// ============================================================================
// 1:1 OpenBot OAuth Broker, CIMD Document & Hosted Connector Redirect Flow
// ============================================================================

const OAUTH_ATTEMPT_TTL_MS: i64 = 15 * 60 * 1000;

#[derive(Debug, Clone)]
pub struct PendingConnectorOAuthAttempt {
    pub attempt_id: String,
    pub user_id: gpui_telegram_core::UserId,
    pub connector_id: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
    pub return_url: Option<String>,
    pub pkce_verifier: Option<String>,
    pub app_slug: Option<String>,
    pub pair_code: Option<String>,
    pub bot_username: Option<String>,
    pub status: String,
    pub connection: Option<MarketplaceConnectionDto>,
    pub install_count: Option<u64>,
    pub error: Option<String>,
    pub local_access_token: Option<String>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Default)]
pub struct MarketplaceOAuthBroker {
    attempts: RwLock<HashMap<String, PendingConnectorOAuthAttempt>>,
}

impl MarketplaceOAuthBroker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, attempt: PendingConnectorOAuthAttempt) {
        let now_ms = Utc::now().timestamp_millis();
        if let Ok(mut guard) = self.attempts.write() {
            guard.retain(|_, v| v.expires_at_ms > now_ms - 60_000);
            guard.insert(attempt.attempt_id.clone(), attempt);
        }
    }

    pub fn get(&self, attempt_id: &str) -> Option<PendingConnectorOAuthAttempt> {
        let guard = self.attempts.read().ok()?;
        guard.get(attempt_id).cloned()
    }

    pub fn mark_connected(
        &self,
        attempt_id: &str,
        connection: MarketplaceConnectionDto,
        install_count: u64,
    ) {
        self.mark_connected_with_token(attempt_id, connection, install_count, None);
    }

    pub fn mark_connected_with_token(
        &self,
        attempt_id: &str,
        connection: MarketplaceConnectionDto,
        install_count: u64,
        local_access_token: Option<String>,
    ) {
        if let Ok(mut guard) = self.attempts.write() {
            if let Some(entry) = guard.get_mut(attempt_id) {
                entry.status = "connected".to_string();
                entry.connection = Some(connection);
                entry.install_count = Some(install_count);
                entry.error = None;
                entry.local_access_token = local_access_token;
            }
        }
    }

    pub fn mark_error(&self, attempt_id: &str, error: String) {
        if let Ok(mut guard) = self.attempts.write() {
            if let Some(entry) = guard.get_mut(attempt_id) {
                entry.status = "error".to_string();
                entry.error = Some(error);
            }
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn sanitize_loopback_return_url(raw: Option<&str>) -> Option<String> {
    let url_str = raw?.trim();
    let parsed = url::Url::parse(url_str).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    match parsed.host_str() {
        Some("127.0.0.1") | Some("localhost") => Some(parsed.to_string()),
        _ => None,
    }
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_oauth_result_html(title: &str, subtitle: &str, is_ok: bool) -> Html<String> {
    let badge_bg = if is_ok { "#10b981" } else { "#ef4444" };
    let badge_glyph = if is_ok { "✓" } else { "!" };
    let t = html_escape(title);
    let s = html_escape(subtitle);
    Html(format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{t} — Fabushi</title>
  <style>
    body {{
      margin: 0; min-height: 100vh; display: flex; align-items: center; justify-content: center;
      background: #0b0d12; color: #f3f4f6;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "PingFang SC", sans-serif;
    }}
    .card {{
      width: min(440px, 90vw); padding: 32px 28px; border-radius: 16px;
      background: #141821; border: 1px solid #262c3a; text-align: center;
      box-shadow: 0 24px 60px rgba(0,0,0,0.45);
    }}
    .badge {{
      width: 52px; height: 52px; margin: 0 auto 18px; border-radius: 50%;
      background: {badge_bg}; color: #fff; font-size: 26px; font-weight: 700;
      display: flex; align-items: center; justify-content: center;
    }}
    h1 {{ margin: 0 0 10px; font-size: 20px; font-weight: 600; }}
    p {{ margin: 0; font-size: 14px; line-height: 1.6; color: #9ca3af; }}
  </style>
</head>
<body>
  <div class="card">
    <div class="badge">{badge_glyph}</div>
    <h1>{t}</h1>
    <p>{s}</p>
  </div>
</body>
</html>"#
    ))
}

/// `GET /oauth/mcp-client.json` — serves the OAuth 2.1 Client ID Metadata Document (CIMD)
/// for Fabushi desktop MCP OAuth (`draft-ietf-oauth-client-id-metadata-document-00`), matching
/// OpenBot's `https://openbot.run/oauth/mcp-client.json`.
pub async fn marketplace_mcp_client_metadata(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let base_url = resolve_public_base_url(&headers, &state);
    let client_id = non_empty_env("MCP_CLIENT_METADATA_URL")
        .unwrap_or_else(|| format!("{base_url}/oauth/mcp-client.json"));
    let loopback_uri =
        format!("http://127.0.0.1:{MCP_OAUTH_PREFERRED_PORT}{MCP_OAUTH_REDIRECT_PATH}");
    let relay_uri = format!("{base_url}/oauth/mcp-callback");
    (
        StatusCode::OK,
        [(axum::http::header::CACHE_CONTROL, "public, max-age=3600")],
        Json(json!({
            "client_id": client_id,
            "client_name": "Fabushi",
            "client_uri": base_url,
            "redirect_uris": [loopback_uri, relay_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "application_type": "native"
        })),
    )
        .into_response()
}

/// `GET /oauth/mcp-callback` — relays browser OAuth callbacks to the local desktop loopback listener
/// (`http://127.0.0.1:28417/mcp-auth`) so HTTPS-only redirect URIs seamlessly complete local sign-in.
pub async fn marketplace_mcp_oauth_callback_relay(RawQuery(raw_query): RawQuery) -> Response {
    let loopback = format!("http://127.0.0.1:{MCP_OAUTH_PREFERRED_PORT}{MCP_OAUTH_REDIRECT_PATH}");
    if let Some(q) = raw_query.filter(|s| !s.trim().is_empty()) {
        return Redirect::temporary(&format!("{loopback}?{q}")).into_response();
    }
    (
        StatusCode::OK,
        render_oauth_result_html(
            "授权已返回",
            "如果桌面客户端未自动接管，请返回 Fabushi 继续操作。",
            true,
        ),
    )
        .into_response()
}

/// `GET /api/v1/marketplace/oauth/config` — exposes live OAuth/Device-Flow capabilities configured
/// on this server so the desktop Marketplace knows which 1-click browser redirects are ready.
pub async fn marketplace_oauth_config_get(
    _auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let (github_client_id, github_app_slug) = resolve_github_app_config();
    let github_oauth_enabled =
        !github_client_id.is_empty() && resolve_github_client_secret().is_some();
    let slack_oauth_enabled = non_empty_env("SLACK_CLIENT_ID").is_some()
        && non_empty_env("SLACK_CLIENT_SECRET").is_some();
    let discord_oauth_enabled = non_empty_env("DISCORD_CLIENT_ID").is_some()
        && non_empty_env("DISCORD_CLIENT_SECRET").is_some();
    let telegram_bot_username = if non_empty_env("TELEGRAM_CONNECTOR_BOT_TOKEN").is_some() {
        non_empty_env("TELEGRAM_CONNECTOR_BOT_USERNAME")
            .map(|u| u.trim_start_matches('@').to_string())
            .filter(|u| !u.is_empty())
    } else {
        None
    };
    let public_base_url = resolve_public_base_url(&headers, &state);
    let mcp_client_metadata_url = non_empty_env("MCP_CLIENT_METADATA_URL").or_else(|| {
        if public_base_url.starts_with("https://") {
            Some(format!("{public_base_url}/oauth/mcp-client.json"))
        } else {
            Some("https://connect.ombhrum.com/oauth/mcp-client.json".to_string())
        }
    });

    (
        StatusCode::OK,
        Json(MarketplaceOAuthConfigResponse {
            github_client_id,
            github_app_slug,
            github_oauth_enabled,
            slack_oauth_enabled,
            discord_oauth_enabled,
            telegram_bot_username,
            mcp_client_metadata_url,
            public_base_url,
        }),
    )
        .into_response()
}

/// `POST /api/v1/marketplace/oauth/{connector}/start` — initiates a real browser OAuth redirect
/// (GitHub / Slack / Discord) or deep-link pairing (Telegram) and returns an `attemptId` for live polling.
pub async fn marketplace_connector_oauth_start(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(connector): Path<String>,
    body: Bytes,
) -> Response {
    let req: StartConnectorOAuthRequest = if body.is_empty() {
        StartConnectorOAuthRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed connector OAuth start payload: {e}"),
                );
            }
        }
    };

    let cid = connector.trim().to_ascii_lowercase();
    let public_base_url = resolve_public_base_url(&headers, &state);
    let oauth_public_base_url = if public_base_url.starts_with("https://")
        || public_base_url.starts_with("http://127.0.0.1")
        || public_base_url.starts_with("http://localhost")
    {
        public_base_url.clone()
    } else {
        "https://connect.ombhrum.com".to_string()
    };
    let return_url = sanitize_loopback_return_url(req.return_url.as_deref());
    let attempt_id = uuid::Uuid::new_v4().simple().to_string();
    let expires_at_ms = Utc::now().timestamp_millis() + OAUTH_ATTEMPT_TTL_MS;
    let expires_in_secs = (OAUTH_ATTEMPT_TTL_MS / 1000) as u64;

    match cid.as_str() {
        "github" => {
            let (default_client_id, app_slug) = resolve_github_app_config();
            let custom_pair = match (
                req.custom_client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                req.custom_client_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(sec)) => Some((id.to_string(), sec.to_string())),
                _ => None,
            };
            let Some((client_id, client_secret)) = custom_pair.or_else(|| {
                let sec = resolve_github_client_secret()?;
                if default_client_id.is_empty() {
                    return None;
                }
                Some((default_client_id, sec))
            }) else {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "github_oauth_not_configured",
                    "服务端尚未配置 FABUSHI_GITHUB_CLIENT_SECRET，无法发起一键浏览器授权（可自动降级为 8 位设备验证码模式）。",
                );
            };
            let redirect_uri =
                format!("{oauth_public_base_url}/api/v1/marketplace/oauth/github/callback");
            let pkce = match generate_pkce_s256() {
                Ok(p) => p,
                Err(e) => {
                    return err_resp(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "pkce_generation_failed",
                        &format!("Failed to generate PKCE challenge: {e}"),
                    );
                }
            };
            let authorize_base = non_empty_env("GITHUB_OAUTH_AUTHORIZE_URL")
                .unwrap_or_else(|| GITHUB_OAUTH_AUTHORIZE_URL.to_string());
            let authorize_url = build_github_oauth_authorize_url_at(
                &authorize_base,
                &client_id,
                &redirect_uri,
                &attempt_id,
                Some(&pkce.code_challenge),
            );
            state
                .marketplace_oauth_broker
                .insert(PendingConnectorOAuthAttempt {
                    attempt_id: attempt_id.clone(),
                    user_id: auth.user_id,
                    connector_id: "github".into(),
                    client_id,
                    client_secret,
                    redirect_uri,
                    return_url,
                    pkce_verifier: Some(pkce.code_verifier),
                    app_slug: Some(app_slug),
                    pair_code: None,
                    bot_username: None,
                    status: "pending".into(),
                    connection: None,
                    install_count: None,
                    error: None,
                    local_access_token: None,
                    expires_at_ms,
                });
            (
                StatusCode::OK,
                Json(StartConnectorOAuthResponse {
                    attempt_id,
                    connector_id: "github".into(),
                    authorize_url,
                    expires_in_secs,
                    bot_username: None,
                    pair_code: None,
                }),
            )
                .into_response()
        }
        "slack" => {
            let custom_pair = match (
                req.custom_client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                req.custom_client_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(sec)) => Some((id.to_string(), sec.to_string())),
                _ => None,
            };
            let Some((client_id, client_secret)) = custom_pair.or_else(|| {
                Some((
                    non_empty_env("SLACK_CLIENT_ID")?,
                    non_empty_env("SLACK_CLIENT_SECRET")?,
                ))
            }) else {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "slack_oauth_not_configured",
                    "服务端尚未配置 SLACK_CLIENT_ID / SLACK_CLIENT_SECRET，请在向导中通过官方 Manifest 创建应用或填写自定义 Client ID / Secret。",
                );
            };
            let redirect_uri =
                format!("{oauth_public_base_url}/api/v1/marketplace/oauth/slack/callback");
            let authorize_url =
                build_slack_oauth_authorize_url(&client_id, &redirect_uri, &attempt_id);
            state
                .marketplace_oauth_broker
                .insert(PendingConnectorOAuthAttempt {
                    attempt_id: attempt_id.clone(),
                    user_id: auth.user_id,
                    connector_id: "slack".into(),
                    client_id,
                    client_secret,
                    redirect_uri,
                    return_url,
                    pkce_verifier: None,
                    app_slug: None,
                    pair_code: None,
                    bot_username: None,
                    status: "pending".into(),
                    connection: None,
                    install_count: None,
                    error: None,
                    local_access_token: None,
                    expires_at_ms,
                });
            (
                StatusCode::OK,
                Json(StartConnectorOAuthResponse {
                    attempt_id,
                    connector_id: "slack".into(),
                    authorize_url,
                    expires_in_secs,
                    bot_username: None,
                    pair_code: None,
                }),
            )
                .into_response()
        }
        "discord" => {
            let custom_pair = match (
                req.custom_client_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                req.custom_client_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(id), Some(sec)) => Some((id.to_string(), sec.to_string())),
                _ => None,
            };
            let Some((client_id, client_secret)) = custom_pair.or_else(|| {
                Some((
                    non_empty_env("DISCORD_CLIENT_ID")?,
                    non_empty_env("DISCORD_CLIENT_SECRET")?,
                ))
            }) else {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "discord_oauth_not_configured",
                    "服务端尚未配置 DISCORD_CLIENT_ID / DISCORD_CLIENT_SECRET，请在向导中填写自定义 Discord Application 凭据或 Bot Token。",
                );
            };
            let redirect_uri =
                format!("{oauth_public_base_url}/api/v1/marketplace/oauth/discord/callback");
            let authorize_url =
                build_discord_oauth_authorize_url(&client_id, &redirect_uri, &attempt_id);
            state
                .marketplace_oauth_broker
                .insert(PendingConnectorOAuthAttempt {
                    attempt_id: attempt_id.clone(),
                    user_id: auth.user_id,
                    connector_id: "discord".into(),
                    client_id,
                    client_secret,
                    redirect_uri,
                    return_url,
                    pkce_verifier: None,
                    app_slug: None,
                    pair_code: None,
                    bot_username: None,
                    status: "pending".into(),
                    connection: None,
                    install_count: None,
                    error: None,
                    local_access_token: None,
                    expires_at_ms,
                });
            (
                StatusCode::OK,
                Json(StartConnectorOAuthResponse {
                    attempt_id,
                    connector_id: "discord".into(),
                    authorize_url,
                    expires_in_secs,
                    bot_username: None,
                    pair_code: None,
                }),
            )
                .into_response()
        }
        "telegram" => {
            let Some(bot_token) = non_empty_env("TELEGRAM_CONNECTOR_BOT_TOKEN") else {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "telegram_bot_not_configured",
                    "服务端尚未配置托管 Telegram Bot（TELEGRAM_CONNECTOR_BOT_TOKEN / TELEGRAM_CONNECTOR_BOT_USERNAME），可使用自定义 @BotFather Token 连接。",
                );
            };
            let Some(bot_username) = non_empty_env("TELEGRAM_CONNECTOR_BOT_USERNAME")
                .map(|u| u.trim_start_matches('@').to_string())
                .filter(|u| !u.is_empty())
            else {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "telegram_bot_not_configured",
                    "服务端缺少 TELEGRAM_CONNECTOR_BOT_USERNAME 配置。",
                );
            };
            let pair_code = format!("fb_{}", &attempt_id[..12]);
            let is_group = req
                .place
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("group"));
            let authorize_url = build_self_hosted_bot_link_url(
                &oauth_public_base_url,
                &bot_username,
                &pair_code,
                is_group,
            );
            state
                .marketplace_oauth_broker
                .insert(PendingConnectorOAuthAttempt {
                    attempt_id: attempt_id.clone(),
                    user_id: auth.user_id,
                    connector_id: "telegram".into(),
                    client_id: bot_username.clone(),
                    client_secret: String::new(),
                    redirect_uri: String::new(),
                    return_url,
                    pkce_verifier: None,
                    app_slug: None,
                    pair_code: Some(pair_code.clone()),
                    bot_username: Some(bot_username.clone()),
                    status: "pending".into(),
                    connection: None,
                    install_count: None,
                    error: None,
                    local_access_token: None,
                    expires_at_ms,
                });

            // Background poller watches Telegram `getUpdates` for `/start <pair_code>`
            let bg_state = state.clone();
            let bg_attempt_id = attempt_id.clone();
            let bg_user_id = auth.user_id;
            let bg_code = pair_code.clone();
            let bg_bot_username = bot_username.clone();
            tokio::spawn(async move {
                let client = build_http_client();
                let tg_base = non_empty_env("TELEGRAM_API_BASE")
                    .unwrap_or_else(|| bg_state.config.normalized_public_base_url().to_string());
                let tg_base = tg_base.trim_end_matches('/');
                let mut offset: i64 = 0;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
                while tokio::time::Instant::now() < deadline {
                    if let Some(att) = bg_state.marketplace_oauth_broker.get(&bg_attempt_id) {
                        if att.status != "pending" {
                            return;
                        }
                    } else {
                        return;
                    }
                    let url = format!(
                        "{tg_base}/bot{bot_token}/getUpdates?timeout=5&limit=25&offset={offset}"
                    );
                    if let Ok(resp) = client.get(&url).send().await {
                        if let Ok(val) = resp.json::<Value>().await {
                            if let Some(arr) = val.get("result").and_then(Value::as_array) {
                                for upd in arr {
                                    if let Some(uid) = upd.get("update_id").and_then(Value::as_i64)
                                    {
                                        if uid >= offset {
                                            offset = uid + 1;
                                        }
                                    }
                                    let msg =
                                        upd.get("message").or_else(|| upd.get("channel_post"));
                                    let Some(msg) = msg else { continue };
                                    let text =
                                        msg.get("text").and_then(Value::as_str).unwrap_or("");
                                    if !text.contains(&bg_code) {
                                        continue;
                                    }
                                    let chat = msg.get("chat");
                                    let chat_id = chat
                                        .and_then(|c| c.get("id"))
                                        .and_then(Value::as_i64)
                                        .map(|i| i.to_string())
                                        .unwrap_or_default();
                                    let chat_title = chat
                                        .and_then(|c| {
                                            c.get("title")
                                                .or_else(|| c.get("username"))
                                                .or_else(|| c.get("first_name"))
                                                .and_then(Value::as_str)
                                        })
                                        .unwrap_or(&bg_bot_username)
                                        .to_string();
                                    let mut meta = BTreeMap::new();
                                    meta.insert("connector_id".into(), "telegram".into());
                                    meta.insert("bot_username".into(), bg_bot_username.clone());
                                    if !chat_id.is_empty() {
                                        meta.insert("chat_id".into(), chat_id.clone());
                                    }
                                    meta.insert("linked_chat_title".into(), chat_title.clone());
                                    meta.insert("auth_method".into(), "telegram_deep_link".into());
                                    let verified = verify_native_connector(
                                        &client,
                                        "telegram",
                                        &chat_title,
                                        Some(&bot_token),
                                        &meta,
                                    )
                                    .await;
                                    let (label, tools_proto, out_meta, ep) = match verified {
                                        Ok(v) => (
                                            format!("@{} ({})", bg_bot_username, chat_title),
                                            to_proto_tools(&v.tools),
                                            v.metadata,
                                            v.endpoint,
                                        ),
                                        Err(_) => (
                                            format!("@{}", bg_bot_username),
                                            to_proto_tools(&native_connector_tools("telegram")),
                                            meta,
                                            tg_base.to_string(),
                                        ),
                                    };
                                    let server_id = mcp_server_id_for_user_app(
                                        bg_user_id.0,
                                        "connector:telegram",
                                    );
                                    let secret = StoredConnectorSecret {
                                        credential: bot_token.clone(),
                                        headers: Vec::new(),
                                        env: Vec::new(),
                                        command: None,
                                        args: Vec::new(),
                                        refresh_token: None,
                                    };
                                    let now_ms = Utc::now().timestamp_millis();
                                    if let Ok(dto) = bg_state.db.upsert_marketplace_user_connection(
                                        bg_user_id,
                                        "connector:telegram",
                                        "connector",
                                        "Telegram",
                                        "connected",
                                        Some(&label),
                                        Some(&ep),
                                        "http",
                                        Some(&server_id),
                                        &secret,
                                        &out_meta,
                                        &tools_proto,
                                        None,
                                        Some(now_ms),
                                    ) {
                                        let cnt = bg_state
                                            .db
                                            .increment_marketplace_app_installs(
                                                "connector:telegram",
                                            )
                                            .unwrap_or(0);
                                        sync_mcp_servers_db_row(
                                            &bg_state.db,
                                            bg_user_id.0,
                                            &dto,
                                            &server_id,
                                        );
                                        register_live_connection_in_mcp_registry_with_policy(
                                            &bg_state.mcp_registry,
                                            Some(Arc::clone(&bg_state.db)),
                                            &HydratedMarketplaceConnection {
                                                user_id: bg_user_id.0,
                                                dto: dto.clone(),
                                                secret,
                                            },
                                            bg_state.config.ssrf_allow_private_nets,
                                        );
                                        if !chat_id.is_empty() {
                                            let _ = client.post(format!("{tg_base}/bot{bot_token}/sendMessage"))
                                                .json(&json!({
                                                    "chat_id": chat_id,
                                                    "text": "✅ 已成功连接到 Fabushi 助手！现在你可以直接在这里收发消息。"
                                                })).send().await;
                                        }
                                        bg_state
                                            .mcp_sessions
                                            .notify_tools_list_changed_for_user(bg_user_id.0);
                                        bg_state.marketplace_oauth_broker.mark_connected(
                                            &bg_attempt_id,
                                            dto,
                                            cnt,
                                        );
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            });

            (
                StatusCode::OK,
                Json(StartConnectorOAuthResponse {
                    attempt_id,
                    connector_id: "telegram".into(),
                    authorize_url,
                    expires_in_secs,
                    bot_username: Some(bot_username),
                    pair_code: Some(pair_code),
                }),
            )
                .into_response()
        }
        other => err_resp(
            StatusCode::BAD_REQUEST,
            "unsupported_oauth_connector",
            &format!("Connector '{other}' does not use server OAuth redirect."),
        ),
    }
}

/// `GET /api/v1/marketplace/oauth/github/callback` — completes the official GitHub App OAuth 2.0
/// Web Application Flow code exchange (with PKCE S256), verifies `/user` + paginated installations
/// & repositories, encrypts tokens at rest (including `refresh_token`), activates live `github_*`
/// tools in `AppState::mcp_registry`, and gracefully handles post-installation setup redirects.
pub async fn marketplace_github_oauth_callback(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let state_id = params.get("state").map(String::as_str).unwrap_or("").trim();

    // Handle direct GitHub App installation/repository setup redirects (when user clicks
    // "Choose repositories" and saves on GitHub with Setup URL or OAuth-during-install enabled).
    if state_id.is_empty()
        && (params.contains_key("installation_id") || params.contains_key("setup_action"))
    {
        return (
            StatusCode::OK,
            render_oauth_result_html(
                "GitHub 仓库权限已更新",
                "你可以关闭此页面，返回 Fabushi 点击「刷新」即可同步最新仓库列表。",
                true,
            ),
        )
            .into_response();
    }

    let Some(attempt) = state.marketplace_oauth_broker.get(state_id) else {
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html(
                "GitHub 授权已过期",
                "未找到对应的授权会话，请返回 Fabushi 重新点击连接。",
                false,
            ),
        )
            .into_response();
    };
    if attempt.connector_id != "github" {
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html("授权状态无效", "回调会话类型不匹配。", false),
        )
            .into_response();
    }
    if let Some(err) = params.get("error").filter(|s| !s.trim().is_empty()) {
        let desc = params
            .get("error_description")
            .cloned()
            .unwrap_or_else(|| err.clone());
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, desc.clone());
        return (
            StatusCode::OK,
            render_oauth_result_html("GitHub 授权已取消", &desc, false),
        )
            .into_response();
    }
    let code = params.get("code").map(String::as_str).unwrap_or("").trim();
    if code.is_empty() {
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, "GitHub 回调缺少授权码 (code)。".into());
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html("GitHub 授权失败", "回调缺少 code 参数。", false),
        )
            .into_response();
    }

    let client = build_http_client();
    let token_url = non_empty_env("GITHUB_OAUTH_TOKEN_URL")
        .unwrap_or_else(|| GITHUB_ACCESS_TOKEN_URL.to_string());
    let token_set = match exchange_github_oauth_code_at(
        &client,
        &token_url,
        &attempt.client_id,
        &attempt.client_secret,
        code,
        &attempt.redirect_uri,
        attempt.pkce_verifier.as_deref(),
    )
    .await
    {
        Ok(ts) => ts,
        Err(e) => {
            let msg = redact_secrets(&e.to_string());
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::OK,
                render_oauth_result_html("GitHub 连接失败", &msg, false),
            )
                .into_response();
        }
    };

    let mut meta = BTreeMap::new();
    meta.insert("connector_id".into(), "github".into());
    meta.insert("auth_method".into(), "github_oauth_web".into());
    if let Some(ref slug) = attempt.app_slug {
        if !slug.trim().is_empty() {
            meta.insert("github_app_slug".into(), slug.clone());
        }
    }
    if let Some(api_base) = non_empty_env("GITHUB_API_BASE") {
        meta.insert("api_base_url".into(), api_base);
    }

    let verified =
        match verify_native_connector(&client, "github", "", Some(&token_set.access_token), &meta)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                let msg = redact_secrets(&e.to_string());
                state
                    .marketplace_oauth_broker
                    .mark_error(&attempt.attempt_id, msg.clone());
                return (
                    StatusCode::OK,
                    render_oauth_result_html("GitHub 验证失败", &msg, false),
                )
                    .into_response();
            }
        };

    let tools_proto = to_proto_tools(&verified.tools);
    let app_id = "connector:github";
    let server_id = mcp_server_id_for_user_app(attempt.user_id.0, app_id);
    let secret = StoredConnectorSecret {
        credential: token_set.access_token.clone(),
        headers: Vec::new(),
        env: Vec::new(),
        command: None,
        args: Vec::new(),
        refresh_token: token_set.refresh_token.clone(),
    };
    let now_ms = Utc::now().timestamp_millis();
    let dto = match state.db.upsert_marketplace_user_connection(
        attempt.user_id,
        app_id,
        "connector",
        "GitHub",
        &verified.status,
        Some(&verified.verified_account),
        Some(&verified.endpoint),
        "http",
        Some(&server_id),
        &secret,
        &verified.metadata,
        &tools_proto,
        None,
        Some(now_ms),
    ) {
        Ok(d) => d,
        Err(e) => {
            let msg = format!("保存 GitHub 连接失败: {e}");
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render_oauth_result_html("保存失败", &msg, false),
            )
                .into_response();
        }
    };
    let install_count = state
        .db
        .increment_marketplace_app_installs(app_id)
        .unwrap_or(0);
    sync_mcp_servers_db_row(&state.db, attempt.user_id.0, &dto, &server_id);
    register_live_connection_in_mcp_registry_with_policy(
        &state.mcp_registry,
        Some(Arc::clone(&state.db)),
        &HydratedMarketplaceConnection {
            user_id: attempt.user_id.0,
            dto: dto.clone(),
            secret,
        },
        state.config.ssrf_allow_private_nets,
    );
    let repo_count = verified
        .metadata
        .get("github_repo_count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    state
        .mcp_sessions
        .notify_tools_list_changed_for_user(attempt.user_id.0);
    state.marketplace_oauth_broker.mark_connected_with_token(
        &attempt.attempt_id,
        dto,
        install_count,
        Some(token_set.access_token),
    );

    if let Some(ref ret) = attempt.return_url {
        return Redirect::temporary(ret).into_response();
    }
    let subtitle = if repo_count > 0 {
        format!(
            "账号「{}」已绑定到 Fabushi（当前可访问 {} 个仓库）。你可以关闭此页面并返回应用。",
            verified.verified_account, repo_count
        )
    } else {
        format!(
            "账号「{}」已绑定到 Fabushi。你可以关闭此页面返回应用，并点击「选择仓库」勾选仓库。",
            verified.verified_account
        )
    };
    (
        StatusCode::OK,
        render_oauth_result_html("GitHub 已成功连接", &subtitle, true),
    )
        .into_response()
}

/// `GET /api/v1/marketplace/oauth/slack/callback` — completes the official Slack OAuth v2
/// authorization code exchange, verifies live via `auth.test`, persists encrypted credentials,
/// and activates `slack_*` tools in `AppState::mcp_registry`.
pub async fn marketplace_slack_oauth_callback(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let state_id = params.get("state").map(String::as_str).unwrap_or("").trim();
    let Some(attempt) = state.marketplace_oauth_broker.get(state_id) else {
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html(
                "Slack 授权已过期",
                "未找到对应的授权会话，请返回 Fabushi 重新点击连接。",
                false,
            ),
        )
            .into_response();
    };
    if attempt.connector_id != "slack" {
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html("授权状态无效", "回调会话类型不匹配。", false),
        )
            .into_response();
    }
    if let Some(err) = params.get("error").filter(|s| !s.trim().is_empty()) {
        let desc = params
            .get("error_description")
            .cloned()
            .unwrap_or_else(|| err.clone());
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, desc.clone());
        return (
            StatusCode::OK,
            render_oauth_result_html("Slack 授权已取消", &desc, false),
        )
            .into_response();
    }
    let code = params.get("code").map(String::as_str).unwrap_or("").trim();
    if code.is_empty() {
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, "Slack 回调缺少授权码 (code)。".into());
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html("Slack 授权失败", "回调缺少 code 参数。", false),
        )
            .into_response();
    }

    let client = build_http_client();
    let slack_api_base =
        non_empty_env("SLACK_API_BASE").unwrap_or_else(|| "https://slack.com/api".to_string());
    let slack_api_base = slack_api_base.trim_end_matches('/');
    let token_resp = match client
        .post(format!("{slack_api_base}/oauth.v2.access"))
        .form(&[
            ("client_id", attempt.client_id.as_str()),
            ("client_secret", attempt.client_secret.as_str()),
            ("code", code),
            ("redirect_uri", attempt.redirect_uri.as_str()),
        ])
        .send()
        .await
    {
        Ok(r) => match r.json::<Value>().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("解析 Slack OAuth 响应失败: {e}");
                state
                    .marketplace_oauth_broker
                    .mark_error(&attempt.attempt_id, msg.clone());
                return (
                    StatusCode::BAD_GATEWAY,
                    render_oauth_result_html("Slack 连接失败", &msg, false),
                )
                    .into_response();
            }
        },
        Err(e) => {
            let msg = format!(
                "请求 Slack OAuth Token 失败: {}",
                redact_secrets(&e.to_string())
            );
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::BAD_GATEWAY,
                render_oauth_result_html("Slack 连接失败", &msg, false),
            )
                .into_response();
        }
    };

    if !token_resp
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let err_code = token_resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("oauth_exchange_failed");
        let msg = format!("Slack OAuth 交换被拒绝: {err_code}");
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, msg.clone());
        return (
            StatusCode::OK,
            render_oauth_result_html("Slack 连接失败", &msg, false),
        )
            .into_response();
    }

    let access_token = token_resp
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if access_token.is_empty() {
        let msg = "Slack OAuth 响应中缺少 access_token。".to_string();
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, msg.clone());
        return (
            StatusCode::OK,
            render_oauth_result_html("Slack 连接失败", &msg, false),
        )
            .into_response();
    }

    let team_name = token_resp
        .get("team")
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Slack Workspace")
        .to_string();
    let team_id = token_resp
        .get("team")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let bot_user_id = token_resp
        .get("bot_user_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut meta = BTreeMap::new();
    meta.insert("connector_id".into(), "slack".into());
    meta.insert("auth_method".into(), "oauth2".into());
    if slack_api_base != "https://slack.com/api" {
        meta.insert("api_base".into(), slack_api_base.to_string());
    }
    if !team_id.is_empty() {
        meta.insert("team_id".into(), team_id);
    }
    if !bot_user_id.is_empty() {
        meta.insert("bot_user_id".into(), bot_user_id);
    }

    let (verified_account, tools_proto, out_meta, ep) =
        match verify_native_connector(&client, "slack", &team_name, Some(&access_token), &meta)
            .await
        {
            Ok(v) => (
                v.verified_account,
                to_proto_tools(&v.tools),
                v.metadata,
                v.endpoint,
            ),
            Err(_) => (
                team_name.clone(),
                to_proto_tools(&native_connector_tools("slack")),
                meta,
                slack_api_base.to_string(),
            ),
        };

    let app_id = "connector:slack";
    let server_id = mcp_server_id_for_user_app(attempt.user_id.0, app_id);
    let secret = StoredConnectorSecret {
        credential: access_token,
        headers: Vec::new(),
        env: Vec::new(),
        command: None,
        args: Vec::new(),
        refresh_token: None,
    };
    let now_ms = Utc::now().timestamp_millis();
    let dto = match state.db.upsert_marketplace_user_connection(
        attempt.user_id,
        app_id,
        "connector",
        "Slack",
        "connected",
        Some(&verified_account),
        Some(&ep),
        "http",
        Some(&server_id),
        &secret,
        &out_meta,
        &tools_proto,
        None,
        Some(now_ms),
    ) {
        Ok(d) => d,
        Err(e) => {
            let msg = format!("保存 Slack 连接失败: {e}");
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render_oauth_result_html("保存失败", &msg, false),
            )
                .into_response();
        }
    };
    let install_count = state
        .db
        .increment_marketplace_app_installs(app_id)
        .unwrap_or(0);
    sync_mcp_servers_db_row(&state.db, attempt.user_id.0, &dto, &server_id);
    register_live_connection_in_mcp_registry_with_policy(
        &state.mcp_registry,
        Some(Arc::clone(&state.db)),
        &HydratedMarketplaceConnection {
            user_id: attempt.user_id.0,
            dto: dto.clone(),
            secret,
        },
        state.config.ssrf_allow_private_nets,
    );
    state
        .mcp_sessions
        .notify_tools_list_changed_for_user(attempt.user_id.0);
    state
        .marketplace_oauth_broker
        .mark_connected(&attempt.attempt_id, dto, install_count);

    if let Some(ref ret) = attempt.return_url {
        return Redirect::temporary(ret).into_response();
    }
    (
        StatusCode::OK,
        render_oauth_result_html(
            "Slack 已成功连接",
            &format!("工作区「{verified_account}」已绑定到 Fabushi。你可以关闭此页面并返回应用。"),
            true,
        ),
    )
        .into_response()
}

/// `GET /api/v1/marketplace/oauth/discord/callback` — completes the official Discord OAuth2 bot
/// installation code exchange, saves the verified guild connection, and registers live `discord_*` tools.
pub async fn marketplace_discord_oauth_callback(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let state_id = params.get("state").map(String::as_str).unwrap_or("").trim();
    let Some(attempt) = state.marketplace_oauth_broker.get(state_id) else {
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html(
                "Discord 授权已过期",
                "未找到对应的授权会话，请返回 Fabushi 重新点击连接。",
                false,
            ),
        )
            .into_response();
    };
    if attempt.connector_id != "discord" {
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html("授权状态无效", "回调会话类型不匹配。", false),
        )
            .into_response();
    }
    if let Some(err) = params.get("error").filter(|s| !s.trim().is_empty()) {
        let desc = params
            .get("error_description")
            .cloned()
            .unwrap_or_else(|| err.clone());
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, desc.clone());
        return (
            StatusCode::OK,
            render_oauth_result_html("Discord 授权已取消", &desc, false),
        )
            .into_response();
    }
    let code = params.get("code").map(String::as_str).unwrap_or("").trim();
    if code.is_empty() {
        state.marketplace_oauth_broker.mark_error(
            &attempt.attempt_id,
            "Discord 回调缺少授权码 (code)。".into(),
        );
        return (
            StatusCode::BAD_REQUEST,
            render_oauth_result_html("Discord 授权失败", "回调缺少 code 参数。", false),
        )
            .into_response();
    }

    let client = build_http_client();
    let discord_api_base = non_empty_env("DISCORD_API_BASE")
        .unwrap_or_else(|| "https://discord.com/api/v10".to_string());
    let discord_api_base = discord_api_base.trim_end_matches('/');

    let token_resp = match client
        .post(format!("{discord_api_base}/oauth2/token"))
        .form(&[
            ("client_id", attempt.client_id.as_str()),
            ("client_secret", attempt.client_secret.as_str()),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", attempt.redirect_uri.as_str()),
        ])
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("解析 Discord OAuth 响应失败: {e}");
                state
                    .marketplace_oauth_broker
                    .mark_error(&attempt.attempt_id, msg.clone());
                return (
                    StatusCode::BAD_GATEWAY,
                    render_oauth_result_html("Discord 连接失败", &msg, false),
                )
                    .into_response();
            }
        },
        Ok(r) => {
            let status = r.status();
            let text = r.text().await.unwrap_or_default();
            let msg = format!(
                "Discord OAuth 交换失败 (HTTP {status}): {}",
                redact_secrets(&text)
            );
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::OK,
                render_oauth_result_html("Discord 连接失败", &msg, false),
            )
                .into_response();
        }
        Err(e) => {
            let msg = format!(
                "请求 Discord OAuth Token 失败: {}",
                redact_secrets(&e.to_string())
            );
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::BAD_GATEWAY,
                render_oauth_result_html("Discord 连接失败", &msg, false),
            )
                .into_response();
        }
    };

    let guild_name = token_resp
        .get("guild")
        .and_then(|g| g.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Discord Server")
        .to_string();
    let guild_id = token_resp
        .get("guild")
        .and_then(|g| g.get("id"))
        .and_then(Value::as_str)
        .or_else(|| params.get("guild_id").map(String::as_str))
        .unwrap_or("")
        .to_string();
    let oauth_access = token_resp
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let hosted_bot_token = non_empty_env("DISCORD_BOT_TOKEN");
    let effective_cred = hosted_bot_token.clone().unwrap_or(oauth_access);

    let mut meta = BTreeMap::new();
    meta.insert("connector_id".into(), "discord".into());
    meta.insert("auth_method".into(), "oauth2".into());
    if discord_api_base != "https://discord.com/api/v10" {
        meta.insert("api_base".into(), discord_api_base.to_string());
    }
    if !guild_id.is_empty() {
        meta.insert("guild_id".into(), guild_id);
    }
    meta.insert("guild_name".into(), guild_name.clone());

    let (conn_status, verified_account, tools_proto, out_meta, ep, conn_error, verified_at) =
        if let Some(ref bt) = hosted_bot_token {
            match verify_native_connector(&client, "discord", &guild_name, Some(bt), &meta).await {
                Ok(v) => (
                    "connected",
                    format!("{} ({})", guild_name, v.verified_account),
                    to_proto_tools(&v.tools),
                    v.metadata,
                    v.endpoint,
                    None,
                    Some(Utc::now().timestamp_millis()),
                ),
                Err(err) => (
                    "needs_key",
                    guild_name.clone(),
                    Vec::new(),
                    meta,
                    discord_api_base.to_string(),
                    Some(redact_secrets(&format!(
                        "Discord Bot Token verification failed: {err}. Paste a valid Discord Bot Token in Marketplace > Apps > Discord."
                    ))),
                    None,
                ),
            }
        } else {
            (
                "needs_key",
                guild_name.clone(),
                Vec::new(),
                meta,
                discord_api_base.to_string(),
                Some(format!(
                    "Discord bot was authorized for server '{guild_name}', but DISCORD_BOT_TOKEN is not configured on the server. Paste your Discord Bot Token to complete setup."
                )),
                None,
            )
        };

    let app_id = "connector:discord";
    let server_id = mcp_server_id_for_user_app(attempt.user_id.0, app_id);
    let secret = StoredConnectorSecret {
        credential: if conn_status == "connected" {
            effective_cred
        } else {
            String::new()
        },
        headers: Vec::new(),
        env: Vec::new(),
        command: None,
        args: Vec::new(),
        refresh_token: None,
    };
    let dto = match state.db.upsert_marketplace_user_connection(
        attempt.user_id,
        app_id,
        "connector",
        "Discord",
        conn_status,
        Some(&verified_account),
        Some(&ep),
        "http",
        Some(&server_id),
        &secret,
        &out_meta,
        &tools_proto,
        conn_error.as_deref(),
        verified_at,
    ) {
        Ok(d) => d,
        Err(e) => {
            let msg = format!("保存 Discord 连接失败: {e}");
            state
                .marketplace_oauth_broker
                .mark_error(&attempt.attempt_id, msg.clone());
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render_oauth_result_html("保存失败", &msg, false),
            )
                .into_response();
        }
    };
    if conn_status != "connected" {
        let msg = conn_error.unwrap_or_else(|| {
            "Discord Bot Token is required to finish connecting.".to_string()
        });
        state
            .marketplace_oauth_broker
            .mark_error(&attempt.attempt_id, msg.clone());
        return (
            StatusCode::OK,
            render_oauth_result_html("需要完成 Discord Bot Token 配置", &msg, false),
        )
            .into_response();
    }
    let install_count = state
        .db
        .increment_marketplace_app_installs(app_id)
        .unwrap_or(0);
    sync_mcp_servers_db_row(&state.db, attempt.user_id.0, &dto, &server_id);
    register_live_connection_in_mcp_registry_with_policy(
        &state.mcp_registry,
        Some(Arc::clone(&state.db)),
        &HydratedMarketplaceConnection {
            user_id: attempt.user_id.0,
            dto: dto.clone(),
            secret,
        },
        state.config.ssrf_allow_private_nets,
    );
    state
        .mcp_sessions
        .notify_tools_list_changed_for_user(attempt.user_id.0);
    state
        .marketplace_oauth_broker
        .mark_connected(&attempt.attempt_id, dto, install_count);

    if let Some(ref ret) = attempt.return_url {
        return Redirect::temporary(ret).into_response();
    }
    (
        StatusCode::OK,
        render_oauth_result_html(
            "Discord 已成功连接",
            &format!("服务器「{verified_account}」已绑定到 Fabushi。你可以关闭此页面并返回应用。"),
            true,
        ),
    )
        .into_response()
}

/// `GET /api/v1/marketplace/oauth/attempts/{attempt_id}` — polls status of a pending browser
/// OAuth / Telegram deep-link attempt, strictly scoped to the owning authenticated user.
pub async fn marketplace_oauth_attempt_status(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(attempt_id): Path<String>,
) -> Response {
    let Some(attempt) = state.marketplace_oauth_broker.get(attempt_id.trim()) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found or expired.",
        );
    };
    if attempt.user_id != auth.user_id {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found.",
        );
    }
    let now_ms = Utc::now().timestamp_millis();
    let status = if attempt.status == "pending" && now_ms > attempt.expires_at_ms {
        "expired".to_string()
    } else {
        attempt.status.clone()
    };
    let local_access_token = if status == "connected" {
        attempt.local_access_token
    } else {
        None
    };
    (
        StatusCode::OK,
        Json(ConnectorOAuthAttemptStatusResponse {
            attempt_id: attempt.attempt_id,
            connector_id: attempt.connector_id,
            status,
            connection: attempt.connection,
            install_count: attempt.install_count,
            error: attempt.error,
            local_access_token,
        }),
    )
        .into_response()
}
