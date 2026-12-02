//! `AppShell` coordinator for the unified OpenBot 1:1 Marketplace (`市场`):
//! - Live catalog sync with `gpui_telegram_server` (`/api/v1/marketplace/*`): fetches real
//!   published connectors/plugins/agents/skills, real install counts, team-published custom
//!   connectors, and encrypted cloud connection records.
//! - Live verification of native connectors (`Slack`, `Discord`, `Telegram`, `WhatsApp`,
//!   `1Password`, `Bitwarden`, `Proton Pass`, `X`, `GitHub`) against authentic upstream APIs/CLIs
//!   before ever marking `connected`.
//! - Live Streamable HTTP (`initialize` + `Mcp-Session-Id` + SSE + `tools/list`) & STDIO JSON-RPC
//!   verification for all 257 OpenBot MCP plugins, server-published connectors, and custom servers.
//! - Real OAuth 2.0 RFC 9728 + RFC 8414 + RFC 7591 DCR + PKCE S256 loopback (`127.0.0.1:0/callback`)
//!   authorization flow for `link` MCP servers.
//! - Live agent provisioning & per-agent skill installation synchronized with Bot Inspector.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gpui::{AsyncApp, ClipboardItem, Context, WeakEntity};
use gpui_telegram_agent::mcp::{
    ConnectedIntegrationSummary, McpRegistry, McpToolDefinition, McpToolHandler, ToolRiskLevel,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_proto::marketplace::{
    CallMarketplaceToolRequest, ConnectMarketplaceAppRequest, MarketplaceAppListingDto,
    MarketplaceConnectionDto, MarketplaceEnvPairDto, MarketplaceToolSchemaDto,
    PublishMarketplaceAppRequest, StartConnectorOAuthRequest,
};
use gpui_telegram_proto::miniapp_contracts::CreateFabushiBotRequest;
use openbot_contracts::avatar::AvatarHue;
use openbot_contracts::routines::{
    RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunPlace, RoutineSchedule,
};
use openbot_runtime::OpenBotHostRuntime;
use openbot_runtime::agent_lifecycle::CreateAgentRequest;
use openbot_runtime::platform::connector_driver::{
    DEFAULT_GITHUB_DEVICE_CLIENT_ID, execute_native_connector_tool, github_app_install_url,
    native_connector_tools, poll_github_device_token, probe_vault_cli_status,
    refresh_github_user_token, request_github_device_code, run_proton_pass_browser_login,
};
use openbot_runtime::platform::marketplace::{
    MarketplaceTab, OpenBotAgentRoutineSpec, openbot_marketplace_catalog,
};
use openbot_runtime::platform::routines::RoutineSaveRequest;
use openbot_runtime::skill_mcp_service::{
    McpDiscoveredTool, RegisterMcpServerInput, SaveSkillInput, probe_http_mcp_endpoint,
};
use openbot_storage::{
    GITHUB_CONNECTOR_MCP_SERVER_ID, GITHUB_CONNECTOR_MCP_SERVER_NAME, McpKeyValue, McpServerConfig,
    McpTransport, mcp_config_errors, redact_secrets,
};

use crate::i18n::tr_str;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::content_hub::{
    ConnectorOAuthPhase, ConnectorWizardModal, ContentHubInputTarget, ContentHubSection,
    GitHubDevicePhase, MarketplaceBotSummary, MarketplaceNavTab, MarketplaceRoute, McpOAuthPhase,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

fn nearest_avatar_hue(hue_deg: u16) -> AvatarHue {
    let target = hue_deg % 360;
    AvatarHue::ALL
        .into_iter()
        .min_by_key(|h| {
            let d = h.degrees().abs_diff(target);
            d.min(360u16.saturating_sub(d))
        })
        .unwrap_or(AvatarHue::Indigo)
}

fn sanitize_slug_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "agent".to_string()
    } else {
        trimmed
    }
}

fn parse_marketplace_routine_schedule(spec: &OpenBotAgentRoutineSpec) -> RoutineSchedule {
    let time = if spec.schedule_time.trim().len() == 5 && spec.schedule_time.as_bytes()[2] == b':' {
        spec.schedule_time.trim().to_string()
    } else {
        "09:00".to_string()
    };
    match spec.schedule_kind.trim().to_ascii_lowercase().as_str() {
        "hourly" => RoutineSchedule::Hourly { minute: 0 },
        "daily" => RoutineSchedule::Daily { time },
        "weekdays" => RoutineSchedule::Weekdays { time },
        "weekly" => RoutineSchedule::Weekly { weekday: 1, time },
        "monthly" => RoutineSchedule::Monthly { day: 1, time },
        _ => RoutineSchedule::Weekdays { time },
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

fn is_local_loopback_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("https://localhost")
}

fn build_probe_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("fabushi/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Optional authenticated cloud client handle used by desktop `McpToolHandler`s when a
/// Marketplace connector's OAuth credentials are stored encrypted on `gpui_telegram_server`
/// (or when a local token expires and needs cloud fallback).
#[derive(Clone)]
pub struct DesktopMarketplaceCallContext {
    pub client: Arc<TelegramClient>,
    pub token: String,
    pub epoch: u64,
    pub runtime: Arc<tokio::runtime::Runtime>,
}

fn desktop_mcp_tool_risk(name: &str) -> ToolRiskLevel {
    let lower = name.to_ascii_lowercase();
    if lower.contains("delete") || lower.contains("remove") || lower.contains("destroy") {
        ToolRiskLevel::High
    } else if lower.contains("post")
        || lower.contains("send")
        || lower.contains("create")
        || lower.contains("update")
        || lower.contains("write")
        || lower.contains("comment")
    {
        ToolRiskLevel::Medium
    } else {
        ToolRiskLevel::ReadOnly
    }
}

fn run_desktop_mcp_async<F, T>(
    runtime_opt: Option<Arc<tokio::runtime::Runtime>>,
    fut: F,
) -> std::result::Result<T, String>
where
    F: std::future::Future<Output = std::result::Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    // `McpToolHandler` is invoked synchronously (normally inside `tokio::task::spawn_blocking`),
    // where calling `Runtime::block_on` directly would panic with "Cannot start a runtime from
    // within a runtime". Spawning onto the existing Tokio runtime and awaiting via `sync_channel`
    // (or falling back to a dedicated OS thread with a fresh current_thread runtime) is safe from
    // every thread type.
    if let Some(rt) = runtime_opt {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        rt.spawn(async move {
            let _ = tx.send(fut.await);
        });
        return rx
            .recv()
            .map_err(|_| "Desktop MCP tool async task cancelled".to_string())?;
    }
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("Failed to construct runtime for MCP tool call: {e}"))?;
        rt.block_on(fut)
    })
    .join()
    .map_err(|_| "Desktop MCP tool worker thread panicked".to_string())?
}

fn extract_local_connector_credential(
    rt: &OpenBotHostRuntime,
    connector_id: &str,
    mcp_server_id: Option<&str>,
) -> Option<String> {
    let cid = connector_id.trim().to_ascii_lowercase();
    let srv = mcp_server_id
        .and_then(|sid| rt.mcp().get_server(sid).ok().flatten())
        .or_else(|| {
            if cid == "github" {
                rt.mcp()
                    .get_server(GITHUB_CONNECTOR_MCP_SERVER_ID)
                    .ok()
                    .flatten()
                    .or_else(|| {
                        rt.mcp()
                            .get_server(GITHUB_CONNECTOR_MCP_SERVER_NAME)
                            .ok()
                            .flatten()
                    })
            } else {
                rt.mcp()
                    .get_server(&format!("connector-{cid}"))
                    .ok()
                    .flatten()
                    .or_else(|| rt.mcp().get_server(&cid).ok().flatten())
            }
        })?;

    match cid.as_str() {
        "onepassword" => srv
            .env
            .iter()
            .find(|e| e.key.eq_ignore_ascii_case("OP_SERVICE_ACCOUNT_TOKEN"))
            .map(|e| e.value.trim().to_string())
            .filter(|s| !s.is_empty()),
        "bitwarden" => srv
            .env
            .iter()
            .find(|e| e.key.eq_ignore_ascii_case("BW_SESSION"))
            .map(|e| e.value.trim().to_string())
            .filter(|s| !s.is_empty()),
        "protonpass" => Some(String::new()),
        _ => srv
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case("Authorization"))
            .map(|h| {
                let raw = h.value.trim();
                raw.strip_prefix("Bearer ")
                    .or_else(|| raw.strip_prefix("bearer "))
                    .or_else(|| raw.strip_prefix("Bot "))
                    .unwrap_or(raw)
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty()),
    }
}

const LOCAL_GITHUB_REFRESH_TOKEN_HEADER: &str = "X-Fabushi-Refresh-Token";

fn extract_local_github_refresh_token(rt: &OpenBotHostRuntime) -> Option<String> {
    let srv = rt
        .mcp()
        .get_server(GITHUB_CONNECTOR_MCP_SERVER_ID)
        .ok()
        .flatten()
        .or_else(|| {
            rt.mcp()
                .get_server(GITHUB_CONNECTOR_MCP_SERVER_NAME)
                .ok()
                .flatten()
        })?;
    srv.headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case(LOCAL_GITHUB_REFRESH_TOKEN_HEADER))
        .map(|h| h.value.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn persist_local_github_refresh_token(rt: &OpenBotHostRuntime, refresh_token: Option<&str>) {
    let Some(refresh) = refresh_token.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let Ok(Some(mut srv)) = rt
        .mcp()
        .get_server(GITHUB_CONNECTOR_MCP_SERVER_ID)
        .or_else(|_| rt.mcp().get_server(GITHUB_CONNECTOR_MCP_SERVER_NAME))
    else {
        return;
    };
    srv.headers
        .retain(|h| !h.key.eq_ignore_ascii_case(LOCAL_GITHUB_REFRESH_TOKEN_HEADER));
    srv.headers.push(McpKeyValue {
        key: LOCAL_GITHUB_REFRESH_TOKEN_HEADER.to_string(),
        value: refresh.to_string(),
    });
    let _ = rt.mcp().register_server(RegisterMcpServerInput {
        id: Some(srv.id),
        name: srv.name,
        transport: srv.transport,
        enabled: Some(srv.enabled),
        command: (!srv.command.trim().is_empty()).then_some(srv.command),
        args: srv.args,
        env: srv.env,
        env_passthrough: srv.env_passthrough,
        working_directory: (!srv.working_directory.trim().is_empty())
            .then_some(srv.working_directory),
        url: (!srv.url.trim().is_empty()).then_some(srv.url),
        headers: srv.headers,
    });
}

fn save_local_github_token_preserving_refresh(
    rt: &OpenBotHostRuntime,
    account_label: &str,
    access_token: &str,
    new_refresh_token: Option<&str>,
    metadata: BTreeMap<String, String>,
) {
    let prev_refresh = extract_local_github_refresh_token(rt);
    let effective_refresh = new_refresh_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(prev_refresh);
    let _ = rt.marketplace().connect_native_connector(
        rt.mcp(),
        "github",
        account_label,
        Some(access_token),
        metadata,
    );
    persist_local_github_refresh_token(rt, effective_refresh.as_deref());
}

fn derive_connector_error_code(health_state: &str, last_error: Option<&str>) -> Option<String> {
    if health_state.eq_ignore_ascii_case("healthy") {
        return None;
    }
    let low = last_error.unwrap_or("").to_ascii_lowercase();
    if low.contains("401")
        || low.contains("bad credentials")
        || low.contains("unauthorized")
        || low.contains("invalid_token")
        || low.contains("token expired")
    {
        Some("http_401_bad_credentials".to_string())
    } else if low.contains("403")
        || low.contains("forbidden")
        || low.contains("insufficient")
        || low.contains("scope")
    {
        Some("http_403_missing_scope".to_string())
    } else {
        Some(health_state.to_string())
    }
}

fn github_detail_summary_from_metadata(metadata: &BTreeMap<String, String>) -> Option<String> {
    let raw = metadata.get("github_repos_json")?;
    let arr = serde_json::from_str::<Vec<serde_json::Value>>(raw).ok()?;
    if arr.is_empty() {
        return None;
    }
    let total = arr.len();
    let names: Vec<String> = arr
        .iter()
        .take(8)
        .filter_map(|r| {
            r.get("full_name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect();
    if names.is_empty() {
        return Some(format!("{total} authorized repos"));
    }
    if total > names.len() {
        Some(format!("{total} authorized repos: {}, …", names.join(", ")))
    } else {
        Some(format!("{total} authorized repos: {}", names.join(", ")))
    }
}

#[derive(Clone)]
struct MergedDesktopConnection {
    app_id: String,
    name: String,
    kind: String,
    status: String,
    account_label: Option<String>,
    endpoint: Option<String>,
    transport: String,
    mcp_server_id: Option<String>,
    metadata: BTreeMap<String, String>,
    discovered_tools: Vec<McpDiscoveredTool>,
    last_error: Option<String>,
    updated_at_ms: i64,
}

/// Bridges all connected (and unhealthy `needs_reauth`/`needs_sign_in`/`error`) local
/// `OpenBotHostRuntime` connectors/MCP servers AND server-synced `MarketplaceConnectionDto`s into
/// the shared `McpRegistry` used by every in-process desktop `FabushiBotHost` bot (matching
/// OpenBot's `McpGateway` + `GitHubConnectorService`).
///
/// Also synchronizes OpenBot-style `0600` GitHub `git`/`gh` CLI auth files under `github_tool_dir`
/// whenever GitHub is connected with a local access token.
pub fn sync_openbot_marketplace_into_mcp_registry(
    registry: &Arc<RwLock<McpRegistry>>,
    rt_opt: Option<Arc<OpenBotHostRuntime>>,
    server_connections: &BTreeMap<String, MarketplaceConnectionDto>,
    server_call_ctx: Option<DesktopMarketplaceCallContext>,
    github_tool_dir: Option<&Path>,
) -> usize {
    sync_openbot_marketplace_into_mcp_registry_with_live_ctx(
        registry,
        rt_opt,
        server_connections,
        server_call_ctx,
        None,
        github_tool_dir,
    )
}

/// Same as [`sync_openbot_marketplace_into_mcp_registry`], plus a dynamically updated
/// `live_server_ctx` handle so MCP tool closures always read the freshest session token & client
/// epoch even after session refreshes or app updates.
pub fn sync_openbot_marketplace_into_mcp_registry_with_live_ctx(
    registry: &Arc<RwLock<McpRegistry>>,
    rt_opt: Option<Arc<OpenBotHostRuntime>>,
    server_connections: &BTreeMap<String, MarketplaceConnectionDto>,
    server_call_ctx: Option<DesktopMarketplaceCallContext>,
    live_server_ctx: Option<Arc<RwLock<Option<DesktopMarketplaceCallContext>>>>,
    github_tool_dir: Option<&Path>,
) -> usize {
    let mut merged: BTreeMap<String, MergedDesktopConnection> = BTreeMap::new();

    if let Some(ref rt) = rt_opt {
        for rec in rt.marketplace().list_connected_apps() {
            if rec.status.eq_ignore_ascii_case("disconnected") {
                continue;
            }
            let transport = rec
                .mcp_server_id
                .as_deref()
                .and_then(|sid| rt.mcp().get_server(sid).ok().flatten())
                .map(|s| match s.transport {
                    McpTransport::Stdio => "stdio".to_string(),
                    McpTransport::Http => "http".to_string(),
                })
                .unwrap_or_else(|| "http".to_string());
            merged.insert(
                rec.app_id.clone(),
                MergedDesktopConnection {
                    app_id: rec.app_id,
                    name: rec.name,
                    kind: rec.kind,
                    status: rec.status,
                    account_label: rec.account_label,
                    endpoint: rec.endpoint,
                    transport,
                    mcp_server_id: rec.mcp_server_id,
                    metadata: rec.metadata,
                    discovered_tools: rec.discovered_tools,
                    last_error: rec.last_error,
                    updated_at_ms: rec
                        .verified_at
                        .as_deref()
                        .or(Some(rec.connected_at.as_str()))
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.timestamp_millis())
                        .unwrap_or(0),
                },
            );
        }
    }

    for sc in server_connections.values() {
        if sc.status.eq_ignore_ascii_case("disconnected") {
            continue;
        }
        let sc_updated_at_ms = sc.verified_at_ms.unwrap_or(sc.connected_at_ms);
        let server_tools: Vec<McpDiscoveredTool> = sc
            .discovered_tools
            .iter()
            .map(|t| McpDiscoveredTool {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
            })
            .collect();
        if let Some(existing) = merged.get_mut(&sc.app_id) {
            let server_is_newer = sc_updated_at_ms >= existing.updated_at_ms;
            let server_unhealthy = !sc.status.eq_ignore_ascii_case("connected");
            let local_unhealthy = !existing.status.eq_ignore_ascii_case("connected");
            if server_is_newer || (server_unhealthy && !local_unhealthy) {
                existing.status = sc.status.clone();
                existing.last_error = sc.last_error.clone();
            } else if existing.last_error.is_none() && sc.last_error.is_some() && local_unhealthy {
                existing.last_error = sc.last_error.clone();
            }
            if server_is_newer || existing.account_label.as_deref().unwrap_or("").is_empty() {
                if sc.account_label.as_deref().is_some_and(|s| !s.is_empty()) {
                    existing.account_label = sc.account_label.clone();
                }
            }
            if server_is_newer || existing.endpoint.as_deref().unwrap_or("").is_empty() {
                if sc.endpoint.as_deref().is_some_and(|s| !s.is_empty()) {
                    existing.endpoint = sc.endpoint.clone();
                }
            }
            for (k, v) in &sc.metadata {
                let local_val = existing.metadata.get(k);
                let local_is_empty_repos = (k == "github_repos_json"
                    && local_val.map_or(true, |lv| lv.trim().is_empty() || lv.trim() == "[]"))
                    || (k == "github_repo_count"
                        && local_val.map_or(true, |lv| lv.trim().is_empty() || lv.trim() == "0"));
                let server_has_repos = !v.trim().is_empty() && v.trim() != "[]" && v.trim() != "0";
                if server_is_newer
                    || local_val.is_none()
                    || (local_is_empty_repos && server_has_repos)
                {
                    existing.metadata.insert(k.clone(), v.clone());
                }
            }
            let mut seen_t: HashSet<String> = existing
                .discovered_tools
                .iter()
                .map(|t| t.name.clone())
                .collect();
            for t in server_tools {
                if seen_t.insert(t.name.clone()) {
                    existing.discovered_tools.push(t);
                }
            }
            existing.updated_at_ms = existing.updated_at_ms.max(sc_updated_at_ms);
        } else {
            merged.insert(
                sc.app_id.clone(),
                MergedDesktopConnection {
                    app_id: sc.app_id.clone(),
                    name: sc.name.clone(),
                    kind: sc.kind.clone(),
                    status: sc.status.clone(),
                    account_label: sc.account_label.clone(),
                    endpoint: sc.endpoint.clone(),
                    transport: sc.transport.clone(),
                    mcp_server_id: sc.mcp_server_id.clone(),
                    metadata: sc.metadata.clone(),
                    discovered_tools: server_tools,
                    last_error: sc.last_error.clone(),
                    updated_at_ms: sc_updated_at_ms,
                },
            );
        }
    }

    // Sync or clear local `0600` GitHub token & `gh/hosts.yml` for terminal `git`/`gh`.
    if let Some(tool_dir) = github_tool_dir {
        let gh_conn = merged.get("connector:github");
        let gh_token = gh_conn.and_then(|c| {
            if !c.status.eq_ignore_ascii_case("connected") {
                return None;
            }
            rt_opt.as_ref().and_then(|rt| {
                extract_local_connector_credential(rt, "github", c.mcp_server_id.as_deref())
            })
        });
        if let (Some(conn), Some(tok)) = (gh_conn, gh_token.filter(|t| !t.is_empty())) {
            let login = conn
                .metadata
                .get("github_login")
                .map(String::as_str)
                .or(conn.account_label.as_deref());
            let _ = gpui_telegram_core::shell_env::sync_github_cli_auth_files(tool_dir, &tok, login);
        } else if gh_conn.is_none() {
            gpui_telegram_core::shell_env::clear_github_cli_auth_files(tool_dir);
        }
    }

    let Ok(mut reg) = registry.write() else {
        return 0;
    };
    reg.clear_tools_and_integrations();

    let mut covered_server_ids: HashSet<String> = HashSet::new();
    let mut total_tools = 0usize;

    for conn in merged.values() {
        let is_native = conn.kind == "connector" || conn.app_id.starts_with("connector:");
        let connector_id = conn
            .metadata
            .get("connector_id")
            .cloned()
            .unwrap_or_else(|| {
                conn.app_id
                    .strip_prefix("connector:")
                    .unwrap_or(&conn.app_id)
                    .to_string()
            });
        let server_id = conn
            .mcp_server_id
            .clone()
            .unwrap_or_else(|| format!("desktop:{}", conn.app_id));
        covered_server_ids.insert(server_id.clone());

        let (health_state, requires_reauth) = ConnectedIntegrationSummary::derive_health(
            &conn.status,
            conn.last_error.as_deref(),
        );
        let error_code = derive_connector_error_code(&health_state, conn.last_error.as_deref());
        let recovery_hint = if requires_reauth {
            Some(format!(
                "Open Marketplace > Apps > {} to refresh or re-authorize.",
                conn.name
            ))
        } else if health_state != "healthy" {
            Some(format!(
                "Open Marketplace > Apps > {} to inspect status and retry.",
                conn.name
            ))
        } else {
            None
        };

        let should_register_tools = conn.status.eq_ignore_ascii_case("connected")
            || (is_native && conn.status.eq_ignore_ascii_case("needs_reauth"));

        let tools = if !should_register_tools {
            Vec::new()
        } else if is_native {
            let mut merged_tools = native_connector_tools(&connector_id);
            let mut seen: HashSet<String> = merged_tools.iter().map(|t| t.name.clone()).collect();
            for persisted in &conn.discovered_tools {
                if seen.insert(persisted.name.clone()) {
                    merged_tools.push(persisted.clone());
                }
            }
            merged_tools
        } else {
            conn.discovered_tools.clone()
        };

        let is_local_cli_vault = matches!(
            connector_id.as_str(),
            "onepassword" | "bitwarden" | "protonpass"
        );
        let is_x_assistant = connector_id == "x"
            && conn.metadata.get("mode").map(String::as_str) == Some("agent_assistant");
        let fallback_local_cred = if is_native {
            rt_opt.as_ref().and_then(|rt| {
                extract_local_connector_credential(
                    rt,
                    &connector_id,
                    conn.mcp_server_id.as_deref(),
                )
            })
        } else {
            None
        };

        let local_mcp_server_id = if !is_native {
            rt_opt.as_ref().and_then(|rt| {
                conn.mcp_server_id
                    .as_deref()
                    .and_then(|sid| rt.mcp().get_server(sid).ok().flatten())
                    .or_else(|| rt.mcp().get_server(&conn.name).ok().flatten())
                    .filter(|s| s.enabled)
                    .map(|s| s.id)
            })
        } else {
            None
        };
        if let Some(ref sid) = local_mcp_server_id {
            covered_server_ids.insert(sid.clone());
        }

        let mut tool_names: Vec<String> = Vec::with_capacity(tools.len());
        for tool in &tools {
            tool_names.push(tool.name.clone());
            let schema_str = serde_json::to_string(&tool.input_schema)
                .unwrap_or_else(|_| "{}".to_string());
            let def = McpToolDefinition::new(
                tool.name.clone(),
                tool.description.clone(),
                schema_str,
                desktop_mcp_tool_risk(&tool.name),
            )
            .with_server_id(server_id.clone());

            if is_native {
                let cid = connector_id.clone();
                let app_id = conn.app_id.clone();
                let conn_name = conn.name.clone();
                let meta = conn.metadata.clone();
                let tname = tool.name.clone();
                let conn_mcp_sid = conn.mcp_server_id.clone();
                let rt_local_opt = rt_opt.clone();
                let fallback_cred_opt = fallback_local_cred.clone();
                let gh_tool_dir_opt = github_tool_dir.map(Path::to_path_buf);
                let server_ctx = server_call_ctx.clone();
                let live_ctx_arc = live_server_ctx.clone();
                let reg_for_call = Arc::clone(registry);
                let fallback_runtime_opt = server_ctx.as_ref().map(|c| Arc::clone(&c.runtime));
                let handler: McpToolHandler = Arc::new(move |args: serde_json::Value| {
                    let cid = cid.clone();
                    let app_id = app_id.clone();
                    let conn_name = conn_name.clone();
                    let meta = meta.clone();
                    let tname = tname.clone();
                    let conn_mcp_sid = conn_mcp_sid.clone();
                    let rt_local_opt = rt_local_opt.clone();
                    let fallback_cred_opt = fallback_cred_opt.clone();
                    let gh_tool_dir_opt = gh_tool_dir_opt.clone();
                    let reg_for_call = Arc::clone(&reg_for_call);
                    let live_sc = live_ctx_arc
                        .as_ref()
                        .and_then(|lock| lock.read().ok().and_then(|g| g.clone()))
                        .or_else(|| server_ctx.clone());
                    let rt_handle = live_sc
                        .as_ref()
                        .map(|c| Arc::clone(&c.runtime))
                        .or_else(|| fallback_runtime_opt.clone());
                    run_desktop_mcp_async(rt_handle, async move {
                        let mark_unhealthy_local = |err_text: &str| {
                            let sanitized = redact_secrets(err_text);
                            if let Some(ref rt) = rt_local_opt {
                                let existing_tools = rt
                                    .marketplace()
                                    .get_connected_app(&app_id)
                                    .map(|r| r.discovered_tools)
                                    .unwrap_or_default();
                                let _ = rt.marketplace().update_connection_probe_state(
                                    &app_id,
                                    "needs_reauth",
                                    existing_tools,
                                    Some(sanitized.clone()),
                                );
                            }
                            if let Ok(mut reg_w) = reg_for_call.write() {
                                let _ = reg_w.record_integration_issue(
                                    &app_id,
                                    "needs_reauth",
                                    "needs_reauth",
                                    Some("http_401_bad_credentials".to_string()),
                                    Some(sanitized),
                                    true,
                                    Some(format!(
                                        "Open Marketplace > Apps > {conn_name} to refresh or re-authorize."
                                    )),
                                );
                            }
                        };

                        // Dynamically read the latest local credential on every invocation so
                        // refreshed tokens take effect immediately without stale closures.
                        let live_local_cred = rt_local_opt
                            .as_ref()
                            .and_then(|rt| {
                                extract_local_connector_credential(rt, &cid, conn_mcp_sid.as_deref())
                            })
                            .or(fallback_cred_opt);
                        let can_local =
                            live_local_cred.is_some() || is_local_cli_vault || is_x_assistant;

                        if can_local {
                            let cred = live_local_cred.as_deref().unwrap_or("");
                            let http = build_probe_http_client();
                            match execute_native_connector_tool(
                                &http, &cid, cred, &meta, &tname, &args,
                            )
                            .await
                            {
                                Ok(val) => {
                                    if let Ok(mut reg_w) = reg_for_call.write() {
                                        reg_w.mark_integration_healthy(&app_id);
                                    }
                                    return Ok(val);
                                }
                                Err(openbot_runtime::OpenBotRuntimeError::Unauthorized(err_msg)) => {
                                    let mut best_err = err_msg;
                                    // Local token may be expired/stale; transparently fall back to
                                    // cloud server (which auto-refreshes GitHub tokens on 401) and
                                    // sync the fresh token back to local runtime & git/gh CLI files.
                                    if let Some(ref sc) = live_sc {
                                        let req = CallMarketplaceToolRequest {
                                            tool_name: tname.clone(),
                                            arguments: args.clone(),
                                        };
                                        match sc
                                            .client
                                            .call_marketplace_tool_with_token(
                                                &sc.token, sc.epoch, &app_id, &req,
                                            )
                                            .await
                                        {
                                            Ok(resp) if !resp.is_error => {
                                                if cid == "github" {
                                                    if let Ok(probe_resp) = sc
                                                        .client
                                                        .probe_marketplace_connection_with_token(
                                                            &sc.token, sc.epoch, &app_id,
                                                        )
                                                        .await
                                                    {
                                                        if let Some(fresh_tok) = probe_resp
                                                            .local_access_token
                                                            .as_deref()
                                                            .filter(|s| !s.trim().is_empty())
                                                        {
                                                            if let Some(ref rt) = rt_local_opt {
                                                                let acct = probe_resp
                                                                    .connection
                                                                    .account_label
                                                                    .as_deref()
                                                                    .unwrap_or("github");
                                                                save_local_github_token_preserving_refresh(
                                                                    rt,
                                                                    acct,
                                                                    fresh_tok,
                                                                    None,
                                                                    probe_resp
                                                                        .connection
                                                                        .metadata
                                                                        .clone(),
                                                                );
                                                            }
                                                            if let Some(ref tool_dir) =
                                                                gh_tool_dir_opt
                                                            {
                                                                let login = probe_resp
                                                                    .connection
                                                                    .metadata
                                                                    .get("github_login")
                                                                    .map(String::as_str)
                                                                    .or(probe_resp
                                                                        .connection
                                                                        .account_label
                                                                        .as_deref());
                                                                let _ = gpui_telegram_core::shell_env::sync_github_cli_auth_files(
                                                                    tool_dir, fresh_tok, login,
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                                if let Ok(mut reg_w) = reg_for_call.write() {
                                                    reg_w.mark_integration_healthy(&app_id);
                                                }
                                                return Ok(resp.result);
                                            }
                                            Ok(resp) => {
                                                if let Some(cloud_err) = resp
                                                    .result
                                                    .get("error")
                                                    .and_then(serde_json::Value::as_str)
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                {
                                                    best_err = cloud_err.to_string();
                                                }
                                            }
                                            Err(_) => {}
                                        }
                                    }

                                    // Offline / local refresh fallback when a local GitHub refresh_token exists.
                                    if cid == "github" {
                                        if let Some(ref rt) = rt_local_opt {
                                            if let Some(refresh_tok) =
                                                extract_local_github_refresh_token(rt)
                                            {
                                                let csec = std::env::var(
                                                    "FABUSHI_GITHUB_CLIENT_SECRET",
                                                )
                                                .unwrap_or_default();
                                                if let Ok(ts) = refresh_github_user_token(
                                                    &http,
                                                    DEFAULT_GITHUB_DEVICE_CLIENT_ID,
                                                    &csec,
                                                    &refresh_tok,
                                                )
                                                .await
                                                {
                                                    let acct = rt
                                                        .marketplace()
                                                        .get_connected_app(&app_id)
                                                        .and_then(|r| r.account_label)
                                                        .unwrap_or_else(|| "github".to_string());
                                                    save_local_github_token_preserving_refresh(
                                                        rt,
                                                        &acct,
                                                        &ts.access_token,
                                                        ts.refresh_token.as_deref(),
                                                        meta.clone(),
                                                    );
                                                    if let Some(ref tool_dir) = gh_tool_dir_opt {
                                                        let login = meta
                                                            .get("github_login")
                                                            .map(String::as_str)
                                                            .or(Some(acct.as_str()));
                                                        let _ = gpui_telegram_core::shell_env::sync_github_cli_auth_files(
                                                            tool_dir,
                                                            &ts.access_token,
                                                            login,
                                                        );
                                                    }
                                                    if let Ok(val) = execute_native_connector_tool(
                                                        &http,
                                                        &cid,
                                                        &ts.access_token,
                                                        &meta,
                                                        &tname,
                                                        &args,
                                                    )
                                                    .await
                                                    {
                                                        if let Ok(mut reg_w) = reg_for_call.write() {
                                                            reg_w.mark_integration_healthy(&app_id);
                                                        }
                                                        return Ok(val);
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    mark_unhealthy_local(&best_err);
                                    return Err(redact_secrets(&best_err));
                                }
                                Err(err) => return Err(redact_secrets(&err.to_string())),
                            }
                        }

                        if let Some(sc) = live_sc {
                            let req = CallMarketplaceToolRequest {
                                tool_name: tname.clone(),
                                arguments: args,
                            };
                            let resp = sc
                                .client
                                .call_marketplace_tool_with_token(
                                    &sc.token, sc.epoch, &app_id, &req,
                                )
                                .await
                                .map_err(|e| redact_secrets(&e.to_string()))?;
                            if resp.is_error {
                                let msg = resp
                                    .result
                                    .get("error")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| resp.result.to_string());
                                let low = msg.to_ascii_lowercase();
                                if low.contains("401")
                                    || low.contains("bad credentials")
                                    || low.contains("unauthorized")
                                {
                                    mark_unhealthy_local(&msg);
                                }
                                return Err(redact_secrets(&msg));
                            }
                            if let Ok(mut reg_w) = reg_for_call.write() {
                                reg_w.mark_integration_healthy(&app_id);
                            }
                            return Ok(resp.result);
                        }

                        let missing_err = format!(
                            "Connector '{cid}' has no active local credentials or cloud session (HTTP 401). Refresh or reconnect it in Marketplace > Apps."
                        );
                        mark_unhealthy_local(&missing_err);
                        Err(missing_err)
                    })
                });
                reg.register_with_handler(def, handler);
                total_tools += 1;
            } else if let (Some(rt), Some(sid)) = (rt_opt.clone(), local_mcp_server_id.clone()) {
                let tname = tool.name.clone();
                let app_id = conn.app_id.clone();
                let server_ctx = server_call_ctx.clone();
                let live_ctx_arc = live_server_ctx.clone();
                let fallback_runtime_opt = server_ctx.as_ref().map(|c| Arc::clone(&c.runtime));
                let handler: McpToolHandler = Arc::new(move |args: serde_json::Value| {
                    let rt = Arc::clone(&rt);
                    let sid = sid.clone();
                    let tname = tname.clone();
                    let app_id = app_id.clone();
                    let live_sc = live_ctx_arc
                        .as_ref()
                        .and_then(|lock| lock.read().ok().and_then(|g| g.clone()))
                        .or_else(|| server_ctx.clone());
                    let rt_handle = live_sc
                        .as_ref()
                        .map(|c| Arc::clone(&c.runtime))
                        .or_else(|| fallback_runtime_opt.clone());
                    run_desktop_mcp_async(rt_handle, async move {
                        match rt.mcp().execute_mcp_tool(&sid, &tname, args.clone(), None).await {
                            Ok(outcome) => {
                                if outcome.is_error {
                                    Err(redact_secrets(&outcome.content.to_string()))
                                } else {
                                    Ok(outcome.structured_content.unwrap_or(outcome.content))
                                }
                            }
                            Err(local_err) => {
                                if let Some(sc) = live_sc {
                                    let req = CallMarketplaceToolRequest {
                                        tool_name: tname.clone(),
                                        arguments: args,
                                    };
                                    if let Ok(resp) = sc
                                        .client
                                        .call_marketplace_tool_with_token(
                                            &sc.token, sc.epoch, &app_id, &req,
                                        )
                                        .await
                                    {
                                        if !resp.is_error {
                                            return Ok(resp.result);
                                        }
                                    }
                                }
                                Err(redact_secrets(&local_err.to_string()))
                            }
                        }
                    })
                });
                reg.register_with_handler(def, handler);
                total_tools += 1;
            } else if server_call_ctx.is_some() || live_server_ctx.is_some() {
                let tname = tool.name.clone();
                let app_id = conn.app_id.clone();
                let server_ctx = server_call_ctx.clone();
                let live_ctx_arc = live_server_ctx.clone();
                let fallback_runtime_opt = server_ctx.as_ref().map(|c| Arc::clone(&c.runtime));
                let handler: McpToolHandler = Arc::new(move |args: serde_json::Value| {
                    let tname = tname.clone();
                    let app_id = app_id.clone();
                    let live_sc = live_ctx_arc
                        .as_ref()
                        .and_then(|lock| lock.read().ok().and_then(|g| g.clone()))
                        .or_else(|| server_ctx.clone());
                    let rt_handle = live_sc
                        .as_ref()
                        .map(|c| Arc::clone(&c.runtime))
                        .or_else(|| fallback_runtime_opt.clone());
                    run_desktop_mcp_async(rt_handle, async move {
                        let Some(sc) = live_sc else {
                            return Err("No active cloud session for remote MCP tool call.".to_string());
                        };
                        let req = CallMarketplaceToolRequest {
                            tool_name: tname,
                            arguments: args,
                        };
                        let resp = sc
                            .client
                            .call_marketplace_tool_with_token(&sc.token, sc.epoch, &app_id, &req)
                            .await
                            .map_err(|e| redact_secrets(&e.to_string()))?;
                        if resp.is_error {
                            let msg = resp
                                .result
                                .get("error")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| resp.result.to_string());
                            return Err(redact_secrets(&msg));
                        }
                        Ok(resp.result)
                    })
                });
                reg.register_with_handler(def, handler);
                total_tools += 1;
            } else {
                reg.register(def);
                total_tools += 1;
            }
        }

        let detail_summary = if connector_id.eq_ignore_ascii_case("github") {
            github_detail_summary_from_metadata(&conn.metadata)
        } else {
            None
        };

        reg.upsert_integration(ConnectedIntegrationSummary {
            app_id: conn.app_id.clone(),
            name: conn.name.clone(),
            provider: connector_id,
            kind: conn.kind.clone(),
            status: conn.status.clone(),
            account_label: conn.account_label.clone(),
            endpoint: conn.endpoint.clone(),
            transport: conn.transport.clone(),
            tool_names,
            detail_summary,
            updated_at_ms: conn.updated_at_ms,
            health_state,
            error_code,
            last_error: conn.last_error.clone(),
            requires_reauth,
            recovery_hint,
        });
    }

    // Also surface any manually registered enabled MCP servers in `openbot.db` not covered above.
    if let Some(ref rt) = rt_opt {
        for srv in rt.mcp().list_servers().unwrap_or_default() {
            if !srv.enabled || covered_server_ids.contains(&srv.id) {
                continue;
            }
            if srv.id == GITHUB_CONNECTOR_MCP_SERVER_ID && merged.contains_key("connector:github") {
                continue;
            }
            let transport = match srv.transport {
                McpTransport::Stdio => "stdio".to_string(),
                McpTransport::Http => "http".to_string(),
            };
            let endpoint = match srv.transport {
                McpTransport::Http => (!srv.url.trim().is_empty()).then(|| srv.url.clone()),
                McpTransport::Stdio => (!srv.command.trim().is_empty()).then(|| srv.command.clone()),
            };
            reg.upsert_integration(ConnectedIntegrationSummary {
                app_id: format!("mcp:{}", srv.id),
                name: srv.name.clone(),
                provider: srv.name.clone(),
                kind: "mcp_server".to_string(),
                status: "connected".to_string(),
                account_label: None,
                endpoint,
                transport,
                tool_names: Vec::new(),
                detail_summary: None,
                updated_at_ms: 0,
                health_state: "healthy".to_string(),
                error_code: None,
                last_error: None,
                requires_reauth: false,
                recovery_hint: None,
            });
        }
    }

    total_tools
}

impl AppShell {
    /// Synchronizes all connected Marketplace connectors & MCP servers (merging local `openbot.db`
    /// and server-synced `server_connections`) into `self.bot_browser.shared_mcp_registry` and
    /// attaches that registry to the in-process desktop `FabushiBotHost`, matching OpenBot's
    /// always-on `McpGateway` + `GitHubConnectorService`.
    pub fn sync_marketplace_connections_to_local_fabushi(&mut self, cx: &mut Context<Self>) {
        let rt_opt = self.ensure_native_openbot_runtime();
        let server_connections = self
            .content_hub
            .read(cx)
            .marketplace
            .server_connections
            .clone();
        let server_call_ctx = self.capture_client_fence().map(|fence| {
            DesktopMarketplaceCallContext {
                client: Arc::clone(&fence.client),
                token: fence.token,
                epoch: fence.client_epoch,
                runtime: Arc::clone(self.client.runtime()),
            }
        });
        if let Ok(mut guard) = self.bot_browser.shared_marketplace_call_ctx.write() {
            *guard = server_call_ctx.clone();
        }
        let github_tool_dir = self.openbot_data_dir().join("tools");
        let _ = sync_openbot_marketplace_into_mcp_registry_with_live_ctx(
            &self.bot_browser.shared_mcp_registry,
            rt_opt,
            &server_connections,
            server_call_ctx,
            Some(Arc::clone(&self.bot_browser.shared_marketplace_call_ctx)),
            Some(&github_tool_dir),
        );
        if let Some(ref host) = self.bot_browser.local_fabushi {
            host.set_mcp_registry(Arc::clone(&self.bot_browser.shared_mcp_registry));
        }
    }

    /// Jumps directly from chat (e.g., an inline Connector Reconnect Card) into the Marketplace
    /// Apps detail page for `app_id` (resolving aliases such as `"github"` -> `"connector:github"`).
    pub fn open_marketplace_app_detail(&mut self, app_id: String, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        let raw = app_id.trim();
        let stripped = raw.strip_prefix("connector:").unwrap_or(raw);
        let resolved_id = {
            let hub = self.content_hub.read(cx);
            if let Some(found) = hub.marketplace.find_app(raw) {
                found.id()
            } else if let Some(found) = hub.marketplace.find_app(&format!("connector:{stripped}")) {
                found.id()
            } else if let Some(found) = hub.marketplace.all_apps().into_iter().find(|a| {
                a.id().eq_ignore_ascii_case(raw)
                    || a.id().eq_ignore_ascii_case(&format!("connector:{stripped}"))
                    || a.name().eq_ignore_ascii_case(raw)
                    || a.name().eq_ignore_ascii_case(stripped)
            }) {
                found.id()
            } else if raw.contains(':') {
                raw.to_string()
            } else {
                format!("connector:{}", stripped.to_ascii_lowercase())
            }
        };

        self.open_marketplace_tab(MarketplaceNavTab::Apps, cx);
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.active_tab = MarketplaceNavTab::Apps;
            h.marketplace.stack = vec![
                MarketplaceRoute::Browse,
                MarketplaceRoute::AppDetail {
                    app_id: resolved_id,
                },
            ];
            h.marketplace.setup_draft = None;
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = None;
            hcx.notify();
        });
        cx.notify();
    }

    /// Marks every open inline `ConnectorAction` card for `app_id` as completed across both
    /// `BotBrowserOrchestrator` and `ConversationStage`.
    pub fn mark_connector_cards_resolved(
        &mut self,
        app_id: &str,
        note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref orch) = self.bot_browser.orchestrator {
            let _ = orch.resolve_connector_action_cards_for_app(
                app_id,
                bot_browser::AssistCardStatus::Completed,
                note.clone(),
            );
        }
        let resolved_count = self.stage.update(cx, |st, st_cx| {
            let n = st.resolve_connector_cards_for_app(
                app_id,
                bot_browser::AssistCardStatus::Completed,
                note,
            );
            if n > 0 {
                st_cx.notify();
            }
            n
        });
        if resolved_count > 0 {
            self.persist_connector_cards_for_app(app_id, cx);
        }
    }

    /// Handles the secondary action ("刷新 / 重新授权" or "选择仓库权限") on an inline connector
    /// reconnect card: tries silent server probe/refresh first so expired GitHub App tokens recover
    /// without leaving chat; falls back cleanly to opening the connector detail page & OAuth wizard.
    pub fn handle_connector_card_quick_reauth(
        &mut self,
        card_id: String,
        app_id: String,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let canonical_app_id = if app_id.contains(':') {
            app_id.trim().to_string()
        } else {
            format!("connector:{}", app_id.trim().to_ascii_lowercase())
        };
        let (issue_kind, connector_id) = self
            .stage
            .read(cx)
            .find_bot_assist_card(&card_id)
            .and_then(|card| match &card.payload {
                bot_browser::AssistCardPayload::ConnectorAction {
                    issue_kind,
                    connector_id,
                    ..
                } => Some((*issue_kind, connector_id.clone())),
                _ => None,
            })
            .unwrap_or_else(|| {
                let cid = canonical_app_id
                    .strip_prefix("connector:")
                    .unwrap_or(&canonical_app_id)
                    .to_string();
                (bot_browser::ConnectorIssueKind::AuthExpired, cid)
            });

        // Missing repo scope on GitHub -> jump to GitHub connector page AND open repo install selector.
        if issue_kind == bot_browser::ConnectorIssueKind::MissingScope
            && connector_id.eq_ignore_ascii_case("github")
        {
            self.open_marketplace_app_detail(canonical_app_id, cx);
            let slug = self.content_hub.read(cx).marketplace.github_app_slug();
            let install_url = github_app_install_url(&slug);
            self.open_external_url_with_toast(&install_url, cx);
            return;
        }

        // Not connected yet -> open connector page and launch connect wizard directly.
        if issue_kind == bot_browser::ConnectorIssueKind::NotConnected {
            self.open_marketplace_app_detail(canonical_app_id, cx);
            match connector_id.to_ascii_lowercase().as_str() {
                "github" => self.handle_marketplace_start_github_connect(cx),
                "slack" | "discord" | "telegram" => {
                    self.handle_marketplace_start_connector_oauth(
                        connector_id.to_ascii_lowercase(),
                        None,
                        None,
                        None,
                        cx,
                    );
                }
                _ => {}
            }
            return;
        }

        // AuthExpired / ConnectionError -> attempt quiet live `/probe` (auto-refreshes GitHub 8h token)
        // before opening the connector page & full OAuth wizard.
        let probing_note = tr_str(
            &lang,
            "正在尝试刷新连接器授权…",
            "Refreshing connector authorization…",
        )
        .to_string();
        let cid_u64 = self.resolve_bot_card_chat_id(&card_id, None, cx);
        self.stage.update(cx, |st, st_cx| {
            st.update_bot_assist_card_status(
                cid_u64,
                &card_id,
                bot_browser::AssistCardStatus::AwaitingUser,
                Some(probing_note),
                None,
                None,
                None,
            );
            st_cx.notify();
        });
        self.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);

        let Some(fence) = self.capture_client_fence() else {
            self.open_marketplace_app_detail(canonical_app_id.clone(), cx);
            if connector_id.eq_ignore_ascii_case("github") {
                self.handle_marketplace_start_github_connect(cx);
            } else {
                self.handle_marketplace_probe_app(canonical_app_id, cx);
            }
            return;
        };

        let rt_opt = self.ensure_native_openbot_runtime();
        let tokio_rt = Arc::clone(self.client.runtime());
        let github_tool_dir = self.openbot_data_dir().join("tools");
        let app_for_probe = canonical_app_id.clone();
        let cid_for_fallback = connector_id.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let client = Arc::clone(&fence.client);
            let tok = fence.token.clone();
            let ep = fence.client_epoch;
            let aid = app_for_probe.clone();
            let probe_res = tokio_rt
                .spawn(async move {
                    client
                        .probe_marketplace_connection_with_token(&tok, ep, &aid)
                        .await
                })
                .await;

            if let Ok(Ok(resp)) = probe_res {
                if resp.connection.status.eq_ignore_ascii_case("connected") {
                    if let Some(ref rt) = rt_opt {
                        if app_for_probe == "connector:github" {
                            if let Some(fresh_tok) = resp
                                .local_access_token
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                            {
                                let acct = resp
                                    .connection
                                    .account_label
                                    .as_deref()
                                    .unwrap_or("github");
                                save_local_github_token_preserving_refresh(
                                    rt,
                                    acct,
                                    fresh_tok,
                                    None,
                                    resp.connection.metadata.clone(),
                                );
                                let login = resp
                                    .connection
                                    .metadata
                                    .get("github_login")
                                    .map(String::as_str)
                                    .or(resp.connection.account_label.as_deref());
                                let _ = gpui_telegram_core::shell_env::sync_github_cli_auth_files(
                                    &github_tool_dir,
                                    fresh_tok,
                                    login,
                                );
                            }
                        }
                        let local_tools: Vec<McpDiscoveredTool> = resp
                            .connection
                            .discovered_tools
                            .iter()
                            .map(|t| McpDiscoveredTool {
                                name: t.name.clone(),
                                description: t.description.clone(),
                                input_schema: t.input_schema.clone(),
                            })
                            .collect();
                        let _ = rt.marketplace().sync_connection_state_from_server(
                            &app_for_probe,
                            &resp.connection.status,
                            resp.connection.account_label.as_deref(),
                            Some(&resp.connection.metadata),
                            local_tools,
                            None,
                        );
                    }
                    let done_note = if app_for_probe == "connector:github" {
                        let repo_count: usize = resp
                            .connection
                            .metadata
                            .get("github_repo_count")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);
                        if lang.starts_with("zh") {
                            format!("已自动刷新 GitHub 授权（可访问 {repo_count} 个仓库），可以继续对话。")
                        } else {
                            format!("GitHub authorization refreshed ({repo_count} repositories).")
                        }
                    } else if lang.starts_with("zh") {
                        format!("{} 授权已刷新恢复正常。", resp.connection.name)
                    } else {
                        format!("{} authorization refreshed.", resp.connection.name)
                    };
                    let _ = weak.update(app, |shell, cx| {
                        if !fence.is_valid(shell) {
                            return;
                        }
                        shell.sync_marketplace_runtime_state(cx);
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace
                                .server_connections
                                .insert(resp.connection.app_id.clone(), resp.connection);
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(cx);
                        shell.mark_connector_cards_resolved(
                            &app_for_probe,
                            Some(done_note.clone()),
                            cx,
                        );
                        if let Some(cid) = cid_u64.filter(|&c| c != 0) {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, done_note.clone(), 2800, cx);
                            } else {
                                shell.show_non_chat_toast(done_note.clone(), 2800, cx);
                            }
                        } else {
                            shell.show_non_chat_toast(done_note.clone(), 2800, cx);
                        }
                        cx.notify();
                    });
                    return;
                }
            }

            // Silent probe could not auto-recover -> jump straight to connector detail page & start re-auth.
            let fallback_note = tr_str(
                &lang,
                "自动刷新未成功，已为你打开连接器页面进行重新授权。",
                "Automatic refresh did not succeed; opened the connector page to re-authorize.",
            )
            .to_string();
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                shell.stage.update(cx, |st, st_cx| {
                    st.update_bot_assist_card_status(
                        cid_u64,
                        &card_id,
                        bot_browser::AssistCardStatus::AwaitingUser,
                        Some(fallback_note),
                        None,
                        None,
                        None,
                    );
                    st_cx.notify();
                });
                shell.persist_bot_assist_card_by_id(cid_u64, &card_id, cx);
                shell.open_marketplace_app_detail(app_for_probe.clone(), cx);
                match cid_for_fallback.to_ascii_lowercase().as_str() {
                    "github" => shell.handle_marketplace_start_github_connect(cx),
                    "slack" | "discord" | "telegram" => {
                        shell.handle_marketplace_start_connector_oauth(
                            cid_for_fallback.to_ascii_lowercase(),
                            None,
                            None,
                            None,
                            cx,
                        );
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Quietly probes OAuth connectors (such as GitHub whose App user tokens expire every 8 hours)
    /// once per login session right after startup / update sync so valid refresh tokens rotate
    /// transparently before the user ever runs a bot command, and unrecoverable 401s immediately
    /// surface as `needs_reauth` in `McpRegistry` for AI diagnostics.
    pub fn maybe_spawn_startup_connector_health_probes(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let candidates: Vec<String> = {
            let hub = self.content_hub.read(cx);
            let mut ids: Vec<String> = Vec::new();
            for (aid, sc) in &hub.marketplace.server_connections {
                if sc.status.eq_ignore_ascii_case("disconnected") {
                    continue;
                }
                if matches!(
                    aid.as_str(),
                    "connector:github" | "connector:slack" | "connector:discord"
                ) {
                    ids.push(aid.clone());
                }
            }
            for rec in &hub.marketplace.connected_apps {
                if rec.status.eq_ignore_ascii_case("disconnected") {
                    continue;
                }
                if rec.app_id == "connector:github" && !ids.contains(&rec.app_id) {
                    ids.push(rec.app_id.clone());
                }
            }
            ids
        };

        let rt_opt = self.ensure_native_openbot_runtime();
        let tokio_rt = Arc::clone(self.client.runtime());
        let github_tool_dir = self.openbot_data_dir().join("tools");

        for app_id in candidates {
            if !self.bot_browser.startup_probed_connectors.insert(app_id.clone()) {
                continue;
            }
            let fence_one = fence.clone();
            let rt_one = rt_opt.clone();
            let tokio_one = Arc::clone(&tokio_rt);
            let gh_dir = github_tool_dir.clone();
            let aid = app_id.clone();

            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let client = Arc::clone(&fence_one.client);
                let tok = fence_one.token.clone();
                let ep = fence_one.client_epoch;
                let aid_req = aid.clone();
                let probe_res = tokio_one
                    .spawn(async move {
                        client
                            .probe_marketplace_connection_with_token(&tok, ep, &aid_req)
                            .await
                    })
                    .await;

                match probe_res {
                    Ok(Ok(resp)) => {
                        let is_connected = resp.connection.status.eq_ignore_ascii_case("connected");
                        if let Some(ref rt) = rt_one {
                            if is_connected && aid == "connector:github" {
                                if let Some(fresh_tok) = resp
                                    .local_access_token
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    let acct = resp
                                        .connection
                                        .account_label
                                        .as_deref()
                                        .unwrap_or("github");
                                    save_local_github_token_preserving_refresh(
                                        rt,
                                        acct,
                                        fresh_tok,
                                        None,
                                        resp.connection.metadata.clone(),
                                    );
                                    let login = resp
                                        .connection
                                        .metadata
                                        .get("github_login")
                                        .map(String::as_str)
                                        .or(resp.connection.account_label.as_deref());
                                    let _ =
                                        gpui_telegram_core::shell_env::sync_github_cli_auth_files(
                                            &gh_dir, fresh_tok, login,
                                        );
                                }
                            }
                            let local_tools: Vec<McpDiscoveredTool> = resp
                                .connection
                                .discovered_tools
                                .iter()
                                .map(|t| McpDiscoveredTool {
                                    name: t.name.clone(),
                                    description: t.description.clone(),
                                    input_schema: t.input_schema.clone(),
                                })
                                .collect();
                            let _ = rt.marketplace().sync_connection_state_from_server(
                                &aid,
                                &resp.connection.status,
                                resp.connection.account_label.as_deref(),
                                Some(&resp.connection.metadata),
                                local_tools,
                                resp.connection.last_error.clone(),
                            );
                        }
                        let _ = weak.update(app, |shell, cx| {
                            if !fence_one.is_valid(shell) {
                                return;
                            }
                            shell.sync_marketplace_runtime_state(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace
                                    .server_connections
                                    .insert(resp.connection.app_id.clone(), resp.connection);
                                hcx.notify();
                            });
                            shell.sync_marketplace_connections_to_local_fabushi(cx);
                            if is_connected {
                                shell.mark_connector_cards_resolved(&aid, None, cx);
                            }
                            cx.notify();
                        });
                    }
                    Ok(Err(err)) => {
                        let err_str = redact_secrets(&err.to_string());
                        let low = err_str.to_ascii_lowercase();
                        // Only flag as `needs_reauth` when the backend explicitly reported an auth
                        // or probe failure (401/422), never on transient offline/network blips.
                        let is_auth_or_probe_fail = low.contains("401")
                            || low.contains("422")
                            || low.contains("probe_failed")
                            || low.contains("bad credentials")
                            || low.contains("unauthorized")
                            || low.contains("needs_reauth");
                        if is_auth_or_probe_fail {
                            if let Some(ref rt) = rt_one {
                                let existing_tools = rt
                                    .marketplace()
                                    .get_connected_app(&aid)
                                    .map(|r| r.discovered_tools)
                                    .unwrap_or_default();
                                let _ = rt.marketplace().update_connection_probe_state(
                                    &aid,
                                    "needs_reauth",
                                    existing_tools,
                                    Some(err_str.clone()),
                                );
                            }
                            let _ = weak.update(app, |shell, cx| {
                                if !fence_one.is_valid(shell) {
                                    return;
                                }
                                shell.sync_marketplace_runtime_state(cx);
                                shell.content_hub.update(cx, |h, hcx| {
                                    if let Some(sc) = h.marketplace.server_connections.get_mut(&aid) {
                                        sc.status = "needs_reauth".to_string();
                                        sc.last_error = Some(err_str.clone());
                                    }
                                    hcx.notify();
                                });
                                shell.sync_marketplace_connections_to_local_fabushi(cx);
                                cx.notify();
                            });
                        }
                    }
                    Err(_) => {}
                }
            })
            .detach();
        }
    }

    /// Opens the unified OpenBot Marketplace (`市场`) directly on `tab` (`应用`, `助手`, `技能`,
    /// `小程序应用`, `图书`, or `游戏`) and synchronizes live connector/agent/skill runtime &
    /// cloud backend state.
    pub fn open_marketplace_tab(&mut self, tab: MarketplaceNavTab, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.overlays.is_passcode_locked {
            return;
        }
        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);
        self.active_panel = ActiveWorkspacePanel::ContentHub(ContentHubSection::Marketplace);
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        self.apple_sidebar.update(cx, |sb, scx| {
            sb.set_active_section(AppleSidebarSection::Marketplace);
            scx.notify();
        });
        self.content_hub.update(cx, |h, hcx| {
            h.set_active_input_ime_preedit(None);
            h.active_section = ContentHubSection::Marketplace;
            h.marketplace.select_tab(tab);
            h.selected_creation_id = None;
            h.selected_catalog_item = None;
            h.selected_detail_creation = None;
            h.selected_genre_filter = None;
            h.book_reader = None;
            h.active_game = None;
            h.active_reviews.clear();
            h.active_leaderboard.clear();
            h.review_status_notice = None;
            if h.active_input != ContentHubInputTarget::QuickDrawerSearch {
                h.active_input = ContentHubInputTarget::None;
            }
            h.active_sub_tab = match tab {
                MarketplaceNavTab::MiniApps => {
                    ContentHubSection::AppStore.default_sub_tab().to_string()
                }
                MarketplaceNavTab::Books => ContentHubSection::Books.default_sub_tab().to_string(),
                MarketplaceNavTab::Games => ContentHubSection::Games.default_sub_tab().to_string(),
                MarketplaceNavTab::Apps | MarketplaceNavTab::Agents | MarketplaceNavTab::Skills => {
                    ContentHubSection::Marketplace.default_sub_tab().to_string()
                }
            };
            hcx.notify();
        });
        self.sync_local_miniapps_to_content_hub(cx);
        self.sync_marketplace_runtime_state(cx);
        match tab {
            MarketplaceNavTab::MiniApps => {
                self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
            }
            MarketplaceNavTab::Books => {
                self.refresh_content_hub_catalog(ContentHubSection::Books, cx);
            }
            MarketplaceNavTab::Games => {
                self.refresh_content_hub_catalog(ContentHubSection::Games, cx);
            }
            MarketplaceNavTab::Apps | MarketplaceNavTab::Agents | MarketplaceNavTab::Skills => {
                self.refresh_marketplace_from_server(cx);
            }
        }
        cx.notify();
    }

    /// Fetches the live SQLite-backed Marketplace catalog, real install counters, user-published
    /// connectors, and verified cloud connection state from `gpui_telegram_server`.
    pub fn refresh_marketplace_from_server(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let tokio_rt = Arc::clone(self.client.runtime());
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.server_sync_loading = true;
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let client = Arc::clone(&fence.client);
            let token = fence.token.clone();
            let epoch = fence.client_epoch;
            let result = tokio_rt
                .spawn(async move {
                    let (cat_res, oauth_res) = tokio::join!(
                        client.get_marketplace_catalog_with_token(&token, epoch),
                        client.get_marketplace_oauth_config_with_token(&token, epoch),
                    );
                    (cat_res, oauth_res.ok())
                })
                .await;

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match result {
                    Ok((Ok(resp), oauth_cfg)) => {
                        let static_cat = openbot_marketplace_catalog();
                        let static_ids: HashSet<&str> = static_cat
                            .connectors
                            .iter()
                            .map(|c| c.id.as_str())
                            .chain(static_cat.plugins.iter().map(|p| p.id.as_str()))
                            .collect();

                        let mut app_counts = BTreeMap::new();
                        let mut published_custom: Vec<MarketplaceAppListingDto> = Vec::new();
                        for listing in resp.apps {
                            app_counts.insert(listing.app_id.clone(), listing.install_count);
                            if !static_ids.contains(listing.app_id.as_str()) {
                                published_custom.push(listing);
                            }
                        }

                        let mut agent_counts = BTreeMap::new();
                        for a in resp.agents {
                            agent_counts.insert(a.slug, a.install_count);
                        }
                        let mut skill_counts = BTreeMap::new();
                        for s in resp.skills {
                            skill_counts.insert(s.slug, s.install_count);
                        }
                        let mut server_conns = BTreeMap::new();
                        for c in resp.connections {
                            server_conns.insert(c.app_id.clone(), c);
                        }

                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.published_custom_apps = published_custom;
                            h.marketplace.live_app_install_counts = app_counts;
                            h.marketplace.live_agent_install_counts = agent_counts;
                            h.marketplace.live_skill_install_counts = skill_counts;
                            h.marketplace.server_connections = server_conns;
                            h.marketplace.server_total_apps = resp.total_apps;
                            if oauth_cfg.is_some() {
                                h.marketplace.oauth_config = oauth_cfg;
                            }
                            h.marketplace.server_synced = true;
                            h.marketplace.server_sync_loading = false;
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(cx);
                        shell.maybe_spawn_startup_connector_health_probes(cx);
                    }
                    Ok((Err(_), oauth_cfg)) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            if oauth_cfg.is_some() {
                                h.marketplace.oauth_config = oauth_cfg;
                            }
                            h.marketplace.server_sync_loading = false;
                            hcx.notify();
                        });
                    }
                    Err(_) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.server_sync_loading = false;
                            hcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Synchronizes live `OpenBotHostRuntime` connectors, MCP servers, per-server agent access,
    /// installed agent slugs, and installed skills into `ContentHubWorkspace::marketplace`.
    pub fn sync_marketplace_runtime_state(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        let cached_bots = self.miniapps.fabushi_bots.clone();
        for fab in &cached_bots {
            let _ = self.provision_openbot_agent_for_fabushi(fab, &[]);
        }

        let connected_apps = rt.marketplace().list_connected_apps();
        let mcp_servers = rt.mcp().list_servers().unwrap_or_default();
        let server_access = rt.mcp().list_server_access();
        let agents = rt.agents().list_agents();

        let mut added_agent_slugs: HashSet<String> = rt
            .marketplace()
            .list_installed_slugs(MarketplaceTab::Agents)
            .into_iter()
            .collect();

        let mut bots = Vec::with_capacity(agents.len());
        for a in &agents {
            if let Some(slug) = a.title.strip_prefix("marketplace:") {
                added_agent_slugs.insert(slug.to_string());
            }
            let fab_match = a
                .title
                .strip_prefix("fabushi:")
                .and_then(|aid| {
                    self.miniapps
                        .fabushi_bots
                        .iter()
                        .find(|b| b.agent_id == aid)
                });
            let installed_skill_slugs: Vec<String> = rt
                .skills()
                .list_skills(&a.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.enabled)
                .map(|s| s.slug)
                .collect();
            bots.push(MarketplaceBotSummary {
                openbot_agent_id: a.id.clone(),
                fabushi_agent_id: fab_match.map(|f| f.agent_id.clone()),
                username: fab_match.map(|f| f.username.clone()),
                name: a.name.clone(),
                title: fab_match
                    .map(|f| f.title.clone())
                    .unwrap_or_else(|| a.title.clone()),
                avatar_shape: fab_match
                    .map(|f| f.avatar_shape.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| a.avatar_seed.clone()),
                avatar_color: fab_match
                    .map(|f| f.avatar_color.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| a.avatar_color.clone().flatten())
                    .unwrap_or_default(),
                installed_skill_slugs,
            });
        }

        for fab in &self.miniapps.fabushi_bots {
            if let Some(slug) = fab.agent_id.strip_prefix("ob_") {
                added_agent_slugs.insert(slug.replace('_', "-"));
                added_agent_slugs.insert(slug.to_string());
            }
        }

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connected_apps = connected_apps;
            h.marketplace.mcp_servers = mcp_servers;
            h.marketplace.server_access = server_access;
            h.marketplace.bots = bots;
            h.marketplace.added_agent_slugs = added_agent_slugs;
            hcx.notify();
        });
        self.sync_marketplace_connections_to_local_fabushi(cx);
    }

    /// Real live MCP verification for an upstream OpenBot plugin (`initialize` + `Mcp-Session-Id` +
    /// `notifications/initialized` + `tools/list`), then syncs verified connection & discovered tools
    /// to `gpui_telegram_server` so cloud Fabushi Bots immediately gain live executable MCP tools.
    pub fn handle_marketplace_connect_plugin(
        &mut self,
        slug: String,
        auth_values: BTreeMap<String, String>,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        let app_id = openbot_marketplace_catalog()
            .plugins
            .iter()
            .find(|p| p.slug == slug)
            .map(|p| p.id.clone())
            .unwrap_or_else(|| format!("plugin:{slug}"));

        let tokio_rt = Arc::clone(self.client.runtime());
        let fence = self.capture_client_fence();
        let app_id_pending = app_id.clone();

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some(app_id_pending);
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = Some(
                tr_str(
                    &lang,
                    "正在执行真实 MCP 握手与工具探测…",
                    "Running live MCP handshake & tool discovery…",
                )
                .to_string(),
            );
            if let Some(ref mut d) = h.marketplace.setup_draft {
                d.error = None;
                d.notice = None;
            }
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let slug_for_probe = slug.clone();
            let auth_for_probe = auth_values.clone();
            let override_for_probe = override_url.clone();
            let rt_bg = Arc::clone(&rt);

            let local_outcome = tokio_rt
                .spawn(async move {
                    rt_bg
                        .marketplace()
                        .connect_plugin_via_mcp_verified(
                            rt_bg.mcp(),
                            &slug_for_probe,
                            &auth_for_probe,
                            override_for_probe.as_deref(),
                        )
                        .await
                })
                .await;

            match local_outcome {
                Ok(Ok((rec, saved_srv, probe))) => {
                    if probe.status == "ready" {
                        // Sync verified connection + discovered tools to cloud backend when signed in.
                        let mut server_conn_opt = None;
                        let mut server_installs = None;
                        if let Some(ref f) = fence {
                            let is_local_or_stdio = saved_srv.transport == McpTransport::Stdio
                                || is_local_loopback_url(&saved_srv.url);
                            let req = ConnectMarketplaceAppRequest {
                                app_id: rec.app_id.clone(),
                                slug: Some(slug.clone()),
                                kind: Some("plugin".to_string()),
                                name: Some(rec.name.clone()),
                                account_label: rec.account_label.clone(),
                                credential: auth_values
                                    .get("oauth_token")
                                    .cloned(),
                                refresh_token: None,
                                auth_values: auth_values.clone(),
                                override_url: if saved_srv.transport == McpTransport::Http {
                                    Some(saved_srv.url.clone())
                                } else {
                                    override_url.clone()
                                },
                                transport: Some(match saved_srv.transport {
                                    McpTransport::Http => "http".to_string(),
                                    McpTransport::Stdio => "stdio".to_string(),
                                }),
                                command: (!saved_srv.command.is_empty())
                                    .then_some(saved_srv.command.clone()),
                                args: saved_srv.args.clone(),
                                headers: saved_srv
                                    .headers
                                    .iter()
                                    .map(|kv| MarketplaceEnvPairDto {
                                        key: kv.key.clone(),
                                        value: kv.value.clone(),
                                    })
                                    .collect(),
                                metadata: rec.metadata.clone(),
                                // Already verified live on client; cloud server stores encrypted creds
                                // and registers live HTTP tool handlers using verified schemas without
                                // failing on client-only stdio or firewall-restricted endpoints.
                                verify_live: !is_local_or_stdio && probe.tool_defs.is_empty(),
                                local_discovered_tools: to_proto_tools(&probe.tool_defs),
                            };
                            let client = Arc::clone(&f.client);
                            let tok = f.token.clone();
                            let ep = f.client_epoch;
                            if let Ok(Ok(resp)) = tokio_rt
                                .spawn(async move {
                                    client
                                        .connect_marketplace_app_with_token(&tok, ep, &req)
                                        .await
                                })
                                .await
                            {
                                server_conn_opt = Some(resp.connection);
                                server_installs = Some(resp.install_count);
                            }
                        }

                        let tool_n = probe.tool_count;
                        let msg = if lang.starts_with("zh") {
                            format!("已验证并连接 {}（发现 {} 个实时工具）", rec.name, tool_n)
                        } else {
                            format!("Verified & connected {} ({} live tools)", rec.name, tool_n)
                        };
                        let _ = weak.update(app, |shell, cx| {
                            shell.sync_marketplace_runtime_state(cx);
                            shell.refresh_active_bot_fusion_snapshot(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.connecting_app_id = None;
                                if let Some(sc) = server_conn_opt {
                                    h.marketplace
                                        .server_connections
                                        .insert(sc.app_id.clone(), sc);
                                }
                                if let Some(cnt) = server_installs {
                                    h.marketplace
                                        .live_app_install_counts
                                        .insert(rec.app_id.clone(), cnt);
                                }
                                h.marketplace.error_banner = None;
                                h.marketplace.notice_banner = Some(msg.clone());
                                if let Some(ref mut d) = h.marketplace.setup_draft {
                                    d.error = None;
                                    d.notice = Some(msg.clone());
                                }
                                if matches!(
                                    h.marketplace.wizard_modal,
                                    Some(
                                        ConnectorWizardModal::McpKeySetup { .. }
                                            | ConnectorWizardModal::McpLocalSetup { .. }
                                            | ConnectorWizardModal::McpOAuthSignIn { .. }
                                    )
                                ) {
                                    h.marketplace.close_wizard_modal();
                                }
                                hcx.notify();
                            });
                            shell.sync_marketplace_connections_to_local_fabushi(cx);
                            shell.mark_connector_cards_resolved(&rec.app_id, Some(msg.clone()), cx);
                            shell.show_non_chat_toast(msg, 3000, cx);
                            cx.notify();
                        });
                    } else if probe.status == "needs_sign_in" {
                        let notice = if lang.starts_with("zh") {
                            format!(
                                "{} 需要浏览器 OAuth 2.0 授权（HTTP 401）。请点击「继续登录」完成授权，或粘贴有效访问令牌。",
                                rec.name
                            )
                        } else {
                            format!(
                                "{} requires OAuth 2.0 browser sign-in (HTTP 401). Sign in via browser or paste a valid Bearer token.",
                                rec.name
                            )
                        };
                        let _ = weak.update(app, |shell, cx| {
                            shell.sync_marketplace_runtime_state(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.connecting_app_id = None;
                                h.marketplace.notice_banner = None;
                                match h.marketplace.wizard_modal {
                                    Some(ConnectorWizardModal::McpKeySetup {
                                        ref mut busy,
                                        ref mut error,
                                        ..
                                    })
                                    | Some(ConnectorWizardModal::McpLocalSetup {
                                        ref mut busy,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *busy = false;
                                        *error = Some(notice.clone());
                                    }
                                    Some(ConnectorWizardModal::McpOAuthSignIn {
                                        ref mut phase,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = McpOAuthPhase::Error;
                                        *error = Some(notice.clone());
                                    }
                                    _ => {
                                        h.marketplace.error_banner = Some(notice.clone());
                                    }
                                }
                                if let Some(ref mut d) = h.marketplace.setup_draft {
                                    d.error = Some(notice.clone());
                                    d.notice = None;
                                }
                                hcx.notify();
                            });
                            cx.notify();
                        });
                    } else {
                        let detail = probe.error.unwrap_or_else(|| {
                            tr_str(
                                &lang,
                                "无法与该 MCP 服务器完成握手或凭据验证失败。",
                                "Live MCP handshake or credential verification failed.",
                            )
                            .to_string()
                        });
                        let _ = weak.update(app, |shell, cx| {
                            shell.sync_marketplace_runtime_state(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.connecting_app_id = None;
                                h.marketplace.notice_banner = None;
                                match h.marketplace.wizard_modal {
                                    Some(ConnectorWizardModal::McpKeySetup {
                                        ref mut busy,
                                        ref mut error,
                                        ..
                                    })
                                    | Some(ConnectorWizardModal::McpLocalSetup {
                                        ref mut busy,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *busy = false;
                                        *error = Some(detail.clone());
                                    }
                                    Some(ConnectorWizardModal::McpOAuthSignIn {
                                        ref mut phase,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = McpOAuthPhase::Error;
                                        *error = Some(detail.clone());
                                    }
                                    _ => {
                                        h.marketplace.error_banner = Some(detail.clone());
                                    }
                                }
                                if let Some(ref mut d) = h.marketplace.setup_draft {
                                    d.error = Some(detail);
                                    d.notice = None;
                                }
                                hcx.notify();
                            });
                            cx.notify();
                        });
                    }
                }
                Ok(Err(err)) => {
                    let err_msg = err.to_string();
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace.notice_banner = None;
                            match h.marketplace.wizard_modal {
                                Some(ConnectorWizardModal::McpKeySetup {
                                    ref mut busy,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::McpLocalSetup {
                                    ref mut busy,
                                    ref mut error,
                                    ..
                                }) => {
                                    *busy = false;
                                    *error = Some(err_msg.clone());
                                }
                                Some(ConnectorWizardModal::McpOAuthSignIn {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                }) => {
                                    *phase = McpOAuthPhase::Error;
                                    *error = Some(err_msg.clone());
                                }
                                _ => {
                                    h.marketplace.error_banner = Some(err_msg.clone());
                                }
                            }
                            if let Some(ref mut d) = h.marketplace.setup_draft {
                                d.error = Some(err_msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
                Err(join_err) => {
                    let err_msg = format!("MCP probe task error: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace.error_banner = Some(err_msg);
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Connects a real server-published custom connector (`MarketplaceAppEntry::Published`) via live
    /// MCP verification on the server (for remote HTTP) or local STDIO probe, then updates state.
    pub fn handle_marketplace_connect_published(
        &mut self,
        app_id: String,
        auth_values: BTreeMap<String, String>,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let Some(fence) = self.capture_client_fence() else {
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.error_banner = Some(
                    tr_str(&lang, "请先登录后再连接已上架应用。", "Please sign in first.")
                        .to_string(),
                );
                hcx.notify();
            });
            return;
        };
        let listing = self
            .content_hub
            .read(cx)
            .marketplace
            .published_custom_apps
            .iter()
            .find(|a| a.app_id == app_id)
            .cloned();
        let Some(listing) = listing else {
            return;
        };

        let tokio_rt = Arc::clone(self.client.runtime());
        let app_id_pending = app_id.clone();
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some(app_id_pending);
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = Some(
                tr_str(
                    &lang,
                    "正在验证并连接云端已上架连接器…",
                    "Verifying & connecting published connector…",
                )
                .to_string(),
            );
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let req = ConnectMarketplaceAppRequest {
                app_id: listing.app_id.clone(),
                slug: Some(listing.slug.clone()),
                kind: Some(listing.kind.clone()),
                name: Some(listing.name.clone()),
                account_label: None,
                credential: auth_values.get("oauth_token").cloned(),
                refresh_token: None,
                auth_values,
                override_url: override_url.or_else(|| listing.url.clone()),
                transport: Some(listing.transport.clone()),
                command: listing.command.clone(),
                args: listing.args.clone(),
                headers: Vec::new(),
                metadata: BTreeMap::new(),
                verify_live: listing.transport.eq_ignore_ascii_case("http"),
                local_discovered_tools: Vec::new(),
            };
            let client = Arc::clone(&fence.client);
            let tok = fence.token.clone();
            let ep = fence.client_epoch;
            let res = tokio_rt
                .spawn(async move {
                    client
                        .connect_marketplace_app_with_token(&tok, ep, &req)
                        .await
                })
                .await;

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(Ok(resp)) => {
                        let is_connected = resp.connection.status == "connected";
                        let tool_n = resp.connection.discovered_tools.len();
                        let app_name = resp.connection.name.clone();
                        let last_err = resp.connection.last_error.clone();
                        let requires_oauth = resp.requires_oauth;
                        let msg = if is_connected {
                            if lang.starts_with("zh") {
                                format!("已验证并连接 {}（发现 {} 个实时工具）", app_name, tool_n)
                            } else {
                                format!("Verified & connected {} ({} live tools)", app_name, tool_n)
                            }
                        } else if requires_oauth {
                            if lang.starts_with("zh") {
                                format!(
                                    "{app_name} 需要有效的访问令牌或 OAuth 授权（HTTP 401）。请填入访问令牌后重试。"
                                )
                            } else {
                                format!(
                                    "{app_name} requires a valid Bearer token or OAuth sign-in (HTTP 401)."
                                )
                            }
                        } else {
                            last_err.unwrap_or_else(|| {
                                format!("Connection verification status: {}", resp.connection.status)
                            })
                        };
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace
                                .live_app_install_counts
                                .insert(resp.connection.app_id.clone(), resp.install_count);
                            h.marketplace
                                .server_connections
                                .insert(resp.connection.app_id.clone(), resp.connection);
                            if is_connected {
                                h.marketplace.error_banner = None;
                                h.marketplace.notice_banner = Some(msg.clone());
                                if let Some(ref mut d) = h.marketplace.setup_draft {
                                    d.error = None;
                                    d.notice = Some(msg.clone());
                                }
                            } else {
                                h.marketplace.notice_banner = None;
                                h.marketplace.error_banner = Some(msg.clone());
                                if let Some(ref mut d) = h.marketplace.setup_draft {
                                    d.error = Some(msg.clone());
                                    d.notice = None;
                                }
                            }
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(cx);
                        if is_connected {
                            shell.show_non_chat_toast(msg, 3000, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        let msg = err.to_string();
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace.notice_banner = None;
                            h.marketplace.error_banner = Some(msg.clone());
                            if let Some(ref mut d) = h.marketplace.setup_draft {
                                d.error = Some(msg);
                            }
                            hcx.notify();
                        });
                    }
                    Err(join_err) => {
                        let msg = format!("Connect task failed: {join_err}");
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace.error_banner = Some(msg);
                            hcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs the 1:1 OpenBot OAuth 2.1 RFC 9728 + RFC 8414 §3 + RFC 7591 DCR / CIMD + PKCE S256
    /// loopback callback flow (`127.0.0.1:28417/mcp-auth` with ephemeral fallback), opens the
    /// centered `McpOAuthSignIn` wizard modal, launches the real vendor sign-in page in the browser,
    /// exchanges the code, probes `tools/list`, and syncs the verified token & tools to the server.
    pub fn handle_marketplace_start_oauth(
        &mut self,
        slug: String,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        let plugin = openbot_marketplace_catalog()
            .plugins
            .iter()
            .find(|p| p.slug == slug);
        let Some(plugin) = plugin else {
            return;
        };
        let Some(mcp_url) = override_url
            .filter(|s| !s.trim().is_empty())
            .or_else(|| plugin.url.clone())
        else {
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.error_banner = Some(
                    tr_str(
                        &lang,
                        "该插件未配置远程 OAuth MCP 端点。",
                        "This plugin does not expose a remote HTTP OAuth MCP endpoint.",
                    )
                    .to_string(),
                );
                hcx.notify();
            });
            return;
        };

        // Cancel any prior OAuth/Device flow before starting this one.
        self.content_hub_state.cancel_active_marketplace_oauth();

        let server_id = match rt
            .marketplace()
            .connect_plugin_via_mcp(rt.mcp(), &slug, &BTreeMap::new(), Some(&mcp_url))
        {
            Ok((rec, srv)) => {
                let _ = rt.marketplace().update_connection_probe_state(
                    &rec.app_id,
                    "needs_sign_in",
                    Vec::new(),
                    Some("Waiting for browser OAuth authorization".to_string()),
                );
                srv.id
            }
            Err(err) => {
                self.content_hub.update(cx, |h, hcx| {
                    h.marketplace.error_banner = Some(err.to_string());
                    hcx.notify();
                });
                return;
            }
        };

        let app_id = plugin.id.clone();
        let app_name = plugin.name.clone();
        let brand_hex = plugin.brand_hex.clone();
        let cimd_url = self
            .content_hub
            .read(cx)
            .marketplace
            .oauth_config
            .as_ref()
            .and_then(|c| c.mcp_client_metadata_url.clone())
            .or_else(|| Some("https://connect.ombhrum.com/oauth/mcp-client.json".to_string()));
        let tokio_rt = Arc::clone(self.client.runtime());
        let fence = self.capture_client_fence();

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some(app_id.clone());
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = None;
            h.marketplace.wizard_primary.clear();
            h.marketplace.wizard_callback.clear();
            h.marketplace.wizard_modal = Some(ConnectorWizardModal::McpOAuthSignIn {
                app_id: app_id.clone(),
                slug: slug.clone(),
                name: app_name.clone(),
                brand_hex: brand_hex.clone(),
                phase: McpOAuthPhase::Discovering,
                authorize_url: None,
                copied_link: false,
                show_paste_callback: false,
                show_token_fallback: false,
                tool_count: 0,
                error: None,
            });
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mcp_arc = Arc::clone(rt.mcp());
            let sid = server_id.clone();
            let url_for_oauth = mcp_url.clone();
            let cimd_for_oauth = cimd_url.clone();
            let started = tokio_rt
                .spawn(async move {
                    mcp_arc
                        .start_loopback_oauth_session(
                            &sid,
                            &url_for_oauth,
                            None,
                            cimd_for_oauth.as_deref(),
                        )
                        .await
                })
                .await;

            let session = match started {
                Ok(Ok(sess)) => sess,
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                ref mut phase,
                                ref mut error,
                                ref mut show_token_fallback,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = McpOAuthPhase::Error;
                                *error = Some(msg.clone());
                                *show_token_fallback = true;
                            } else {
                                h.marketplace.error_banner = Some(msg.clone());
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
                Err(join_err) => {
                    let msg = format!("OAuth setup task failed: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = McpOAuthPhase::Error;
                                *error = Some(msg);
                            } else {
                                h.marketplace.error_banner = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
            };

            let auth_url_open = session.authorize_url.clone();
            let cancel_tx = session.cancel_tx;
            let manual_cb_tx = session.manual_callback_tx;
            let result_handle = session.result_handle;

            let _ = weak.update(app, |shell, cx| {
                shell.content_hub_state.set_marketplace_oauth_cancel(cancel_tx);
                shell.content_hub_state.set_marketplace_oauth_manual_cb(manual_cb_tx);
                shell.open_external_url_with_toast(&auth_url_open, cx);
                shell.content_hub.update(cx, |h, hcx| {
                    if let Some(ConnectorWizardModal::McpOAuthSignIn {
                        ref mut phase,
                        ref mut authorize_url,
                        ref mut error,
                        ..
                    }) = h.marketplace.wizard_modal
                    {
                        *phase = McpOAuthPhase::WaitingBrowser;
                        *authorize_url = Some(auth_url_open.clone());
                        *error = None;
                    }
                    hcx.notify();
                });
                cx.notify();
            });

            // Await the real OAuth loopback callback + PKCE S256 token exchange.
            let token_res = result_handle.await;
            match token_res {
                Ok(Ok(tok_resp)) => {
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                ref mut phase,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = McpOAuthPhase::VerifyingTools;
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });

                    let rt_probe = Arc::clone(&rt);
                    let sid_probe = server_id.clone();
                    let probe_res = tokio_rt
                        .spawn(async move { rt_probe.mcp().probe_server(&sid_probe).await })
                        .await;

                    if let Ok(Ok(probe)) = probe_res {
                        if probe.status == "ready" {
                            let _ = rt.marketplace().update_connection_probe_state(
                                &app_id,
                                "connected",
                                probe.tool_defs.clone(),
                                None,
                            );
                            let mut server_conn_opt = None;
                            let mut server_installs = None;
                            if let Some(ref f) = fence {
                                let mut auth_map = BTreeMap::new();
                                auth_map.insert(
                                    "oauth_token".to_string(),
                                    tok_resp.access_token.clone(),
                                );
                                let req = ConnectMarketplaceAppRequest {
                                    app_id: app_id.clone(),
                                    slug: Some(slug.clone()),
                                    kind: Some("plugin".to_string()),
                                    name: Some(app_name.clone()),
                                    account_label: Some(mcp_url.clone()),
                                    credential: Some(tok_resp.access_token.clone()),
                                    refresh_token: tok_resp.refresh_token.clone(),
                                    auth_values: auth_map,
                                    override_url: Some(mcp_url.clone()),
                                    transport: Some("http".to_string()),
                                    command: None,
                                    args: Vec::new(),
                                    headers: Vec::new(),
                                    metadata: BTreeMap::new(),
                                    verify_live: false,
                                    local_discovered_tools: to_proto_tools(&probe.tool_defs),
                                };
                                let client = Arc::clone(&f.client);
                                let tok = f.token.clone();
                                let ep = f.client_epoch;
                                if let Ok(Ok(resp)) = tokio_rt
                                    .spawn(async move {
                                        client
                                            .connect_marketplace_app_with_token(&tok, ep, &req)
                                            .await
                                    })
                                    .await
                                {
                                    server_conn_opt = Some(resp.connection);
                                    server_installs = Some(resp.install_count);
                                }
                            }
                            let msg = if lang.starts_with("zh") {
                                format!(
                                    "OAuth 授权并验证成功：{}（发现 {} 个实时工具）",
                                    app_name, probe.tool_count
                                )
                            } else {
                                format!(
                                    "OAuth connected {}: {} live tools discovered",
                                    app_name, probe.tool_count
                                )
                            };
                            let _ = weak.update(app, |shell, cx| {
                                shell.sync_marketplace_runtime_state(cx);
                                shell.refresh_active_bot_fusion_snapshot(cx);
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.marketplace.connecting_app_id = None;
                                    if let Some(sc) = server_conn_opt {
                                        h.marketplace
                                            .server_connections
                                            .insert(sc.app_id.clone(), sc);
                                    }
                                    if let Some(cnt) = server_installs {
                                        h.marketplace
                                            .live_app_install_counts
                                            .insert(app_id.clone(), cnt);
                                    }
                                    h.marketplace.error_banner = None;
                                    h.marketplace.notice_banner = Some(msg.clone());
                                    if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                        ref mut phase,
                                        ref mut tool_count,
                                        ref mut error,
                                        ..
                                    }) = h.marketplace.wizard_modal
                                    {
                                        *phase = McpOAuthPhase::Connected;
                                        *tool_count = probe.tool_count;
                                        *error = None;
                                    }
                                    hcx.notify();
                                });
                                shell.sync_marketplace_connections_to_local_fabushi(cx);
                                shell.mark_connector_cards_resolved(&app_id, Some(msg.clone()), cx);
                                shell.show_non_chat_toast(msg, 3200, cx);
                                cx.notify();
                            });
                            return;
                        }
                        let err_msg = probe.error.unwrap_or_else(|| {
                            "OAuth succeeded but MCP tools/list verification failed.".to_string()
                        });
                        let _ = rt.marketplace().update_connection_probe_state(
                            &app_id,
                            &probe.status,
                            Vec::new(),
                            Some(err_msg.clone()),
                        );
                        let _ = weak.update(app, |shell, cx| {
                            shell.sync_marketplace_runtime_state(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.connecting_app_id = None;
                                if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                }) = h.marketplace.wizard_modal
                                {
                                    *phase = McpOAuthPhase::Error;
                                    *error = Some(err_msg);
                                } else {
                                    h.marketplace.error_banner = Some(err_msg);
                                }
                                hcx.notify();
                            });
                            cx.notify();
                        });
                    }
                }
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let was_cancelled = msg.to_ascii_lowercase().contains("cancel");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if was_cancelled {
                                return;
                            }
                            if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = McpOAuthPhase::Error;
                                *error = Some(msg);
                            } else {
                                h.marketplace.error_banner = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
                Err(join_err) => {
                    let msg = format!("OAuth callback wait failed: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::McpOAuthSignIn {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = McpOAuthPhase::Error;
                                *error = Some(msg);
                            } else {
                                h.marketplace.error_banner = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Real live verification for native connectors (`Slack`, `Discord`, `Telegram`, `WhatsApp`,
    /// `GitHub`, `X`, `1Password`, `Bitwarden`, `Proton Pass`). Never marks connected unless the
    /// live upstream API or local vault CLI verifies the supplied credentials.
    pub fn handle_marketplace_connect_native(
        &mut self,
        connector_id: String,
        account_label: Option<String>,
        credential: Option<String>,
        metadata: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        let app_id = format!("connector:{connector_id}");
        let tokio_rt = Arc::clone(self.client.runtime());
        let fence = self.capture_client_fence();
        let is_vault_cli = matches!(
            connector_id.as_str(),
            "onepassword" | "bitwarden" | "protonpass"
        );

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some(app_id.clone());
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = Some(
                tr_str(
                    &lang,
                    "正在向官方上游 API/CLI 实时验证凭据…",
                    "Verifying credentials live against upstream API/CLI…",
                )
                .to_string(),
            );
            if let Some(ref mut d) = h.marketplace.setup_draft {
                d.error = None;
                d.notice = None;
            }
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let rt_bg = Arc::clone(&rt);
            let cid = connector_id.clone();
            let acct = account_label.clone().unwrap_or_default();
            let cred = credential.clone();
            let meta = metadata.clone();

            let verify_res = tokio_rt
                .spawn(async move {
                    let http = build_probe_http_client();
                    rt_bg
                        .marketplace()
                        .connect_native_connector_verified(
                            rt_bg.mcp(),
                            &http,
                            &cid,
                            &acct,
                            cred.as_deref(),
                            meta,
                        )
                        .await
                })
                .await;

            match verify_res {
                Ok(Ok(rec)) => {
                    // Sync verified native connector to cloud backend so Fabushi Bots immediately
                    // gain real live tools (slack_*, discord_*, telegram_*, github_*, x_*, whatsapp_*).
                    let mut server_conn_opt = None;
                    let mut server_installs = None;
                    if let Some(ref f) = fence {
                        let req = ConnectMarketplaceAppRequest {
                            app_id: rec.app_id.clone(),
                            slug: Some(connector_id.clone()),
                            kind: Some("connector".to_string()),
                            name: Some(rec.name.clone()),
                            account_label: rec.account_label.clone(),
                            credential: credential.clone(),
                            refresh_token: None,
                            auth_values: BTreeMap::new(),
                            override_url: rec.endpoint.clone(),
                            transport: None,
                            command: None,
                            args: Vec::new(),
                            headers: Vec::new(),
                            metadata: rec.metadata.clone(),
                            // Local CLI vaults (op/bw/pass-cli) live on the user's machine;
                            // remote HTTPS connectors are also live-verified on the server.
                            verify_live: !is_vault_cli,
                            local_discovered_tools: to_proto_tools(&rec.discovered_tools),
                        };
                        let client = Arc::clone(&f.client);
                        let tok = f.token.clone();
                        let ep = f.client_epoch;
                        if let Ok(Ok(resp)) = tokio_rt
                            .spawn(async move {
                                client
                                    .connect_marketplace_app_with_token(&tok, ep, &req)
                                    .await
                            })
                            .await
                        {
                            server_conn_opt = Some(resp.connection);
                            server_installs = Some(resp.install_count);
                        }
                    }

                    let tool_n = rec.discovered_tools.len();
                    let label_suffix = rec
                        .account_label
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    let msg = if lang.starts_with("zh") {
                        format!(
                            "已实时验证并连接 {}{} · {} 个可执行工具",
                            rec.name, label_suffix, tool_n
                        )
                    } else {
                        format!(
                            "Verified & connected {}{} · {} live tools",
                            rec.name, label_suffix, tool_n
                        )
                    };
                    let _ = weak.update(app, |shell, cx| {
                        shell.sync_marketplace_runtime_state(cx);
                        shell.refresh_active_bot_fusion_snapshot(cx);
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(sc) = server_conn_opt {
                                h.marketplace
                                    .server_connections
                                    .insert(sc.app_id.clone(), sc);
                            }
                            if let Some(cnt) = server_installs {
                                h.marketplace
                                    .live_app_install_counts
                                    .insert(rec.app_id.clone(), cnt);
                            }
                            h.marketplace.error_banner = None;
                            h.marketplace.notice_banner = Some(msg.clone());
                            if let Some(ref mut d) = h.marketplace.setup_draft {
                                d.error = None;
                                d.notice = Some(msg.clone());
                            }
                            h.marketplace.close_wizard_modal();
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(cx);
                        shell.mark_connector_cards_resolved(&rec.app_id, Some(msg.clone()), cx);
                        shell.show_non_chat_toast(msg, 3000, cx);
                        cx.notify();
                    });
                }
                Ok(Err(err)) => {
                    let err_msg = err.to_string();
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace.notice_banner = None;
                            match h.marketplace.wizard_modal {
                                Some(ConnectorWizardModal::GitHubOAuth {
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::GitHubDevice {
                                    ref mut error,
                                    ..
                                }) => {
                                    *error = Some(err_msg.clone());
                                }
                                Some(ConnectorWizardModal::SlackOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::DiscordOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::TelegramLink {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                }) => {
                                    *phase = ConnectorOAuthPhase::Error;
                                    *error = Some(err_msg.clone());
                                }
                                Some(ConnectorWizardModal::WhatsAppLink {
                                    ref mut busy,
                                    ref mut error,
                                })
                                | Some(ConnectorWizardModal::VaultCli {
                                    ref mut busy,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::XSetup {
                                    ref mut busy,
                                    ref mut error,
                                    ..
                                }) => {
                                    *busy = false;
                                    *error = Some(err_msg.clone());
                                }
                                _ => {
                                    h.marketplace.error_banner = Some(err_msg.clone());
                                }
                            }
                            if let Some(ref mut d) = h.marketplace.setup_draft {
                                d.error = Some(err_msg);
                                d.notice = None;
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
                Err(join_err) => {
                    let err_msg = format!("Native verification task failed: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            h.marketplace.error_banner = Some(err_msg);
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Re-probes an existing connected app live (via local MCP `tools/list` and/or server
    /// `/api/v1/marketplace/connections/{app_id}/probe`) to refresh discovered tools & health.
    pub fn handle_marketplace_probe_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let rt_opt = self.ensure_native_openbot_runtime();
        let fence = self.capture_client_fence();
        let tokio_rt = Arc::clone(self.client.runtime());
        let linked_server_id = self
            .content_hub
            .read(cx)
            .marketplace
            .linked_mcp_server_id(&app_id);

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.probing_app_id = Some(app_id.clone());
            h.marketplace.error_banner = None;
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            // Try server live probe first when connected to cloud backend (handles native connectors
            // & remote HTTP plugins with encrypted server secrets).
            if let Some(ref f) = fence {
                let client = Arc::clone(&f.client);
                let tok = f.token.clone();
                let ep = f.client_epoch;
                let aid = app_id.clone();
                if let Ok(Ok(resp)) = tokio_rt
                    .spawn(async move {
                        client
                            .probe_marketplace_connection_with_token(&tok, ep, &aid)
                            .await
                    })
                    .await
                {
                    let n = resp.connection.discovered_tools.len();
                    let status = resp.connection.status.clone();
                    let err_opt = resp.connection.last_error.clone();
                    let synced_local_token = resp.local_access_token.clone();
                    if let Some(ref rt) = rt_opt {
                        if app_id == "connector:github" {
                            if let Some(ref gh_tok) = synced_local_token.as_deref().filter(|s| !s.trim().is_empty()) {
                                let acct_label = resp
                                    .connection
                                    .account_label
                                    .as_deref()
                                    .unwrap_or("github");
                                save_local_github_token_preserving_refresh(
                                    rt,
                                    acct_label,
                                    gh_tok,
                                    None,
                                    resp.connection.metadata.clone(),
                                );
                            }
                        }
                        let local_tools: Vec<McpDiscoveredTool> = resp
                            .connection
                            .discovered_tools
                            .iter()
                            .map(|t| McpDiscoveredTool {
                                name: t.name.clone(),
                                description: t.description.clone(),
                                input_schema: t.input_schema.clone(),
                            })
                            .collect();
                        let _ = rt.marketplace().sync_connection_state_from_server(
                            &app_id,
                            &status,
                            resp.connection.account_label.as_deref(),
                            Some(&resp.connection.metadata),
                            local_tools,
                            err_opt.clone(),
                        );
                    }
                    let msg = if status == "connected" {
                        if app_id == "connector:github" {
                            let repo_count: usize = resp
                                .connection
                                .metadata
                                .get("github_repo_count")
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(0);
                            if lang.starts_with("zh") {
                                format!("已刷新 GitHub 授权状态（可访问 {repo_count} 个仓库）")
                            } else {
                                format!("Refreshed GitHub access ({repo_count} repositories)")
                            }
                        } else if lang.starts_with("zh") {
                            format!("实时探测正常：发现 {n} 个可执行工具")
                        } else {
                            format!("Live probe healthy: {n} executable tools")
                        }
                    } else {
                        err_opt.unwrap_or_else(|| format!("Probe status: {status}"))
                    };
                    let ok = status == "connected";
                    let _ = weak.update(app, |shell, cx| {
                        shell.sync_marketplace_runtime_state(cx);
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.probing_app_id = None;
                            h.marketplace
                                .server_connections
                                .insert(resp.connection.app_id.clone(), resp.connection);
                            if ok {
                                h.marketplace.error_banner = None;
                                h.marketplace.notice_banner = Some(msg.clone());
                            } else {
                                h.marketplace.notice_banner = None;
                                h.marketplace.error_banner = Some(msg.clone());
                            }
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(cx);
                        if ok {
                            shell.mark_connector_cards_resolved(&app_id, Some(msg.clone()), cx);
                        }
                        cx.notify();
                    });
                    return;
                }
            }

            // Fallback to local verification / MCP probe (for native connectors, local STDIO, or offline sessions).
            if let (Some(rt), Some(sid)) = (rt_opt, linked_server_id) {
                if app_id == "connector:github" {
                    let rt_bg = Arc::clone(&rt);
                    let sid_bg = sid.clone();
                    let gh_res = tokio_rt
                        .spawn(async move {
                            let existing_rec = rt_bg.marketplace().get_connected_app("connector:github");
                            let saved_meta = existing_rec
                                .as_ref()
                                .map(|r| r.metadata.clone())
                                .unwrap_or_default();
                            let prev_refresh = extract_local_github_refresh_token(&rt_bg);
                            let token = rt_bg
                                .mcp()
                                .get_server(&sid_bg)
                                .ok()
                                .flatten()
                                .and_then(|srv| {
                                    srv.headers
                                        .into_iter()
                                        .find(|h| h.key.eq_ignore_ascii_case("Authorization"))
                                        .map(|h| {
                                            h.value
                                                .strip_prefix("Bearer ")
                                                .or_else(|| h.value.strip_prefix("bearer "))
                                                .unwrap_or(&h.value)
                                                .trim()
                                                .to_string()
                                        })
                                })
                                .filter(|t| !t.is_empty());
                            let Some(tok) = token else {
                                return Err(openbot_runtime::OpenBotRuntimeError::Unauthorized(
                                    "GitHub 访问令牌缺失，请点击「切换账号」重新授权。".to_string(),
                                ));
                            };
                            let http = build_probe_http_client();
                            let verified = rt_bg
                                .marketplace()
                                .connect_native_connector_verified(
                                    rt_bg.mcp(),
                                    &http,
                                    "github",
                                    "",
                                    Some(&tok),
                                    saved_meta,
                                )
                                .await;
                            if verified.is_ok() {
                                persist_local_github_refresh_token(&rt_bg, prev_refresh.as_deref());
                            }
                            verified
                        })
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        match gh_res {
                            Ok(Ok(rec)) => {
                                let repo_count: usize = rec
                                    .metadata
                                    .get("github_repo_count")
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .unwrap_or(0);
                                let msg = if lang.starts_with("zh") {
                                    format!("已刷新 GitHub 授权状态（可访问 {repo_count} 个仓库）")
                                } else {
                                    format!("Refreshed GitHub access ({repo_count} repositories)")
                                };
                                shell.sync_marketplace_runtime_state(cx);
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.marketplace.probing_app_id = None;
                                    h.marketplace.error_banner = None;
                                    h.marketplace.notice_banner = Some(msg.clone());
                                    hcx.notify();
                                });
                                shell.sync_marketplace_connections_to_local_fabushi(cx);
                                shell.mark_connector_cards_resolved("connector:github", Some(msg), cx);
                            }
                            Ok(Err(e)) => {
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.marketplace.probing_app_id = None;
                                    h.marketplace.error_banner = Some(e.to_string());
                                    hcx.notify();
                                });
                            }
                            Err(e) => {
                                shell.content_hub.update(cx, |h, hcx| {
                                    h.marketplace.probing_app_id = None;
                                    h.marketplace.error_banner = Some(e.to_string());
                                    hcx.notify();
                                });
                            }
                        }
                        cx.notify();
                    });
                    return;
                }

                let rt_bg = Arc::clone(&rt);
                let probe_res = tokio_rt
                    .spawn(async move { rt_bg.mcp().probe_server(&sid).await })
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    match probe_res {
                        Ok(Ok(outcome)) => {
                            let ok = outcome.status == "ready";
                            let _ = rt.marketplace().update_connection_probe_state(
                                &app_id,
                                if ok { "connected" } else { &outcome.status },
                                outcome.tool_defs.clone(),
                                outcome.error.clone(),
                            );
                            let msg = if ok {
                                if lang.starts_with("zh") {
                                    format!("本地 MCP 探测正常：发现 {} 个实时工具", outcome.tool_count)
                                } else {
                                    format!(
                                        "Local MCP probe healthy: {} live tools",
                                        outcome.tool_count
                                    )
                                }
                            } else {
                                outcome
                                    .error
                                    .unwrap_or_else(|| format!("Probe status: {}", outcome.status))
                            };
                            shell.sync_marketplace_runtime_state(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.probing_app_id = None;
                                if ok {
                                    h.marketplace.error_banner = None;
                                    h.marketplace.notice_banner = Some(msg);
                                } else {
                                    h.marketplace.notice_banner = None;
                                    h.marketplace.error_banner = Some(msg);
                                }
                                hcx.notify();
                            });
                        }
                        Ok(Err(e)) => {
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.probing_app_id = None;
                                h.marketplace.error_banner = Some(e.to_string());
                                hcx.notify();
                            });
                        }
                        Err(e) => {
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.probing_app_id = None;
                                h.marketplace.error_banner = Some(e.to_string());
                                hcx.notify();
                            });
                        }
                    }
                    cx.notify();
                });
            } else {
                let _ = weak.update(app, |shell, cx| {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.marketplace.probing_app_id = None;
                        hcx.notify();
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn handle_marketplace_disconnect_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let label = self
            .content_hub
            .read(cx)
            .marketplace
            .find_app(&app_id)
            .map(|a| a.name().to_string())
            .unwrap_or_else(|| app_id.clone());

        if let Some(rt) = self.ensure_native_openbot_runtime() {
            let _ = rt.marketplace().disconnect_app_via_mcp(rt.mcp(), &app_id);
        }

        // Also disconnect on cloud backend & remove its live handlers from AppState::mcp_registry.
        if let Some(fence) = self.capture_client_fence() {
            let tokio_rt = Arc::clone(self.client.runtime());
            let aid = app_id.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let client = Arc::clone(&fence.client);
                let tok = fence.token.clone();
                let ep = fence.client_epoch;
                let _ = tokio_rt
                    .spawn(async move {
                        client
                            .disconnect_marketplace_app_with_token(&tok, ep, &aid)
                            .await
                    })
                    .await;
            })
            .detach();
        }

        let msg = format!("{} {}", tr_str(&lang, "已断开连接：", "Disconnected "), label);
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.server_connections.remove(&app_id);
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = Some(msg.clone());
            hcx.notify();
        });
        self.sync_marketplace_runtime_state(cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        self.show_non_chat_toast(msg, 2400, cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_marketplace_save_custom_mcp(
        &mut self,
        edit_server_id: Option<String>,
        name: String,
        transport: McpTransport,
        command: String,
        args: Vec<String>,
        env: Vec<McpKeyValue>,
        working_dir: String,
        url: String,
        headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let candidate = McpServerConfig {
            id: edit_server_id.clone().unwrap_or_default(),
            name: name.trim().to_string(),
            transport,
            enabled: true,
            command: command.trim().to_string(),
            args: args.clone(),
            env: env.clone(),
            env_passthrough: Vec::new(),
            working_directory: working_dir.trim().to_string(),
            url: url.trim().to_string(),
            headers: headers.clone(),
        };
        let errs = mcp_config_errors(&candidate);
        if let Some(first) = errs.first_error() {
            let msg = first.to_string();
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.custom_form.error = Some(msg.clone());
                h.marketplace.error_banner = Some(msg);
                hcx.notify();
            });
            cx.notify();
            return;
        }
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        match rt.mcp().register_server(RegisterMcpServerInput {
            id: edit_server_id,
            name: candidate.name.clone(),
            transport,
            enabled: Some(true),
            command: (!candidate.command.is_empty()).then_some(candidate.command),
            args,
            env,
            env_passthrough: Vec::new(),
            working_directory: (!candidate.working_directory.is_empty())
                .then_some(candidate.working_directory),
            url: (!candidate.url.is_empty()).then_some(candidate.url),
            headers,
        }) {
            Ok(saved) => {
                let msg = format!(
                    "{} {}",
                    tr_str(&lang, "已保存自定义 MCP 服务器：", "Saved custom MCP server: "),
                    saved.name
                );
                self.sync_marketplace_runtime_state(cx);
                self.refresh_active_bot_fusion_snapshot(cx);
                self.content_hub.update(cx, |h, hcx| {
                    h.marketplace.custom_form.error = None;
                    h.marketplace.error_banner = None;
                    h.marketplace.notice_banner = Some(msg.clone());
                    h.marketplace.stack = vec![
                        MarketplaceRoute::Browse,
                        MarketplaceRoute::AppDetail {
                            app_id: format!("custom:{}", saved.id),
                        },
                    ];
                    hcx.notify();
                });
                self.show_non_chat_toast(msg, 2600, cx);
                // Automatically run a live MCP probe on the newly saved custom server!
                self.handle_marketplace_probe_app(format!("custom:{}", saved.id), cx);
            }
            Err(err) => {
                let err_msg = err.to_string();
                self.content_hub.update(cx, |h, hcx| {
                    h.marketplace.custom_form.error = Some(err_msg.clone());
                    h.marketplace.error_banner = Some(err_msg);
                    hcx.notify();
                });
            }
        }
        cx.notify();
    }

    /// Publishes a real custom STDIO or Streamable HTTP connector directly to `gpui_telegram_server`
    /// (`POST /api/v1/marketplace/apps`) so it is stored in SQLite and immediately visible in the
    /// Marketplace catalog for all users/clients.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_marketplace_publish_custom_app(
        &mut self,
        name: String,
        tagline: String,
        category: String,
        transport: McpTransport,
        command: String,
        args: Vec<String>,
        env: Vec<McpKeyValue>,
        url: String,
        headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let candidate = McpServerConfig {
            id: String::new(),
            name: name.trim().to_string(),
            transport,
            enabled: true,
            command: command.trim().to_string(),
            args: args.clone(),
            env: env.clone(),
            env_passthrough: Vec::new(),
            working_directory: String::new(),
            url: url.trim().to_string(),
            headers: headers.clone(),
        };
        let errs = mcp_config_errors(&candidate);
        if let Some(first) = errs.first_error() {
            let msg = first.to_string();
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.custom_form.error = Some(msg.clone());
                h.marketplace.error_banner = Some(msg);
                hcx.notify();
            });
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            let msg = tr_str(
                &lang,
                "需要登录云端账号才能将连接器上架到市场。",
                "Sign in to publish connectors to the live Marketplace.",
            )
            .to_string();
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.custom_form.error = Some(msg.clone());
                h.marketplace.error_banner = Some(msg);
                hcx.notify();
            });
            return;
        };

        let tokio_rt = Arc::clone(self.client.runtime());
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.custom_form.error = None;
            h.marketplace.custom_form.test_result = Some((
                true,
                tr_str(
                    &lang,
                    "正在实时校验并上架连接器到市场数据库…",
                    "Verifying & publishing connector to live Marketplace…",
                )
                .to_string(),
            ));
            hcx.notify();
        });

        let is_remote_http =
            transport == McpTransport::Http && !is_local_loopback_url(&candidate.url);
        let req = PublishMarketplaceAppRequest {
            name: candidate.name.clone(),
            slug: None,
            tagline: if tagline.trim().is_empty() {
                format!("{} MCP Connector", candidate.name)
            } else {
                tagline.trim().to_string()
            },
            zh_tagline: (!tagline.trim().is_empty()).then(|| tagline.trim().to_string()),
            description: Some(if tagline.trim().is_empty() {
                format!("Live MCP connector for {}.", candidate.name)
            } else {
                tagline.trim().to_string()
            }),
            zh_description: (!tagline.trim().is_empty()).then(|| tagline.trim().to_string()),
            category: Some(if category.trim().is_empty() {
                "other".to_string()
            } else {
                category
            }),
            brand_hex: Some("#0A84FF".to_string()),
            website_url: None,
            transport: match transport {
                McpTransport::Http => "http".to_string(),
                McpTransport::Stdio => "stdio".to_string(),
            },
            url: (transport == McpTransport::Http).then_some(candidate.url.clone()),
            command: (transport == McpTransport::Stdio).then_some(candidate.command.clone()),
            args,
            env: env
                .into_iter()
                .map(|kv| MarketplaceEnvPairDto {
                    key: kv.key,
                    value: kv.value,
                })
                .collect(),
            auth_kind: Some(if transport == McpTransport::Http && !headers.is_empty() {
                "key".to_string()
            } else if is_local_loopback_url(&candidate.url) {
                "local".to_string()
            } else {
                "open".to_string()
            }),
            auth_fields: Vec::new(),
            verify_before_publish: is_remote_http,
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let client = Arc::clone(&fence.client);
            let tok = fence.token.clone();
            let ep = fence.client_epoch;
            let res = tokio_rt
                .spawn(async move { client.publish_marketplace_app_with_token(&tok, ep, &req).await })
                .await;

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(Ok(published)) => {
                        let app_id = published.app_id.clone();
                        let msg = if lang.starts_with("zh") {
                            format!("已真实上架连接器「{}」到市场！", published.name)
                        } else {
                            format!("Published connector \"{}\" to live Marketplace!", published.name)
                        };
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace
                                .published_custom_apps
                                .retain(|a| a.app_id != published.app_id);
                            h.marketplace.published_custom_apps.push(published);
                            h.marketplace.custom_form.error = None;
                            h.marketplace.custom_form.test_result = None;
                            h.marketplace.error_banner = None;
                            h.marketplace.notice_banner = Some(msg.clone());
                            h.marketplace.stack = vec![
                                MarketplaceRoute::Browse,
                                MarketplaceRoute::AppDetail { app_id },
                            ];
                            hcx.notify();
                        });
                        shell.show_non_chat_toast(msg, 3000, cx);
                        shell.refresh_marketplace_from_server(cx);
                    }
                    Ok(Err(err)) => {
                        let err_msg = err.to_string();
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.custom_form.error = Some(err_msg.clone());
                            h.marketplace.custom_form.test_result = Some((false, err_msg.clone()));
                            h.marketplace.error_banner = Some(err_msg);
                            hcx.notify();
                        });
                    }
                    Err(join_err) => {
                        let err_msg = format!("Publish task failed: {join_err}");
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.custom_form.error = Some(err_msg.clone());
                            h.marketplace.error_banner = Some(err_msg);
                            hcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs a real live Streamable HTTP or STDIO MCP handshake (`initialize` + `tools/list`) to test
    /// a custom server before saving or publishing, displaying exact discovered tool counts & names.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_marketplace_test_custom_mcp(
        &mut self,
        name: String,
        transport: McpTransport,
        command: String,
        args: Vec<String>,
        env: Vec<McpKeyValue>,
        working_dir: String,
        url: String,
        headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let candidate = McpServerConfig {
            id: "probe-temp".to_string(),
            name: if name.trim().is_empty() {
                "Custom MCP".to_string()
            } else {
                name.trim().to_string()
            },
            transport,
            enabled: true,
            command: command.trim().to_string(),
            args,
            env,
            env_passthrough: Vec::new(),
            working_directory: working_dir.trim().to_string(),
            url: url.trim().to_string(),
            headers: headers.clone(),
        };
        let errs = mcp_config_errors(&candidate);
        if let Some(first) = errs.first_error() {
            let msg = first.to_string();
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.custom_form.test_result = Some((false, msg));
                hcx.notify();
            });
            cx.notify();
            return;
        }

        let tokio_rt = Arc::clone(self.client.runtime());
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.custom_form.test_result = Some((
                true,
                tr_str(
                    &lang,
                    "正在执行真实 MCP initialize + tools/list 握手测试…",
                    "Running live MCP initialize + tools/list handshake…",
                )
                .to_string(),
            ));
            hcx.notify();
        });

        match transport {
            McpTransport::Stdio => {
                let rt_opt = self.ensure_native_openbot_runtime();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let probe_out: Result<String, String> = if let Some(rt) = rt_opt {
                        let cand = candidate.clone();
                        let res = tokio_rt
                            .spawn(async move {
                                // Register ephemeral probe server, run real STDIO JSON-RPC initialize+tools/list, then remove!
                                let tmp_id = format!(
                                    "probe-stdio-{}",
                                    uuid::Uuid::new_v4().simple()
                                );
                                let saved = rt
                                    .mcp()
                                    .register_server(RegisterMcpServerInput {
                                        id: Some(tmp_id.clone()),
                                        name: cand.name.clone(),
                                        transport: McpTransport::Stdio,
                                        enabled: Some(true),
                                        command: Some(cand.command.clone()),
                                        args: cand.args.clone(),
                                        env: cand.env.clone(),
                                        env_passthrough: Vec::new(),
                                        working_directory: (!cand.working_directory.is_empty())
                                            .then_some(cand.working_directory.clone()),
                                        url: None,
                                        headers: Vec::new(),
                                    })
                                    .map_err(|e| e.to_string())?;
                                let outcome = rt.mcp().probe_server(&saved.id).await;
                                let _ = rt.mcp().remove_server(&saved.id);
                                outcome.map_err(|e| e.to_string())
                            })
                            .await;
                        match res {
                            Ok(Ok(outcome)) if outcome.status == "ready" => {
                                let preview = outcome
                                    .tools
                                    .iter()
                                    .take(5)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                if lang.starts_with("zh") {
                                    Ok(format!(
                                        "STDIO MCP 握手成功：发现 {} 个工具{}",
                                        outcome.tool_count,
                                        if preview.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" ({preview})")
                                        }
                                    ))
                                } else {
                                    Ok(format!(
                                        "STDIO MCP handshake OK: {} tools{}",
                                        outcome.tool_count,
                                        if preview.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" ({preview})")
                                        }
                                    ))
                                }
                            }
                            Ok(Ok(outcome)) => Err(outcome
                                .error
                                .unwrap_or_else(|| format!("STDIO probe status: {}", outcome.status))),
                            Ok(Err(e)) => Err(e),
                            Err(e) => Err(e.to_string()),
                        }
                    } else {
                        Err("Fabushi local runtime unavailable.".to_string())
                    };
                    let _ = weak.update(app, |shell, cx| {
                        let res = match probe_out {
                            Ok(msg) => (true, msg),
                            Err(err) => (false, err),
                        };
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.custom_form.test_result = Some(res);
                            hcx.notify();
                        });
                        cx.notify();
                    });
                })
                .detach();
            }
            McpTransport::Http => {
                let target_url = candidate.url.clone();
                let srv_name = candidate.name.clone();
                let probe_headers = headers;
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    let res = tokio_rt
                        .spawn(async move {
                            let http = build_probe_http_client();
                            probe_http_mcp_endpoint(
                                &http,
                                "probe-http",
                                &srv_name,
                                &target_url,
                                &probe_headers,
                            )
                            .await
                        })
                        .await;
                    let _ = weak.update(app, |shell, cx| {
                        let ui_res = match res {
                            Ok(outcome) if outcome.status == "ready" => {
                                let preview = outcome
                                    .tools
                                    .iter()
                                    .take(5)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                let msg = if lang.starts_with("zh") {
                                    format!(
                                        "Streamable HTTP MCP 握手成功：发现 {} 个工具{}",
                                        outcome.tool_count,
                                        if preview.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" ({preview})")
                                        }
                                    )
                                } else {
                                    format!(
                                        "Streamable HTTP MCP OK: {} tools{}",
                                        outcome.tool_count,
                                        if preview.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" ({preview})")
                                        }
                                    )
                                };
                                (true, msg)
                            }
                            Ok(outcome) if outcome.status == "needs_sign_in" => (
                                false,
                                tr_str(
                                    &lang,
                                    "端点返回 HTTP 401：需要配置 Authorization 请求头或 OAuth 授权。",
                                    "Endpoint returned HTTP 401: add an Authorization header or sign in via OAuth.",
                                )
                                .to_string(),
                            ),
                            Ok(outcome) => (
                                false,
                                outcome
                                    .error
                                    .unwrap_or_else(|| format!("Probe failed: {}", outcome.status)),
                            ),
                            Err(e) => (false, e.to_string()),
                        };
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.custom_form.test_result = Some(ui_res);
                            hcx.notify();
                        });
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    pub fn handle_marketplace_remove_custom_mcp(
        &mut self,
        server_id: String,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        if let Err(err) = rt.mcp().remove_server(&server_id) {
            let msg = err.to_string();
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.error_banner = Some(msg);
                hcx.notify();
            });
            return;
        }
        if let Some(fence) = self.capture_client_fence() {
            let tokio_rt = Arc::clone(self.client.runtime());
            let sid = server_id.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let client = Arc::clone(&fence.client);
                let tok = fence.token.clone();
                let ep = fence.client_epoch;
                let _ = tokio_rt
                    .spawn(async move { client.delete_mcp_server_with_token(&tok, ep, &sid).await })
                    .await;
            })
            .detach();
        }
        let msg = tr_str(&lang, "已移除自定义 MCP 服务器", "Removed custom MCP server").to_string();
        self.sync_marketplace_runtime_state(cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.notice_banner = Some(msg.clone());
            hcx.notify();
        });
        self.show_non_chat_toast(msg, 2400, cx);
        cx.notify();
    }

    pub fn handle_marketplace_toggle_server_agent_access(
        &mut self,
        server_id: String,
        agent_id: String,
        allowed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        let all_ids: Vec<String> = rt
            .agents()
            .list_agents()
            .into_iter()
            .map(|a| a.id)
            .collect();
        let current_map = rt.mcp().list_server_access();
        let next_allowed: Option<Vec<String>> = match current_map.get(&server_id).cloned().flatten()
        {
            None => {
                if allowed {
                    None
                } else {
                    Some(all_ids.into_iter().filter(|id| id != &agent_id).collect())
                }
            }
            Some(mut list) => {
                if allowed {
                    if !list.iter().any(|id| id == &agent_id) {
                        list.push(agent_id);
                    }
                } else {
                    list.retain(|id| id != &agent_id);
                }
                if !all_ids.is_empty() && all_ids.iter().all(|id| list.iter().any(|x| x == id)) {
                    None
                } else {
                    Some(list)
                }
            }
        };
        let _ = rt.mcp().set_server_access(&server_id, next_allowed);
        self.sync_marketplace_runtime_state(cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        cx.notify();
    }

    pub fn handle_marketplace_add_agent(&mut self, slug: String, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let catalog = openbot_marketplace_catalog();
        let Some(agent_tpl) = catalog.agents.iter().find(|a| a.slug == slug) else {
            return;
        };
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };

        let foreign_title = format!("marketplace:{}", agent_tpl.slug);
        let existing_id = rt
            .agents()
            .list_agents()
            .into_iter()
            .find(|a| a.title == foreign_title)
            .map(|a| a.id);

        let hue = nearest_avatar_hue(agent_tpl.avatar_hue);
        let local_agent_id = match existing_id {
            Some(id) => id,
            None => {
                let req = CreateAgentRequest {
                    name: agent_tpl.name.clone(),
                    title: foreign_title,
                    description: agent_tpl.description.clone(),
                    allow_automation: Some(true),
                    computer_use: Some(true),
                    avatar_seed: Some(agent_tpl.slug.clone()),
                    avatar_hue: Some(hue),
                    avatar_color: None,
                    ..Default::default()
                };
                match rt.agents().create_agent_full(req) {
                    Ok(created) => created.id,
                    Err(err) => {
                        let msg = err.to_string();
                        self.content_hub.update(cx, |h, hcx| {
                            h.marketplace.error_banner = Some(msg);
                            hcx.notify();
                        });
                        return;
                    }
                }
            }
        };

        for sk_slug in &agent_tpl.skills {
            let (sk_name, sk_desc, sk_md) = catalog
                .skills
                .iter()
                .find(|s| s.slug == *sk_slug)
                .map(|s| (s.name.clone(), s.description.clone(), s.skill_md.clone()))
                .unwrap_or_else(|| {
                    (
                        sk_slug.replace('-', " "),
                        format!("Bundled skill for {}", agent_tpl.name),
                        format!("# {sk_slug}\nBundled skill for {}.", agent_tpl.name),
                    )
                });
            let _ = rt.skills().save_skill(SaveSkillInput {
                agent_id: local_agent_id.clone(),
                slug: sk_slug.clone(),
                name: sk_name,
                description: sk_desc,
                instructions: sk_md,
                triggers: vec![format!("${sk_slug}")],
                tools: Vec::new(),
                origin: Some("marketplace".to_string()),
                enabled: Some(true),
            });
        }

        for routine in &agent_tpl.routines {
            let _ = rt.routines().save_routine(RoutineSaveRequest {
                owner_id: local_agent_id.clone(),
                routine_id: None,
                is_channel: false,
                name: routine.name.clone(),
                instruction: routine.instruction.clone(),
                timezone: "UTC".to_string(),
                active: routine.active,
                schedule: Some(parse_marketplace_routine_schedule(routine)),
                webhook_event_type: None,
                webhook_filters: Vec::new(),
                webhook_secret: None,
                limit_policy: RoutineLimitPolicy::Wait,
                missed_policy: RoutineMissedPolicy::Skip,
                run_in: RoutineRunPlace::Chat,
            });
        }

        let _ = rt
            .marketplace()
            .install_item(MarketplaceTab::Agents, &agent_tpl.slug);

        let agent_name = agent_tpl.name.clone();
        let agent_slug = agent_tpl.slug.clone();
        let bundled_skills = agent_tpl.skills.clone();
        let toast_msg = format!(
            "{} {}",
            tr_str(&lang, "已添加助手：", "Added agent: "),
            agent_name
        );

        self.sync_marketplace_runtime_state(cx);
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.added_agent_slugs.insert(agent_slug.clone());
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = Some(toast_msg.clone());
            hcx.notify();
        });
        self.show_non_chat_toast(toast_msg, 2600, cx);

        if let Some(fence) = self.capture_client_fence() {
            let tokio_rt = Arc::clone(self.client.runtime());
            let slug_for_count = agent_slug.clone();
            let safe_slug = sanitize_slug_id(&agent_tpl.slug);
            let already_has_bot = self
                .miniapps
                .fabushi_bots
                .iter()
                .any(|b| b.agent_id == format!("ob_{safe_slug}") || b.display_name == agent_tpl.name);
            let bot_req = (!already_has_bot).then(|| CreateFabushiBotRequest {
                display_name: agent_tpl.name.clone(),
                username: None,
                agent_id: Some(format!("ob_{safe_slug}")),
                description: agent_tpl.description.clone(),
                title: agent_tpl.title.clone(),
                avatar_shape: None,
                avatar_color: None,
                ..Default::default()
            });
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let client_cnt = Arc::clone(&fence.client);
                let tok_cnt = fence.token.clone();
                let ep_cnt = fence.client_epoch;
                let count_res = tokio_rt
                    .spawn(async move {
                        client_cnt
                            .record_marketplace_agent_install_with_token(
                                &tok_cnt,
                                ep_cnt,
                                &slug_for_count,
                            )
                            .await
                    })
                    .await;

                let created_bot = if let Some(req) = bot_req {
                    let client_b = Arc::clone(&fence.client);
                    let tok_b = fence.token.clone();
                    let ep_b = fence.client_epoch;
                    tokio_rt
                        .spawn(async move {
                            client_b
                                .create_fabushi_bot_with_token(&tok_b, ep_b, &req)
                                .await
                        })
                        .await
                        .ok()
                        .and_then(Result::ok)
                } else {
                    None
                };

                let _ = weak.update(app, |shell, cx| {
                    if !fence.is_valid(shell) {
                        return;
                    }
                    if let Ok(Ok(inst)) = count_res {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace
                                .live_agent_install_counts
                                .insert(inst.slug, inst.install_count);
                            hcx.notify();
                        });
                    }
                    if let Some(created) = created_bot {
                        if let Some(slot) = shell
                            .miniapps
                            .fabushi_bots
                            .iter_mut()
                            .find(|b| b.bot_user_id == created.bot.bot_user_id)
                        {
                            *slot = created.bot.clone();
                        } else {
                            shell.miniapps.fabushi_bots.push(created.bot.clone());
                        }
                        shell.provision_openbot_agent_for_fabushi(&created.bot, &bundled_skills);
                        shell.sync_fabushi_bots_to_views(cx);
                        shell.refresh_chats(cx);
                        shell.sync_marketplace_runtime_state(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub fn handle_marketplace_open_agent_chat(&mut self, slug: String, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let safe_slug = sanitize_slug_id(&slug);
        let catalog_name = openbot_marketplace_catalog()
            .agents
            .iter()
            .find(|a| a.slug == slug)
            .map(|a| a.name.clone());

        let matched_bot = self.miniapps.fabushi_bots.iter().find(|b| {
            b.agent_id == format!("ob_{safe_slug}")
                || b.agent_id == slug
                || catalog_name
                    .as_deref()
                    .is_some_and(|n| b.display_name.eq_ignore_ascii_case(n))
        });

        let target_chat = matched_bot.and_then(|b| {
            b.companion_chat_id
                .filter(|&id| id > 0)
                .map(|id| (id as u64, b.display_name.clone()))
        });

        self.select_apple_sidebar_section(AppleSidebarSection::Chats, cx);
        if let Some((cid, title)) = target_chat {
            self.open_or_select_chat(cid, Some(title), true, cx);
        } else {
            let name = catalog_name.unwrap_or(slug);
            self.show_non_chat_toast(
                format!(
                    "{} {}",
                    tr_str(&lang, "已切换到消息，可开始与助手对话：", "Switched to Chats for "),
                    name
                ),
                2400,
                cx,
            );
        }
    }

    pub fn handle_marketplace_toggle_skill_for_agent(
        &mut self,
        slug: String,
        agent_id: String,
        install: bool,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };
        let catalog = openbot_marketplace_catalog();
        let skill_opt = catalog.skills.iter().find(|s| s.slug == slug);

        let outcome: Result<String, String> = if install {
            let (name, desc, md) = skill_opt
                .map(|s| (s.name.clone(), s.description.clone(), s.skill_md.clone()))
                .unwrap_or_else(|| {
                    (
                        slug.replace('-', " "),
                        format!("Marketplace skill {slug}"),
                        format!("# {slug}"),
                    )
                });
            rt.skills()
                .save_skill(SaveSkillInput {
                    agent_id: agent_id.clone(),
                    slug: slug.clone(),
                    name: name.clone(),
                    description: desc,
                    instructions: md,
                    triggers: vec![format!("${slug}")],
                    tools: Vec::new(),
                    origin: Some("marketplace".to_string()),
                    enabled: Some(true),
                })
                .map(|_| {
                    let _ = rt.marketplace().install_item(MarketplaceTab::Skills, &slug);
                    format!("{} {}", tr_str(&lang, "已安装技能：", "Installed skill: "), name)
                })
                .map_err(|e| e.to_string())
        } else {
            let found_id = rt
                .skills()
                .list_skills(&agent_id)
                .unwrap_or_default()
                .into_iter()
                .find(|s| s.slug == slug)
                .map(|s| s.skill_id);
            if let Some(sid) = found_id {
                rt.skills()
                    .uninstall_skill(&agent_id, &sid)
                    .map(|_| {
                        format!(
                            "{} {}",
                            tr_str(&lang, "已移除技能：", "Removed skill: "),
                            skill_opt.map(|s| s.name.as_str()).unwrap_or(&slug)
                        )
                    })
                    .map_err(|e| e.to_string())
            } else {
                Ok(tr_str(&lang, "技能已移除", "Skill removed").to_string())
            }
        };

        match outcome {
            Ok(msg) => {
                self.sync_marketplace_runtime_state(cx);
                self.refresh_active_bot_fusion_snapshot(cx);
                self.content_hub.update(cx, |h, hcx| {
                    h.marketplace.error_banner = None;
                    h.marketplace.notice_banner = Some(msg.clone());
                    hcx.notify();
                });
                self.show_non_chat_toast(msg, 2400, cx);
                if install {
                    if let Some(fence) = self.capture_client_fence() {
                        let tokio_rt = Arc::clone(self.client.runtime());
                        let slug_c = slug.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let client = Arc::clone(&fence.client);
                            let tok = fence.token.clone();
                            let ep = fence.client_epoch;
                            if let Ok(Ok(inst)) = tokio_rt
                                .spawn(async move {
                                    client
                                        .record_marketplace_skill_install_with_token(
                                            &tok, ep, &slug_c,
                                        )
                                        .await
                                })
                                .await
                            {
                                let _ = weak.update(app, |shell, cx| {
                                    if !fence.is_valid(shell) {
                                        return;
                                    }
                                    shell.content_hub.update(cx, |h, hcx| {
                                        h.marketplace
                                            .live_skill_install_counts
                                            .insert(inst.slug, inst.install_count);
                                        hcx.notify();
                                    });
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }
                }
            }
            Err(err) => {
                self.content_hub.update(cx, |h, hcx| {
                    h.marketplace.error_banner = Some(err);
                    hcx.notify();
                });
            }
        }
        cx.notify();
    }

    pub fn handle_marketplace_run_prompt(
        &mut self,
        app_name: String,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        self.select_apple_sidebar_section(AppleSidebarSection::Chats, cx);
        let focus_composer = self.can_focus_chat_composer(cx);
        self.composer.update(cx, |c, c_cx| {
            c.set_text(prompt);
            c.sync_autocomplete();
            c.is_input_focused = focus_composer;
            c_cx.notify();
        });
        self.show_non_chat_toast(
            format!(
                "{} {}",
                app_name,
                tr_str(&lang, "示例提示词已填入输入框", "prompt loaded into composer")
            ),
            2400,
            cx,
        );
        cx.notify();
    }

    pub fn handle_marketplace_copy_link(&mut self, url: String, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        let msg = tr_str(&lang, "已复制市场链接", "Marketplace link copied").to_string();
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.notice_banner = Some(msg.clone());
            hcx.notify();
        });
        self.show_non_chat_toast(msg, 2000, cx);
    }

    pub fn handle_marketplace_copy_text(
        &mut self,
        text: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.content_hub.update(cx, |h, hcx| {
            match h.marketplace.wizard_modal {
                Some(ConnectorWizardModal::GitHubDevice { ref mut copied, .. }) => {
                    *copied = true;
                }
                Some(ConnectorWizardModal::McpOAuthSignIn {
                    ref mut copied_link,
                    ..
                }) => {
                    *copied_link = true;
                }
                _ => {}
            }
            hcx.notify();
        });
        self.show_non_chat_toast(label, 2000, cx);
        cx.notify();
    }

    pub fn handle_marketplace_cancel_connector_wizard(&mut self, cx: &mut Context<Self>) {
        self.content_hub_state.cancel_active_marketplace_oauth();
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.close_wizard_modal();
            h.marketplace.connecting_app_id = None;
            hcx.notify();
        });
        cx.notify();
    }

    pub fn handle_marketplace_submit_oauth_callback_url(
        &mut self,
        url: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = url.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let sent = self
            .content_hub_state
            .submit_marketplace_oauth_manual_cb(trimmed);
        if !sent {
            let lang = self.active_lang_id().to_string();
            let msg = tr_str(
                &lang,
                "当前没有等待回调的 OAuth 会话，请重新点击连接。",
                "No active OAuth session waiting for a callback URL.",
            )
            .to_string();
            self.content_hub.update(cx, |h, hcx| {
                if let Some(ConnectorWizardModal::McpOAuthSignIn {
                    ref mut error, ..
                }) = h.marketplace.wizard_modal
                {
                    *error = Some(msg);
                }
                hcx.notify();
            });
        }
        cx.notify();
    }

    /// Smart GitHub connection entry point:
    /// - When signed in and the server has `FABUSHI_GITHUB_CLIENT_SECRET` configured
    ///   (`github_oauth_enabled == true`), opens one-click browser OAuth 2.0 Web Application Flow
    ///   (no 8-digit verification code needed).
    /// - If `oauth_config` has not loaded yet or previously reported `github_oauth_enabled == false`,
    ///   re-probes `/api/v1/marketplace/oauth/config` live first so backend enablement takes effect
    ///   immediately without requiring a desktop restart.
    /// - Otherwise falls back seamlessly to the 8-digit GitHub OAuth 2.0 Device Flow.
    pub fn handle_marketplace_start_github_connect(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            self.handle_marketplace_start_github_device_flow(cx);
            return;
        };
        if self.content_hub.read(cx).marketplace.github_oauth_enabled() {
            self.content_hub.update(cx, |h, hcx| {
                h.marketplace.wizard_primary.clear();
                h.marketplace.wizard_secondary.clear();
                h.marketplace.wizard_modal = Some(ConnectorWizardModal::GitHubOAuth {
                    phase: ConnectorOAuthPhase::WaitingBrowser,
                    authorize_url: None,
                    login: None,
                    repo_count: 0,
                    error: None,
                    show_pat_fallback: false,
                });
                hcx.notify();
            });
            self.handle_marketplace_start_connector_oauth(
                "github".to_string(),
                None,
                None,
                None,
                cx,
            );
            return;
        }

        // `oauth_config` not loaded yet or previously false: fetch live capability before choosing Web OAuth vs Device Flow.
        let tokio_rt = Arc::clone(self.client.runtime());
        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some("connector:github".to_string());
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = None;
            h.marketplace.wizard_primary.clear();
            h.marketplace.wizard_secondary.clear();
            h.marketplace.wizard_modal = Some(ConnectorWizardModal::GitHubOAuth {
                phase: ConnectorOAuthPhase::WaitingBrowser,
                authorize_url: None,
                login: None,
                repo_count: 0,
                error: None,
                show_pat_fallback: false,
            });
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let client = Arc::clone(&fence.client);
            let tok = fence.token.clone();
            let ep = fence.client_epoch;
            let cfg_res = tokio_rt
                .spawn(async move { client.get_marketplace_oauth_config_with_token(&tok, ep).await })
                .await;
            let cfg_opt = cfg_res.ok().and_then(Result::ok);
            let use_web_oauth = cfg_opt.as_ref().is_some_and(|c| c.github_oauth_enabled);
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Some(cfg) = cfg_opt {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.marketplace.oauth_config = Some(cfg);
                        hcx.notify();
                    });
                }
                if use_web_oauth {
                    shell.handle_marketplace_start_connector_oauth(
                        "github".to_string(),
                        None,
                        None,
                        None,
                        cx,
                    );
                } else {
                    shell.handle_marketplace_start_github_device_flow(cx);
                }
            });
        })
        .detach();
    }

    /// Runs the authentic OpenBot 1:1 GitHub OAuth 2.0 Device Activation Flow:
    /// 1. `POST https://github.com/login/device/code` -> receives `user_code` (`XXXX-XXXX`)
    /// 2. Opens `https://github.com/login/device` in the user's browser automatically
    /// 3. Polls `POST https://github.com/login/oauth/access_token` with `authorization_pending` / `slow_down`
    /// 4. Live-verifies `/user` + `/user/installations` repositories, persists & syncs to cloud server.
    pub fn handle_marketplace_start_github_device_flow(&mut self, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let Some(rt) = self.ensure_native_openbot_runtime() else {
            return;
        };

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        self.content_hub_state
            .set_marketplace_oauth_cancel(cancel_tx);

        let (client_id, app_slug) = {
            let hub = self.content_hub.read(cx);
            (
                hub.marketplace.github_client_id(),
                hub.marketplace.github_app_slug(),
            )
        };
        let tokio_rt = Arc::clone(self.client.runtime());
        let fence = self.capture_client_fence();

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some("connector:github".to_string());
            h.marketplace.error_banner = None;
            h.marketplace.notice_banner = None;
            h.marketplace.wizard_primary.clear();
            h.marketplace.wizard_secondary.clear();
            h.marketplace.wizard_modal = Some(ConnectorWizardModal::GitHubDevice {
                phase: GitHubDevicePhase::RequestingCode,
                user_code: String::new(),
                verification_uri: "https://github.com/login/device".to_string(),
                copied: false,
                login: None,
                repo_count: 0,
                error: None,
                show_pat_fallback: false,
            });
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let cid_req = client_id.clone();
            let code_res = tokio_rt
                .spawn(async move {
                    let http = build_probe_http_client();
                    request_github_device_code(&http, &cid_req).await
                })
                .await;

            let device_code = match code_res {
                Ok(Ok(dc)) => dc,
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                ref mut error,
                                ref mut show_pat_fallback,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Error;
                                *error = Some(msg);
                                *show_pat_fallback = true;
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
                Err(join_err) => {
                    let msg = format!("GitHub device code request failed: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Error;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
            };

            let ver_uri = device_code.verification_uri.clone();
            let user_code_display = device_code.user_code.clone();
            let _ = weak.update(app, |shell, cx| {
                // Auto-open GitHub Device Activation in browser matching OpenBot 1:1!
                shell.open_external_url_with_toast(&ver_uri, cx);
                shell.content_hub.update(cx, |h, hcx| {
                    if let Some(ConnectorWizardModal::GitHubDevice {
                        ref mut phase,
                        ref mut user_code,
                        ref mut verification_uri,
                        ref mut error,
                        ..
                    }) = h.marketplace.wizard_modal
                    {
                        *phase = GitHubDevicePhase::CodeReady;
                        *user_code = user_code_display.clone();
                        *verification_uri = ver_uri.clone();
                        *error = None;
                    }
                    hcx.notify();
                });
                cx.notify();
            });

            // Poll GitHub token endpoint until authorized, denied, expired, or cancelled.
            let cid_poll = client_id.clone();
            let dc_poll = device_code.clone();
            let token_res = tokio_rt
                .spawn(async move {
                    let http = build_probe_http_client();
                    poll_github_device_token(&http, &cid_poll, &dc_poll, cancel_rx).await
                })
                .await;

            let token_set = match token_res {
                Ok(Ok(ts)) => ts,
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let was_cancelled = msg.to_ascii_lowercase().contains("cancel");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if was_cancelled {
                                return;
                            }
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Error;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
                Err(join_err) => {
                    let msg = format!("GitHub polling task error: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Error;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
            };

            // Live-verify token against GitHub `/user` & installations/repositories, persist locally + cloud!
            let rt_bg = Arc::clone(&rt);
            let access_token = token_set.access_token.clone();
            let refresh_token_for_local = token_set.refresh_token.clone();
            let slug_meta = app_slug.clone();
            let verify_res = tokio_rt
                .spawn(async move {
                    let http = build_probe_http_client();
                    let mut meta = BTreeMap::new();
                    meta.insert("auth_method".to_string(), "github_device_flow".to_string());
                    meta.insert("github_app_slug".to_string(), slug_meta);
                    let res = rt_bg
                        .marketplace()
                        .connect_native_connector_verified(
                            rt_bg.mcp(),
                            &http,
                            "github",
                            "",
                            Some(&access_token),
                            meta,
                        )
                        .await;
                    if res.is_ok() {
                        persist_local_github_refresh_token(
                            &rt_bg,
                            refresh_token_for_local.as_deref(),
                        );
                    }
                    res
                })
                .await;

            match verify_res {
                Ok(Ok(rec)) => {
                    let mut server_conn_opt = None;
                    let mut server_installs = None;
                    if let Some(ref f) = fence {
                        let req = ConnectMarketplaceAppRequest {
                            app_id: rec.app_id.clone(),
                            slug: Some("github".to_string()),
                            kind: Some("connector".to_string()),
                            name: Some(rec.name.clone()),
                            account_label: rec.account_label.clone(),
                            credential: Some(token_set.access_token.clone()),
                            refresh_token: token_set.refresh_token.clone(),
                            auth_values: BTreeMap::new(),
                            override_url: rec.endpoint.clone(),
                            transport: None,
                            command: None,
                            args: Vec::new(),
                            headers: Vec::new(),
                            metadata: rec.metadata.clone(),
                            verify_live: true,
                            local_discovered_tools: to_proto_tools(&rec.discovered_tools),
                        };
                        let client = Arc::clone(&f.client);
                        let tok = f.token.clone();
                        let ep = f.client_epoch;
                        if let Ok(Ok(resp)) = tokio_rt
                            .spawn(async move {
                                client
                                    .connect_marketplace_app_with_token(&tok, ep, &req)
                                    .await
                            })
                            .await
                        {
                            server_conn_opt = Some(resp.connection);
                            server_installs = Some(resp.install_count);
                        }
                    }

                    let login = rec
                        .metadata
                        .get("github_login")
                        .cloned()
                        .or_else(|| rec.account_label.clone())
                        .unwrap_or_else(|| "GitHub".to_string());
                    let repo_count: usize = rec
                        .metadata
                        .get("github_repo_count")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(0);
                    let msg = if lang.starts_with("zh") {
                        format!("GitHub 已连接 (@{})", login.trim_start_matches('@'))
                    } else {
                        format!("GitHub connected (@{})", login.trim_start_matches('@'))
                    };

                    let _ = weak.update(app, |shell, cx| {
                        shell.sync_marketplace_runtime_state(cx);
                        shell.refresh_active_bot_fusion_snapshot(cx);
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(sc) = server_conn_opt {
                                h.marketplace
                                    .server_connections
                                    .insert(sc.app_id.clone(), sc);
                            }
                            if let Some(cnt) = server_installs {
                                h.marketplace
                                    .live_app_install_counts
                                    .insert(rec.app_id.clone(), cnt);
                            }
                            h.marketplace.error_banner = None;
                            h.marketplace.notice_banner = Some(msg.clone());
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                login: ref mut m_login,
                                repo_count: ref mut m_repos,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Connected;
                                *m_login = Some(login.trim_start_matches('@').to_string());
                                *m_repos = repo_count;
                                *error = None;
                            }
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(cx);
                        shell.mark_connector_cards_resolved(
                            "connector:github",
                            Some(msg.clone()),
                            cx,
                        );
                        shell.show_non_chat_toast(msg, 3200, cx);
                        cx.notify();
                    });
                }
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Error;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
                Err(join_err) => {
                    let msg = format!("GitHub verification task failed: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            if let Some(ConnectorWizardModal::GitHubDevice {
                                ref mut phase,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *phase = GitHubDevicePhase::Error;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Starts a real server-brokered browser OAuth redirect for GitHub, Slack, or Discord, or a real
    /// self-hosted bot `<public_base_url>/<bot>?start=<code>` deep-link flow, and polls `/api/v1/marketplace/oauth/attempts/{id}`.
    pub fn handle_marketplace_start_connector_oauth(
        &mut self,
        connector_id: String,
        place: Option<String>,
        custom_client_id: Option<String>,
        custom_client_secret: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let rt_opt = self.ensure_native_openbot_runtime();
        let Some(fence) = self.capture_client_fence() else {
            let msg = tr_str(
                &lang,
                "请先登录账号后再发起浏览器 OAuth 连接。",
                "Please sign in first to start browser OAuth.",
            )
            .to_string();
            self.content_hub.update(cx, |h, hcx| {
                match h.marketplace.wizard_modal {
                    Some(ConnectorWizardModal::GitHubOAuth {
                        ref mut phase,
                        ref mut error,
                        ..
                    })
                    | Some(ConnectorWizardModal::SlackOAuth {
                        ref mut phase,
                        ref mut error,
                        ..
                    })
                    | Some(ConnectorWizardModal::DiscordOAuth {
                        ref mut phase,
                        ref mut error,
                        ..
                    })
                    | Some(ConnectorWizardModal::TelegramLink {
                        ref mut phase,
                        ref mut error,
                        ..
                    }) => {
                        *phase = ConnectorOAuthPhase::Error;
                        *error = Some(msg);
                    }
                    _ => h.marketplace.error_banner = Some(msg),
                }
                hcx.notify();
            });
            return;
        };

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        self.content_hub_state
            .set_marketplace_oauth_cancel(cancel_tx);
        let tokio_rt = Arc::clone(self.client.runtime());
        let cid = connector_id.trim().to_ascii_lowercase();
        let app_id = format!("connector:{cid}");

        self.content_hub.update(cx, |h, hcx| {
            h.marketplace.connecting_app_id = Some(app_id.clone());
            h.marketplace.error_banner = None;
            match h.marketplace.wizard_modal {
                Some(ConnectorWizardModal::GitHubOAuth {
                    ref mut phase,
                    ref mut error,
                    ..
                })
                | Some(ConnectorWizardModal::SlackOAuth {
                    ref mut phase,
                    ref mut error,
                    ..
                })
                | Some(ConnectorWizardModal::DiscordOAuth {
                    ref mut phase,
                    ref mut error,
                    ..
                })
                | Some(ConnectorWizardModal::TelegramLink {
                    ref mut phase,
                    ref mut error,
                    ..
                }) => {
                    *phase = ConnectorOAuthPhase::WaitingBrowser;
                    *error = None;
                }
                _ => {}
            }
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let req = StartConnectorOAuthRequest {
                return_url: None,
                place,
                custom_client_id,
                custom_client_secret,
            };
            let client = Arc::clone(&fence.client);
            let tok = fence.token.clone();
            let ep = fence.client_epoch;
            let cid_req = cid.clone();
            let start_res = tokio_rt
                .spawn(async move {
                    client
                        .start_marketplace_connector_oauth_with_token(&tok, ep, &cid_req, &req)
                        .await
                })
                .await;

            let started = match start_res {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) => {
                    let msg = err.to_string();
                    let fallback_github_device = cid == "github"
                        && (msg.contains("github_oauth_not_configured")
                            || msg.contains("unsupported_oauth_connector"));
                    let _ = weak.update(app, |shell, cx| {
                        if fallback_github_device {
                            shell.handle_marketplace_start_github_device_flow(cx);
                            return;
                        }
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            match h.marketplace.wizard_modal {
                                Some(ConnectorWizardModal::GitHubOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::SlackOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::DiscordOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::TelegramLink {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                }) => {
                                    *phase = ConnectorOAuthPhase::Error;
                                    *error = Some(msg);
                                }
                                _ => h.marketplace.error_banner = Some(msg),
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
                Err(join_err) => {
                    let msg = format!("Connector OAuth start failed: {join_err}");
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            match h.marketplace.wizard_modal {
                                Some(ConnectorWizardModal::GitHubOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                }) => {
                                    *phase = ConnectorOAuthPhase::Error;
                                    *error = Some(msg);
                                }
                                _ => h.marketplace.error_banner = Some(msg),
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
            };

            let auth_url = started.authorize_url.clone();
            let attempt_id = started.attempt_id.clone();
            let _ = weak.update(app, |shell, cx| {
                shell.open_external_url_with_toast(&auth_url, cx);
                shell.content_hub.update(cx, |h, hcx| {
                    match h.marketplace.wizard_modal {
                        Some(ConnectorWizardModal::GitHubOAuth {
                            ref mut phase,
                            ref mut authorize_url,
                            ..
                        })
                        | Some(ConnectorWizardModal::SlackOAuth {
                            ref mut phase,
                            ref mut authorize_url,
                            ..
                        })
                        | Some(ConnectorWizardModal::DiscordOAuth {
                            ref mut phase,
                            ref mut authorize_url,
                            ..
                        }) => {
                            *phase = ConnectorOAuthPhase::WaitingBrowser;
                            *authorize_url = Some(auth_url.clone());
                        }
                        Some(ConnectorWizardModal::TelegramLink {
                            ref mut phase,
                            ref mut link_url,
                            ..
                        }) => {
                            *phase = ConnectorOAuthPhase::WaitingBrowser;
                            *link_url = Some(auth_url.clone());
                        }
                        _ => {}
                    }
                    hcx.notify();
                });
                cx.notify();
            });

            // Poll server `/api/v1/marketplace/oauth/attempts/{attempt_id}` until completed or cancelled.
            let deadline = tokio::time::Instant::now()
                + Duration::from_secs(started.expires_in_secs.min(600));
            loop {
                let poll_step = tokio_rt
                    .spawn({
                        let client = Arc::clone(&fence.client);
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let aid = attempt_id.clone();
                        let mut crx = cancel_rx.clone();
                        async move {
                            tokio::select! {
                                _ = crx.changed() => None,
                                _ = tokio::time::sleep(Duration::from_millis(1500)) => {
                                    if *crx.borrow() {
                                        return None;
                                    }
                                    Some(client.poll_marketplace_oauth_attempt_with_token(&tok, ep, &aid).await)
                                }
                            }
                        }
                    })
                    .await;

                if *cancel_rx.borrow() {
                    return;
                }
                let Ok(Some(poll_res)) = poll_step else {
                    return;
                };
                match poll_res {
                    Ok(st) if st.status == "connected" => {
                        let conn_dto = st.connection;
                        let inst_cnt = st.install_count;
                        let local_access_token = st.local_access_token;
                        let acct_label = conn_dto
                            .as_ref()
                            .and_then(|c| c.account_label.clone())
                            .unwrap_or_else(|| cid.clone());
                        let gh_login_clean = conn_dto
                            .as_ref()
                            .and_then(|c| c.metadata.get("github_login").cloned())
                            .unwrap_or_else(|| acct_label.clone())
                            .trim_start_matches('@')
                            .to_string();
                        let gh_repo_count: usize = conn_dto
                            .as_ref()
                            .and_then(|c| c.metadata.get("github_repo_count"))
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);

                        // Keep local desktop runtime (`openbot-github` MCP server & metadata cache)
                        // in sync with the newly authorized server OAuth connection.
                        if let (Some(rt), Some(sc)) = (&rt_opt, &conn_dto) {
                            let local_tools: Vec<McpDiscoveredTool> = sc
                                .discovered_tools
                                .iter()
                                .map(|t| McpDiscoveredTool {
                                    name: t.name.clone(),
                                    description: t.description.clone(),
                                    input_schema: t.input_schema.clone(),
                                })
                                .collect();
                            if cid == "github" {
                                if let Some(ref gh_tok) = local_access_token {
                                    save_local_github_token_preserving_refresh(
                                        rt,
                                        &acct_label,
                                        gh_tok,
                                        None,
                                        sc.metadata.clone(),
                                    );
                                }
                            }
                            let _ = rt.marketplace().sync_connection_state_from_server(
                                &sc.app_id,
                                &sc.status,
                                sc.account_label.as_deref(),
                                Some(&sc.metadata),
                                local_tools,
                                sc.last_error.clone(),
                            );
                        }

                        let msg = if cid == "github" {
                            if lang.starts_with("zh") {
                                format!("GitHub 已连接 (@{gh_login_clean})")
                            } else {
                                format!("GitHub connected (@{gh_login_clean})")
                            }
                        } else if lang.starts_with("zh") {
                            format!("已成功连接 {} ({acct_label})", cid.to_uppercase())
                        } else {
                            format!("Connected {} ({acct_label})", cid.to_uppercase())
                        };
                        let _ = weak.update(app, |shell, cx| {
                            shell.sync_marketplace_runtime_state(cx);
                            shell.refresh_marketplace_from_server(cx);
                            shell.refresh_active_bot_fusion_snapshot(cx);
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.connecting_app_id = None;
                                if let Some(sc) = conn_dto {
                                    h.marketplace
                                        .server_connections
                                        .insert(sc.app_id.clone(), sc);
                                }
                                if let Some(cnt) = inst_cnt {
                                    h.marketplace
                                        .live_app_install_counts
                                        .insert(app_id.clone(), cnt);
                                }
                                h.marketplace.error_banner = None;
                                h.marketplace.notice_banner = Some(msg.clone());
                                match h.marketplace.wizard_modal {
                                    Some(ConnectorWizardModal::GitHubOAuth {
                                        ref mut phase,
                                        ref mut login,
                                        ref mut repo_count,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = ConnectorOAuthPhase::Connected;
                                        *login = Some(gh_login_clean.clone());
                                        *repo_count = gh_repo_count;
                                        *error = None;
                                    }
                                    Some(ConnectorWizardModal::SlackOAuth {
                                        ref mut phase,
                                        ref mut workspace_name,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = ConnectorOAuthPhase::Connected;
                                        *workspace_name = Some(acct_label.clone());
                                        *error = None;
                                    }
                                    Some(ConnectorWizardModal::DiscordOAuth {
                                        ref mut phase,
                                        ref mut guild_name,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = ConnectorOAuthPhase::Connected;
                                        *guild_name = Some(acct_label.clone());
                                        *error = None;
                                    }
                                    Some(ConnectorWizardModal::TelegramLink {
                                        ref mut phase,
                                        ref mut bot_label,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = ConnectorOAuthPhase::Connected;
                                        *bot_label = Some(acct_label.clone());
                                        *error = None;
                                    }
                                    _ => {}
                                }
                                hcx.notify();
                            });
                            shell.sync_marketplace_connections_to_local_fabushi(cx);
                            shell.mark_connector_cards_resolved(&app_id, Some(msg.clone()), cx);
                            shell.show_non_chat_toast(msg, 3200, cx);
                            cx.notify();
                        });
                        return;
                    }
                    Ok(st) if st.status == "error" || st.status == "expired" => {
                        let err_msg = st.error.unwrap_or_else(|| {
                            if st.status == "expired" {
                                tr_str(&lang, "授权会话已过期，请重试。", "Authorization expired.")
                                    .to_string()
                            } else {
                                tr_str(&lang, "授权失败，请重试。", "Authorization failed.")
                                    .to_string()
                            }
                        });
                        let _ = weak.update(app, |shell, cx| {
                            shell.content_hub.update(cx, |h, hcx| {
                                h.marketplace.connecting_app_id = None;
                                match h.marketplace.wizard_modal {
                                    Some(ConnectorWizardModal::GitHubOAuth {
                                        ref mut phase,
                                        ref mut error,
                                        ..
                                    })
                                    | Some(ConnectorWizardModal::SlackOAuth {
                                        ref mut phase,
                                        ref mut error,
                                        ..
                                    })
                                    | Some(ConnectorWizardModal::DiscordOAuth {
                                        ref mut phase,
                                        ref mut error,
                                        ..
                                    })
                                    | Some(ConnectorWizardModal::TelegramLink {
                                        ref mut phase,
                                        ref mut error,
                                        ..
                                    }) => {
                                        *phase = ConnectorOAuthPhase::Error;
                                        *error = Some(err_msg);
                                    }
                                    _ => h.marketplace.error_banner = Some(err_msg),
                                }
                                hcx.notify();
                            });
                            cx.notify();
                        });
                        return;
                    }
                    _ => {}
                }
                if tokio::time::Instant::now() >= deadline {
                    let timeout_msg = tr_str(
                        &lang,
                        "授权等待超时，请重试。",
                        "Authorization timed out. Please try again.",
                    )
                    .to_string();
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.marketplace.connecting_app_id = None;
                            match h.marketplace.wizard_modal {
                                Some(ConnectorWizardModal::GitHubOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::SlackOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::DiscordOAuth {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                })
                                | Some(ConnectorWizardModal::TelegramLink {
                                    ref mut phase,
                                    ref mut error,
                                    ..
                                }) => {
                                    *phase = ConnectorOAuthPhase::Error;
                                    *error = Some(timeout_msg);
                                }
                                _ => {}
                            }
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
                let _ = cancel_rx.has_changed();
            }
        })
        .detach();
    }

    /// Probes local CLI status for 1Password (`op`), Bitwarden (`bw`), or Proton Pass (`pass-cli`).
    pub fn handle_marketplace_probe_vault_cli(
        &mut self,
        connector_id: String,
        cx: &mut Context<Self>,
    ) {
        let tokio_rt = Arc::clone(self.client.runtime());
        let cid = connector_id.trim().to_ascii_lowercase();
        self.content_hub.update(cx, |h, hcx| {
            if let Some(ConnectorWizardModal::VaultCli {
                ref mut busy,
                ref mut error,
                ..
            }) = h.marketplace.wizard_modal
            {
                *busy = true;
                *error = None;
            }
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let cid_probe = cid.clone();
            let probe_res = tokio_rt
                .spawn(async move { probe_vault_cli_status(&cid_probe).await })
                .await;
            if let Ok(status) = probe_res {
                let already_authed = status.installed && status.authenticated;
                let acct = status.account_summary.clone();
                let _ = weak.update(app, |shell, cx| {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.marketplace.vault_probes.insert(cid.clone(), status.clone());
                        if let Some(ConnectorWizardModal::VaultCli {
                            connector_id: ref m_cid,
                            ref mut probe,
                            ref mut busy,
                            ref mut error,
                            ..
                        }) = h.marketplace.wizard_modal
                        {
                            if m_cid == &cid {
                                *probe = Some(status);
                                *busy = false;
                                *error = None;
                            }
                        }
                        hcx.notify();
                    });
                    if already_authed {
                        shell.handle_marketplace_connect_native(
                            cid.clone(),
                            acct,
                            None,
                            BTreeMap::new(),
                            cx,
                        );
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Launches `pass-cli login` so Proton Pass opens browser sign-in, matching OpenBot's Proton Pass panel.
    pub fn handle_marketplace_start_proton_pass_browser_login(&mut self, cx: &mut Context<Self>) {
        let tokio_rt = Arc::clone(self.client.runtime());
        self.content_hub.update(cx, |h, hcx| {
            if let Some(ConnectorWizardModal::VaultCli {
                ref mut busy,
                ref mut error,
                ..
            }) = h.marketplace.wizard_modal
            {
                *busy = true;
                *error = None;
            }
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let login_res = tokio_rt
                .spawn(async move { run_proton_pass_browser_login().await })
                .await;
            let _ = weak.update(app, |shell, cx| {
                match login_res {
                    Ok(Ok(_)) => {
                        shell.handle_marketplace_connect_native(
                            "protonpass".to_string(),
                            Some("Proton Pass".to_string()),
                            None,
                            BTreeMap::new(),
                            cx,
                        );
                    }
                    Ok(Err(err)) => {
                        let msg = err.to_string();
                        shell.content_hub.update(cx, |h, hcx| {
                            if let Some(ConnectorWizardModal::VaultCli {
                                ref mut busy,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *busy = false;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                    }
                    Err(join_err) => {
                        let msg = format!("Proton Pass login failed: {join_err}");
                        shell.content_hub.update(cx, |h, hcx| {
                            if let Some(ConnectorWizardModal::VaultCli {
                                ref mut busy,
                                ref mut error,
                                ..
                            }) = h.marketplace.wizard_modal
                            {
                                *busy = false;
                                *error = Some(msg);
                            }
                            hcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Connects X in OpenBot's native Agent Assistant mode (`mode = "agent_assistant"`),
    /// matching OpenBot's `MarketplaceXAppPage.tsx` without requiring a paid X API v2 token.
    pub fn handle_marketplace_setup_x_connector(&mut self, cx: &mut Context<Self>) {
        self.content_hub.update(cx, |h, hcx| {
            if let Some(ConnectorWizardModal::XSetup {
                ref mut busy,
                ref mut error,
                ..
            }) = h.marketplace.wizard_modal
            {
                *busy = true;
                *error = None;
            }
            hcx.notify();
        });
        let mut meta = BTreeMap::new();
        meta.insert("mode".to_string(), "agent_assistant".to_string());
        self.handle_marketplace_connect_native(
            "x".to_string(),
            Some("X Assistant".to_string()),
            None,
            meta,
            cx,
        );
    }
}

#[cfg(test)]
mod desktop_marketplace_mcp_bridge_tests {
    use super::*;

    #[test]
    fn test_sync_openbot_marketplace_into_mcp_registry_bridges_github_and_cli_auth() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let rt = Arc::new(
            OpenBotHostRuntime::open(tmp.path().join("openbot_data"))
                .expect("open openbot runtime"),
        );

        let mut meta = BTreeMap::new();
        meta.insert("github_login".to_string(), "bhrum".to_string());
        meta.insert(
            "github_repos_json".to_string(),
            serde_json::json!([
                { "full_name": "bhrumom/gpui-telegram", "private": false },
                { "full_name": "bhrum/fanying", "private": true }
            ])
            .to_string(),
        );
        rt.marketplace()
            .connect_native_connector(
                rt.mcp(),
                "github",
                "@bhrum",
                Some("ghu_test_desktop_bridge_token_999"),
                meta,
            )
            .expect("connect github locally");

        let registry = Arc::new(RwLock::new(McpRegistry::new()));
        let tool_dir = tmp.path().join("tools");
        let registered = sync_openbot_marketplace_into_mcp_registry(
            &registry,
            Some(Arc::clone(&rt)),
            &BTreeMap::new(),
            None,
            Some(&tool_dir),
        );
        assert_eq!(registered, 16, "all 16 GitHub tools must be bridged into desktop McpRegistry");

        {
            let reg = registry.read().unwrap();
            assert!(reg.get("github_list_repos").is_some());
            assert!(reg.get("github_get_file_contents").is_some());
            assert!(reg.get("github_create_or_update_file").is_some());
            assert!(reg.get("github_create_pull_request").is_some());
            assert!(reg.resolve_tool_execution("github_list_repos").is_some());

            let integrations = reg.list_integrations();
            assert_eq!(integrations.len(), 1);
            let gh = &integrations[0];
            assert_eq!(gh.app_id, "connector:github");
            assert_eq!(gh.provider, "github");
            assert_eq!(gh.account_label.as_deref(), Some("@bhrum"));
            let summary = gh.detail_summary.as_deref().unwrap_or("");
            assert!(summary.contains("bhrumom/gpui-telegram"));
            assert!(summary.contains("bhrum/fanying"));
            // Never leak token into integration summaries!
            assert!(!gh.render_prompt_line().contains("ghu_test_desktop_bridge_token_999"));
        }

        // OpenBot-style `0600` token + `gh/hosts.yml` created and env pairs do not contain raw token
        let token_file = tool_dir.join("github").join("token");
        let hosts_file = tool_dir.join("github").join("gh").join("hosts.yml");
        assert!(token_file.is_file());
        assert!(hosts_file.is_file());
        let auth_cfg = gpui_telegram_core::shell_env::current_github_cli_auth()
            .expect("github cli auth config should be synced");
        let env_pairs = gpui_telegram_core::shell_env::github_cli_auth_env_pairs(&auth_cfg);
        assert!(env_pairs.iter().any(|(k, _)| k == "GH_CONFIG_DIR"));
        assert!(env_pairs.iter().any(|(k, _)| k == "GIT_CONFIG_COUNT"));
        assert!(env_pairs
            .iter()
            .all(|(_, v)| !v.to_string_lossy().contains("ghu_test_desktop_bridge_token_999")));

        // Disconnecting GitHub clears McpRegistry and deletes token files cleanly
        rt.marketplace()
            .disconnect_app_via_mcp(rt.mcp(), "connector:github")
            .expect("disconnect github");
        let after_disconnect = sync_openbot_marketplace_into_mcp_registry(
            &registry,
            Some(Arc::clone(&rt)),
            &BTreeMap::new(),
            None,
            Some(&tool_dir),
        );
        assert_eq!(after_disconnect, 0);
        assert!(registry.read().unwrap().list_tools().is_empty());
        assert!(registry.read().unwrap().list_integrations().is_empty());
        assert!(gpui_telegram_core::shell_env::current_github_cli_auth().is_none());
        assert!(!token_file.exists());
        assert!(!hosts_file.exists());
    }
}

