//! End-to-end verification tests for unified Fabushi Marketplace alignment (`openbot_marketplace_alignment_tests`):
//! 1. Removal of `McpTools` and `Schedule` entry points from the left rail, More menu, and persisted pins.
//! 2. Relocation of `Books`, `Games`, and `MiniApps` into Marketplace strictly below `Skills`.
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
use gpui_telegram_desktop::views::content_hub::{
    ContentHubSection, ContentHubWorkspace, CustomServerFormDraft, MarketplaceHubState,
    MarketplaceNavTab, MarketplaceRoute,
};
use parking_lot::RwLock;

#[test]
fn test_mcp_tools_and_schedule_entries_removed_and_content_verticals_moved_to_marketplace() {
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::McpTools));
    assert!(!DEFAULT_PINNED_SECTIONS.contains(&AppleSidebarSection::Schedule));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::McpTools));
    assert!(!PINNABLE_SECTIONS.contains(&AppleSidebarSection::Schedule));
    assert!(!AppleSidebarSection::McpTools.is_pinnable());
    assert!(!AppleSidebarSection::Schedule.is_pinnable());

    assert_eq!(
        DEFAULT_PINNED_SECTIONS,
        [
            AppleSidebarSection::Workflows,
            AppleSidebarSection::Community,
            AppleSidebarSection::Music,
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
        "市场"
    );
    assert_eq!(
        AppleSidebarSection::Marketplace.localized_label("en"),
        "Marketplace"
    );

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
    assert_eq!(
        MarketplaceNavTab::PRIMARY_TABS,
        [
            MarketplaceNavTab::Apps,
            MarketplaceNavTab::Agents,
            MarketplaceNavTab::Skills,
        ]
    );
    assert_eq!(
        MarketplaceNavTab::MEDIA_STORE_TABS,
        [
            MarketplaceNavTab::MiniApps,
            MarketplaceNavTab::Books,
            MarketplaceNavTab::Games,
        ]
    );

    let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
    assert_eq!(ws.active_section, ContentHubSection::Marketplace);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Apps);

    ws.set_section(ContentHubSection::AppStore);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::MiniApps);

    ws.set_section(ContentHubSection::Books);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Books);

    ws.set_section(ContentHubSection::Games);
    assert_eq!(ws.marketplace.active_tab, MarketplaceNavTab::Games);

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
}
