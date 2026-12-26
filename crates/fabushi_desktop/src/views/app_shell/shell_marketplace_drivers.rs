//! Real desktop connector & MCP execution drivers backing `shell_marketplace.rs`.
//!
//! Zero mock stubs:
//! - Bridges all cloud connectors, remote HTTP MCP plugins, local loopback HTTP MCP plugins
//!   (e.g. Figma), local STDIO MCP servers (e.g. Obsidian/Firecrawl/Brave/Paper/Apple Apps),
//!   and local Vault CLIs (`op`, `bw`, `pass-cli`) into `McpRegistry` with real executable handlers.
//! - Executes full MCP OAuth 2.1 (RFC 9728 + RFC 8414 + RFC 7591 DCR / CIMD + PKCE S256 +
//!   cancelable loopback listener + manual callback-URL paste fallback).
//! - Live-probes custom HTTP/SSE and STDIO MCP servers via `initialize` + `tools/list`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fabushi_harness::engine::p0::redact_sensitive_text;
use fabushi_harness::gateway::build_proxy_aware_http_client;
use fabushi_harness::gateway::oauth::{
    LoopbackBindOptions, OAuthRedirect, PastedRedirectOutcome, PkceChallenge, generate_oauth_state,
    start_loopback_listener,
};
use fabushi_harness::marketplace::{
    FabushiPluginCatalogItem, McpDiscoveredTool, McpKeyValue, McpServerConfig, McpTransport,
    openbot_marketplace_catalog,
};
use fabushi_harness::mcp::{
    MCP_OAUTH_PREFERRED_PORT, MCP_OAUTH_REDIRECT_PATH, StdioMcpPool, StdioMcpServerConfig,
    build_mcp_oauth_authorize_url, call_http_mcp_tool, discover_mcp_oauth_metadata,
    exchange_mcp_oauth_code, execute_local_vault_cli_tool, expand_user_tilde, is_loopback_url_str,
    probe_http_mcp_server, probe_stdio_mcp_tools, register_or_resolve_mcp_oauth_client,
    resolve_cli_binary, vault_cli_tool_schemas,
};
use fabushi_agent::mcp::ConnectedIntegrationSummary;
use fabushi_agent::mcp::registry::{
    McpRegistry, McpToolDefinition, McpToolHandler, ToolRiskLevel,
};
use fabushi_proto::marketplace::{
    CallMarketplaceToolRequest, MarketplaceConnectionDto, MarketplaceToolSchemaDto,
};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::views::app_shell::bot_fusion_runtime::FabushiBotFusionRuntime;
use crate::views::app_shell::shell_marketplace::DesktopMarketplaceCallContext;

/// Live authenticated session lookup source shared by desktop MCP tool closures.
#[derive(Clone)]
pub enum LiveCallCtxSource {
    Static(Option<DesktopMarketplaceCallContext>),
    ParkingLot(Arc<parking_lot::RwLock<Option<DesktopMarketplaceCallContext>>>),
    Std(Arc<std::sync::RwLock<Option<DesktopMarketplaceCallContext>>>),
}

impl LiveCallCtxSource {
    pub fn snapshot(&self) -> Option<DesktopMarketplaceCallContext> {
        match self {
            Self::Static(v) => v.clone(),
            Self::ParkingLot(lock) => lock.read().clone(),
            Self::Std(lock) => lock.read().ok().and_then(|g| g.clone()),
        }
    }
}

pub fn build_desktop_http_client(loopback_no_proxy: bool) -> reqwest::Client {
    if loopback_no_proxy {
        return reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent(format!("Fabushi-Desktop/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
    }
    build_proxy_aware_http_client(Some(Duration::from_secs(10)), Some(Duration::from_secs(30)))
}

pub fn local_secret_key_for_app(app_id: &str) -> String {
    format!("app_secret::{app_id}")
}

pub fn local_headers_key_for_app(app_id: &str) -> String {
    format!("app_headers::{app_id}")
}

pub fn local_stdio_env_key_for_app(app_id: &str) -> String {
    format!("app_stdio_env::{app_id}")
}

pub fn to_proto_tools(tools: &[McpDiscoveredTool]) -> Vec<MarketplaceToolSchemaDto> {
    tools
        .iter()
        .map(|t| MarketplaceToolSchemaDto {
            name: t.name.clone(),
            description: t.description.clone(),
            input_schema: t.input_schema.clone(),
        })
        .collect()
}

pub fn to_harness_tools(tools: &[MarketplaceToolSchemaDto]) -> Vec<McpDiscoveredTool> {
    tools
        .iter()
        .map(|t| McpDiscoveredTool {
            name: t.name.clone(),
            description: t.description.clone(),
            input_schema: t.input_schema.clone(),
        })
        .collect()
}

pub fn tool_risk_for_name(name: &str) -> ToolRiskLevel {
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

pub fn is_vault_cli_connector(connector_id: &str) -> bool {
    matches!(
        connector_id.trim().to_ascii_lowercase().as_str(),
        "onepassword" | "bitwarden" | "protonpass"
    )
}

fn attach_safe_desktop_stdio_env(env: &mut BTreeMap<String, String>) {
    for key in [
        "HOME",
        "USER",
        "LOGNAME",
        "USERPROFILE",
        "NPM_CONFIG_CACHE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
    ] {
        if !env.contains_key(key) {
            if let Ok(val) = std::env::var(key) {
                if !val.trim().is_empty() {
                    env.insert(key.to_string(), val);
                }
            }
        }
    }
}

/// Builds a validated [`StdioMcpServerConfig`] for a built-in STDIO catalog plugin (`obsidian`,
/// `airtable`, `firecrawl`, `brave-search`, `resend`, `hubspot`, `paper`, `apple-apps`).
pub fn build_stdio_config_for_plugin(
    plugin: &FabushiPluginCatalogItem,
    auth_values: &BTreeMap<String, String>,
) -> Result<StdioMcpServerConfig, String> {
    let raw_cmd = plugin
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Plugin '{}' is missing its STDIO command.", plugin.name))?;
    let resolved_cmd = resolve_cli_binary(raw_cmd)
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| {
            format!(
                "Executable `{raw_cmd}` was not found on PATH. Install `{raw_cmd}` first (e.g. Node.js/npx or the local app CLI) and retry."
            )
        })?;
    let args: Vec<String> = plugin.args.iter().map(|a| expand_user_tilde(a)).collect();
    let mut env = BTreeMap::new();
    attach_safe_desktop_stdio_env(&mut env);
    for pair in &plugin.env {
        if !pair.key.trim().is_empty() {
            env.insert(pair.key.clone(), pair.value.clone());
        }
    }
    for field in &plugin.auth_fields {
        let val = auth_values
            .get(&field.id)
            .map(|s| s.trim())
            .unwrap_or("");
        if val.is_empty() && !field.optional {
            return Err(format!("Missing required field '{}'.", field.label));
        }
        if val.is_empty() {
            continue;
        }
        let full = match &field.prefix {
            Some(pref) if !val.starts_with(pref) => format!("{pref}{val}"),
            _ => val.to_string(),
        };
        if let Some(ref env_k) = field.env {
            env.insert(env_k.clone(), full);
        }
    }
    let mut cfg = StdioMcpServerConfig::new(resolved_cmd, args);
    cfg.env = env;
    cfg.rpc_timeout_ms = 25_000;
    cfg.validate().map_err(|e| e.to_string())?;
    Ok(cfg)
}

/// Builds a validated [`StdioMcpServerConfig`] for a custom STDIO MCP server.
pub fn build_stdio_config_for_custom(
    command: &str,
    args: &[String],
    env_pairs: &[McpKeyValue],
    working_dir: Option<&str>,
) -> Result<StdioMcpServerConfig, String> {
    let raw_cmd = command.trim();
    if raw_cmd.is_empty() {
        return Err("STDIO command cannot be empty.".to_string());
    }
    let resolved_cmd = resolve_cli_binary(raw_cmd)
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| {
            format!("Executable `{raw_cmd}` was not found on PATH or at that path.")
        })?;
    let expanded_args: Vec<String> = args.iter().map(|a| expand_user_tilde(a)).collect();
    let mut env = BTreeMap::new();
    attach_safe_desktop_stdio_env(&mut env);
    for pair in env_pairs {
        if !pair.key.trim().is_empty() {
            env.insert(pair.key.trim().to_string(), pair.value.clone());
        }
    }
    let mut cfg = StdioMcpServerConfig::new(resolved_cmd, expanded_args);
    cfg.env = env;
    cfg.rpc_timeout_ms = 25_000;
    if let Some(dir) = working_dir.map(str::trim).filter(|s| !s.is_empty()) {
        cfg.cwd = Some(PathBuf::from(expand_user_tilde(dir)));
    }
    cfg.validate().map_err(|e| e.to_string())?;
    Ok(cfg)
}

fn run_blocking_on_runtime<F, T>(
    rt: Option<Arc<tokio::runtime::Runtime>>,
    fut: F,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    if let Some(runtime) = rt {
        if tokio::runtime::Handle::try_current().is_ok() {
            return std::thread::spawn(move || runtime.block_on(fut))
                .join()
                .map_err(|_| "Desktop MCP tool worker panicked".to_string())?;
        }
        return runtime.block_on(fut);
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return std::thread::spawn(move || handle.block_on(fut))
            .join()
            .map_err(|_| "Desktop MCP tool worker panicked".to_string())?;
    }
    let tmp_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to build tokio runtime for MCP call: {e}"))?;
    tmp_rt.block_on(fut)
}

pub(crate) fn build_local_stdio_cfg_from_connection(
    conn: &MarketplaceConnectionDto,
    rt_opt: Option<&Arc<FabushiBotFusionRuntime>>,
) -> Option<StdioMcpServerConfig> {
    let mut auth_values = BTreeMap::new();
    if let Some(rt) = rt_opt {
        if let Some(raw_json) = rt.get_local_connector_secret(&local_stdio_env_key_for_app(&conn.app_id)) {
            if let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&raw_json) {
                auth_values = map;
            }
        }
    }
    if let Some(slug) = conn.app_id.strip_prefix("plugin:") {
        if let Some(plugin) = openbot_marketplace_catalog()
            .plugins
            .iter()
            .find(|p| p.slug == slug)
        {
            if let Ok(cfg) = build_stdio_config_for_plugin(plugin, &auth_values) {
                return Some(cfg);
            }
        }
    }
    let cmd = conn.endpoint.as_deref()?.trim();
    if cmd.is_empty() {
        return None;
    }
    let args: Vec<String> = conn
        .metadata
        .get("stdio_args_json")
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let env_pairs: Vec<McpKeyValue> = auth_values
        .into_iter()
        .map(|(key, value)| McpKeyValue { key, value })
        .collect();
    build_stdio_config_for_custom(cmd, &args, &env_pairs, None).ok()
}

fn load_local_http_headers(
    app_id: &str,
    rt_opt: Option<&Arc<FabushiBotFusionRuntime>>,
) -> Vec<McpKeyValue> {
    rt_opt
        .and_then(|rt| rt.get_local_connector_secret(&local_headers_key_for_app(app_id)))
        .and_then(|raw| serde_json::from_str::<Vec<McpKeyValue>>(&raw).ok())
        .unwrap_or_default()
}

/// Core desktop `McpRegistry` synchronizer shared across `AppShell` (`std::sync::RwLock`)
/// and unit tests (`parking_lot::RwLock`).
pub fn sync_marketplace_into_mcp_registry_mut(
    reg: &mut McpRegistry,
    rt_opt: Option<Arc<FabushiBotFusionRuntime>>,
    stdio_pool_opt: Option<Arc<StdioMcpPool>>,
    server_connections: &BTreeMap<String, MarketplaceConnectionDto>,
    live_ctx: LiveCallCtxSource,
) -> usize {
    // Remove stale marketplace & custom MCP tool registrations before re-hydrating.
    let stale_server_ids: Vec<String> = reg
        .tools
        .values()
        .filter_map(|def| def.server_id.clone())
        .filter(|sid| {
            sid.starts_with("mkt_")
                || sid.starts_with("desktop_mkt_")
                || sid.starts_with("custom_mcp_")
        })
        .collect();
    for sid in stale_server_ids {
        reg.remove_by_server_id(&sid);
    }

    // Merge server connections with locally-persisted desktop connections (local wins if newer or absent on server).
    let mut merged: BTreeMap<String, MarketplaceConnectionDto> = server_connections.clone();
    if let Some(ref rt) = rt_opt {
        for local_conn in rt.list_local_connections() {
            let should_take_local = match merged.get(&local_conn.app_id) {
                None => true,
                Some(srv) => {
                    let srv_ts = srv.verified_at_ms.unwrap_or(srv.connected_at_ms);
                    let loc_ts = local_conn
                        .verified_at_ms
                        .unwrap_or(local_conn.connected_at_ms);
                    loc_ts > srv_ts
                        || (srv.discovered_tools.is_empty() && !local_conn.discovered_tools.is_empty())
                }
            };
            if should_take_local {
                merged.insert(local_conn.app_id.clone(), local_conn);
            }
        }
    }

    let mut summaries: Vec<ConnectedIntegrationSummary> = Vec::new();
    let mut connected_count = 0usize;
    let shared_stdio_pool = stdio_pool_opt.unwrap_or_else(|| Arc::new(StdioMcpPool::new()));

    for conn in merged.values() {
        if conn.status.eq_ignore_ascii_case("disconnected") {
            continue;
        }
        let server_id = conn
            .mcp_server_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("desktop_mkt_{}", conn.app_id.replace(':', "_")));
        let provider = conn
            .metadata
            .get("connector_id")
            .cloned()
            .unwrap_or_else(|| {
                conn.app_id
                    .strip_prefix("connector:")
                    .or_else(|| conn.app_id.strip_prefix("plugin:"))
                    .unwrap_or(&conn.app_id)
                    .to_string()
            });
        let (health_state, requires_reauth) =
            ConnectedIntegrationSummary::derive_health(&conn.status, conn.last_error.as_deref());
        let is_healthy = conn.status.eq_ignore_ascii_case("connected") && !requires_reauth;
        if is_healthy {
            connected_count += 1;
        }

        let is_vault = conn.kind.eq_ignore_ascii_case("connector") && is_vault_cli_connector(&provider);
        let is_local_http = conn.transport.eq_ignore_ascii_case("local_http")
            || conn.metadata.get("local_only").map(String::as_str) == Some("true")
            || conn.endpoint.as_deref().is_some_and(is_loopback_url_str);
        let is_local_stdio = !conn.kind.eq_ignore_ascii_case("connector")
            && conn.transport.eq_ignore_ascii_case("stdio");

        let effective_tools: Vec<MarketplaceToolSchemaDto> = if is_vault && conn.discovered_tools.is_empty() && is_healthy {
            to_proto_tools(&vault_cli_tool_schemas(&provider))
        } else {
            conn.discovered_tools.clone()
        };

        let mut registered_tool_names = Vec::new();
        if is_healthy {
            let stdio_cfg_opt = if is_local_stdio {
                build_local_stdio_cfg_from_connection(conn, rt_opt.as_ref())
            } else {
                None
            };
            let local_headers = if is_local_http {
                load_local_http_headers(&conn.app_id, rt_opt.as_ref())
            } else {
                Vec::new()
            };
            let vault_token = if is_vault {
                rt_opt
                    .as_ref()
                    .and_then(|rt| rt.get_local_connector_secret(&local_secret_key_for_app(&conn.app_id)))
            } else {
                None
            };

            for tool in &effective_tools {
                let schema_json =
                    serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".into());
                let def = McpToolDefinition::new(
                    tool.name.clone(),
                    tool.description.clone(),
                    schema_json,
                    tool_risk_for_name(&tool.name),
                )
                .with_server_id(server_id.clone());
                registered_tool_names.push(tool.name.clone());

                if is_vault {
                    let cid = provider.clone();
                    let tok = vault_token.clone();
                    let tname = tool.name.clone();
                    let ctx_src = live_ctx.clone();
                    let handler: McpToolHandler = Arc::new(move |args: Value| {
                        let cid = cid.clone();
                        let tok = tok.clone();
                        let tname = tname.clone();
                        let rt_handle = ctx_src.snapshot().map(|c| c.runtime);
                        run_blocking_on_runtime(rt_handle, async move {
                            execute_local_vault_cli_tool(&cid, tok.as_deref(), &tname, &args).await
                        })
                    });
                    reg.register_with_handler(def, handler);
                } else if is_local_http {
                    if let Some(ep) = conn.endpoint.clone().filter(|s| !s.trim().is_empty()) {
                        let sname = conn.name.clone();
                        let hdrs = local_headers.clone();
                        let tname = tool.name.clone();
                        let ctx_src = live_ctx.clone();
                        let handler: McpToolHandler = Arc::new(move |args: Value| {
                            let ep = ep.clone();
                            let sname = sname.clone();
                            let hdrs = hdrs.clone();
                            let tname = tname.clone();
                            let rt_handle = ctx_src.snapshot().map(|c| c.runtime);
                            run_blocking_on_runtime(rt_handle, async move {
                                let http = build_desktop_http_client(true);
                                call_http_mcp_tool(&http, &sname, &ep, &hdrs, &tname, args)
                                    .await
                                    .map_err(|e| redact_sensitive_text(&e.to_string()))
                            })
                        });
                        reg.register_with_handler(def, handler);
                    } else {
                        reg.register(def);
                    }
                } else if is_local_stdio {
                    if let Some(cfg) = stdio_cfg_opt.clone() {
                        let pool = Arc::clone(&shared_stdio_pool);
                        let sid = server_id.clone();
                        let tname = tool.name.clone();
                        let ctx_src = live_ctx.clone();
                        let handler: McpToolHandler = Arc::new(move |args: Value| {
                            let pool = Arc::clone(&pool);
                            let sid = sid.clone();
                            let cfg = cfg.clone();
                            let tname = tname.clone();
                            let rt_handle = ctx_src.snapshot().map(|c| c.runtime);
                            let args_obj = if args.is_object() { args } else { json!({}) };
                            run_blocking_on_runtime(rt_handle, async move {
                                pool.call_jsonrpc(
                                    &sid,
                                    &cfg,
                                    "tools/call",
                                    json!({ "name": tname, "arguments": args_obj }),
                                )
                                .await
                                .map_err(|e| redact_sensitive_text(&e.to_string()))
                            })
                        });
                        reg.register_with_handler(def, handler);
                    } else {
                        reg.register(def);
                    }
                } else {
                    // Cloud-backed native connector or remote Streamable HTTP MCP plugin.
                    let app_id = conn.app_id.clone();
                    let tname = tool.name.clone();
                    let ctx_src = live_ctx.clone();
                    let handler: McpToolHandler = Arc::new(move |args: Value| {
                        let Some(ctx) = ctx_src.snapshot() else {
                            return Err(format!(
                                "Cannot call `{tname}` on `{app_id}`: not signed in to Fabushi server."
                            ));
                        };
                        let req = CallMarketplaceToolRequest {
                            tool_name: tname.clone(),
                            arguments: args,
                            account: None,
                        };
                        let app_id = app_id.clone();
                        let client = Arc::clone(&ctx.client);
                        let token = ctx.token.clone();
                        run_blocking_on_runtime(Some(ctx.runtime), async move {
                            let resp = client
                                .http_client
                                .call_marketplace_connection_tool(&token, &app_id, &req)
                                .await
                                .map_err(|e| redact_sensitive_text(&e.to_string()))?;
                            if resp.is_error {
                                let msg = resp
                                    .result
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| resp.result.to_string());
                                Err(redact_sensitive_text(&msg))
                            } else {
                                Ok(resp.result)
                            }
                        })
                    });
                    reg.register_with_handler(def, handler);
                }
            }
        }

        let recovery_hint = if requires_reauth {
            Some(format!(
                "Open Marketplace > Apps > {} to refresh or re-authorize.",
                conn.name
            ))
        } else if health_state != "healthy" {
            Some(format!(
                "Open Marketplace > Apps > {} to inspect connection health and retry.",
                conn.name
            ))
        } else {
            None
        };
        let error_code = (!is_healthy).then(|| health_state.clone());

        summaries.push(ConnectedIntegrationSummary {
            app_id: conn.app_id.clone(),
            name: conn.name.clone(),
            provider,
            kind: conn.kind.clone(),
            status: conn.status.clone(),
            account_label: conn.account_label.clone(),
            endpoint: conn.endpoint.clone(),
            transport: conn.transport.clone(),
            tool_names: registered_tool_names,
            detail_summary: None,
            updated_at_ms: conn.verified_at_ms.unwrap_or(conn.connected_at_ms),
            health_state,
            error_code,
            last_error: conn.last_error.clone(),
            requires_reauth,
            recovery_hint,
        });
    }

    // Also include standalone custom local MCP servers persisted in FabushiBotFusionRuntime.
    if let Some(ref rt) = rt_opt {
        if let Ok(servers) = rt.list_servers() {
            for srv in servers {
                if !srv.enabled {
                    continue;
                }
                let custom_app_id = format!("custom:{}", srv.id);
                if merged.contains_key(&custom_app_id) {
                    continue;
                }
                summaries.push(ConnectedIntegrationSummary {
                    app_id: custom_app_id,
                    name: srv.name.clone(),
                    provider: srv.id.clone(),
                    kind: "custom".to_string(),
                    status: "connected".to_string(),
                    account_label: srv.url.clone().or_else(|| srv.command.clone()),
                    endpoint: srv.url.clone().or_else(|| srv.command.clone()),
                    transport: match srv.transport {
                        McpTransport::Stdio => "stdio".to_string(),
                        McpTransport::Sse => "sse".to_string(),
                        McpTransport::Http => "http".to_string(),
                    },
                    tool_names: Vec::new(),
                    detail_summary: Some("Custom MCP server".to_string()),
                    updated_at_ms: chrono::Utc::now().timestamp_millis(),
                    health_state: "healthy".to_string(),
                    error_code: None,
                    last_error: None,
                    requires_reauth: false,
                    recovery_hint: None,
                });
            }
        }
    }

    reg.replace_integrations(summaries);
    connected_count
}

/// Completed OAuth 2.1 browser sign-in payload for a remote Streamable HTTP MCP plugin.
#[derive(Debug, Clone)]
pub struct McpOAuthFlowOutcome {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_endpoint: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub resource: Option<String>,
}

/// Runs the complete desktop MCP OAuth 2.1 flow:
/// 1. Initial MCP probe to inspect `WWW-Authenticate` (short-circuits if server is already open).
/// 2. RFC 9728 Protected Resource Metadata + RFC 8414 / OIDC Authorization Server discovery.
/// 3. Local loopback callback listener on preferred port `28417` (fallback ephemeral).
/// 4. RFC 7591 Dynamic Client Registration (with CIMD fallback).
/// 5. PKCE S256 authorize URL generation + callback notification (`on_authorize_url`).
/// 6. Waits concurrently for loopback redirect, manual pasted redirect URL, cancel, or 5m timeout.
/// 7. Exchanges authorization code + PKCE verifier for access/refresh tokens.
pub async fn run_mcp_oauth_browser_flow<F>(
    server_name: &str,
    mcp_url: &str,
    cimd_url: Option<&str>,
    mut cancel_rx: watch::Receiver<bool>,
    manual_cb_rx: oneshot::Receiver<String>,
    mut on_authorize_url: F,
) -> Result<Option<McpOAuthFlowOutcome>, String>
where
    F: FnMut(String),
{
    let http = build_desktop_http_client(is_loopback_url_str(mcp_url));
    let initial_probe = probe_http_mcp_server(&http, server_name, mcp_url, &[]).await;
    if initial_probe.status == "ready" {
        // Server does not actually require OAuth; caller can connect directly without a token.
        return Ok(None);
    }

    let discovered = discover_mcp_oauth_metadata(
        &http,
        mcp_url,
        initial_probe.www_authenticate.as_deref(),
    )
    .await?;

    let pkce = PkceChallenge::generate().map_err(|e| e.to_string())?;
    let state = generate_oauth_state().map_err(|e| e.to_string())?;

    let mut listener = start_loopback_listener(
        state.clone(),
        LoopbackBindOptions {
            preferred_port: Some(MCP_OAUTH_PREFERRED_PORT),
            fallback_port: Some(0),
            callback_path: MCP_OAUTH_REDIRECT_PATH.to_string(),
            cancel_existing_on_busy: true,
            max_retries: 2,
            retry_delay_ms: 150,
            enable_fragment_bootstrap: false,
        },
    )
    .await
    .map_err(|e| format!("Failed to start local OAuth callback server: {e}"))?;

    let redirect_uri = listener.redirect_uri.clone();
    let client_creds =
        register_or_resolve_mcp_oauth_client(&http, &discovered, &redirect_uri, cimd_url).await?;
    let authorize_url = build_mcp_oauth_authorize_url(
        &discovered,
        &client_creds.client_id,
        &redirect_uri,
        &state,
        &pkce.challenge,
        None,
    )?;

    on_authorize_url(authorize_url);

    let Some(cb_rx) = listener.callback_rx.take() else {
        listener.cancel();
        return Err("Loopback OAuth callback receiver unavailable.".to_string());
    };

    let outcome = tokio::select! {
        cb = cb_rx => {
            match cb {
                Ok(payload) => Ok(payload.outcome),
                Err(_) => Err("Local OAuth callback listener closed before receiving redirect.".to_string()),
            }
        }
        pasted = manual_cb_rx => {
            match pasted {
                Ok(raw_url) => OAuthRedirect::validate_pasted(&raw_url, &state)
                    .map_err(|e| format!("Invalid callback URL: {e}")),
                Err(_) => Err("OAuth sign-in cancelled.".to_string()),
            }
        }
        _ = async {
            while !*cancel_rx.borrow() {
                if cancel_rx.changed().await.is_err() {
                    break;
                }
            }
        } => {
            Err("OAuth sign-in cancelled.".to_string())
        }
        _ = tokio::time::sleep(Duration::from_secs(300)) => {
            Err("Timed out waiting for browser authorization (5 minutes). Try again or paste the callback URL.".to_string())
        }
    };
    listener.cancel();

    let code = match outcome? {
        PastedRedirectOutcome::Code(c) => c,
        PastedRedirectOutcome::ImplicitToken { access_token, .. } => {
            return Ok(Some(McpOAuthFlowOutcome {
                access_token,
                refresh_token: None,
                token_endpoint: discovered.token_endpoint,
                client_id: client_creds.client_id,
                client_secret: client_creds.client_secret,
                resource: discovered.resource,
            }));
        }
        PastedRedirectOutcome::ProviderError { error, description } => {
            let desc = description.unwrap_or_default();
            return Err(redact_sensitive_text(&format!(
                "Authorization denied by provider ({error}): {desc}"
            )));
        }
    };

    let token_resp = exchange_mcp_oauth_code(
        &http,
        &discovered.token_endpoint,
        &client_creds,
        &code,
        &redirect_uri,
        &pkce.verifier,
        discovered.resource.as_deref(),
    )
    .await?;

    Ok(Some(McpOAuthFlowOutcome {
        access_token: token_resp.access_token,
        refresh_token: token_resp.refresh_token,
        token_endpoint: discovered.token_endpoint,
        client_id: client_creds.client_id,
        client_secret: client_creds.client_secret,
        resource: discovered.resource,
    }))
}

/// Live-tests a custom HTTP/SSE or STDIO MCP server via real MCP `initialize` + `tools/list`.
pub async fn test_custom_mcp_server_live(
    stdio_pool: &StdioMcpPool,
    server_id: &str,
    name: &str,
    transport: McpTransport,
    command: &str,
    args: &[String],
    env: &[McpKeyValue],
    working_dir: &str,
    url: &str,
    headers: &[McpKeyValue],
) -> (bool, String, Vec<MarketplaceToolSchemaDto>) {
    match transport {
        McpTransport::Http | McpTransport::Sse => {
            let clean_url = url.trim();
            if !(clean_url.starts_with("http://") || clean_url.starts_with("https://")) {
                return (
                    false,
                    "Enter a valid http:// or https:// MCP endpoint URL.".to_string(),
                    Vec::new(),
                );
            }
            let http = build_desktop_http_client(is_loopback_url_str(clean_url));
            let probe = probe_http_mcp_server(&http, name, clean_url, headers).await;
            match probe.status.as_str() {
                "ready" => {
                    let tools = to_proto_tools(&probe.tools);
                    let msg = format!(
                        "Connected to {} — discovered {} live tools.",
                        clean_url,
                        tools.len()
                    );
                    (true, msg, tools)
                }
                _ => (
                    false,
                    probe
                        .error
                        .unwrap_or_else(|| format!("MCP probe returned status `{}`.", probe.status)),
                    Vec::new(),
                ),
            }
        }
        McpTransport::Stdio => {
            let cfg = match build_stdio_config_for_custom(
                command,
                args,
                env,
                (!working_dir.trim().is_empty()).then_some(working_dir),
            ) {
                Ok(c) => c,
                Err(err) => return (false, err, Vec::new()),
            };
            match probe_stdio_mcp_tools(stdio_pool, server_id, &cfg).await {
                Ok(tools) => {
                    let proto_tools = to_proto_tools(&tools);
                    let msg = format!(
                        "STDIO handshake succeeded — discovered {} live tools.",
                        proto_tools.len()
                    );
                    (true, msg, proto_tools)
                }
                Err(err) => (
                    false,
                    redact_sensitive_text(&err.to_string()),
                    Vec::new(),
                ),
            }
        }
    }
}

/// Helper for building a `McpServerConfig` from custom form inputs.
pub fn build_custom_mcp_server_config(
    server_id: String,
    name: String,
    transport: McpTransport,
    command: String,
    args: Vec<String>,
    env: Vec<McpKeyValue>,
    url: String,
    headers: Vec<McpKeyValue>,
) -> McpServerConfig {
    McpServerConfig {
        id: server_id,
        name,
        transport,
        url: (!url.trim().is_empty()).then_some(url.trim().to_string()),
        command: (!command.trim().is_empty()).then_some(command.trim().to_string()),
        args,
        env,
        headers,
        enabled: true,
    }
}
