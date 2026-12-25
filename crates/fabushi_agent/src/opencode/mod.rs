#![forbid(unsafe_code)]

//! Thin compatibility facade re-exporting unified agentic workspace/snapshot/permission/tool-IO/
//! LSP/formatter/workflow primitives from [`fabushi_harness::opencode_ops`], alongside the
//! `HermesStateStore`-backed [`session_ops`] module.

pub mod session_ops;

pub use fabushi_harness::opencode_ops::{
    agents_config, browser_policy, formatter, lsp, lsp_format, mcp_bridge, permissions, snapshot,
    tool_io, workflows,
};
pub use fabushi_harness::opencode_ops::{
    ALLOWED_CDP_METHODS, AgentDefinition, AgentKind, AgentMode, AgentNotice, AllowedUrl,
    AutoAcceptStore, AutoFormatter, BlockedError, BrowserGrant, BrowserPolicy, BtwContextMessage,
    BtwEngine, BtwRequest, BtwResponse, ConfigError, ConfigLayer, ConfigLayerKind,
    ContextPruneReport, ContextPruner, ContextPrunerConfig, CorrectedError,
    DEFAULT_MIN_PRUNE_BYTES, DEFAULT_PACK_INTERVAL_SECS, DEFAULT_PLAN_REL_DIR,
    DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS, DOOM_LOOP_MAX_CONSECUTIVE, Delivery, DesktopBridgeAction,
    DesktopMcpBridge, DiscoveredCommand, DiscoveredExtensions, DiscoveredInstructionFile,
    DoomLoopDetector, DoomLoopStatus, EMPTY_GIT_TREE_ID, EvaluateOptions, FileChangeStatus,
    FileDiffInfo, FormatOutcome, FormatterSpec, GoalCommand, GoalError, GoalJudgeVerdict,
    GoalLoopManager, GoalState, GoalStatus, HiddenPromptKind, InstructionDiscoveryTracker,
    LayeredConfigLoader, LspClient, LspDiagnostic, LspDiagnosticSeverity, LspManager,
    LspServerSpec, MAX_DIAGNOSTICS_PER_FILE, MAX_DOWNLOAD_FILENAME_CHARS, MAX_ROUNDS, MAX_STALLS,
    MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_LINES, MatchedSource, McpBridgeError, McpCall,
    ModeSwitchResult, NoticeKind, OpenCodeConfig, PATH_ACTIONS, PROMPT_COMPACTION, PROMPT_SUMMARY,
    PROMPT_TITLE, PendingInteraction, PermissionEffect, PermissionError, PermissionEvaluation,
    PermissionPolicyEngine, PermissionReplyDecision, PermissionReplyOutcome,
    PermissionReplyRequest, PermissionRule, PrunableMessage, Refusal, RestoreReport,
    ReverseMcpBridge, ReverseMcpResult, ReverseMcpToolSpec, RevertOutcome,
    SessionAgentModeState, ShadowSnapshotEngine, SkillLoadError, SnapshotCapture,
    SnapshotEngineRegistry, SnapshotError, SnapshotMode, StagedRevertState,
    TOOL_OUTPUT_RETENTION_SECS, TOOL_OUTPUT_SUBDIR, TakeBackOutcome, ToolInputRepair,
    ToolInputRepairError, ToolOutputResult, ToolOutputSpiller, ToolOutputSweepReport,
    ToolRepairAction, ToolRepairResult, UnrevertOutcome, WorktreeError, WorktreeManager,
    WorktreeRecord, auto_format_file_fail_soft, builtin_agents, builtin_formatters,
    builtin_lsp_servers, canonical_json_string, check_plan_mode_action, compose_override_layers,
    default_safety_rules, detect_dos_device_segment, discover_custom_agents_and_commands,
    discover_instruction_files, evaluate_permission_policy, explore_mode_rules,
    format_diagnostics_for_tool_result, format_tool_repair_feedback, general_subagent_rules,
    is_cdp_method_allowed, is_env_secret_path, is_external_directory, is_form_or_question_action,
    parse_opencode_jsonc, plan_mode_rules, sanitize_download_filename, scope_and_cap_diagnostics,
    site_scoped_url_pattern, strip_jsonc, sweep_expired_tool_outputs, truncate_tool_output,
    wildcard_matches,
};
pub use session_ops::{
    EXPORT_PAGE_LIMITS, ExportMessage, ExportPaginationMeta, ExportSessionDocument,
    ExportSessionInfo, ForkSessionRequest, ForkSessionResult, ImportSessionResult,
    MAX_INLINE_EXPORT_BYTES, SESSION_SHARES_KV_NAMESPACE, SINGLE_MESSAGE_INLINE_LIMIT,
    SessionOpsError, ShareSessionResult, SharedSessionSnapshot, UnshareSessionResult,
    ensure_session_record, export_session, export_session_with_budget, fork_session,
    get_shared_snapshot, import_session_json_str, import_session_value, next_export_page_limit,
    redact_export_document, redact_secrets_for_share, share_session, unshare_session,
};
