//! Unified Fabushi workspace helpers & shared chat/stage/composer widgets.

pub mod agent_studio;
pub mod automations_studio;
pub mod automations_studio_view;
pub mod channel_editor;
pub mod channel_view;
pub mod command_palette;
pub mod composer;
pub mod context_usage;
pub mod conversation;
pub mod diff_panel;
pub mod machine_metrics;
pub mod page_rail;
pub mod queue_and_voice;
pub mod secondary_pages;
pub mod shell_state;
pub mod side_panel;
pub mod steps_and_trace;
pub mod tool_permission_dock;
pub mod ui_probe;
pub mod workflow_canvas;
pub mod workflow_interactive;
pub mod workspace_shell;

pub use agent_studio::{
    FIRST_AGENT_HERO_SIZE_PX, FIRST_AGENT_PURPOSE_MAX_CHARS, FIRST_AGENT_REC_CARD_AVATAR_PX,
    FIRST_AGENT_REC_CARD_HEIGHT_PX, FIRST_AGENT_REC_CARD_WIDTH_PX, GLOBAL_SEARCH_DEBOUNCE_MS,
    GLOBAL_SEARCH_RESULT_HEIGHT_PX, GlobalSearchResultItem, GlobalSearchSectionKind,
    GlobalSearchState, GlobalSearchTab, compute_global_search_modal_layout,
};
pub use automations_studio::{
    AutomationDeliveryMode, AutomationDetailDraft, AutomationEntry, AutomationFilterTab,
    AutomationHostEffect, AutomationInputTarget, AutomationLinearStep, AutomationRunBadge,
    AutomationRunTimelineItem, AutomationSchedulePreset, AutomationStudioAction,
    AutomationsStudioState, CreateAutomationDraft, build_run_inputs_json,
    extract_full_run_output, extract_vault_secret_keys, format_human_schedule,
    parse_pep723_header_preview,
};
pub use automations_studio_view::render_automations_studio;
pub use channel_editor::{
    CHANNEL_ICON_CATALOG, CHANNEL_ICON_HUES, CHANNEL_INSTRUCTIONS_MAX_LEN, CHANNEL_NAME_MAX_LEN,
    ChannelCreateDialogModal, ChannelCreateMemberCandidate, ChannelCreateSubmission,
    ChannelEditorState,
};
pub use channel_view::{
    AwaitingReplyEntry, AwaitingReplyState, ChannelStoppedTasksState, StoppedChannelTaskBannerItem,
    UNAVAILABLE_CHANNEL_AUTHOR_LABEL, render_tucked_awaiting_replies_section,
    render_tucked_stopped_tasks_section, resolve_channel_author_label,
};
pub use command_palette::{
    CommandPaletteAction, CommandPaletteState, MOD_HOLD_TAB_HINT_DELAY_MS, ModHoldTabHintState,
    PaletteScope, ShortcutChord, UnifiedCommandPalette, build_default_overlay_stack,
    render_tab_hints_overlay,
};
pub use composer::ComposerAddMenuItem;
pub use context_usage::{
    COMPACTION_DONE_HOLD_MS, ContextCompactionMarkerModel, ContextPopoverUiAction,
    ContextUsageViewModel, render_composer_compaction_notice, render_composer_context_ring_button,
    render_context_compaction_marker, render_openbot_context_usage_popover,
};
pub use conversation::{MessagePreviewResult, compute_message_preview};
pub use diff_panel::{
    DiffFileEntry, DiffLoadState, DiffPanelAction, DiffPanelState, DiffScopeTab, render_diff_panel,
    render_diff_panel_interactive,
};
pub use queue_and_voice::{
    COMPOSER_REPLY_PREVIEW_MIN_HEIGHT_PX, ComposerNoticeState, ComposerStackInput,
    compute_composer_stack_layout, evaluate_steer,
};
pub use secondary_pages::{
    CreditLedgerEntry, LibraryPanelState, MachineResourcesMetrics, StorageUsageMetrics,
    UsageAgentRow, UsageAndCreditsState, UsageAndCreditsUiAction, UsageBreakdownTab, UsageDailyRow,
    UsageMetricMode, UsageModelRow, UsageOpenPopover, UsageSkillRow,
    load_openbot_host_analytics_scoped, render_credits_wallet_interactive, render_library_panel,
    render_usage_and_credits, render_usage_and_credits_interactive,
    render_usage_and_credits_interactive_with_rings,
};
pub use shell_state::{
    OpenBotPage, OpenBotShellState, PageRailHideableItem, PageRailState, ServerPlatform,
    UsageRingMetric, UsageRingSpec, UsageRingWindow, UsageTone, format_usage_reset_in,
    write_json_atomic,
};
pub use side_panel::{
    BROWSER_SIDE_PANEL_DEFAULT, CONVERSATION_PANEL_MIN, DRAG_START_PX, LAUNCHER_PRIMARY_PANES,
    MAX_SIDE_SPLITS, OPENBOT_SIDE_PANEL_HEADER_HEIGHT, SETTINGS_PANEL_DEFAULT, SETTINGS_PANEL_MAX,
    SIDE_MAIN_GROUP_MIN, SIDE_SPLIT_MIN, SidePanelPaneKind, SidePanelSettingsTarget,
    SidePanelState,
};
pub use steps_and_trace::{
    AgentStepEntry, AgentStepKind, STEPS_MAX_HEIGHT, TRACE_HUE_BANDS, TraceModalAction,
    TraceSpanIcon, TraceSpanItem, TraceSpanKind, TraceWaterfallState, format_turn_duration,
    render_interactive_trace_waterfall_modal, render_radial_progress,
};
pub use ui_probe::{ALL_UI_PROBE_SCENARIOS, LiveFusionSnapshot, UiProbeError, evaluate_ui_probe};
pub use workflow_canvas::{
    WORKFLOW_ALL_NODE_KIND_STRS, WORKFLOW_ANNOTATION_KIND_STRS, WORKFLOW_ANNOTATION_KINDS,
    WORKFLOW_DEFAULT_NODE_HEIGHT, WORKFLOW_DEFAULT_NODE_WIDTH, WORKFLOW_EXPORT_FORMAT,
    WORKFLOW_EXPORT_VERSION, WORKFLOW_MAX_EDGES, WORKFLOW_MAX_NODES, WORKFLOW_MAX_STROKES,
    WORKFLOW_STEP_KINDS, WORKFLOW_ZOOM_MAX, WORKFLOW_ZOOM_MIN, WORKFLOW_ZOOM_PRESETS,
    WorkflowCanvasState, WorkflowInkTool, WorkflowSubToolPanel, WorkflowTextInputTarget,
    parse_workflow_graph_json, render_workflow_canvas,
};
pub use workflow_interactive::{
    OPENBOT_WORKFLOW_TEMPLATES, WorkflowUiAction, apply_workflow_ui_action,
    build_openbot_template_graph, hydrate_workflows_from_runtime, render_workflow_canvas_interactive,
    render_workflow_window_topbar,
};
pub use workspace_shell::{
    ActiveOpenBotTarget, OpenBotWorkspaceEvent, OpenBotWorkspaceShell, WorkspaceAgentEntry,
};
