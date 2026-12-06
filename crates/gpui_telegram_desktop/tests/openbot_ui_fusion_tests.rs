//! Unified Fabushi Desktop UI Fusion & Layout Contract Tests (CI target `openbot_ui_fusion_tests`).

use gpui_telegram_desktop::theme::openbot_palette::{OpenBotColorScheme, OpenBotPalette};
use gpui_telegram_desktop::views::apple_sidebar::OPENBOT_PAGE_RAIL_WIDTH;
use gpui_telegram_desktop::views::canonical_composer::{MAX_COMPOSER_HEIGHT, MIN_COMPOSER_HEIGHT};
use gpui_telegram_desktop::views::chat_sidebar::{
    DEFAULT_WIDTH as CHAT_SIDEBAR_DEFAULT_WIDTH, ROW_HEIGHT,
};
use gpui_telegram_desktop::views::context_inspector::DRAWER_WIDTH as INSPECTOR_DRAWER_WIDTH;
use gpui_telegram_desktop::views::nav_rail::{NAV_RAIL_WIDTH, NavDestination, NavRail};
use gpui_telegram_desktop::views::openbot::agent_studio::{
    GlobalSearchResultItem, GlobalSearchSectionKind, GlobalSearchState, GlobalSearchTab,
    compute_global_search_modal_layout,
};
use gpui_telegram_desktop::views::openbot::channel_editor::{
    CHANNEL_ICON_CATALOG, CHANNEL_INSTRUCTIONS_MAX_LEN, CHANNEL_NAME_MAX_LEN, ChannelEditorState,
};
use gpui_telegram_desktop::views::openbot::command_palette::{
    CommandPaletteState, PaletteScope, ShortcutChord, build_default_overlay_stack,
};
use gpui_telegram_desktop::views::openbot::composer::ComposerAddMenuItem;
use gpui_telegram_desktop::views::openbot::conversation::compute_message_preview;
use gpui_telegram_desktop::views::openbot::diff_panel::{DiffPanelState, DiffScopeTab};
use gpui_telegram_desktop::views::openbot::secondary_pages::{
    LibraryPanelState, MachineResourcesMetrics, StorageUsageMetrics, UsageAndCreditsState,
};
use gpui_telegram_desktop::views::openbot::shell_state::{
    OpenBotPage, OpenBotShellState, UsageTone,
};
use gpui_telegram_desktop::views::openbot::side_panel::{
    OPENBOT_SIDE_PANEL_HEADER_HEIGHT, SidePanelPaneKind, SidePanelState,
};
use gpui_telegram_desktop::views::openbot::ui_probe::{ALL_UI_PROBE_SCENARIOS, evaluate_ui_probe};
use gpui_telegram_desktop::views::openbot::workspace_shell::OpenBotWorkspaceShell;
use gpui_telegram_desktop::views::stage::cards::text_card::{
    MSG_MAX_WIDTH as TEXT_CARD_MAX_W, MSG_MIN_WIDTH as TEXT_CARD_MIN_W,
};
use gpui_telegram_desktop::views::stage::history_element::{MSG_MAX_WIDTH, MSG_MIN_WIDTH};

#[test]
fn r5_layout_contracts_and_palette_tokens_remain_exact() {
    assert!((NAV_RAIL_WIDTH - 52.0).abs() < f32::EPSILON);
    assert!((OPENBOT_PAGE_RAIL_WIDTH - 52.0).abs() < f32::EPSILON);
    assert!((CHAT_SIDEBAR_DEFAULT_WIDTH - 288.0).abs() < f32::EPSILON);
    assert!((ROW_HEIGHT - 62.0).abs() < f32::EPSILON);
    assert!((INSPECTOR_DRAWER_WIDTH - 320.0).abs() < f32::EPSILON);
    assert!((MSG_MIN_WIDTH - 160.0).abs() < f32::EPSILON);
    assert!((MSG_MAX_WIDTH - 430.0).abs() < f32::EPSILON);
    assert!((TEXT_CARD_MIN_W - 160.0).abs() < f32::EPSILON);
    assert!((TEXT_CARD_MAX_W - 430.0).abs() < f32::EPSILON);
    assert!(MIN_COMPOSER_HEIGHT < MAX_COMPOSER_HEIGHT);
    assert!(OPENBOT_SIDE_PANEL_HEADER_HEIGHT > 0.0);

    let dark = OpenBotPalette::for_scheme(OpenBotColorScheme::Dark);
    let light = OpenBotPalette::for_scheme(OpenBotColorScheme::Light);
    assert_eq!(dark.token_count(), 58);
    assert_eq!(light.token_count(), 58);
}

#[test]
fn shared_fabushi_search_composer_diff_and_side_panel_models_work() {
    let mut rail = NavRail::new();
    rail.select(NavDestination::Chats);
    assert!(rail.is_active(NavDestination::Chats));

    let mut search = GlobalSearchState::new(false);
    search.results = vec![GlobalSearchResultItem {
        id: "bot-1".to_string(),
        section: GlobalSearchSectionKind::Agents,
        title: "Fabushi Coder".to_string(),
        subtitle: "Rust assistant".to_string(),
        badge: None,
        avatar_seed: Some("fabushi-coder".to_string()),
        shortcut_hint: None,
    }];
    search.active_tab = GlobalSearchTab::All;
    assert_eq!(search.flat_filtered_results().len(), 1);
    let layout = compute_global_search_modal_layout(1280.0, 800.0, true);
    assert!(layout.width_px > 0.0);

    let bot_items = ComposerAddMenuItem::items_for_peer(true, false);
    assert_eq!(bot_items.len(), 6);
    let preview = compute_message_preview(&"a".repeat(3200), false, false);
    assert!(preview.collapsed);
    assert!(preview.surrogate_valid);

    let mut editor = ChannelEditorState::new_create();
    assert!(!CHANNEL_ICON_CATALOG.is_empty());
    assert!(CHANNEL_NAME_MAX_LEN > 0 && CHANNEL_INSTRUCTIONS_MAX_LEN > 0);
    editor.set_name("Design".to_string());
    assert!(!editor.can_submit());
    editor.add_member("agent-1").expect("add member 1");
    editor.add_member("agent-2").expect("add member 2");
    assert!(editor.can_submit());

    let mut diff = DiffPanelState::default();
    diff.active_scope = DiffScopeTab::Git;
    assert_eq!(diff.active_scope, DiffScopeTab::Git);

    let mut side = SidePanelState::default();
    side.open_pane(SidePanelPaneKind::Browser);
    assert!(side.open);

    let chord = ShortcutChord::new(false, false, false, true, "KeyK");
    assert!(chord.matches(false, false, false, true, "KeyK", false));
    assert!(!chord.matches(false, false, false, true, "KeyK", true));

    let mut pal_state = CommandPaletteState::default();
    pal_state.scope = PaletteScope::All;
    let _overlay_stack = build_default_overlay_stack();
}

#[test]
fn unified_workspace_shell_telemetry_and_ui_probe_smoke() {
    let mut ws = OpenBotWorkspaceShell::new();
    ws.select_page(OpenBotPage::Usage);
    assert_eq!(ws.active_page, OpenBotPage::Usage);

    let mut usage = UsageAndCreditsState::default();
    let machine = MachineResourcesMetrics::default();
    usage.apply_machine_metrics(machine);
    let lib = LibraryPanelState::default();
    assert_eq!(
        lib.storage.used_bytes,
        StorageUsageMetrics::default().used_bytes
    );

    let _shell = OpenBotShellState::default();
    let _tone = UsageTone::Neutral;

    assert_eq!(ALL_UI_PROBE_SCENARIOS.len(), 15);
    let dir = tempfile::tempdir().expect("tempdir");
    let res = evaluate_ui_probe("avatar-horizon-cull", dir.path(), None);
    assert!(res.is_ok(), "ui_probe should evaluate cleanly: {res:?}");
}

#[test]
fn workspace_shell_usage_actions_cover_all_interactive_controls() {
    use gpui_telegram_desktop::views::openbot::secondary_pages::{
        UsageAndCreditsUiAction, UsageBreakdownTab, UsageMetricMode, UsageOpenPopover,
    };

    let mut ws = OpenBotWorkspaceShell::new();
    ws.select_page(OpenBotPage::Usage);

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::TogglePopover(
            UsageOpenPopover::Machine,
        )),
        (true, true)
    );
    assert_eq!(ws.usage_credits.open_popover, UsageOpenPopover::Machine);
    assert!(ws.usage_credits.machine_popover_open);

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::SelectMetricMode(
            UsageMetricMode::Tokens,
        )),
        (true, true)
    );
    assert_eq!(ws.usage_credits.metric_mode, UsageMetricMode::Tokens);
    assert_eq!(ws.usage_credits.open_popover, UsageOpenPopover::None);
    assert!(!ws.usage_credits.machine_popover_open);

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::SelectBreakdownTab(
            UsageBreakdownTab::Models,
        )),
        (true, true)
    );
    assert_eq!(ws.usage_credits.breakdown_tab, UsageBreakdownTab::Models);

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::SelectRangeDays(90)),
        (true, true)
    );
    assert_eq!(ws.usage_credits.selected_range_days, 90);
    assert!(ws.usage_credits.is_loading);

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::HoverChartBucket(Some(3))),
        (true, false)
    );
    assert_eq!(ws.usage_credits.hovered_chart_bucket, Some(3));
    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::HoverChartBucket(Some(3))),
        (false, false)
    );

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::ToggleAboutEstimates),
        (true, true)
    );
    assert!(ws.usage_credits.about_estimates_open);

    assert_eq!(
        ws.apply_usage_action_state(&UsageAndCreditsUiAction::OpenStorage),
        (true, true)
    );
    assert_eq!(ws.active_page, OpenBotPage::Library);
}
