//! End-to-end verification tests for unified Fabushi Marketplace alignment (`openbot_marketplace_alignment_tests`):
//! 1. Removal of `McpTools`, `Schedule`, and standalone `Music`/`Books`/`Games` entries from the left rail, More menu, and persisted pins.
//! 2. Consolidation of Marketplace below `Skills` to `MiniApps` (`小程序应用`, with Games integrated as a first-class MiniApp category).
//! 3. Full 266-app / 29-agent / 40-skill catalog parity backed directly by `fabushi_harness::marketplace`
//!    (zero `openbot_runtime` or `openbot_storage` dependencies).

use std::collections::BTreeMap;
use std::sync::Arc;

use fabushi_harness::marketplace::{McpKeyValue, McpTransport, openbot_marketplace_catalog};
use gpui_telegram_agent::mcp::registry::McpRegistry;
use gpui_telegram_desktop::theme::TdesktopThemePalette;
use gpui_telegram_desktop::views::app_shell::shell_marketplace::sync_openbot_marketplace_into_mcp_registry;
use gpui_telegram_desktop::views::apple_sidebar::{
    AppleAppSidebar, AppleSidebarSection, DEFAULT_PINNED_SECTIONS, PINNABLE_SECTIONS,
    load_page_rail_pins, sanitize_pinned_sections,
};
use gpui_telegram_desktop::views::content_hub::app_store_view::{
    MINIAPP_QUICK_CATEGORY_FILTERS, localized_miniapp_category_label,
};
use gpui_telegram_desktop::views::content_hub::miniapp_publish_modal::{
    MINIAPP_PUBLISH_CATEGORY_CHIPS, MiniAppPublishModalState,
};
use gpui_telegram_desktop::views::content_hub::{
    ContentHubSection, ContentHubWorkspace, CustomServerFormDraft, MarketplaceHubState,
    MarketplaceNavTab, MarketplaceRoute,
};
use parking_lot::RwLock;

#[test]
fn test_mcp_tools_and_schedule_entries_removed_and_content_verticals_moved_to_marketplace() {
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::McpTools));
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Schedule));
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Workflows));
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Scenes));
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Music));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::McpTools));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Schedule));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Workflows));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Scenes));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Music));
    assert!(!AppleSidebarSection::McpTools.is_pinnable());
    assert!(!AppleSidebarSection::Schedule.is_pinnable());
    assert!(!AppleSidebarSection::Workflows.is_pinnable());
    assert!(!AppleSidebarSection::Scenes.is_pinnable());
    assert!(!AppleSidebarSection::Music.is_pinnable());

    assert_eq!(
        DEFAULT_PINNED_SECTIONS,
        [
            AppleSidebarSection::Community,
            AppleSidebarSection::RemoteComputer,
        ]
    );
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Books));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Games));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::AppStore));

    let rail = AppleAppSidebar::new(TdesktopThemePalette::default(), "zh-CN");
    let layout = rail.compute_layout(900.0);
    assert!(layout.bottom_items.marketplace_visible);
    assert!(layout.bottom_items.help_visible);
    assert!(layout.bottom_items.settings_visible);
    assert_eq!(
        AppleSidebarSection::Marketplace.localized_label("zh-CN"),
        "插件"
    );
    assert_eq!(
        AppleSidebarSection::Marketplace.localized_label("en"),
        "Plugins"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("openbot-page-rail-pins-v1.json"),
        r#"{"version":3,"pinned_sections":["workflows","community","scenes","books","games","app_store","mcp_tools","schedule","music","browser"]}"#,
    )
    .expect("write legacy pins");
    assert_eq!(
        load_page_rail_pins(tmp.path()),
        vec![
            AppleSidebarSection::Community,
            AppleSidebarSection::Browser,
        ]
    );

    assert_eq!(
        sanitize_pinned_sections(vec![
            AppleSidebarSection::McpTools,
            AppleSidebarSection::Schedule,
            AppleSidebarSection::Scenes,
            AppleSidebarSection::Books,
            AppleSidebarSection::Music,
            AppleSidebarSection::Games,
            AppleSidebarSection::AppStore,
            AppleSidebarSection::Marketplace,
            AppleSidebarSection::Workflows,
            AppleSidebarSection::Usage,
        ]),
        vec![AppleSidebarSection::Usage]
    );
}

#[test]
fn test_marketplace_sidebar_separates_connector_apps_from_miniapps_books_and_games() {
    assert_eq!(
        MarketplaceNavTab::PRIMARY_TABS,
        [
            MarketplaceNavTab::Plugins,
            MarketplaceNavTab::Apps,
            MarketplaceNavTab::Agents,
            MarketplaceNavTab::Skills,
        ]
    );
    assert_eq!(
        MarketplaceNavTab::MEDIA_STORE_TABS,
        [MarketplaceNavTab::MiniApps, MarketplaceNavTab::Plugins]
    );
    assert!(!MarketplaceNavTab::MEDIA_STORE_TABS.contains(&MarketplaceNavTab::Books));
    assert!(!MarketplaceNavTab::MEDIA_STORE_TABS.contains(&MarketplaceNavTab::Games));
    assert_eq!(MarketplaceNavTab::MiniApps.localized_label("zh-CN"), "小程序");
    assert_eq!(MarketplaceNavTab::MiniApps.localized_label("en"), "Mini Apps");
    assert_eq!(MarketplaceNavTab::Plugins.localized_label("zh-CN"), "插件");
    assert_eq!(MarketplaceNavTab::Plugins.localized_label("en"), "Plugins");

    let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
    assert_eq!(ws.active_section, ContentHubSection::Marketplace);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Plugins);

    // Explicit section switch Marketplace -> AppStore selects MiniApps (rendered under Apps).
    ws.set_section(ContentHubSection::AppStore);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::MiniApps);

    // Same-section refresh while active_tab is Plugins must preserve Plugins tab.
    ws.marketplace.active_tab = MarketplaceNavTab::Plugins;
    ws.set_section(ContentHubSection::AppStore);
    assert_eq!(
        ws.marketplace.active_tab,
        MarketplaceNavTab::Plugins,
        "AppStore section refresh must preserve active Plugins tab"
    );
    let draft = CustomServerFormDraft::default();
    assert_eq!(draft.transport, McpTransport::Http);
    let _kv = McpKeyValue {
        key: "X-Key".to_string(),
        value: "val".to_string(),
    };
    assert_eq!(
        ws.marketplace.stack.first().cloned(),
        Some(MarketplaceRoute::Browse)
    );
}

#[test]
fn test_miniapp_game_category_integration_and_publish_quick_chips() {
    assert!(MINIAPP_QUICK_CATEGORY_FILTERS.contains(&"game"));
    assert!(MINIAPP_QUICK_CATEGORY_FILTERS.contains(&"tool"));
    assert_eq!(localized_miniapp_category_label("game", "zh-CN"), "游戏");
    assert_eq!(localized_miniapp_category_label("小游戏", "zh-CN"), "游戏");
    assert_eq!(localized_miniapp_category_label("tool", "zh-CN"), "工具");
    assert_eq!(localized_miniapp_category_label("utilities", "zh-CN"), "工具");
    assert_eq!(localized_miniapp_category_label("game", "en"), "Games");
    assert_eq!(localized_miniapp_category_label("tool", "en"), "Tools");

    assert!(MINIAPP_PUBLISH_CATEGORY_CHIPS.iter().any(|&(slug, _, _)| slug == "game"));
    assert!(MINIAPP_PUBLISH_CATEGORY_CHIPS.iter().any(|&(slug, _, _)| slug == "tool"));

    let mut modal = MiniAppPublishModalState::default();
    modal.select_quick_category("game");
    assert_eq!(modal.site_category.text, "game");
    assert_eq!(modal.build_website_overrides().category.as_deref(), Some("game"));

    modal.site_category.set_text("游戏".to_string());
    assert_eq!(modal.build_website_overrides().category.as_deref(), Some("game"));

    modal.select_quick_category("utilities");
    assert_eq!(modal.site_category.text, "tool");
    assert_eq!(modal.build_website_overrides().category.as_deref(), Some("tool"));

    // Guardrail: App Store / MiniApps must no longer render cross-vertical standalone Books/Music/Games jumps.
    let app_store_src = include_str!("../src/views/content_hub/app_store_view.rs");
    assert!(!app_store_src.contains("跨板块精品推荐"));
    assert!(!app_store_src.contains("ContentHubSection::Books"));
    assert!(!app_store_src.contains("ContentHubSection::Music"));
    assert!(!app_store_src.contains("ContentHubSection::Games"));
}

#[test]
fn test_fabushi_marketplace_catalog_exact_266_connectors_29_agents_40_skills_and_mcp_sync() {
    let catalog = openbot_marketplace_catalog();
    assert_eq!(catalog.connectors.len(), 9);
    assert_eq!(catalog.plugins.len(), 257);
    assert_eq!(catalog.agents.len(), 29);
    assert_eq!(catalog.skills.len(), 40);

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
    assert_eq!(counts.values().sum::<usize>(), 266);

    let registry = Arc::new(RwLock::new(McpRegistry::new()));
    let synced =
        sync_openbot_marketplace_into_mcp_registry(&registry, None, &BTreeMap::new(), None, None);
    assert_eq!(synced, 0);

    let mut conns = BTreeMap::new();
    conns.insert(
        "plugin:figma".to_string(),
        gpui_telegram_proto::marketplace::MarketplaceConnectionDto {
            app_id: "plugin:figma".to_string(),
            kind: "plugin".to_string(),
            name: "Figma".to_string(),
            status: "connected".to_string(),
            account_label: Some("http://127.0.0.1:3845/mcp".to_string()),
            endpoint: Some("http://127.0.0.1:3845/mcp".to_string()),
            transport: "local_http".to_string(),
            mcp_server_id: Some("desktop_mkt_plugin_figma".to_string()),
            discovered_tools: vec![gpui_telegram_proto::marketplace::MarketplaceToolSchemaDto {
                name: "figma_get_node".to_string(),
                description: "Inspect selected Figma node".to_string(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            last_error: None,
            metadata: BTreeMap::from([("local_only".to_string(), "true".to_string())]),
            connected_at_ms: 1_700_000_000_000,
            verified_at_ms: Some(1_700_000_000_000),
        },
    );
    conns.insert(
        "connector:github".to_string(),
        gpui_telegram_proto::marketplace::MarketplaceConnectionDto {
            app_id: "connector:github".to_string(),
            kind: "connector".to_string(),
            name: "GitHub".to_string(),
            status: "needs_reauth".to_string(),
            account_label: Some("alice".to_string()),
            endpoint: Some("https://api.github.com".to_string()),
            transport: "http".to_string(),
            mcp_server_id: Some("mkt_u1_connector_github".to_string()),
            discovered_tools: vec![gpui_telegram_proto::marketplace::MarketplaceToolSchemaDto {
                name: "github_list_repos".to_string(),
                description: "List repos".to_string(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            last_error: Some("GitHub API HTTP 401: Bad credentials".to_string()),
            metadata: BTreeMap::new(),
            connected_at_ms: 1_700_000_000_000,
            verified_at_ms: None,
        },
    );

    let synced_live =
        sync_openbot_marketplace_into_mcp_registry(&registry, None, &conns, None, None);
    assert_eq!(synced_live, 1, "only healthy connected apps count as live");

    let reg = registry.read();
    assert!(
        reg.get("figma_get_node").is_some(),
        "healthy local_http Figma tool must be registered in McpRegistry"
    );
    assert!(
        reg.get("github_list_repos").is_none(),
        "unhealthy needs_reauth connector must not register active tools"
    );
    let gh = reg
        .get_integration("connector:github")
        .expect("unhealthy integration summary must be preserved for diagnostics");
    assert!(gh.has_issue());
    assert!(gh.requires_reauth);
    let figma = reg
        .get_integration("plugin:figma")
        .expect("healthy Figma integration summary must be registered");
    assert!(figma.is_healthy());
    assert_eq!(figma.tool_names, vec!["figma_get_node".to_string()]);
}

#[test]
fn test_connector_detail_hero_and_action_groups_avoid_taffy_block_wrap_overlap() {
    // Verify Telegram & GitHub connector detail routes hydrate cleanly.
    let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
    let tg = ws
        .marketplace
        .find_app("connector:telegram")
        .expect("telegram connector must exist in catalog");
    assert_eq!(tg.name(), "Telegram");
    assert!(!ws.marketplace.is_app_connected("connector:telegram"));
    ws.marketplace.open_setup_for_app("connector:telegram");
    ws.marketplace.push_route(MarketplaceRoute::AppDetail {
        app_id: "connector:telegram".to_string(),
    });
    assert_eq!(
        ws.marketplace.current_route(),
        &MarketplaceRoute::AppDetail {
            app_id: "connector:telegram".to_string(),
        }
    );

    // Source-level layout invariants guarding against GPUI 0.2.2 / Taffy 0.9.0
    // `block::determine_content_based_container_width` MinContent layout clobbering,
    // which previously stacked "复制链接" above "连接" and overlapped the setup card below.
    let src = include_str!("../src/views/content_hub/marketplace_view.rs");
    assert!(
        !src.contains(".child(div().flex_shrink_0().child(header_actions))"),
        "header_actions must be a direct flex item of the hero row, never wrapped in a Display::Block div"
    );
    assert!(
        !src.contains(".child(div().flex_shrink_0().child(status_pill))"),
        "status_pill already has flex_shrink_0 and must not be wrapped in a Display::Block div"
    );
    assert!(
        src.contains(".child(header_actions)"),
        "hero row must mount header_actions directly"
    );

    // Ensure no `.flex_shrink_0()` compact action button cluster in marketplace_view.rs uses `.flex_wrap()`.
    let lines: Vec<&str> = src.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.contains(".flex_wrap()") {
            let start = idx.saturating_sub(3);
            let window = lines[start..=idx].join("\n");
            assert!(
                !window.contains(".flex_shrink_0()"),
                "compact flex_shrink_0() button cluster near marketplace_view.rs:{} must not use .flex_wrap() (let the enclosing full-width row wrap instead)",
                idx + 1
            );
        }
    }
}

