#![forbid(unsafe_code)]

//! Unified agentic workspace/snapshot/permission/tool-IO/LSP/formatter/workflow primitives
//! absorbed into `fabushi_harness` (formerly scattered in `gpui_telegram_agent::opencode`).

pub mod agents_config;
pub mod browser_policy;
pub mod lsp_format;
pub mod mcp_bridge;
pub mod permissions;
pub mod snapshot;
pub mod tool_io;
pub mod workflows;

/// Public LSP diagnostics namespace re-exporting stdio JSON-RPC 2.0 client & manager symbols.
pub mod lsp {
    pub use super::lsp_format::{
        DEFAULT_LSP_TIMEOUT, LspClient, LspDiagnostic, LspDiagnosticSeverity, LspManager,
        LspServerSpec, MAX_DIAGNOSTIC_MESSAGE_CHARS, MAX_DIAGNOSTICS_PER_FILE, builtin_lsp_servers,
        encode_lsp_frame, file_uri_to_path, find_executable_in_path,
        format_diagnostics_for_tool_result, path_to_file_uri, read_lsp_frame,
        scope_and_cap_diagnostics,
    };
}

/// Public fail-soft post-edit auto-formatter namespace.
pub mod formatter {
    pub use super::lsp_format::{
        AutoFormatter, DEFAULT_FORMATTER_TIMEOUT, FormatOutcome, FormatterSpec,
        auto_format_file_fail_soft, builtin_formatters, find_executable_in_path,
    };
}

pub use agents_config::{
    AgentDefinition, AgentKind, AgentMode, AgentNotice, BlockedError, ConfigError, ConfigLayer,
    ConfigLayerKind, DEFAULT_PLAN_REL_DIR, Delivery, DiscoveredCommand, DiscoveredExtensions,
    DiscoveredInstructionFile, HiddenPromptKind, InstructionDiscoveryTracker, LayeredConfigLoader,
    ModeSwitchResult, NoticeKind, OpenCodeConfig, PROMPT_COMPACTION, PROMPT_SUMMARY, PROMPT_TITLE,
    SessionAgentModeState, SkillLoadError, builtin_agents, check_plan_mode_action,
    discover_custom_agents_and_commands, discover_instruction_files, explore_mode_rules,
    general_subagent_rules, parse_opencode_jsonc, plan_mode_rules, strip_jsonc,
};
pub use browser_policy::{
    ALLOWED_CDP_METHODS, AllowedUrl, BrowserGrant, BrowserPolicy, MAX_DOWNLOAD_FILENAME_CHARS,
    Refusal, detect_dos_device_segment, is_cdp_method_allowed, sanitize_download_filename,
};
pub use lsp_format::{
    AutoFormatter, FormatOutcome, FormatterSpec, LspClient, LspDiagnostic, LspDiagnosticSeverity,
    LspManager, LspServerSpec, MAX_DIAGNOSTICS_PER_FILE, auto_format_file_fail_soft,
    builtin_formatters, builtin_lsp_servers, format_diagnostics_for_tool_result,
    scope_and_cap_diagnostics,
};
pub use mcp_bridge::{
    DesktopBridgeAction, DesktopMcpBridge, McpBridgeError, McpCall, ReverseMcpBridge,
    ReverseMcpResult, ReverseMcpToolSpec,
};
pub use permissions::{
    AutoAcceptStore, CorrectedError, DOOM_LOOP_MAX_CONSECUTIVE, DoomLoopDetector, DoomLoopStatus,
    EvaluateOptions, MatchedSource, PATH_ACTIONS, PendingInteraction, PermissionEffect,
    PermissionError, PermissionEvaluation, PermissionPolicyEngine, PermissionReplyDecision,
    PermissionReplyOutcome, PermissionReplyRequest, PermissionRule, canonical_json_string,
    compose_override_layers, default_safety_rules, evaluate_permission_policy, is_env_secret_path,
    is_external_directory, is_form_or_question_action, site_scoped_url_pattern, wildcard_matches,
};
pub use snapshot::{
    DEFAULT_PACK_INTERVAL_SECS, EMPTY_GIT_TREE_ID, FileChangeStatus, FileDiffInfo, RestoreReport,
    RevertOutcome, ShadowSnapshotEngine, SnapshotCapture, SnapshotEngineRegistry, SnapshotError,
    SnapshotMode, StagedRevertState, TakeBackOutcome, UnrevertOutcome,
};
pub use tool_io::{
    ContextPruneReport, ContextPruner, ContextPrunerConfig, DEFAULT_MIN_PRUNE_BYTES,
    DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS, MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_LINES,
    PrunableMessage, TOOL_OUTPUT_RETENTION_SECS, TOOL_OUTPUT_SUBDIR, ToolInputRepair,
    ToolInputRepairError, ToolOutputResult, ToolOutputSpiller, ToolOutputSweepReport,
    ToolRepairAction, ToolRepairResult, format_tool_repair_feedback, sweep_expired_tool_outputs,
    truncate_tool_output,
};
pub use workflows::{
    BtwContextMessage, BtwEngine, BtwRequest, BtwResponse, GoalCommand, GoalError,
    GoalJudgeVerdict, GoalLoopManager, GoalState, GoalStatus, MAX_ROUNDS, MAX_STALLS,
    WorktreeError, WorktreeManager, WorktreeRecord,
};
