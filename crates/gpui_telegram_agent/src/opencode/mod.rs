#![forbid(unsafe_code)]

//! OpenCode Agentic Runtime (`OC-F20`..`OC-F27`).
//!
//! Pure-Rust `#![forbid(unsafe_code)]` agentic runtime absorbed into `gpui_telegram_agent`:
//! - [`snapshot`] (`OC-F20`): Content-addressed shadow `.git` snapshot engine, staged revert,
//!   unrevert (redo), and take-back (`files: false`).
//! - [`session_ops`] (`OC-F21`): Session fork, adaptive `200 -> 50 -> 10 -> 1` JSON export/import
//!   under a 32 MiB inline budget, and secret-redacted read-only share/unshare snapshots.
//! - [`agents_config`] (`OC-F22`): First-class `Build`/`Plan`/`Explore` agent modes, `Plan`
//!   `BlockedError`, custom `.opencode`/`.fabushi` markdown agents & commands, live
//!   `AGENTS.md`/`CLAUDE.md` `NoticeKind::Instructions`, and layered `opencode.json(c)` config.
//! - [`permissions`] (`OC-F23`): Composable `override`/`fallback` wildcard permission algebra,
//!   cross-OS `.env`/`external_directory` guards, non-bypassable `required: true` / `Form` floor,
//!   reject-with-inline-guidance, 3x `DoomLoopDetector`, and per-project `AutoAcceptStore`.
//! - [`tool_io`] (`OC-F24`): Schema-guided `ToolInputRepair`, 2,000-line / 50 KiB `ToolOutput`
//!   disk spill with 7-day retention sweep, and 2-stage stale tool-output `ContextPruner`.
//! - [`lsp_format`] / [`lsp`] / [`formatter`] (`OC-F25`): Built-in stdio JSON-RPC 2.0 LSP
//!   diagnostics manager and fail-soft post-edit auto-formatter.
//! - [`workflows`] (`OC-F26`): Isolated `/btw` side questions, autonomous `/goal` judge loop
//!   (`MAX_ROUNDS=50`, `MAX_STALLS=3`, `processBoot` crash-pause guard, CAS revision fencing),
//!   and managed git worktrees.
//! - [`browser_policy`] & [`mcp_bridge`] (`OC-F27`): Reverse desktop MCP tool bridge (`open_file`,
//!   `open_diff`, `open_terminal`, `browser_*`) with strict `BrowserPolicy` & `BrowserGrant::Held`
//!   confinement.

pub mod agents_config;
pub mod browser_policy;
pub mod lsp_format;
pub mod mcp_bridge;
pub mod permissions;
pub mod session_ops;
pub mod snapshot;
pub mod tool_io;
pub mod workflows;

/// Public LSP diagnostics namespace re-exporting stdio JSON-RPC 2.0 client & manager symbols.
pub mod lsp {
    pub use super::lsp_format::{
        DEFAULT_LSP_TIMEOUT, LspClient, LspDiagnostic, LspDiagnosticSeverity, LspManager,
        LspServerSpec, MAX_DIAGNOSTIC_MESSAGE_CHARS, MAX_DIAGNOSTICS_PER_FILE,
        builtin_lsp_servers, encode_lsp_frame, file_uri_to_path, find_executable_in_path,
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
pub use session_ops::{
    EXPORT_PAGE_LIMITS, ExportMessage, ExportPaginationMeta, ExportSessionDocument,
    ExportSessionInfo, ForkSessionRequest, ForkSessionResult, ImportSessionResult,
    MAX_INLINE_EXPORT_BYTES, SESSION_SHARES_KV_NAMESPACE, SINGLE_MESSAGE_INLINE_LIMIT,
    SessionOpsError, ShareSessionResult, SharedSessionSnapshot, UnshareSessionResult,
    ensure_session_record, export_session, export_session_with_budget, fork_session,
    get_shared_snapshot, import_session_json_str, import_session_value, next_export_page_limit,
    redact_export_document, redact_secrets_for_share, share_session, unshare_session,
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
