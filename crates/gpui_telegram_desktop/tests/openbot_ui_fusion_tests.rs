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

#[test]
fn workspace_shell_workflows_studio_full_lifecycle_and_run_node() {
    use fabushi_ui_specs::contracts::workflows::{
        WorkflowNode, WorkflowNodeKind, WorkflowPortType, WorkflowRunStatus, WorkflowStepStatus,
    };
    use gpui_telegram_desktop::views::app_shell::bot_fusion_runtime::{
        FabushiBotFusionRuntime, WorkflowStepExecutor,
    };
    use gpui_telegram_desktop::views::openbot::{
        OPENBOT_WORKFLOW_TEMPLATES, WORKFLOW_ALL_NODE_KIND_STRS, WORKFLOW_EXPORT_FORMAT,
        WORKFLOW_STEP_KINDS, WorkflowUiAction,
    };
    use std::sync::Arc;

    struct TestWorkflowExecutor;
    impl WorkflowStepExecutor for TestWorkflowExecutor {
        fn execute_node(
            &self,
            node: &WorkflowNode,
            upstream_output: Option<&str>,
            payload: Option<&str>,
        ) -> Result<String, String> {
            Ok(format!(
                "exec:{}:{}:{}",
                node.kind.as_str(),
                upstream_output.unwrap_or("none"),
                payload.unwrap_or("none")
            ))
        }
    }

    assert_eq!(WORKFLOW_STEP_KINDS.len(), 10);
    assert!(WORKFLOW_STEP_KINDS.contains(&WorkflowNodeKind::Run));
    assert_eq!(WORKFLOW_ALL_NODE_KIND_STRS.len(), 13);
    assert!(WORKFLOW_ALL_NODE_KIND_STRS.contains(&"run"));
    assert_eq!(WORKFLOW_EXPORT_FORMAT, "fabushi.workflow");
    assert_eq!(OPENBOT_WORKFLOW_TEMPLATES.len(), 5);

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = FabushiBotFusionRuntime::open(dir.path())
        .expect("open runtime")
        .with_workflow_executor(Arc::new(TestWorkflowExecutor));

    let mut ws = OpenBotWorkspaceShell::with_data_dir(dir.path());
    ws.sync_locale("zh-CN");
    ws.set_workflow_runtime(rt);
    ws.sync_workflow_agents(vec![("agent-alpha".to_string(), "Alpha Bot".to_string())]);
    ws.open_workflows_page();

    // 1. Empty workspace hydrates cleanly without stale sample data
    assert_eq!(ws.active_page, OpenBotPage::Workflows);
    assert!(ws.workflow_canvas.hydrated_from_store);
    assert!(!ws.workflow_canvas.has_active_workflow);
    assert!(ws.workflow_canvas.library.is_empty());

    // 2. Apply starter template with approval gate -> creates & persists real workflow
    ws.dispatch_workflow_action(WorkflowUiAction::ApplyTemplate("weeklyReport"));
    assert!(ws.workflow_canvas.has_active_workflow);
    assert_eq!(ws.workflow_canvas.library.len(), 1);
    assert_eq!(ws.workflow_canvas.graph.nodes.len(), 4);

    // 3. Add a zero-token Run node & verify it persists and can be wired with a Json port
    ws.dispatch_workflow_action(WorkflowUiAction::AddNode {
        kind: WorkflowNodeKind::Run,
        preset: None,
    });
    assert_eq!(ws.workflow_canvas.graph.nodes.len(), 5);
    let run_node = ws
        .workflow_canvas
        .graph
        .nodes
        .iter()
        .find(|n| n.kind == WorkflowNodeKind::Run)
        .expect("Run node must be present")
        .clone();
    assert!(run_node.kind.is_zero_token());
    let trigger_id = ws
        .workflow_canvas
        .graph
        .nodes
        .iter()
        .find(|n| n.kind == WorkflowNodeKind::Trigger)
        .expect("Trigger node")
        .id
        .clone();
    ws.dispatch_workflow_action(WorkflowUiAction::StartConnectFrom {
        node_id: trigger_id,
        port_type: WorkflowPortType::Json,
        branch: None,
    });
    ws.dispatch_workflow_action(WorkflowUiAction::CompleteConnectTo {
        target_node_id: run_node.id.clone(),
    });
    assert!(
        ws.workflow_canvas
            .graph
            .edges
            .iter()
            .any(|e| e.to == run_node.id && e.port_type == WorkflowPortType::Json)
    );

    // 4. Run workflow -> pauses at approval gate -> approve -> completes and logs run history
    ws.dispatch_workflow_action(WorkflowUiAction::RunWorkflow { from_node_id: None });
    let (run_id, approval_node_id) = ws
        .workflow_canvas
        .pending_approval
        .clone()
        .expect("weekly-digest must pause at approval gate");
    assert_eq!(
        ws.workflow_canvas.hud_run.as_ref().map(|r| r.status),
        Some(WorkflowRunStatus::Approval)
    );
    ws.dispatch_workflow_action(WorkflowUiAction::DecideApproval {
        run_id,
        node_id: approval_node_id,
        approve: true,
    });
    assert!(ws.workflow_canvas.pending_approval.is_none());
    assert_eq!(
        ws.workflow_canvas.hud_run.as_ref().map(|r| r.status),
        Some(WorkflowRunStatus::Done)
    );
    assert!(
        ws.workflow_canvas
            .hud_run
            .as_ref()
            .expect("hud run")
            .steps
            .iter()
            .any(|s| s.node_id == run_node.id && s.status == WorkflowStepStatus::Done)
    );

    // 5. Portable export uses Fabushi format, and import accepts both Fabushi and legacy formats
    let exported = ws.workflow_canvas.export_portable_json();
    assert_eq!(exported["format"], "fabushi.workflow");
    let mut legacy = exported.clone();
    legacy["format"] = serde_json::json!("openbot.workflow");
    ws.dispatch_workflow_action(WorkflowUiAction::OpenImportDialog);
    ws.handle_text_input(&serde_json::to_string(&legacy).expect("serialize legacy"));
    ws.dispatch_workflow_action(WorkflowUiAction::ConfirmImportJson);
    assert!(ws.workflow_canvas.import_error.is_none());
    assert_eq!(ws.workflow_canvas.library.len(), 2);

    // 6. Imported workflows start paused for safety; verify TogglePaused, delete, undo delete, and shortcuts
    assert!(ws.workflow_canvas.paused);
    ws.dispatch_workflow_action(WorkflowUiAction::TogglePaused);
    assert!(!ws.workflow_canvas.paused);
    ws.dispatch_workflow_action(WorkflowUiAction::TogglePaused);
    assert!(ws.workflow_canvas.paused);
    ws.dispatch_workflow_action(WorkflowUiAction::DeleteCurrentWorkflow);
    assert_eq!(ws.workflow_canvas.library.len(), 1);
    ws.dispatch_workflow_action(WorkflowUiAction::UndoDeleteWorkflow);
    assert_eq!(ws.workflow_canvas.library.len(), 2);

    let zoom_before = ws.workflow_canvas.zoom;
    ws.handle_text_input("+");
    assert!(ws.workflow_canvas.zoom > zoom_before);
    let search_chord = ShortcutChord::new(
        ws.platform != gpui_telegram_desktop::views::openbot::ServerPlatform::MacOs,
        false,
        false,
        ws.platform == gpui_telegram_desktop::views::openbot::ServerPlatform::MacOs,
        "KeyF",
    );
    assert!(ws.handle_shortcut(&search_chord));
    assert!(ws.workflow_canvas.search_open);
    ws.handle_escape();
    assert!(!ws.workflow_canvas.search_open);
}
