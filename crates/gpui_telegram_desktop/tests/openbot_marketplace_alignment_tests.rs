//! End-to-end verification tests for 1:1 OpenBot Marketplace alignment:
//! 1. Removal of `MCP 工具` (`McpTools`) and `定时任务` (`Schedule`) entry points from the left rail,
//!    More menu, and persisted pin loading.
//! 2. Relocation of `图书` (`Books`), `游戏` (`Games`), and `小程序应用` (`AppStore` / `MiniApps`)
//!    into the Marketplace (`市场`) strictly separated below `技能` (`Skills`).
//! 3. Full OpenBot connector/plugin/agent/skill catalog parity (9 native connectors + 257 plugins =
//!    266 connector apps with exact upstream category counts, 29 agents, 40 skills).
//! 4. Real persistence of native connectors, `open`/`key`/`link`/`local` plugins, and custom
//!    STDIO/HTTP MCP servers into `OpenBotHostRuntime::mcp()` & `openbot-connectors-v1.json`,
//!    plus agent/skill provisioning and per-server access control.

use std::collections::BTreeMap;

use gpui_telegram_desktop::theme::TdesktopThemePalette;
use gpui_telegram_desktop::views::apple_sidebar::{
    AppleAppSidebar, AppleSidebarSection, DEFAULT_PINNED_SECTIONS, PINNABLE_SECTIONS,
    load_page_rail_pins, sanitize_pinned_sections,
};
use gpui_telegram_desktop::views::content_hub::{
    ContentHubSection, ContentHubWorkspace, CustomServerFormDraft, MarketplaceHubState,
    MarketplaceNavTab, MarketplaceRoute,
};
use gpui_telegram_desktop::views::openbot::MarketplacePageState;
use openbot_runtime::OpenBotHostRuntime;
use openbot_runtime::agent_lifecycle::CreateAgentRequest;
use openbot_runtime::platform::marketplace::{MarketplaceTab, openbot_marketplace_catalog};
use openbot_runtime::skill_mcp_service::{RegisterMcpServerInput, SaveSkillInput};
use openbot_storage::{McpKeyValue, McpTransport};

#[test]
fn test_mcp_tools_and_schedule_entries_removed_and_content_verticals_moved_to_marketplace() {
    // 1. Neither McpTools nor Schedule may appear anywhere in default or pinnable rail sections.
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::McpTools));
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Schedule));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::McpTools));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Schedule));
    assert!(!AppleSidebarSection::McpTools.is_pinnable());
    assert!(!AppleSidebarSection::Schedule.is_pinnable());

    // 2. Books, Games, and AppStore (MiniApps) have moved into Marketplace; Workflows, Community & Music stay in the rail.
    assert_eq!(
        DEFAULT_PINNED_SECTIONS,
        [
            AppleSidebarSection::Workflows,
            AppleSidebarSection::Community,
            AppleSidebarSection::Music,
        ]
    );
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Books));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Games));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::AppStore));
    assert!(!AppleSidebarSection::Books.is_pinnable());
    assert!(!AppleSidebarSection::Games.is_pinnable());
    assert!(!AppleSidebarSection::AppStore.is_pinnable());

    // 3. Marketplace lives in the bottom rail utility stack right above Help & Settings.
    let rail = AppleAppSidebar::new(TdesktopThemePalette::default(), "zh-CN");
    let layout = rail.compute_layout(900.0);
    assert!(layout.bottom_items.marketplace_visible);
    assert!(layout.bottom_items.help_visible);
    assert!(layout.bottom_items.settings_visible);
    assert_eq!(AppleSidebarSection::Marketplace.localized_label("zh-CN"), "市场");
    assert_eq!(AppleSidebarSection::Marketplace.localized_label("en"), "Marketplace");

    // 4. Legacy pin JSON containing retired or moved entries auto-sanitizes cleanly on load.
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("openbot-page-rail-pins-v1.json"),
        r#"{"version":1,"pinned_sections":["community","books","games","app_store","mcp_tools","schedule","music","browser"]}"#,
    )
    .expect("write legacy pins");
    assert_eq!(
        load_page_rail_pins(tmp.path()),
        vec![
            AppleSidebarSection::Community,
            AppleSidebarSection::Music,
            AppleSidebarSection::Browser,
        ]
    );

    // 5. sanitize_pinned_sections strips all retired & Marketplace-hosted items.
    assert_eq!(
        sanitize_pinned_sections(vec![
            AppleSidebarSection::McpTools,
            AppleSidebarSection::Schedule,
            AppleSidebarSection::Books,
            AppleSidebarSection::Games,
            AppleSidebarSection::AppStore,
            AppleSidebarSection::Marketplace,
            AppleSidebarSection::Workflows,
        ]),
        vec![AppleSidebarSection::Workflows]
    );
}

#[test]
fn test_marketplace_sidebar_separates_connector_apps_from_miniapps_books_and_games() {
    // Primary OpenBot tabs: 应用 (Connectors/MCP), 助手 (Agents), 技能 (Skills)
    assert_eq!(
        MarketplaceNavTab::PRIMARY_TABS,
        [
            MarketplaceNavTab::Apps,
            MarketplaceNavTab::Agents,
            MarketplaceNavTab::Skills,
        ]
    );
    // Separate content/miniapp section placed explicitly below 技能: 小程序应用, 图书, 游戏
    assert_eq!(
        MarketplaceNavTab::MEDIA_STORE_TABS,
        [
            MarketplaceNavTab::MiniApps,
            MarketplaceNavTab::Books,
            MarketplaceNavTab::Games,
        ]
    );
    assert_eq!(MarketplaceNavTab::Apps.localized_label("zh-CN"), "应用");
    assert_eq!(MarketplaceNavTab::Agents.localized_label("zh-CN"), "助手");
    assert_eq!(MarketplaceNavTab::Skills.localized_label("zh-CN"), "技能");
    assert_eq!(MarketplaceNavTab::MiniApps.localized_label("zh-CN"), "小程序应用");
    assert_eq!(MarketplaceNavTab::Books.localized_label("zh-CN"), "图书");
    assert_eq!(MarketplaceNavTab::Games.localized_label("zh-CN"), "游戏");

    // Workspace defaults to Marketplace and maps Books/Games/AppStore deep-links onto their Market tabs.
    let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
    assert_eq!(ws.active_section, ContentHubSection::Marketplace);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Apps);

    ws.set_section(ContentHubSection::AppStore);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::MiniApps);

    ws.set_section(ContentHubSection::Books);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Books);

    ws.set_section(ContentHubSection::Games);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Games);
}

#[test]
fn test_openbot_marketplace_catalog_exact_266_connectors_29_agents_40_skills() {
    let catalog = openbot_marketplace_catalog();
    assert_eq!(catalog.connectors.len(), 9, "must include all 9 native OpenBot connectors");
    assert_eq!(catalog.plugins.len(), 257, "must include all 257 OpenBot plugin-catalog MCP apps");
    assert_eq!(catalog.agents.len(), 29, "must include all 29 OpenBot marketplace agents");
    assert_eq!(catalog.skills.len(), 40, "must include all 40 OpenBot marketplace skills");

    // Verify exact upstream category counts shown in OpenBot Marketplace screenshots
    let state = MarketplaceHubState::new();
    let groups = state.grouped_apps("zh-CN");
    let counts: BTreeMap<&str, usize> = groups
        .iter()
        .map(|(cat, items)| (*cat, items.len()))
        .collect();
    assert_eq!(counts.get("productivity").copied(), Some(84));
    assert_eq!(counts.get("documents").copied(), Some(8));
    assert_eq!(counts.get("design").copied(), Some(25));
    assert_eq!(counts.get("research").copied(), Some(27));
    assert_eq!(counts.get("data-analytics").copied(), Some(40));
    assert_eq!(counts.get("automation").copied(), Some(18));
    assert_eq!(counts.get("coding").copied(), Some(44));
    assert_eq!(counts.get("other").copied(), Some(20));

    let total_apps: usize = counts.values().sum();
    assert_eq!(total_apps, 266);

    // Verify secondary OpenBot MarketplacePageState is also backed by the full 335-item catalog
    let secondary = MarketplacePageState::new(false);
    assert_eq!(secondary.items.len(), 9 + 257 + 29 + 40);
}

#[test]
fn test_connector_and_custom_mcp_persistence_agent_access_and_skill_install_round_trip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let rt = OpenBotHostRuntime::open(tmp.path()).expect("open runtime");

    // Start with 0 connected apps & 0 MCP servers
    assert!(rt.marketplace().list_connected_apps().is_empty());
    assert!(rt.mcp().list_servers().expect("list servers").is_empty());

    // 1. Connect native connector (Slack)
    let slack = rt
        .marketplace()
        .connect_native_connector(
            rt.mcp(),
            "slack",
            "Engineering Workspace",
            Some("xoxb-test-token"),
            BTreeMap::new(),
        )
        .expect("connect slack");
    assert_eq!(slack.app_id, "connector:slack");
    assert!(slack.mcp_server_id.is_some());

    // 2. Connect an open (zero-auth) plugin (Context7) and an API-key plugin
    let open_slug = openbot_marketplace_catalog()
        .plugins
        .iter()
        .find(|p| p.auth_kind == "open")
        .expect("open plugin exists")
        .slug
        .clone();
    let (open_rec, open_srv) = rt
        .marketplace()
        .connect_plugin_via_mcp(rt.mcp(), &open_slug, &BTreeMap::new(), None)
        .expect("connect open plugin");
    assert_eq!(open_rec.mcp_server_id.as_deref(), Some(open_srv.id.as_str()));

    // 3. Add a custom Streamable HTTP MCP server via CustomServerFormDraft parsing
    let mut form = CustomServerFormDraft::default();
    form.transport = McpTransport::Http;
    form.name.insert_text("Internal Docs MCP");
    form.url.insert_text("https://mcp.internal.example/v1");
    form.header_lines
        .insert_text("Authorization: Bearer secret-123\nX-Env: prod");
    let custom_srv = rt
        .mcp()
        .register_server(RegisterMcpServerInput {
            id: None,
            name: form.name.text.clone(),
            transport: form.transport,
            enabled: Some(true),
            command: None,
            args: Vec::new(),
            env: Vec::new(),
            env_passthrough: Vec::new(),
            working_directory: None,
            url: Some(form.url.text.clone()),
            headers: form.parsed_headers(),
        })
        .expect("register custom mcp");
    assert_eq!(custom_srv.headers.len(), 2);

    // 4. Sync into MarketplaceHubState -> `your_connected_apps()` reflects all 3 live connectors/MCPs!
    let mut ui = MarketplaceHubState::new();
    ui.connected_apps = rt.marketplace().list_connected_apps();
    ui.mcp_servers = rt.mcp().list_servers().expect("list servers");
    assert_eq!(ui.mcp_servers.len(), 3);
    assert_eq!(ui.your_connected_apps().len(), 3);
    assert!(ui.is_app_connected("connector:slack"));
    assert!(ui.is_app_connected(&open_rec.app_id));
    assert!(ui.is_app_connected(&format!("custom:{}", custom_srv.id)));

    // 5. Provision a Marketplace agent + install its bundled skills + toggle per-server access
    let agent = rt
        .agents()
        .create_agent_full(CreateAgentRequest {
            name: "Researcher".into(),
            title: "marketplace:researcher".into(),
            description: "Deep research assistant".into(),
            allow_automation: Some(true),
            computer_use: Some(true),
            ..Default::default()
        })
        .expect("create agent");

    let skill = &openbot_marketplace_catalog().skills[0];
    rt.skills()
        .save_skill(SaveSkillInput {
            agent_id: agent.id.clone(),
            slug: skill.slug.clone(),
            name: skill.name.clone(),
            description: skill.description.clone(),
            instructions: skill.skill_md.clone(),
            triggers: vec![format!("${}", skill.slug)],
            tools: Vec::new(),
            origin: Some("marketplace".into()),
            enabled: Some(true),
        })
        .expect("install skill");
    let _ = rt
        .marketplace()
        .install_item(MarketplaceTab::Skills, &skill.slug);

    assert_eq!(
        rt.skills().list_skills(&agent.id).expect("skills").len(),
        1
    );

    // Restrict custom_srv access away from agent and verify list_server_access reflects it
    rt.mcp()
        .set_server_access(&custom_srv.id, Some(Vec::new()))
        .expect("set server access");
    assert!(!rt.mcp().allows_agent(&custom_srv.id, &agent.id));
    let access_map = rt.mcp().list_server_access();
    assert_eq!(access_map.get(&custom_srv.id), Some(&Some(Vec::new())));

    // 6. Disconnect native connector & remove custom server -> cleaned from MCP gateway too
    rt.marketplace()
        .disconnect_app_via_mcp(rt.mcp(), "connector:slack")
        .expect("disconnect slack");
    rt.mcp()
        .remove_server(&custom_srv.id)
        .expect("remove custom");
    assert_eq!(rt.mcp().list_servers().expect("list servers").len(), 1);
    assert_eq!(rt.marketplace().list_connected_apps().len(), 1);

    // 7. Re-open runtime from disk and verify remaining connected app persisted across restarts
    drop(rt);
    let rt2 = OpenBotHostRuntime::open(tmp.path()).expect("reopen runtime");
    assert_eq!(rt2.marketplace().list_connected_apps().len(), 1);
    assert_eq!(rt2.mcp().list_servers().expect("list servers").len(), 1);

    // Sanity check breadcrumb route navigation on MarketplaceHubState
    ui.push_route(MarketplaceRoute::AppDetail {
        app_id: open_rec.app_id.clone(),
    });
    assert_eq!(ui.stack.len(), 2);
    assert!(ui.pop_route());
    assert_eq!(ui.stack.len(), 1);
    let _ = McpKeyValue {
        key: "K".into(),
        value: "V".into(),
    };
}

#[test]
fn test_zero_fake_install_counts_zero_fake_endpoints_and_published_apps_surface() {
    let catalog = openbot_marketplace_catalog();

    // 1. Every single catalog item starts at 0 installs (zero fabricated counts).
    assert!(
        catalog.connectors.iter().all(|c| c.installs == 0),
        "native connectors must not have hardcoded fake install counts"
    );
    assert!(
        catalog.plugins.iter().all(|p| p.installs == 0),
        "plugins must not have hardcoded fake install counts"
    );
    assert!(
        catalog.agents.iter().all(|a| a.installs == 0),
        "agents must not have hardcoded fake install counts"
    );
    assert!(
        catalog.skills.iter().all(|s| s.installs == 0),
        "skills must not have hardcoded fake install counts"
    );

    // 2. Native connector MCP registration uses authentic upstream HTTPS endpoints or real CLI commands,
    //    never synthetic `connectors.openbot.local` placeholder URLs.
    let tmp = tempfile::tempdir().expect("tempdir");
    let rt = OpenBotHostRuntime::open(tmp.path()).expect("open runtime");
    let slack = rt
        .marketplace()
        .connect_native_connector(rt.mcp(), "slack", "Acme", Some("xoxb-test"), BTreeMap::new())
        .expect("connect slack");
    assert_eq!(slack.endpoint.as_deref(), Some("https://slack.com/api"));
    let servers = rt.mcp().list_servers().expect("list servers");
    assert!(
        servers
            .iter()
            .all(|s| !s.url.contains("connectors.openbot.local")),
        "must never register synthetic connectors.openbot.local URLs"
    );

    // 3. Unverified status (`needs_sign_in`, `error`) must NEVER report as connected.
    let mut ui = MarketplaceHubState::new();
    let mut unverified = slack.clone();
    unverified.status = "needs_sign_in".to_string();
    ui.connected_apps = vec![unverified];
    assert!(
        !ui.is_app_connected("connector:slack"),
        "needs_sign_in record must NOT appear connected"
    );

    // 4. Server-published custom connectors appear seamlessly in `all_apps()` and `find_app()`.
    let published_dto = gpui_telegram_proto::marketplace::MarketplaceAppListingDto {
        app_id: "published:acme-billing".into(),
        slug: "acme-billing".into(),
        kind: "custom_published".into(),
        name: "Acme Billing MCP".into(),
        tagline: "Live billing & invoices".into(),
        zh_tagline: Some("实时账单与发票查询".into()),
        description: "Connect to Acme Billing Streamable HTTP MCP".into(),
        zh_description: None,
        category: "data-analytics".into(),
        creator_name: "alice".into(),
        version: "1.0.0".into(),
        brand_hex: "#0A84FF".into(),
        website_url: None,
        privacy_policy_url: None,
        terms_url: None,
        server_name: "acme-billing".into(),
        transport: "http".into(),
        url: Some("https://billing.acme.example/mcp".into()),
        command: None,
        args: Vec::new(),
        env: Vec::new(),
        auth_kind: "open".into(),
        auth_label: None,
        auth_fields: Vec::new(),
        auth_steps: Vec::new(),
        auth_note: None,
        auth_docs_url: None,
        auth_docs_label: None,
        prompts: Vec::new(),
        setup_kind: None,
        verified: false,
        install_count: 0,
        publisher_user_id: Some(1),
        published_at_ms: 1_700_000_000_000,
    };
    ui.published_custom_apps.push(published_dto);
    assert_eq!(ui.all_apps().len(), 267);
    assert!(ui.find_app("published:acme-billing").is_some());
}

#[test]
fn test_openbot_connector_wizard_modal_states_and_github_repo_parsing() {
    use gpui_telegram_desktop::views::content_hub::{
        ConnectorWizardModal, GitHubDevicePhase, McpOAuthPhase,
    };
    use openbot_runtime::platform::marketplace::ConnectedAppRecord;

    let mut ui = MarketplaceHubState::new();
    let mut meta = BTreeMap::new();
    meta.insert("github_login".to_string(), "bhrum".to_string());
    meta.insert(
        "github_repos_json".to_string(),
        r#"[{"fullName":"bhrumom/gpui-telegram","private":true},{"fullName":"nightly-labs/openbot","private":false}]"#.to_string(),
    );
    ui.connected_apps.push(ConnectedAppRecord {
        app_id: "connector:github".to_string(),
        kind: "connector".to_string(),
        name: "GitHub".to_string(),
        status: "connected".to_string(),
        account_label: Some("@bhrum".to_string()),
        endpoint: Some("https://api.github.com".to_string()),
        mcp_server_id: Some("connector-github".to_string()),
        metadata: meta,
        discovered_tools: Vec::new(),
        last_error: None,
        verified_at: Some("2026-11-29T00:00:00Z".to_string()),
        connected_at: "2026-11-29T00:00:00Z".to_string(),
    });

    assert_eq!(ui.github_login_for_connected().as_deref(), Some("bhrum"));
    let repos = ui.github_repos_for_connected();
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0].full_name, "bhrumom/gpui-telegram");
    assert!(repos[0].private);
    assert_eq!(repos[1].full_name, "nightly-labs/openbot");
    assert!(!repos[1].private);

    // Open GitHub Device Activation modal & verify clean close/reset
    ui.wizard_primary.insert_text("ghp_draft");
    ui.wizard_callback.insert_text("http://127.0.0.1:28417/mcp-auth?code=1");
    ui.wizard_modal = Some(ConnectorWizardModal::GitHubDevice {
        phase: GitHubDevicePhase::CodeReady,
        user_code: "A729-1F33".to_string(),
        verification_uri: "https://github.com/login/device".to_string(),
        copied: false,
        login: None,
        repo_count: 0,
        error: None,
        show_pat_fallback: false,
    });
    assert!(ui.wizard_modal.is_some());
    ui.close_wizard_modal();
    assert!(ui.wizard_modal.is_none());
    assert!(ui.wizard_primary.text.is_empty());
    assert!(ui.wizard_callback.text.is_empty());

    // Open MCP OAuth Sign-In modal & verify tab switch closes modal cleanly
    ui.wizard_modal = Some(ConnectorWizardModal::McpOAuthSignIn {
        app_id: "plugin:notion".to_string(),
        slug: "notion".to_string(),
        name: "Notion".to_string(),
        brand_hex: "#000000".to_string(),
        phase: McpOAuthPhase::WaitingBrowser,
        authorize_url: Some("https://mcp.notion.com/authorize".to_string()),
        copied_link: false,
        show_paste_callback: false,
        show_token_fallback: false,
        tool_count: 0,
        error: None,
    });
    ui.select_tab(MarketplaceNavTab::Skills);
    assert!(ui.wizard_modal.is_none());

    // Verify every single one of the 266 apps in the OpenBot catalog has a valid auth routing mode
    let cat = openbot_marketplace_catalog();
    assert_eq!(cat.connectors.len(), 9);
    for c in &cat.connectors {
        assert!(
            matches!(
                c.connector_id.as_str(),
                "github"
                    | "slack"
                    | "discord"
                    | "telegram"
                    | "whatsapp"
                    | "onepassword"
                    | "bitwarden"
                    | "protonpass"
                    | "x"
            ),
            "Unexpected native connector id: {}",
            c.connector_id
        );
    }
    assert_eq!(cat.plugins.len(), 257);
    for p in &cat.plugins {
        assert!(
            matches!(p.auth_kind.as_str(), "open" | "link" | "key" | "local"),
            "Unexpected plugin auth_kind {} for {}",
            p.auth_kind,
            p.slug
        );
    }
}

#[test]
fn test_github_web_oauth_modal_config_and_fresh_server_repo_precedence() {
    use gpui_telegram_desktop::views::content_hub::marketplace_view::github_disconnected_card_copy;
    use gpui_telegram_desktop::views::content_hub::{ConnectorOAuthPhase, ConnectorWizardModal};
    use gpui_telegram_proto::marketplace::{
        MarketplaceConnectionDto, MarketplaceOAuthConfigResponse,
    };
    use openbot_runtime::platform::marketplace::ConnectedAppRecord;

    let mut ui = MarketplaceHubState::new();
    assert!(!ui.github_oauth_enabled());
    let (zh_dev_h, zh_dev_b, _) = github_disconnected_card_copy("zh-CN", ui.github_oauth_enabled());
    assert!(zh_dev_h.contains("设备授权") && zh_dev_b.contains("8 位验证码"));
    let (en_dev_h, en_dev_b, _) = github_disconnected_card_copy("en", ui.github_oauth_enabled());
    assert!(en_dev_h.contains("Device Flow") && en_dev_b.contains("8-character code"));

    ui.oauth_config = Some(MarketplaceOAuthConfigResponse {
        github_client_id: "Iv23liL2h8S0YhSRlDgh".to_string(),
        github_app_slug: "fabushi-ai".to_string(),
        github_oauth_enabled: true,
        slack_oauth_enabled: false,
        discord_oauth_enabled: false,
        telegram_bot_username: None,
        mcp_client_metadata_url: None,
        public_base_url: "https://connect.ombhrum.com".to_string(),
    });
    assert!(ui.github_oauth_enabled());
    let (zh_web_h, zh_web_b, _) = github_disconnected_card_copy("zh-CN", ui.github_oauth_enabled());
    assert!(zh_web_h.contains("浏览器") && zh_web_b.contains("无需输入验证码"));
    let (en_web_h, en_web_b, _) = github_disconnected_card_copy("en", ui.github_oauth_enabled());
    assert!(en_web_h.contains("browser") && en_web_b.contains("no verification code needed"));

    // Open one-click GitHubOAuth modal and verify clean close/reset.
    ui.wizard_modal = Some(ConnectorWizardModal::GitHubOAuth {
        phase: ConnectorOAuthPhase::WaitingBrowser,
        authorize_url: Some("https://github.com/login/oauth/authorize?client_id=Iv23".to_string()),
        login: None,
        repo_count: 0,
        error: None,
        show_pat_fallback: false,
    });
    assert!(ui.wizard_modal.is_some());
    ui.close_wizard_modal();
    assert!(ui.wizard_modal.is_none());

    // Stale local record has only org repo; fresher server probe has personal + org repos -> server must win!
    let mut local_meta = BTreeMap::new();
    local_meta.insert("github_login".to_string(), "@old_local".to_string());
    local_meta.insert(
        "github_repos_json".to_string(),
        r#"[{"fullName":"bhrumom/gpui-telegram","private":false}]"#.to_string(),
    );
    ui.connected_apps.push(ConnectedAppRecord {
        app_id: "connector:github".to_string(),
        kind: "connector".to_string(),
        name: "GitHub".to_string(),
        status: "connected".to_string(),
        account_label: Some("@old_local".to_string()),
        endpoint: Some("https://api.githubcopilot.com/mcp/".to_string()),
        mcp_server_id: Some("openbot-github".to_string()),
        metadata: local_meta,
        discovered_tools: Vec::new(),
        last_error: None,
        verified_at: Some("2026-11-29T00:00:00Z".to_string()),
        connected_at: "2026-11-29T00:00:00Z".to_string(),
    });

    let mut server_meta = BTreeMap::new();
    server_meta.insert("github_login".to_string(), "@bhrum".to_string());
    server_meta.insert(
        "github_repos_json".to_string(),
        r#"[{"fullName":"bhrum/personal-app","private":true},{"fullName":"bhrumom/gpui-telegram","private":false}]"#.to_string(),
    );
    ui.server_connections.insert(
        "connector:github".to_string(),
        MarketplaceConnectionDto {
            app_id: "connector:github".to_string(),
            kind: "connector".to_string(),
            name: "GitHub".to_string(),
            status: "connected".to_string(),
            account_label: Some("@bhrum".to_string()),
            endpoint: Some("https://api.githubcopilot.com/mcp/".to_string()),
            transport: "http".to_string(),
            mcp_server_id: Some("openbot-github".to_string()),
            discovered_tools: Vec::new(),
            last_error: None,
            metadata: server_meta,
            connected_at_ms: 1_900_000_000_000,
            verified_at_ms: Some(1_900_000_000_000),
        },
    );

    assert_eq!(ui.github_login_for_connected().as_deref(), Some("bhrum"));
    assert_eq!(ui.connection_account_label("connector:github"), Some("@bhrum"));
    let repos = ui.github_repos_for_connected();
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0].full_name, "bhrum/personal-app");
    assert_eq!(repos[1].full_name, "bhrumom/gpui-telegram");
}

#[test]
fn test_github_connector_and_marketplace_scroll_canvas_responsive_layout_contract() {
    use openbot_runtime::platform::marketplace::ConnectedAppRecord;

    // 1. Every centered `max_w(OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH)` scroll canvas across
    //    Marketplace & Content Hub must use a 1-column CSS Grid (`.grid().grid_cols(1)`)
    //    rather than `.flex().flex_col()` directly inside a `Display::Block` scroll viewport.
    //    In GPUI 0.2.2 + Taffy 0.9.0, a `flex_col` child of a Block scroll container poisons
    //    `final_layout_entry` during `determine_content_based_container_width`'s MinContent pass,
    //    collapsing `.w_full()` notice banners and overflowing cards past the 880px / window edge.
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let content_hub_dir = manifest_dir.join("src/views/content_hub");
    for rel in [
        "marketplace_view.rs",
        "creations_view.rs",
        "music_view.rs",
        "app_store_view.rs",
        "books_view.rs",
        "games_view.rs",
    ] {
        let src = std::fs::read_to_string(content_hub_dir.join(rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let needle = ".max_w(px(OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH))";
        let pos = src
            .find(needle)
            .unwrap_or_else(|| panic!("{rel} missing {needle}"));
        let window = &src[pos..src.len().min(pos + 240)];
        assert!(
            window.contains(".grid()") && window.contains(".grid_cols(1)"),
            "{rel} centered 880px scroll canvas must use `.grid().grid_cols(1)` to prevent Taffy 0.9.0 cache-poisoning overflow; saw:\n{window}"
        );
        assert!(
            !window.contains(".flex_col()"),
            "{rel} centered 880px scroll canvas must not use `.flex_col()` directly inside the Block scroll viewport; saw:\n{window}"
        );
    }

    let marketplace_src = std::fs::read_to_string(content_hub_dir.join("marketplace_view.rs"))
        .expect("read marketplace_view.rs");
    let scroll_pos = marketplace_src
        .find(".id(\"openbot-marketplace-body-scroll\")")
        .expect("marketplace body scroll id");
    let scroll_snippet = &marketplace_src[scroll_pos..marketplace_src.len().min(scroll_pos + 260)];
    assert!(
        scroll_snippet.contains(".min_w(px(0.0))")
            && scroll_snippet.contains(".overflow_x_hidden()"),
        "openbot-marketplace-body-scroll must clamp min_w(0) and hide horizontal overflow"
    );

    let detail_pos = marketplace_src
        .find("fn render_app_detail_page(")
        .expect("render_app_detail_page");
    let native_pos = marketplace_src
        .find("fn render_native_connector_setup_card(")
        .expect("render_native_connector_setup_card");
    let detail_section = &marketplace_src[detail_pos..native_pos];
    let native_section = &marketplace_src[native_pos..marketplace_src.len().min(native_pos + 18_000)];
    assert!(
        detail_section.contains(".flex_wrap()"),
        "render_app_detail_page hero/actions rows must flex_wrap on narrow viewports"
    );
    assert!(
        native_section.contains(".flex_wrap()"),
        "render_native_connector_setup_card rows must flex_wrap on narrow viewports"
    );

    let primitives_src = std::fs::read_to_string(content_hub_dir.join("apple_primitives.rs"))
        .expect("read apple_primitives.rs");
    assert!(
        primitives_src.contains(".overflow_x_hidden()"),
        "openbot_marketplace_shell body scroll must hide horizontal overflow"
    );
    let primary_cta_pos = primitives_src
        .find("pub(crate) fn openbot_primary_cta_btn(")
        .expect("openbot_primary_cta_btn");
    let secondary_btn_pos = primitives_src
        .find("pub(crate) fn openbot_secondary_btn(")
        .expect("openbot_secondary_btn");
    assert!(
        primitives_src[primary_cta_pos..secondary_btn_pos].contains(".flex_shrink_0()"),
        "openbot_primary_cta_btn must prevent button text squishing with flex_shrink_0"
    );
    assert!(
        primitives_src[secondary_btn_pos..primitives_src.len().min(secondary_btn_pos + 900)]
            .contains(".flex_shrink_0()"),
        "openbot_secondary_btn must prevent button text squishing with flex_shrink_0"
    );

    // 2. Verify GitHub connector detail route & banner/repository states on ContentHubWorkspace.
    let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
    ws.set_section(ContentHubSection::Marketplace);
    ws.marketplace.push_route(MarketplaceRoute::AppDetail {
        app_id: "connector:github".to_string(),
    });
    ws.marketplace.notice_banner = Some("已断开连接：GitHub".to_string());
    assert_eq!(
        ws.marketplace.current_route(),
        &MarketplaceRoute::AppDetail {
            app_id: "connector:github".to_string()
        }
    );
    assert!(ws.marketplace.find_app("connector:github").is_some());
    assert!(!ws.marketplace.is_app_connected("connector:github"));

    let mut meta = BTreeMap::new();
    meta.insert("github_login".to_string(), "bhrum".to_string());
    meta.insert(
        "github_repos_json".to_string(),
        r#"[{"fullName":"bhrumom/gpui-telegram","private":true},{"fullName":"nightly-labs/very-long-repository-name-for-responsive-truncation-check","private":false}]"#.to_string(),
    );
    ws.marketplace.connected_apps.push(ConnectedAppRecord {
        app_id: "connector:github".to_string(),
        kind: "connector".to_string(),
        name: "GitHub".to_string(),
        status: "connected".to_string(),
        account_label: Some("@bhrum".to_string()),
        endpoint: Some("https://api.githubcopilot.com/mcp/".to_string()),
        mcp_server_id: Some("openbot-github".to_string()),
        metadata: meta,
        discovered_tools: Vec::new(),
        last_error: None,
        verified_at: Some("2026-11-30T00:00:00Z".to_string()),
        connected_at: "2026-11-30T00:00:00Z".to_string(),
    });
    assert!(ws.marketplace.is_app_connected("connector:github"));
    assert_eq!(ws.marketplace.github_repos_for_connected().len(), 2);
}

#[test]
fn sync_openbot_marketplace_surfaces_needs_reauth_connector_health_in_mcp_registry() {
    use gpui_telegram_agent::mcp::McpRegistry;
    use gpui_telegram_desktop::views::app_shell::shell_marketplace::sync_openbot_marketplace_into_mcp_registry;
    use gpui_telegram_proto::marketplace::MarketplaceConnectionDto;
    use std::sync::{Arc, RwLock};

    let reg = Arc::new(RwLock::new(McpRegistry::new()));
    let mut server_conns = BTreeMap::new();
    server_conns.insert(
        "connector:github".to_string(),
        MarketplaceConnectionDto {
            app_id: "connector:github".to_string(),
            kind: "connector".to_string(),
            name: "GitHub".to_string(),
            status: "needs_reauth".to_string(),
            account_label: Some("@bhrum".to_string()),
            endpoint: Some("https://api.github.com".to_string()),
            transport: "http".to_string(),
            mcp_server_id: Some("openbot-github".to_string()),
            metadata: BTreeMap::new(),
            discovered_tools: Vec::new(),
            last_error: Some("GitHub API HTTP 401: Bad credentials".to_string()),
            connected_at_ms: 1_700_000_000_000,
            verified_at_ms: Some(1_700_000_100_000),
        },
    );

    let tool_count = sync_openbot_marketplace_into_mcp_registry(&reg, None, &server_conns, None, None);
    assert!(tool_count > 0, "native GitHub tools stay callable so 401 auto-emits reconnect card");

    let guard = reg.read().unwrap();
    let integ = guard
        .get_integration("connector:github")
        .expect("needs_reauth connector must be exposed in McpRegistry");
    assert_eq!(integ.status, "needs_reauth");
    assert_eq!(integ.health_state, "needs_reauth");
    assert!(integ.requires_reauth);
    assert!(integ.has_issue());
    assert_eq!(integ.error_code.as_deref(), Some("http_401_bad_credentials"));
    assert!(
        integ
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("401")
    );
    assert!(
        integ
            .render_prompt_line()
            .contains("ISSUE[needs_reauth/http_401_bad_credentials]"),
        "unexpected prompt line: {}",
        integ.render_prompt_line()
    );
}




