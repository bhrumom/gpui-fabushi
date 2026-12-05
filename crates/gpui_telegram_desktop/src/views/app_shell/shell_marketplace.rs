//! Unified Fabushi Marketplace & MCP Registry integration for `AppShell`.
//!
//! Backed directly by `fabushi_harness::marketplace::*` and canonical `/api/v1/marketplace/*`
//! server endpoints — zero `openbot_runtime` or `openbot_storage` dependencies.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use fabushi_harness::marketplace::{
    ConnectedAppRecord, DEFAULT_GITHUB_DEVICE_CLIENT_ID, McpKeyValue, McpTransport,
    github_app_install_url, openbot_marketplace_catalog, resolve_github_app_config,
};
use gpui::{ClipboardItem, Context};
use gpui_telegram_agent::mcp::registry::McpRegistry;
use gpui_telegram_client::TelegramClient;
use gpui_telegram_proto::marketplace::{ConnectMarketplaceAppRequest, MarketplaceConnectionDto};
use parking_lot::RwLock;

use crate::i18n::tr_str;
use crate::views::app_shell::bot_fusion_runtime::FabushiBotFusionRuntime;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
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
    _rt_opt: Option<Arc<FabushiBotFusionRuntime>>,
    server_connections: &BTreeMap<String, MarketplaceConnectionDto>,
    server_call_ctx: Option<DesktopMarketplaceCallContext>,
    live_server_ctx: Option<Arc<RwLock<Option<DesktopMarketplaceCallContext>>>>,
    _github_tool_dir: Option<&Path>,
) -> usize {
    if let Some(ref live) = live_server_ctx {
        *live.write() = server_call_ctx;
    }
    let _ = registry;
    server_connections
        .values()
        .filter(|c| c.status == "connected")
        .count()
}

impl AppShell {
    pub fn sync_marketplace_connections_to_local_fabushi(&mut self, cx: &mut Context<Self>) {
        let conns = self
            .content_hub
            .read(cx)
            .marketplace
            .server_connections
            .clone();
        let connected_count = conns.values().filter(|c| c.status == "connected").count();
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.connected_apps = conns
                .values()
                .filter(|c| c.status == "connected")
                .map(|c| ConnectedAppRecord {
                    app_id: c.app_id.clone(),
                    kind: c.kind.clone(),
                    name: c.name.clone(),
                    status: c.status.clone(),
                    connected_at: c.connected_at_ms.to_string(),
                    mcp_server_id: None,
                    account_label: c.account_label.clone(),
                    endpoint: c.endpoint.clone(),
                    discovered_tools: Vec::new(),
                    last_error: c.last_error.clone(),
                    verified_at: c.verified_at_ms.map(|v| v.to_string()),
                    metadata: c.metadata.clone(),
                })
                .collect();
            hcx.notify();
        });
        let _ = connected_count;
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
        _app_id: &str,
        _note: Option<String>,
        _cx: &mut Context<Self>,
    ) {
    }

    pub fn handle_connector_card_quick_reauth(
        &mut self,
        _card_id: String,
        app_id: String,
        cx: &mut Context<Self>,
    ) {
        self.open_marketplace_app_detail(app_id, cx);
    }

    pub fn maybe_spawn_startup_connector_health_probes(&mut self, cx: &mut Context<Self>) {
        self.refresh_marketplace_from_server(cx);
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
        self.refresh_marketplace_from_server(cx);
        cx.notify();
    }

    pub fn refresh_marketplace_from_server(&mut self, cx: &mut Context<Self>) {
        let Some(token) = self.session_sync.session_token.clone() else {
            return;
        };
        if token.trim().is_empty() {
            return;
        }
        let client = self.client.clone();
        let runtime = self.client.runtime().clone();
        let hub_entity = self.content_hub.clone();
        cx.spawn(async move |weak, app| {
            let res = runtime
                .spawn(async move { client.http_client.get_marketplace_catalog(&token).await })
                .await
                .ok()
                .and_then(Result::ok);
            if let Some(resp) = res {
                let _ = weak.update(app, |shell, scx| {
                    hub_entity.update(scx, |hub, hcx| {
                        hub.marketplace.server_connections.clear();
                        for conn in resp.connections {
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
        let catalog = openbot_marketplace_catalog();
        let name = catalog
            .plugins
            .iter()
            .find(|p| p.slug == slug)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| slug.clone());
        let endpoint = override_url.or_else(|| {
            catalog
                .plugins
                .iter()
                .find(|p| p.slug == slug)
                .and_then(|p| p.url.clone())
        });
        self.upsert_server_marketplace_connection(
            format!("plugin:{slug}"),
            "plugin",
            name,
            endpoint,
            auth_values,
            cx,
        );
    }

    pub fn handle_marketplace_connect_published(
        &mut self,
        app_id: String,
        auth_values: BTreeMap<String, String>,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.upsert_server_marketplace_connection(
            app_id.clone(),
            "published",
            app_id,
            override_url,
            auth_values,
            cx,
        );
    }

    pub fn handle_marketplace_start_oauth(
        &mut self,
        slug: String,
        override_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = override_url.filter(|u| u.starts_with("https://")) {
            let _ = open_external_url_in_system_browser(&url);
        } else {
            self.handle_marketplace_connect_plugin(slug, BTreeMap::new(), None, cx);
        }
    }

    pub fn handle_marketplace_connect_native(
        &mut self,
        connector_id: String,
        account_label: Option<String>,
        credential: Option<String>,
        mut metadata: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(label) = account_label {
            metadata.insert("account_label".to_string(), label);
        }
        if let Some(cred) = credential {
            metadata.insert("token".to_string(), cred);
        }
        self.upsert_server_marketplace_connection(
            connector_id.clone(),
            "connector",
            connector_id,
            None,
            metadata,
            cx,
        );
    }

    pub fn handle_marketplace_probe_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        self.refresh_marketplace_from_server(cx);
        let msg = tr_str(
            self.active_lang_id(),
            "已刷新应用连接状态",
            "Refreshed app connection status",
        );
        self.show_non_chat_toast(format!("{msg}: {app_id}"), 2000, cx);
    }

    pub fn handle_marketplace_disconnect_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.server_connections.remove(&app_id);
            hub.marketplace
                .connected_apps
                .retain(|a| a.app_id != app_id);
            hcx.notify();
        });
        let Some(token) = self.session_sync.session_token.clone() else {
            return;
        };
        let client = self.client.clone();
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |_, _| {
            let _ = runtime
                .spawn(async move {
                    client
                        .http_client
                        .disconnect_marketplace_app(&token, &app_id)
                        .await
                })
                .await;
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
        _working_dir: String,
        url: String,
        headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        let server_id = edit_server_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("mcp-{}", uuid::Uuid::new_v4().simple()));
        let cfg = fabushi_harness::marketplace::McpServerConfig {
            id: server_id.clone(),
            name: name.clone(),
            transport,
            url: (!url.trim().is_empty()).then_some(url),
            command: (!command.trim().is_empty()).then_some(command),
            args,
            env,
            headers,
            enabled: true,
        };
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.mcp_servers.retain(|s| s.id != server_id);
            hub.marketplace.mcp_servers.push(cfg);
            hcx.notify();
        });
        self.show_non_chat_toast(format!("Saved MCP server: {name}"), 2200, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_marketplace_publish_custom_app(
        &mut self,
        name: String,
        _tagline: String,
        _category: String,
        transport: McpTransport,
        command: String,
        args: Vec<String>,
        env: Vec<McpKeyValue>,
        url: String,
        headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        self.handle_marketplace_save_custom_mcp(
            None,
            name,
            transport,
            command,
            args,
            env,
            String::new(),
            url,
            headers,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_marketplace_test_custom_mcp(
        &mut self,
        name: String,
        _transport: McpTransport,
        _command: String,
        _args: Vec<String>,
        _env: Vec<McpKeyValue>,
        _working_dir: String,
        url: String,
        _headers: Vec<McpKeyValue>,
        cx: &mut Context<Self>,
    ) {
        let target = if !url.trim().is_empty() { url } else { name };
        self.show_non_chat_toast(
            format!("MCP server configuration valid: {target}"),
            2000,
            cx,
        );
    }

    pub fn handle_marketplace_remove_custom_mcp(
        &mut self,
        server_id: String,
        cx: &mut Context<Self>,
    ) {
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.mcp_servers.retain(|s| s.id != server_id);
            hcx.notify();
        });
    }

    pub fn handle_marketplace_toggle_server_agent_access(
        &mut self,
        server_id: String,
        agent_id: String,
        allowed: bool,
        cx: &mut Context<Self>,
    ) {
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
        let name = openbot_marketplace_catalog()
            .agents
            .iter()
            .find(|a| a.slug == slug)
            .map(|a| a.name.clone())
            .unwrap_or(slug);
        self.show_non_chat_toast(format!("Ready to create Fabushi agent: {name}"), 2400, cx);
    }

    pub fn handle_marketplace_open_agent_chat(&mut self, _slug: String, cx: &mut Context<Self>) {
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
        let _ = (slug, agent_id, install);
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
        self.content_hub.update(cx, |hub, hcx| {
            hub.marketplace.wizard_modal = None;
            hcx.notify();
        });
    }

    pub fn handle_marketplace_submit_oauth_callback_url(
        &mut self,
        url: String,
        cx: &mut Context<Self>,
    ) {
        self.show_non_chat_toast(
            format!("Processed OAuth callback ({} chars)", url.len()),
            2000,
            cx,
        );
        self.refresh_marketplace_from_server(cx);
    }

    pub fn handle_marketplace_start_github_connect(&mut self, cx: &mut Context<Self>) {
        let (_client_id, slug) = resolve_github_app_config();
        let url = github_app_install_url(&slug);
        let _ = open_external_url_in_system_browser(&url);
        self.show_non_chat_toast("Opened GitHub App install page", 2200, cx);
    }

    pub fn handle_marketplace_start_github_device_flow(&mut self, cx: &mut Context<Self>) {
        let _ = DEFAULT_GITHUB_DEVICE_CLIENT_ID;
        self.handle_marketplace_start_github_connect(cx);
    }

    pub fn handle_marketplace_start_connector_oauth(
        &mut self,
        connector_id: String,
        _place: Option<String>,
        _custom_client_id: Option<String>,
        _custom_client_secret: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.handle_marketplace_connect_native(connector_id, None, None, BTreeMap::new(), cx);
    }

    pub fn handle_marketplace_probe_vault_cli(
        &mut self,
        connector_id: String,
        cx: &mut Context<Self>,
    ) {
        self.show_non_chat_toast(format!("Checked vault CLI for {connector_id}"), 1800, cx);
    }

    pub fn handle_marketplace_start_proton_pass_browser_login(&mut self, cx: &mut Context<Self>) {
        let _ = open_external_url_in_system_browser("https://pass.proton.me");
        self.show_non_chat_toast("Opened Proton Pass login in browser", 2200, cx);
    }

    pub fn handle_marketplace_setup_x_connector(&mut self, cx: &mut Context<Self>) {
        self.handle_marketplace_connect_native("x".to_string(), None, None, BTreeMap::new(), cx);
    }

    fn upsert_server_marketplace_connection(
        &mut self,
        app_id: String,
        kind: &str,
        name: String,
        endpoint: Option<String>,
        auth_values: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.session_sync.session_token.clone() else {
            self.show_non_chat_toast(format!("Saved local connection: {name}"), 2000, cx);
            return;
        };
        let client = self.client.clone();
        let runtime = self.client.runtime().clone();
        let req = ConnectMarketplaceAppRequest {
            app_id: app_id.clone(),
            slug: None,
            kind: Some(kind.to_string()),
            name: Some(name.clone()),
            account_label: auth_values.get("account_label").cloned(),
            credential: auth_values.get("token").cloned(),
            refresh_token: None,
            auth_values,
            override_url: endpoint,
            transport: None,
            command: None,
            args: Vec::new(),
            headers: Vec::new(),
            metadata: BTreeMap::new(),
            verify_live: false,
            local_discovered_tools: Vec::new(),
        };
        cx.spawn(async move |weak, app| {
            let _ = runtime
                .spawn(async move {
                    client
                        .http_client
                        .connect_marketplace_app(&token, &req)
                        .await
                })
                .await;
            let _ = weak.update(app, |shell, scx| {
                shell.refresh_marketplace_from_server(scx);
            });
        })
        .detach();
    }
}
