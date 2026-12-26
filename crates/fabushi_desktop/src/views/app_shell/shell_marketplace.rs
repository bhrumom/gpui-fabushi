//! Unified Fabushi Marketplace & MCP Registry integration for `AppShell`.
//!
//! Backed directly by `fabushi_harness::{marketplace, mcp, gateway::oauth}` and canonical
//! `/api/v1/marketplace/*` server endpoints — zero fake `"connected"` stubs, zero swallowed
//! errors, and full live tool execution bridging into `shared_mcp_registry`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use fabushi_harness::engine::p0::redact_sensitive_text;
use fabushi_harness::gateway::oauth::{
    DeviceAuthRequest, DeviceTokenPollOutcome, GITHUB_ACCESS_TOKEN_URL, GITHUB_DEVICE_CODE_URL,
    poll_device_token_once, start_device_authorization,
};
use fabushi_harness::marketplace::{
    ConnectedAppRecord, McpKeyValue, McpTransport, openbot_marketplace_catalog,
};
use fabushi_harness::mcp::{
    is_loopback_url_str, probe_http_mcp_server, probe_local_vault_cli, probe_stdio_mcp_tools,
    spawn_proton_pass_login, vault_cli_tool_schemas,
};
use gpui::{ClipboardItem, Context};
use fabushi_agent::mcp::registry::McpRegistry;
use fabushi_client::TelegramClient;
use fabushi_client::net::http_client::HttpClientError;
use fabushi_proto::marketplace::{
    ConnectMarketplaceAppRequest, MarketplaceConnectionDto, MarketplaceEnvPairDto,
    PublishMarketplaceAppRequest, StartConnectorOAuthRequest,
};
use parking_lot::RwLock;

use crate::i18n::tr_str;
use crate::views::app_shell::bot_fusion_runtime::{CreateAgentRequest, FabushiBotFusionRuntime};
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::app_shell::shell_marketplace_drivers::{
    LiveCallCtxSource, build_custom_mcp_server_config, build_desktop_http_client,
    build_local_stdio_cfg_from_connection, build_stdio_config_for_plugin, is_vault_cli_connector,
    local_headers_key_for_app, local_secret_key_for_app, local_stdio_env_key_for_app,
    run_mcp_oauth_browser_flow, sync_marketplace_into_mcp_registry_mut,
    test_custom_mcp_server_live, to_harness_tools, to_proto_tools,
};
use crate::views::content_hub::marketplace_state::{
    ConnectorOAuthPhase, ConnectorWizardModal, GitHubDevicePhase, MarketplaceBotSummary,
    MarketplacePersonalSkill, McpOAuthPhase,
};
use crate::views::content_hub::{ContentHubSection, MarketplaceNavTab, MarketplaceRoute};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

#[derive(Clone)]
pub struct DesktopMarketplaceCallContext {
    pub client: Arc<TelegramClient>,
    pub token: String,
    pub epoch: u64,
    pub runtime: Arc<tokio::runtime::Runtime>,
}

/// Synchronizes connected marketplace apps & MCP servers into the local agent `McpRegistry`.
pub fn sync_openbot_marketplace_into_mcp_registry(
    registry: &Arc<RwLock<McpRegistry>>,
    rt_opt: Option<Arc<FabushiBotFusionRuntime>>,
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

/// Synchronizes connected marketplace apps & live call context into the local `McpRegistry`.
pub fn sync_openbot_marketplace_into_mcp_registry_with_live_ctx(
    registry: &Arc<RwLock<McpRegistry>>,
    rt_opt: Option<Arc<FabushiBotFusionRuntime>>,
    server_connections: &BTreeMap<String, MarketplaceConnectionDto>,
    server_call_ctx: Option<DesktopMarketplaceCallContext>,
    live_server_ctx: Option<Arc<RwLock<Option<DesktopMarketplaceCallContext>>>>,
    _github_tool_dir: Option<&Path>,
) -> usize {
    let ctx_src = if let Some(ref live) = live_server_ctx {
        *live.write() = server_call_ctx;
        LiveCallCtxSource::ParkingLot(Arc::clone(live))
    } else {
        LiveCallCtxSource::Static(server_call_ctx)
    };
    let mut reg = registry.write();
    sync_marketplace_into_mcp_registry_mut(&mut reg, rt_opt, None, server_connections, ctx_src)
}

fn format_http_err(err: &HttpClientError) -> String {
    match err {
        HttpClientError::Api { message, .. } => redact_sensitive_text(message),
        other => redact_sensitive_text(&other.to_string()),
    }
}

fn canonical_native_app_id(connector_id: &str) -> (String, String) {
    let cid = connector_id
        .trim()
        .strip_prefix("connector:")
        .unwrap_or(connector_id.trim())
        .to_ascii_lowercase();
    (format!("connector:{cid}"), cid)
}

fn format_ms_rfc3339(ms: i64) -> String {
    chrono::DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| ms.to_string())
}

fn connection_to_connected_record(c: &MarketplaceConnectionDto) -> ConnectedAppRecord {
    ConnectedAppRecord {
        app_id: c.app_id.clone(),
        kind: c.kind.clone(),
        name: c.name.clone(),
        status: c.status.clone(),
        connected_at: format_ms_rfc3339(c.connected_at_ms),
        mcp_server_id: c.mcp_server_id.clone(),
        account_label: c.account_label.clone(),
        endpoint: c.endpoint.clone(),
        discovered_tools: to_harness_tools(&c.discovered_tools),
        last_error: c.last_error.clone(),
        verified_at: c.verified_at_ms.map(format_ms_rfc3339),
        metadata: c.metadata.clone(),
    }
}

fn github_repo_count_from_dto(conn: &MarketplaceConnectionDto) -> usize {
    conn.metadata
        .get("github_repo_count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0)
}

fn set_active_wizard_error(modal: &mut Option<ConnectorWizardModal>, err: String) {
    match modal {
        Some(ConnectorWizardModal::GitHubOAuth {
            phase,
            error,
            show_pat_fallback,
            ..
        }) => {
            *phase = ConnectorOAuthPhase::Error;
            *error = Some(err);
            *show_pat_fallback = true;
        }
        Some(ConnectorWizardModal::GitHubDevice {
            phase,
            error,
            show_pat_fallback,
            ..
        }) => {
            *phase = GitHubDevicePhase::Error;
            *error = Some(err);
            *show_pat_fallback = true;
        }
        Some(ConnectorWizardModal::McpOAuthSignIn {
            phase,
            error,
            show_token_fallback,
            ..
        }) => {
            *phase = McpOAuthPhase::Error;
            *error = Some(err);
            *show_token_fallback = true;
        }
        Some(ConnectorWizardModal::McpKeySetup { busy, error, .. })
        | Some(ConnectorWizardModal::McpLocalSetup { busy, error, .. })
        | Some(ConnectorWizardModal::WhatsAppLink { busy, error })
        | Some(ConnectorWizardModal::XSetup { busy, error, .. }) => {
            *busy = false;
            *error = Some(err);
        }
        Some(ConnectorWizardModal::SlackOAuth {
            phase,
            error,
            show_token_fallback,
            ..
        })
        | Some(ConnectorWizardModal::DiscordOAuth {
            phase,
            error,
            show_token_fallback,
            ..
        }) => {
            *phase = ConnectorOAuthPhase::Error;
            *error = Some(err);
            *show_token_fallback = true;
        }
        Some(ConnectorWizardModal::TelegramLink {
            phase,
            error,
            show_botfather_token,
            ..
        }) => {
            *phase = ConnectorOAuthPhase::Error;
            *error = Some(err);
            *show_botfather_token = true;
        }
        Some(ConnectorWizardModal::VaultCli {
            busy,
            error,
            show_token_fallback,
            ..
        }) => {
            *busy = false;
            *error = Some(err);
            *show_token_fallback = true;
        }
        None => {}
    }
}

fn mark_active_wizard_connected(
    modal: &mut Option<ConnectorWizardModal>,
    conn: &MarketplaceConnectionDto,
) {
    let tool_count = conn.discovered_tools.len();
    let label = conn.account_label.clone();
    match modal {
        Some(ConnectorWizardModal::GitHubOAuth {
            phase,
            login,
            repo_count,
            error,
            ..
        }) => {
            *phase = ConnectorOAuthPhase::Connected;
            *login = conn
                .metadata
                .get("github_login")
                .cloned()
                .or(label);
            *repo_count = github_repo_count_from_dto(conn);
            *error = None;
        }
        Some(ConnectorWizardModal::GitHubDevice {
            phase,
            login,
            repo_count,
            error,
            ..
        }) => {
            *phase = GitHubDevicePhase::Connected;
            *login = conn
                .metadata
                .get("github_login")
                .cloned()
                .or(label);
            *repo_count = github_repo_count_from_dto(conn);
            *error = None;
        }
        Some(ConnectorWizardModal::McpOAuthSignIn {
            app_id,
            phase,
            tool_count: tc,
            error,
            ..
        }) if *app_id == conn.app_id => {
            *phase = McpOAuthPhase::Connected;
            *tc = tool_count;
            *error = None;
        }
        Some(ConnectorWizardModal::SlackOAuth {
            phase,
            workspace_name,
            error,
            ..
        }) if conn.app_id == "connector:slack" => {
            *phase = ConnectorOAuthPhase::Connected;
            *workspace_name = label;
            *error = None;
        }
        Some(ConnectorWizardModal::DiscordOAuth {
            phase,
            guild_name,
            error,
            ..
        }) if conn.app_id == "connector:discord" => {
            *phase = ConnectorOAuthPhase::Connected;
            *guild_name = label;
            *error = None;
        }
        Some(ConnectorWizardModal::TelegramLink {
            phase,
            bot_label,
            error,
            ..
        }) if conn.app_id == "connector:telegram" => {
            *phase = ConnectorOAuthPhase::Connected;
            *bot_label = label;
            *error = None;
        }
        Some(ConnectorWizardModal::McpKeySetup { app_id, .. })
        | Some(ConnectorWizardModal::McpLocalSetup { app_id, .. })
            if *app_id == conn.app_id =>
        {
            *modal = None;
        }
        Some(ConnectorWizardModal::WhatsAppLink { .. }) if conn.app_id == "connector:whatsapp" => {
            *modal = None;
        }
        Some(ConnectorWizardModal::XSetup { .. }) if conn.app_id == "connector:x" => {
            *modal = None;
        }
        Some(ConnectorWizardModal::VaultCli { connector_id, .. })
            if format!("connector:{connector_id}") == conn.app_id =>
        {
            *modal = None;
        }
        _ => {}
    }
}

impl AppShell {
    fn desktop_github_tool_dir(&self) -> Option<PathBuf> {
        fabushi_harness::brand::BrandConfigPaths::detect()
            .map(|p| p.primary_file_for_write("tools"))
            .or_else(|| {
                crate::views::app_shell::local_subscription_bridge::openbot_runtime_data_dir_default()
                    .map(|d| d.join("tools"))
            })
    }

    fn sync_local_github_cli_auth_from_response(
        &self,
        conn: &MarketplaceConnectionDto,
        local_access_token: Option<&str>,
    ) {
        if !conn.app_id.eq_ignore_ascii_case("connector:github") {
            return;
        }
        if !conn.status.eq_ignore_ascii_case("connected") {
            if conn.status.eq_ignore_ascii_case("disconnected") {
                self.clear_local_github_cli_auth();
            }
            return;
        }
        let Some(tok) = local_access_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let login = conn
            .metadata
            .get("github_login")
            .map(String::as_str)
            .or(conn.account_label.as_deref());
        if let Some(tool_dir) = self.desktop_github_tool_dir() {
            if let Err(err) = fabushi_core::shell_env::sync_github_cli_auth_files(
                &tool_dir, tok, login,
            ) {
                eprintln!(
                    "[fabushi][marketplace] failed to sync local GitHub CLI auth files: {err}"
                );
            }
        }
    }

    fn clear_local_github_cli_auth(&self) {
        if let Some(tool_dir) = self.desktop_github_tool_dir() {
            fabushi_core::shell_env::clear_github_cli_auth_files(&tool_dir);
        } else {
            fabushi_core::shell_env::set_github_cli_auth(None);
        }
    }

    fn build_desktop_marketplace_call_ctx(&self) -> Option<DesktopMarketplaceCallContext> {
        let token = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())?;
        Some(DesktopMarketplaceCallContext {
            client: Arc::clone(&self.client),
            token,
            epoch: self.session_sync.auth_generation,
            runtime: Arc::clone(self.client.runtime()),
        })
    }

    pub fn sync_marketplace_connections_to_local_fabushi(&mut self, cx: &mut Context<Self>) {
        let call_ctx = self.build_desktop_marketplace_call_ctx();
        if let Ok(mut guard) = self.bot_browser.shared_marketplace_call_ctx.write() {
            *guard = call_ctx;
        }

        let rt_opt = self.ensure_native_openbot_runtime();
        let local_servers = rt_opt
            .as_ref()
            .and_then(|rt| rt.list_servers().ok())
            .unwrap_or_default();
        let local_access = rt_opt
            .as_ref()
            .map(|rt| rt.list_server_access())
            .unwrap_or_default();
        let local_conns = rt_opt
            .as_ref()
            .map(|rt| rt.list_local_connections())
            .unwrap_or_default();

        let server_conns = self
            .content_hub
            .read(cx)
            .marketplace
            .server_connections
            .clone();

        let mut merged_conns = server_conns.clone();
        for local_conn in local_conns {
            let take_local = match merged_conns.get(&local_conn.app_id) {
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
            if take_local {
                merged_conns.insert(local_conn.app_id.clone(), local_conn);
            }
        }

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connected_apps = merged_conns
                .values()
                .filter(|c| !c.status.eq_ignore_ascii_case("disconnected"))
                .map(connection_to_connected_record)
                .collect();
            hub.marketplace.mcp_servers = local_servers;
            hub.marketplace.server_access = local_access
                .into_iter()
                .map(|(k, v)| (k, Some(v)))
                .collect();
            hcx.notify();
        });

        let stdio_pool = self.ensure_fabushi_harness().stdio_mcp_pool();
        let live_ctx_src =
            LiveCallCtxSource::Std(Arc::clone(&self.bot_browser.shared_marketplace_call_ctx));
        if let Ok(mut reg) = self.bot_browser.shared_mcp_registry.write() {
            let _ = sync_marketplace_into_mcp_registry_mut(
                &mut reg,
                rt_opt,
                Some(stdio_pool),
                &server_conns,
                live_ctx_src,
            );
        }

        self.sync_marketplace_bots_and_skills(cx);
        self.sync_settings_plugins_snapshot(cx);
    }

    /// Synchronizes live bots/assistants (`hub.marketplace.bots`) and personal skills
    /// (`hub.marketplace.personal_skills`) into `ContentHubWorkspace` so the `助手` and `技能`
    /// tabs reflect real deduplicated state across server bots, local OpenBot agents, and skills.
    pub fn sync_marketplace_bots_and_skills(&mut self, cx: &mut Context<Self>) {
        use std::collections::HashSet;

        let rt_opt = self.ensure_native_openbot_runtime();
        let rt_agents = rt_opt
            .as_ref()
            .map(|rt| rt.agents().list_agents())
            .unwrap_or_default();

        let skill_slugs_for = |ob_id: &str| -> Vec<String> {
            let mut slugs: Vec<String> = rt_opt
                .as_ref()
                .and_then(|rt| rt.skills().list_skills(ob_id).ok())
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.enabled)
                .map(|s| s.slug.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            slugs.sort();
            slugs.dedup();
            slugs
        };

        let mut bots: Vec<MarketplaceBotSummary> = Vec::new();
        let mut seen_usernames: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // 1. First-class Fabushi Bots (richest metadata).
        for fb in &self.miniapps.fabushi_bots {
            let un = {
                let trimmed = fb.username.trim().trim_start_matches('@');
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            };
            let fab_aid = {
                let trimmed = fb.agent_id.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            };
            let mapped_ob_id = fab_aid
                .as_deref()
                .and_then(|aid| self.bot_fusion.agent_map.get(aid))
                .cloned();
            let openbot_agent_id = mapped_ob_id
                .or_else(|| fab_aid.clone())
                .or_else(|| (fb.bot_user_id > 0).then(|| format!("bot-{}", fb.bot_user_id)))
                .or_else(|| un.clone())
                .unwrap_or_default();
            if openbot_agent_id.is_empty() {
                continue;
            }
            let un_key = un.as_deref().map(str::to_ascii_lowercase);
            let ob_key = openbot_agent_id.to_ascii_lowercase();
            let fab_key = fab_aid.as_deref().map(str::to_ascii_lowercase);
            if un_key.as_ref().is_some_and(|k| seen_usernames.contains(k))
                || seen_ids.contains(&ob_key)
                || fab_key.as_ref().is_some_and(|k| seen_ids.contains(k))
            {
                continue;
            }
            if let Some(uk) = un_key {
                seen_usernames.insert(uk.clone());
                seen_ids.insert(uk);
            }
            seen_ids.insert(ob_key);
            if let Some(fk) = fab_key {
                seen_ids.insert(fk);
            }
            if fb.bot_user_id > 0 {
                seen_ids.insert(format!("bot-{}", fb.bot_user_id));
            }
            let name = if !fb.display_name.trim().is_empty() {
                fb.display_name.trim().to_string()
            } else if let Some(ref u) = un {
                format!("@{u}")
            } else {
                openbot_agent_id.clone()
            };
            let title = if !fb.title.trim().is_empty() {
                fb.title.trim().to_string()
            } else if !fb.description.trim().is_empty() {
                fb.description.trim().to_string()
            } else {
                un.as_ref().map(|u| format!("@{u}")).unwrap_or_default()
            };
            let installed_skill_slugs = skill_slugs_for(&openbot_agent_id);
            bots.push(MarketplaceBotSummary {
                openbot_agent_id,
                fabushi_agent_id: fab_aid,
                username: un,
                name,
                title,
                avatar_shape: fb.avatar_shape.clone(),
                avatar_color: fb.avatar_color.clone(),
                installed_skill_slugs,
            });
        }

        // 2. User-owned managed bots (`my_bots`).
        for bot in &self.miniapps.my_bots {
            let un = {
                let trimmed = bot.username.trim().trim_start_matches('@');
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            };
            let fab_aid = {
                let trimmed = bot.agent_id.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            };
            let mapped_ob_id = fab_aid
                .as_deref()
                .and_then(|aid| self.bot_fusion.agent_map.get(aid))
                .cloned();
            let openbot_agent_id = mapped_ob_id
                .or_else(|| fab_aid.clone())
                .or_else(|| (bot.bot_user_id > 0).then(|| format!("bot-{}", bot.bot_user_id)))
                .or_else(|| un.clone())
                .unwrap_or_default();
            if openbot_agent_id.is_empty() {
                continue;
            }
            let un_key = un.as_deref().map(str::to_ascii_lowercase);
            let ob_key = openbot_agent_id.to_ascii_lowercase();
            let fab_key = fab_aid.as_deref().map(str::to_ascii_lowercase);
            if un_key.as_ref().is_some_and(|k| seen_usernames.contains(k))
                || seen_ids.contains(&ob_key)
                || fab_key.as_ref().is_some_and(|k| seen_ids.contains(k))
            {
                continue;
            }
            if let Some(uk) = un_key {
                seen_usernames.insert(uk.clone());
                seen_ids.insert(uk);
            }
            seen_ids.insert(ob_key);
            if let Some(fk) = fab_key {
                seen_ids.insert(fk);
            }
            if bot.bot_user_id > 0 {
                seen_ids.insert(format!("bot-{}", bot.bot_user_id));
            }
            let name = if !bot.display_name.trim().is_empty() {
                bot.display_name.trim().to_string()
            } else if let Some(ref u) = un {
                format!("@{u}")
            } else {
                openbot_agent_id.clone()
            };
            let title = if !bot.description.trim().is_empty() {
                bot.description.trim().to_string()
            } else if !bot.about.trim().is_empty() {
                bot.about.trim().to_string()
            } else {
                un.as_ref().map(|u| format!("@{u}")).unwrap_or_default()
            };
            let installed_skill_slugs = skill_slugs_for(&openbot_agent_id);
            bots.push(MarketplaceBotSummary {
                openbot_agent_id,
                fabushi_agent_id: fab_aid,
                username: un,
                name,
                title,
                avatar_shape: bot.avatar_shape.clone(),
                avatar_color: bot.avatar_color.clone(),
                installed_skill_slugs,
            });
        }

        // 3. Local native runtime agents not already represented above.
        for ag in &rt_agents {
            let ob_id = ag.id.trim().to_string();
            if ob_id.is_empty() {
                continue;
            }
            let ob_key = ob_id.to_ascii_lowercase();
            if !seen_ids.insert(ob_key) {
                continue;
            }
            let name = if !ag.name.trim().is_empty() {
                ag.name.trim().to_string()
            } else {
                ob_id.clone()
            };
            let title = if !ag.title.trim().is_empty() {
                ag.title.trim().to_string()
            } else {
                ag.description.trim().to_string()
            };
            let installed_skill_slugs = skill_slugs_for(&ob_id);
            bots.push(MarketplaceBotSummary {
                openbot_agent_id: ob_id,
                fabushi_agent_id: None,
                username: None,
                name,
                title,
                avatar_shape: String::new(),
                avatar_color: String::new(),
                installed_skill_slugs,
            });
        }

        // Personal skills: merge `self.tasks_workspace` Hermes skills + local runtime skills (deduped by name).
        let mut personal_skills: Vec<MarketplacePersonalSkill> = Vec::new();
        let mut seen_skill_names: HashSet<String> = HashSet::new();

        let hermes_skills = self.tasks_workspace.read(cx).skills.clone();
        for sk in hermes_skills {
            let name = sk.name.trim().to_string();
            if name.is_empty() || !seen_skill_names.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let category = if sk.category.trim().is_empty() {
                "personal".to_string()
            } else {
                sk.category.trim().to_string()
            };
            personal_skills.push(MarketplacePersonalSkill {
                name,
                description: sk.description.trim().to_string(),
                category,
                enabled: sk.enabled,
            });
        }

        if let Some(ref rt) = rt_opt {
            for ag in &rt_agents {
                if let Ok(skills) = rt.skills().list_skills(&ag.id) {
                    for sk in skills {
                        let name = if !sk.name.trim().is_empty() {
                            sk.name.trim().to_string()
                        } else {
                            sk.slug.trim().to_string()
                        };
                        if name.is_empty() {
                            continue;
                        }
                        let name_key = name.to_ascii_lowercase();
                        let slug_key = sk.slug.trim().to_ascii_lowercase();
                        if seen_skill_names.contains(&name_key)
                            || (!slug_key.is_empty() && seen_skill_names.contains(&slug_key))
                        {
                            continue;
                        }
                        seen_skill_names.insert(name_key);
                        if !slug_key.is_empty() {
                            seen_skill_names.insert(slug_key);
                        }
                        personal_skills.push(MarketplacePersonalSkill {
                            name,
                            description: sk.description.trim().to_string(),
                            category: "local".to_string(),
                            enabled: sk.enabled,
                        });
                    }
                }
            }
        }

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.bots = bots;
            hub.marketplace.personal_skills = personal_skills;
            hcx.notify();
        });
    }

    pub fn open_marketplace_app_detail(&mut self, app_id: String, cx: &mut Context<Self>) {
        self.open_marketplace_tab(MarketplaceNavTab::Apps, cx);
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.stack = vec![
                MarketplaceRoute::Browse,
                MarketplaceRoute::AppDetail { app_id },
            ];
            hcx.notify();
        });
    }

    pub fn mark_connector_cards_resolved(
        &mut self,
        app_id: &str,
        note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let updated = self.stage.update(cx, |st, scx| {
            let n = st.resolve_connector_cards_for_app(
                app_id,
                bot_browser::AssistCardStatus::Completed,
                note,
            );
            if n > 0 {
                scx.notify();
            }
            n
        });
        if updated > 0 {
            self.persist_connector_cards_for_app(app_id, cx);
        }
    }

    pub fn handle_connector_card_quick_reauth(
        &mut self,
        _card_id: String,
        app_id: String,
        cx: &mut Context<Self>,
    ) {
        self.open_marketplace_app_detail(app_id.clone(), cx);
        if app_id.eq_ignore_ascii_case("connector:github") {
            self.handle_marketplace_start_github_connect(cx);
        } else if let Some(slug) = app_id.strip_prefix("plugin:") {
            let is_link = openbot_marketplace_catalog()
                .plugins
                .iter()
                .find(|p| p.slug == slug)
                .is_some_and(|p| p.auth_kind == "link");
            if is_link {
                self.handle_marketplace_start_oauth(slug.to_string(), None, cx);
            } else {
                self.handle_marketplace_probe_app(app_id, cx);
            }
        } else {
            self.handle_marketplace_probe_app(app_id, cx);
        }
    }

    pub fn maybe_spawn_startup_connector_health_probes(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        let to_probe: Vec<String> = self
            .content_hub
            .read(cx)
            .marketplace
            .server_connections
            .values()
            .filter(|c| {
                let is_connected = c.status.eq_ignore_ascii_case("connected");
                let is_recoverable_github = c.app_id.eq_ignore_ascii_case("connector:github")
                    && matches!(
                        c.status.to_ascii_lowercase().as_str(),
                        "needs_reauth" | "expired" | "error"
                    )
                    && c.metadata.get("refresh_token_revoked").map(String::as_str) != Some("true");
                (is_connected || is_recoverable_github)
                    && !c.transport.eq_ignore_ascii_case("stdio")
                    && !c.transport.eq_ignore_ascii_case("local_http")
                    && c.metadata.get("local_only").map(String::as_str) != Some("true")
                    && !self.bot_browser.startup_probed_connectors.contains(&c.app_id)
            })
            .take(8)
            .map(|c| c.app_id.clone())
            .collect();
        if to_probe.is_empty() {
            return;
        }
        for app_id in &to_probe {
            self.bot_browser
                .startup_probed_connectors
                .insert(app_id.clone());
        }
        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        cx.spawn(async move |weak, app| {
            let probed = runtime
                .spawn(async move {
                    let mut updates = Vec::new();
                    for app_id in to_probe {
                        if let Ok(resp) = client
                            .http_client
                            .probe_marketplace_connection(&token, &app_id)
                            .await
                        {
                            updates.push((resp.connection, resp.local_access_token));
                        }
                    }
                    updates
                })
                .await
                .unwrap_or_default();
            if !probed.is_empty() {
                let _ = weak.update(app, |shell, scx| {
                    for (conn, local_access_token) in &probed {
                        shell.sync_local_github_cli_auth_from_response(
                            conn,
                            local_access_token.as_deref(),
                        );
                    }
                    shell.content_hub.update(scx, |hub, hcx| {
                        for (conn, _) in probed {
                            hub.marketplace
                                .server_connections
                                .insert(conn.app_id.clone(), conn);
                        }
                        hcx.notify();
                    });
                    shell.sync_marketplace_connections_to_local_fabushi(scx);
                });
            }
        })
        .detach();
    }

    /// Starts a single deduplicated periodic background keep-alive sync loop for `connector:github`
    /// while the user is signed in. Uses wall-clock timestamps checked every 15 minutes so laptop
    /// sleep/wake cycles immediately resync rotated `ghu_*` tokens into both `server_connections`
    /// and local `~/.fabushi/tools/github/{token,gh/hosts.yml}` before the 8-hour TTL expires.
    pub fn ensure_github_periodic_keepalive_started(&mut self, cx: &mut Context<Self>) {
        if self.bot_browser.github_keepalive_running {
            return;
        }
        let has_session = self
            .session_sync
            .session_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_session {
            return;
        }
        let has_github_conn = self
            .content_hub
            .read(cx)
            .marketplace
            .server_connections
            .get("connector:github")
            .is_some_and(|c| !c.status.eq_ignore_ascii_case("disconnected"));
        if !has_github_conn {
            return;
        }

        self.bot_browser.github_keepalive_running = true;
        let my_gen = self.bot_browser.github_keepalive_generation;
        let runtime = Arc::clone(self.client.runtime());
        cx.spawn(async move |weak, app| {
            const CHECK_TICK_SECS: u64 = 15 * 60;
            const REFRESH_INTERVAL_MS: i64 = 3 * 3600 * 1000;
            let mut last_probe_wall_ms = Utc::now().timestamp_millis();

            loop {
                let sleep_res = runtime
                    .spawn(async move {
                        tokio::time::sleep(Duration::from_secs(CHECK_TICK_SECS)).await;
                    })
                    .await;
                if sleep_res.is_err() {
                    break;
                }

                let now_ms = Utc::now().timestamp_millis();
                if now_ms.saturating_sub(last_probe_wall_ms) < REFRESH_INTERVAL_MS {
                    let keep_going = weak
                        .update(app, |shell, _scx| {
                            shell.bot_browser.github_keepalive_generation == my_gen
                                && shell.bot_browser.github_keepalive_running
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                    continue;
                }

                let next_req: Option<(Arc<TelegramClient>, String)> = weak
                    .update(app, |shell, scx| {
                        if shell.bot_browser.github_keepalive_generation != my_gen
                            || !shell.bot_browser.github_keepalive_running
                        {
                            return Err(());
                        }
                        let token = shell
                            .session_sync
                            .session_token
                            .clone()
                            .filter(|s| !s.trim().is_empty());
                        let should_probe = shell
                            .content_hub
                            .read(scx)
                            .marketplace
                            .server_connections
                            .get("connector:github")
                            .is_some_and(|c| {
                                let connected = c.status.eq_ignore_ascii_case("connected");
                                let recoverable = matches!(
                                    c.status.to_ascii_lowercase().as_str(),
                                    "needs_reauth" | "expired" | "error"
                                ) && c
                                    .metadata
                                    .get("refresh_token_revoked")
                                    .map(String::as_str)
                                    != Some("true");
                                connected || recoverable
                            });
                        if let (Some(tok), true) = (token, should_probe) {
                            Ok(Some((Arc::clone(&shell.client), tok)))
                        } else {
                            Ok(None)
                        }
                    })
                    .unwrap_or(Err(()))
                    .ok()
                    .flatten();

                let still_alive = weak
                    .update(app, |shell, _scx| {
                        shell.bot_browser.github_keepalive_generation == my_gen
                            && shell.bot_browser.github_keepalive_running
                    })
                    .unwrap_or(false);
                if !still_alive {
                    break;
                }

                last_probe_wall_ms = now_ms;
                let Some((client, token)) = next_req else {
                    continue;
                };

                let probe_res = runtime
                    .spawn(async move {
                        client
                            .http_client
                            .probe_marketplace_connection(&token, "connector:github")
                            .await
                            .ok()
                    })
                    .await
                    .ok()
                    .flatten();

                if let Some(resp) = probe_res {
                    let _ = weak.update(app, |shell, scx| {
                        if shell.bot_browser.github_keepalive_generation != my_gen {
                            return;
                        }
                        shell.sync_local_github_cli_auth_from_response(
                            &resp.connection,
                            resp.local_access_token.as_deref(),
                        );
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace
                                .server_connections
                                .insert(resp.connection.app_id.clone(), resp.connection);
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(scx);
                    });
                }
            }
        })
        .detach();
    }

    pub fn open_marketplace_tab(&mut self, tab: MarketplaceNavTab, cx: &mut Context<Self>) {
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);
        self.active_panel = ActiveWorkspacePanel::ContentHub(ContentHubSection::Marketplace);
        self.content_hub.update(cx, |hub, hcx| {
            hub.set_section(ContentHubSection::Marketplace);
            hub.marketplace.active_tab = tab;
            hub.marketplace.stack = vec![MarketplaceRoute::Browse];
            hcx.notify();
        });
        self.sync_apple_sidebar_to_active_panel(cx);
        self.sync_marketplace_bots_and_skills(cx);
        if matches!(
            tab,
            MarketplaceNavTab::Plugins | MarketplaceNavTab::Apps | MarketplaceNavTab::MiniApps
        ) {
            self.sync_fapp_contributions(cx);
            self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
        }
        self.refresh_marketplace_from_server(cx);
        cx.notify();
    }

    pub fn refresh_marketplace_from_server(&mut self, cx: &mut Context<Self>) {
        // Always hydrate local persisted custom MCP servers & local connections immediately.
        self.sync_marketplace_connections_to_local_fabushi(cx);

        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.server_sync_loading = true;
            hcx.notify();
        });
        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        let hub_entity = self.content_hub.clone();
        cx.spawn(async move |weak, app| {
            let fetched = runtime
                .spawn(async move {
                    let (cat, cfg) = tokio::join!(
                        client.http_client.get_marketplace_catalog(&token),
                        client.http_client.get_marketplace_oauth_config(&token),
                    );
                    (cat.ok(), cfg.ok())
                })
                .await
                .ok();
            let (catalog_res, oauth_cfg_res) = fetched.unwrap_or((None, None));
            let _ = weak.update(app, |shell, scx| {
                hub_entity.update(scx, |hub, hcx| {
                    hub.marketplace.server_sync_loading = false;
                    if let Some(oauth_cfg) = oauth_cfg_res {
                        hub.marketplace.oauth_config = Some(oauth_cfg);
                    }
                    if let Some(resp) = catalog_res {
                        hub.marketplace.server_connections.clear();
                        for conn in resp.connections {
                            hub.marketplace
                                .server_connections
                                .insert(conn.app_id.clone(), conn);
                        }
                        hub.marketplace.published_custom_apps = resp
                            .apps
                            .iter()
                            .filter(|a| {
                                a.kind == "custom_published"
                                    || a.app_id.starts_with("published:")
                            })
                            .cloned()
                            .collect();
                        hub.marketplace.live_app_install_counts.clear();
                        for a in &resp.apps {
                            hub.marketplace
                                .live_app_install_counts
                                .insert(a.app_id.clone(), a.install_count);
                        }
                        hub.marketplace.live_agent_install_counts.clear();
                        for ag in &resp.agents {
                            hub.marketplace
                                .live_agent_install_counts
                                .insert(ag.slug.clone(), ag.install_count);
                        }
                        hub.marketplace.live_skill_install_counts.clear();
                        for sk in &resp.skills {
                            hub.marketplace
                                .live_skill_install_counts
                                .insert(sk.slug.clone(), sk.install_count);
                        }
                        hub.marketplace.server_synced = true;
                        hub.marketplace.server_total_apps = resp.total_apps;
                    }
                    hcx.notify();
                });
                shell.sync_marketplace_connections_to_local_fabushi(scx);
                shell.maybe_spawn_startup_connector_health_probes(scx);
                shell.ensure_github_periodic_keepalive_started(scx);
            });
        })
        .detach();
    }

    pub fn sync_marketplace_runtime_state(&mut self, cx: &mut Context<Self>) {
        self.sync_marketplace_connections_to_local_fabushi(cx);
    }

    pub fn handle_marketplace_connect_plugin(
        &mut self,
        slug: String,
        auth_values: BTreeMap<String, String>,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin) = openbot_marketplace_catalog()
            .plugins
            .iter()
            .find(|p| p.slug == slug)
        else {
            self.show_non_chat_toast(format!("Unknown plugin: {slug}"), 2400, cx);
            return;
        };
        let app_id = plugin.id.clone();
        let name = plugin.name.clone();
        let transport = plugin.transport.to_ascii_lowercase();
        let endpoint = override_url
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| plugin.url.clone());

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = Some(app_id.clone());
            hub.marketplace.error_banner = None;
            hcx.notify();
        });

        // Path 1: Local STDIO MCP plugin (`obsidian`, `airtable`, `firecrawl`, `brave-search`, `resend`, `hubspot`, `paper`, `apple-apps`)
        if transport == "stdio" {
            let stdio_cfg = match build_stdio_config_for_plugin(plugin, &auth_values) {
                Ok(c) => c,
                Err(err) => {
                    self.finish_marketplace_connect_error(&app_id, err, cx);
                    return;
                }
            };
            let stdio_pool = self.ensure_fabushi_harness().stdio_mcp_pool();
            let runtime = Arc::clone(self.client.runtime());
            let rt_opt = self.ensure_native_openbot_runtime();
            let token_opt = self
                .session_sync
                .session_token
                .clone()
                .filter(|s| !s.trim().is_empty());
            let client = Arc::clone(&self.client);
            let server_id = format!("desktop_mkt_{}", app_id.replace(':', "_"));
            let cmd_display = plugin.command.clone().unwrap_or_default();
            let args_clone = plugin.args.clone();
            cx.spawn(async move |weak, app| {
                let probe_res = runtime
                    .spawn(async move {
                        let tools = probe_stdio_mcp_tools(&stdio_pool, &server_id, &stdio_cfg)
                            .await
                            .map_err(|e| redact_sensitive_text(&e.to_string()))?;
                        let proto_tools = to_proto_tools(&tools);
                        let now_ms = Utc::now().timestamp_millis();
                        let mut meta = BTreeMap::new();
                        meta.insert("local_only".to_string(), "true".to_string());
                        meta.insert("local_verified".to_string(), "true".to_string());
                        if let Ok(encoded_args) = serde_json::to_string(&args_clone) {
                            meta.insert("stdio_args_json".to_string(), encoded_args);
                        }
                        if let Some(ref rt) = rt_opt {
                            if let Ok(env_json) = serde_json::to_string(&auth_values) {
                                let _ = rt.save_local_connector_secret(
                                    &local_stdio_env_key_for_app(&app_id),
                                    &env_json,
                                );
                            }
                        }
                        let mut dto = MarketplaceConnectionDto {
                            app_id: app_id.clone(),
                            kind: "plugin".to_string(),
                            name: name.clone(),
                            status: "connected".to_string(),
                            account_label: Some(format!("STDIO · {cmd_display}")),
                            endpoint: Some(cmd_display.clone()),
                            transport: "stdio".to_string(),
                            mcp_server_id: Some(server_id.clone()),
                            discovered_tools: proto_tools.clone(),
                            last_error: None,
                            metadata: meta.clone(),
                            connected_at_ms: now_ms,
                            verified_at_ms: Some(now_ms),
                        };
                        if let Some(ref rt) = rt_opt {
                            let _ = rt.upsert_local_connection(dto.clone());
                        }
                        let mut install_count = 0u64;
                        if let Some(token) = token_opt {
                            let req = ConnectMarketplaceAppRequest {
                                app_id: app_id.clone(),
                                slug: Some(slug.clone()),
                                kind: Some("plugin".to_string()),
                                name: Some(name.clone()),
                                account_label: dto.account_label.clone(),
                                credential: None,
                                refresh_token: None,
                                expires_in_secs: None,
                                refresh_token_expires_in_secs: None,
                                auth_values: BTreeMap::new(),
                                override_url: None,
                                transport: Some("stdio".to_string()),
                                command: Some(cmd_display),
                                args: args_clone,
                                headers: Vec::new(),
                                metadata: meta,
                                verify_live: false,
                                local_discovered_tools: proto_tools,
                                ..Default::default()
                            };
                            if let Ok(resp) =
                                client.http_client.connect_marketplace_app(&token, &req).await
                            {
                                dto = resp.connection;
                                install_count = resp.install_count;
                            }
                        }
                        Ok::<(MarketplaceConnectionDto, u64), String>((dto, install_count))
                    })
                    .await
                    .map_err(|e| format!("STDIO probe task failed: {e}"))
                    .and_then(|r| r);
                let _ = weak.update(app, |shell, scx| match probe_res {
                    Ok((dto, install_count)) => {
                        shell.finish_marketplace_connect_ok(dto, install_count, scx);
                    }
                    Err(err) => {
                        shell.finish_marketplace_connect_error(&plugin.id, err, scx);
                    }
                });
            })
            .detach();
            return;
        }

        // Path 2: Local loopback HTTP MCP plugin (e.g. Figma `http://127.0.0.1:3845/mcp`)
        let is_local_http = plugin.auth_kind == "local"
            || endpoint.as_deref().is_some_and(is_loopback_url_str);
        if is_local_http {
            let Some(target_url) = endpoint.clone().filter(|u| !u.is_empty()) else {
                self.finish_marketplace_connect_error(
                    &app_id,
                    "Local HTTP MCP endpoint URL is required.".to_string(),
                    cx,
                );
                return;
            };
            let headers = build_headers_for_plugin(plugin, &auth_values);
            let runtime = Arc::clone(self.client.runtime());
            let rt_opt = self.ensure_native_openbot_runtime();
            let token_opt = self
                .session_sync
                .session_token
                .clone()
                .filter(|s| !s.trim().is_empty());
            let client = Arc::clone(&self.client);
            cx.spawn(async move |weak, app| {
                let res = runtime
                    .spawn(async move {
                        let http = build_desktop_http_client(true);
                        let probe = probe_http_mcp_server(&http, &name, &target_url, &headers).await;
                        if probe.status != "ready" {
                            return Err(probe.error.unwrap_or_else(|| {
                                format!(
                                    "Could not connect to local MCP server at `{target_url}` (status: {}). Ensure the desktop app is open and MCP server is enabled.",
                                    probe.status
                                )
                            }));
                        }
                        let proto_tools = to_proto_tools(&probe.tools);
                        let now_ms = Utc::now().timestamp_millis();
                        let server_id = format!("desktop_mkt_{}", app_id.replace(':', "_"));
                        let mut meta = BTreeMap::new();
                        meta.insert("local_only".to_string(), "true".to_string());
                        meta.insert("local_verified".to_string(), "true".to_string());
                        if let Some(ref rt) = rt_opt {
                            if let Ok(hdr_json) = serde_json::to_string(&headers) {
                                let _ = rt.save_local_connector_secret(
                                    &local_headers_key_for_app(&app_id),
                                    &hdr_json,
                                );
                            }
                        }
                        let mut dto = MarketplaceConnectionDto {
                            app_id: app_id.clone(),
                            kind: "plugin".to_string(),
                            name: name.clone(),
                            status: "connected".to_string(),
                            account_label: Some(target_url.clone()),
                            endpoint: Some(target_url.clone()),
                            transport: "local_http".to_string(),
                            mcp_server_id: Some(server_id),
                            discovered_tools: proto_tools.clone(),
                            last_error: None,
                            metadata: meta.clone(),
                            connected_at_ms: now_ms,
                            verified_at_ms: Some(now_ms),
                        };
                        if let Some(ref rt) = rt_opt {
                            let _ = rt.upsert_local_connection(dto.clone());
                        }
                        let mut install_count = 0u64;
                        if let Some(token) = token_opt {
                            let req = ConnectMarketplaceAppRequest {
                                app_id: app_id.clone(),
                                slug: Some(slug.clone()),
                                kind: Some("plugin".to_string()),
                                name: Some(name.clone()),
                                account_label: Some(target_url.clone()),
                                credential: None,
                                refresh_token: None,
                                expires_in_secs: None,
                                refresh_token_expires_in_secs: None,
                                auth_values: BTreeMap::new(),
                                override_url: Some(target_url),
                                transport: Some("local_http".to_string()),
                                command: None,
                                args: Vec::new(),
                                headers: Vec::new(),
                                metadata: meta,
                                verify_live: false,
                                local_discovered_tools: proto_tools,
                                ..Default::default()
                            };
                            if let Ok(resp) =
                                client.http_client.connect_marketplace_app(&token, &req).await
                            {
                                dto = resp.connection;
                                install_count = resp.install_count;
                            }
                        }
                        Ok::<(MarketplaceConnectionDto, u64), String>((dto, install_count))
                    })
                    .await
                    .map_err(|e| format!("Local HTTP probe task failed: {e}"))
                    .and_then(|r| r);
                let _ = weak.update(app, |shell, scx| match res {
                    Ok((dto, install_count)) => {
                        shell.finish_marketplace_connect_ok(dto, install_count, scx);
                    }
                    Err(err) => {
                        shell.finish_marketplace_connect_error(&plugin.id, err, scx);
                    }
                });
            })
            .detach();
            return;
        }

        // Path 3: Remote HTTP MCP plugin (`open`, `key`, or `link` with manual `oauth_token`)
        let credential = auth_values
            .get("oauth_token")
            .or_else(|| auth_values.get("token"))
            .cloned();
        let req = ConnectMarketplaceAppRequest {
            app_id: app_id.clone(),
            slug: Some(slug.clone()),
            kind: Some("plugin".to_string()),
            name: Some(name),
            account_label: None,
            credential,
            refresh_token: None,
            expires_in_secs: None,
            refresh_token_expires_in_secs: None,
            auth_values,
            override_url: endpoint,
            transport: Some("http".to_string()),
            command: None,
            args: Vec::new(),
            headers: Vec::new(),
            metadata: BTreeMap::new(),
            verify_live: true,
            local_discovered_tools: Vec::new(),
            ..Default::default()
        };
        self.execute_live_server_connect(req, Some(slug), override_url, cx);
    }

    pub fn handle_marketplace_connect_published(
        &mut self,
        app_id: String,
        auth_values: BTreeMap<String, String>,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let listing = self
            .content_hub
            .read(cx)
            .marketplace
            .published_custom_apps
            .iter()
            .find(|a| a.app_id == app_id)
            .cloned();
        let name = listing
            .as_ref()
            .map(|l| l.name.clone())
            .unwrap_or_else(|| app_id.clone());
        let endpoint = override_url
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| listing.as_ref().and_then(|l| l.url.clone()));
        let credential = auth_values
            .get("oauth_token")
            .or_else(|| auth_values.get("token"))
            .cloned();
        let req = ConnectMarketplaceAppRequest {
            app_id: app_id.clone(),
            slug: listing.as_ref().map(|l| l.slug.clone()),
            kind: Some("plugin".to_string()),
            name: Some(name),
            account_label: None,
            credential,
            refresh_token: None,
            expires_in_secs: None,
            refresh_token_expires_in_secs: None,
            auth_values,
            override_url: endpoint,
            transport: listing.as_ref().map(|l| l.transport.clone()),
            command: listing.as_ref().and_then(|l| l.command.clone()),
            args: listing.as_ref().map(|l| l.args.clone()).unwrap_or_default(),
            headers: Vec::new(),
            metadata: BTreeMap::new(),
            verify_live: true,
            local_discovered_tools: Vec::new(),
            ..Default::default()
        };
        self.execute_live_server_connect(req, None, override_url, cx);
    }

    pub fn handle_marketplace_start_oauth(
        &mut self,
        slug: String,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let plugin = openbot_marketplace_catalog()
            .plugins
            .iter()
            .find(|p| p.slug == slug);
        let (app_id, name, brand_hex, default_url) = if let Some(p) = plugin {
            (
                p.id.clone(),
                p.name.clone(),
                p.brand_hex.clone(),
                p.url.clone(),
            )
        } else {
            let published = self
                .content_hub
                .read(cx)
                .marketplace
                .published_custom_apps
                .iter()
                .find(|a| a.slug == slug || a.app_id == slug)
                .cloned();
            match published {
                Some(a) => (a.app_id, a.name, a.brand_hex, a.url),
                None => {
                    self.show_non_chat_toast(format!("Unknown MCP app: {slug}"), 2400, cx);
                    return;
                }
            }
        };

        let Some(mcp_url) = override_url
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or(default_url)
        else {
            self.show_non_chat_toast(
                format!("MCP app `{name}` is missing its HTTP endpoint URL."),
                2600,
                cx,
            );
            return;
        };

        let cimd_url = self
            .content_hub
            .read(cx)
            .marketplace
            .oauth_config
            .as_ref()
            .and_then(|c| c.mcp_client_metadata_url.clone());

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let (manual_tx, manual_rx) = tokio::sync::oneshot::channel::<String>();
        self.content_hub_state.set_marketplace_oauth_cancel(cancel_tx);
        self.content_hub_state
            .set_marketplace_oauth_manual_cb(manual_tx);

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = Some(app_id.clone());
            hub.marketplace.wizard_primary.clear();
            hub.marketplace.wizard_callback.clear();
            hub.marketplace.wizard_modal = Some(ConnectorWizardModal::McpOAuthSignIn {
                app_id: app_id.clone(),
                slug: slug.clone(),
                name: name.clone(),
                brand_hex,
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

        let runtime = Arc::clone(self.client.runtime());
        let (auth_url_tx, mut auth_url_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let app_id_url = app_id.clone();
        cx.spawn(async move |weak, app| {
            while let Some(url) = auth_url_rx.recv().await {
                let _ = open_external_url_in_system_browser(&url);
                let app_id_cmp = app_id_url.clone();
                let _ = weak.update(app, |shell, scx| {
                    shell.content_hub.update(scx, |hub, hcx| {
                        if let Some(ConnectorWizardModal::McpOAuthSignIn {
                            app_id,
                            phase,
                            authorize_url,
                            ..
                        }) = &mut hub.marketplace.wizard_modal
                        {
                            if *app_id == app_id_cmp {
                                *phase = McpOAuthPhase::WaitingBrowser;
                                *authorize_url = Some(url);
                                hcx.notify();
                            }
                        }
                    });
                });
            }
        })
        .detach();

        let app_id_flow = app_id.clone();
        let name_flow = name.clone();
        let mcp_url_flow = mcp_url.clone();
        cx.spawn(async move |weak, app| {
            let flow_res = runtime
                .spawn(async move {
                    run_mcp_oauth_browser_flow(
                        &name_flow,
                        &mcp_url_flow,
                        cimd_url.as_deref(),
                        cancel_rx,
                        manual_rx,
                        |auth_url| {
                            let _ = auth_url_tx.send(auth_url);
                        },
                    )
                    .await
                })
                .await
                .map_err(|e| format!("MCP OAuth task failed: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, scx| match flow_res {
                Ok(Some(outcome)) => {
                    shell.content_hub.update(scx, |hub, hcx| {
                        if let Some(ConnectorWizardModal::McpOAuthSignIn {
                            app_id, phase, ..
                        }) = &mut hub.marketplace.wizard_modal
                        {
                            if *app_id == app_id_flow {
                                *phase = McpOAuthPhase::VerifyingTools;
                                hcx.notify();
                            }
                        }
                    });
                    let mut auth_values = BTreeMap::new();
                    auth_values.insert("oauth_token".to_string(), outcome.access_token.clone());
                    if let Some(ref sec) = outcome.client_secret {
                        auth_values.insert("__oauth_client_secret".to_string(), sec.clone());
                    }
                    let mut metadata = BTreeMap::new();
                    metadata.insert("oauth_token_endpoint".to_string(), outcome.token_endpoint);
                    metadata.insert("oauth_client_id".to_string(), outcome.client_id);
                    if let Some(res) = outcome.resource {
                        metadata.insert("oauth_resource".to_string(), res);
                    }
                    let req = ConnectMarketplaceAppRequest {
                        app_id: app_id_flow,
                        slug: Some(slug),
                        kind: Some("plugin".to_string()),
                        name: Some(name),
                        account_label: None,
                        credential: Some(outcome.access_token),
                        refresh_token: outcome.refresh_token,
                        expires_in_secs: None,
                        refresh_token_expires_in_secs: None,
                        auth_values,
                        override_url: Some(mcp_url),
                        transport: Some("http".to_string()),
                        command: None,
                        args: Vec::new(),
                        headers: Vec::new(),
                        metadata,
                        verify_live: true,
                        local_discovered_tools: Vec::new(),
                        ..Default::default()
                    };
                    shell.execute_live_server_connect(req, None, None, scx);
                }
                Ok(None) => {
                    // Server is actually public/open — verify live directly without token.
                    let req = ConnectMarketplaceAppRequest {
                        app_id: app_id_flow,
                        slug: Some(slug),
                        kind: Some("plugin".to_string()),
                        name: Some(name),
                        account_label: None,
                        credential: None,
                        refresh_token: None,
                        expires_in_secs: None,
                        refresh_token_expires_in_secs: None,
                        auth_values: BTreeMap::new(),
                        override_url: Some(mcp_url),
                        transport: Some("http".to_string()),
                        command: None,
                        args: Vec::new(),
                        headers: Vec::new(),
                        metadata: BTreeMap::new(),
                        verify_live: true,
                        local_discovered_tools: Vec::new(),
                        ..Default::default()
                    };
                    shell.execute_live_server_connect(req, None, None, scx);
                }
                Err(err) => {
                    shell.finish_marketplace_connect_error(&app_id_flow, err, scx);
                }
            });
        })
        .detach();
    }

    pub fn handle_marketplace_connect_native(
        &mut self,
        connector_id: String,
        account_label: Option<String>,
        credential: Option<String>,
        mut metadata: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let (app_id, cid) = canonical_native_app_id(&connector_id);
        let display_name = openbot_marketplace_catalog()
            .connectors
            .iter()
            .find(|c| c.connector_id.eq_ignore_ascii_case(&cid))
            .map(|c| c.name.clone())
            .unwrap_or_else(|| cid.clone());
        metadata.insert("connector_id".to_string(), cid.clone());

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = Some(app_id.clone());
            hub.marketplace.error_banner = None;
            hcx.notify();
        });

        // Local Vault CLI connectors (`onepassword`, `bitwarden`, `protonpass`) MUST probe the real local CLI!
        if is_vault_cli_connector(&cid) {
            let runtime = Arc::clone(self.client.runtime());
            let rt_opt = self.ensure_native_openbot_runtime();
            let token_opt = self
                .session_sync
                .session_token
                .clone()
                .filter(|s| !s.trim().is_empty());
            let client = Arc::clone(&self.client);
            let app_id_clone = app_id.clone();
            let cid_clone = cid.clone();
            cx.spawn(async move |weak, app| {
                let res = runtime
                    .spawn(async move {
                        let status =
                            probe_local_vault_cli(&cid_clone, credential.as_deref()).await;
                        if !status.authenticated {
                            return Err((
                                status.clone(),
                                status.detail.unwrap_or_else(|| {
                                    format!(
                                        "`{}` is not authenticated on this machine.",
                                        status.binary
                                    )
                                }),
                            ));
                        }
                        if let Some(ref rt) = rt_opt {
                            if let Some(ref cred) = credential {
                                let _ = rt.save_local_connector_secret(
                                    &local_secret_key_for_app(&app_id_clone),
                                    cred,
                                );
                            }
                        }
                        let tools = to_proto_tools(&vault_cli_tool_schemas(&cid_clone));
                        let now_ms = Utc::now().timestamp_millis();
                        let label = account_label
                            .or_else(|| status.account_summary.clone())
                            .or_else(|| Some(display_name.clone()));
                        let server_id = format!("desktop_mkt_{}", app_id_clone.replace(':', "_"));
                        metadata.insert("local_only".to_string(), "true".to_string());
                        metadata.insert("local_verified".to_string(), "true".to_string());
                        let mut dto = MarketplaceConnectionDto {
                            app_id: app_id_clone.clone(),
                            kind: "connector".to_string(),
                            name: display_name.clone(),
                            status: "connected".to_string(),
                            account_label: label.clone(),
                            endpoint: Some(format!("cli://{cid_clone}")),
                            transport: "stdio".to_string(),
                            mcp_server_id: Some(server_id),
                            discovered_tools: tools.clone(),
                            last_error: None,
                            metadata: metadata.clone(),
                            connected_at_ms: now_ms,
                            verified_at_ms: Some(now_ms),
                        };
                        if let Some(ref rt) = rt_opt {
                            let _ = rt.upsert_local_connection(dto.clone());
                        }
                        let mut install_count = 0u64;
                        if let Some(token) = token_opt {
                            let req = ConnectMarketplaceAppRequest {
                                app_id: app_id_clone.clone(),
                                slug: Some(cid_clone.clone()),
                                kind: Some("connector".to_string()),
                                name: Some(display_name),
                                account_label: label,
                                credential: None,
                                refresh_token: None,
                                expires_in_secs: None,
                                refresh_token_expires_in_secs: None,
                                auth_values: BTreeMap::new(),
                                override_url: None,
                                transport: Some("stdio".to_string()),
                                command: Some(status.binary.clone()),
                                args: Vec::new(),
                                headers: Vec::new(),
                                metadata,
                                verify_live: false,
                                local_discovered_tools: tools,
                                ..Default::default()
                            };
                            if let Ok(resp) =
                                client.http_client.connect_marketplace_app(&token, &req).await
                            {
                                dto = resp.connection;
                                install_count = resp.install_count;
                            }
                        }
                        Ok((status, dto, install_count))
                    })
                    .await
                    .unwrap_or_else(|e| {
                        Err((
                            fabushi_harness::marketplace::VaultCliProbeStatus {
                                connector_id: cid.clone(),
                                binary: String::new(),
                                installed: false,
                                version: None,
                                authenticated: false,
                                account_summary: None,
                                detail: Some(e.to_string()),
                            },
                            format!("Vault CLI check failed: {e}"),
                        ))
                    });
                let _ = weak.update(app, |shell, scx| match res {
                    Ok((probe, dto, install_count)) => {
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace.vault_probes.insert(cid.clone(), probe);
                            hcx.notify();
                        });
                        shell.finish_marketplace_connect_ok(dto, install_count, scx);
                    }
                    Err((probe, err)) => {
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace.vault_probes.insert(cid.clone(), probe.clone());
                            if let Some(ConnectorWizardModal::VaultCli {
                                probe: modal_probe,
                                ..
                            }) = &mut hub.marketplace.wizard_modal
                            {
                                *modal_probe = Some(probe);
                            }
                            hcx.notify();
                        });
                        shell.finish_marketplace_connect_error(&app_id, err, scx);
                    }
                });
            })
            .detach();
            return;
        }

        // Cloud native connectors (`github`, `slack`, `discord`, `telegram`, `whatsapp`, `x`) — ALWAYS verify_live: true!
        let req = ConnectMarketplaceAppRequest {
            app_id,
            slug: Some(cid),
            kind: Some("connector".to_string()),
            name: Some(display_name),
            account_label,
            credential,
            refresh_token: None,
            expires_in_secs: None,
            refresh_token_expires_in_secs: None,
            auth_values: BTreeMap::new(),
            override_url: None,
            transport: Some("http".to_string()),
            command: None,
            args: Vec::new(),
            headers: Vec::new(),
            metadata,
            verify_live: true,
            local_discovered_tools: Vec::new(),
            ..Default::default()
        };
        self.execute_live_server_connect(req, None, None, cx);
    }

    pub fn handle_marketplace_probe_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.probing_app_id = Some(app_id.clone());
            hcx.notify();
        });

        let existing = self
            .content_hub
            .read(cx)
            .marketplace
            .server_connections
            .get(&app_id)
            .cloned()
            .or_else(|| {
                self.ensure_native_openbot_runtime().and_then(|rt| {
                    rt.list_local_connections()
                        .into_iter()
                        .find(|c| c.app_id == app_id)
                })
            });
        let (_, cid) = canonical_native_app_id(&app_id);

        // Local Vault CLI probe
        if app_id.starts_with("connector:") && is_vault_cli_connector(&cid) {
            self.handle_marketplace_probe_vault_cli(cid, cx);
            self.content_hub.update(cx, |hub, hcx| {
                hub.marketplace.probing_app_id = None;
                hcx.notify();
            });
            return;
        }

        // Local STDIO or Local HTTP (`local_http` / Figma) live probe
        if let Some(ref conn) = existing {
            let is_local_stdio = !conn.kind.eq_ignore_ascii_case("connector")
                && conn.transport.eq_ignore_ascii_case("stdio");
            if is_local_stdio {
                let rt_opt = self.ensure_native_openbot_runtime();
                let stdio_pool = self.ensure_fabushi_harness().stdio_mcp_pool();
                let runtime = Arc::clone(self.client.runtime());
                let conn_clone = conn.clone();
                let server_id = conn
                    .mcp_server_id
                    .clone()
                    .unwrap_or_else(|| format!("desktop_mkt_{}", app_id.replace(':', "_")));
                cx.spawn(async move |weak, app| {
                    let res = runtime
                        .spawn(async move {
                            let mut updated = conn_clone.clone();
                            match build_local_stdio_cfg_from_connection(&conn_clone, rt_opt.as_ref()) {
                                Some(cfg) => {
                                    match probe_stdio_mcp_tools(&stdio_pool, &server_id, &cfg).await {
                                        Ok(tools) => {
                                            updated.status = "connected".to_string();
                                            updated.discovered_tools = to_proto_tools(&tools);
                                            updated.last_error = None;
                                            updated.verified_at_ms =
                                                Some(Utc::now().timestamp_millis());
                                        }
                                        Err(err) => {
                                            updated.status = "error".to_string();
                                            updated.last_error =
                                                Some(redact_sensitive_text(&err.to_string()));
                                        }
                                    }
                                }
                                None => {
                                    updated.status = "error".to_string();
                                    updated.last_error = Some(
                                        "Local STDIO executable or required credentials missing — reconnect this plugin.".to_string(),
                                    );
                                }
                            }
                            if let Some(ref rt) = rt_opt {
                                let _ = rt.upsert_local_connection(updated.clone());
                            }
                            updated
                        })
                        .await;
                    let _ = weak.update(app, |shell, scx| {
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace.probing_app_id = None;
                            if let Ok(ref dto) = res {
                                hub.marketplace
                                    .server_connections
                                    .insert(dto.app_id.clone(), dto.clone());
                            }
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(scx);
                        match res {
                            Ok(dto) if dto.status == "connected" => {
                                shell.show_non_chat_toast(
                                    format!(
                                        "{}: {} STDIO tools ready",
                                        dto.name,
                                        dto.discovered_tools.len()
                                    ),
                                    2200,
                                    scx,
                                );
                            }
                            Ok(dto) => {
                                shell.show_non_chat_toast(
                                    dto.last_error
                                        .unwrap_or_else(|| format!("{} STDIO probe failed", dto.name)),
                                    3200,
                                    scx,
                                );
                            }
                            Err(e) => {
                                shell.show_non_chat_toast(
                                    format!("STDIO probe failed: {e}"),
                                    3000,
                                    scx,
                                );
                            }
                        }
                    });
                })
                .detach();
                return;
            }

            let is_local_http = conn.transport.eq_ignore_ascii_case("local_http")
                || conn.metadata.get("local_only").map(String::as_str) == Some("true")
                || conn.endpoint.as_deref().is_some_and(is_loopback_url_str);
            if is_local_http {
                if let Some(ep) = conn.endpoint.clone() {
                    let runtime = Arc::clone(self.client.runtime());
                    let rt_opt = self.ensure_native_openbot_runtime();
                    let name = conn.name.clone();
                    let conn_clone = conn.clone();
                    let app_id_done = app_id.clone();
                    cx.spawn(async move |weak, app| {
                        let res = runtime
                            .spawn(async move {
                                let http = build_desktop_http_client(true);
                                let hdrs = rt_opt
                                    .as_ref()
                                    .and_then(|rt| {
                                        rt.get_local_connector_secret(&local_headers_key_for_app(
                                            &app_id_done,
                                        ))
                                    })
                                    .and_then(|s| serde_json::from_str::<Vec<McpKeyValue>>(&s).ok())
                                    .unwrap_or_default();
                                let probe = probe_http_mcp_server(&http, &name, &ep, &hdrs).await;
                                let mut updated = conn_clone;
                                if probe.status == "ready" {
                                    updated.status = "connected".to_string();
                                    updated.discovered_tools = to_proto_tools(&probe.tools);
                                    updated.last_error = None;
                                    updated.verified_at_ms = Some(Utc::now().timestamp_millis());
                                } else {
                                    updated.status = "error".to_string();
                                    updated.last_error = probe.error.or_else(|| {
                                        Some(format!("Local endpoint `{ep}` unreachable."))
                                    });
                                }
                                if let Some(ref rt) = rt_opt {
                                    let _ = rt.upsert_local_connection(updated.clone());
                                }
                                updated
                            })
                            .await;
                        let _ = weak.update(app, |shell, scx| {
                            shell.content_hub.update(scx, |hub, hcx| {
                                hub.marketplace.probing_app_id = None;
                                if let Ok(ref dto) = res {
                                    hub.marketplace
                                        .server_connections
                                        .insert(dto.app_id.clone(), dto.clone());
                                }
                                hcx.notify();
                            });
                            shell.sync_marketplace_connections_to_local_fabushi(scx);
                            match res {
                                Ok(dto) if dto.status == "connected" => {
                                    shell.show_non_chat_toast(
                                        format!(
                                            "{}: {} tools ready",
                                            dto.name,
                                            dto.discovered_tools.len()
                                        ),
                                        2200,
                                        scx,
                                    );
                                }
                                Ok(dto) => {
                                    shell.show_non_chat_toast(
                                        dto.last_error
                                            .unwrap_or_else(|| format!("{} probe failed", dto.name)),
                                        3200,
                                        scx,
                                    );
                                }
                                Err(e) => {
                                    shell.show_non_chat_toast(format!("Probe failed: {e}"), 3000, scx);
                                }
                            }
                        });
                    })
                    .detach();
                    return;
                }
            }
        }

        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            self.content_hub.update(cx, |hub, hcx| {
                hub.marketplace.probing_app_id = None;
                hcx.notify();
            });
            self.show_non_chat_toast(
                tr_str(
                    self.active_lang_id(),
                    "请先登录 Fabushi 账号后再检测云端连接器",
                    "Sign in to probe cloud connectors",
                ),
                2400,
                cx,
            );
            return;
        };

        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        let app_id_req = app_id.clone();
        cx.spawn(async move |weak, app| {
            let res = runtime
                .spawn(async move {
                    client
                        .http_client
                        .probe_marketplace_connection(&token, &app_id_req)
                        .await
                        .map_err(|e| format_http_err(&e))
                })
                .await
                .map_err(|e| format!("Probe task failed: {e}"))
                .and_then(|r| r);
            let _ = weak.update(app, |shell, scx| {
                shell.content_hub.update(scx, |hub, hcx| {
                    hub.marketplace.probing_app_id = None;
                    hcx.notify();
                });
                match res {
                    Ok(resp) => {
                        let ok = resp.connection.status.eq_ignore_ascii_case("connected");
                        shell.sync_local_github_cli_auth_from_response(
                            &resp.connection,
                            resp.local_access_token.as_deref(),
                        );
                        let msg = if ok {
                            format!(
                                "{} · {} tools verified",
                                resp.connection.name,
                                resp.connection.discovered_tools.len()
                            )
                        } else {
                            resp.connection
                                .last_error
                                .clone()
                                .unwrap_or_else(|| {
                                    format!(
                                        "{} status: {}",
                                        resp.connection.name, resp.connection.status
                                    )
                                })
                        };
                        let probed_app_id = resp.connection.app_id.clone();
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace
                                .server_connections
                                .insert(probed_app_id.clone(), resp.connection.clone());
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(scx);
                        if ok {
                            if probed_app_id.eq_ignore_ascii_case("connector:github") {
                                shell.ensure_github_periodic_keepalive_started(scx);
                            }
                            shell.mark_connector_cards_resolved(
                                &probed_app_id,
                                Some(msg.clone()),
                                scx,
                            );
                        }
                        shell.show_non_chat_toast(msg, 2600, scx);
                    }
                    Err(msg) => {
                        shell.refresh_marketplace_from_server(scx);
                        shell.show_non_chat_toast(msg, 3200, scx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn handle_marketplace_disconnect_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        if app_id.eq_ignore_ascii_case("connector:github") {
            self.clear_local_github_cli_auth();
        }
        if let Some(rt) = self.ensure_native_openbot_runtime() {
            let _ = rt.remove_local_connection(&app_id);
            let _ = rt.remove_local_connector_secret(&local_secret_key_for_app(&app_id));
            let _ = rt.remove_local_connector_secret(&local_headers_key_for_app(&app_id));
            let _ = rt.remove_local_connector_secret(&local_stdio_env_key_for_app(&app_id));
        }
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.server_connections.remove(&app_id);
            hub.marketplace
                .connected_apps
                .retain(|a| a.app_id != app_id);
            hcx.notify();
        });
        self.sync_marketplace_connections_to_local_fabushi(cx);

        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        cx.spawn(async move |weak, app| {
            let _ = runtime
                .spawn(async move {
                    client
                        .http_client
                        .disconnect_marketplace_app(&token, &app_id)
                        .await
                })
                .await;
            let _ = weak.update(app, |shell, scx| {
                shell.refresh_marketplace_from_server(scx);
            });
        })
        .detach();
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
        let clean_name = name.trim().to_string();
        if clean_name.is_empty() {
            self.content_hub.update(cx, |hub, hcx| {
                hub.marketplace.custom_form.error =
                    Some("Enter a name for the custom MCP server.".to_string());
                hcx.notify();
            });
            return;
        }
        let server_id = edit_server_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("mcp-{}", uuid::Uuid::new_v4().simple()));
        let cfg = build_custom_mcp_server_config(
            server_id.clone(),
            clean_name.clone(),
            transport,
            command.clone(),
            args.clone(),
            env.clone(),
            url.clone(),
            headers.clone(),
        );
        let stdio_pool = self.ensure_fabushi_harness().stdio_mcp_pool();
        let runtime = Arc::clone(self.client.runtime());
        let rt_opt = self.ensure_native_openbot_runtime();
        let app_id = format!("custom:{server_id}");
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.custom_form.error = None;
            hub.marketplace.custom_form.test_result =
                Some((true, "Probing MCP server…".to_string()));
            hcx.notify();
        });
        cx.spawn(async move |weak, app| {
            let (ok, msg, tools) = runtime
                .spawn(async move {
                    test_custom_mcp_server_live(
                        &stdio_pool,
                        &server_id,
                        &clean_name,
                        transport,
                        &command,
                        &args,
                        &env,
                        &working_dir,
                        &url,
                        &headers,
                    )
                    .await
                })
                .await
                .unwrap_or_else(|e| (false, format!("Probe failed: {e}"), Vec::new()));
            let _ = weak.update(app, |shell, scx| {
                if !ok {
                    shell.content_hub.update(scx, |hub, hcx| {
                        hub.marketplace.custom_form.error = Some(msg.clone());
                        hub.marketplace.custom_form.test_result = Some((false, msg.clone()));
                        hcx.notify();
                    });
                    shell.show_non_chat_toast(msg, 3200, scx);
                    return;
                }
                if let Some(ref rt) = rt_opt {
                    let _ = rt.save_server(cfg.clone());
                    let now_ms = Utc::now().timestamp_millis();
                    let is_local = matches!(cfg.transport, McpTransport::Stdio)
                        || cfg.url.as_deref().is_some_and(is_loopback_url_str);
                    let mut meta = BTreeMap::new();
                    if is_local {
                        meta.insert("local_only".to_string(), "true".to_string());
                        meta.insert("local_verified".to_string(), "true".to_string());
                    }
                    if matches!(cfg.transport, McpTransport::Stdio) {
                        if let Ok(a) = serde_json::to_string(&cfg.args) {
                            meta.insert("stdio_args_json".to_string(), a);
                        }
                        let env_map: BTreeMap<String, String> = cfg
                            .env
                            .iter()
                            .map(|kv| (kv.key.clone(), kv.value.clone()))
                            .collect();
                        if let Ok(e_json) = serde_json::to_string(&env_map) {
                            let _ = rt.save_local_connector_secret(
                                &local_stdio_env_key_for_app(&app_id),
                                &e_json,
                            );
                        }
                    } else if let Ok(h_json) = serde_json::to_string(&cfg.headers) {
                        let _ = rt.save_local_connector_secret(
                            &local_headers_key_for_app(&app_id),
                            &h_json,
                        );
                    }
                    let transport_str = match cfg.transport {
                        McpTransport::Stdio => "stdio",
                        McpTransport::Http | McpTransport::Sse if is_local => "local_http",
                        McpTransport::Sse => "sse",
                        McpTransport::Http => "http",
                    };
                    let dto = MarketplaceConnectionDto {
                        app_id: app_id.clone(),
                        kind: "custom".to_string(),
                        name: cfg.name.clone(),
                        status: "connected".to_string(),
                        account_label: cfg.url.clone().or_else(|| cfg.command.clone()),
                        endpoint: cfg.url.clone().or_else(|| cfg.command.clone()),
                        transport: transport_str.to_string(),
                        mcp_server_id: Some(format!("custom_mcp_{}", cfg.id)),
                        discovered_tools: tools,
                        last_error: None,
                        metadata: meta,
                        connected_at_ms: now_ms,
                        verified_at_ms: Some(now_ms),
                    };
                    let _ = rt.upsert_local_connection(dto);
                }
                shell.content_hub.update(scx, |hub, hcx| {
                    hub.marketplace.custom_form.error = None;
                    hub.marketplace.custom_form.test_result = Some((true, msg.clone()));
                    hub.marketplace.pop_route();
                    hcx.notify();
                });
                shell.sync_marketplace_connections_to_local_fabushi(scx);
                shell.show_non_chat_toast(msg, 2400, scx);
            });
        })
        .detach();
    }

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
        _headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            self.content_hub.update(cx, |hub, hcx| {
                hub.marketplace.custom_form.error = Some(
                    "Sign in to Fabushi server to publish a connector to the marketplace."
                        .to_string(),
                );
                hcx.notify();
            });
            return;
        };
        let transport_str = match transport {
            McpTransport::Stdio => "stdio",
            McpTransport::Http | McpTransport::Sse => "http",
        };
        let req = PublishMarketplaceAppRequest {
            name: name.trim().to_string(),
            slug: None,
            tagline: if tagline.trim().is_empty() {
                format!("Custom {transport_str} MCP connector")
            } else {
                tagline.trim().to_string()
            },
            zh_tagline: None,
            description: None,
            zh_description: None,
            category: (!category.trim().is_empty()).then_some(category.trim().to_string()),
            brand_hex: None,
            website_url: None,
            transport: transport_str.to_string(),
            url: (!url.trim().is_empty()).then_some(url.trim().to_string()),
            command: (!command.trim().is_empty()).then_some(command.trim().to_string()),
            args,
            env: env
                .into_iter()
                .map(|p| MarketplaceEnvPairDto {
                    key: p.key,
                    value: p.value,
                })
                .collect(),
            auth_kind: Some(if transport == McpTransport::Stdio {
                "open".to_string()
            } else if is_loopback_url_str(&url) {
                "local".to_string()
            } else {
                "open".to_string()
            }),
            auth_fields: Vec::new(),
            verify_before_publish: transport != McpTransport::Stdio && !is_loopback_url_str(&url),
            visibility: fabushi_proto::moderation_contracts::ContentVisibility::Public,
        };
        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        cx.spawn(async move |weak, app| {
            let res = runtime
                .spawn(async move {
                    client
                        .http_client
                        .publish_marketplace_app(&token, &req)
                        .await
                        .map_err(|e| format_http_err(&e))
                })
                .await
                .map_err(|e| format!("Publish task failed: {e}"))
                .and_then(|r| r);
            let _ = weak.update(app, |shell, scx| match res {
                Ok(listing) => {
                    shell.content_hub.update(scx, |hub, hcx| {
                        hub.marketplace.custom_form.error = None;
                        hub.marketplace.pop_route();
                        hcx.notify();
                    });
                    shell.refresh_marketplace_from_server(scx);
                    shell.show_non_chat_toast(
                        format!("Published connector: {}", listing.name),
                        2400,
                        scx,
                    );
                }
                Err(msg) => {
                    shell.content_hub.update(scx, |hub, hcx| {
                        hub.marketplace.custom_form.error = Some(msg.clone());
                        hcx.notify();
                    });
                    shell.show_non_chat_toast(msg, 3200, scx);
                }
            });
        })
        .detach();
    }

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
        let stdio_pool = self.ensure_fabushi_harness().stdio_mcp_pool();
        let runtime = Arc::clone(self.client.runtime());
        let probe_id = format!("custom_test_{}", uuid::Uuid::new_v4().simple());
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.custom_form.error = None;
            hub.marketplace.custom_form.test_result =
                Some((true, "Testing live MCP handshake…".to_string()));
            hcx.notify();
        });
        cx.spawn(async move |weak, app| {
            let (ok, msg, _tools) = runtime
                .spawn(async move {
                    test_custom_mcp_server_live(
                        &stdio_pool,
                        &probe_id,
                        &name,
                        transport,
                        &command,
                        &args,
                        &env,
                        &working_dir,
                        &url,
                        &headers,
                    )
                    .await
                })
                .await
                .unwrap_or_else(|e| (false, format!("Test failed: {e}"), Vec::new()));
            let _ = weak.update(app, |shell, scx| {
                shell.content_hub.update(scx, |hub, hcx| {
                    hub.marketplace.custom_form.test_result = Some((ok, msg.clone()));
                    if !ok {
                        hub.marketplace.custom_form.error = Some(msg.clone());
                    }
                    hcx.notify();
                });
                shell.show_non_chat_toast(msg, 2800, scx);
            });
        })
        .detach();
    }

    pub fn handle_marketplace_remove_custom_mcp(
        &mut self,
        server_id: String,
        cx: &mut Context<Self>,
    ) {
        let custom_app_id = format!("custom:{server_id}");
        if let Some(rt) = self.ensure_native_openbot_runtime() {
            let _ = rt.remove_server(&server_id);
            let _ = rt.remove_local_connection(&custom_app_id);
            let _ = rt.remove_local_connector_secret(&local_headers_key_for_app(&custom_app_id));
            let _ = rt.remove_local_connector_secret(&local_stdio_env_key_for_app(&custom_app_id));
        }
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.mcp_servers.retain(|s| s.id != server_id);
            hcx.notify();
        });
        self.sync_marketplace_connections_to_local_fabushi(cx);
    }

    pub fn handle_marketplace_toggle_server_agent_access(
        &mut self,
        server_id: String,
        agent_id: String,
        allowed: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(rt) = self.ensure_native_openbot_runtime() {
            if let Ok(updated) = rt.set_server_agent_access(&server_id, &agent_id, allowed) {
                self.content_hub.update(cx, |hub, hcx| {
                    hub.marketplace
                        .server_access
                        .insert(server_id, Some(updated));
                    hcx.notify();
                });
                return;
            }
        }
        self.content_hub.update(cx, |hub, hcx| {
            let entry = hub
                .marketplace
                .server_access
                .entry(server_id)
                .or_insert_with(|| Some(Vec::new()));
            let list = entry.get_or_insert_with(Vec::new);
            if allowed {
                if !list.contains(&agent_id) {
                    list.push(agent_id);
                }
            } else {
                list.retain(|id| id != &agent_id);
            }
            hcx.notify();
        });
    }

    pub fn handle_marketplace_add_agent(&mut self, slug: String, cx: &mut Context<Self>) {
        let item = openbot_marketplace_catalog()
            .agents
            .iter()
            .find(|a| a.slug == slug);
        let name = item.map(|a| a.name.clone()).unwrap_or_else(|| slug.clone());
        if let (Some(rt), Some(ag)) = (self.ensure_native_openbot_runtime(), item) {
            let _ = rt.create_agent_full(CreateAgentRequest {
                name: ag.name.clone(),
                title: format!("{} (marketplace:{})", ag.title, ag.slug),
                description: ag.description.clone(),
                allow_automation: Some(true),
                computer_use: Some(false),
                avatar_seed: Some(ag.slug.clone()),
                avatar_hue: None,
                avatar_color: None,
            });
        }
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.added_agent_slugs.insert(slug.clone());
            hcx.notify();
        });
        if let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        {
            let client = Arc::clone(&self.client);
            let runtime = Arc::clone(self.client.runtime());
            let slug_req = slug.clone();
            cx.spawn(async move |weak, app| {
                if let Ok(Ok(resp)) = runtime
                    .spawn(async move {
                        client
                            .http_client
                            .install_marketplace_agent(&token, &slug_req)
                            .await
                    })
                    .await
                {
                    let _ = weak.update(app, |shell, scx| {
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace
                                .live_agent_install_counts
                                .insert(resp.slug, resp.install_count);
                            hcx.notify();
                        });
                    });
                }
            })
            .detach();
        }
        self.sync_marketplace_bots_and_skills(cx);
        self.sync_settings_plugins_snapshot(cx);
        self.show_non_chat_toast(format!("Added Fabushi agent: {name}"), 2200, cx);
    }

    pub fn handle_marketplace_open_agent_chat(&mut self, slug: String, cx: &mut Context<Self>) {
        let needle = slug.trim().trim_start_matches('@').to_string();
        let catalog_name = openbot_marketplace_catalog()
            .agents
            .iter()
            .find(|a| a.slug.eq_ignore_ascii_case(&needle))
            .map(|a| a.name.clone());
        let marker = format!("marketplace:{needle}").to_ascii_lowercase();

        if !needle.is_empty() {
            // 1. Match against first-class Fabushi Bots.
            if let Some(fb) = self
                .miniapps
                .fabushi_bots
                .iter()
                .find(|fb| {
                    fb.username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(&needle)
                        || fb.agent_id.trim().eq_ignore_ascii_case(&needle)
                        || fb.display_name.trim().eq_ignore_ascii_case(&needle)
                        || catalog_name
                            .as_deref()
                            .is_some_and(|n| fb.display_name.trim().eq_ignore_ascii_case(n))
                        || fb.title.to_ascii_lowercase().contains(&marker)
                })
                .cloned()
            {
                if let Some(cid) = fb.companion_chat_id.filter(|&c| c > 0) {
                    let title = (!fb.display_name.trim().is_empty())
                        .then(|| fb.display_name.clone())
                        .or_else(|| (!fb.username.trim().is_empty()).then(|| fb.username.clone()));
                    self.open_or_select_chat(cid as u64, title, true, cx);
                    return;
                }
                if !fb.username.trim().is_empty() {
                    self.open_bot_chat_by_username(&fb.username, cx);
                    return;
                }
                if fb.bot_user_id > 0 {
                    self.open_bot_message_chat_or_prestart(
                        fb.bot_user_id as u64,
                        &fb.username,
                        &fb.display_name,
                        &fb.description,
                        None,
                        false,
                        cx,
                    );
                    return;
                }
            }

            // 2. Match against user-owned bots (`my_bots`).
            if let Some(bot) = self
                .miniapps
                .my_bots
                .iter()
                .find(|b| {
                    b.username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(&needle)
                        || b.agent_id.trim().eq_ignore_ascii_case(&needle)
                        || b.display_name.trim().eq_ignore_ascii_case(&needle)
                        || catalog_name
                            .as_deref()
                            .is_some_and(|n| b.display_name.trim().eq_ignore_ascii_case(n))
                })
                .cloned()
            {
                if !bot.username.trim().is_empty() {
                    self.open_bot_chat_by_username(&bot.username, cx);
                    return;
                }
                if bot.bot_user_id > 0 {
                    self.open_bot_message_chat_or_prestart(
                        bot.bot_user_id as u64,
                        &bot.username,
                        &bot.display_name,
                        &bot.description,
                        None,
                        false,
                        cx,
                    );
                    return;
                }
            }

            // 3. Match against synced `hub.marketplace.bots`.
            let matched_username = self
                .content_hub
                .read(cx)
                .marketplace
                .bots
                .iter()
                .find(|b| {
                    b.username
                        .as_deref()
                        .map(|u| u.trim().trim_start_matches('@'))
                        .is_some_and(|u| u.eq_ignore_ascii_case(&needle))
                        || b.openbot_agent_id.trim().eq_ignore_ascii_case(&needle)
                        || b.fabushi_agent_id
                            .as_deref()
                            .is_some_and(|id| id.trim().eq_ignore_ascii_case(&needle))
                        || b.name.trim().eq_ignore_ascii_case(&needle)
                        || catalog_name
                            .as_deref()
                            .is_some_and(|n| b.name.trim().eq_ignore_ascii_case(n))
                        || b.title.to_ascii_lowercase().contains(&marker)
                })
                .and_then(|b| b.username.clone())
                .filter(|u| !u.trim().is_empty());
            if let Some(un) = matched_username {
                self.open_bot_chat_by_username(&un, cx);
                return;
            }
        }

        self.active_panel = ActiveWorkspacePanel::Chats;
        self.sync_apple_sidebar_to_active_panel(cx);
        cx.notify();
    }

    pub fn handle_marketplace_toggle_skill_for_agent(
        &mut self,
        slug: String,
        agent_id: String,
        install: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(rt) = self.ensure_native_openbot_runtime() {
            if install {
                if let Some(item) = openbot_marketplace_catalog()
                    .skills
                    .iter()
                    .find(|s| s.slug == slug)
                {
                    let _ = rt.save_skill_simple(
                        &agent_id,
                        &item.slug,
                        &item.name,
                        &item.description,
                        &item.skill_md,
                    );
                }
            } else {
                rt.remove_skill(&agent_id, &slug);
            }
        }
        if install {
            if let Some(token) = self
                .session_sync
                .session_token
                .clone()
                .filter(|s| !s.trim().is_empty())
            {
                let client = Arc::clone(&self.client);
                let runtime = Arc::clone(self.client.runtime());
                let slug_req = slug.clone();
                cx.spawn(async move |weak, app| {
                    if let Ok(Ok(resp)) = runtime
                        .spawn(async move {
                            client
                                .http_client
                                .install_marketplace_skill(&token, &slug_req)
                                .await
                        })
                        .await
                    {
                        let _ = weak.update(app, |shell, scx| {
                            shell.content_hub.update(scx, |hub, hcx| {
                                hub.marketplace
                                    .live_skill_install_counts
                                    .insert(resp.slug, resp.install_count);
                                hcx.notify();
                            });
                        });
                    }
                })
                .detach();
            }
        }
        self.sync_marketplace_bots_and_skills(cx);
        self.sync_settings_plugins_snapshot(cx);
        self.content_hub.update(cx, |_, hcx| hcx.notify());
    }

    pub fn handle_marketplace_run_prompt(
        &mut self,
        _app_name: String,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.composer.update(cx, |c, ccx| {
            c.set_text(prompt);
            ccx.notify();
        });
        self.sync_apple_sidebar_to_active_panel(cx);
        cx.notify();
    }

    pub fn handle_marketplace_copy_link(&mut self, url: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.show_non_chat_toast(
            tr_str(self.active_lang_id(), "已复制链接", "Link copied"),
            1800,
            cx,
        );
    }

    pub fn handle_marketplace_copy_text(
        &mut self,
        text: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_non_chat_toast(format!("Copied {label}"), 1800, cx);
    }

    pub fn handle_marketplace_cancel_connector_wizard(&mut self, cx: &mut Context<Self>) {
        self.content_hub_state.cancel_active_marketplace_oauth();
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = None;
            hub.marketplace.close_wizard_modal();
            hcx.notify();
        });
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
        if self
            .content_hub_state
            .submit_marketplace_oauth_manual_cb(trimmed)
        {
            self.show_non_chat_toast(
                tr_str(
                    self.active_lang_id(),
                    "已提交授权回调，正在完成令牌交换…",
                    "Callback submitted — exchanging authorization code…",
                ),
                2200,
                cx,
            );
        } else {
            self.show_non_chat_toast(
                tr_str(
                    self.active_lang_id(),
                    "当前没有等待中的 OAuth 授权会话，请先点击重新授权。",
                    "No pending OAuth session is waiting for a callback URL.",
                ),
                2600,
                cx,
            );
        }
    }

    pub fn handle_marketplace_start_github_connect(&mut self, cx: &mut Context<Self>) {
        let github_web_oauth_enabled = self
            .content_hub
            .read(cx)
            .marketplace
            .github_oauth_enabled();
        let has_session = self
            .session_sync
            .session_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        if github_web_oauth_enabled && has_session {
            self.content_hub.update(cx, |hub, hcx| {
                hub.marketplace.wizard_modal = Some(ConnectorWizardModal::GitHubOAuth {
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
        } else {
            self.handle_marketplace_start_github_device_flow(cx);
        }
    }

    pub fn handle_marketplace_start_github_device_flow(&mut self, cx: &mut Context<Self>) {
        let client_id = self.content_hub.read(cx).marketplace.github_client_id();
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        self.content_hub_state.set_marketplace_oauth_cancel(cancel_tx);

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = Some("connector:github".to_string());
            hub.marketplace.wizard_modal = Some(ConnectorWizardModal::GitHubDevice {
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

        let runtime = Arc::clone(self.client.runtime());
        let (code_tx, mut code_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        cx.spawn(async move |weak, app| {
            while let Some((user_code, verify_uri)) = code_rx.recv().await {
                let _ = open_external_url_in_system_browser(&verify_uri);
                let _ = weak.update(app, |shell, scx| {
                    shell.content_hub.update(scx, |hub, hcx| {
                        if let Some(ConnectorWizardModal::GitHubDevice {
                            phase,
                            user_code: uc,
                            verification_uri: vu,
                            ..
                        }) = &mut hub.marketplace.wizard_modal
                        {
                            *phase = GitHubDevicePhase::CodeReady;
                            *uc = user_code;
                            *vu = verify_uri;
                            hcx.notify();
                        }
                    });
                });
            }
        })
        .detach();

        cx.spawn(async move |weak, app| {
            let flow_res = runtime
                .spawn(async move {
                    let http = build_desktop_http_client(false);
                    let device = start_device_authorization(
                        &http,
                        &DeviceAuthRequest {
                            device_code_url: GITHUB_DEVICE_CODE_URL.to_string(),
                            client_id: client_id.clone(),
                            scope: Some("read:user repo".to_string()),
                            supports_org_scope: false,
                            extra_params: BTreeMap::new(),
                        },
                    )
                    .await
                    .map_err(|e| redact_sensitive_text(&e.to_string()))?;

                    let uri = device
                        .verification_uri_complete
                        .clone()
                        .unwrap_or_else(|| device.verification_uri.clone());
                    let _ = code_tx.send((device.user_code.clone(), uri));

                    let mut poll_secs = device.interval.max(5);
                    let deadline = tokio::time::Instant::now()
                        + Duration::from_secs(device.expires_in.clamp(60, 900));

                    loop {
                        if *cancel_rx.borrow() {
                            return Err("GitHub sign-in cancelled.".to_string());
                        }
                        if tokio::time::Instant::now() >= deadline {
                            return Err("GitHub device code expired. Request a new code.".to_string());
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(poll_secs)) => {}
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    return Err("GitHub sign-in cancelled.".to_string());
                                }
                            }
                        }
                        match poll_device_token_once(
                            &http,
                            GITHUB_ACCESS_TOKEN_URL,
                            &client_id,
                            &device.device_code,
                        )
                        .await
                        {
                            Ok(DeviceTokenPollOutcome::Pending) => {}
                            Ok(DeviceTokenPollOutcome::SlowDown { extra_secs }) => {
                                poll_secs = poll_secs.saturating_add(extra_secs.max(5));
                            }
                            Ok(DeviceTokenPollOutcome::Authorized(tok)) => {
                                return Ok((
                                    tok.access_token,
                                    tok.refresh_token,
                                    tok.expires_in,
                                    tok.refresh_token_expires_in,
                                    client_id,
                                ));
                            }
                            Ok(DeviceTokenPollOutcome::AccessDenied) => {
                                return Err("GitHub authorization was denied by user.".to_string());
                            }
                            Ok(DeviceTokenPollOutcome::ExpiredToken) => {
                                return Err("GitHub device code expired. Please try again.".to_string());
                            }
                            Ok(DeviceTokenPollOutcome::SsoRequired { .. }) => {
                                return Err("GitHub organization SSO authorization is required.".to_string());
                            }
                            Ok(DeviceTokenPollOutcome::SignedOut(msg)) => {
                                return Err(redact_sensitive_text(&msg));
                            }
                            Err(e) => return Err(redact_sensitive_text(&e.to_string())),
                        }
                    }
                })
                .await
                .map_err(|e| format!("GitHub Device Flow task failed: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, scx| match flow_res {
                Ok((
                    access_token,
                    refresh_token,
                    expires_in,
                    refresh_token_expires_in,
                    used_client_id,
                )) => {
                    let mut meta = BTreeMap::new();
                    meta.insert("connector_id".to_string(), "github".to_string());
                    meta.insert("auth_method".to_string(), "device_flow".to_string());
                    if !used_client_id.trim().is_empty() {
                        meta.insert("oauth_client_id".to_string(), used_client_id);
                    }
                    let req = ConnectMarketplaceAppRequest {
                        app_id: "connector:github".to_string(),
                        slug: Some("github".to_string()),
                        kind: Some("connector".to_string()),
                        name: Some("GitHub".to_string()),
                        account_label: None,
                        credential: Some(access_token),
                        refresh_token,
                        expires_in_secs: expires_in.and_then(|v| u64::try_from(v).ok()),
                        refresh_token_expires_in_secs: refresh_token_expires_in
                            .and_then(|v| u64::try_from(v).ok()),
                        auth_values: BTreeMap::new(),
                        override_url: None,
                        transport: Some("http".to_string()),
                        command: None,
                        args: Vec::new(),
                        headers: Vec::new(),
                        metadata: meta,
                        verify_live: true,
                        local_discovered_tools: Vec::new(),
                        ..Default::default()
                    };
                    shell.execute_live_server_connect(req, None, None, scx);
                }
                Err(err) => {
                    shell.finish_marketplace_connect_error("connector:github", err, scx);
                }
            });
        })
        .detach();
    }

    pub fn handle_marketplace_start_connector_oauth(
        &mut self,
        connector_id: String,
        place: Option<String>,
        custom_client_id: Option<String>,
        custom_client_secret: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (app_id, cid) = canonical_native_app_id(&connector_id);
        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            self.finish_marketplace_connect_error(
                &app_id,
                "Sign in to Fabushi server before starting browser OAuth.".to_string(),
                cx,
            );
            return;
        };

        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        self.content_hub_state.set_marketplace_oauth_cancel(cancel_tx);

        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = Some(app_id.clone());
            match &mut hub.marketplace.wizard_modal {
                Some(ConnectorWizardModal::SlackOAuth { phase, error, .. })
                | Some(ConnectorWizardModal::DiscordOAuth { phase, error, .. })
                | Some(ConnectorWizardModal::TelegramLink { phase, error, .. })
                | Some(ConnectorWizardModal::GitHubOAuth { phase, error, .. }) => {
                    *phase = ConnectorOAuthPhase::WaitingBrowser;
                    *error = None;
                }
                _ => {}
            }
            hcx.notify();
        });

        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        let start_req = StartConnectorOAuthRequest {
            return_url: None,
            place,
            custom_client_id,
            custom_client_secret,
            ..Default::default()
        };
        let (url_tx, mut url_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let cid_url = cid.clone();
        cx.spawn(async move |weak, app| {
            while let Some(auth_url) = url_rx.recv().await {
                let _ = open_external_url_in_system_browser(&auth_url);
                let cid_cmp = cid_url.clone();
                let _ = weak.update(app, |shell, scx| {
                    shell.content_hub.update(scx, |hub, hcx| {
                        match &mut hub.marketplace.wizard_modal {
                            Some(ConnectorWizardModal::GitHubOAuth { authorize_url, .. })
                                if cid_cmp == "github" =>
                            {
                                *authorize_url = Some(auth_url);
                            }
                            Some(ConnectorWizardModal::SlackOAuth { authorize_url, .. })
                                if cid_cmp == "slack" =>
                            {
                                *authorize_url = Some(auth_url);
                            }
                            Some(ConnectorWizardModal::DiscordOAuth { authorize_url, .. })
                                if cid_cmp == "discord" =>
                            {
                                *authorize_url = Some(auth_url);
                            }
                            Some(ConnectorWizardModal::TelegramLink { link_url, .. })
                                if cid_cmp == "telegram" =>
                            {
                                *link_url = Some(auth_url);
                            }
                            _ => {}
                        }
                        hcx.notify();
                    });
                });
            }
        })
        .detach();

        let cid_flow = cid.clone();
        let app_id_flow = app_id.clone();
        cx.spawn(async move |weak, app| {
            let poll_res = runtime
                .spawn(async move {
                    let started = client
                        .http_client
                        .start_connector_oauth(&token, &cid_flow, &start_req)
                        .await
                        .map_err(|e| format_http_err(&e))?;
                    let _ = url_tx.send(started.authorize_url.clone());

                    let deadline = tokio::time::Instant::now()
                        + Duration::from_secs(started.expires_in_secs.clamp(60, 600));
                    loop {
                        if *cancel_rx.borrow() {
                            return Err("Authorization cancelled.".to_string());
                        }
                        if tokio::time::Instant::now() >= deadline {
                            return Err("Authorization attempt expired. Please try again.".to_string());
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    return Err("Authorization cancelled.".to_string());
                                }
                            }
                        }
                        match client
                            .http_client
                            .get_connector_oauth_attempt_status(&token, &started.attempt_id)
                            .await
                        {
                            Ok(st) => match st.status.as_str() {
                                "pending" => {}
                                "connected" => {
                                    if let Some(conn) = st.connection {
                                        return Ok((
                                            conn,
                                            st.install_count.unwrap_or(0),
                                            st.local_access_token,
                                        ));
                                    }
                                    return Err("Server reported connected without connection payload.".to_string());
                                }
                                "expired" => {
                                    return Err("OAuth attempt expired. Start again.".to_string());
                                }
                                _ => {
                                    return Err(st.error.unwrap_or_else(|| {
                                        "OAuth authorization failed on server.".to_string()
                                    }));
                                }
                            },
                            Err(e) => return Err(format_http_err(&e)),
                        }
                    }
                })
                .await
                .map_err(|e| format!("Connector OAuth task failed: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, scx| match poll_res {
                Ok((dto, install_count, local_access_token)) => {
                    shell.sync_local_github_cli_auth_from_response(
                        &dto,
                        local_access_token.as_deref(),
                    );
                    shell.finish_marketplace_connect_ok(dto, install_count, scx);
                }
                Err(err) => {
                    // If GitHub Web OAuth is unconfigured on server, seamlessly fall back to real Device Flow.
                    if cid == "github"
                        && (err.to_ascii_lowercase().contains("not configured")
                            || err.contains("github_oauth_not_configured"))
                    {
                        shell.handle_marketplace_start_github_device_flow(scx);
                    } else {
                        shell.finish_marketplace_connect_error(&app_id_flow, err, scx);
                    }
                }
            });
        })
        .detach();
    }

    pub fn handle_marketplace_probe_vault_cli(
        &mut self,
        connector_id: String,
        cx: &mut Context<Self>,
    ) {
        let (app_id, cid) = canonical_native_app_id(&connector_id);
        let saved_tok = self
            .ensure_native_openbot_runtime()
            .and_then(|rt| rt.get_local_connector_secret(&local_secret_key_for_app(&app_id)));
        self.content_hub.update(cx, |hub, hcx| {
            if let Some(ConnectorWizardModal::VaultCli {
                connector_id: mcid,
                busy,
                error,
                ..
            }) = &mut hub.marketplace.wizard_modal
            {
                if mcid.eq_ignore_ascii_case(&cid) {
                    *busy = true;
                    *error = None;
                }
            }
            hcx.notify();
        });

        let runtime = Arc::clone(self.client.runtime());
        let cid_probe = cid.clone();
        cx.spawn(async move |weak, app| {
            let status = runtime
                .spawn(async move { probe_local_vault_cli(&cid_probe, saved_tok.as_deref()).await })
                .await
                .unwrap_or_else(|e| fabushi_harness::marketplace::VaultCliProbeStatus {
                    connector_id: cid.clone(),
                    binary: String::new(),
                    installed: false,
                    version: None,
                    authenticated: false,
                    account_summary: None,
                    detail: Some(format!("CLI probe failed: {e}")),
                });
            let _ = weak.update(app, |shell, scx| {
                let authenticated = status.authenticated;
                let summary = status.account_summary.clone();
                shell.content_hub.update(scx, |hub, hcx| {
                    hub.marketplace.vault_probes.insert(cid.clone(), status.clone());
                    if let Some(ConnectorWizardModal::VaultCli {
                        connector_id: mcid,
                        probe,
                        busy,
                        error,
                        ..
                    }) = &mut hub.marketplace.wizard_modal
                    {
                        if mcid.eq_ignore_ascii_case(&cid) {
                            *probe = Some(status.clone());
                            *busy = false;
                            if !status.authenticated {
                                *error = status.detail.clone();
                            }
                        }
                    }
                    hcx.notify();
                });
                if authenticated {
                    shell.handle_marketplace_connect_native(
                        cid,
                        summary,
                        None,
                        BTreeMap::new(),
                        scx,
                    );
                }
            });
        })
        .detach();
    }

    pub fn handle_marketplace_start_proton_pass_browser_login(&mut self, cx: &mut Context<Self>) {
        match spawn_proton_pass_login() {
            Ok(msg) => {
                self.show_non_chat_toast(msg, 3000, cx);
            }
            Err(err) => {
                self.content_hub.update(cx, |hub, hcx| {
                    if let Some(ConnectorWizardModal::VaultCli { error, busy, .. }) =
                        &mut hub.marketplace.wizard_modal
                    {
                        *busy = false;
                        *error = Some(err.clone());
                    }
                    hcx.notify();
                });
                self.show_non_chat_toast(err, 3200, cx);
            }
        }
    }

    pub fn handle_marketplace_setup_x_connector(&mut self, cx: &mut Context<Self>) {
        let mut meta = BTreeMap::new();
        meta.insert("mode".to_string(), "agent_assistant".to_string());
        self.handle_marketplace_connect_native(
            "x".to_string(),
            Some("Fabushi · X 助手".to_string()),
            None,
            meta,
            cx,
        );
    }

    fn execute_live_server_connect(
        &mut self,
        req: ConnectMarketplaceAppRequest,
        oauth_fallback_slug: Option<String>,
        oauth_override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let app_id = req.app_id.clone();
        let Some(token) = self
            .session_sync
            .session_token
            .clone()
            .filter(|s| !s.trim().is_empty())
        else {
            self.finish_marketplace_connect_error(
                &app_id,
                "Sign in to Fabushi server to connect and verify cloud connectors.".to_string(),
                cx,
            );
            return;
        };

        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(self.client.runtime());
        cx.spawn(async move |weak, app| {
            let res = runtime
                .spawn(async move {
                    client
                        .http_client
                        .connect_marketplace_app(&token, &req)
                        .await
                        .map_err(|e| format_http_err(&e))
                })
                .await
                .map_err(|e| format!("Connect task failed: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, scx| match res {
                Ok(resp) => {
                    if resp.requires_oauth {
                        if let Some(slug) = oauth_fallback_slug {
                            shell.handle_marketplace_start_oauth(slug, oauth_override_url, scx);
                            return;
                        }
                        let msg = resp.connection.last_error.clone().unwrap_or_else(|| {
                            "This MCP server requires OAuth sign-in or a Bearer token.".to_string()
                        });
                        shell.finish_marketplace_connect_error(&app_id, msg, scx);
                        return;
                    }
                    if resp.connection.status.eq_ignore_ascii_case("connected") {
                        shell.sync_local_github_cli_auth_from_response(
                            &resp.connection,
                            resp.local_access_token.as_deref(),
                        );
                        shell.finish_marketplace_connect_ok(
                            resp.connection,
                            resp.install_count,
                            scx,
                        );
                    } else {
                        let msg = resp.connection.last_error.clone().unwrap_or_else(|| {
                            format!(
                                "Connection status is `{}` — verification did not succeed.",
                                resp.connection.status
                            )
                        });
                        shell.content_hub.update(scx, |hub, hcx| {
                            hub.marketplace
                                .server_connections
                                .insert(resp.connection.app_id.clone(), resp.connection);
                            hcx.notify();
                        });
                        shell.sync_marketplace_connections_to_local_fabushi(scx);
                        shell.finish_marketplace_connect_error(&app_id, msg, scx);
                    }
                }
                Err(msg) => {
                    shell.finish_marketplace_connect_error(&app_id, msg, scx);
                }
            });
        })
        .detach();
    }

    fn finish_marketplace_connect_ok(
        &mut self,
        dto: MarketplaceConnectionDto,
        install_count: u64,
        cx: &mut Context<Self>,
    ) {
        let app_id = dto.app_id.clone();
        let name = dto.name.clone();
        let tool_count = dto.discovered_tools.len();
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connecting_app_id = None;
            hub.marketplace.error_banner = None;
            hub.marketplace
                .server_connections
                .insert(app_id.clone(), dto.clone());
            if install_count > 0 {
                hub.marketplace
                    .live_app_install_counts
                    .insert(app_id.clone(), install_count);
            }
            mark_active_wizard_connected(&mut hub.marketplace.wizard_modal, &dto);
            hcx.notify();
        });
        self.sync_marketplace_connections_to_local_fabushi(cx);
        if app_id.eq_ignore_ascii_case("connector:github") {
            self.ensure_github_periodic_keepalive_started(cx);
        }
        let note = format!("{name} connected ({tool_count} tools)");
        self.mark_connector_cards_resolved(&app_id, Some(note.clone()), cx);
        self.show_non_chat_toast(note, 2400, cx);
    }

    fn finish_marketplace_connect_error(
        &mut self,
        app_id: &str,
        err: String,
        cx: &mut Context<Self>,
    ) {
        let clean = redact_sensitive_text(&err);
        self.content_hub.update(cx, |hub, hcx| {
            if hub.marketplace.connecting_app_id.as_deref() == Some(app_id) {
                hub.marketplace.connecting_app_id = None;
            }
            hub.marketplace.error_banner = Some(clean.clone());
            set_active_wizard_error(&mut hub.marketplace.wizard_modal, clean.clone());
            hcx.notify();
        });
        self.show_non_chat_toast(clean, 3400, cx);
    }
}

fn build_headers_for_plugin(
    plugin: &fabushi_harness::marketplace::FabushiPluginCatalogItem,
    auth_values: &BTreeMap<String, String>,
) -> Vec<McpKeyValue> {
    let mut headers = Vec::new();
    for field in &plugin.auth_fields {
        let val = auth_values
            .get(&field.id)
            .map(|s| s.trim())
            .unwrap_or("");
        if val.is_empty() {
            continue;
        }
        let full = match &field.prefix {
            Some(pref) if !val.starts_with(pref) => format!("{pref}{val}"),
            _ => val.to_string(),
        };
        if let Some(ref hdr) = field.header {
            headers.push(McpKeyValue {
                key: hdr.clone(),
                value: full,
            });
        }
    }
    if let Some(tok) = auth_values
        .get("oauth_token")
        .or_else(|| auth_values.get("token"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !headers
            .iter()
            .any(|h| h.key.eq_ignore_ascii_case("authorization"))
        {
            headers.push(McpKeyValue {
                key: "Authorization".to_string(),
                value: if tok.to_ascii_lowercase().starts_with("bearer ") {
                    tok.to_string()
                } else {
                    format!("Bearer {tok}")
                },
            });
        }
    }
    headers
}
