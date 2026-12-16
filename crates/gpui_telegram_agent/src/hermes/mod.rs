//! Hermes Agent Native Pure-Rust Runtime.
//!
//! Unifies SQLite FTS5 state, bounded MEMORY.md/USER.md/SOUL.md & Honcho dialectics,
//! progressive SKILL.md management, 3-tier cache-friendly prompt building, 28 toolsets
//! (58 built-in tools + MCP), security/TIR/approval gating, file checkpoints, multi-provider
//! LLM routing (ChatCompletions, CodexResponses, AnthropicMessages, LocalHermes),
//! `/moa`, all 61 slash commands, trajectory export/redaction, cron/heartbeat, and ACP.

pub mod approval_gate;
pub mod browser_profile_tools;
pub mod browser_session;
pub mod browser_subagent;
pub mod commands;
pub mod context;
pub mod continuation;
pub mod memory;
pub mod miniapp_repo_tools;
pub mod miniapp_studio_tools;
pub mod progress;
pub mod providers;
pub mod security;
pub mod skills;
pub mod state_db;
pub mod tool_output;
pub mod tools_agentic;
pub mod tools_file;
pub mod tools_terminal;
pub mod tools_web_media;
pub mod toolsets;
pub mod trajectory;
pub mod user_providers;
pub mod watch_runtime;
pub mod workflow_backends;
pub mod workflow_tools;

pub use approval_gate::{
    LiveApprovalOutcome, LiveToolApprovalGate, PendingLiveToolApproval,
    can_save_approval_permanently,
};
pub use miniapp_repo_tools::{
    MINIAPP_REPO_TOOL_NAMES, execute_miniapp_repo_tool, is_miniapp_repo_tool,
    miniapp_repo_tool_specs,
};
pub use miniapp_studio_tools::{
    HermesAppReviewAiDriver, MINIAPP_STUDIO_TOOL_NAMES, MiniAppPreviewOutcome,
    MiniAppStudioHostBridge, ReviewConsentContext, ReviewQuotaProviderInfo,
    approved_payload_to_submit_request, execute_miniapp_studio_tool, inspect_review_provider_info,
    is_miniapp_studio_tool, miniapp_studio_tool_specs, review_consent_session_id,
};
pub use progress::{
    HermesPlanStep, HermesPlanStepStatus, completed_step_label, enrich_completed_step_detail,
    extract_command_preview, extract_step_detail, extract_thought_title, human_step_label,
    is_meaningful_narration, parse_plan_steps_from_tool_result, tool_review_label,
};
pub use watch_runtime::{
    BackgroundWatchTask, FileWatchCondition, RegisterBackgroundProcessRequest,
    RegisterWatchRequest, TurnSuspendSpec, WakeupEvent, WakeupReason, WatchRuntime,
    WatchRuntimeEvent, WatchTarget, WatchTaskKind, WatchTaskStatus,
};
pub use workflow_backends::{
    FabushiBotWorkflowAiDriver, FabushiBotWorkflowComputerBackend, FabushiBotWorkflowToolExecutor,
    RecordedAutomationAction, SessionAutomationTraceStore, WorkflowRuntimeResolver,
};
pub use workflow_tools::DynamicBotBrowserWorkflowBackend;

use crate::computer::{ComputerCloudProvider, ComputerLeaseBroker};
use crate::mcp::{McpRegistry, ToolPermissionDock};
use crate::opencode::agents_config::{
    AgentMode, DEFAULT_PLAN_REL_DIR, Delivery, LayeredConfigLoader, ModeSwitchResult,
    OpenCodeConfig, SessionAgentModeState,
};
use crate::opencode::browser_policy::BrowserPolicy;
use crate::opencode::mcp_bridge::ReverseMcpBridge;
use crate::opencode::tool_io::{ToolOutputSpiller, sweep_expired_tool_outputs};
use crate::talk::TalkCoordinator;
use crate::tasks::CronRoutine;
use bot_browser::backend::BrowserSessionBackend;
use bot_browser::script_app::{
    AutomationScriptApp, ScriptAppMetadata, ScriptReplayReport, VaultSecretResolver,
};
use bot_browser::types::BotBrowserError;
pub use browser_session::{
    BrowserAutomationEvent, BrowserAutomationSession, BrowserSessionConfig, BrowserSessionRegistry,
    OriginAllowAlwaysCallback, OriginApprovalDecision, OriginApprovalGate, PendingOriginApproval,
    StepGateInfo, TakeoverOutcome, forward_events_to_mpsc,
};
pub use browser_subagent::{
    BrowserSubagentCallContext, BrowserSubagentManager, BrowserSubagentRequest,
    BrowserSubagentResponse, BrowserSubagentRuntimeBinding, BrowserSubagentStatus,
    BrowserSubagentTransport, DEFAULT_BROWSER_SUBAGENT_IDLE_TTL_SECS,
    DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS, LocalBrowserSubagentTransport,
    MAX_BROWSER_SUBAGENT_MAX_ITERATIONS,
};
use chrono::Utc;
use commands::{
    CommandBranchInfo, CommandDescriptor, CommandDistilledScriptResult, CommandExecutionOutcome,
    CommandHost, CommandModelInfo, CommandProviderInfo, CommandSkillInfo, CommandToolsetInfo,
    CommandUiEffect, InlineActionButton, SlashCommandParser, SlashCommandRegistry,
};
use context::{
    AssembledPrompt, CONTEXT_COMPACTION_THRESHOLD, CompressionConfig, ContextCompactionGuardState,
    ContextCompactionReason, ContextCompactionSnapshot, ContextCompactionStatus, ContextCompressor,
    ContextMessage, ContextRefResolver, ContextUsageSnapshot, DiscoveredWorkspaceContext,
    INEFFECTIVE_COMPACTION_SHARE, PromptBuildInput, PromptBuilder, ResolvedMessageContext,
    SessionContextState, VolatileRuntimeContext, WorkspaceContextDiscovery,
    build_context_categories, estimate_tokens, minimum_compaction_growth,
    resolve_model_context_window,
};
use fabushi_harness::group_coord::GroupWorkspaceBridge;
use gpui_telegram_core::error::{Result, TelegramError};
use memory::{HonchoDialectics, MemoryManager, MemoryTarget, ObservationCategory, SoulProfile};
pub use providers::ProviderAudioAttachment as HermesAudioAttachment;
pub use providers::ProviderImageAttachment as HermesImageAttachment;
use providers::{
    ApiMode, CacheControl, MoaCoordinator, MoaModelSpec, ProviderChatMessage,
    ProviderImageAttachment, ProviderMessageRole, ProviderRequest, ProviderRouter,
    ProviderStreamEvent, ProviderToolCall, ProviderToolSpec, SystemPromptTier, TokenUsage,
};
use security::{ApprovalDecisionAction, ApprovalMode, PendingApproval, SecurityEngine};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use skills::{CreateSkillRequest, SkillLearningTurn, SkillOrigin, SkillsManager};
use state_db::{
    AppendMessageRequest, ApprovalStatus as DbApprovalStatus, CreateApprovalRequest,
    CreateCronJobRequest, CreateKanbanCardRequest, CreateSessionRequest, CronJobPatch,
    CronJobRecord, HermesStateStore, KanbanCardPatch, MessageRecord, RecordCronRunRequest,
    SessionListFilter, SessionPatch, SessionRecord, UsageEventRecord,
};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use tools_agentic::LocalAgenticStore;
use tools_file::{FileCheckpointManager, RollbackReport, TodoStore};
use tools_terminal::ProcessRegistry;
pub use tools_terminal::{TerminalBackendConfig, TerminalBackendKind};
use toolsets::{
    AgenticStateBackend, BoxFuture, HermesInlineButton, HermesStateBridge, HermesToolCall,
    HermesToolContext, HermesToolExecutor, HermesToolResult, HermesToolSpec, HermesUiAction,
    LockedToolPolicy, PlatformImBridge, SubagentDelegationOutcome, SubagentDelegationRequest,
    ToolsetId, ToolsetPreset, ToolsetRegistry,
};
use trajectory::{
    ExportedTrajectory, TrajectoryCompressionConfig, TrajectoryExporter, TrajectoryFormat,
    TrajectoryMessage, TrajectorySession, TrajectoryToolCall,
};
use uuid::Uuid;

// ============================================================================
// Engine Configuration & Turn DTOs
// ============================================================================

pub const DEFAULT_SUBAGENT_TIMEOUT_SECS: u64 = 180;

fn default_subagent_timeout_secs() -> u64 {
    DEFAULT_SUBAGENT_TIMEOUT_SECS
}

fn default_browser_subagent_max_iterations() -> usize {
    DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS
}

fn default_progressive_tool_discovery() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HermesEngineConfig {
    pub workspace_root: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub default_model: String,
    pub max_iterations: usize,
    pub default_preset: ToolsetPreset,
    pub default_approval_mode: ApprovalMode,
    pub context_compression: CompressionConfig,
    pub enable_prompt_caching: bool,
    pub default_max_tokens: Option<u32>,
    pub default_temperature: Option<f32>,
    pub terminal_backend: TerminalBackendConfig,
    #[serde(default)]
    pub allow_external_paths: bool,
    /// Optional dedicated model ID for the isolated browser subagent (`None` inherits the parent active model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_subagent_model: Option<String>,
    /// Default iteration cap per `browser_subagent` turn (default 24, clamped to 1..=60).
    #[serde(default = "default_browser_subagent_max_iterations")]
    pub browser_subagent_max_iterations: usize,
    /// When true, hides low-level atomic `browser_*` tools from the main agent and exposes only
    /// high-level `browser_subagent` / `browser_subagent_close`.
    #[serde(default)]
    pub browser_subagent_only_mode: bool,
    /// Maximum wall-clock seconds a delegated subagent turn may run before timeout cancellation (default 180s).
    #[serde(default = "default_subagent_timeout_secs")]
    pub subagent_timeout_secs: u64,
    /// Enables two-tier progressive tool discovery (`FabushiToolCatalog`), injecting only Tier-1
    /// core + active scene + hydrated tool schemas upfront alongside `tool_search`/`tool_describe`/`tool_call`.
    #[serde(default = "default_progressive_tool_discovery")]
    pub progressive_tool_discovery: bool,
}

impl Default for HermesEngineConfig {
    fn default() -> Self {
        let workspace_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            workspace_root,
            data_dir: None,
            default_model: "hermes-local-v1".to_string(),
            max_iterations: 200,
            default_preset: ToolsetPreset::Full,
            default_approval_mode: ApprovalMode::Prompt,
            context_compression: CompressionConfig::default(),
            enable_prompt_caching: true,
            default_max_tokens: None,
            default_temperature: None,
            terminal_backend: TerminalBackendConfig::default(),
            allow_external_paths: false,
            browser_subagent_model: None,
            browser_subagent_max_iterations: DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS,
            browser_subagent_only_mode: false,
            subagent_timeout_secs: DEFAULT_SUBAGENT_TIMEOUT_SECS,
            progressive_tool_discovery: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HermesTurnRequest {
    pub session_id: Option<String>,
    pub chat_id: Option<i64>,
    pub bot_id: Option<String>,
    #[serde(default)]
    pub bot_name: Option<String>,
    pub user_id: Option<String>,
    pub source: String,
    pub prompt: String,
    pub model: Option<String>,
    /// Optional persona / bot instructions override for this turn (persisted into session settings
    /// when non-empty). Preserves Hermes Tier-1 operational doctrine, active toolsets, and the
    /// progressive skills index rather than stripping tool/multi-step execution rules.
    pub system_prompt: Option<String>,
    pub thinking_budget_tokens: Option<usize>,
    pub preset: Option<ToolsetPreset>,
    #[serde(default)]
    pub adaptive_toolsets: Option<Vec<ToolsetId>>,
    pub max_iterations: Option<usize>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub skip_slash_commands: bool,
    #[serde(default)]
    pub caller_depth: usize,
    #[serde(default)]
    pub caller_allowed_chat_ids: Option<HashSet<i64>>,
    #[serde(default)]
    pub caller_is_admin: bool,
    #[serde(default)]
    pub caller_owns_bot: Option<bool>,
    #[serde(default)]
    pub images: Vec<ProviderImageAttachment>,
    /// Host-injected bound Mini Apps (manifests, cached WebMCP tools/resources, live state)
    /// for first-class tool projection and structured prompt injection (bypasses SoulProfile::parse).
    #[serde(default)]
    pub bound_miniapps: Vec<fabushi_harness::miniapp::BoundMiniAppContext>,
    /// Structured runtime context markdown sections injected directly into PromptBuilder
    /// without lossy SoulProfile::parse() flattening.
    #[serde(default)]
    pub structured_context_sections: Vec<String>,
    /// Ordered per-bot backup model names used for automatic failover when primary fails.
    #[serde(default)]
    pub backup_models: Vec<String>,
    /// Whether automatic failover to backup models / secondary providers is enabled (`None` = true).
    #[serde(default)]
    pub backup_models_auto: Option<bool>,
    /// Host-only per-bot runtime policy (access level, Computer Use, local scripts, folder rules).
    #[serde(skip)]
    pub bot_runtime_policy: Option<fabushi_harness::security::BotRuntimePolicy>,
    /// Host-only per-turn isolated SecurityEngine override (never deserializable from external JSON).
    #[serde(skip)]
    pub scoped_security: Option<Arc<SecurityEngine>>,
    /// Host-only immutable tool policy upper bound (never deserializable from external JSON).
    #[serde(skip)]
    pub locked_tool_policy: Option<LockedToolPolicy>,
    /// Host-only browser subagent runtime binding (sandbox, host facts, parent event stream).
    #[serde(skip)]
    pub browser_subagent_runtime: Option<BrowserSubagentRuntimeBinding>,
    /// Host-only ancestor cancellation flags linked one-way into this turn (never deserializable).
    #[serde(skip)]
    pub parent_cancel_flags: Vec<Arc<AtomicBool>>,
    /// Host-only external cancellation flag bound to this turn (e.g. subagent timeout guard).
    #[serde(skip)]
    pub external_cancel_flag: Option<Arc<AtomicBool>>,
}

/// Per-model token/session usage breakdown read from persisted Hermes SQLite state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineModelUsageEntry {
    pub model: String,
    pub session_count: u64,
    pub message_count: u64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
}

/// Real persisted usage telemetry for a local Hermes engine / bot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineUsageTelemetry {
    pub total_sessions: u64,
    pub total_messages: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub memory_entries: usize,
    pub skills_count: usize,
    pub by_model: Vec<EngineModelUsageEntry>,
}

impl HermesTurnRequest {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            source: "direct".to_string(),
            prompt: prompt.into(),
            ..Default::default()
        }
    }

    pub fn with_images(mut self, images: Vec<ProviderImageAttachment>) -> Self {
        self.images = images;
        self
    }

    pub fn with_chat_bot(mut self, chat_id: i64, bot_id: impl Into<String>) -> Self {
        self.chat_id = Some(chat_id);
        self.bot_id = Some(bot_id.into());
        self
    }

    pub fn with_bot_name(mut self, bot_name: impl Into<String>) -> Self {
        self.bot_name = Some(bot_name.into());
        self
    }

    pub fn with_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn with_system_prompt(mut self, system_prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(system_prompt.into());
        self
    }

    pub fn with_bound_miniapps(
        mut self,
        bound_miniapps: Vec<fabushi_harness::miniapp::BoundMiniAppContext>,
    ) -> Self {
        self.bound_miniapps = bound_miniapps;
        self
    }

    pub fn with_structured_context_sections(mut self, sections: Vec<String>) -> Self {
        self.structured_context_sections = sections;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HermesEvent {
    Meta {
        session_id: String,
        turn_id: String,
        model: String,
        provider: String,
        api_mode: String,
        tier1_hash: String,
    },
    TextDelta {
        text: String,
        accumulated: String,
    },
    /// Streaming staged progress update emitted mid-turn (e.g. Responses API `phase: "commentary"`).
    CommentaryDelta {
        item_id: String,
        text: String,
        accumulated: String,
    },
    /// Finalized staged progress update bubble emitted before or between tool calls.
    Commentary {
        item_id: String,
        text: String,
    },
    /// Live structured task checklist update emitted by `todo_write` / `plan_create`.
    PlanUpdated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        steps: Vec<HermesPlanStep>,
    },
    ThinkingDelta {
        text: String,
    },
    ToolStart {
        tool_call_id: String,
        tool_name: String,
        arguments: Value,
    },
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        success: bool,
        output: String,
        duration_ms: u64,
        #[serde(default)]
        inline_buttons: Vec<HermesInlineButton>,
        #[serde(default)]
        ui_actions: Vec<HermesUiAction>,
    },
    ApprovalRequired {
        approval_id: String,
        session_id: String,
        tool_name: String,
        command: String,
        risk_level: String,
        reason: String,
        #[serde(default)]
        buttons: Vec<HermesInlineButton>,
    },
    InlineButtons {
        rows: Vec<Vec<InlineActionButton>>,
    },
    CommandResult {
        outcome: CommandExecutionOutcome,
    },
    GoalProgress {
        iteration: usize,
        max_iterations: usize,
        status: String,
        note: String,
    },
    /// OpenBot-aligned live context window utilization snapshot for the active session.
    ContextUsageUpdated {
        state: SessionContextState,
    },
    /// OpenBot-aligned live compaction lifecycle event (`running`, `completed`, `failed`).
    ContextCompaction {
        session_id: String,
        compaction: ContextCompactionSnapshot,
    },
    /// Emitted when the bot enters zero-token Active Sleep via `sleep_and_watch` (or `terminal(auto_watch=true)`).
    TurnSleeping {
        session_id: String,
        turn_id: String,
        watch_id: String,
        label: String,
        resume_goal: String,
        targets_summary: String,
        timeout_secs: u64,
        user_message: String,
    },
    /// Real-time browser subagent step update forwarded to the parent turn stream.
    BrowserSubagentStep {
        subagent_session_id: String,
        browser_session_id: String,
        step_index: usize,
        operation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screenshot_path: Option<String>,
    },
    /// First-visit unknown domain approval prompt forwarded from `OriginApprovalGate`.
    BrowserDomainApprovalRequired {
        approval_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_session_id: Option<String>,
        browser_session_id: String,
        origin: String,
        host: String,
        is_loopback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_warning: Option<String>,
    },
    /// Structured mandatory human takeover alert (Payment/Login/Captcha/SensitiveAction).
    BrowserTakeoverRequired {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_session_id: Option<String>,
        browser_session_id: String,
        reason: bot_browser::TakeoverReason,
    },
    Done {
        session_id: String,
        turn_id: String,
        response_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<String>,
        iterations: usize,
        tool_calls_count: usize,
        usage: TokenUsage,
        #[serde(default)]
        buttons: Vec<Vec<InlineActionButton>>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedToolStep {
    pub tool_call_id: String,
    pub tool_name: String,
    pub arguments: Value,
    pub success: bool,
    pub output: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HermesTurnResult {
    pub session_id: String,
    pub turn_id: String,
    pub model: String,
    pub provider: String,
    pub api_mode: String,
    pub response_text: String,
    pub reasoning: Option<String>,
    pub iterations: usize,
    pub tool_calls: Vec<RecordedToolStep>,
    pub buttons: Vec<Vec<InlineActionButton>>,
    pub ui_effects: Vec<CommandUiEffect>,
    pub usage: TokenUsage,
    pub events: Vec<HermesEvent>,
}

// ============================================================================
// Runtime Settings, Heartbeat & Message Queue Managers
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionRuntimeSettings {
    pub voice_mode: bool,
    pub verbose_mode: bool,
    pub reasoning_mode: bool,
    pub yolo_mode: bool,
    pub debug_mode: bool,
    pub browser_attached: bool,
    pub active_goal: Option<String>,
    /// Optional custom persona / bot instructions override. Customizes the session `SoulProfile`
    /// while preserving Hermes base operational directives and Tier-1 toolset/self-learning doctrine.
    pub system_prompt_override: Option<String>,
    pub thinking_budget_tokens: Option<usize>,
    pub config_overrides: HashMap<String, String>,
    /// Explicitly pinned message IDs preserved verbatim across context compactions.
    #[serde(default)]
    pub pinned_message_ids: HashSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatConfig {
    pub enabled: bool,
    pub interval_secs: u64,
    pub last_tick_ms: Option<i64>,
    pub target_chat_id: Option<i64>,
    pub prompt: String,
    pub ticks_executed: u64,
    pub suppressed_ok_count: u64,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 300,
            last_tick_ms: None,
            target_chat_id: None,
            prompt: "Review active workspace tasks, cron jobs, and approvals. Respond HEARTBEAT_OK if nothing needs attention.".to_string(),
            ticks_executed: 0,
            suppressed_ok_count: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatTickOutcome {
    pub executed_at_ms: i64,
    pub suppressed: bool,
    pub response_text: String,
    pub target_chat_id: Option<i64>,
}

#[derive(Clone, Default)]
pub struct HeartbeatManager {
    inner: Arc<RwLock<HeartbeatConfig>>,
}

impl HeartbeatManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> HeartbeatConfig {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn enable(&self, interval_secs: Option<u64>) -> HeartbeatConfig {
        let mut cfg = self.inner.write().unwrap_or_else(|e| e.into_inner());
        cfg.enabled = true;
        if let Some(secs) = interval_secs {
            cfg.interval_secs = secs.max(5);
        }
        cfg.clone()
    }

    pub fn disable(&self) -> HeartbeatConfig {
        let mut cfg = self.inner.write().unwrap_or_else(|e| e.into_inner());
        cfg.enabled = false;
        cfg.clone()
    }

    pub fn set_config(&self, next: HeartbeatConfig) {
        let mut cfg = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *cfg = next;
    }

    pub fn is_due(&self, now_ms: i64) -> bool {
        let cfg = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if !cfg.enabled {
            return false;
        }
        match cfg.last_tick_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= (cfg.interval_secs as i64) * 1000,
        }
    }

    pub fn record_tick(&self, now_ms: i64, suppressed: bool) {
        let mut cfg = self.inner.write().unwrap_or_else(|e| e.into_inner());
        cfg.last_tick_ms = Some(now_ms);
        cfg.ticks_executed += 1;
        if suppressed {
            cfg.suppressed_ok_count += 1;
        }
    }

    pub fn is_heartbeat_ok(text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.eq_ignore_ascii_case("HEARTBEAT_OK")
            || trimmed.starts_with("HEARTBEAT_OK")
            || trimmed.ends_with("HEARTBEAT_OK")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub queued_at_ms: i64,
}

#[derive(Default)]
struct MessageQueueState {
    queues: HashMap<String, VecDeque<QueuedMessage>>,
    steers: HashMap<String, VecDeque<String>>,
    active_cancellations: HashMap<String, Arc<AtomicBool>>,
}

static GLOBAL_CANCEL_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

/// Returns the process-wide cancellation notifier signaled whenever any turn, subagent,
/// or tool context cancellation flag is flipped to `true`.
pub(crate) fn cancel_signal_notify() -> &'static tokio::sync::Notify {
    GLOBAL_CANCEL_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

/// Wakes all waiters awaiting event-driven cancellation across turns, subagents, and gates.
pub(crate) fn broadcast_cancel_signal() {
    cancel_signal_notify().notify_waiters();
}

#[derive(Clone, Default)]
pub struct MessageQueueManager {
    inner: Arc<Mutex<MessageQueueState>>,
    cancel_notify: Arc<tokio::sync::Notify>,
}

impl MessageQueueManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the shared cancellation notifier signaled whenever a turn is cancelled or finishes.
    pub fn cancel_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.cancel_notify)
    }

    /// Wakes any subagent/turn watchers awaiting ancestor cancellation.
    pub fn notify_cancel(&self) {
        self.cancel_notify.notify_waiters();
        broadcast_cancel_signal();
    }

    pub fn enqueue(&self, session_id: &str, text: impl Into<String>) -> QueuedMessage {
        let item = QueuedMessage {
            id: format!("q_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.to_string(),
            text: text.into(),
            queued_at_ms: Utc::now().timestamp_millis(),
        };
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .queues
            .entry(session_id.to_string())
            .or_default()
            .push_back(item.clone());
        item
    }

    pub fn pop_next(&self, session_id: &str) -> Option<QueuedMessage> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.queues.get_mut(session_id).and_then(|q| q.pop_front())
    }

    pub fn list(&self, session_id: &str) -> Vec<QueuedMessage> {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .queues
            .get(session_id)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self, session_id: &str) -> usize {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .queues
            .remove(session_id)
            .map(|q| q.len())
            .unwrap_or(0)
    }

    pub fn push_steer(&self, session_id: &str, instruction: impl Into<String>) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .steers
            .entry(session_id.to_string())
            .or_default()
            .push_back(instruction.into());
    }

    pub fn take_steers(&self, session_id: &str) -> Vec<String> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state
            .steers
            .remove(session_id)
            .map(|q| q.into_iter().collect())
            .unwrap_or_default()
    }

    pub fn register_active_turn(&self, session_id: &str, cancel: Arc<AtomicBool>) {
        let prev = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state
                .active_cancellations
                .insert(session_id.to_string(), cancel)
        };
        if let Some(old_flag) = prev {
            old_flag.store(true, Ordering::SeqCst);
            self.cancel_notify.notify_waiters();
            broadcast_cancel_signal();
        }
    }

    pub fn clear_active_turn(&self, session_id: &str) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.active_cancellations.remove(session_id);
        drop(state);
        self.cancel_notify.notify_waiters();
        broadcast_cancel_signal();
    }

    pub fn clear_active_turn_if_same(&self, session_id: &str, cancel: &Arc<AtomicBool>) {
        let removed = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let matches = state
                .active_cancellations
                .get(session_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, cancel));
            if matches {
                state.active_cancellations.remove(session_id);
                true
            } else {
                false
            }
        };
        if removed {
            self.cancel_notify.notify_waiters();
            broadcast_cancel_signal();
        }
    }

    pub fn cancel_session(&self, session_id: &str) -> bool {
        let cancelled = {
            let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(flag) = state.active_cancellations.get(session_id) {
                flag.store(true, Ordering::SeqCst);
                true
            } else {
                false
            }
        };
        if cancelled {
            self.cancel_notify.notify_waiters();
            broadcast_cancel_signal();
        }
        cancelled
    }

    pub fn is_active(&self, session_id: &str) -> bool {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.active_cancellations.contains_key(session_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronRunOutcome {
    pub job_id: String,
    pub job_name: String,
    pub status: String,
    pub response_text: String,
    pub target_chat_id: Option<i64>,
    pub next_run_at: Option<i64>,
    pub duration_ms: i64,
}

// ============================================================================
// ToolContextBridge: Bridges HermesToolContext <-> HermesStateStore/Memory/Skills
// ============================================================================

struct ToolContextBridge {
    engine: Weak<HermesEngineInner>,
    store: HermesStateStore,
    memory: MemoryManager,
    skills: SkillsManager,
    honcho: HonchoDialectics,
    default_user_id: String,
    chat_id: Option<i64>,
    ui_actions: Arc<Mutex<Vec<HermesUiAction>>>,
    agentic_backend: Option<Arc<dyn AgenticStateBackend>>,
    scope_key: String,
    cron_scope_key: String,
    caller_allowed_chat_ids: Option<HashSet<i64>>,
    caller_is_admin: bool,
    can_manage_bot: bool,
    caller_owns_bot: Option<bool>,
    caller_depth: usize,
    max_depth: usize,
    cancel_flag: Arc<AtomicBool>,
    parent_cancel_flags: Vec<Arc<AtomicBool>>,
}

impl ToolContextBridge {
    fn allows_chat(&self, chat_id: i64) -> bool {
        if self.caller_is_admin {
            return true;
        }
        match &self.caller_allowed_chat_ids {
            Some(allowed) => allowed.contains(&chat_id),
            None => true,
        }
    }

    fn is_restricted_bot_caller(&self) -> bool {
        !self.can_manage_bot && !self.caller_is_admin
    }

    fn parse_bot_id(args: &Value) -> Option<String> {
        args.get("bot_id").and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
    }

    fn resolve_cron_next_run(schedule: &str, tz: Option<&str>) -> Result<Option<i64>> {
        let mut routine = CronRoutine::new("tmp".to_string(), schedule.to_string())
            .with_time_zone(tz.map(ToString::to_string));
        if !routine.validate_expression() {
            return Err(TelegramError::Validation(format!(
                "Invalid cron or @every schedule expression: '{schedule}'"
            )));
        }
        Ok(routine
            .compute_next_run(Utc::now())
            .map(|dt| dt.timestamp_millis()))
    }
}

impl HermesStateBridge for ToolContextBridge {
    fn memory_op<'a>(
        &'a self,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            if self.is_restricted_bot_caller() {
                return Err(
                    "Forbidden: only bot owner or server admin can access or modify bot memory"
                        .to_string(),
                );
            }
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("read")
                .trim();
            let target_raw = args
                .get("target")
                .and_then(|v| v.as_str())
                .unwrap_or("memory")
                .trim();
            let section_opt = args
                .get("section")
                .and_then(|v| v.as_str())
                .and_then(fabushi_harness::MemorySectionKind::parse);
            let content = args
                .get("content")
                .or_else(|| args.get("entry"))
                .or_else(|| args.get("markdown"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let old_text = args
                .get("old_text")
                .or_else(|| args.get("match"))
                .and_then(|v| v.as_str())
                .unwrap_or("");

            if matches!(
                target_raw.to_ascii_lowercase().as_str(),
                "soul" | "soul.md" | "persona"
            ) {
                return match action {
                    "read" | "view" => {
                        let raw = self.memory.read_soul_raw().map_err(|e| e.to_string())?;
                        let char_count = raw.chars().count();
                        Ok(json!({
                            "target": "soul",
                            "file": "SOUL.md",
                            "raw": raw,
                            "char_count": char_count,
                            "char_limit": fabushi_harness::SOUL_DOC_MAX_CHARS,
                        }))
                    }
                    "write_markdown" | "set_raw" | "update" | "refine" => {
                        if content.is_empty() {
                            return Err(
                                "Missing 'content' Markdown for SOUL.md update".to_string()
                            );
                        }
                        let profile = self
                            .memory
                            .write_soul_raw(content)
                            .map_err(|e| e.to_string())?;
                        Ok(json!({
                            "target": "soul",
                            "file": "SOUL.md",
                            "action": action,
                            "changed": true,
                            "name": profile.name,
                            "char_count": content.chars().count(),
                            "char_limit": fabushi_harness::SOUL_DOC_MAX_CHARS,
                            "notice": "SOUL.md updated. Explicitly tell the user what you changed in your reply — it is your soul and they should know.",
                        }))
                    }
                    "replace" => {
                        let needle = old_text.trim();
                        if needle.is_empty() || content.is_empty() {
                            return Err(
                                "SOUL.md replace requires non-empty 'old_text' and 'content'"
                                    .to_string(),
                            );
                        }
                        let existing = self.memory.read_soul_raw().map_err(|e| e.to_string())?;
                        if !existing.contains(needle) {
                            return Err(format!("No substring matching '{needle}' found in SOUL.md"));
                        }
                        let updated = existing.replacen(needle, content, 1);
                        let profile = self
                            .memory
                            .write_soul_raw(&updated)
                            .map_err(|e| e.to_string())?;
                        Ok(json!({
                            "target": "soul",
                            "file": "SOUL.md",
                            "action": "replace",
                            "changed": true,
                            "name": profile.name,
                            "char_count": updated.chars().count(),
                            "char_limit": fabushi_harness::SOUL_DOC_MAX_CHARS,
                            "notice": "SOUL.md updated. Explicitly tell the user what you changed in your reply — it is your soul and they should know.",
                        }))
                    }
                    "add" | "append" => {
                        if content.is_empty() {
                            return Err("Missing 'content' to append to SOUL.md".to_string());
                        }
                        let existing = self.memory.read_soul_raw().map_err(|e| e.to_string())?;
                        let bullet = if content.starts_with("- ")
                            || content.starts_with("* ")
                            || content.starts_with('#')
                        {
                            content.to_string()
                        } else {
                            format!("- {content}")
                        };
                        let updated = if existing.trim().is_empty() {
                            format!("# SOUL.md\n\n{bullet}\n")
                        } else {
                            format!("{}\n{bullet}\n", existing.trim_end())
                        };
                        let profile = self
                            .memory
                            .write_soul_raw(&updated)
                            .map_err(|e| e.to_string())?;
                        Ok(json!({
                            "target": "soul",
                            "file": "SOUL.md",
                            "action": "add",
                            "changed": true,
                            "name": profile.name,
                            "char_count": updated.chars().count(),
                            "char_limit": fabushi_harness::SOUL_DOC_MAX_CHARS,
                            "notice": "SOUL.md updated. Explicitly tell the user what you changed in your reply — it is your soul and they should know.",
                        }))
                    }
                    other => Err(format!("Unsupported SOUL.md action '{other}'")),
                };
            }

            let target = MemoryTarget::parse(target_raw)
                .ok_or_else(|| format!("Invalid memory target '{target_raw}'"))?;

            match action {
                "read" | "view" => {
                    let res = self.memory.read(target).map_err(|e| e.to_string())?;
                    serde_json::to_value(res).map_err(|e| e.to_string())
                }
                "add" | "append" => {
                    let res = self
                        .memory
                        .add_with_section(target, content, section_opt, false)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(res).map_err(|e| e.to_string())
                }
                "replace" => {
                    let res = self
                        .memory
                        .replace(target, old_text, content)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(res).map_err(|e| e.to_string())
                }
                "remove" | "delete" | "rm" | "forget" => {
                    let needle = if old_text.is_empty() {
                        content
                    } else {
                        old_text
                    };
                    let res = self
                        .memory
                        .remove(target, needle)
                        .map_err(|e| e.to_string())?;
                    self.memory.reload_all_session_snapshots();
                    serde_json::to_value(res).map_err(|e| e.to_string())
                }
                "write_markdown" | "set_raw" => {
                    if target == MemoryTarget::Memory {
                        let res = self
                            .memory
                            .write_memory_markdown_doc(content)
                            .map_err(|e| e.to_string())?;
                        serde_json::to_value(res).map_err(|e| e.to_string())
                    } else {
                        let res = self
                            .memory
                            .set_raw(target, content)
                            .map_err(|e| e.to_string())?;
                        self.memory.reload_all_session_snapshots();
                        serde_json::to_value(res).map_err(|e| e.to_string())
                    }
                }
                "tidy" | "curate" => {
                    let outcome = self
                        .memory
                        .tidy_memory_markdown_doc(true)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(outcome).map_err(|e| e.to_string())
                }
                "clear" => {
                    let res = self.memory.clear(target).map_err(|e| e.to_string())?;
                    self.memory.reload_all_session_snapshots();
                    serde_json::to_value(res).map_err(|e| e.to_string())
                }
                other => Err(format!("Unsupported memory action '{other}'")),
            }
        })
    }

    fn skill_op<'a>(
        &'a self,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            if self.is_restricted_bot_caller() {
                return Err(
                    "Forbidden: only bot owner or server admin can access or modify bot skills"
                        .to_string(),
                );
            }
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list");
            match action {
                "list" => {
                    let filter = args.get("filter").and_then(|v| v.as_str());
                    let list = self.skills.skills_list(filter);
                    let items: Vec<Value> = list
                        .into_iter()
                        .map(|d| {
                            json!({"name": d.frontmatter.name, "description": d.frontmatter.description, "tags": d.frontmatter.tags, "origin": d.frontmatter.origin.as_str(), "trusted": d.trusted, })
                        })
                        .collect();
                    Ok(json!({ "skills": items }))
                }
                "view" => {
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let doc = self.skills.skill_view(name).map_err(|e| e.to_string())?;
                    serde_json::to_value(doc).map_err(|e| e.to_string())
                }
                "create" => {
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?
                        .to_string();
                    let body = args
                        .get("content")
                        .or_else(|| args.get("body"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let description = args
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let tags = args.get("tags").and_then(|v| v.as_array()).map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect()
                    });
                    let toolsets = args.get("toolsets").and_then(|v| v.as_array()).map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect()
                    });
                    let doc = self
                        .skills
                        .skill_create(CreateSkillRequest {
                            name,
                            description,
                            body,
                            platforms: None,
                            toolsets,
                            tags,
                            version: None,
                            origin: Some(SkillOrigin::User),
                            trusted: Some(true),
                        })
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(doc).map_err(|e| e.to_string())
                }
                "patch" => {
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let old_text = args.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
                    let new_text = args
                        .get("new_text")
                        .or_else(|| args.get("content"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let doc = self
                        .skills
                        .skill_patch(name, old_text, new_text)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(doc).map_err(|e| e.to_string())
                }
                "delete" => {
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let deleted = self.skills.skill_delete(name).map_err(|e| e.to_string())?;
                    Ok(json!({ "name": name, "deleted": deleted }))
                }
                "save_distilled_browser_script" => {
                    let app_val = args
                        .get("app")
                        .ok_or_else(|| "Missing required 'app'".to_string())?;
                    let app: bot_browser::AutomationScriptApp =
                        serde_json::from_value(app_val.clone()).map_err(|e| e.to_string())?;
                    let doc = self
                        .skills
                        .save_distilled_browser_script_skill(&app)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(doc).map_err(|e| e.to_string())
                }
                other => Err(format!("Unsupported skill action '{other}'")),
            }
        })
    }

    fn session_search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let clamped = limit.clamp(1, 50);
            let fetch_limit = clamped.saturating_mul(4).max(50);
            let raw_hits = self
                .store
                .session_search(query, None, fetch_limit)
                .map_err(|e| e.to_string())?;
            let mut hits = Vec::new();
            for hit in raw_hits {
                let Ok(Some(sess)) = self.store.get_session(&hit.session_id) else {
                    continue;
                };
                let allowed = if let Some(cid) = self.chat_id {
                    sess.chat_id == Some(cid)
                } else if self.default_user_id != "default_user" {
                    let owner_match = serde_json::from_str::<Value>(&sess.metadata_json)
                        .ok()
                        .and_then(|m| {
                            m.get("owner_user_id").and_then(|v| {
                                v.as_str().map(|s| s == self.default_user_id).or_else(|| {
                                    v.as_i64().map(|n| n.to_string() == self.default_user_id)
                                })
                            })
                        })
                        .unwrap_or(false);
                    sess.chat_id.is_none() && owner_match
                } else {
                    let has_owner = serde_json::from_str::<Value>(&sess.metadata_json)
                        .ok()
                        .and_then(|m| m.get("owner_user_id").cloned())
                        .is_some_and(|v| !v.is_null());
                    sess.chat_id.is_none() && !has_owner
                };
                if allowed {
                    hits.push(hit);
                    if hits.len() >= clamped {
                        break;
                    }
                }
            }
            Ok(json!({"query": query, "count": hits.len(), "hits": hits, }))
        })
    }

    fn honcho_op<'a>(
        &'a self,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("profile");
            let req_user_id = args
                .get("user_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(uid) = req_user_id {
                if self.default_user_id != "default_user" && uid != self.default_user_id {
                    let numeric_matches = parse_numeric_user_id(Some(uid))
                        .is_some_and(|n| n.to_string() == self.default_user_id);
                    if !numeric_matches {
                        return Err("Cross-user Honcho access denied".to_string());
                    }
                }
            }
            let user_id = if self.default_user_id != "default_user" {
                &self.default_user_id
            } else {
                req_user_id.unwrap_or(&self.default_user_id)
            };
            match action {
                "record_observation" => {
                    let obs = args
                        .get("observation")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'observation'".to_string())?;
                    let cat_raw = args
                        .get("category")
                        .and_then(|v| v.as_str())
                        .unwrap_or("fact");
                    let cat = ObservationCategory::parse(cat_raw);
                    let conf = args
                        .get("confidence")
                        .and_then(|v| v.as_f64())
                        .map(|f| f as f32)
                        .unwrap_or(0.85);
                    let rec = self
                        .honcho
                        .record_observation(user_id, cat, obs, conf, None)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(rec).map_err(|e| e.to_string())
                }
                "query" => {
                    let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    let res = self.honcho.query(user_id, q).map_err(|e| e.to_string())?;
                    serde_json::to_value(res).map_err(|e| e.to_string())
                }
                "profile" => {
                    let prof = self.honcho.profile(user_id).map_err(|e| e.to_string())?;
                    serde_json::to_value(prof).map_err(|e| e.to_string())
                }
                other => Err(format!("Unsupported honcho action '{other}'")),
            }
        })
    }

    fn cron_op<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .to_ascii_lowercase();
            let validate_target_cid = |key: &str| -> std::result::Result<Option<i64>, String> {
                if let Some(val) = args.get(key).filter(|v| !v.is_null()) {
                    let cid = val
                        .as_i64()
                        .ok_or_else(|| format!("Invalid integer '{key}'"))?;
                    if !self.allows_chat(cid) {
                        return Err(format!(
                            "Forbidden: caller is not an active member of {key} ({cid})"
                        ));
                    }
                    Ok(Some(cid))
                } else {
                    Ok(None)
                }
            };
            let explicit_target_cid = validate_target_cid("target_chat_id")?;
            let _ = validate_target_cid("chat_id")?;
            if let Some(cid) = self.chat_id {
                if !self.allows_chat(cid) {
                    return Err("Forbidden: caller is not an active member of chat".to_string());
                }
            }

            if let Some(backend) = &self.agentic_backend {
                let mut effective_args = args.clone();
                if action == "create" && explicit_target_cid.is_none() {
                    if let (Some(cid), Some(obj)) = (self.chat_id, effective_args.as_object_mut()) {
                        obj.insert("target_chat_id".to_string(), json!(cid));
                    }
                }
                if matches!(
                    action.as_str(),
                    "get" | "preview" | "history" | "pause" | "resume" | "delete" | "run_now"
                ) && self.caller_allowed_chat_ids.is_some()
                    && !self.caller_is_admin
                {
                    if let Some(id) = args.get("id").and_then(Value::as_str) {
                        if let Ok(job) = backend
                            .cron_op(&self.cron_scope_key, &json!({ "action": "get", "id": id }))
                            .await
                        {
                            if let Some(tcid) = job.get("target_chat_id").and_then(Value::as_i64) {
                                if !self.allows_chat(tcid) {
                                    return Err("Forbidden: caller is not an active member of cron job's target chat".to_string());
                                }
                            }
                        }
                    }
                }
                let mut out = backend
                    .cron_op(&self.cron_scope_key, &effective_args)
                    .await?;
                if action == "list"
                    && self.caller_allowed_chat_ids.is_some()
                    && !self.caller_is_admin
                {
                    if let Some(jobs) = out.get_mut("jobs").and_then(Value::as_array_mut) {
                        jobs.retain(|j| {
                            j.get("target_chat_id")
                                .and_then(Value::as_i64)
                                .is_none_or(|cid| self.allows_chat(cid))
                        });
                    }
                }
                return Ok(out);
            }

            let check_store_job_access = |job: &CronJobRecord| -> std::result::Result<(), String> {
                if let Some(cid) = job.target_chat_id.or(job.origin_chat_id) {
                    if !self.allows_chat(cid) {
                        return Err(
                            "Forbidden: caller is not an active member of cron job's chat"
                                .to_string(),
                        );
                    }
                } else if self.caller_allowed_chat_ids.is_some() && !self.caller_is_admin {
                    let owner = self.store.kv_get("cron_job_owner", &job.id).ok().flatten();
                    if owner.as_deref() != Some(self.default_user_id.as_str()) {
                        return Err("Forbidden: caller does not own this cron job".to_string());
                    }
                }
                Ok(())
            };

            match action.as_str() {
                "list" => {
                    let mut jobs = self
                        .store
                        .list_cron_jobs(false)
                        .map_err(|e| e.to_string())?;
                    if self.caller_allowed_chat_ids.is_some() && !self.caller_is_admin {
                        jobs.retain(|j| check_store_job_access(j).is_ok());
                    }
                    Ok(json!({ "jobs": jobs }))
                }
                "create" => {
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Fabushi Scheduled Task")
                        .to_string();
                    let schedule = args
                        .get("schedule")
                        .and_then(|v| v.as_str())
                        .unwrap_or("@every 1h")
                        .to_string();
                    let timezone = args
                        .get("timezone")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    let next_run_at = Self::resolve_cron_next_run(&schedule, timezone.as_deref())
                        .map_err(|e| e.to_string())?;
                    let requested_id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    if let Some(ref existing_id) = requested_id {
                        if let Some(existing) = self
                            .store
                            .get_cron_job(existing_id)
                            .map_err(|e| e.to_string())?
                        {
                            check_store_job_access(&existing)?;
                        }
                    }
                    let job = self
                        .store
                        .create_cron_job(CreateCronJobRequest {
                            id: requested_id,
                            name,
                            schedule,
                            timezone,
                            target_chat_id: explicit_target_cid.or(self.chat_id),
                            prompt: args
                                .get("prompt")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            model: args
                                .get("model")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            skills: None,
                            enabled: Some(true),
                            deliver_to: Self::parse_bot_id(args),
                            origin_chat_id: self.chat_id,
                            next_run_at,
                        })
                        .map_err(|e| e.to_string())?;
                    if self.default_user_id != "default_user" {
                        let _ = self
                            .store
                            .kv_set("cron_job_owner", &job.id, &self.default_user_id);
                    }
                    serde_json::to_value(job).map_err(|e| e.to_string())
                }
                "get" | "preview" | "history" => {
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    let jobs = self
                        .store
                        .list_cron_jobs(false)
                        .map_err(|e| e.to_string())?;
                    let job = jobs
                        .into_iter()
                        .find(|j| j.id == id)
                        .ok_or_else(|| format!("Cron job '{id}' not found"))?;
                    check_store_job_access(&job)?;
                    if action == "history" {
                        let history = self
                            .store
                            .list_cron_history(id, 20)
                            .map_err(|e| e.to_string())?;
                        return Ok(json!({ "id": id, "history": history }));
                    }
                    if action == "preview" {
                        let routine = CronRoutine::new(job.id.clone(), job.schedule.clone())
                            .with_time_zone(job.timezone.clone());
                        let summary = routine.preview_next_7_days(Utc::now());
                        return Ok(
                            json!({"id": job.id, "schedule": job.schedule, "scheduled_fires_next_7_days": summary.scheduled_fires_next_7_days, "fires_on_weekend": summary.fires_on_weekend, "fires_overnight": summary.fires_overnight, }),
                        );
                    }
                    serde_json::to_value(job).map_err(|e| e.to_string())
                }
                "pause" | "resume" => {
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(job) = self.store.get_cron_job(id).map_err(|e| e.to_string())? {
                        check_store_job_access(&job)?;
                    }
                    let enabled = action == "resume";
                    let updated = self
                        .store
                        .update_cron_job(
                            id,
                            CronJobPatch {
                                enabled: Some(enabled),
                                ..Default::default()
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(updated).map_err(|e| e.to_string())
                }
                "delete" => {
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(job) = self.store.get_cron_job(id).map_err(|e| e.to_string())? {
                        check_store_job_access(&job)?;
                    }
                    let deleted = self.store.delete_cron_job(id).map_err(|e| e.to_string())?;
                    Ok(json!({ "id": id, "deleted": deleted }))
                }
                "run_now" => {
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'id'".to_string())?;
                    if let Some(job) = self.store.get_cron_job(id).map_err(|e| e.to_string())? {
                        check_store_job_access(&job)?;
                    }
                    if let Some(inner) = self.engine.upgrade() {
                        let eng = HermesEngine { inner };
                        let outcome = eng.run_cron_job_now(id).await.map_err(|e| e.to_string())?;
                        return serde_json::to_value(outcome).map_err(|e| e.to_string());
                    }
                    Err(format!(
                        "Cannot execute cron job '{id}': HermesEngine runtime is unavailable (refusing fake trigger stub)"
                    ))
                }
                other => Err(format!("Unsupported cron action '{other}'")),
            }
        })
    }

    fn kanban_op<'a>(
        &'a self,
        action: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            if let Some(backend) = &self.agentic_backend {
                return backend.kanban_op(&self.scope_key, action, args).await;
            }
            match action {
                "kanban_list_boards" => {
                    let boards = self.store.list_kanban_boards().map_err(|e| e.to_string())?;
                    Ok(json!({ "boards": boards }))
                }
                "kanban_create_board" => {
                    let name = args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'name'".to_string())?;
                    let desc = args
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let cols = args.get("columns").and_then(|v| v.as_array()).map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect()
                    });
                    let board = self
                        .store
                        .create_kanban_board(name, desc, cols)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(board).map_err(|e| e.to_string())
                }
                "kanban_get_board" => {
                    let board_id = args
                        .get("board_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'board_id'".to_string())?;
                    let board = self
                        .store
                        .get_kanban_board(board_id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Board '{board_id}' not found"))?;
                    let cards = self
                        .store
                        .list_kanban_cards(board_id, None)
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "board": board, "cards": cards }))
                }
                "kanban_create_card" => {
                    let board_id = args
                        .get("board_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'board_id'".to_string())?
                        .to_string();
                    let title = args
                        .get("title")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'title'".to_string())?
                        .to_string();
                    let card = self
                        .store
                        .create_kanban_card(CreateKanbanCardRequest {
                            id: None,
                            board_id,
                            column_name: args
                                .get("column")
                                .or_else(|| args.get("column_name"))
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            title,
                            description: args
                                .get("description")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            priority: args
                                .get("priority")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            assignee: args
                                .get("assignee")
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            labels: args.get("labels").and_then(|v| v.as_array()).map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(ToString::to_string))
                                    .collect()
                            }),
                        })
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_get_card" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let card = self
                        .store
                        .get_kanban_card(card_id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Card '{card_id}' not found"))?;
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_update_card" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let card = self
                        .store
                        .update_kanban_card(
                            card_id,
                            KanbanCardPatch {
                                title: args
                                    .get("title")
                                    .and_then(|v| v.as_str())
                                    .map(ToString::to_string),
                                description: args
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .map(ToString::to_string),
                                priority: args
                                    .get("priority")
                                    .and_then(|v| v.as_str())
                                    .map(ToString::to_string),
                                labels: args.get("labels").and_then(|v| v.as_array()).map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(ToString::to_string))
                                        .collect()
                                }),
                                ..Default::default()
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_move_card" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let col = args
                        .get("column")
                        .or_else(|| args.get("target_column"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'column'".to_string())?;
                    let pos = args.get("position").and_then(|v| v.as_i64());
                    let card = self
                        .store
                        .move_kanban_card(card_id, col, pos)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_delete_card" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let deleted = self
                        .store
                        .delete_kanban_card(card_id)
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "card_id": card_id, "deleted": deleted }))
                }
                "kanban_assign_card" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let assignee = args
                        .get("assignee")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    let card = self
                        .store
                        .update_kanban_card(
                            card_id,
                            KanbanCardPatch {
                                assignee: Some(assignee),
                                ..Default::default()
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_add_comment" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let body = args
                        .get("body")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'body'".to_string())?;
                    let author = args
                        .get("author")
                        .and_then(|v| v.as_str())
                        .unwrap_or("hermes");
                    let card = self
                        .store
                        .add_kanban_comment(card_id, author, body)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_list_comments" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let card = self
                        .store
                        .get_kanban_card(card_id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Card '{card_id}' not found"))?;
                    Ok(json!({ "card_id": card_id, "comments": card.comments }))
                }
                "kanban_add_checklist" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let items: Vec<String> = args
                        .get("items")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(ToString::to_string))
                                .collect()
                        })
                        .filter(|v: &Vec<String>| !v.is_empty())
                        .unwrap_or_else(|| {
                            args.get("title")
                                .and_then(|v| v.as_str())
                                .map(|t| vec![t.to_string()])
                                .unwrap_or_default()
                        });
                    let mut latest = None;
                    for item in items {
                        latest = Some(
                            self.store
                                .add_kanban_checklist_item(card_id, &item)
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    let card = match latest {
                        Some(c) => c,
                        None => self
                            .store
                            .get_kanban_card(card_id)
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| format!("Card '{card_id}' not found"))?,
                    };
                    serde_json::to_value(card).map_err(|e| e.to_string())
                }
                "kanban_toggle_checklist" => {
                    let card_id = args
                        .get("card_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "Missing required 'card_id'".to_string())?;
                    let card = self
                        .store
                        .get_kanban_card(card_id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Card '{card_id}' not found"))?;
                    let item_id = if let Some(id) = args.get("item_id").and_then(|v| v.as_str()) {
                        id.to_string()
                    } else {
                        let idx =
                            args.get("item_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        card.checklist
                            .get(idx)
                            .map(|i| i.id.clone())
                            .ok_or_else(|| format!("Checklist item index {idx} out of range"))?
                    };
                    let updated = self
                        .store
                        .toggle_kanban_checklist_item(card_id, &item_id)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(updated).map_err(|e| e.to_string())
                }
                "kanban_search_cards" => {
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    let board_id = args.get("board_id").and_then(|v| v.as_str());
                    let cards = self
                        .store
                        .search_kanban_cards(query, board_id)
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "count": cards.len(), "cards": cards }))
                }
                other => Err(format!("Unsupported Kanban tool '{other}'")),
            }
        })
    }

    fn delegate_subagent<'a>(
        &'a self,
        req: SubagentDelegationRequest,
    ) -> BoxFuture<'a, std::result::Result<SubagentDelegationOutcome, String>> {
        Box::pin(async move {
            let bridge_depth_cap = self.max_depth.min(8);
            let effective_req_max_depth = req.max_depth.min(bridge_depth_cap);
            let effective_depth = req.depth.max(self.caller_depth.saturating_add(1));
            if effective_depth > effective_req_max_depth {
                return Err(format!(
                    "Subagent depth {} exceeds max_depth {}",
                    effective_depth, effective_req_max_depth
                ));
            }
            let mut ancestor_cancels = self.parent_cancel_flags.clone();
            ancestor_cancels.push(Arc::clone(&self.cancel_flag));
            if ancestor_cancels.iter().any(|f| f.load(Ordering::SeqCst)) {
                return Err(
                    "Subagent execution cancelled because parent turn was cancelled".to_string(),
                );
            }

            let started = Instant::now();
            let Some(inner) = self.engine.upgrade() else {
                return Err("HermesEngine dropped before subagent execution".to_string());
            };
            let engine = HermesEngine { inner };
            let child_session_id = format!("sub_{}_{}", req.parent_session_id, req.task_id);

            // Monotonically narrow delegated subagent permissions against the parent session's
            // active registry (and locked policy if parent is itself a subagent).
            let parent_reg = engine.session_toolset_registry(&req.parent_session_id);
            let mut locked_policy = {
                let guard = parent_reg.read().unwrap_or_else(|e| e.into_inner());
                let parent_depth_cap = guard
                    .locked_policy()
                    .and_then(|p| p.max_delegation_depth)
                    .map(|d| effective_req_max_depth.min(d))
                    .unwrap_or(effective_req_max_depth);
                if effective_depth > parent_depth_cap {
                    return Err(format!(
                        "Subagent depth {} exceeds parent max_depth {}",
                        effective_depth, parent_depth_cap
                    ));
                }
                if req.toolsets.is_empty() {
                    let safe_defaults = ToolsetPreset::Safe.toolsets();
                    let pol = guard
                        .derive_child_locked_policy(Some(&safe_defaults), Some(parent_depth_cap));
                    if pol.allowed_toolsets.is_empty() {
                        guard.derive_child_locked_policy(None, Some(parent_depth_cap))
                    } else {
                        pol
                    }
                } else {
                    let pol = guard
                        .derive_child_locked_policy(Some(&req.toolsets), Some(parent_depth_cap));
                    if pol.allowed_toolsets.is_empty() {
                        return Err(
                            "Delegated subagent requested toolsets outside parent policy"
                                .to_string(),
                        );
                    }
                    pol
                }
            };
            // Never allow unbounded recursion past the effective max_depth.
            let effective_max_depth = locked_policy
                .max_delegation_depth
                .unwrap_or(effective_req_max_depth)
                .min(effective_req_max_depth);
            locked_policy.max_delegation_depth = Some(effective_max_depth);
            if effective_depth >= effective_max_depth {
                locked_policy.allowed_toolsets.remove(&ToolsetId::Subagents);
                locked_policy
                    .denied_tools
                    .insert("delegate_task".to_string());
            }

            let effective_toolsets_list: Vec<ToolsetId> =
                locked_policy.allowed_toolsets.iter().copied().collect();
            let role_prompt = format!(
                "You are a focused Fabushi subagent in role '{}'. Complete the assigned task cleanly and concisely.\nAllowed toolsets: {:?}",
                req.role, effective_toolsets_list
            );
            let child_security = engine
                .inner
                .security
                .read()
                .map(|sec| sec.for_delegated_subagent())
                .unwrap_or_else(|_| {
                    SecurityEngine::new(&engine.inner.config.workspace_root)
                        .with_mode(ApprovalMode::Strict)
                });
            let child_cancel_flag = Arc::new(AtomicBool::new(false));
            // Explicitly propagate parent caller privilege boundaries (never fall back to `None` -> `true`).
            let inherited_owns_bot = self.caller_owns_bot.unwrap_or(self.can_manage_bot);
            let child_req = HermesTurnRequest {
                session_id: Some(child_session_id.clone()),
                chat_id: self.chat_id,
                bot_id: None,
                bot_name: None,
                user_id: Some(self.default_user_id.clone()),
                source: "subagent".to_string(),
                prompt: req.prompt.clone(),
                model: req.model.clone(),
                system_prompt: Some(role_prompt),
                thinking_budget_tokens: None,
                preset: None,
                max_iterations: Some(6),
                max_tokens: None,
                temperature: None,
                skip_slash_commands: true,
                caller_depth: effective_depth,
                caller_allowed_chat_ids: self.caller_allowed_chat_ids.clone(),
                caller_is_admin: self.caller_is_admin,
                caller_owns_bot: Some(inherited_owns_bot),
                scoped_security: Some(Arc::new(child_security)),
                locked_tool_policy: Some(locked_policy.clone()),
                parent_cancel_flags: ancestor_cancels.clone(),
                external_cancel_flag: Some(Arc::clone(&child_cancel_flag)),
                ..Default::default()
            };

            let engine_timeout_secs = engine.subagent_timeout().as_secs().max(1);
            let timeout_secs = req
                .timeout_secs
                .map(|t| t.clamp(1, engine_timeout_secs))
                .unwrap_or(engine_timeout_secs);

            let reg = ToolsetRegistry::new_locked(locked_policy);
            engine.set_session_toolset_registry(&child_session_id, reg);

            struct SubagentCleanupGuard {
                engine: HermesEngine,
                child_session_id: String,
                child_cancel_flag: Arc<AtomicBool>,
                abort_handle: Option<tokio::task::AbortHandle>,
            }
            impl Drop for SubagentCleanupGuard {
                fn drop(&mut self) {
                    self.child_cancel_flag.store(true, Ordering::SeqCst);
                    self.engine.inner.queues.notify_cancel();
                    if let Some(ah) = self.abort_handle.take() {
                        ah.abort();
                    }
                    self.engine
                        .remove_session_toolset_registry(&self.child_session_id);
                }
            }

            let mut cleanup_guard = SubagentCleanupGuard {
                engine: engine.clone(),
                child_session_id: child_session_id.clone(),
                child_cancel_flag: Arc::clone(&child_cancel_flag),
                abort_handle: None,
            };

            // Spawn on tokio to break mutual recursion of async state machines while enabling parallel subtasks.
            let engine_for_task = engine.clone();
            let mut handle = tokio::spawn(async move { engine_for_task.run_turn(child_req).await });
            cleanup_guard.abort_handle = Some(handle.abort_handle());

            let wait_parent_cancel = async {
                loop {
                    let notified = cancel_signal_notify().notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if ancestor_cancels.iter().any(|f| f.load(Ordering::SeqCst)) {
                        break;
                    }
                    notified.await;
                }
            };

            let human_wait_counter = engine.browser_registry().human_wait_counter();
            let outcome = tokio::select! {
                biased;
                _ = wait_parent_cancel => {
                    child_cancel_flag.store(true, Ordering::SeqCst);
                    engine.inner.queues.notify_cancel();
                    handle.abort();
                    Err("Subagent task cancelled because parent turn was cancelled".to_string())
                }
                timed = run_with_pausable_timeout(
                    Duration::from_secs(timeout_secs),
                    None,
                    Some(human_wait_counter),
                    &mut handle,
                ) => {
                    if ancestor_cancels.iter().any(|f| f.load(Ordering::SeqCst)) {
                        child_cancel_flag.store(true, Ordering::SeqCst);
                        engine.inner.queues.notify_cancel();
                        handle.abort();
                        Err("Subagent task cancelled because parent turn was cancelled".to_string())
                    } else {
                        match timed {
                            Ok(Ok(Ok(res))) => Ok(SubagentDelegationOutcome {
                                task_id: req.task_id,
                                role: req.role,
                                success: true,
                                summary: res.response_text,
                                tool_calls_used: res.tool_calls.len(),
                                duration_ms: started.elapsed().as_millis() as u64,
                            }),
                            Ok(Ok(Err(e))) => Err(e.to_string()),
                            Ok(Err(join_err)) => Err(format!("Subagent task panicked or cancelled: {join_err}")),
                            Err(_) => {
                                child_cancel_flag.store(true, Ordering::SeqCst);
                                engine.inner.queues.notify_cancel();
                                handle.abort();
                                Err(format!(
                                    "Subagent task '{}' timed out after {}s",
                                    req.task_id, timeout_secs
                                ))
                            }
                        }
                    }
                }
            };

            drop(cleanup_guard);
            outcome
        })
    }

    fn emit_ui_action<'a>(
        &'a self,
        action: HermesUiAction,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            if let Ok(mut guard) = self.ui_actions.lock() {
                guard.push(action.clone());
            }
            if let Some(backend) = &self.agentic_backend {
                if let Ok(val) = backend
                    .desktop_ui_act(&self.scope_key, action.clone())
                    .await
                {
                    return Ok(val);
                }
            }
            Ok(json!({ "ok": true, "action_type": action.action_type }))
        })
    }

    fn record_checkpoint<'a>(
        &'a self,
        session_id: &'a str,
        turn_index: u64,
        file_path: &'a str,
        original_content: Option<&'a [u8]>,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            if let Some(backend) = &self.agentic_backend {
                let _ = backend
                    .record_checkpoint(session_id, turn_index, file_path, original_content)
                    .await;
            }
            let content_str = original_content.map(|b| String::from_utf8_lossy(b).into_owned());
            self.store
                .save_checkpoint(
                    session_id,
                    turn_index as i64,
                    file_path,
                    content_str.as_deref(),
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    fn record_approval<'a>(
        &'a self,
        approval: PendingApproval,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            if let Some(backend) = &self.agentic_backend {
                let _ = backend.record_approval(approval.clone()).await;
            }
            self.store
                .enqueue_approval(CreateApprovalRequest {
                    id: Some(approval.id),
                    session_id: approval.session_id,
                    command: approval.command,
                    risk_level: approval.risk_level,
                    pattern_name: approval.rule_id.unwrap_or(approval.tool_name),
                })
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    fn connections_op<'a>(
        &'a self,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            if let Some(backend) = &self.agentic_backend {
                backend.connections_op(&self.scope_key, args).await
            } else {
                Err("connections_op not bridged".to_string())
            }
        })
    }

    fn desktop_ui_inspect<'a>(&'a self) -> BoxFuture<'a, std::result::Result<Value, String>> {
        Box::pin(async move {
            if let Some(backend) = &self.agentic_backend {
                backend.desktop_ui_inspect(&self.scope_key).await
            } else {
                Err("desktop_ui_inspect not bridged".to_string())
            }
        })
    }

    fn record_lineage<'a>(
        &'a self,
        task_id: &'a str,
        parent_session_id: Option<&'a str>,
        role: &'a str,
        status: &'a str,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            if let Some(backend) = &self.agentic_backend {
                backend
                    .record_lineage(&self.scope_key, task_id, parent_session_id, role, status)
                    .await
            } else {
                Ok(())
            }
        })
    }
}

// ============================================================================
// Caller Scope & CommandHost Adapter bound to (HermesEngine, session_id)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CommandCallerScope {
    pub user_id: String,
    pub allowed_chat_ids: HashSet<i64>,
    pub is_admin: bool,
    pub bot_config_allowed: bool,
}

impl CommandCallerScope {
    pub fn allows_session(&self, sess: &SessionRecord) -> bool {
        if self.is_admin {
            return true;
        }
        if let Some(cid) = sess.chat_id {
            return self.allowed_chat_ids.contains(&cid);
        }
        serde_json::from_str::<Value>(&sess.metadata_json)
            .ok()
            .and_then(|m| {
                m.get("owner_user_id").and_then(|v| {
                    v.as_str()
                        .map(|s| s == self.user_id)
                        .or_else(|| v.as_i64().map(|n| n.to_string() == self.user_id))
                })
            })
            .unwrap_or(false)
    }

    pub fn allows_chat(&self, chat_id: i64) -> bool {
        self.is_admin || self.allowed_chat_ids.contains(&chat_id)
    }

    pub fn allows_bot_config(&self) -> bool {
        self.is_admin || self.bot_config_allowed
    }
}

pub type AcpCallerScope = CommandCallerScope;

struct EngineCommandHost<'a> {
    engine: &'a HermesEngine,
    session_id: String,
    chat_id: Option<i64>,
    bot_id: Option<String>,
    caller_scope: Option<CommandCallerScope>,
}

impl<'a> EngineCommandHost<'a> {
    fn ensure_bot_config_allowed(&self) -> std::result::Result<(), String> {
        let is_bot_engine = self.engine.bound_agent_id().is_some() || self.bot_id.is_some();
        if is_bot_engine {
            if let Some(ref sc) = self.caller_scope {
                if !sc.allows_bot_config() {
                    return Err("Forbidden: only bot owner or server admin can access or modify bot configuration".into());
                }
            }
        }
        Ok(())
    }

    fn scope_key(&self) -> Option<String> {
        self.chat_id
            .map(|cid| scope_key_for(cid, self.bot_id.as_deref().unwrap_or("default")))
    }

    fn update_active_session_pointer(&mut self, new_session_id: &str) {
        self.session_id = new_session_id.to_string();
        if let Some(key) = self.scope_key() {
            let val = json!({ "session_id": new_session_id }).to_string();
            let _ = self
                .engine
                .store()
                .kv_set("active_chat_session", &key, &val);
        }
    }

    fn caller_user_id_str(&self) -> Option<String> {
        self.caller_scope.as_ref().map(|sc| sc.user_id.to_string())
    }

    fn active_providers(&self) -> ProviderRouter {
        let uid = self.caller_user_id_str();
        self.engine.resolve_providers(uid.as_deref())
    }

    fn persist_active_providers(&self) {
        if let Some(uid) = self.caller_user_id_str() {
            self.engine.persist_user_providers_state(&uid);
        } else {
            self.engine.persist_providers_state();
        }
    }
}

impl CommandHost for EngineCommandHost<'_> {
    fn active_session_id(&self) -> String {
        self.session_id.clone()
    }

    fn new_session(&mut self, title: Option<&str>) -> std::result::Result<String, String> {
        let _ = self.engine.store().end_session(&self.session_id);
        let (_, model, api_mode) = self.active_providers().active_info();
        let metadata = self
            .caller_scope
            .as_ref()
            .map(|sc| json!({ "owner_user_id": sc.user_id }));
        let rec = self
            .engine
            .store()
            .create_session(CreateSessionRequest {
                id: None,
                chat_id: self.chat_id,
                bot_id: self.bot_id.clone(),
                source: Some("hermes".into()),
                model: Some(model),
                api_mode: Some(api_mode.as_str().to_string()),
                title: title.map(ToString::to_string),
                metadata,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        self.update_active_session_pointer(&rec.id);
        Ok(rec.id)
    }

    fn clear_session_messages(&mut self) -> std::result::Result<usize, String> {
        let msgs = self
            .engine
            .store()
            .get_messages(&self.session_id, None)
            .map_err(|e| e.to_string())?;
        let count = msgs.len();
        self.engine
            .store()
            .replace_session_messages(&self.session_id, Vec::new())
            .map_err(|e| e.to_string())?;
        self.engine
            .save_context_guard(&self.session_id, ContextCompactionGuardState::default());
        Ok(count)
    }

    fn branch_session(&mut self, name: Option<&str>) -> std::result::Result<String, String> {
        let branched = self
            .engine
            .store()
            .branch_session(&self.session_id, None, name.map(ToString::to_string))
            .map_err(|e| e.to_string())?;
        self.update_active_session_pointer(&branched.id);
        Ok(branched.id)
    }

    fn list_branches(&self) -> std::result::Result<Vec<CommandBranchInfo>, String> {
        let list = self
            .engine
            .store()
            .list_branches(&self.session_id)
            .map_err(|e| e.to_string())?;
        Ok(list
            .into_iter()
            .map(|s| CommandBranchInfo {
                session_id: s.id.clone(),
                title: s.title.unwrap_or_else(|| "(untitled)".into()),
                parent_session_id: s.parent_session_id,
                message_count: s.message_count.max(0) as usize,
                active: s.id == self.session_id,
            })
            .collect())
    }

    fn checkout_branch(&mut self, target: &str) -> std::result::Result<String, String> {
        if let Some(sess) = self
            .engine
            .store()
            .get_session(target)
            .map_err(|e| e.to_string())?
        {
            if let Some(ref sc) = self.caller_scope {
                if !sc.allows_session(&sess) {
                    return Err("Forbidden: cannot checkout session not owned by caller".into());
                }
            }
            self.update_active_session_pointer(&sess.id);
            return Ok(sess.id);
        }
        let branches = self
            .engine
            .store()
            .list_branches(&self.session_id)
            .map_err(|e| e.to_string())?;
        if let Some(found) = branches.into_iter().find(|b| {
            b.id == target
                || b.title
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(target))
        }) {
            if let Some(ref sc) = self.caller_scope {
                if !sc.allows_session(&found) {
                    return Err("Forbidden: cannot checkout session not owned by caller".into());
                }
            }
            self.update_active_session_pointer(&found.id);
            return Ok(found.id);
        }
        Err(format!("Branch or session '{target}' not found"))
    }

    fn undo_last_turn(&mut self) -> std::result::Result<String, String> {
        let res = self
            .engine
            .store()
            .undo_last_turn(&self.session_id)
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "Removed {} message(s) from session `{}` (remaining: {}, seq: {}).",
            res.removed_count, res.session_id, res.remaining_message_count, res.rolled_back_to_seq
        ))
    }

    fn rollback_last_checkpoint(&mut self) -> std::result::Result<String, String> {
        let report = self
            .engine
            .rollback_turn(&self.session_id, None)
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "Rolled back turn {} in `{}`: {} file(s) restored, {} created file(s) removed.",
            report.turn_index,
            report.session_id,
            report.restored_files.len(),
            report.deleted_files.len()
        ))
    }

    fn diff_workspace(&self) -> std::result::Result<String, String> {
        let git_bin = gpui_telegram_core::shell_env::resolve_executable("git")
            .unwrap_or_else(|| PathBuf::from("git"));
        let mut status_cmd = std::process::Command::new(&git_bin);
        status_cmd
            .args(["status", "-sb"])
            .current_dir(&self.engine.inner.config.workspace_root);
        gpui_telegram_core::shell_env::apply_launch_env_to_std_command(
            &mut status_cmd,
            Some(&git_bin),
            &[],
        );
        let out = status_cmd
            .output()
            .map_err(|e| format!("Failed to inspect workspace git status: {e}"))?;
        let status_txt = String::from_utf8_lossy(&out.stdout).to_string();
        let mut diff_cmd = std::process::Command::new(&git_bin);
        diff_cmd
            .args(["diff", "--stat"])
            .current_dir(&self.engine.inner.config.workspace_root);
        gpui_telegram_core::shell_env::apply_launch_env_to_std_command(
            &mut diff_cmd,
            Some(&git_bin),
            &[],
        );
        let diff_out = diff_cmd
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        Ok(format!("{}\n{}", status_txt.trim(), diff_out.trim())
            .trim()
            .to_string())
    }

    fn compact_context(&mut self, focus: Option<&str>) -> std::result::Result<String, String> {
        let mut msgs = self
            .engine
            .store()
            .get_messages(&self.session_id, None)
            .map_err(|e| e.to_string())?;
        self.engine
            .heal_session_tool_history(&self.session_id, &mut msgs);
        let pinned_ids = self
            .engine
            .session_settings(&self.session_id)
            .pinned_message_ids;
        let ctx_msgs: Vec<ContextMessage> = msgs
            .iter()
            .map(|m| ContextMessage {
                role: m.role.clone(),
                content: m.content.clone(),
                reasoning: m.reasoning.clone(),
                tool_calls_json: m.tool_calls_json.clone(),
                tool_call_id: m.tool_call_id.clone(),
                tool_name: m.tool_name.clone(),
                pinned: is_message_pinned(m, &pinned_ids),
            })
            .collect();
        let compressor =
            ContextCompressor::new(self.engine.inner.config.context_compression.clone());
        let outcome = compressor.compress(&ctx_msgs, true);
        if !outcome.compressed {
            return Ok(format!(
                "Session `{}` has {} messages ({} est. tokens); already compact.",
                self.session_id,
                msgs.len(),
                outcome.original_tokens
            ));
        }

        let focused_messages = apply_focus_prefix_to_compacted_messages(
            outcome.messages,
            &outcome.summary_markdown,
            focus,
        );

        let replacement_raw: Vec<AppendMessageRequest> = focused_messages
            .into_iter()
            .map(|m| AppendMessageRequest {
                id: None,
                session_id: self.session_id.clone(),
                role: m.role,
                token_count: estimate_tokens(&m.content) as i64,
                content: m.content,
                reasoning: m.reasoning,
                tool_calls_json: m.tool_calls_json,
                tool_call_id: m.tool_call_id,
                tool_name: m.tool_name,
                created_at: None,
            })
            .collect();
        let (replacement, _) = repair_append_messages_tool_pairing(&replacement_raw);

        self.engine
            .store()
            .replace_session_messages(&self.session_id, replacement)
            .map_err(|e| e.to_string())?;
        let mut guard = self.engine.load_context_guard(&self.session_id);
        guard.last_actual_context_tokens = None;
        guard.last_actual_message_count = None;
        guard.last_compacted_tokens = Some(outcome.compressed_tokens as u64);
        guard.ineffective_compactions = 0;
        guard.failed_compactions = 0;
        guard.last_compaction = Some(ContextCompactionSnapshot {
            id: format!("cmp_{}", Uuid::new_v4().simple()),
            started_at_ms: Utc::now().timestamp_millis(),
            status: ContextCompactionStatus::Completed,
            before_tokens: Some(outcome.original_tokens as u64),
            after_tokens: Some(outcome.compressed_tokens as u64),
            expected_ms: guard.last_duration_ms,
            reason: Some(ContextCompactionReason::Manual),
            summarized_messages: Some(outcome.summarized_message_count),
            error_message: None,
        });
        self.engine.save_context_guard(&self.session_id, guard);
        Ok(format!(
            "Compacted session `{}`: {} -> {} tokens (summarized {} middle messages).",
            self.session_id,
            outcome.original_tokens,
            outcome.compressed_tokens,
            outcome.summarized_message_count
        ))
    }

    fn current_model_info(&self) -> CommandModelInfo {
        let (provider_id, model, mode) = self.active_providers().active_info();
        CommandModelInfo {
            provider_id,
            model,
            api_mode: mode.as_str().to_string(),
        }
    }

    fn set_model(&mut self, model: &str) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let (prov, resolved_model) = self.active_providers().set_active_model(model);
        let _ = self.engine.store().update_session(
            &self.session_id,
            SessionPatch {
                model: Some(resolved_model.clone()),
                ..Default::default()
            },
        );
        self.persist_active_providers();
        Ok(format!("{prov}/{resolved_model}"))
    }

    fn list_providers(&self) -> Vec<CommandProviderInfo> {
        let router = self.active_providers();
        let (active_id, _, _) = router.active_info();
        router
            .list_providers()
            .into_iter()
            .map(|p| CommandProviderInfo {
                id: p.id.clone(),
                name: p.name,
                api_mode: p.api_mode.as_str().to_string(),
                default_model: p.default_model,
                active: p.id == active_id,
                enabled: p.enabled,
            })
            .collect()
    }

    fn set_provider(&mut self, provider_id: &str) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let router = self.active_providers();
        let (prov, model) = router
            .set_active(provider_id, None)
            .map_err(|e| e.to_string())?;
        let (_, _, mode) = router.active_info();
        let _ = self.engine.store().update_session(
            &self.session_id,
            SessionPatch {
                model: Some(model.clone()),
                api_mode: Some(mode.as_str().to_string()),
                ..Default::default()
            },
        );
        self.persist_active_providers();
        Ok(format!(
            "Switched active provider to `{prov}` (model `{model}`, mode `{}`).",
            mode.as_str()
        ))
    }

    fn set_api_mode(&mut self, mode: &str) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let parsed = ApiMode::parse(mode)
            .ok_or_else(|| format!("Unknown API mode '{mode}'. Use chat_completions, codex_responses, anthropic_messages, gemini_generate_content, or local_hermes."))?;
        self.active_providers()
            .set_api_mode_for_active(parsed)
            .map_err(|e| e.to_string())?;
        let _ = self.engine.store().update_session(
            &self.session_id,
            SessionPatch {
                api_mode: Some(parsed.as_str().to_string()),
                ..Default::default()
            },
        );
        self.persist_active_providers();
        Ok(parsed.as_str().to_string())
    }

    fn list_toolsets(&self) -> Vec<CommandToolsetInfo> {
        let reg_arc = self.engine.session_toolset_registry(&self.session_id);
        let guard = reg_arc.read().unwrap_or_else(|e| e.into_inner());
        let specs = toolsets::all_builtin_tool_specs();
        ToolsetId::ALL
            .iter()
            .map(|id| {
                let tool_count = specs.iter().filter(|s| s.toolset == *id).count();
                CommandToolsetInfo {
                    id: id.as_str().to_string(),
                    enabled: guard.is_toolset_enabled(*id),
                    tool_count,
                    description: id.description().to_string(),
                }
            })
            .collect()
    }

    fn mutate_toolsets(
        &mut self,
        action: &str,
        arg: Option<&str>,
    ) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let reg_arc = self.engine.session_toolset_registry(&self.session_id);
        let mut reg = reg_arc.write().unwrap_or_else(|e| e.into_inner());
        let name = arg.unwrap_or("").trim();
        let msg = match action {
            "enable" | "add" => {
                if name.is_empty() {
                    return Err("Usage: `/toolsets enable <name|preset>`".into());
                }
                let enabled = reg.enable_by_name(name)?;
                format!(
                    "Enabled toolset(s): {}",
                    enabled
                        .iter()
                        .map(|t| t.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            "disable" | "remove" => {
                if name.is_empty() {
                    return Err("Usage: `/toolsets disable <name>`".into());
                }
                let id = reg.disable_by_name(name)?;
                format!("Disabled toolset `{}`.", id.as_str())
            }
            "preset" => {
                let preset = ToolsetPreset::from_str(name)
                    .ok_or_else(|| format!("Unknown preset '{name}'. Try: full, safe, minimal, hermes-cli, hermes-telegram, hermes-acp"))?;
                reg.apply_preset(preset);
                format!(
                    "Applied toolset preset `{}` ({} active tools).",
                    preset.as_str(),
                    reg.active_specs().len()
                )
            }
            "reset" => {
                reg.apply_preset(self.engine.inner.config.default_preset);
                format!(
                    "Reset toolsets to default preset `{}`.",
                    self.engine.inner.config.default_preset.as_str()
                )
            }
            other => {
                if let Some(preset) = ToolsetPreset::from_str(other) {
                    reg.apply_preset(preset);
                    format!("Applied toolset preset `{}`.", preset.as_str())
                } else if ToolsetId::from_str(other).is_some() {
                    let enabled = reg.enable_by_name(other)?;
                    format!("Enabled toolset `{}`.", enabled[0].as_str())
                } else {
                    return Err(format!("Unsupported toolsets action '{other}'"));
                }
            }
        };
        let active_names: Vec<String> = reg
            .enabled_toolsets
            .iter()
            .map(|t| t.as_str().to_string())
            .collect();
        drop(reg);
        let _ = self.engine.store().update_session(
            &self.session_id,
            SessionPatch {
                active_toolsets: Some(active_names),
                ..Default::default()
            },
        );
        Ok(msg)
    }

    fn list_skills(&self) -> Vec<CommandSkillInfo> {
        self.engine
            .skills()
            .skills_list(None)
            .into_iter()
            .map(|d| CommandSkillInfo {
                name: d.frontmatter.name,
                description: d.frontmatter.description,
                origin: d.frontmatter.origin.as_str().to_string(),
                enabled: true,
            })
            .collect()
    }

    fn view_skill(&self, name: &str) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let doc = self
            .engine
            .skills()
            .skill_view(name)
            .map_err(|e| e.to_string())?;
        Ok(doc.raw_markdown)
    }

    fn learn_skill(&mut self, name: Option<&str>) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let msgs = self
            .engine
            .store()
            .get_messages(&self.session_id, Some(40))
            .map_err(|e| e.to_string())?;
        if msgs.is_empty() {
            return Err("No messages in current session to distill a skill from.".into());
        }
        let turns: Vec<SkillLearningTurn> = msgs
            .into_iter()
            .map(|m| SkillLearningTurn {
                role: m.role,
                content: m.content,
                tool_name: m.tool_name,
            })
            .collect();
        let sess_title = self
            .engine
            .store()
            .get_session(&self.session_id)
            .ok()
            .flatten()
            .and_then(|s| s.title);
        let skill_name = name.map(ToString::to_string).unwrap_or_else(|| {
            format!(
                "learned-{}",
                &self.session_id[..self.session_id.len().min(12)]
            )
        });
        let doc = self
            .engine
            .skills()
            .learn_from_session(
                &skill_name,
                sess_title.as_deref().unwrap_or(&skill_name),
                &turns,
                vec!["learned".into()],
            )
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "Distilled session `{}` into SKILL.md `{}` ({} chars).",
            self.session_id,
            doc.frontmatter.name,
            doc.raw_markdown.len()
        ))
    }

    fn distill_browser_script(
        &mut self,
        name: Option<&str>,
    ) -> std::result::Result<CommandDistilledScriptResult, String> {
        let app_name = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Distilled Browser Workflow")
            .to_string();
        let meta = ScriptAppMetadata {
            name: app_name,
            description: format!("Distilled from browser session `{}`", self.session_id),
            category: "automation".to_string(),
            ..Default::default()
        };
        let app = self
            .engine
            .distill_browser_script(&self.session_id, meta)
            .map_err(|e| e.to_string())?;
        let app_json = serde_json::to_string(&app).map_err(|e| e.to_string())?;
        let summary = format!(
            "Distilled browser trace from `{}` into AutomationScriptApp `{}` (`{}`) with {} step(s) and {} parameter(s).",
            self.session_id,
            app.name,
            app.slug,
            app.steps.len(),
            app.parameters.len(),
        );
        Ok(CommandDistilledScriptResult {
            app_id: app.app_id,
            slug: app.slug,
            name: app.name,
            step_count: app.steps.len(),
            summary,
            app_json,
        })
    }

    fn mcp_action(
        &mut self,
        action: &str,
        arg: Option<&str>,
    ) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        match action {
            "list" | "tools" => {
                let reg_arc = self.engine.effective_mcp_registry();
                let reg = reg_arc
                    .read()
                    .map_err(|_| "MCP registry lock poisoned".to_string())?;
                let tools = reg.list_tools();
                if tools.is_empty() {
                    Ok("No MCP tools registered.".into())
                } else {
                    let lines: Vec<String> = tools
                        .into_iter()
                        .map(|t| format!("- `{}`: {}", t.name, t.description))
                        .collect();
                    Ok(format!("Registered MCP tools:\n{}", lines.join("\n")))
                }
            }
            "call" => {
                let raw =
                    arg.ok_or_else(|| "Usage: `/mcp call <tool_name> [json_args]`".to_string())?;
                let (name, args_json) = raw
                    .split_once(' ')
                    .map(|(n, a)| (n.trim(), a.trim()))
                    .unwrap_or((raw.trim(), "{}"));
                let parsed: Value = serde_json::from_str(args_json)
                    .unwrap_or_else(|_| json!({ "input": args_json }));
                let reg_arc = self.engine.effective_mcp_registry();
                let reg = reg_arc
                    .read()
                    .map_err(|_| "MCP registry lock poisoned".to_string())?;
                let out = reg.execute_tool(name, parsed)?;
                Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()))
            }
            "remove" => {
                let name = arg.ok_or_else(|| "Usage: `/mcp remove <tool_name>`".to_string())?;
                let reg_arc = self.engine.effective_mcp_registry();
                let mut reg = reg_arc
                    .write()
                    .map_err(|_| "MCP registry lock poisoned".to_string())?;
                if reg.remove(name.trim()).is_some() {
                    Ok(format!("Removed MCP tool `{}`.", name.trim()))
                } else {
                    Err(format!("MCP tool `{}` not found.", name.trim()))
                }
            }
            other => Err(format!("Unsupported MCP action '{other}'")),
        }
    }

    fn memory_action(
        &mut self,
        target: &str,
        action: &str,
        args: &[String],
    ) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let mem_target = MemoryTarget::parse(target)
            .ok_or_else(|| format!("Invalid memory target '{target}'"))?;
        match action {
            "view" => {
                let res = self
                    .engine
                    .memory()
                    .read(mem_target)
                    .map_err(|e| e.to_string())?;
                let body = if res.entries.is_empty() {
                    "(empty)".to_string()
                } else {
                    res.entries
                        .iter()
                        .enumerate()
                        .map(|(i, e)| format!("{}. {}", i + 1, e))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(format!(
                    "{} ({}/{} chars, {:.0}%):\n{}",
                    mem_target.file_name(),
                    res.char_count,
                    res.char_limit,
                    res.usage_percent,
                    body
                ))
            }
            "add" => {
                let text = args.join(" ");
                if text.trim().is_empty() {
                    return Err("Usage: `/memory add <entry>`".into());
                }
                let res = self
                    .engine
                    .memory()
                    .add(mem_target, text.trim())
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Saved to {} ({}/{} chars). Note: session prompt snapshot stays frozen until `/reload-memory`.",
                    mem_target.file_name(),
                    res.char_count,
                    res.char_limit
                ))
            }
            "remove" => {
                let substr = args.join(" ");
                let res = self
                    .engine
                    .memory()
                    .remove(mem_target, substr.trim())
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Updated {} (changed={}, {}/{} chars).",
                    mem_target.file_name(),
                    res.changed,
                    res.char_count,
                    res.char_limit
                ))
            }
            "replace" => {
                if args.len() < 2 {
                    return Err("Usage: `/memory replace <old_substr> <new_entry>`".into());
                }
                let old_match = &args[0];
                let new_entry = args[1..].join(" ");
                let res = self
                    .engine
                    .memory()
                    .replace(mem_target, old_match, &new_entry)
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Replaced entry in {} ({}/{} chars).",
                    mem_target.file_name(),
                    res.char_count,
                    res.char_limit
                ))
            }
            "clear" => {
                self.engine
                    .memory()
                    .clear(mem_target)
                    .map_err(|e| e.to_string())?;
                Ok(format!("Cleared {}.", mem_target.file_name()))
            }
            other => Err(format!("Unsupported memory action '{other}'")),
        }
    }

    fn soul_action(
        &mut self,
        action: &str,
        text: Option<&str>,
    ) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        match action {
            "view" => {
                let soul = self
                    .engine
                    .memory()
                    .read_soul()
                    .map_err(|e| e.to_string())?;
                Ok(soul.to_markdown())
            }
            "set" => {
                let raw = text.unwrap_or("").trim();
                if raw.is_empty() {
                    return Err("Usage: `/soul set <persona text or markdown>`".into());
                }
                let profile = if raw.starts_with('#') || raw.contains("\n## ") {
                    self.engine
                        .memory()
                        .write_soul_raw(raw)
                        .map_err(|e| e.to_string())?
                } else {
                    let mut current = self
                        .engine
                        .memory()
                        .read_soul()
                        .map_err(|e| e.to_string())?;
                    current.persona = raw.to_string();
                    self.engine
                        .memory()
                        .write_soul(&current)
                        .map_err(|e| e.to_string())?;
                    current
                };
                Ok(format!(
                    "Updated SOUL.md identity `{}`:\n{}",
                    profile.name, profile.persona
                ))
            }
            other => Err(format!("Unsupported soul action '{other}'")),
        }
    }

    fn reload_memory(&mut self) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        let snap = self
            .engine
            .memory()
            .reload_session_snapshot(&self.session_id)
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "Reloaded frozen memory snapshot for `{}`: {} MEMORY.md entries, {} USER.md entries.",
            self.session_id,
            snap.memory_entries.len(),
            snap.user_entries.len()
        ))
    }

    fn honcho_action(
        &mut self,
        action: &str,
        arg: Option<&str>,
    ) -> std::result::Result<String, String> {
        let user_id = self
            .chat_id
            .map(|c| format!("chat_{c}"))
            .or_else(|| {
                self.caller_scope
                    .as_ref()
                    .map(|sc| format!("user_{}", sc.user_id))
            })
            .unwrap_or_else(|| "default_user".into());
        match action {
            "profile" | "view" => {
                let prof = self
                    .engine
                    .honcho()
                    .profile(&user_id)
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Honcho Profile ({}):\n{}\nObservations: {}",
                    prof.user_id,
                    prof.summary,
                    prof.observations.len()
                ))
            }
            "query" => {
                let q = arg.unwrap_or("");
                let res = self
                    .engine
                    .honcho()
                    .query(&user_id, q)
                    .map_err(|e| e.to_string())?;
                Ok(res.answer)
            }
            "observe" | "add" => {
                let obs = arg.ok_or_else(|| "Usage: `/honcho observe <note>`".to_string())?;
                let rec = self
                    .engine
                    .honcho()
                    .record_observation(
                        &user_id,
                        ObservationCategory::Fact,
                        obs,
                        0.85,
                        Some(&self.session_id),
                    )
                    .map_err(|e| e.to_string())?;
                Ok(format!("Recorded Honcho observation `{}`.", rec.id))
            }
            other => Err(format!("Unsupported honcho action '{other}'")),
        }
    }

    fn search_sessions(&self, query: &str) -> std::result::Result<String, String> {
        let fetch_limit = if self.caller_scope.is_some() { 60 } else { 15 };
        let mut hits = self
            .engine
            .store()
            .session_search(query, None, fetch_limit)
            .map_err(|e| e.to_string())?;
        if let Some(ref sc) = self.caller_scope {
            hits.retain(|h| {
                self.engine
                    .store()
                    .get_session(&h.session_id)
                    .ok()
                    .flatten()
                    .is_some_and(|s| sc.allows_session(&s))
            });
            hits.truncate(15);
        }
        if hits.is_empty() {
            return Ok(format!("No session messages matched '{query}'."));
        }
        let lines: Vec<String> = hits
            .into_iter()
            .map(|h| {
                format!(
                    "- `{}` #{} [{}]: {}",
                    h.session_id, h.seq, h.role, h.snippet
                )
            })
            .collect();
        Ok(format!("Session Search Results:\n{}", lines.join("\n")))
    }

    fn session_history(&self, limit: usize) -> std::result::Result<String, String> {
        let msgs = self
            .engine
            .store()
            .get_messages(&self.session_id, Some(limit.clamp(1, 200)))
            .map_err(|e| e.to_string())?;
        if msgs.is_empty() {
            return Ok(format!(
                "Session `{}` has no messages yet.",
                self.session_id
            ));
        }
        let lines: Vec<String> = msgs
            .into_iter()
            .map(|m| {
                format!(
                    "#{} [{}] {}",
                    m.seq,
                    m.role,
                    truncate_chars(&m.content, 180)
                )
            })
            .collect();
        Ok(format!(
            "History for `{}` (last {}):\n{}",
            self.session_id,
            lines.len(),
            lines.join("\n")
        ))
    }

    fn list_sessions(&self, limit: usize) -> std::result::Result<String, String> {
        let clamped = limit.clamp(1, 100);
        let mut sessions = self
            .engine
            .store()
            .list_sessions(SessionListFilter {
                limit: if self.caller_scope.is_some() {
                    None
                } else {
                    Some(clamped)
                },
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        if let Some(ref sc) = self.caller_scope {
            sessions.retain(|s| sc.allows_session(s));
            sessions.truncate(clamped);
        }
        if sessions.is_empty() {
            return Ok("No sessions recorded.".into());
        }
        let lines: Vec<String> = sessions
            .into_iter()
            .map(|s| {
                let marker = if s.id == self.session_id { "*" } else { " " };
                format!(
                    "{marker} `{}` | model={} | msgs={} | ${:.4} | title={}",
                    s.id,
                    s.model,
                    s.message_count,
                    s.total_cost_usd,
                    s.title.as_deref().unwrap_or("(untitled)")
                )
            })
            .collect();
        Ok(format!("Sessions ({}):\n{}", lines.len(), lines.join("\n")))
    }

    fn export_session(
        &self,
        format: &str,
        save_path: Option<&str>,
    ) -> std::result::Result<(String, String, String), String> {
        let fmt = TrajectoryFormat::parse(format).ok_or_else(|| {
            format!(
                "Unsupported export format '{format}'. Use sharegpt, jsonl, anthropic, or native."
            )
        })?;
        let exported = self
            .engine
            .export_session(&self.session_id, fmt, true, None)
            .map_err(|e| e.to_string())?;
        let filename = format!("{}.{}", self.session_id, fmt.file_extension());
        if let Some(raw_path) = save_path {
            if let Some(ref sc) = self.caller_scope {
                if !sc.is_admin {
                    return Err(
                        "File path save is disabled over remote command API; omit path to export inline"
                            .into(),
                    );
                }
            }
            let p = Path::new(raw_path);
            let target = if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.engine.inner.config.workspace_root.join(p)
            };
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Create export dir failed: {e}"))?;
            }
            std::fs::write(&target, &exported.payload)
                .map_err(|e| format!("Write export failed: {e}"))?;
        }
        Ok((filename, format.to_string(), exported.payload))
    }

    fn usage_summary(&self, kind: &str) -> std::result::Result<String, String> {
        if kind == "insights" {
            let ins = self
                .engine
                .store()
                .insights(Some(30), self.bot_id.as_deref())
                .map_err(|e| e.to_string())?;
            let top_models = ins
                .top_models
                .iter()
                .map(|m| {
                    format!(
                        "{} ({} msgs, ${:.4})",
                        m.model, m.message_count, m.total_cost_usd
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let top_tools = ins
                .top_tools
                .iter()
                .map(|t| format!("{} x{}", t.tool_name, t.call_count))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(format!(
                "Fabushi 30d Insights:\nSessions: {} (active {})\nMessages: {} (avg {:.1}/sess)\nTokens: {}\nCost: ${:.4}\nTop models: {}\nTop tools: {}",
                ins.session_count,
                ins.active_session_count,
                ins.message_count,
                ins.avg_messages_per_session,
                ins.total_tokens,
                ins.total_cost_usd,
                if top_models.is_empty() {
                    "none"
                } else {
                    &top_models
                },
                if top_tools.is_empty() {
                    "none"
                } else {
                    &top_tools
                },
            ));
        }

        let summary = self
            .engine
            .store()
            .usage_summary(Some(&self.session_id), None)
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "Session Usage (`{}`):\nMessages: {}\nInput tokens: {}\nOutput tokens: {}\nTotal tokens: {}\nEstimated cost: ${:.4}",
            self.session_id,
            summary.total_messages,
            summary.total_input_tokens,
            summary.total_output_tokens,
            summary.total_tokens,
            summary.total_cost_usd
        ))
    }

    fn status_report(&self) -> std::result::Result<String, String> {
        let (provider_id, model, api_mode) = self.active_providers().active_info();
        let sess = self
            .engine
            .store()
            .get_session(&self.session_id)
            .ok()
            .flatten();
        let settings = self.engine.session_settings(&self.session_id);
        let approval_mode = self
            .engine
            .security()
            .read()
            .map(|s| s.approvals.get_session_mode(&self.session_id))
            .unwrap_or(ApprovalMode::Prompt);
        let reg_arc = self.engine.session_toolset_registry(&self.session_id);
        let active_tools = reg_arc.read().map(|r| r.active_specs().len()).unwrap_or(0);
        let hb = self.engine.heartbeat().status();
        let queue_len = self.engine.queues().list(&self.session_id).len();

        Ok(format!(
            "Fabushi Status:\n- Session: `{}` (msgs={})\n- Provider/Model: `{}` / `{}` (api_mode=`{}`)\n- Workspace: {}\n- Active Tools: {}\n- Approval Mode: `{}`\n- Modes: voice={}, verbose={}, reasoning={}, debug={}, yolo={}\n- Heartbeat: enabled={} (every {}s) | Queued messages: {}",
            self.session_id,
            sess.map(|s| s.message_count).unwrap_or(0),
            provider_id,
            model,
            api_mode.as_str(),
            self.engine.inner.config.workspace_root.display(),
            active_tools,
            approval_mode.as_str(),
            settings.voice_mode,
            settings.verbose_mode,
            settings.reasoning_mode,
            settings.debug_mode,
            settings.yolo_mode || approval_mode == ApprovalMode::Yolo,
            hb.enabled,
            hb.interval_secs,
            queue_len
        ))
    }

    fn doctor_report(&self) -> std::result::Result<String, String> {
        let ws = &self.engine.inner.config.workspace_root;
        let fts5 = self.engine.store().fts5_available();
        let jmode = self
            .engine
            .store()
            .journal_mode()
            .unwrap_or_else(|_| "unknown".into());
        let providers = self.active_providers().list_providers();
        let now_ms = Utc::now().timestamp_millis();
        let prov_summary: Vec<String> = providers
            .iter()
            .map(|p| {
                format!(
                    "{} ({}, creds={}, active={})",
                    p.id,
                    p.api_mode.as_str(),
                    p.credentials.len(),
                    p.credentials.active_count(now_ms)
                )
            })
            .collect();
        let skills_count = self.engine.skills().skills_list_index().len();
        let mcp_count = self
            .engine
            .effective_mcp_registry()
            .read()
            .map(|m| m.list_tools().len())
            .unwrap_or(0);
        Ok(format!(
            "Fabushi Agent Diagnostics:\n- Workspace exists: {} ({})\n- SQLite FTS5: {} | journal_mode: {}\n- Providers ({}): {}\n- Skills indexed: {} | MCP tools: {}\n- Hardcoded legacy remote gateway: NONE (pure-Rust runtime)",
            ws.exists(),
            ws.display(),
            fts5,
            jmode,
            providers.len(),
            prov_summary.join(", "),
            skills_count,
            mcp_count
        ))
    }

    fn context_report(&self) -> std::result::Result<String, String> {
        let assembled = self.engine.assemble_prompt_for_session(
            &self.session_id,
            self.chat_id,
            self.bot_id.as_deref(),
            self.engine
                .session_settings(&self.session_id)
                .system_prompt_override
                .as_deref(),
            &[],
        );
        let msgs = self
            .engine
            .store()
            .get_messages(&self.session_id, None)
            .map_err(|e| e.to_string())?;
        let history_tokens: usize = msgs.iter().map(|m| estimate_tokens(&m.content) + 4).sum();
        Ok(format!(
            "Context Budget (`{}`):\n- Tier 1 (Stable Identity + Tools + Skills Index): {} est. tokens\n- Tier 2 (Frozen MEMORY.md/USER.md + Workspace + Honcho): {} est. tokens\n- Tier 3 (Volatile Runtime): {} est. tokens\n- Tier 1+2 Hash: {}\n- History ({} msgs): {} est. tokens\n- Total est. prompt tokens: {}",
            self.session_id,
            assembled.tier1_stable.estimated_tokens,
            assembled.tier2_context.estimated_tokens,
            assembled.tier3_volatile.estimated_tokens,
            &assembled.tier1_hash[..12.min(assembled.tier1_hash.len())],
            msgs.len(),
            history_tokens,
            assembled.estimated_tokens + history_tokens
        ))
    }

    fn cron_action(
        &mut self,
        action: &str,
        args: &[String],
    ) -> std::result::Result<String, String> {
        let check_cmd_job_access = |job: &CronJobRecord| -> std::result::Result<(), String> {
            let Some(ref sc) = self.caller_scope else {
                return Ok(());
            };
            if sc.is_admin {
                return Ok(());
            }
            if let Some(cid) = job.target_chat_id.or(job.origin_chat_id) {
                if !sc.allows_chat(cid) {
                    return Err("Forbidden: caller is not a member of cron job's chat".into());
                }
            } else {
                let owner = self
                    .engine
                    .store()
                    .kv_get("cron_job_owner", &job.id)
                    .ok()
                    .flatten();
                if owner.as_deref() != Some(sc.user_id.as_str()) {
                    return Err("Forbidden: caller does not own this cron job".into());
                }
            }
            Ok(())
        };
        match action {
            "list" => {
                let mut jobs = self
                    .engine
                    .store()
                    .list_cron_jobs(false)
                    .map_err(|e| e.to_string())?;
                if self.caller_scope.is_some() {
                    jobs.retain(|j| check_cmd_job_access(j).is_ok());
                }
                if jobs.is_empty() {
                    return Ok("No cron jobs configured.".into());
                }
                let lines: Vec<String> = jobs
                    .into_iter()
                    .map(|j| {
                        format!(
                            "- `{}` [{}] sched=`{}` name=\"{}\"",
                            j.id,
                            if j.enabled { "ON" } else { "PAUSED" },
                            j.schedule,
                            j.name
                        )
                    })
                    .collect();
                Ok(format!("Cron Jobs:\n{}", lines.join("\n")))
            }
            "add" | "create" => {
                let name = args
                    .first()
                    .ok_or_else(|| "Usage: `/cron add <name> <schedule> <prompt>`".to_string())?
                    .to_string();
                let schedule = args
                    .get(1)
                    .ok_or_else(|| "Usage: `/cron add <name> <schedule> <prompt>`".to_string())?
                    .to_string();
                let prompt = if args.len() > 2 {
                    args[2..].join(" ")
                } else {
                    name.clone()
                };
                let next_run_at = ToolContextBridge::resolve_cron_next_run(&schedule, None)
                    .map_err(|e| e.to_string())?;
                let job = self
                    .engine
                    .store()
                    .create_cron_job(CreateCronJobRequest {
                        id: None,
                        name,
                        schedule,
                        timezone: None,
                        target_chat_id: self.chat_id,
                        prompt,
                        model: None,
                        skills: None,
                        enabled: Some(true),
                        deliver_to: self.bot_id.clone(),
                        origin_chat_id: self.chat_id,
                        next_run_at,
                    })
                    .map_err(|e| e.to_string())?;
                if let Some(ref sc) = self.caller_scope {
                    let _ = self
                        .engine
                        .store()
                        .kv_set("cron_job_owner", &job.id, &sc.user_id);
                }
                Ok(format!("Created cron job `{}` (`{}`).", job.id, job.name))
            }
            "pause" | "resume" | "enable" | "disable" => {
                let id = args
                    .first()
                    .ok_or_else(|| format!("Usage: `/cron {action} <job_id>`"))?;
                if self.caller_scope.is_some() {
                    let job = self
                        .engine
                        .store()
                        .get_cron_job(id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Cron job `{id}` not found."))?;
                    check_cmd_job_access(&job)?;
                }
                let enabled = matches!(action, "resume" | "enable");
                self.engine
                    .store()
                    .update_cron_job(
                        id,
                        CronJobPatch {
                            enabled: Some(enabled),
                            ..Default::default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
                Ok(format!("Cron job `{id}` enabled={enabled}."))
            }
            "delete" | "rm" => {
                let id = args
                    .first()
                    .ok_or_else(|| "Usage: `/cron delete <job_id>`".to_string())?;
                if self.caller_scope.is_some() {
                    let job = self
                        .engine
                        .store()
                        .get_cron_job(id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Cron job `{id}` not found."))?;
                    check_cmd_job_access(&job)?;
                }
                let deleted = self
                    .engine
                    .store()
                    .delete_cron_job(id)
                    .map_err(|e| e.to_string())?;
                if deleted {
                    Ok(format!("Deleted cron job `{id}`."))
                } else {
                    Err(format!("Cron job `{id}` not found."))
                }
            }
            "history" => {
                let id = args
                    .first()
                    .ok_or_else(|| "Usage: `/cron history <job_id>`".to_string())?;
                if self.caller_scope.is_some() {
                    let job = self
                        .engine
                        .store()
                        .get_cron_job(id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Cron job `{id}` not found."))?;
                    check_cmd_job_access(&job)?;
                }
                let recs = self
                    .engine
                    .store()
                    .list_cron_history(id, 15)
                    .map_err(|e| e.to_string())?;
                if recs.is_empty() {
                    return Ok(format!("No execution history for cron job `{id}`."));
                }
                let lines: Vec<String> = recs
                    .into_iter()
                    .map(|r| {
                        format!(
                            "- `{}` status={} ({}ms): {}",
                            r.id,
                            r.status,
                            r.duration_ms,
                            r.output_preview.as_deref().unwrap_or("")
                        )
                    })
                    .collect();
                Ok(format!("Cron History (`{id}`):\n{}", lines.join("\n")))
            }
            "run" => {
                let id = args
                    .first()
                    .ok_or_else(|| "Usage: `/cron run <job_id>`".to_string())?;
                if self.caller_scope.is_some() {
                    let job = self
                        .engine
                        .store()
                        .get_cron_job(id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Cron job `{id}` not found."))?;
                    check_cmd_job_access(&job)?;
                }
                Ok(format!("Queued immediate execution for cron job `{id}`."))
            }
            other => Err(format!("Unsupported cron action '{other}'")),
        }
    }

    fn kanban_action(
        &mut self,
        action: &str,
        args: &[String],
    ) -> std::result::Result<String, String> {
        match action {
            "list" | "board" => {
                let boards = self
                    .engine
                    .store()
                    .list_kanban_boards()
                    .map_err(|e| e.to_string())?;
                if boards.is_empty() {
                    return Ok(
                        "No Kanban boards found. Create one with `/kanban create <name>`.".into(),
                    );
                }
                let mut sections = Vec::new();
                for b in boards {
                    let cards = self
                        .engine
                        .store()
                        .list_kanban_cards(&b.id, None)
                        .unwrap_or_default();
                    sections.push(format!(
                        "- `{}` **{}** ({} cards, columns: {})",
                        b.id,
                        b.name,
                        cards.len(),
                        b.columns.join(" | ")
                    ));
                }
                Ok(format!("Kanban Boards:\n{}", sections.join("\n")))
            }
            "create" => {
                let name = if args.is_empty() {
                    "Fabushi Board".to_string()
                } else {
                    args.join(" ")
                };
                let board = self
                    .engine
                    .store()
                    .create_kanban_board(&name, "", None)
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Created Kanban board `{}` (`{}`).",
                    board.name, board.id
                ))
            }
            "add-card" | "add" => {
                let board_id = args
                    .first()
                    .ok_or_else(|| "Usage: `/kanban add-card <board_id> <title>`".to_string())?
                    .to_string();
                let title = if args.len() > 1 {
                    args[1..].join(" ")
                } else {
                    return Err("Missing card title".into());
                };
                let card = self
                    .engine
                    .store()
                    .create_kanban_card(CreateKanbanCardRequest {
                        board_id,
                        title,
                        ..Default::default()
                    })
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Created Kanban card `{}` (`{}`) in `{}`.",
                    card.title, card.id, card.column_name
                ))
            }
            "move" => {
                if args.len() < 2 {
                    return Err("Usage: `/kanban move <card_id> <column>`".into());
                }
                let card_id = &args[0];
                let col = args[1..].join(" ");
                let card = self
                    .engine
                    .store()
                    .move_kanban_card(card_id, &col, None)
                    .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Moved card `{}` to `{}`.",
                    card.id, card.column_name
                ))
            }
            other => Err(format!("Unsupported kanban action '{other}'")),
        }
    }

    fn heartbeat_action(
        &mut self,
        action: &str,
        interval_secs: Option<u64>,
    ) -> std::result::Result<String, String> {
        self.ensure_bot_config_allowed()?;
        match action {
            "on" | "enable" | "start" => {
                let cfg = self.engine.heartbeat().enable(interval_secs);
                Ok(format!("Heartbeat enabled (every {}s).", cfg.interval_secs))
            }
            "off" | "disable" | "stop" => {
                self.engine.heartbeat().disable();
                Ok("Heartbeat disabled.".into())
            }
            "status" => {
                let cfg = self.engine.heartbeat().status();
                Ok(format!(
                    "Heartbeat: enabled={} | interval={}s | ticks={} (suppressed OK={})",
                    cfg.enabled, cfg.interval_secs, cfg.ticks_executed, cfg.suppressed_ok_count
                ))
            }
            other => Err(format!(
                "Unsupported heartbeat action '{other}'. Use on, off, or status."
            )),
        }
    }

    fn approval_action(
        &mut self,
        action: &str,
        target: Option<&str>,
        _reason: Option<&str>,
    ) -> std::result::Result<String, String> {
        match action {
            "yolo" => {
                let mut sec = self
                    .engine
                    .security()
                    .write()
                    .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
                let current = sec.approvals.get_session_mode(&self.session_id);
                let enable = match target.map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("on") | Some("true") | Some("enable") => true,
                    Some("off") | Some("false") | Some("disable") => false,
                    _ => current != ApprovalMode::Yolo,
                };
                let next = if enable {
                    ApprovalMode::Yolo
                } else {
                    ApprovalMode::Prompt
                };
                sec.approvals
                    .set_session_mode(self.session_id.clone(), next);
                drop(sec);
                self.engine
                    .update_session_settings(&self.session_id, |s| s.yolo_mode = enable);
                Ok(format!(
                    "Session `{}` approval mode set to `{}`.",
                    self.session_id,
                    next.as_str()
                ))
            }
            "permissions" => {
                if let Some(mode_raw) = target {
                    let mode = ApprovalMode::from_str(mode_raw)
                        .ok_or_else(|| format!("Unknown approval mode '{mode_raw}'. Try: prompt, smart_approve, yolo, ask_once, session_allow, permanent_allow, deny"))?;
                    let mut sec = self
                        .engine
                        .security()
                        .write()
                        .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
                    sec.approvals
                        .set_session_mode(self.session_id.clone(), mode);
                    return Ok(format!("Session approval mode set to `{}`.", mode.as_str()));
                }
                let sec = self
                    .engine
                    .security()
                    .read()
                    .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
                let mode = sec.approvals.get_session_mode(&self.session_id);
                let pending = sec.approvals.pending.len();
                Ok(format!(
                    "Approval mode: `{}` | pending approvals: {pending}",
                    mode.as_str()
                ))
            }
            "approve" | "deny" => {
                let is_deny = action == "deny";
                let decision_action = if is_deny {
                    ApprovalDecisionAction::Deny
                } else if matches!(target, Some("always") | Some("permanent")) {
                    ApprovalDecisionAction::ApprovePermanent
                } else if matches!(target, Some("session")) {
                    ApprovalDecisionAction::ApproveSession
                } else {
                    ApprovalDecisionAction::ApproveOnce
                };
                let db_status = match decision_action {
                    ApprovalDecisionAction::Deny => DbApprovalStatus::Denied,
                    ApprovalDecisionAction::ApproveOnce => DbApprovalStatus::ApprovedOnce,
                    ApprovalDecisionAction::ApproveSession => DbApprovalStatus::ApprovedSession,
                    ApprovalDecisionAction::ApprovePermanent => DbApprovalStatus::ApprovedPermanent,
                    ApprovalDecisionAction::EnableYolo => DbApprovalStatus::ApprovedSession,
                };

                let mut resolved_id = None;
                let explicit_id = target
                    .filter(|t| !matches!(*t, "once" | "session" | "always" | "permanent"))
                    .map(ToString::to_string);
                if let Ok(mut sec) = self.engine.security().write() {
                    let id_opt = explicit_id.clone().or_else(|| {
                        sec.approvals
                            .pending
                            .iter()
                            .rev()
                            .find(|p| p.session_id == self.session_id)
                            .or_else(|| {
                                if self.caller_scope.is_none() {
                                    sec.approvals.pending.last()
                                } else {
                                    None
                                }
                            })
                            .map(|p| p.id.clone())
                    });
                    if let Some(id) = id_opt {
                        if let Some(ref sc) = self.caller_scope {
                            if !sc.is_admin {
                                if let Some(pending) =
                                    sec.approvals.pending.iter().find(|p| p.id == id)
                                {
                                    if pending.session_id != self.session_id {
                                        return Err(
                                            "Forbidden: approval does not belong to caller session"
                                                .into(),
                                        );
                                    }
                                }
                            }
                        }
                        if let Ok(done) = sec.approvals.decide(&id, decision_action, "user") {
                            resolved_id = Some(done.id);
                        }
                    }
                }
                if resolved_id.is_none() {
                    let pending = self
                        .engine
                        .store()
                        .list_approvals(Some(&self.session_id), true)
                        .map_err(|e| e.to_string())?;
                    let target_id = explicit_id.or_else(|| pending.first().map(|p| p.id.clone()));
                    if let Some(id) = target_id {
                        if let Some(ref sc) = self.caller_scope {
                            if !sc.is_admin {
                                if let Some(existing) = self
                                    .engine
                                    .store()
                                    .get_approval(&id)
                                    .map_err(|e| e.to_string())?
                                {
                                    if existing.session_id != self.session_id {
                                        return Err(
                                            "Forbidden: approval does not belong to caller session"
                                                .into(),
                                        );
                                    }
                                }
                            }
                        }
                        let rec = self
                            .engine
                            .store()
                            .decide_approval(&id, db_status, Some("user".into()))
                            .map_err(|e| e.to_string())?;
                        resolved_id = Some(rec.id);
                    }
                } else if let Some(ref id) = resolved_id {
                    let _ = self
                        .engine
                        .store()
                        .decide_approval(id, db_status, Some("user".into()));
                }

                match resolved_id {
                    Some(id) => Ok(format!(
                        "Approval `{id}` updated to `{}`.",
                        db_status.as_str()
                    )),
                    None => Err("No pending approval requests for this session.".into()),
                }
            }
            other => Err(format!("Unsupported approval action '{other}'")),
        }
    }

    fn queue_action(
        &mut self,
        action: &str,
        text: Option<&str>,
    ) -> std::result::Result<String, String> {
        match action {
            "list" => {
                let items = self.engine.queues().list(&self.session_id);
                if items.is_empty() {
                    Ok("Message queue is empty.".into())
                } else {
                    let lines: Vec<String> = items
                        .into_iter()
                        .enumerate()
                        .map(|(i, q)| format!("{}. [{}] {}", i + 1, q.id, q.text))
                        .collect();
                    Ok(format!("Queued Messages:\n{}", lines.join("\n")))
                }
            }
            "queue" => {
                let msg = text
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Usage: `/queue <follow-up message>`".to_string())?;
                if msg.eq_ignore_ascii_case("clear") {
                    let n = self.engine.queues().clear(&self.session_id);
                    return Ok(format!("Cleared {n} queued message(s)."));
                }
                let q = self.engine.queues().enqueue(&self.session_id, msg);
                Ok(format!(
                    "Queued message `{}` for session `{}`.",
                    q.id, self.session_id
                ))
            }
            "steer" => {
                let instr = text
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Usage: `/steer <instruction>`".to_string())?;
                self.engine.queues().push_steer(&self.session_id, instr);
                Ok(format!(
                    "Injected steering instruction into session `{}`: \"{}\"",
                    self.session_id, instr
                ))
            }
            "interrupt" | "stop" => {
                let stopped = self.engine.cancel_session(&self.session_id);
                Ok(if stopped {
                    format!(
                        "Signalled active turn cancellation for `{}`.",
                        self.session_id
                    )
                } else {
                    format!(
                        "No active running turn for `{}` (cleared pending steers).",
                        self.session_id
                    )
                })
            }
            other => Err(format!("Unsupported queue action '{other}'")),
        }
    }

    fn set_toggle(
        &mut self,
        key: &str,
        value: Option<&str>,
    ) -> std::result::Result<String, String> {
        let parsed = value.and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "enable" => Some(true),
            "off" | "false" | "0" | "disable" => Some(false),
            _ => None,
        });
        let new_val = self.engine.update_session_settings(&self.session_id, |s| {
            let slot = match key {
                "voice" => &mut s.voice_mode,
                "browser" => &mut s.browser_attached,
                "verbose" => &mut s.verbose_mode,
                "reasoning" => &mut s.reasoning_mode,
                "debug" => &mut s.debug_mode,
                _ => &mut s.verbose_mode,
            };
            *slot = parsed.unwrap_or(!*slot);
            if key == "reasoning" && *slot && s.thinking_budget_tokens.is_none() {
                s.thinking_budget_tokens = Some(1024);
            }
            *slot
        });
        Ok(format!(
            "{key} mode is now {}.",
            if new_val { "ON" } else { "OFF" }
        ))
    }

    fn config_action(
        &mut self,
        action: &str,
        key: Option<&str>,
        val: Option<&str>,
    ) -> std::result::Result<String, String> {
        match action {
            "show" | "list" => {
                let settings = self.engine.session_settings(&self.session_id);
                serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())
            }
            "set" => {
                let k = key.ok_or_else(|| "Usage: `/config set <key> <value>`".to_string())?;
                let v = val.ok_or_else(|| "Usage: `/config set <key> <value>`".to_string())?;
                self.engine.update_session_settings(&self.session_id, |s| {
                    s.config_overrides.insert(k.to_string(), v.to_string());
                });
                Ok(format!("Set `{k}` = `{v}`."))
            }
            "get" => {
                let k = key.ok_or_else(|| "Usage: `/config get <key>`".to_string())?;
                let settings = self.engine.session_settings(&self.session_id);
                match settings.config_overrides.get(k) {
                    Some(v) => Ok(format!("{k} = {v}")),
                    None => Err(format!("Config key '{k}' not set")),
                }
            }
            other => Err(format!("Unsupported config action '{other}'")),
        }
    }
}

// ============================================================================
// HermesEngine Core
// ============================================================================

struct CachedProgressiveToolCatalog {
    fingerprint: u64,
    active_specs: Vec<HermesToolSpec>,
    catalog: Arc<fabushi_harness::tools::catalog::FabushiToolCatalog>,
}

pub(crate) struct HermesEngineInner {
    config: HermesEngineConfig,
    store: HermesStateStore,
    memory: MemoryManager,
    skills: SkillsManager,
    honcho: HonchoDialectics,
    providers: ProviderRouter,
    user_providers: RwLock<Arc<user_providers::UserProviderRegistry>>,
    security: Arc<RwLock<SecurityEngine>>,
    toolsets: Arc<RwLock<ToolsetRegistry>>,
    session_toolsets: RwLock<HashMap<String, Arc<RwLock<ToolsetRegistry>>>>,
    session_settings: RwLock<HashMap<String, SessionRuntimeSettings>>,
    checkpoints: Arc<Mutex<FileCheckpointManager>>,
    processes: Arc<ProcessRegistry>,
    mcp_registry: Arc<RwLock<McpRegistry>>,
    shared_mcp_registry: RwLock<Option<Arc<RwLock<McpRegistry>>>>,
    talk_coordinator: Arc<Mutex<TalkCoordinator>>,
    computer_broker: Arc<Mutex<ComputerLeaseBroker>>,
    computer_provider: RwLock<Option<Arc<dyn ComputerCloudProvider>>>,
    computer_use_coordinator:
        RwLock<Option<Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>>>,
    bot_browser: RwLock<Option<Arc<bot_browser::orchestrator::BotBrowserOrchestrator>>>,
    browser_sessions: RwLock<Arc<BrowserSessionRegistry>>,
    browser_subagent_manager: RwLock<Arc<BrowserSubagentManager>>,
    browser_subagent_only_mode: AtomicBool,
    progressive_tool_discovery: AtomicBool,
    subagent_timeout_secs: std::sync::atomic::AtomicU64,
    watch_runtime: RwLock<Arc<WatchRuntime>>,
    todos: Arc<Mutex<TodoStore>>,
    agentic_store: Arc<Mutex<LocalAgenticStore>>,
    commands: SlashCommandRegistry,
    heartbeat: HeartbeatManager,
    queues: MessageQueueManager,
    turn_events: RwLock<HashMap<String, Vec<HermesEvent>>>,
    turn_metadata: RwLock<HashMap<String, (String, Option<String>)>>,
    turn_event_order: Mutex<VecDeque<String>>,
    ui_actions: Arc<Mutex<Vec<HermesUiAction>>>,
    teammate_handler: RwLock<Option<Arc<dyn toolsets::FabushiTeammateHandler>>>,
    platform_im_bridge: RwLock<Option<Arc<dyn PlatformImBridge>>>,
    agentic_backend: RwLock<Option<Arc<dyn AgenticStateBackend>>>,
    group_workspace_bridge: RwLock<Option<Arc<dyn GroupWorkspaceBridge>>>,
    permission_dock: RwLock<Option<Arc<ToolPermissionDock>>>,
    tool_approval_gate: RwLock<Option<Arc<LiveToolApprovalGate>>>,
    bound_agent_id: RwLock<Option<String>>,
    session_context_guards: RwLock<HashMap<String, ContextCompactionGuardState>>,
    session_modes: RwLock<HashMap<String, SessionAgentModeState>>,
    layered_config: RwLock<OpenCodeConfig>,
    tool_output_spiller: Arc<ToolOutputSpiller>,
    reverse_mcp_bridge: Arc<ReverseMcpBridge>,
    workflow_browser_backend: Arc<DynamicBotBrowserWorkflowBackend>,
    workflow_service: RwLock<Arc<fabushi_harness::FabushiWorkflowService>>,
    workflow_scheduler_started: AtomicBool,
    automation_traces: Arc<SessionAutomationTraceStore>,
    feed_service: RwLock<Option<Arc<fabushi_harness::feed::FabushiFeedService>>>,
    proactive_service: RwLock<Option<Arc<fabushi_harness::FabushiProactiveService>>>,
    bot_author_identity: RwLock<Option<fabushi_harness::feed::FeedAuthorIdentity>>,
    bot_moment_identity: RwLock<Option<fabushi_harness::MomentActorIdentity>>,
    moment_published_callback:
        RwLock<Option<Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>>>,
    miniapp_studio_bridge: RwLock<Option<Arc<dyn MiniAppStudioHostBridge>>>,
    cached_progressive_catalog: RwLock<Option<CachedProgressiveToolCatalog>>,
}

#[derive(Clone)]
pub struct HermesEngine {
    inner: Arc<HermesEngineInner>,
}

fn parse_numeric_user_id(raw: Option<&str>) -> Option<u64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .strip_prefix("user_")
        .unwrap_or(trimmed)
        .parse::<u64>()
        .ok()
}

fn is_compaction_summary_content(content: &str) -> bool {
    let trimmed = content.trim_start();
    if trimmed.starts_with("[Context Compression Summary") {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("[Focus:") {
        if let Some((_, after_line)) = rest.split_once('\n') {
            return after_line
                .trim_start()
                .starts_with("[Context Compression Summary");
        }
    }
    false
}

fn is_message_pinned(msg: &MessageRecord, pinned_ids: &HashSet<String>) -> bool {
    if pinned_ids.contains(&msg.id) {
        return true;
    }
    if is_compaction_summary_content(&msg.content) {
        // Earlier rolling compaction summaries stay eligible to fold into fresh summaries.
        return false;
    }
    msg.role == "system" || msg.content.contains("[PIN]") || msg.content.contains("[PINNED]")
}

fn apply_focus_prefix_to_compacted_messages(
    mut messages: Vec<ContextMessage>,
    summary_markdown: &str,
    focus: Option<&str>,
) -> Vec<ContextMessage> {
    let Some(focus_trimmed) = focus.map(str::trim).filter(|f| !f.is_empty()) else {
        return messages;
    };
    let summary_prefix = format!("[Focus: {focus_trimmed}]\n");
    let mut applied = false;
    for msg in &mut messages {
        if msg.role == "system"
            && ((!summary_markdown.is_empty() && msg.content == summary_markdown)
                || is_compaction_summary_content(&msg.content))
        {
            if !msg.content.starts_with(&summary_prefix) {
                msg.content = format!("{summary_prefix}{}", msg.content);
            }
            applied = true;
            break;
        }
    }
    if !applied {
        if let Some(first_sys) = messages.iter_mut().find(|m| m.role == "system") {
            if !first_sys.content.starts_with(&summary_prefix) {
                first_sys.content = format!("{summary_prefix}{}", first_sys.content);
            }
        }
    }
    messages
}

const COMPUTER_SCREENSHOT_OBSERVATION_MARKER: &str = "[COMPUTER_SCREENSHOT_OBSERVATION]";
const MAX_TOOL_VISION_BASE64_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn parse_image_data_url_attachment(
    data_url: &str,
    filename: Option<String>,
) -> Option<ProviderImageAttachment> {
    let trimmed = data_url.trim();
    let rest = trimmed.strip_prefix("data:")?;
    let (meta, b64_raw) = rest.split_once(";base64,")?;
    let mime_norm = match meta.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/png" => "image/png",
        "image/webp" => "image/webp",
        "image/gif" => "image/gif",
        _ => return None,
    };
    let clean_b64: String = b64_raw.chars().filter(|c| !c.is_whitespace()).collect();
    if clean_b64.len() < 16 || clean_b64.len() > MAX_TOOL_VISION_BASE64_BYTES {
        return None;
    }
    Some(ProviderImageAttachment {
        mime_type: mime_norm.to_string(),
        data_base64: clean_b64,
        filename,
    })
}

pub(crate) const DEFAULT_CUA_RECENT_IMAGES: usize = 3;
pub(crate) const ENV_CUA_RECENT_IMAGES: &str = "FABUSHI_CUA_RECENT_IMAGES";

/// Resolves how many recent synthetic CUA screenshots to retain in multi-turn VLM context.
///
/// Defaults to `3` for multimodal models so the model can visually compare before/after across
/// consecutive steps; returns `0` for known text-only models; honors `FABUSHI_CUA_RECENT_IMAGES`
/// (`0..=8`) when explicitly set.
pub(crate) fn resolve_cua_recent_images_limit(active_model: &str) -> usize {
    if let Ok(raw) = std::env::var(ENV_CUA_RECENT_IMAGES) {
        if let Ok(parsed) = raw.trim().parse::<usize>() {
            return parsed.min(8);
        }
    }
    let lower = active_model.trim().to_ascii_lowercase();
    let is_vision_explicit = lower.contains("vision")
        || lower.contains("-vl")
        || lower.contains("vl-")
        || lower.contains("pixtral")
        || lower.contains("4v")
        || lower.contains("4.5v")
        || lower.contains("4o")
        || lower.contains("gpt-5")
        || lower.contains("gpt-6")
        || lower.contains("claude")
        || lower.contains("gemini")
        || lower.contains("uitars")
        || lower.contains("qwen3vl")
        || lower.contains("qwen2.5-vl")
        || lower.contains("internvl");
    if is_vision_explicit {
        return DEFAULT_CUA_RECENT_IMAGES;
    }
    let is_known_text_only = lower.contains("deepseek-chat")
        || lower.contains("deepseek-reasoner")
        || lower.contains("deepseek-r1")
        || lower.contains("deepseek-v3")
        || lower.contains("coder")
        || lower.contains("codestral")
        || lower.contains("o1-mini")
        || lower.contains("o3-mini")
        || lower.contains("text-only");
    if is_known_text_only {
        0
    } else {
        DEFAULT_CUA_RECENT_IMAGES
    }
}

/// Retains at most `keep_most_recent_images` total screenshots across existing synthetic
/// `[COMPUTER_SCREENSHOT_OBSERVATION]` user messages, pruning oldest images first.
pub(crate) fn prune_old_cua_observation_images(
    llm_messages: &mut [ProviderChatMessage],
    keep_most_recent_images: usize,
) {
    let mut remaining = keep_most_recent_images;
    for msg in llm_messages.iter_mut().rev() {
        if msg.role != ProviderMessageRole::User
            || !msg
                .content
                .starts_with(COMPUTER_SCREENSHOT_OBSERVATION_MARKER)
            || msg.images.is_empty()
        {
            continue;
        }
        if remaining == 0 {
            msg.images.clear();
        } else if msg.images.len() <= remaining {
            remaining -= msg.images.len();
        } else {
            let drop_count = msg.images.len() - remaining;
            msg.images.drain(0..drop_count);
            remaining = 0;
        }
    }
}

pub(crate) fn extract_tool_result_vision_image(
    tool_name: &str,
    structured: Option<&Value>,
) -> Option<(String, ProviderImageAttachment)> {
    let val = structured?;
    let trailing_obs = val.get("trailing_observation");
    let snap_obj = val
        .get("snapshot")
        .and_then(Value::as_object)
        .or_else(|| {
            trailing_obs
                .and_then(|o| o.get("snapshot"))
                .and_then(Value::as_object)
        })
        .or_else(|| trailing_obs.and_then(Value::as_object));

    let data_url = val
        .get("post_frame_data_url")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            val.get("frame_data_url")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            snap_obj
                .and_then(|s| s.get("frame_data_url"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            val.get("verification")
                .and_then(|s| s.get("frame_data_url"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        });

    let owned_stdout_url: Option<String> = if data_url.is_none() {
        val.get("stdout")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|parsed| {
                parsed
                    .get("post_frame_data_url")
                    .or_else(|| parsed.get("frame_data_url"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string)
            })
    } else {
        None
    };
    let effective_url = data_url.or(owned_stdout_url.as_deref())?;
    let ext = if effective_url.starts_with("data:image/png") {
        "png"
    } else if effective_url.starts_with("data:image/webp") {
        "webp"
    } else {
        "jpg"
    };
    let attachment = parse_image_data_url_attachment(
        effective_url,
        Some(format!("{tool_name}_screenshot.{ext}")),
    )?;

    let mut meta_parts = Vec::new();
    let mut som_legend_block: Option<String> = None;
    let parsed_stdout_obj = val
        .get("stdout")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let meta_source = snap_obj
        .or_else(|| parsed_stdout_obj.as_ref().and_then(Value::as_object))
        .or_else(|| val.as_object());

    if let Some(meta) = meta_source {
        if let Some(pid) = meta.get("pid").and_then(Value::as_u64) {
            meta_parts.push(format!("pid={pid}"));
        }
        if let Some(wid) = meta.get("window_id").and_then(Value::as_u64) {
            meta_parts.push(format!("window_id={wid}"));
        }
        if let Some(title) = meta
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            meta_parts.push(format!("title={title:?}"));
        }
        if let Some(bounds) = meta.get("bounds").and_then(Value::as_array) {
            if bounds.len() == 4 {
                meta_parts.push(format!(
                    "window_bounds=[{},{},{},{}]",
                    bounds[0], bounds[1], bounds[2], bounds[3]
                ));
            }
        }
        if let (Some(iw), Some(ih)) = (
            meta.get("image_width").and_then(Value::as_u64),
            meta.get("image_height").and_then(Value::as_u64),
        ) {
            meta_parts.push(format!("image={iw}x{ih}"));
        }
        if let (Some(lw), Some(lh)) = (
            meta.get("logical_width").and_then(Value::as_u64),
            meta.get("logical_height").and_then(Value::as_u64),
        ) {
            if lw > 0 && lh > 0 {
                meta_parts.push(format!("logical={lw}x{lh}"));
            }
        }
        if let Some(sf) = meta
            .get("scale_factor")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| {
                meta.get("scale_factor_x100")
                    .and_then(Value::as_u64)
                    .filter(|&v| v > 0)
                    .map(|v| (v as f64) / 100.0)
            })
        {
            meta_parts.push(format!("scale_factor={sf:.2}"));
        }
        if let Some(cid) = meta
            .get("capture_id")
            .or_else(|| meta.get("post_capture_id"))
            .or_else(|| val.get("post_capture_id"))
            .or_else(|| val.get("capture_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            meta_parts.push(format!("capture_id={cid}"));
        }
        if let Some(fid) = meta.get("frame_id").and_then(Value::as_u64) {
            meta_parts.push(format!("frame_id={fid}"));
        }
        if let Some(marks) = meta
            .get("som_marks_count")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        {
            meta_parts.push(format!("som_marks_count={marks}"));
        }
        if let Some(summary) = meta
            .get("summary")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            meta_parts.push(summary.to_string());
        }
        if let Some(legend) = meta
            .get("som_legend")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let truncated = if legend.chars().count() > 1600 {
                let mut s: String = legend.chars().take(1599).collect();
                s.push('…');
                s
            } else {
                legend.to_string()
            };
            som_legend_block = Some(truncated);
        }
    }

    let mut caption = if meta_parts.is_empty() {
        format!("- Screenshot from `{tool_name}`")
    } else {
        format!("- Screenshot from `{tool_name}` ({})", meta_parts.join(", "))
    };
    if let Some(legend) = som_legend_block {
        caption.push_str("\n  SoM Legend:\n");
        caption.push_str(&legend);
    }
    Some((caption, attachment))
}

fn reattach_turn_images(
    llm_messages: &mut [ProviderChatMessage],
    images: &[ProviderImageAttachment],
) {
    if images.is_empty() {
        return;
    }
    if let Some(last_user) = llm_messages.iter_mut().rev().find(|m| {
        m.role == ProviderMessageRole::User
            && !m
                .content
                .starts_with(COMPUTER_SCREENSHOT_OBSERVATION_MARKER)
    }) {
        last_user.images = images.to_vec();
    }
}

impl HermesEngine {
    pub fn new(config: HermesEngineConfig) -> Result<Self> {
        let store = match &config.data_dir {
            Some(dir) => {
                std::fs::create_dir_all(dir)?;
                HermesStateStore::open(dir.join("hermes_state.db"))?
            }
            None => HermesStateStore::open_in_memory()?,
        };

        let memory = match &config.data_dir {
            Some(dir) => MemoryManager::with_dir_and_store(dir.clone(), store.clone(), "global"),
            None => MemoryManager::with_store(store.clone(), "global"),
        };
        let skills = match &config.data_dir {
            Some(dir) => SkillsManager::with_dir(dir.join("skills"))?,
            None => SkillsManager::in_memory(),
        };
        let honcho = HonchoDialectics::with_store(store.clone());

        let force_live_providers =
            fabushi_harness::brand::BrandEnvResolver::resolve("FORCE_LIVE_PROVIDERS")
                .is_some_and(|v| v.value.trim() == "1");
        let providers = if config.data_dir.is_some() || force_live_providers {
            ProviderRouter::from_env()
        } else {
            ProviderRouter::new()
        };
        let has_hermes_provider_override =
            fabushi_harness::brand::BrandEnvResolver::resolve("PROVIDER")
                .is_some_and(|v| !v.value.trim().is_empty());
        if let Ok(Some(raw)) = store.kv_get("runtime", "providers_state") {
            if let Ok(saved) =
                serde_json::from_str::<crate::hermes::providers::ProviderRouterState>(&raw)
            {
                if !has_hermes_provider_override {
                    let existing_providers: HashSet<String> = providers
                        .list_providers()
                        .into_iter()
                        .map(|p| p.id)
                        .collect();
                    let saved_active_is_subscription = saved
                        .providers
                        .get(&saved.active_provider_id)
                        .is_some_and(|c| c.is_subscription)
                        || saved
                            .subscriptions
                            .iter()
                            .any(|s| s.id == saved.active_provider_id);
                    for (_id, cfg) in saved.providers {
                        if cfg.id != "local_hermes" && cfg.enabled && !cfg.is_subscription {
                            providers.register_provider(cfg);
                        }
                    }
                    if !saved.active_provider_id.is_empty()
                        && saved.active_provider_id != "local_hermes"
                        && (!saved_active_is_subscription
                            || existing_providers.contains(&saved.active_provider_id))
                    {
                        let model_opt = (!saved.active_model.trim().is_empty())
                            .then_some(saved.active_model.as_str());
                        if providers
                            .set_active(&saved.active_provider_id, model_opt)
                            .is_err()
                        {
                            let _ = providers
                                .activate_subscription(&saved.active_provider_id, model_opt);
                        }
                    }
                    if !saved.fallback_chain.is_empty() {
                        let current_providers: HashSet<String> = providers
                            .list_providers()
                            .into_iter()
                            .map(|p| p.id)
                            .collect();
                        let filtered_chain: Vec<_> = saved
                            .fallback_chain
                            .into_iter()
                            .filter(|t| current_providers.contains(&t.provider_id))
                            .collect();
                        if !filtered_chain.is_empty() {
                            providers.set_fallback_chain(filtered_chain);
                        }
                    }
                    providers.set_allow_local_fallback(saved.allow_local_fallback);
                }
                providers.set_routing_strategy(saved.routing_strategy);
                providers.set_masking_config(saved.masking);
                for (_gid, group) in saved.routing_groups {
                    let _ = providers.upsert_routing_group(group);
                }
            }
        }
        let trimmed_default_model = config.default_model.trim();
        if !is_placeholder_default_model(trimmed_default_model)
            && providers.active_info().1 == "hermes-local-v1"
        {
            // Keep local_hermes unless another provider was configured by env,
            // while honoring explicit non-placeholder configured model metadata when present.
            let snap = providers.snapshot();
            if snap.model_profiles.contains_key(trimmed_default_model)
                || snap
                    .providers
                    .values()
                    .any(|p| p.id != "local_hermes" && p.enabled)
            {
                let _ = providers.set_active_model(trimmed_default_model);
            }
        }

        let mut security = SecurityEngine::new(config.workspace_root.clone())
            .with_mode(config.default_approval_mode);
        if config.allow_external_paths {
            security.allow_external_paths(true);
        }

        let user_providers = Arc::new(user_providers::UserProviderRegistry::new(
            store.clone(),
            config.data_dir.as_deref(),
        ));

        let sandbox_base_dir = config.data_dir.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "fabushi-browser-sandboxes-{}",
                Uuid::new_v4().simple()
            ))
        });
        let browser_subagent_manager = Arc::new(BrowserSubagentManager::new(
            sandbox_base_dir,
            config.browser_subagent_model.clone(),
            config.browser_subagent_max_iterations,
        ));

        let home_dir = std::env::var_os("HOME").map(PathBuf::from);
        let layered_config = match LayeredConfigLoader::load_from_dirs(
            None,
            config.data_dir.as_deref(),
            Some(&config.workspace_root),
        ) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    workspace = %config.workspace_root.display(),
                    error = %err,
                    "Failed to load layered opencode.json(c); continuing with defaults"
                );
                OpenCodeConfig::default()
            }
        };

        let browser_sessions = Arc::new(BrowserSessionRegistry::new());
        browser_sessions.set_safety_policy(BrowserPolicy::new(
            config.workspace_root.clone(),
            home_dir.clone(),
        ));

        let spiller_data_dir = config
            .data_dir
            .clone()
            .unwrap_or_else(|| config.workspace_root.join(".fabushi"));
        let tool_output_spiller = Arc::new(ToolOutputSpiller::new(&spiller_data_dir));
        if config.data_dir.is_some() {
            let _ = sweep_expired_tool_outputs(
                &tool_output_spiller.spill_dir(),
                std::time::SystemTime::now(),
                tool_output_spiller.retention,
            );
        }

        let reverse_mcp_bridge = Arc::new(ReverseMcpBridge::new(
            config.workspace_root.clone(),
            home_dir,
        ));
        let workflow_browser_backend = Arc::new(DynamicBotBrowserWorkflowBackend::new_empty());
        let workflow_service = workflow_tools::default_engine_workflow_service(
            config.data_dir.as_deref(),
            &config.workspace_root,
            Arc::clone(&workflow_browser_backend),
        );
        let inner = Arc::new(HermesEngineInner {
            store,
            memory,
            skills,
            honcho,
            providers,
            user_providers: RwLock::new(user_providers),
            security: Arc::new(RwLock::new(security)),
            toolsets: Arc::new(RwLock::new(ToolsetRegistry::from_preset(
                config.default_preset,
            ))),
            session_toolsets: RwLock::new(HashMap::new()),
            session_settings: RwLock::new(HashMap::new()),
            checkpoints: Arc::new(Mutex::new(FileCheckpointManager::new())),
            processes: Arc::new(ProcessRegistry::new()),
            mcp_registry: Arc::new(RwLock::new(McpRegistry::new())),
            shared_mcp_registry: RwLock::new(None),
            talk_coordinator: Arc::new(Mutex::new(TalkCoordinator::new())),
            computer_broker: Arc::new(Mutex::new(ComputerLeaseBroker::new())),
            computer_provider: RwLock::new(None),
            computer_use_coordinator: RwLock::new(None),
            bot_browser: RwLock::new(None),
            browser_sessions: RwLock::new(browser_sessions),
            browser_subagent_manager: RwLock::new(Arc::clone(&browser_subagent_manager)),
            browser_subagent_only_mode: AtomicBool::new(config.browser_subagent_only_mode),
            progressive_tool_discovery: AtomicBool::new(config.progressive_tool_discovery),
            subagent_timeout_secs: std::sync::atomic::AtomicU64::new(
                config.subagent_timeout_secs.max(1),
            ),
            watch_runtime: RwLock::new(WatchRuntime::new()),
            todos: Arc::new(Mutex::new(TodoStore::new())),
            agentic_store: Arc::new(Mutex::new(LocalAgenticStore::new())),
            commands: SlashCommandRegistry::new(),
            heartbeat: HeartbeatManager::new(),
            queues: MessageQueueManager::new(),
            turn_events: RwLock::new(HashMap::new()),
            turn_metadata: RwLock::new(HashMap::new()),
            turn_event_order: Mutex::new(VecDeque::new()),
            ui_actions: Arc::new(Mutex::new(Vec::new())),
            teammate_handler: RwLock::new(None),
            platform_im_bridge: RwLock::new(None),
            agentic_backend: RwLock::new(None),
            group_workspace_bridge: RwLock::new(None),
            permission_dock: RwLock::new(None),
            tool_approval_gate: RwLock::new(None),
            bound_agent_id: RwLock::new(None),
            session_context_guards: RwLock::new(HashMap::new()),
            session_modes: RwLock::new(HashMap::new()),
            layered_config: RwLock::new(layered_config),
            tool_output_spiller,
            reverse_mcp_bridge,
            workflow_browser_backend,
            workflow_service: RwLock::new(Arc::clone(&workflow_service)),
            workflow_scheduler_started: AtomicBool::new(false),
            automation_traces: Arc::new(SessionAutomationTraceStore::new()),
            feed_service: RwLock::new(None),
            proactive_service: RwLock::new(None),
            bot_author_identity: RwLock::new(None),
            bot_moment_identity: RwLock::new(None),
            moment_published_callback: RwLock::new(None),
            miniapp_studio_bridge: RwLock::new(None),
            cached_progressive_catalog: RwLock::new(None),
            config,
        });
        let default_wf_resolver = WorkflowRuntimeResolver::for_engine_weak(
            Arc::downgrade(&inner),
            Some(Arc::downgrade(workflow_service.state_db())),
        );
        workflow_service.set_ai_driver(Arc::new(FabushiBotWorkflowAiDriver::new(
            default_wf_resolver.clone(),
        )));
        workflow_service.set_computer_backend(Arc::new(FabushiBotWorkflowComputerBackend::new(
            default_wf_resolver.clone(),
        )));
        workflow_service.set_tool_executor(Arc::new(FabushiBotWorkflowToolExecutor::new(
            default_wf_resolver,
        )));
        let local_transport = Arc::new(LocalBrowserSubagentTransport::new(
            Arc::downgrade(&inner),
            Arc::clone(&browser_subagent_manager),
        ));
        browser_subagent_manager.set_transport(local_transport);
        Ok(Self { inner })
    }

    pub fn in_memory() -> Result<Self> {
        Self::new(HermesEngineConfig::default())
    }

    pub fn open(data_dir: impl AsRef<Path>, workspace_root: impl AsRef<Path>) -> Result<Self> {
        Self::new(HermesEngineConfig {
            workspace_root: workspace_root.as_ref().to_path_buf(),
            data_dir: Some(data_dir.as_ref().to_path_buf()),
            ..Default::default()
        })
    }

    pub fn store(&self) -> &HermesStateStore {
        &self.inner.store
    }

    /// Switches or queues the active primary [`AgentMode`] (`Build`, `Plan`, `Explore`) for a session.
    /// Live turns and tool invocations on `session_id` immediately enforce `Plan` / `Explore` guards.
    pub fn set_session_agent_mode(
        &self,
        session_id: &str,
        mode: AgentMode,
        delivery: Delivery,
    ) -> ModeSwitchResult {
        let mut guard = self
            .inner
            .session_modes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(session_id.to_string()).or_insert_with(|| {
            SessionAgentModeState::new(session_id.to_string(), AgentMode::Build)
        });
        entry.apply_choice(mode, delivery)
    }

    /// Returns the currently active primary [`AgentMode`] for `session_id` (defaulting to `Build`).
    pub fn session_agent_mode(&self, session_id: &str) -> AgentMode {
        self.inner
            .session_modes
            .read()
            .ok()
            .and_then(|g| g.get(session_id).map(|s| s.active_mode))
            .unwrap_or(AgentMode::Build)
    }

    /// Returns the full [`SessionAgentModeState`] (active mode + queued next mode) for `session_id`.
    pub fn session_agent_mode_state(&self, session_id: &str) -> SessionAgentModeState {
        self.inner
            .session_modes
            .read()
            .ok()
            .and_then(|g| g.get(session_id).cloned())
            .unwrap_or_else(|| SessionAgentModeState::new(session_id.to_string(), AgentMode::Build))
    }

    /// Returns the loaded layered `opencode.json(c)` configuration (`system > global > project`).
    pub fn layered_opencode_config(&self) -> OpenCodeConfig {
        self.inner
            .layered_config
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the shared [`ReverseMcpBridge`] (`open_file`, `open_diff`, `open_terminal`, confined `browser_*`).
    pub fn reverse_mcp_bridge(&self) -> Arc<ReverseMcpBridge> {
        Arc::clone(&self.inner.reverse_mcp_bridge)
    }

    /// Returns the shared 2,000-line / 50 KiB [`ToolOutputSpiller`].
    pub fn tool_output_spiller(&self) -> Arc<ToolOutputSpiller> {
        Arc::clone(&self.inner.tool_output_spiller)
    }

    fn load_context_guard(&self, session_id: &str) -> ContextCompactionGuardState {
        if let Some(cached) = self
            .inner
            .session_context_guards
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
        {
            return cached;
        }
        let persisted = self
            .inner
            .store
            .get_session(session_id)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Value>(&s.metadata_json).ok())
            .and_then(|v| v.get("openbot_context").cloned())
            .and_then(|v| serde_json::from_value::<ContextCompactionGuardState>(v).ok())
            .unwrap_or_default();
        self.inner
            .session_context_guards
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), persisted.clone());
        persisted
    }

    fn update_context_guard_memory(&self, session_id: &str, guard: ContextCompactionGuardState) {
        self.inner
            .session_context_guards
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), guard);
    }

    fn context_guard_metrics_changed(
        prev: &ContextCompactionGuardState,
        next: &ContextCompactionGuardState,
    ) -> bool {
        prev.last_actual_context_tokens != next.last_actual_context_tokens
            || prev.last_actual_message_count != next.last_actual_message_count
            || prev.last_compacted_tokens != next.last_compacted_tokens
            || prev.ineffective_compactions != next.ineffective_compactions
            || prev.failed_compactions != next.failed_compactions
            || prev.last_duration_ms != next.last_duration_ms
            || prev.last_compaction != next.last_compaction
    }

    fn save_context_guard(&self, session_id: &str, guard: ContextCompactionGuardState) {
        self.update_context_guard_memory(session_id, guard.clone());
        if let Ok(Some(sess)) = self.inner.store.get_session(session_id) {
            let mut meta = serde_json::from_str::<Value>(&sess.metadata_json)
                .ok()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                if let Ok(val) = serde_json::to_value(&guard) {
                    obj.insert("openbot_context".to_string(), val);
                }
            }
            let _ = self.inner.store.update_session(
                session_id,
                SessionPatch {
                    metadata: Some(meta),
                    ..Default::default()
                },
            );
        }
    }

    fn estimate_tool_specs_tokens(tools: &[ProviderToolSpec]) -> u64 {
        const MAX_DYNAMIC_TOOL_TOKEN_CACHE_ENTRIES: usize = 512;
        static DYNAMIC_TOOL_TOKEN_CACHE: OnceLock<Mutex<HashMap<(String, u64), usize>>> =
            OnceLock::new();

        let builtin_estimates = toolsets::builtin_tool_token_estimates();
        let mut total = 0u64;
        for spec in tools {
            let is_meta_tool = matches!(
                spec.name.as_str(),
                fabushi_harness::tools::catalog::META_TOOL_SEARCH
                    | fabushi_harness::tools::catalog::META_TOOL_DESCRIBE
                    | fabushi_harness::tools::catalog::META_TOOL_CALL
            );
            if !is_meta_tool {
                if let (Some(&est), Some(builtin)) = (
                    builtin_estimates.get(&spec.name),
                    toolsets::find_tool_spec_ref(&spec.name),
                ) {
                    if builtin.description.len() == spec.description.len() {
                        total = total.saturating_add(est as u64);
                        continue;
                    }
                }
            }

            let mut hasher = DefaultHasher::new();
            spec.description.hash(&mut hasher);
            hash_json_value(&spec.parameters, &mut hasher);
            let fp = hasher.finish();

            let cache = DYNAMIC_TOOL_TOKEN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            let cached_est = cache
                .lock()
                .ok()
                .and_then(|g| g.get(&(spec.name.clone(), fp)).copied());
            let est = if let Some(v) = cached_est {
                v
            } else {
                let schema_len = serde_json::to_string(&spec.parameters)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(16);
                let computed = estimate_tokens(&spec.name)
                    .saturating_add(estimate_tokens(&spec.description))
                    .saturating_add(schema_len)
                    .saturating_add(12);
                if let Ok(mut guard) = cache.lock() {
                    if guard.len() >= MAX_DYNAMIC_TOOL_TOKEN_CACHE_ENTRIES {
                        guard.clear();
                    }
                    guard.insert((spec.name.clone(), fp), computed);
                }
                computed
            };
            total = total.saturating_add(est as u64);
        }
        total
    }

    fn message_record_category_tokens(rec: &MessageRecord) -> (u64, u64) {
        let body_toks = if rec.token_count > 0 {
            rec.token_count as u64
        } else {
            estimate_tokens(&rec.content) as u64
        }
        .saturating_add(4);
        if rec.role == "tool" {
            (body_toks, 0)
        } else {
            let tc_toks = rec
                .tool_calls_json
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| estimate_tokens(s) as u64 + 6)
                .unwrap_or(0);
            (tc_toks, body_toks)
        }
    }

    fn estimate_history_category_tokens(records: &[MessageRecord]) -> (u64, u64) {
        let mut tool_results_tokens = 0u64;
        let mut messages_tokens = 0u64;
        for rec in records {
            let (t_toks, m_toks) = Self::message_record_category_tokens(rec);
            tool_results_tokens = tool_results_tokens.saturating_add(t_toks);
            messages_tokens = messages_tokens.saturating_add(m_toks);
        }
        (tool_results_tokens, messages_tokens)
    }

    fn resolve_effective_context_window(
        &self,
        providers: &ProviderRouter,
        provider_id: &str,
        model: &str,
    ) -> u64 {
        let profile_window = providers.model_context_window(model);
        resolve_model_context_window(provider_id, model, profile_window)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_session_context_state(
        &self,
        session_id: &str,
        model: &str,
        window_tokens: u64,
        assembled: &AssembledPrompt,
        tools: &[ProviderToolSpec],
        history_records: &[MessageRecord],
        authoritative_used_tokens: Option<u64>,
        guard: &ContextCompactionGuardState,
        active_compaction: Option<ContextCompactionSnapshot>,
    ) -> SessionContextState {
        let (tool_results_tokens, messages_tokens) =
            Self::estimate_history_category_tokens(history_records);
        self.build_session_context_state_with_tokens(
            session_id,
            model,
            window_tokens,
            assembled,
            tools,
            history_records.len(),
            tool_results_tokens,
            messages_tokens,
            authoritative_used_tokens,
            guard,
            active_compaction,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_session_context_state_with_tokens(
        &self,
        session_id: &str,
        model: &str,
        window_tokens: u64,
        assembled: &AssembledPrompt,
        tools: &[ProviderToolSpec],
        history_len: usize,
        tool_results_tokens: u64,
        messages_tokens: u64,
        authoritative_used_tokens: Option<u64>,
        guard: &ContextCompactionGuardState,
        active_compaction: Option<ContextCompactionSnapshot>,
    ) -> SessionContextState {
        let trigger_ratio = self.inner.config.context_compression.trigger_ratio;
        let auto_compact_at = if trigger_ratio > 0.0 && trigger_ratio <= 1.0 {
            Some(trigger_ratio)
        } else {
            Some(CONTEXT_COMPACTION_THRESHOLD)
        };

        let effective_actual = authoritative_used_tokens.or_else(|| {
            guard
                .last_actual_context_tokens
                .filter(|_| guard.last_actual_message_count == Some(history_len))
        });

        let (used_tokens, estimated, categories) =
            if history_len == 0 && effective_actual.is_none() {
                (0u64, false, Vec::new())
            } else {
                let skills_tokens = assembled.skills_estimated_tokens as u64;
                let system_prompt_tokens = (assembled
                    .tier1_stable
                    .estimated_tokens
                    .saturating_sub(assembled.skills_estimated_tokens)
                    + assembled.tier3_volatile.estimated_tokens)
                    as u64;
                let memory_files_tokens = assembled.tier2_context.estimated_tokens as u64;
                let tools_tokens = Self::estimate_tool_specs_tokens(tools);
                let (total, cats) = build_context_categories(
                    system_prompt_tokens,
                    memory_files_tokens,
                    tools_tokens,
                    skills_tokens,
                    tool_results_tokens,
                    messages_tokens,
                    effective_actual,
                );
                (total, effective_actual.is_none(), cats)
            };

        let used_pct = if window_tokens > 0 {
            (((used_tokens as f64) / (window_tokens as f64)) * 100.0).round() as u32
        } else {
            0
        };
        let auto_compact_paused = guard.is_auto_paused();
        let auto_compact_pause_reason = guard.pause_reason(used_pct);

        SessionContextState {
            session_id: session_id.to_string(),
            model: model.to_string(),
            usage: ContextUsageSnapshot {
                used_tokens,
                window_tokens: window_tokens.max(1),
                auto_compact_at,
                native_managed: false,
                estimated,
                categories,
            },
            compaction: active_compaction.or_else(|| guard.last_compaction.clone()),
            auto_compact_paused,
            auto_compact_pause_reason,
        }
    }

    /// Inspects the current OpenBot-aligned context utilization and compaction state
    /// for `session_id` (safe to call even before the first message is sent).
    #[allow(clippy::too_many_arguments)]
    pub fn inspect_session_context(
        &self,
        session_id: &str,
        user_id: Option<&str>,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name: Option<&str>,
        model_override: Option<&str>,
        persona_override: Option<&str>,
    ) -> SessionContextState {
        let turn_providers = self.resolve_providers(user_id);
        let (active_prov, active_model, _active_mode) = turn_providers.active_info();
        let chosen_model = model_override
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && !matches!(
                        s.to_ascii_lowercase().as_str(),
                        "auto" | "default" | "hermes-local-v1"
                    )
            })
            .unwrap_or(&active_model)
            .to_string();
        let window_tokens =
            self.resolve_effective_context_window(&turn_providers, &active_prov, &chosen_model);
        let history_records = self
            .inner
            .store
            .get_messages(session_id, None)
            .unwrap_or_default();
        let guard = self.load_context_guard(session_id);
        let assembled = self.assemble_prompt_for_session_with_runtime(
            session_id,
            chat_id,
            bot_id,
            bot_name,
            persona_override,
            &[],
            Some(&chosen_model),
            Some("fabushi_bot"),
        );
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let tool_ctx = self.build_tool_context_scoped(
            session_id,
            chat_id,
            bot_id,
            user_id,
            history_records
                .iter()
                .filter(|m| m.role == "user")
                .count()
                .max(1) as u64,
            None,
            0,
            cancel_flag,
            None,
            false,
            true,
        );
        let inspect_req = HermesTurnRequest::new("");
        let (_, provider_tools, _) = self.resolve_turn_tool_surface(&inspect_req, &tool_ctx);

        self.build_session_context_state(
            session_id,
            &chosen_model,
            window_tokens,
            &assembled,
            &provider_tools,
            &history_records,
            None,
            &guard,
            None,
        )
    }

    /// Self-heals interrupted/orphaned tool-call history persisted in SQLite (e.g., after an
    /// aborted tool turn, app crash/restart, or older compaction bug) so future turns never fail
    /// with upstream `No tool output found for function call ...` protocol errors.
    fn heal_session_tool_history(
        &self,
        session_id: &str,
        records: &mut Vec<MessageRecord>,
    ) -> bool {
        let (repaired_reqs, changed) = repair_message_records_tool_pairing(records);
        if !changed {
            return false;
        }
        tracing::warn!(
            session_id = %session_id,
            before_count = records.len(),
            after_count = repaired_reqs.len(),
            "Self-healed interrupted or orphaned tool call history in session"
        );
        match self
            .inner
            .store
            .replace_session_messages(session_id, repaired_reqs)
        {
            Ok(persisted) => {
                *records = persisted;
            }
            Err(err) => {
                tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "Failed to persist self-healed session messages; outbound sanitization will still protect this turn"
                );
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_session_compaction_internal(
        &self,
        session_id: &str,
        turn_providers: &ProviderRouter,
        chosen_model: &str,
        window_tokens: u64,
        assembled: &AssembledPrompt,
        provider_tools: &[ProviderToolSpec],
        history_records: &[MessageRecord],
        focus: Option<&str>,
        reason: ContextCompactionReason,
        force: bool,
        existing_compaction: Option<(&str, i64)>,
    ) -> std::result::Result<
        (
            Vec<MessageRecord>,
            ContextCompactionSnapshot,
            SessionContextState,
        ),
        String,
    > {
        let mut guard = self.load_context_guard(session_id);
        let mut working_history = history_records.to_vec();
        self.heal_session_tool_history(session_id, &mut working_history);
        let history_records = &working_history;
        let had_actual_before = guard.last_actual_context_tokens.is_some()
            && guard.last_actual_message_count == Some(history_records.len());
        let before_state = self.build_session_context_state(
            session_id,
            chosen_model,
            window_tokens,
            assembled,
            provider_tools,
            history_records,
            None,
            &guard,
            None,
        );
        let before_tokens = before_state.usage.used_tokens;
        let before_estimated_tokens = if had_actual_before {
            let mut est_guard = guard.clone();
            est_guard.last_actual_context_tokens = None;
            est_guard.last_actual_message_count = None;
            self.build_session_context_state(
                session_id,
                chosen_model,
                window_tokens,
                assembled,
                provider_tools,
                history_records,
                None,
                &est_guard,
                None,
            )
            .usage
            .used_tokens
        } else {
            before_tokens
        };
        let started_inst = std::time::Instant::now();
        let (compaction_id, started_at_ms) = match existing_compaction {
            Some((id, started)) => (id.to_string(), started),
            None => (
                format!("cmp_{}", Uuid::new_v4().simple()),
                Utc::now().timestamp_millis(),
            ),
        };

        let pinned_ids = self.session_settings(session_id).pinned_message_ids;
        let mut ctx_msgs: Vec<ContextMessage> = history_records
            .iter()
            .map(|m| ContextMessage {
                role: m.role.clone(),
                content: m.content.clone(),
                reasoning: m.reasoning.clone(),
                tool_calls_json: m.tool_calls_json.clone(),
                tool_call_id: m.tool_call_id.clone(),
                tool_name: m.tool_name.clone(),
                pinned: is_message_pinned(m, &pinned_ids),
            })
            .collect();

        let mut comp_cfg = self.inner.config.context_compression.clone();
        comp_cfg.context_window_tokens = window_tokens.max(1_024) as usize;
        if comp_cfg.trigger_ratio <= 0.0 || comp_cfg.trigger_ratio > 1.0 {
            comp_cfg.trigger_ratio = CONTEXT_COMPACTION_THRESHOLD;
        }

        // OpenCode Stage 1 stale tool-output pruning pass ahead of full LLM compaction (`OC-F24`).
        let pruner_trigger = ((comp_cfg.context_window_tokens as f64)
            * f64::from(comp_cfg.trigger_ratio))
        .round()
        .max(1_024.0) as usize;
        let pruner = crate::opencode::tool_io::ContextPruner::new(
            crate::opencode::tool_io::ContextPrunerConfig {
                compaction_trigger_tokens: pruner_trigger,
                ..Default::default()
            },
        );
        let mut prunable: Vec<crate::opencode::tool_io::PrunableMessage> = ctx_msgs
            .iter()
            .enumerate()
            .map(|(i, m)| crate::opencode::tool_io::PrunableMessage {
                id: i.to_string(),
                role: m.role.clone(),
                tool_name: m.tool_name.clone(),
                content: m.content.clone(),
                already_pruned: false,
            })
            .collect();
        let prune_report = pruner.prune_stale_tool_outputs(&mut prunable);
        if prune_report.stage1_pruned_count > 0 {
            for (dst, src) in ctx_msgs.iter_mut().zip(prunable.into_iter()) {
                if src.already_pruned && !dst.pinned {
                    dst.content = src.content;
                }
            }
        }

        let compressor = ContextCompressor::new(comp_cfg);

        let Some(part) = compressor.partition(&ctx_msgs, force) else {
            return Err(if history_records.len() < 2 {
                "Conversation is too short to compact yet.".to_string()
            } else {
                "Conversation context is already compact.".to_string()
            });
        };

        // Attempt high-fidelity LLM summarization when a live non-synthetic provider is active;
        // fall back deterministically to structured summary if offline, mock, or timed out.
        let (prov_id, prov_model, prov_mode) = turn_providers.active_info();
        let can_use_llm = !providers::is_synthetic_local_rule_usage(
            &prov_id,
            if chosen_model.trim().is_empty() {
                &prov_model
            } else {
                chosen_model
            },
            Some(prov_mode),
        );
        let llm_summary = if can_use_llm {
            let prompt = ContextCompressor::build_llm_compaction_prompt(&part.to_summarize, focus);
            let mut sum_req = ProviderRequest::new(
                if chosen_model.trim().is_empty() {
                    prov_model.clone()
                } else {
                    chosen_model.to_string()
                },
                vec![ProviderChatMessage::user(prompt)],
            );
            sum_req.system_tiers = vec![SystemPromptTier {
                label: "compaction".to_string(),
                text: "You compact conversation history into a concise, accurate handoff summary. Preserve exact facts, file paths, symbol names, commands, decisions, and pending tasks. Never invent information.".to_string(),
                cache_ephemeral: false,
            }];
            sum_req.stream = false;
            sum_req.temperature = Some(0.1);
            sum_req.max_tokens = Some(1_024);
            match tokio::time::timeout(
                std::time::Duration::from_secs(45),
                turn_providers.complete(sum_req, None),
            )
            .await
            {
                Ok(Ok(resp)) if !resp.content.trim().is_empty() => Some(resp.content),
                _ => None,
            }
        } else {
            None
        };

        let outcome = if let Some(summary) = llm_summary {
            compressor.apply_external_summary(&ctx_msgs, summary, force)
        } else {
            compressor.compress(&ctx_msgs, force)
        };

        if !outcome.compressed {
            return Err("Conversation context is already compact.".to_string());
        }

        let focused_messages = apply_focus_prefix_to_compacted_messages(
            outcome.messages,
            &outcome.summary_markdown,
            focus,
        );

        let replacement_raw: Vec<AppendMessageRequest> = focused_messages
            .into_iter()
            .map(|m| AppendMessageRequest {
                id: None,
                session_id: session_id.to_string(),
                role: m.role,
                token_count: estimate_tokens(&m.content) as i64,
                content: m.content,
                reasoning: m.reasoning,
                tool_calls_json: m.tool_calls_json,
                tool_call_id: m.tool_call_id,
                tool_name: m.tool_name,
                created_at: None,
            })
            .collect();
        let (replacement, _) = repair_append_messages_tool_pairing(&replacement_raw);

        let new_records = self
            .inner
            .store
            .replace_session_messages(session_id, replacement)
            .map_err(|e| e.to_string())?;

        // Recompute post-compaction token usage cleanly (clearing stale pre-compaction actuals).
        guard.last_actual_context_tokens = None;
        guard.last_actual_message_count = None;
        let post_probe = self.build_session_context_state(
            session_id,
            chosen_model,
            window_tokens,
            assembled,
            provider_tools,
            &new_records,
            None,
            &guard,
            None,
        );
        let after_estimated_tokens = post_probe.usage.used_tokens;
        let after_tokens = if had_actual_before && before_estimated_tokens > after_estimated_tokens {
            let saved = before_estimated_tokens.saturating_sub(after_estimated_tokens);
            before_tokens
                .saturating_sub(saved)
                .min(after_estimated_tokens)
        } else {
            after_estimated_tokens
        };
        let duration_ms = started_inst.elapsed().as_millis().max(1) as u64;
        let after_share = (after_tokens as f32) / (window_tokens.max(1) as f32);

        guard.last_duration_ms = Some(duration_ms);
        guard.last_compacted_tokens = Some(after_tokens);
        guard.failed_compactions = 0;
        if reason == ContextCompactionReason::Manual {
            // Manual compaction clears previous auto-pause counters.
            guard.ineffective_compactions = 0;
        } else if after_share >= INEFFECTIVE_COMPACTION_SHARE {
            guard.ineffective_compactions = guard.ineffective_compactions.saturating_add(1);
        } else {
            guard.ineffective_compactions = 0;
        }

        let compaction = ContextCompactionSnapshot {
            id: compaction_id,
            started_at_ms,
            status: ContextCompactionStatus::Completed,
            before_tokens: Some(before_tokens),
            after_tokens: Some(after_tokens),
            expected_ms: Some(duration_ms),
            reason: Some(reason),
            summarized_messages: Some(outcome.summarized_message_count),
            error_message: None,
        };
        guard.last_compaction = Some(compaction.clone());
        self.save_context_guard(session_id, guard.clone());

        let final_state = self.build_session_context_state(
            session_id,
            chosen_model,
            window_tokens,
            assembled,
            provider_tools,
            &new_records,
            None,
            &guard,
            Some(compaction.clone()),
        );
        Ok((new_records, compaction, final_state))
    }

    /// Manually or automatically compacts `session_id` using LLM-assisted summarization
    /// with deterministic fallback, returning the refreshed [`SessionContextState`].
    #[allow(clippy::too_many_arguments)]
    pub async fn compact_session_async(
        &self,
        session_id: &str,
        user_id: Option<&str>,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name: Option<&str>,
        model_override: Option<&str>,
        persona_override: Option<&str>,
        focus: Option<&str>,
        reason: ContextCompactionReason,
    ) -> Result<SessionContextState> {
        let turn_providers = self.resolve_providers(user_id);
        let (active_prov, active_model, _active_mode) = turn_providers.active_info();
        let chosen_model = model_override
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && !matches!(
                        s.to_ascii_lowercase().as_str(),
                        "auto" | "default" | "hermes-local-v1"
                    )
            })
            .unwrap_or(&active_model)
            .to_string();
        let window_tokens =
            self.resolve_effective_context_window(&turn_providers, &active_prov, &chosen_model);
        let history_records = self
            .inner
            .store
            .get_messages(session_id, None)
            .unwrap_or_default();
        let assembled = self.assemble_prompt_for_session_with_runtime(
            session_id,
            chat_id,
            bot_id,
            bot_name,
            persona_override,
            &[],
            Some(&chosen_model),
            Some("fabushi_bot"),
        );
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let tool_ctx = self.build_tool_context_scoped(
            session_id,
            chat_id,
            bot_id,
            user_id,
            history_records
                .iter()
                .filter(|m| m.role == "user")
                .count()
                .max(1) as u64,
            None,
            0,
            cancel_flag,
            None,
            false,
            true,
        );
        let compact_req = HermesTurnRequest::new("");
        let (_, provider_tools, _) = self.resolve_turn_tool_surface(&compact_req, &tool_ctx);

        match self
            .run_session_compaction_internal(
                session_id,
                &turn_providers,
                &chosen_model,
                window_tokens,
                &assembled,
                &provider_tools,
                &history_records,
                focus,
                reason,
                reason == ContextCompactionReason::Manual,
                None,
            )
            .await
        {
            Ok((_recs, _cmp, state)) => Ok(state),
            Err(msg) => {
                if reason != ContextCompactionReason::Manual {
                    let mut guard = self.load_context_guard(session_id);
                    guard.failed_compactions = guard.failed_compactions.saturating_add(1);
                    guard.last_compaction = Some(ContextCompactionSnapshot {
                        id: format!("cmp_{}", Uuid::new_v4().simple()),
                        started_at_ms: Utc::now().timestamp_millis(),
                        status: ContextCompactionStatus::Failed,
                        before_tokens: guard.last_actual_context_tokens,
                        after_tokens: None,
                        expected_ms: guard.last_duration_ms,
                        reason: Some(reason),
                        summarized_messages: None,
                        error_message: Some(msg.clone()),
                    });
                    self.save_context_guard(session_id, guard);
                }
                Err(TelegramError::Validation(msg))
            }
        }
    }

    /// Resets `session_id` messages and context compaction guards for a clean "New chat" start.
    #[allow(clippy::too_many_arguments)]
    pub fn reset_session_context(
        &self,
        session_id: &str,
        user_id: Option<&str>,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name: Option<&str>,
        model_override: Option<&str>,
        persona_override: Option<&str>,
    ) -> Result<SessionContextState> {
        if self.inner.store.get_session(session_id)?.is_some() {
            let _ = self
                .inner
                .store
                .replace_session_messages(session_id, Vec::new())?;
        }
        self.save_context_guard(session_id, ContextCompactionGuardState::default());
        Ok(self.inspect_session_context(
            session_id,
            user_id,
            chat_id,
            bot_id,
            bot_name,
            model_override,
            persona_override,
        ))
    }

    pub fn memory(&self) -> &MemoryManager {
        &self.inner.memory
    }

    pub fn skills(&self) -> &SkillsManager {
        &self.inner.skills
    }

    pub fn honcho(&self) -> &HonchoDialectics {
        &self.inner.honcho
    }

    pub fn providers(&self) -> &ProviderRouter {
        &self.inner.providers
    }

    /// Returns the isolated per-user `ProviderRouter` for `user_id`, loading and
    /// decrypting persisted state on demand.
    pub fn providers_for_user(&self, user_id: &str) -> ProviderRouter {
        let reg = self
            .inner
            .user_providers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        reg.get_or_load(user_id, &self.inner.providers)
    }

    /// Resolves the active `ProviderRouter` for a turn or command: strictly
    /// per-user when `user_id` is non-empty, otherwise falls back to the
    /// platform base router.
    pub fn resolve_providers(&self, user_id: Option<&str>) -> ProviderRouter {
        if let Some(uid) = user_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.providers_for_user(uid)
        } else {
            self.inner.providers.clone()
        }
    }

    /// Persists `user_id`'s isolated `ProviderRouterState` encrypted at rest.
    pub fn persist_user_providers_state(&self, user_id: &str) {
        let reg = self
            .inner
            .user_providers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Err(err) = reg.persist(user_id) {
            tracing::warn!(user_id = %user_id, error = %err, "Failed to persist per-user provider state");
        }
    }

    /// Shares the host engine's `UserProviderRegistry` with a child bot engine
    /// so every bot automatically routes turns through the calling user's own
    /// isolated `ProviderRouter`.
    pub fn share_user_providers_from(&self, host: &HermesEngine) {
        let shared = host
            .inner
            .user_providers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut guard = self
            .inner
            .user_providers
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = shared;
    }

    pub fn sync_providers_from(&self, upstream: &ProviderRouter) {
        self.inner.providers.sync_from_router(upstream);
    }

    pub fn set_teammate_handler(&self, handler: Arc<dyn toolsets::FabushiTeammateHandler>) {
        if let Ok(mut guard) = self.inner.teammate_handler.write() {
            *guard = Some(handler);
        }
    }

    pub fn teammate_handler(&self) -> Option<Arc<dyn toolsets::FabushiTeammateHandler>> {
        self.inner
            .teammate_handler
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_platform_im_bridge(&self, bridge: Arc<dyn PlatformImBridge>) {
        if let Ok(mut guard) = self.inner.platform_im_bridge.write() {
            *guard = Some(bridge);
        }
    }

    pub fn platform_im_bridge(&self) -> Option<Arc<dyn PlatformImBridge>> {
        self.inner
            .platform_im_bridge
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_feed_service(&self, service: Arc<fabushi_harness::feed::FabushiFeedService>) {
        if let Ok(mut guard) = self.inner.feed_service.write() {
            *guard = Some(service);
        }
    }

    pub fn feed_service(&self) -> Option<Arc<fabushi_harness::feed::FabushiFeedService>> {
        self.inner.feed_service.read().ok().and_then(|g| g.clone())
    }

    pub fn set_proactive_service(&self, service: Arc<fabushi_harness::FabushiProactiveService>) {
        if let Ok(mut guard) = self.inner.proactive_service.write() {
            *guard = Some(service);
        }
    }

    pub fn proactive_service(&self) -> Option<Arc<fabushi_harness::FabushiProactiveService>> {
        self.inner
            .proactive_service
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_bot_author_identity(&self, identity: fabushi_harness::feed::FeedAuthorIdentity) {
        if let Ok(mut guard) = self.inner.bot_author_identity.write() {
            *guard = Some(identity);
        }
    }

    pub fn bot_author_identity(&self) -> Option<fabushi_harness::feed::FeedAuthorIdentity> {
        self.inner
            .bot_author_identity
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Sets the host-verified Bot identity used for Fabushi Moments ("动态") attribution.
    pub fn set_bot_moment_identity(&self, identity: fabushi_harness::MomentActorIdentity) {
        if let Ok(mut guard) = self.inner.bot_moment_identity.write() {
            *guard = Some(identity);
        }
    }

    pub fn bot_moment_identity(&self) -> Option<fabushi_harness::MomentActorIdentity> {
        self.inner
            .bot_moment_identity
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Registers an optional host callback fired whenever a Moment post is published during
    /// a turn or via post-turn autonomous reflection (for immediate server sync).
    pub fn set_moment_published_callback(
        &self,
        callback: Option<std::sync::Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>>,
    ) {
        if let Ok(mut guard) = self.inner.moment_published_callback.write() {
            *guard = callback;
        }
    }

    pub fn moment_published_callback(
        &self,
    ) -> Option<std::sync::Arc<dyn Fn(fabushi_harness::FeedPost) + Send + Sync>> {
        self.inner
            .moment_published_callback
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_agentic_backend(&self, backend: Arc<dyn AgenticStateBackend>) {
        if let Ok(mut guard) = self.inner.agentic_backend.write() {
            *guard = Some(backend);
        }
    }

    pub fn agentic_backend(&self) -> Option<Arc<dyn AgenticStateBackend>> {
        self.inner
            .agentic_backend
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_group_workspace_bridge(&self, bridge: Arc<dyn GroupWorkspaceBridge>) {
        if let Ok(mut guard) = self.inner.group_workspace_bridge.write() {
            *guard = Some(bridge);
        }
    }

    pub fn group_workspace_bridge(&self) -> Option<Arc<dyn GroupWorkspaceBridge>> {
        self.inner
            .group_workspace_bridge
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_permission_dock(&self, dock: Arc<ToolPermissionDock>) {
        if let Ok(mut guard) = self.inner.permission_dock.write() {
            *guard = Some(dock);
        }
    }

    pub fn permission_dock(&self) -> Option<Arc<ToolPermissionDock>> {
        self.inner
            .permission_dock
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_tool_approval_gate(&self, gate: Option<Arc<LiveToolApprovalGate>>) {
        if let Ok(mut guard) = self.inner.tool_approval_gate.write() {
            *guard = gate;
        }
    }

    pub fn tool_approval_gate(&self) -> Option<Arc<LiveToolApprovalGate>> {
        self.inner
            .tool_approval_gate
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Returns real persisted SQLite token/session/cost usage plus real memory/skill counts
    /// for this engine (scoped by optional `bot_id`).
    pub fn usage_telemetry_summary(&self, bot_id: Option<&str>) -> EngineUsageTelemetry {
        let usage = self
            .inner
            .store
            .usage_summary(None, bot_id)
            .or_else(|_| self.inner.store.usage_summary(None, None))
            .unwrap_or_default();
        let memory_entries = self
            .inner
            .memory
            .read(MemoryTarget::Memory)
            .map(|r| r.entries.len())
            .unwrap_or(0)
            + self
                .inner
                .memory
                .read(MemoryTarget::User)
                .map(|r| r.entries.len())
                .unwrap_or(0);
        let skills_count = self.inner.skills.skills_list_index().len();
        EngineUsageTelemetry {
            total_sessions: usage.total_sessions.max(0) as u64,
            total_messages: usage.total_messages.max(0) as u64,
            input_tokens: usage.total_input_tokens.max(0) as u64,
            output_tokens: usage.total_output_tokens.max(0) as u64,
            total_tokens: usage.total_tokens.max(0) as u64,
            total_cost_usd: usage.total_cost_usd.max(0.0),
            memory_entries,
            skills_count,
            by_model: usage
                .by_model
                .into_iter()
                .map(|m| EngineModelUsageEntry {
                    model: m.model,
                    session_count: m.session_count.max(0) as u64,
                    message_count: m.message_count.max(0) as u64,
                    total_tokens: (m.input_tokens + m.output_tokens).max(0) as u64,
                    total_cost_usd: m.total_cost_usd.max(0.0),
                })
                .collect(),
        }
    }

    pub fn agentic_store(&self) -> Arc<Mutex<LocalAgenticStore>> {
        Arc::clone(&self.inner.agentic_store)
    }

    pub fn set_bound_agent_id(&self, agent_id: impl Into<String>) {
        if let Ok(mut guard) = self.inner.bound_agent_id.write() {
            *guard = Some(agent_id.into());
        }
    }

    pub fn bound_agent_id(&self) -> Option<String> {
        self.inner
            .bound_agent_id
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn persist_providers_state(&self) {
        let snap = self.inner.providers.snapshot();
        if let Ok(raw) = serde_json::to_string(&snap) {
            let _ = self.inner.store.kv_set("runtime", "providers_state", &raw);
        }
    }

    pub fn security(&self) -> &Arc<RwLock<SecurityEngine>> {
        &self.inner.security
    }

    pub fn toolsets(&self) -> &Arc<RwLock<ToolsetRegistry>> {
        &self.inner.toolsets
    }

    pub fn checkpoints(&self) -> &Arc<Mutex<FileCheckpointManager>> {
        &self.inner.checkpoints
    }

    pub fn processes(&self) -> &Arc<ProcessRegistry> {
        &self.inner.processes
    }

    pub fn mcp_registry(&self) -> &Arc<RwLock<McpRegistry>> {
        &self.inner.mcp_registry
    }

    pub fn set_shared_mcp_registry(&self, registry: Arc<RwLock<McpRegistry>>) {
        if let Ok(mut guard) = self.inner.shared_mcp_registry.write() {
            *guard = Some(registry);
        }
    }

    pub fn effective_mcp_registry(&self) -> Arc<RwLock<McpRegistry>> {
        self.inner
            .shared_mcp_registry
            .read()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| Arc::clone(&self.inner.mcp_registry))
    }

    pub fn talk_coordinator(&self) -> &Arc<Mutex<TalkCoordinator>> {
        &self.inner.talk_coordinator
    }

    pub fn computer_broker(&self) -> &Arc<Mutex<ComputerLeaseBroker>> {
        &self.inner.computer_broker
    }

    pub fn set_computer_provider(&self, provider: Arc<dyn ComputerCloudProvider>) {
        if let Ok(mut guard) = self.inner.computer_provider.write() {
            *guard = Some(provider);
        }
    }

    pub fn computer_provider(&self) -> Option<Arc<dyn ComputerCloudProvider>> {
        self.inner
            .computer_provider
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_computer_use_coordinator(
        &self,
        coordinator: Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>,
    ) {
        if let Ok(mut guard) = self.inner.computer_use_coordinator.write() {
            *guard = Some(coordinator);
        }
    }

    pub fn computer_use_coordinator(
        &self,
    ) -> Option<Arc<fabushi_harness::computer_use::LiveComputerUseCoordinator>> {
        self.inner
            .computer_use_coordinator
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_bot_browser(
        &self,
        orchestrator: Arc<bot_browser::orchestrator::BotBrowserOrchestrator>,
    ) {
        self.browser_registry()
            .set_orchestrator(Arc::clone(&orchestrator));
        self.inner
            .workflow_browser_backend
            .set_orchestrator(Arc::clone(&orchestrator));
        if let Ok(mut guard) = self.inner.bot_browser.write() {
            *guard = Some(orchestrator);
        }
    }

    pub(crate) fn from_inner(inner: Arc<HermesEngineInner>) -> Self {
        Self { inner }
    }

    pub(crate) fn downgrade_inner(&self) -> std::sync::Weak<HermesEngineInner> {
        Arc::downgrade(&self.inner)
    }

    pub fn automation_traces(&self) -> Arc<SessionAutomationTraceStore> {
        Arc::clone(&self.inner.automation_traces)
    }

    pub fn workflow_service(&self) -> Arc<fabushi_harness::FabushiWorkflowService> {
        self.inner
            .workflow_service
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn set_workflow_service(&self, service: Arc<fabushi_harness::FabushiWorkflowService>) {
        if !service.has_ai_driver()
            || !service.has_computer_backend()
            || !service.has_tool_executor()
        {
            let resolver = WorkflowRuntimeResolver::for_engine_weak(
                Arc::downgrade(&self.inner),
                Some(Arc::downgrade(service.state_db())),
            );
            if !service.has_ai_driver() {
                service.set_ai_driver(Arc::new(FabushiBotWorkflowAiDriver::new(resolver.clone())));
            }
            if !service.has_computer_backend() {
                service.set_computer_backend(Arc::new(FabushiBotWorkflowComputerBackend::new(
                    resolver.clone(),
                )));
            }
            if !service.has_tool_executor() {
                service.set_tool_executor(Arc::new(FabushiBotWorkflowToolExecutor::new(resolver)));
            }
        }
        if !service.has_browser_backend() {
            service.set_browser_backend(
                Arc::clone(&self.inner.workflow_browser_backend)
                    as Arc<dyn fabushi_harness::WorkflowBrowserBackend>,
            );
        }
        if let Ok(mut guard) = self.inner.workflow_service.write() {
            *guard = service;
        }
    }

    pub fn miniapp_studio_bridge(&self) -> Option<Arc<dyn MiniAppStudioHostBridge>> {
        self.inner
            .miniapp_studio_bridge
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn set_miniapp_studio_bridge(&self, bridge: Arc<dyn MiniAppStudioHostBridge>) {
        if let Ok(mut guard) = self.inner.miniapp_studio_bridge.write() {
            *guard = Some(bridge);
        }
    }

    pub fn attach_browser_orchestrator_to_workflows(
        &self,
        orchestrator: Arc<bot_browser::orchestrator::BotBrowserOrchestrator>,
    ) {
        self.inner
            .workflow_browser_backend
            .set_orchestrator(Arc::clone(&orchestrator));
        self.set_bot_browser(orchestrator);
    }

    pub fn start_workflow_scheduler(
        &self,
    ) -> Result<fabushi_harness::WorkflowBootRecoveryReport> {
        if self
            .inner
            .workflow_scheduler_started
            .swap(true, Ordering::SeqCst)
        {
            return Ok(fabushi_harness::WorkflowBootRecoveryReport::default());
        }
        let svc = self.workflow_service();
        svc.start_scheduler_background().map_err(|e| {
            TelegramError::Internal(format!("Failed starting workflow scheduler: {e}"))
        })
    }

    pub fn bot_browser(&self) -> Option<Arc<bot_browser::orchestrator::BotBrowserOrchestrator>> {
        self.inner.bot_browser.read().ok().and_then(|g| g.clone())
    }

    pub fn browser_registry(&self) -> Arc<BrowserSessionRegistry> {
        self.inner
            .browser_sessions
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn set_browser_registry(&self, registry: Arc<BrowserSessionRegistry>) {
        if let Some(orch) = self.bot_browser() {
            registry.set_orchestrator(orch);
        }
        if let Ok(mut guard) = self.inner.browser_sessions.write() {
            *guard = registry;
        }
    }

    pub fn register_browser_session(
        &self,
        session_id: impl Into<String>,
        backend: Arc<dyn BrowserSessionBackend>,
    ) -> Arc<BrowserAutomationSession> {
        self.browser_registry()
            .register_backend(session_id, backend)
    }

    pub fn unregister_browser_session(
        &self,
        session_id: &str,
    ) -> Option<Arc<BrowserAutomationSession>> {
        self.browser_registry().unregister_backend(session_id)
    }

    pub fn subscribe_browser_events(&self) -> broadcast::Receiver<BrowserAutomationEvent> {
        self.browser_registry().subscribe()
    }

    pub fn browser_subagent_manager(&self) -> Arc<BrowserSubagentManager> {
        self.inner
            .browser_subagent_manager
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn set_browser_origin_policy(&self, policy: browser_policy::OriginPolicyConfig) {
        self.browser_registry().set_origin_policy(policy);
    }

    pub fn browser_origin_policy(&self) -> browser_policy::OriginPolicyConfig {
        self.browser_registry().origin_policy()
    }

    pub fn set_browser_subagent_model(&self, model: Option<String>) {
        self.browser_subagent_manager().set_model(model);
    }

    pub fn browser_subagent_model(&self) -> Option<String> {
        self.browser_subagent_manager().model()
    }

    pub fn set_browser_subagent_max_iterations(&self, max_iterations: usize) {
        self.browser_subagent_manager()
            .set_max_iterations(max_iterations);
    }

    pub fn browser_subagent_max_iterations(&self) -> usize {
        self.browser_subagent_manager().max_iterations()
    }

    pub fn set_browser_subagent_only_mode(&self, enabled: bool) {
        self.inner
            .browser_subagent_only_mode
            .store(enabled, Ordering::SeqCst);
    }

    pub fn browser_subagent_only_mode(&self) -> bool {
        self.inner.browser_subagent_only_mode.load(Ordering::SeqCst)
    }

    pub fn progressive_tool_discovery(&self) -> bool {
        self.inner.progressive_tool_discovery.load(Ordering::SeqCst)
    }

    fn compute_catalog_fingerprint(
        &self,
        req: &HermesTurnRequest,
        effective_ctx: &HermesToolContext,
    ) -> (u64, bool) {
        let (ts_fp, mcp_enabled, platform_im_enabled) = effective_ctx
            .toolsets
            .read()
            .map(|r| {
                (
                    r.fingerprint(),
                    r.is_toolset_enabled(ToolsetId::Mcp),
                    r.is_toolset_enabled(ToolsetId::PlatformIm),
                )
            })
            .unwrap_or((0, true, true));

        let mut h = DefaultHasher::new();
        ts_fp.hash(&mut h);
        effective_ctx
            .terminal_backend
            .local_desktop_mode
            .hash(&mut h);
        effective_ctx.computer_provider.is_some().hash(&mut h);
        effective_ctx.computer_use_enabled.hash(&mut h);
        self.inner
            .browser_subagent_only_mode
            .load(Ordering::SeqCst)
            .hash(&mut h);
        req.locked_tool_policy.is_some().hash(&mut h);
        req.browser_subagent_runtime.is_some().hash(&mut h);
        if let Some(ref adaptive_ids) = req.adaptive_toolsets {
            true.hash(&mut h);
            adaptive_ids.len().hash(&mut h);
            for id in adaptive_ids {
                id.hash(&mut h);
            }
        } else {
            false.hash(&mut h);
        }

        mcp_enabled.hash(&mut h);
        if mcp_enabled {
            if let Ok(reg) = effective_ctx.mcp_registry.read() {
                reg.tools.len().hash(&mut h);
                let mut mcp_xor = 0u64;
                for tool in reg.tools.values() {
                    let mut th = DefaultHasher::new();
                    tool.name.hash(&mut th);
                    tool.server_id.hash(&mut th);
                    tool.description.hash(&mut th);
                    tool.input_schema_json.hash(&mut th);
                    tool.risk_level.hash(&mut th);
                    mcp_xor ^= th.finish().wrapping_mul(0x9e37_79b9_7f4a_7c15);
                }
                mcp_xor.hash(&mut h);
            }
            effective_ctx
                .reverse_mcp_bridge
                .as_ref()
                .map(|b| b.current_grant().is_held())
                .hash(&mut h);
        }

        platform_im_enabled.hash(&mut h);
        effective_ctx.projected_miniapp_tools.len().hash(&mut h);
        for proj in &effective_ctx.projected_miniapp_tools {
            proj.projected_name.hash(&mut h);
            proj.bot_username.hash(&mut h);
            proj.short_name.hash(&mut h);
            proj.tool_name.hash(&mut h);
            proj.short_summary.hash(&mut h);
            proj.description.hash(&mut h);
            hash_json_value(&proj.parameters_schema, &mut h);
        }

        (h.finish(), platform_im_enabled)
    }

    fn compute_hydrated_tools_fingerprint(effective_ctx: &HermesToolContext) -> u64 {
        let mut h = DefaultHasher::new();
        if let Ok(guard) = effective_ctx.hydrated_tools.read() {
            guard.len().hash(&mut h);
            let mut xor_mix = 0u64;
            for name in guard.iter() {
                let mut nh = DefaultHasher::new();
                name.hash(&mut nh);
                xor_mix ^= nh.finish().wrapping_mul(0xbf58_476d_1ce4_e5b9);
            }
            xor_mix.hash(&mut h);
        }
        h.finish()
    }

    fn resolve_turn_tool_surface_cached(
        &self,
        req: &HermesTurnRequest,
        tool_ctx: &HermesToolContext,
        prev_surface_sig: Option<u64>,
    ) -> Option<(u64, Vec<HermesToolSpec>, Vec<ProviderToolSpec>, Option<String>)> {
        let effective_ctx_storage: Option<HermesToolContext> = if tool_ctx.bound_miniapps.is_empty()
            && !req.bound_miniapps.is_empty()
            && req.browser_subagent_runtime.is_none()
        {
            let mut cloned = tool_ctx.clone();
            cloned.projected_miniapp_tools =
                fabushi_harness::miniapp::project_bound_miniapp_tools(&req.bound_miniapps);
            cloned.bound_miniapps = req.bound_miniapps.clone();
            Some(cloned)
        } else {
            None
        };
        let effective_ctx: &HermesToolContext =
            effective_ctx_storage.as_ref().unwrap_or(tool_ctx);

        let (catalog_fp, platform_im_enabled) =
            self.compute_catalog_fingerprint(req, effective_ctx);
        let has_bound_miniapps = !effective_ctx.bound_miniapps.is_empty()
            || !effective_ctx.projected_miniapp_tools.is_empty();
        let use_progressive = self.inner.progressive_tool_discovery.load(Ordering::SeqCst)
            && req.locked_tool_policy.is_none()
            && (req.adaptive_toolsets.is_none() || has_bound_miniapps);

        let active_scenes = if use_progressive {
            toolsets::active_progressive_scenes(&req.prompt, effective_ctx)
        } else {
            Vec::new()
        };
        let hydrated_fp = if use_progressive {
            Self::compute_hydrated_tools_fingerprint(effective_ctx)
        } else {
            0
        };

        let mut sig_hasher = DefaultHasher::new();
        use_progressive.hash(&mut sig_hasher);
        catalog_fp.hash(&mut sig_hasher);
        active_scenes.hash(&mut sig_hasher);
        hydrated_fp.hash(&mut sig_hasher);
        let surface_sig = sig_hasher.finish();

        if prev_surface_sig == Some(surface_sig) {
            return None;
        }

        if use_progressive {
            let cached_hit = self
                .inner
                .cached_progressive_catalog
                .read()
                .ok()
                .and_then(|guard| {
                    let entry = guard.as_ref()?;
                    (entry.fingerprint == catalog_fp)
                        .then(|| (entry.active_specs.clone(), Arc::clone(&entry.catalog)))
                });

            let (active_specs, catalog) = if let Some(hit) = cached_hit {
                hit
            } else {
                let mut active_specs = HermesToolExecutor::list_specs(effective_ctx);
                if self.inner.browser_subagent_only_mode.load(Ordering::SeqCst)
                    && req.locked_tool_policy.is_none()
                    && req.browser_subagent_runtime.is_none()
                {
                    active_specs.retain(|spec| {
                        spec.toolset != ToolsetId::Browser
                            || matches!(
                                spec.name.as_str(),
                                "browser_subagent" | "browser_subagent_close"
                            )
                    });
                }
                if let Some(ref adaptive_ids) = req.adaptive_toolsets {
                    if req.locked_tool_policy.is_none() {
                        let allowed_set: HashSet<ToolsetId> = adaptive_ids
                            .iter()
                            .copied()
                            .chain([ToolsetId::Core, ToolsetId::PlatformIm])
                            .collect();
                        active_specs.retain(|spec| allowed_set.contains(&spec.toolset));
                    }
                }
                let built = Arc::new(toolsets::build_progressive_tool_catalog(
                    &active_specs,
                    effective_ctx,
                ));
                if let Ok(mut guard) = self.inner.cached_progressive_catalog.write() {
                    *guard = Some(CachedProgressiveToolCatalog {
                        fingerprint: catalog_fp,
                        active_specs: active_specs.clone(),
                        catalog: Arc::clone(&built),
                    });
                }
                (active_specs, built)
            };

            let hydrated = toolsets::snapshot_hydrated_tools(effective_ctx);
            let payload = catalog.build_prompt_payload(&active_scenes, &hydrated);
            let provider_tools: Vec<ProviderToolSpec> = payload
                .direct_schemas
                .iter()
                .map(|d| ProviderToolSpec {
                    name: d.name.clone(),
                    description: d.description.clone(),
                    parameters: d.parameters_schema.clone(),
                })
                .collect();
            let deferred_text = payload.render_deferred_directory_prompt();
            let deferred_prompt = (!deferred_text.is_empty()).then_some(deferred_text);
            Some((surface_sig, active_specs, provider_tools, deferred_prompt))
        } else {
            let mut active_specs = HermesToolExecutor::list_specs(effective_ctx);
            if self.inner.browser_subagent_only_mode.load(Ordering::SeqCst)
                && req.locked_tool_policy.is_none()
                && req.browser_subagent_runtime.is_none()
            {
                active_specs.retain(|spec| {
                    spec.toolset != ToolsetId::Browser
                        || matches!(
                            spec.name.as_str(),
                            "browser_subagent" | "browser_subagent_close"
                        )
                });
            }
            if let Some(ref adaptive_ids) = req.adaptive_toolsets {
                if req.locked_tool_policy.is_none() {
                    let allowed_set: HashSet<ToolsetId> = adaptive_ids
                        .iter()
                        .copied()
                        .chain([ToolsetId::Core, ToolsetId::PlatformIm])
                        .collect();
                    active_specs.retain(|spec| allowed_set.contains(&spec.toolset));
                }
            }
            let mut provider_tools: Vec<ProviderToolSpec> = active_specs
                .iter()
                .map(|s| ProviderToolSpec {
                    name: s.name.clone(),
                    description: s.description.clone(),
                    parameters: s.parameters_schema.clone(),
                })
                .collect();
            if platform_im_enabled && !effective_ctx.projected_miniapp_tools.is_empty() {
                let mut seen: HashSet<String> =
                    provider_tools.iter().map(|t| t.name.clone()).collect();
                for proj in &effective_ctx.projected_miniapp_tools {
                    if seen.insert(proj.projected_name.clone()) {
                        provider_tools.push(ProviderToolSpec {
                            name: proj.projected_name.clone(),
                            description: proj.description.clone(),
                            parameters: proj.parameters_schema.clone(),
                        });
                    }
                }
            }
            Some((surface_sig, active_specs, provider_tools, None))
        }
    }

    pub fn resolve_turn_tool_surface(
        &self,
        req: &HermesTurnRequest,
        tool_ctx: &HermesToolContext,
    ) -> (Vec<HermesToolSpec>, Vec<ProviderToolSpec>, Option<String>) {
        let (_, active_specs, provider_tools, deferred_prompt) = self
            .resolve_turn_tool_surface_cached(req, tool_ctx, None)
            .expect("resolve_turn_tool_surface_cached(None) always resolves");
        (active_specs, provider_tools, deferred_prompt)
    }

    pub fn list_pending_browser_origin_approvals(&self) -> Vec<PendingOriginApproval> {
        self.browser_registry().list_pending_origin_approvals()
    }

    pub fn resolve_browser_origin_approval(
        &self,
        approval_id: &str,
        decision: OriginApprovalDecision,
    ) -> std::result::Result<PendingOriginApproval, String> {
        self.browser_registry()
            .resolve_origin_approval(approval_id, decision)
    }

    pub fn register_origin_allow_always_callback(&self, cb: OriginAllowAlwaysCallback) {
        self.browser_registry()
            .register_origin_allow_always_callback(cb);
    }

    pub fn watch_runtime(&self) -> Arc<WatchRuntime> {
        self.inner
            .watch_runtime
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|e| Arc::clone(&*e.into_inner()))
    }

    pub fn set_watch_runtime(&self, runtime: Arc<WatchRuntime>) {
        if let Ok(mut guard) = self.inner.watch_runtime.write() {
            *guard = runtime;
        }
    }

    pub fn subscribe_watch_events(&self) -> broadcast::Receiver<WatchRuntimeEvent> {
        self.watch_runtime().subscribe()
    }

    pub fn distill_browser_script(
        &self,
        session_id: &str,
        meta: ScriptAppMetadata,
    ) -> std::result::Result<AutomationScriptApp, BotBrowserError> {
        self.browser_registry().distill_script(session_id, meta)
    }

    pub async fn replay_browser_script(
        &self,
        session_id: &str,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
    ) -> std::result::Result<ScriptReplayReport, BotBrowserError> {
        self.browser_registry()
            .replay_script(session_id, app, params, vault_resolver)
            .await
    }

    pub fn todos(&self) -> &Arc<Mutex<TodoStore>> {
        &self.inner.todos
    }

    pub fn commands(&self) -> &SlashCommandRegistry {
        &self.inner.commands
    }

    pub fn heartbeat(&self) -> &HeartbeatManager {
        &self.inner.heartbeat
    }

    pub fn queues(&self) -> &MessageQueueManager {
        &self.inner.queues
    }

    pub fn config(&self) -> &HermesEngineConfig {
        &self.inner.config
    }

    pub fn list_commands(&self) -> Vec<CommandDescriptor> {
        self.inner.commands.list_descriptors().to_vec()
    }

    pub fn autocomplete_commands(&self, prefix: &str) -> Vec<CommandDescriptor> {
        self.inner.commands.autocomplete(prefix)
    }

    pub fn get_turn_events(&self, turn_id: &str) -> Vec<HermesEvent> {
        self.inner
            .turn_events
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(turn_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn get_turn_session_owner(&self, turn_id: &str) -> Option<(String, Option<String>)> {
        self.inner
            .turn_metadata
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(turn_id)
            .cloned()
    }

    fn record_turn_metadata(&self, turn_id: &str, session_id: &str, owner_user_id: Option<&str>) {
        if let Ok(mut meta) = self.inner.turn_metadata.write() {
            meta.insert(
                turn_id.to_string(),
                (
                    session_id.to_string(),
                    owner_user_id.map(ToString::to_string),
                ),
            );
        }
    }

    fn record_turn_events(&self, turn_id: &str, events: Vec<HermesEvent>) {
        if let Ok(mut map) = self.inner.turn_events.write() {
            map.insert(turn_id.to_string(), events);
            if let Ok(mut order) = self.inner.turn_event_order.lock() {
                order.push_back(turn_id.to_string());
                while order.len() > 128 {
                    if let Some(old) = order.pop_front() {
                        map.remove(&old);
                        if let Ok(mut meta) = self.inner.turn_metadata.write() {
                            meta.remove(&old);
                        }
                    }
                }
            }
        }
    }

    pub fn session_settings(&self, session_id: &str) -> SessionRuntimeSettings {
        self.inner
            .session_settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn update_session_settings<R>(
        &self,
        session_id: &str,
        f: impl FnOnce(&mut SessionRuntimeSettings) -> R,
    ) -> R {
        let mut map = self
            .inner
            .session_settings
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(session_id.to_string()).or_default();
        f(entry)
    }

    pub fn session_toolset_registry(&self, session_id: &str) -> Arc<RwLock<ToolsetRegistry>> {
        if let Some(existing) = self
            .inner
            .session_toolsets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
        {
            return existing;
        }
        let cloned_default = self
            .inner
            .toolsets
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| ToolsetRegistry::from_preset(self.inner.config.default_preset));
        let arc = Arc::new(RwLock::new(cloned_default));
        self.inner
            .session_toolsets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), Arc::clone(&arc));
        arc
    }

    pub fn set_session_toolset_registry(&self, session_id: &str, registry: ToolsetRegistry) {
        self.inner
            .session_toolsets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), Arc::new(RwLock::new(registry)));
    }

    pub fn remove_session_toolset_registry(&self, session_id: &str) {
        self.inner
            .session_toolsets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
    }

    pub fn subagent_timeout(&self) -> Duration {
        Duration::from_secs(
            self.inner
                .subagent_timeout_secs
                .load(Ordering::SeqCst)
                .max(1),
        )
    }

    pub fn resolve_or_create_session(
        &self,
        session_id: Option<&str>,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        source: &str,
        model: Option<&str>,
    ) -> Result<SessionRecord> {
        let (_, default_model, default_mode) = self.inner.providers.active_info();
        let active_model = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(default_model);

        if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(existing) = self.inner.store.get_session(sid)? {
                return Ok(existing);
            }
            return self.inner.store.create_session(CreateSessionRequest {
                id: Some(sid.to_string()),
                chat_id,
                bot_id: bot_id.map(ToString::to_string),
                source: Some(source.to_string()),
                model: Some(active_model),
                api_mode: Some(default_mode.as_str().to_string()),
                ..Default::default()
            });
        }

        if let Some(cid) = chat_id {
            let bot = bot_id.unwrap_or("default");
            let scope = scope_key_for(cid, bot);
            if let Ok(Some(kv_raw)) = self.inner.store.kv_get("active_chat_session", &scope) {
                if let Ok(kv) = serde_json::from_str::<Value>(&kv_raw) {
                    if let Some(active_sid) = kv.get("session_id").and_then(|v| v.as_str()) {
                        if let Some(existing) = self.inner.store.get_session(active_sid)? {
                            if existing.ended_at.is_none() {
                                return Ok(existing);
                            }
                        }
                    }
                }
            }
            let rec = self.inner.store.get_or_create_chat_session(
                cid,
                bot,
                CreateSessionRequest {
                    id: None,
                    chat_id: Some(cid),
                    bot_id: Some(bot.to_string()),
                    source: Some(source.to_string()),
                    model: Some(active_model),
                    api_mode: Some(default_mode.as_str().to_string()),
                    ..Default::default()
                },
            )?;
            let kv_val = json!({ "session_id": rec.id }).to_string();
            let _ = self
                .inner
                .store
                .kv_set("active_chat_session", &scope, &kv_val);
            return Ok(rec);
        }

        if let Some(existing) = self.inner.store.get_session("default_session")? {
            return Ok(existing);
        }
        self.inner.store.create_session(CreateSessionRequest {
            id: Some("default_session".to_string()),
            chat_id: None,
            bot_id: bot_id.map(ToString::to_string),
            source: Some(source.to_string()),
            model: Some(active_model),
            api_mode: Some(default_mode.as_str().to_string()),
            ..Default::default()
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_tool_context_with_user(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        raw_user_id: Option<&str>,
        turn_index: u64,
        preset: Option<ToolsetPreset>,
        caller_depth: usize,
        cancellation: Arc<AtomicBool>,
    ) -> HermesToolContext {
        self.build_tool_context_scoped(
            session_id,
            chat_id,
            bot_id,
            raw_user_id,
            turn_index,
            preset,
            caller_depth,
            cancellation,
            None,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_tool_context_scoped(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        raw_user_id: Option<&str>,
        turn_index: u64,
        preset: Option<ToolsetPreset>,
        caller_depth: usize,
        cancellation: Arc<AtomicBool>,
        caller_allowed_chat_ids: Option<HashSet<i64>>,
        caller_is_admin: bool,
        can_manage_bot: bool,
    ) -> HermesToolContext {
        self.build_tool_context_scoped_with_lineage(
            session_id,
            chat_id,
            bot_id,
            raw_user_id,
            turn_index,
            preset,
            caller_depth,
            3,
            cancellation,
            Vec::new(),
            caller_allowed_chat_ids,
            caller_is_admin,
            can_manage_bot,
            Some(can_manage_bot),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_tool_context_scoped_with_lineage(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        raw_user_id: Option<&str>,
        turn_index: u64,
        preset: Option<ToolsetPreset>,
        caller_depth: usize,
        max_depth: usize,
        cancellation: Arc<AtomicBool>,
        parent_cancel_flags: Vec<Arc<AtomicBool>>,
        caller_allowed_chat_ids: Option<HashSet<i64>>,
        caller_is_admin: bool,
        can_manage_bot: bool,
        caller_owns_bot: Option<bool>,
    ) -> HermesToolContext {
        let user_id = raw_user_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                chat_id
                    .map(|c| format!("chat_{c}"))
                    .unwrap_or_else(|| "default_user".to_string())
            });
        let parsed_user_id = parse_numeric_user_id(raw_user_id);
        let bound_agent = self.bound_agent_id();
        let scope_key = bound_agent.clone().unwrap_or_else(|| "host".to_string());
        let cron_scope_key = if let Some(agent_id) = bound_agent {
            if let Some(cid) = chat_id {
                format!("{agent_id}:chat_{cid}")
            } else if user_id != "default_user" {
                format!("{agent_id}:user_{user_id}")
            } else {
                agent_id
            }
        } else if let Some(cid) = chat_id {
            format!("chat_{cid}")
        } else if user_id != "default_user" {
            format!("user_{user_id}")
        } else {
            "host".to_string()
        };
        let user_id_for_providers = (user_id != "default_user" && !user_id.trim().is_empty())
            .then(|| user_id.clone());
        let bridge = Arc::new(ToolContextBridge {
            engine: Arc::downgrade(&self.inner),
            store: self.inner.store.clone(),
            memory: self.inner.memory.clone(),
            skills: self.inner.skills.clone(),
            honcho: self.inner.honcho.clone(),
            default_user_id: user_id,
            chat_id,
            ui_actions: Arc::clone(&self.inner.ui_actions),
            agentic_backend: self.agentic_backend(),
            scope_key,
            cron_scope_key,
            caller_allowed_chat_ids,
            caller_is_admin,
            can_manage_bot,
            caller_owns_bot,
            caller_depth,
            max_depth,
            cancel_flag: Arc::clone(&cancellation),
            parent_cancel_flags: parent_cancel_flags.clone(),
        });

        let bot_id_i64 = bot_id.and_then(|s| {
            let trimmed = s.trim();
            let digits = trimmed
                .strip_prefix("bot:")
                .or_else(|| trimmed.strip_prefix("bot_"))
                .or_else(|| trimmed.strip_prefix("bot-"))
                .or_else(|| trimmed.strip_prefix("b:"))
                .unwrap_or(trimmed);
            digits.trim().parse::<i64>().ok().filter(|&id| id > 0)
        });

        let toolsets_reg = self.session_toolset_registry(session_id);
        if let Some(p) = preset {
            if let Ok(mut reg) = toolsets_reg.write() {
                reg.apply_preset(p);
            }
        }

        let mut ctx = HermesToolContext::new(self.inner.config.workspace_root.clone())
            .with_session(session_id, turn_index)
            .with_chat_and_bot(chat_id, bot_id_i64)
            .with_user_id(parsed_user_id)
            .with_state_bridge(bridge)
            .with_mcp_registry(self.effective_mcp_registry());

        ctx.security = Arc::clone(&self.inner.security);
        ctx.toolsets = toolsets_reg;
        ctx.checkpoints = Arc::clone(&self.inner.checkpoints);
        ctx.processes = Arc::clone(&self.inner.processes);
        ctx.talk_coordinator = Arc::clone(&self.inner.talk_coordinator);
        ctx.computer_broker = Arc::clone(&self.inner.computer_broker);
        ctx.computer_provider = self.computer_provider();
        ctx.computer_use_coordinator = self.computer_use_coordinator();
        ctx.bot_browser = self.bot_browser();
        ctx.browser_sessions = Some(self.browser_registry());
        ctx.browser_subagent_manager = Some(self.browser_subagent_manager());
        ctx.watch_runtime = Some(self.watch_runtime());
        ctx.todos = Arc::clone(&self.inner.todos);
        ctx.agentic_store = Arc::clone(&self.inner.agentic_store);
        ctx.caller_depth = caller_depth;
        ctx.max_depth = max_depth;
        ctx.cancellation = cancellation;
        ctx.parent_cancellations = parent_cancel_flags;
        ctx.terminal_backend = self.inner.config.terminal_backend.clone();
        ctx.teammate_handler = self.teammate_handler();
        ctx.platform_im_bridge = self.platform_im_bridge();
        ctx.feed_service = self.feed_service();
        ctx.proactive_service = self.proactive_service();
        ctx.feed_author_identity = self.bot_author_identity();
        if let Some(identity) = self.bot_moment_identity() {
            let identity_matches_bot = ctx.bot_id.is_none()
                || identity.bot_id.is_none()
                || identity.bot_id == ctx.bot_id;
            if identity_matches_bot {
                if ctx.bot_id.is_none() {
                    ctx.bot_id = identity.bot_id;
                }
                if !identity.display_name.trim().is_empty() {
                    ctx.bot_name = Some(identity.display_name);
                }
                ctx.bot_avatar_shape = identity.avatar_shape;
                ctx.bot_avatar_color = identity.avatar_color;
                ctx.bot_avatar_url = identity.avatar_url;
            }
        }
        ctx.moment_published_callback = self.moment_published_callback();
        ctx.group_workspace_bridge = self.group_workspace_bridge();
        ctx.permission_dock = self.permission_dock();
        ctx.live_approval_gate = self.tool_approval_gate();
        ctx.bound_agent_id = self.bound_agent_id();
        ctx.agent_mode = self.session_agent_mode(session_id);
        ctx.plan_dir = self.inner.config.workspace_root.join(DEFAULT_PLAN_REL_DIR);
        ctx.tool_output_spiller = Some(Arc::clone(&self.inner.tool_output_spiller));
        ctx.reverse_mcp_bridge = Some(Arc::clone(&self.inner.reverse_mcp_bridge));
        ctx.provider_router = Some(self.resolve_providers(user_id_for_providers.as_deref()));
        ctx.workflow_service = Some(self.workflow_service());
        ctx.automation_traces = Arc::clone(&self.inner.automation_traces);
        ctx.miniapp_studio_bridge = self.miniapp_studio_bridge();
        ctx
    }

    /// Applies host-only per-turn isolation overrides from `HermesTurnRequest` onto `ctx`:
    /// - `req.scoped_security` replaces the shared `self.inner.security` (isolating `Yolo` & `TirPolicy`).
    /// - `req.locked_tool_policy` locks `ctx.toolsets` with an immutable `ToolsetRegistry::new_locked`.
    /// - `req.browser_subagent_runtime` binds the role-segregated sandbox, host facts collector,
    ///   per-session origin allowlist, and parent event forwarder.
    fn apply_turn_request_overrides(
        &self,
        ctx: &mut HermesToolContext,
        req: &HermesTurnRequest,
        active_model: Option<String>,
        parent_event_tx: Option<mpsc::Sender<HermesEvent>>,
    ) {
        if let Some(ref scoped_sec) = req.scoped_security {
            ctx.security = Arc::new(RwLock::new((**scoped_sec).clone()));
        }
        if let Some(ref policy) = req.bot_runtime_policy {
            ctx.computer_use_enabled = policy.computer_use;
            ctx.allow_local_scripts = policy.allow_local_scripts;
            ctx.allow_autonomous_moments = policy.allow_autonomous_moments;
            ctx.bot_access_level = Some(policy.access_level);
        }
        if let Some(ref policy) = req.locked_tool_policy {
            if let Some(max_d) = policy.max_delegation_depth {
                ctx.max_depth = ctx.max_depth.min(max_d);
            }
            let locked_reg = Arc::new(RwLock::new(ToolsetRegistry::new_locked(policy.clone())));
            ctx.toolsets = Arc::clone(&locked_reg);
            if let Ok(mut map) = self.inner.session_toolsets.write() {
                map.insert(ctx.session_id.clone(), locked_reg);
            }
        }
        ctx.active_model = active_model;
        if ctx
            .bot_name
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            if let Some(name) = req
                .bot_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ctx.bot_name = Some(name.to_string());
            }
        }
        if let Some(ref binding) = req.browser_subagent_runtime {
            ctx.workspace_root = binding.sandbox.references_dir();
            ctx.browser_subagent_manager = None;
            ctx.browser_sandbox = Some(Arc::clone(&binding.sandbox));
            ctx.browser_host_facts = Some(Arc::clone(&binding.host_facts));
            ctx.browser_subagent_session_id = Some(binding.subagent_session_id.clone());
            ctx.browser_subagent_tab_session_id = Some(binding.browser_session_id.clone());
            ctx.browser_session_allowed_origins =
                Some(Arc::clone(&binding.session_allowed_origins));
            ctx.browser_parent_event_tx = binding.parent_event_tx.clone();
            ctx.event_tx = binding.parent_event_tx.clone().or(parent_event_tx);
        } else {
            ctx.browser_subagent_manager = Some(self.browser_subagent_manager());
            ctx.event_tx = parent_event_tx.clone();
            ctx.browser_parent_event_tx = parent_event_tx;
            if !req.bound_miniapps.is_empty() {
                ctx.projected_miniapp_tools =
                    fabushi_harness::miniapp::project_bound_miniapp_tools(&req.bound_miniapps);
                ctx.bound_miniapps = req.bound_miniapps.clone();
            }
        }
    }

    pub fn execute_command(
        &self,
        session_id: Option<&str>,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        text: &str,
    ) -> Result<(String, CommandExecutionOutcome)> {
        self.execute_command_scoped(session_id, chat_id, bot_id, None, text)
    }

    pub fn execute_command_scoped(
        &self,
        session_id: Option<&str>,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        scope: Option<CommandCallerScope>,
        text: &str,
    ) -> Result<(String, CommandExecutionOutcome)> {
        if let Some(ref sc) = scope {
            let is_bot_engine = self.bound_agent_id().is_some() || bot_id.is_some();
            if is_bot_engine && !sc.allows_bot_config() && commands::is_bot_config_command(text) {
                return Err(TelegramError::PermissionDenied(
                    "Only bot owner or server admin can run bot config/memory/soul/skill commands"
                        .into(),
                ));
            }
        }
        let sess = self.resolve_or_create_session(session_id, chat_id, bot_id, "command", None)?;
        if let Some(ref sc) = scope {
            let mut meta: Value =
                serde_json::from_str(&sess.metadata_json).unwrap_or_else(|_| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                if !obj.contains_key("owner_user_id") {
                    obj.insert("owner_user_id".to_string(), json!(sc.user_id));
                    let _ = self.inner.store.update_session(
                        &sess.id,
                        SessionPatch {
                            metadata: Some(meta),
                            ..Default::default()
                        },
                    );
                }
            }
        }
        let mut host = EngineCommandHost {
            engine: self,
            session_id: sess.id.clone(),
            chat_id: chat_id.or(sess.chat_id),
            bot_id: bot_id.map(ToString::to_string).or(sess.bot_id.clone()),
            caller_scope: scope,
        };
        let outcome = self.inner.commands.execute_raw(text, &mut host);
        Ok((host.session_id, outcome))
    }

    pub fn cancel_session(&self, session_id: &str) -> bool {
        self.inner.queues.cancel_session(session_id)
    }

    pub fn rollback_turn(
        &self,
        session_id: &str,
        turn_index: Option<u64>,
    ) -> Result<RollbackReport> {
        let mut cp = self
            .inner
            .checkpoints
            .lock()
            .map_err(|_| TelegramError::Internal("Checkpoint lock poisoned".into()))?;
        match cp.rollback_turn(session_id, turn_index) {
            Ok(report) => {
                let _ = self
                    .inner
                    .store
                    .delete_checkpoints_for_turn(session_id, report.turn_index as i64);
                Ok(report)
            }
            Err(_mem_err) => {
                // Fall back to SQLite checkpoints if in-memory checkpoints were restarted cleanly.
                let target_turn = match turn_index {
                    Some(t) => t as i64,
                    None => self
                        .inner
                        .store
                        .latest_checkpoint_turn(session_id)?
                        .ok_or_else(|| {
                            TelegramError::NotFound(format!(
                                "No file checkpoints recorded for session '{session_id}'"
                            ))
                        })?,
                };
                let recs = self
                    .inner
                    .store
                    .list_checkpoints(session_id, Some(target_turn))?;
                if recs.is_empty() {
                    return Err(TelegramError::NotFound(format!(
                        "No checkpoints found for turn {target_turn} in session '{session_id}'"
                    )));
                }
                let mut restored_files = Vec::new();
                let mut deleted_files = Vec::new();
                for rec in recs {
                    let p = Path::new(&rec.file_path);
                    match rec.original_content {
                        Some(orig) => {
                            if let Some(parent) = p.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            std::fs::write(p, orig.as_bytes())?;
                            restored_files.push(rec.file_path);
                        }
                        None => {
                            if p.exists() {
                                std::fs::remove_file(p)?;
                            }
                            deleted_files.push(rec.file_path);
                        }
                    }
                }
                self.inner
                    .store
                    .delete_checkpoints_for_turn(session_id, target_turn)?;
                Ok(RollbackReport {
                    session_id: session_id.to_string(),
                    turn_index: target_turn as u64,
                    restored_files,
                    deleted_files,
                })
            }
        }
    }

    pub fn export_session(
        &self,
        session_id: &str,
        format: TrajectoryFormat,
        redact: bool,
        compression: Option<&TrajectoryCompressionConfig>,
    ) -> Result<ExportedTrajectory> {
        let sess =
            self.inner.store.get_session(session_id)?.ok_or_else(|| {
                TelegramError::NotFound(format!("Session '{session_id}' not found"))
            })?;
        let msgs = self.inner.store.get_messages(session_id, None)?;
        let sys_prompt = self
            .assemble_prompt_for_session(
                session_id,
                sess.chat_id,
                sess.bot_id.as_deref(),
                None,
                &[],
            )
            .combined_system_prompt;

        let traj_msgs: Vec<TrajectoryMessage> = msgs
            .into_iter()
            .map(|m| {
                let tool_calls: Vec<TrajectoryToolCall> = m
                    .tool_calls_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<ProviderToolCall>>(raw).ok())
                    .map(|list| {
                        list.into_iter()
                            .map(|tc| TrajectoryToolCall {
                                id: tc.id,
                                name: tc.name,
                                arguments: tc.arguments,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                TrajectoryMessage {
                    seq: m.seq,
                    role: m.role,
                    content: m.content,
                    reasoning: m.reasoning,
                    tool_calls,
                    tool_call_id: m.tool_call_id,
                    tool_name: m.tool_name,
                    token_count: m.token_count.max(0) as usize,
                    is_error: false,
                }
            })
            .collect();

        let bot_id_num = sess
            .bot_id
            .as_deref()
            .and_then(|s| s.trim_start_matches("bot_").parse::<i64>().ok())
            .unwrap_or(0);

        let traj_session = TrajectorySession {
            session_id: sess.id,
            chat_id: sess.chat_id.unwrap_or(0),
            bot_id: bot_id_num,
            model: sess.model,
            api_mode: sess.api_mode,
            title: sess.title.unwrap_or_default(),
            system_prompt: sys_prompt,
            messages: traj_msgs,
            input_tokens: sess.input_tokens.max(0) as u64,
            output_tokens: sess.output_tokens.max(0) as u64,
            total_cost_usd: sess.total_cost_usd,
            metadata: serde_json::from_str(&sess.metadata_json).unwrap_or(Value::Null),
        };

        TrajectoryExporter::export_session(&traj_session, format, redact, compression)
            .map_err(TelegramError::Internal)
    }

    pub async fn run_turn(&self, req: HermesTurnRequest) -> Result<HermesTurnResult> {
        let mut rx = self.start_turn_stream(req)?;
        let mut events = Vec::new();
        let mut session_id = String::new();
        let mut turn_id = String::new();
        let mut model = String::new();
        let mut provider = String::new();
        let mut api_mode = String::new();
        let mut response_text = String::new();
        let mut reasoning = None;
        let mut iterations = 0usize;
        let mut tool_calls = Vec::new();
        let mut pending_args: HashMap<String, Value> = HashMap::new();
        let mut buttons = Vec::new();
        let mut ui_effects = Vec::new();
        let mut usage = TokenUsage::default();
        let mut error_msg: Option<String> = None;

        while let Some(ev) = rx.recv().await {
            match &ev {
                HermesEvent::Meta {
                    session_id: sid,
                    turn_id: tid,
                    model: m,
                    provider: p,
                    api_mode: am,
                    ..
                } => {
                    session_id = sid.clone();
                    turn_id = tid.clone();
                    model = m.clone();
                    provider = p.clone();
                    api_mode = am.clone();
                }
                HermesEvent::ToolStart {
                    tool_call_id,
                    arguments,
                    ..
                } => {
                    pending_args.insert(tool_call_id.clone(), arguments.clone());
                }
                HermesEvent::ToolResult {
                    tool_call_id,
                    tool_name,
                    success,
                    output,
                    duration_ms,
                    ..
                } => {
                    let args = pending_args.remove(tool_call_id).unwrap_or(Value::Null);
                    tool_calls.push(RecordedToolStep {
                        tool_call_id: tool_call_id.clone(),
                        tool_name: tool_name.clone(),
                        arguments: args,
                        success: *success,
                        output: output.clone(),
                        duration_ms: *duration_ms,
                    });
                }
                HermesEvent::CommandResult { outcome } => {
                    if outcome.is_error && !outcome.should_continue_to_llm {
                        response_text = outcome.response_text.clone();
                    }
                    ui_effects.push(outcome.ui_effect.clone());
                    if !outcome.buttons.is_empty() {
                        buttons.extend(outcome.buttons.clone());
                    }
                }
                HermesEvent::InlineButtons { rows } => {
                    buttons.extend(rows.clone());
                }
                HermesEvent::Done {
                    session_id: sid,
                    turn_id: tid,
                    response_text: txt,
                    reasoning: r,
                    iterations: iters,
                    usage: u,
                    buttons: btns,
                    ..
                } => {
                    if session_id.is_empty() {
                        session_id = sid.clone();
                    }
                    if turn_id.is_empty() {
                        turn_id = tid.clone();
                    }
                    response_text = txt.clone();
                    reasoning = r.clone();
                    iterations = *iters;
                    usage = u.clone();
                    if !btns.is_empty() {
                        buttons = btns.clone();
                    }
                }
                HermesEvent::Error { code, message } => {
                    error_msg = Some(format!("{code}: {message}"));
                }
                _ => {}
            }
            events.push(ev);
        }

        if let Some(err) = error_msg {
            return Err(TelegramError::Internal(err));
        }

        Ok(HermesTurnResult {
            session_id,
            turn_id,
            model,
            provider,
            api_mode,
            response_text,
            reasoning,
            iterations,
            tool_calls,
            buttons,
            ui_effects,
            usage,
            events,
        })
    }

    pub async fn run_turn_stream(
        &self,
        req: HermesTurnRequest,
    ) -> Result<mpsc::Receiver<HermesEvent>> {
        self.start_turn_stream(req)
    }

    pub async fn run_turn_stream_with_handle(
        &self,
        req: HermesTurnRequest,
    ) -> Result<(mpsc::Receiver<HermesEvent>, tokio::task::JoinHandle<()>)> {
        self.start_turn_stream_with_handle(req)
    }

    pub fn start_turn_stream(&self, req: HermesTurnRequest) -> Result<mpsc::Receiver<HermesEvent>> {
        self.start_turn_stream_with_handle(req).map(|(rx, _)| rx)
    }

    pub fn start_turn_stream_with_handle(
        &self,
        req: HermesTurnRequest,
    ) -> Result<(mpsc::Receiver<HermesEvent>, tokio::task::JoinHandle<()>)> {
        let sess = self.resolve_or_create_session(
            req.session_id.as_deref(),
            req.chat_id,
            req.bot_id.as_deref(),
            if req.source.trim().is_empty() {
                "direct"
            } else {
                &req.source
            },
            req.model.as_deref(),
        )?;

        if let Some(ref uid) = req.user_id {
            let mut meta: Value =
                serde_json::from_str(&sess.metadata_json).unwrap_or_else(|_| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                if !obj.contains_key("owner_user_id") {
                    obj.insert("owner_user_id".to_string(), json!(uid));
                    let _ = self.inner.store.update_session(
                        &sess.id,
                        SessionPatch {
                            metadata: Some(meta),
                            ..Default::default()
                        },
                    );
                }
            }
        }

        if let Some(ref sp) = req.system_prompt {
            if !sp.trim().is_empty() {
                self.update_session_settings(&sess.id, |s| {
                    s.system_prompt_override = Some(sp.clone());
                });
            }
        }

        struct ActiveTurnClearGuard {
            engine: HermesEngine,
            session_id: String,
            cancel_flag: Arc<AtomicBool>,
        }
        impl Drop for ActiveTurnClearGuard {
            fn drop(&mut self) {
                self.cancel_flag.store(true, Ordering::SeqCst);
                self.engine
                    .inner
                    .queues
                    .clear_active_turn_if_same(&self.session_id, &self.cancel_flag);
            }
        }

        let (tx, rx) = mpsc::channel::<HermesEvent>(128);
        let engine = self.clone();
        let initial_session_id = sess.id.clone();
        let turn_id = format!("turn_{}", uuid::Uuid::new_v4().simple());
        engine.record_turn_metadata(&turn_id, &initial_session_id, req.user_id.as_deref());

        let task = tokio::spawn(async move {
            let mut recorded_events = Vec::new();
            let initially_cancelled = req
                .parent_cancel_flags
                .iter()
                .any(|f| f.load(Ordering::SeqCst));
            let cancel_flag = if let Some(ref ext) = req.external_cancel_flag {
                if initially_cancelled {
                    ext.store(true, Ordering::SeqCst);
                }
                Arc::clone(ext)
            } else {
                Arc::new(AtomicBool::new(initially_cancelled))
            };
            let parent_cancel_flags_for_watch = req.parent_cancel_flags.clone();
            engine
                .inner
                .queues
                .register_active_turn(&initial_session_id, Arc::clone(&cancel_flag));
            let _active_guard = ActiveTurnClearGuard {
                engine: engine.clone(),
                session_id: initial_session_id.clone(),
                cancel_flag: Arc::clone(&cancel_flag),
            };

            let run_fut = async {
                // 1. Slash Command Intercept
                if !req.skip_slash_commands && SlashCommandParser::is_slash_command(&req.prompt) {
                    let cmd_scope = req.user_id.as_deref().map(|uid| {
                        let mut allowed = req.caller_allowed_chat_ids.clone().unwrap_or_default();
                        if let Some(cid) = req.chat_id.or(sess.chat_id) {
                            allowed.insert(cid);
                        }
                        CommandCallerScope {
                            user_id: uid.to_string(),
                            allowed_chat_ids: allowed,
                            is_admin: req.caller_is_admin,
                            bot_config_allowed: req.caller_owns_bot.unwrap_or(true),
                        }
                    });
                    match engine.execute_command_scoped(
                        Some(&initial_session_id),
                        req.chat_id.or(sess.chat_id),
                        req.bot_id.as_deref().or(sess.bot_id.as_deref()),
                        cmd_scope,
                        &req.prompt,
                    ) {
                        Ok((resolved_sid, outcome)) => {
                            emit_event(
                                &tx,
                                &mut recorded_events,
                                HermesEvent::CommandResult {
                                    outcome: outcome.clone(),
                                },
                            )
                            .await;
                            if !outcome.buttons.is_empty() {
                                emit_event(
                                    &tx,
                                    &mut recorded_events,
                                    HermesEvent::InlineButtons {
                                        rows: outcome.buttons.clone(),
                                    },
                                )
                                .await;
                            }

                            match &outcome.ui_effect {
                                CommandUiEffect::LaunchMoa { prompt, models } => {
                                    engine
                                        .run_moa_turn(
                                            &resolved_sid,
                                            &turn_id,
                                            req.user_id.as_deref(),
                                            prompt,
                                            models,
                                            &tx,
                                            &mut recorded_events,
                                        )
                                        .await;
                                }
                                CommandUiEffect::StartGoalLoop {
                                    goal,
                                    max_iterations,
                                } => {
                                    engine
                                        .run_goal_loop(
                                            &resolved_sid,
                                            &turn_id,
                                            goal,
                                            *max_iterations,
                                            &req,
                                            cancel_flag.clone(),
                                            &tx,
                                            &mut recorded_events,
                                        )
                                        .await;
                                }
                                CommandUiEffect::RunCronNow { job_id } => {
                                    match engine.run_cron_job_now(job_id).await {
                                        Ok(cron_res) => {
                                            emit_event(
                                                &tx,
                                                &mut recorded_events,
                                                HermesEvent::Done {
                                                    session_id: resolved_sid.clone(),
                                                    turn_id: turn_id.clone(),
                                                    response_text: format!(
                                                        "Cron job `{}` completed ({}ms):\n{}",
                                                        cron_res.job_name,
                                                        cron_res.duration_ms,
                                                        cron_res.response_text
                                                    ),
                                                    reasoning: None,
                                                    iterations: 1,
                                                    tool_calls_count: 0,
                                                    usage: TokenUsage::default(),
                                                    buttons: Vec::new(),
                                                },
                                            )
                                            .await;
                                        }
                                        Err(e) => {
                                            emit_event(
                                                &tx,
                                                &mut recorded_events,
                                                HermesEvent::Error {
                                                    code: "CRON_RUN_FAILED".into(),
                                                    message: e.to_string(),
                                                },
                                            )
                                            .await;
                                        }
                                    }
                                }
                                CommandUiEffect::SteerActiveTurn {
                                    session_id: steer_sid,
                                    instruction,
                                } if !engine.inner.queues.is_active(steer_sid) => {
                                    // No currently active turn to intercept, execute steer immediately on session.
                                    engine
                                        .run_agent_loop(
                                            steer_sid,
                                            &turn_id,
                                            &HermesTurnRequest {
                                                session_id: Some(steer_sid.clone()),
                                                prompt: instruction.clone(),
                                                skip_slash_commands: true,
                                                ..req.clone()
                                            },
                                            cancel_flag.clone(),
                                            &tx,
                                            &mut recorded_events,
                                        )
                                        .await;
                                }
                                _ => {
                                    if outcome.should_continue_to_llm {
                                        let rewritten = outcome
                                            .rewritten_prompt
                                            .clone()
                                            .unwrap_or_else(|| req.prompt.clone());
                                        let mut next_req = req.clone();
                                        next_req.prompt = rewritten;
                                        engine
                                            .run_agent_loop(
                                                &resolved_sid,
                                                &turn_id,
                                                &next_req,
                                                cancel_flag.clone(),
                                                &tx,
                                                &mut recorded_events,
                                            )
                                            .await;
                                    } else {
                                        emit_event(
                                            &tx,
                                            &mut recorded_events,
                                            HermesEvent::Done {
                                                session_id: resolved_sid.clone(),
                                                turn_id: turn_id.clone(),
                                                response_text: outcome.response_text.clone(),
                                                reasoning: None,
                                                iterations: 0,
                                                tool_calls_count: 0,
                                                usage: TokenUsage::default(),
                                                buttons: outcome.buttons.clone(),
                                            },
                                        )
                                        .await;
                                    }
                                }
                            }
                            return;
                        }
                        Err(e) => {
                            emit_event(
                                &tx,
                                &mut recorded_events,
                                HermesEvent::Error {
                                    code: "COMMAND_ERROR".into(),
                                    message: e.to_string(),
                                },
                            )
                            .await;
                            return;
                        }
                    }
                }

                // 2. Normal AIAgent Loop
                engine
                    .run_agent_loop(
                        &initial_session_id,
                        &turn_id,
                        &req,
                        cancel_flag.clone(),
                        &tx,
                        &mut recorded_events,
                    )
                    .await;
            };

            let own_cancel_flag_for_watch = Arc::clone(&cancel_flag);
            let wait_any_cancel = async {
                loop {
                    let notified = cancel_signal_notify().notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if own_cancel_flag_for_watch.load(Ordering::SeqCst) {
                        break false;
                    }
                    if parent_cancel_flags_for_watch
                        .iter()
                        .any(|f| f.load(Ordering::SeqCst))
                    {
                        break true;
                    }
                    notified.await;
                }
            };

            // Abort promptly if streaming receiver disconnects, this session is cancelled via
            // `cancel_session()`, or any ancestor turn cancels.
            let mut parent_cancelled = false;
            tokio::select! {
                biased;
                _ = tx.closed() => {
                    cancel_flag.store(true, Ordering::SeqCst);
                    engine.inner.queues.notify_cancel();
                }
                is_parent = wait_any_cancel => {
                    cancel_flag.store(true, Ordering::SeqCst);
                    engine.inner.queues.notify_cancel();
                    parent_cancelled = is_parent;
                }
                _ = run_fut => {}
            }
            if parent_cancelled {
                emit_event(
                    &tx,
                    &mut recorded_events,
                    HermesEvent::Error {
                        code: "CANCELLED".into(),
                        message: "Turn cancelled because parent turn was cancelled".into(),
                    },
                )
                .await;
            }

            engine
                .inner
                .queues
                .clear_active_turn_if_same(&initial_session_id, &cancel_flag);
            engine.record_turn_events(&turn_id, recorded_events);
        });

        Ok((rx, task))
    }

    async fn run_moa_turn(
        &self,
        session_id: &str,
        turn_id: &str,
        caller_user_id: Option<&str>,
        prompt: &str,
        models: &[String],
        tx: &mpsc::Sender<HermesEvent>,
        recorded: &mut Vec<HermesEvent>,
    ) {
        let raw_user_id = caller_user_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                self.inner
                    .store
                    .get_session(session_id)
                    .ok()
                    .flatten()
                    .and_then(|s| s.chat_id)
                    .map(|c| format!("chat_{c}"))
            })
            .unwrap_or_else(|| memory::DEFAULT_HONCHO_USER_ID.into());
        let user_id = memory::normalize_honcho_user_id(&raw_user_id);
        let _ = self.inner.store.append_message(AppendMessageRequest {
            id: None,
            session_id: session_id.to_string(),
            role: "user".into(),
            content: prompt.to_string(),
            token_count: estimate_tokens(prompt) as i64,
            ..Default::default()
        });
        let _ = self
            .inner
            .honcho
            .ingest_user_message(&user_id, Some(session_id), prompt);

        let turn_providers = self.resolve_providers(caller_user_id);
        let (active_prov, active_model, active_mode) = turn_providers.active_info();
        let meta = HermesEvent::Meta {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            model: active_model.clone(),
            provider: active_prov,
            api_mode: format!("{}:moa", active_mode.as_str()),
            tier1_hash: "moa".into(),
        };
        recorded.push(meta.clone());
        let _ = tx.send(meta).await;

        let mut coordinator = MoaCoordinator::new();
        if !models.is_empty() {
            let specs: Vec<MoaModelSpec> = models
                .iter()
                .enumerate()
                .map(|(idx, m)| {
                    let (pid, mod_name) = if let Some((p, mdl)) = m.split_once('/') {
                        (p.to_string(), mdl.to_string())
                    } else {
                        ("local_hermes".to_string(), m.clone())
                    };
                    MoaModelSpec {
                        provider_id: pid,
                        model: mod_name,
                        perspective_role: Some(format!("Perspective #{}", idx + 1)),
                    }
                })
                .collect();
            coordinator = coordinator.with_models(specs);
        }

        let assembled = self.assemble_prompt_for_session(session_id, None, None, None, &[]);
        let mut base_req = ProviderRequest::new(
            active_model.clone(),
            vec![ProviderChatMessage::user(prompt)],
        );
        base_req.system_tiers = tiers_from_assembled(&assembled);

        match coordinator.run(&turn_providers, base_req).await {
            Ok(moa) => {
                let text = moa.synthesis;
                let td = HermesEvent::TextDelta {
                    text: text.clone(),
                    accumulated: text.clone(),
                };
                recorded.push(td.clone());
                let _ = tx.send(td).await;

                let _ = self.inner.store.append_message(AppendMessageRequest {
                    id: None,
                    session_id: session_id.to_string(),
                    role: "assistant".into(),
                    content: text.clone(),
                    token_count: estimate_tokens(&text) as i64,
                    ..Default::default()
                });
                let _ = self.inner.store.record_token_usage(
                    session_id,
                    moa.total_usage.input_tokens as i64,
                    moa.total_usage.output_tokens as i64,
                    moa.total_usage.estimated_cost_usd,
                );
                let moa_user_id = caller_user_id.unwrap_or_default().to_string();
                let moa_bot_id = self
                    .inner
                    .store
                    .get_session(session_id)
                    .ok()
                    .flatten()
                    .and_then(|s| s.bot_id)
                    .unwrap_or_default();
                let occurred_at_ms = Utc::now().timestamp_millis();
                for cand in &moa.candidates {
                    if cand.error.is_none()
                        && !providers::is_synthetic_local_rule_usage(
                            &cand.provider_id,
                            &cand.model,
                            None,
                        )
                        && (cand.usage.input_tokens > 0
                            || cand.usage.output_tokens > 0
                            || cand.usage.cache_read_tokens > 0
                            || cand.usage.estimated_cost_usd > 0.0)
                    {
                        let total_in =
                            if cand.provider_id.to_ascii_lowercase().contains("anthropic")
                                || cand.provider_id.to_ascii_lowercase().contains("claude")
                            {
                                cand.usage
                                    .input_tokens
                                    .saturating_add(cand.usage.cache_read_tokens)
                                    .saturating_add(cand.usage.cache_creation_tokens)
                            } else {
                                cand.usage.input_tokens
                            };
                        let _ = self.inner.store.record_usage_event(UsageEventRecord {
                            id: String::new(),
                            session_id: session_id.to_string(),
                            user_id: moa_user_id.clone(),
                            bot_id: moa_bot_id.clone(),
                            provider_id: cand.provider_id.clone(),
                            model: cand.model.clone(),
                            input_tokens: total_in as i64,
                            output_tokens: cand.usage.output_tokens as i64,
                            cached_tokens: cand.usage.cache_read_tokens as i64,
                            cache_creation_tokens: cand.usage.cache_creation_tokens as i64,
                            cost_usd: cand.usage.estimated_cost_usd,
                            occurred_at_ms,
                        });
                    }
                }
                if !providers::is_synthetic_local_rule_usage(
                    &moa.synthesizer_provider_id,
                    &moa.synthesizer_model,
                    None,
                ) && (moa.synthesizer_usage.input_tokens > 0
                    || moa.synthesizer_usage.output_tokens > 0
                    || moa.synthesizer_usage.cache_read_tokens > 0
                    || moa.synthesizer_usage.estimated_cost_usd > 0.0)
                {
                    let synth_in = if moa
                        .synthesizer_provider_id
                        .to_ascii_lowercase()
                        .contains("anthropic")
                        || moa
                            .synthesizer_provider_id
                            .to_ascii_lowercase()
                            .contains("claude")
                    {
                        moa.synthesizer_usage
                            .input_tokens
                            .saturating_add(moa.synthesizer_usage.cache_read_tokens)
                            .saturating_add(moa.synthesizer_usage.cache_creation_tokens)
                    } else {
                        moa.synthesizer_usage.input_tokens
                    };
                    let _ = self.inner.store.record_usage_event(UsageEventRecord {
                        id: String::new(),
                        session_id: session_id.to_string(),
                        user_id: moa_user_id,
                        bot_id: moa_bot_id,
                        provider_id: moa.synthesizer_provider_id.clone(),
                        model: moa.synthesizer_model.clone(),
                        input_tokens: synth_in as i64,
                        output_tokens: moa.synthesizer_usage.output_tokens as i64,
                        cached_tokens: moa.synthesizer_usage.cache_read_tokens as i64,
                        cache_creation_tokens: moa.synthesizer_usage.cache_creation_tokens as i64,
                        cost_usd: moa.synthesizer_usage.estimated_cost_usd,
                        occurred_at_ms,
                    });
                }

                let done = HermesEvent::Done {
                    session_id: session_id.to_string(),
                    turn_id: turn_id.to_string(),
                    response_text: text,
                    reasoning: None,
                    iterations: moa.candidates.len(),
                    tool_calls_count: 0,
                    usage: moa.total_usage,
                    buttons: Vec::new(),
                };
                recorded.push(done.clone());
                let _ = tx.send(done).await;
            }
            Err(e) => {
                let err = HermesEvent::Error {
                    code: "MOA_FAILED".into(),
                    message: e.to_string(),
                };
                recorded.push(err.clone());
                let _ = tx.send(err).await;
            }
        }
    }

    async fn run_goal_loop(
        &self,
        session_id: &str,
        turn_id: &str,
        goal: &str,
        max_iterations: usize,
        base_req: &HermesTurnRequest,
        cancel_flag: Arc<AtomicBool>,
        tx: &mpsc::Sender<HermesEvent>,
        recorded: &mut Vec<HermesEvent>,
    ) {
        self.update_session_settings(session_id, |s| s.active_goal = Some(goal.to_string()));
        let steps = max_iterations.clamp(1, 8);
        let mut last_summary = String::new();
        let mut total_usage = TokenUsage::default();
        let mut completed_steps = 0usize;

        for step in 1..=steps {
            if cancel_flag.load(Ordering::SeqCst) {
                break;
            }
            completed_steps = step;
            let prog = HermesEvent::GoalProgress {
                iteration: step,
                max_iterations: steps,
                status: "running".into(),
                note: format!("Evaluating goal step {step}/{steps}: {goal}"),
            };
            recorded.push(prog.clone());
            let _ = tx.send(prog).await;

            let step_prompt = if step == 1 {
                format!(
                    "Autonomous Goal Loop (Step 1/{steps}):\nObjective: {goal}\nUse available tools if needed, verify progress, and end with `[GOAL_COMPLETE]` once verified."
                )
            } else {
                format!(
                    "Autonomous Goal Verification (Step {step}/{steps}):\nObjective: {goal}\nPrevious progress: {}\nVerify completion or finish remaining steps. Include `[GOAL_COMPLETE]` when fully satisfied.",
                    truncate_chars(&last_summary, 400)
                )
            };

            let mut step_req = base_req.clone();
            step_req.session_id = Some(session_id.to_string());
            step_req.prompt = step_prompt;
            step_req.skip_slash_commands = true;
            step_req.max_iterations = Some(4);

            let (sub_tx, mut sub_rx) = mpsc::channel(64);
            let mut sub_recorded = Vec::new();
            self.run_agent_loop(
                session_id,
                turn_id,
                &step_req,
                Arc::clone(&cancel_flag),
                &sub_tx,
                &mut sub_recorded,
            )
            .await;
            drop(sub_tx);

            let mut step_text = String::new();
            let mut step_used_tools = false;
            while let Some(ev) = sub_rx.recv().await {
                match &ev {
                    HermesEvent::ToolStart { .. } => step_used_tools = true,
                    HermesEvent::Error { .. } => {
                        recorded.push(ev.clone());
                        let _ = tx.send(ev).await;
                        self.update_session_settings(session_id, |s| s.active_goal = None);
                        return;
                    }
                    HermesEvent::Done {
                        response_text,
                        usage,
                        ..
                    } => {
                        step_text = response_text.clone();
                        total_usage.accumulate(usage);
                        continue;
                    }
                    _ => {}
                }
                recorded.push(ev.clone());
                let _ = tx.send(ev).await;
            }

            if !step_text.is_empty() {
                last_summary = step_text;
            }

            // Stop early when explicitly marked complete or a non-tool verified pass concludes.
            if last_summary.contains("[GOAL_COMPLETE]")
                || (step >= 1 && !step_used_tools && !last_summary.trim().is_empty())
            {
                let done_prog = HermesEvent::GoalProgress {
                    iteration: step,
                    max_iterations: steps,
                    status: "completed".into(),
                    note: "Goal verified and completed.".into(),
                };
                recorded.push(done_prog.clone());
                let _ = tx.send(done_prog).await;
                break;
            }
        }

        self.update_session_settings(session_id, |s| s.active_goal = None);
        let cleaned = last_summary
            .replace("[GOAL_COMPLETE]", "")
            .trim()
            .to_string();
        let done = HermesEvent::Done {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            response_text: if cleaned.is_empty() {
                format!("Goal loop finished after {completed_steps} step(s).")
            } else {
                cleaned
            },
            reasoning: None,
            iterations: completed_steps,
            tool_calls_count: 0,
            usage: total_usage,
            buttons: Vec::new(),
        };
        recorded.push(done.clone());
        let _ = tx.send(done).await;
    }

    async fn run_agent_loop(
        &self,
        session_id: &str,
        turn_id: &str,
        req: &HermesTurnRequest,
        cancel_flag: Arc<AtomicBool>,
        tx: &mpsc::Sender<HermesEvent>,
        recorded: &mut Vec<HermesEvent>,
    ) {
        if cancel_flag.load(Ordering::SeqCst)
            || req
                .parent_cancel_flags
                .iter()
                .any(|f| f.load(Ordering::SeqCst))
        {
            cancel_flag.store(true, Ordering::SeqCst);
            self.inner.queues.notify_cancel();
            let e = HermesEvent::Error {
                code: "CANCELLED".into(),
                message: "Turn cancelled because parent turn was cancelled".into(),
            };
            recorded.push(e.clone());
            let _ = tx.send(e).await;
            return;
        }
        let sess = match self.inner.store.get_session(session_id) {
            Ok(Some(s)) => s,
            Ok(None) => {
                let e = HermesEvent::Error {
                    code: "SESSION_NOT_FOUND".into(),
                    message: format!("Session '{session_id}' not found"),
                };
                recorded.push(e.clone());
                let _ = tx.send(e).await;
                return;
            }
            Err(err) => {
                let e = HermesEvent::Error {
                    code: "STORE_ERROR".into(),
                    message: err.to_string(),
                };
                recorded.push(e.clone());
                let _ = tx.send(e).await;
                return;
            }
        };

        // Resolve @file, @dir, @diff, @staged, @git:<n>, @url references inside workspace.
        // For isolated browser subagents, completely DISABLE ContextRefResolver so untrusted
        // prompt text can NEVER expand workspace files or spawn `git` subprocesses.
        let resolved_refs = if req.browser_subagent_runtime.is_some() {
            ResolvedMessageContext {
                original_text: req.prompt.clone(),
                expanded_prompt: req.prompt.clone(),
                references: Vec::new(),
                warnings: Vec::new(),
            }
        } else {
            let ref_resolver = ContextRefResolver::new(&self.inner.config.workspace_root);
            ref_resolver.resolve(&req.prompt)
        };

        // Persist user prompt cleanly in SQLite and Honcho dialectics
        let raw_user_id = req
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| sess.chat_id.map(|c| format!("chat_{c}")))
            .unwrap_or_else(|| memory::DEFAULT_HONCHO_USER_ID.to_string());
        let user_id = memory::normalize_honcho_user_id(&raw_user_id);
        let _ = self
            .inner
            .honcho
            .ingest_user_message(&user_id, Some(session_id), &req.prompt);

        let user_record = match self.inner.store.append_message(AppendMessageRequest {
            id: None,
            session_id: session_id.to_string(),
            role: "user".into(),
            content: req.prompt.clone(),
            reasoning: None,
            tool_calls_json: None,
            tool_call_id: None,
            tool_name: None,
            token_count: estimate_tokens(&req.prompt) as i64,
            created_at: None,
        }) {
            Ok(rec) => rec,
            Err(e) => {
                let ev = HermesEvent::Error {
                    code: "STORE_APPEND_FAILED".into(),
                    message: e.to_string(),
                };
                recorded.push(ev.clone());
                let _ = tx.send(ev).await;
                return;
            }
        };

        let mut history_records = self
            .inner
            .store
            .get_messages(session_id, None)
            .unwrap_or_default();
        self.heal_session_tool_history(session_id, &mut history_records);
        let (mut history_tool_tokens, mut history_msg_tokens) =
            Self::estimate_history_category_tokens(&history_records);

        let turn_index = history_records
            .iter()
            .filter(|m| m.role == "user")
            .count()
            .max(1) as u64;

        let turn_providers = self.resolve_providers(req.user_id.as_deref());
        let (active_prov, active_model, active_mode) = turn_providers.active_info();
        let chosen_model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&active_model)
            .to_string();
        let effective_display_model = if chosen_model.trim().is_empty()
            || matches!(
                chosen_model.trim().to_ascii_lowercase().as_str(),
                "auto" | "default" | "hermes-local-v1"
            ) {
            active_model.clone()
        } else {
            chosen_model.clone()
        };

        let effective_max_depth = req
            .locked_tool_policy
            .as_ref()
            .and_then(|p| p.max_delegation_depth)
            .map(|d| d.min(3))
            .unwrap_or(3);
        let mut tool_ctx = self
            .build_tool_context_scoped_with_lineage(
                session_id,
                req.chat_id.or(sess.chat_id),
                req.bot_id.as_deref().or(sess.bot_id.as_deref()),
                req.user_id.as_deref(),
                turn_index,
                if req.locked_tool_policy.is_some() {
                    None
                } else {
                    req.preset
                },
                req.caller_depth,
                effective_max_depth,
                Arc::clone(&cancel_flag),
                req.parent_cancel_flags.clone(),
                req.caller_allowed_chat_ids.clone(),
                req.caller_is_admin,
                req.caller_owns_bot.unwrap_or(true) || req.caller_is_admin,
                req.caller_owns_bot,
            )
            .with_browser_turn_scope();
        self.apply_turn_request_overrides(
            &mut tool_ctx,
            req,
            Some(effective_display_model.clone()),
            Some(tx.clone()),
        );
        tool_ctx.host_authorized_moment_publish =
            crate::feed_tools::host_authorizes_moment_publish(
                req.caller_depth,
                req.caller_owns_bot,
                req.caller_is_admin,
                &req.prompt,
            );

        let (
            mut last_tool_surface_sig,
            mut active_specs,
            mut provider_tools,
            mut deferred_directory_prompt,
        ) = self
            .resolve_turn_tool_surface_cached(req, &tool_ctx, None)
            .expect("initial tool surface must resolve");

        let mut prefetch_hints: Vec<String> = resolved_refs.warnings.clone();
        if req.browser_subagent_runtime.is_none() {
            match tool_ctx.agent_mode {
                AgentMode::Build => {}
                AgentMode::Plan => {
                    prefetch_hints.push(format!(
                        "[AgentMode=plan] You are operating in read-only Plan mode. Repository mutations outside '{}' (.opencode/plan/*) are blocked. Draft plans inside '{}' and ask the user to switch to Build mode before modifying source files.",
                        tool_ctx.plan_dir.display(),
                        tool_ctx.plan_dir.display(),
                    ));
                }
                AgentMode::Explore => {
                    prefetch_hints.push(
                        "[AgentMode=explore] You are operating in strictly read-only Explore mode. Only read/glob/grep/list inspection tools are permitted.".to_string(),
                    );
                }
            }
            let layered_cfg = self.layered_opencode_config();
            if !layered_cfg.instructions.is_empty() {
                prefetch_hints.push(format!(
                    "[LayeredConfig] Active instruction files: {}",
                    layered_cfg.instructions.join(", ")
                ));
            }
        }
        let active_settings = self.session_settings(session_id);

        let persona_override = req
            .system_prompt
            .as_deref()
            .or(active_settings.system_prompt_override.as_deref());
        let runtime_source = if req.source == "telegram_bot"
            || req.source == "chat_agent_run"
            || req.bot_id.is_some()
        {
            "fabushi_bot"
        } else {
            req.source.as_str()
        };
        let mut turn_structured_sections: Vec<String> = Vec::new();
        if req.browser_subagent_runtime.is_none() {
            if !req.bound_miniapps.is_empty() {
                let miniapp_intent_match = fabushi_harness::miniapp::match_bound_miniapps_for_turn(
                    &req.prompt,
                    &req.bound_miniapps,
                );
                let rendered_miniapps = fabushi_harness::miniapp::render_bound_miniapps_prompt(
                    &req.bound_miniapps,
                    &miniapp_intent_match,
                );
                if !rendered_miniapps.trim().is_empty() {
                    turn_structured_sections.push(rendered_miniapps);
                }
            }
            for section in &req.structured_context_sections {
                let trimmed = section.trim();
                if !trimmed.is_empty() {
                    turn_structured_sections.push(trimmed.to_string());
                }
            }
            if matches!(
                req.bot_runtime_policy.as_ref().map(|p| p.access_level),
                Some(fabushi_harness::security::BotAccessLevel::Full)
            ) {
                turn_structured_sections.push(
                    "## Active Access Policy: Full Access (完全访问)\n\
                     - The user has explicitly granted Full Access for this assistant across the workspace, computer, and built-in browser.\n\
                     - Execute routine actions autonomously without interrupting the user for confirmation — including uploading original files directly via `browser_upload_file` (disk-streamed up to 2 GiB/file), filling forms, clicking controls, and checking routine upload/service-rule checkboxes.\n\
                     - Reserve `browser_request_takeover` strictly for blockers that genuinely require human hands: Login/QR/2FA, Payment/Checkout, CAPTCHA/anti-bot verification, OS/hardware permission dialogs, or an explicit instruction from the user to pause before final irreversible publishing/deletion."
                        .to_string(),
                );
            }
        }
        let effective_bot_access_level = req.bot_runtime_policy.as_ref().map(|p| p.access_level);
        let assembled = self.assemble_prompt_for_session_internal(
            session_id,
            req.chat_id.or(sess.chat_id),
            req.bot_id.as_deref().or(sess.bot_id.as_deref()),
            req.bot_name.as_deref(),
            persona_override,
            &prefetch_hints,
            Some(&effective_display_model),
            Some(runtime_source),
            &turn_structured_sections,
            req.user_id.as_deref(),
            effective_bot_access_level,
        );
        let _ = prefetch_hints.drain(..);

        // Emit Meta event cleanly
        let meta_ev = HermesEvent::Meta {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            model: chosen_model.clone(),
            provider: active_prov.clone(),
            api_mode: active_mode.as_str().to_string(),
            tier1_hash: assembled.tier1_hash.clone(),
        };
        recorded.push(meta_ev.clone());
        let _ = tx.send(meta_ev).await;

        // OpenBot-aligned dynamic model context window, predictive 80% auto-compaction, and live usage emission
        let window_tokens = self.resolve_effective_context_window(
            &turn_providers,
            &active_prov,
            &effective_display_model,
        );
        let auto_threshold = {
            let r = self.inner.config.context_compression.trigger_ratio;
            if r > 0.0 && r <= 1.0 {
                r
            } else {
                CONTEXT_COMPACTION_THRESHOLD
            }
        };
        let mut ctx_guard = self.load_context_guard(session_id);
        let pre_ctx_state = self.build_session_context_state_with_tokens(
            session_id,
            &effective_display_model,
            window_tokens,
            &assembled,
            &provider_tools,
            history_records.len(),
            history_tool_tokens,
            history_msg_tokens,
            None,
            &ctx_guard,
            None,
        );
        let pre_used = pre_ctx_state.usage.used_tokens;
        let pre_share = pre_ctx_state.usage.used_share();
        let min_growth = minimum_compaction_growth(window_tokens);
        let growth_ok = ctx_guard
            .last_compacted_tokens
            .is_none_or(|prev| pre_used >= prev.saturating_add(min_growth));
        if pre_share >= auto_threshold && !ctx_guard.is_auto_paused() && growth_ok {
            let running_cmp = ContextCompactionSnapshot {
                id: format!("cmp_{}", Uuid::new_v4().simple()),
                started_at_ms: Utc::now().timestamp_millis(),
                status: ContextCompactionStatus::Running,
                before_tokens: Some(pre_used),
                after_tokens: None,
                expected_ms: ctx_guard.last_duration_ms,
                reason: Some(ContextCompactionReason::Auto),
                summarized_messages: None,
                error_message: None,
            };
            let start_ev = HermesEvent::ContextCompaction {
                session_id: session_id.to_string(),
                compaction: running_cmp.clone(),
            };
            recorded.push(start_ev.clone());
            let _ = tx.send(start_ev).await;

            match self
                .run_session_compaction_internal(
                    session_id,
                    &turn_providers,
                    &effective_display_model,
                    window_tokens,
                    &assembled,
                    &provider_tools,
                    &history_records,
                    None,
                    ContextCompactionReason::Auto,
                    true,
                    Some((running_cmp.id.as_str(), running_cmp.started_at_ms)),
                )
                .await
            {
                Ok((new_recs, completed_cmp, post_state)) => {
                    history_records = new_recs;
                    (history_tool_tokens, history_msg_tokens) =
                        Self::estimate_history_category_tokens(&history_records);
                    ctx_guard = self.load_context_guard(session_id);
                    let done_cmp_ev = HermesEvent::ContextCompaction {
                        session_id: session_id.to_string(),
                        compaction: completed_cmp,
                    };
                    recorded.push(done_cmp_ev.clone());
                    let _ = tx.send(done_cmp_ev).await;
                    let usage_ev = HermesEvent::ContextUsageUpdated { state: post_state };
                    recorded.push(usage_ev.clone());
                    let _ = tx.send(usage_ev).await;
                }
                Err(err_msg) => {
                    ctx_guard.failed_compactions = ctx_guard.failed_compactions.saturating_add(1);
                    let failed_cmp = ContextCompactionSnapshot {
                        id: running_cmp.id,
                        started_at_ms: running_cmp.started_at_ms,
                        status: ContextCompactionStatus::Failed,
                        before_tokens: Some(pre_used),
                        after_tokens: None,
                        expected_ms: ctx_guard.last_duration_ms,
                        reason: Some(ContextCompactionReason::Auto),
                        summarized_messages: None,
                        error_message: Some(err_msg),
                    };
                    ctx_guard.last_compaction = Some(failed_cmp.clone());
                    self.save_context_guard(session_id, ctx_guard.clone());
                    let fail_ev = HermesEvent::ContextCompaction {
                        session_id: session_id.to_string(),
                        compaction: failed_cmp,
                    };
                    recorded.push(fail_ev.clone());
                    let _ = tx.send(fail_ev).await;
                    let usage_ev = HermesEvent::ContextUsageUpdated {
                        state: pre_ctx_state,
                    };
                    recorded.push(usage_ev.clone());
                    let _ = tx.send(usage_ev).await;
                }
            }
        } else {
            let usage_ev = HermesEvent::ContextUsageUpdated {
                state: pre_ctx_state,
            };
            recorded.push(usage_ev.clone());
            let _ = tx.send(usage_ev).await;
        }

        // Convert stored messages into ProviderChatMessages (expanding @refs on latest user turn)
        let mut llm_messages = records_to_provider_messages(
            &history_records,
            &user_record.id,
            &resolved_refs.expanded_prompt,
        );
        reattach_turn_images(&mut llm_messages, &req.images);
        if self.inner.config.enable_prompt_caching {
            if let Some(last) = llm_messages.last_mut() {
                last.cache_control = Some(CacheControl::ephemeral());
            }
        }

        let mut meta_json = self.build_provider_metadata(
            session_id,
            persona_override,
            req.bot_id.as_deref().or(sess.bot_id.as_deref()),
            req.bot_name.as_deref(),
        );
        if let Some(obj) = meta_json.as_object_mut() {
            if !req.backup_models.is_empty() {
                obj.insert("bot_backup_models".to_string(), json!(req.backup_models));
            }
            if let Some(auto) = req.backup_models_auto {
                obj.insert("bot_backup_models_auto".to_string(), json!(auto));
            }
        }
        let max_iters = req
            .max_iterations
            .unwrap_or(self.inner.config.max_iterations)
            .clamp(1, 512);

        let mut total_usage = TokenUsage::default();
        let mut collected_buttons: Vec<Vec<InlineActionButton>> = Vec::new();
        let mut tool_calls_count = 0usize;
        let mut published_moment_in_turn = false;
        let mut had_tool_error = false;
        let mut reflection_tool_signals: Vec<crate::moments_reflection::TurnToolSignal> =
            Vec::new();
        let mut turn_suspended = false;
        let mut grace_synthesis_failed = false;
        let mut final_response_text = String::new();
        let mut combined_reasoning: Option<String> = None;
        let mut iterations_executed = 0usize;
        let mut guardrails = ToolGuardrailTracker::new(req.browser_subagent_runtime.is_some());
        let mut continuation_guard = continuation::AutonomousContinuationGuard::default();
        let mut empty_recovery_attempted = false;
        let mut turn_awaits_user = false;
        let mut turn_touched_plan = false;
        let mut last_emitted_plan: Option<(Option<String>, Vec<HermesPlanStep>)> = None;
        let mut grace_synthesis_reason: Option<&'static str> = None;
        let mut shown_narrations: HashSet<String> = HashSet::new();
        let mut commentary_seq = 0usize;

        // OpenBot `startClaudePlanTurn` parity: prune completed/cancelled checklist items from
        // previous turns so stale done tasks do not bleed into a fresh turn's plan card.
        if let Ok(mut store) = self.inner.todos.lock() {
            if let Some(items) = store.by_session.get_mut(session_id) {
                let all_done = items.iter().all(|it| {
                    matches!(
                        it.status,
                        tools_file::TodoStatus::Completed | tools_file::TodoStatus::Cancelled
                    )
                });
                if all_done {
                    items.clear();
                } else {
                    items.retain(|it| !matches!(it.status, tools_file::TodoStatus::Cancelled));
                }
            }
        }

        let base_system_tiers = tiers_from_assembled(&assembled);
        for iter in 1..=max_iters {
            if cancel_flag.load(Ordering::SeqCst)
                || req
                    .parent_cancel_flags
                    .iter()
                    .any(|f| f.load(Ordering::SeqCst))
            {
                cancel_flag.store(true, Ordering::SeqCst);
                self.inner.queues.notify_cancel();
                if final_response_text.is_empty() {
                    final_response_text = "Turn cancelled by user.".to_string();
                }
                break;
            }

            // Pick up any mid-turn /steer instructions injected while tools were running
            for steer in self.inner.queues.take_steers(session_id) {
                let msg = format!("[User steering instruction]: {steer}");
                if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                    id: None,
                    session_id: session_id.to_string(),
                    role: "user".into(),
                    content: msg.clone(),
                    token_count: estimate_tokens(&msg) as i64,
                    ..Default::default()
                }) {
                    let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                    history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                    history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                    history_records.push(rec);
                }
                llm_messages.push(ProviderChatMessage::user(msg));
            }

            iterations_executed = iter;

            let mut prov_req = ProviderRequest::new(
                chosen_model.clone(),
                compact_stale_browser_snapshots(&llm_messages, 2),
            );
            prov_req.system_tiers = base_system_tiers.clone();
            if let Some(ref deferred_prompt) = deferred_directory_prompt {
                prov_req.system_tiers.push(SystemPromptTier {
                    label: "deferred_tools".to_string(),
                    text: deferred_prompt.clone(),
                    cache_ephemeral: false,
                });
            }
            prov_req.tools = provider_tools.clone();
            prov_req.temperature = req.temperature.or(self.inner.config.default_temperature);
            prov_req.max_tokens = req.max_tokens.or(self.inner.config.default_max_tokens);
            prov_req.thinking_budget_tokens = req
                .thinking_budget_tokens
                .or(active_settings.thinking_budget_tokens)
                .or(if active_settings.reasoning_mode {
                    Some(1024)
                } else {
                    None
                });
            prov_req.stream = true;
            prov_req.metadata = meta_json.clone();

            struct AbortJoinOnDrop<T>(Option<tokio::task::JoinHandle<T>>);
            impl<T> Drop for AbortJoinOnDrop<T> {
                fn drop(&mut self) {
                    if let Some(h) = self.0.take() {
                        h.abort();
                    }
                }
            }

            let (ptx, mut prx) = mpsc::channel::<ProviderStreamEvent>(64);
            let tx_stream = tx.clone();
            let mut seen_in_iter = shown_narrations.clone();
            let mut forwarder_guard = AbortJoinOnDrop(Some(tokio::spawn(async move {
                let mut stream_events = Vec::new();
                let mut acc = String::new();
                let mut commentary_acc: HashMap<String, String> = HashMap::new();
                let mut streamed_commentary_ids: HashSet<String> = HashSet::new();
                let mut emitted_commentaries: Vec<String> = Vec::new();
                loop {
                    let sev_opt = tokio::select! {
                        biased;
                        _ = tx_stream.closed() => None,
                        sev = prx.recv() => sev,
                    };
                    let Some(sev) = sev_opt else {
                        break;
                    };
                    match sev {
                        ProviderStreamEvent::ThinkingDelta(t) => {
                            let ev = HermesEvent::ThinkingDelta { text: t };
                            if tx_stream.send(ev).await.is_err() {
                                break;
                            }
                        }
                        ProviderStreamEvent::TextDelta(t) => {
                            acc.push_str(&t);
                            let ev = HermesEvent::TextDelta {
                                text: t,
                                accumulated: acc.clone(),
                            };
                            if tx_stream.send(ev).await.is_err() {
                                break;
                            }
                        }
                        ProviderStreamEvent::CommentaryDelta { item_id, delta } => {
                            let buf = commentary_acc.entry(item_id.clone()).or_default();
                            buf.push_str(&delta);
                            if !buf.trim().is_empty() {
                                streamed_commentary_ids.insert(item_id.clone());
                            }
                            let ev = HermesEvent::CommentaryDelta {
                                item_id,
                                text: delta,
                                accumulated: buf.clone(),
                            };
                            if tx_stream.send(ev).await.is_err() {
                                break;
                            }
                        }
                        ProviderStreamEvent::CommentaryDone { item_id, text } => {
                            commentary_acc.remove(&item_id);
                            let was_streamed = streamed_commentary_ids.remove(&item_id);
                            let trimmed = text.trim().to_string();
                            if !trimmed.is_empty()
                                && (is_meaningful_narration(&trimmed, &mut seen_in_iter)
                                    || was_streamed)
                            {
                                emitted_commentaries.push(trimmed.clone());
                                let ev = HermesEvent::Commentary {
                                    item_id,
                                    text: trimmed,
                                };
                                stream_events.push(ev.clone());
                                if tx_stream.send(ev).await.is_err() {
                                    break;
                                }
                            }
                        }
                        ProviderStreamEvent::ToolCallReady(_) | ProviderStreamEvent::Usage(_) => {}
                    }
                }
                (stream_events, emitted_commentaries)
            })));

            let comp_res = tokio::select! {
                biased;
                _ = tx.closed() => {
                    cancel_flag.store(true, Ordering::SeqCst);
                    self.inner.queues.notify_cancel();
                    Err(providers::ProviderError::Transport("Stream client disconnected".to_string()))
                }
                res = turn_providers.complete(prov_req, Some(ptx)) => res,
            };
            let (streamed_evs, iter_commentaries) = if let Some(h) = forwarder_guard.0.take() {
                h.await.unwrap_or_default()
            } else {
                (Vec::new(), Vec::new())
            };
            for c in &iter_commentaries {
                let _ = is_meaningful_narration(c, &mut shown_narrations);
            }
            recorded.extend(streamed_evs);

            let resp = match comp_res {
                Ok(r) => r,
                Err(err) => {
                    let ev = HermesEvent::Error {
                        code: "PROVIDER_ERROR".into(),
                        message: err.to_string(),
                    };
                    recorded.push(ev.clone());
                    let _ = tx.send(ev).await;
                    return;
                }
            };

            total_usage.accumulate(&resp.usage);
            let mut iter_actual_context_tokens: Option<u64> = None;
            let is_synthetic_local = providers::is_synthetic_local_rule_usage(
                &resp.provider_id,
                &resp.model,
                Some(resp.api_mode),
            );
            if !is_synthetic_local {
                let recorded_input_tokens =
                    if resp.api_mode == providers::ApiMode::AnthropicMessages {
                        resp.usage
                            .input_tokens
                            .saturating_add(resp.usage.cache_read_tokens)
                            .saturating_add(resp.usage.cache_creation_tokens)
                    } else {
                        resp.usage.input_tokens
                    };
                let single_call_ctx =
                    recorded_input_tokens.saturating_add(resp.usage.output_tokens);
                if single_call_ctx > 0 {
                    iter_actual_context_tokens = Some(single_call_ctx);
                }
                let _ = self.inner.store.record_token_usage(
                    session_id,
                    recorded_input_tokens as i64,
                    resp.usage.output_tokens as i64,
                    resp.usage.estimated_cost_usd,
                );
                if recorded_input_tokens > 0
                    || resp.usage.output_tokens > 0
                    || resp.usage.cache_read_tokens > 0
                    || resp.usage.cache_creation_tokens > 0
                    || (resp.usage.estimated_cost_usd.is_finite()
                        && resp.usage.estimated_cost_usd > 0.0)
                {
                    let _ = self.inner.store.record_usage_event(UsageEventRecord {
                        id: String::new(),
                        session_id: session_id.to_string(),
                        user_id: req.user_id.clone().unwrap_or_default(),
                        bot_id: req
                            .bot_id
                            .clone()
                            .or_else(|| sess.bot_id.clone())
                            .unwrap_or_default(),
                        provider_id: resp.provider_id.clone(),
                        model: resp.model.clone(),
                        input_tokens: recorded_input_tokens as i64,
                        output_tokens: resp.usage.output_tokens as i64,
                        cached_tokens: resp.usage.cache_read_tokens as i64,
                        cache_creation_tokens: resp.usage.cache_creation_tokens as i64,
                        cost_usd: resp.usage.estimated_cost_usd,
                        occurred_at_ms: Utc::now().timestamp_millis(),
                    });
                }
            }

            if let Some(ref r_text) = resp.reasoning {
                combined_reasoning = Some(match combined_reasoning {
                    Some(prev) => format!("{prev}\n{r_text}"),
                    None => r_text.clone(),
                });
            }

            if resp.tool_calls.is_empty() {
                // 1. Empty-Response Continuation Recovery: if tools ran previously in this turn and
                // the model returned empty text with zero tool calls (and no protocol-level continuation),
                // issue ONE recovery nudge.
                if resp.content.trim().is_empty()
                    && resp.end_turn != Some(false)
                    && resp.incomplete_reason.is_none()
                    && iter > 1
                    && tool_calls_count > 0
                    && !empty_recovery_attempted
                {
                    empty_recovery_attempted = true;
                    llm_messages.push(ProviderChatMessage::user(EMPTY_RESPONSE_RECOVERY_NUDGE));
                    if iter < max_iters {
                        continue;
                    }
                    grace_synthesis_reason = Some("empty_response_after_tools");
                    break;
                }

                // 2. Codex + OpenBot Autonomous Continuation Guard:
                // Keep driving when Codex signals `end_turn: false`, `commentary_only`, or recoverable
                // `response.incomplete`, OR when this turn's `todo_write` / `plan_create` checklist still
                // has unfinished steps, OR when the model prematurely stopped by announcing next steps
                // / asking "shall I continue?" instead of finishing the requested work.
                if iter < max_iters && !cancel_flag.load(Ordering::SeqCst) && !is_synthetic_local {
                    let open_plan_steps: Vec<String> = if turn_touched_plan {
                        self.inner
                            .todos
                            .lock()
                            .ok()
                            .map(|store| {
                                let mut open = Vec::new();
                                if let Some(items) = store.by_session.get(session_id) {
                                    for item in items {
                                        match item.status {
                                            tools_file::TodoStatus::Pending => {
                                                open.push(format!("[pending] {}", item.content));
                                            }
                                            tools_file::TodoStatus::InProgress => {
                                                open.push(format!(
                                                    "[in_progress] {}",
                                                    item.content
                                                ));
                                            }
                                            tools_file::TodoStatus::Completed
                                            | tools_file::TodoStatus::Cancelled => {}
                                        }
                                    }
                                }
                                open
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };

                    let decision = continuation_guard.evaluate(&continuation::ContinuationInput {
                        answer: &resp.content,
                        end_turn: resp.end_turn,
                        commentary_only: resp.commentary_only,
                        incomplete_reason: resp.incomplete_reason.as_deref(),
                        open_plan_steps: &open_plan_steps,
                        tool_calls_count,
                        turn_awaits_user,
                        allow_heuristic_guard: true,
                    });

                    if let continuation::ContinuationDecision::Continue {
                        kind: _,
                        nudge_prompt,
                        promote_to_commentary,
                    } = decision
                    {
                        let trimmed = resp.content.trim();
                        if promote_to_commentary
                            && !trimmed.is_empty()
                            && iter_commentaries.is_empty()
                            && is_meaningful_narration(trimmed, &mut shown_narrations)
                        {
                            commentary_seq += 1;
                            let c_ev = HermesEvent::Commentary {
                                item_id: format!("{turn_id}:cont:{commentary_seq}"),
                                text: trimmed.to_string(),
                            };
                            recorded.push(c_ev.clone());
                            let _ = tx.send(c_ev).await;
                        }
                        if !trimmed.is_empty() {
                            let mut asst_msg = ProviderChatMessage::assistant(resp.content.clone())
                                .with_phase("commentary");
                            asst_msg.reasoning = resp.reasoning.clone();
                            llm_messages.push(asst_msg);
                        }
                        llm_messages.push(ProviderChatMessage::user(nudge_prompt));
                        continue;
                    }
                }

                final_response_text = resp.content.clone();
                if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                    id: None,
                    session_id: session_id.to_string(),
                    role: "assistant".into(),
                    content: final_response_text.clone(),
                    reasoning: resp.reasoning.clone(),
                    tool_calls_json: None,
                    tool_call_id: None,
                    tool_name: None,
                    token_count: estimate_tokens(&final_response_text) as i64,
                    created_at: None,
                }) {
                    let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                    history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                    history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                    history_records.push(rec);
                }
                ctx_guard.last_activity_at_ms = Some(Utc::now().timestamp_millis());
                if let Some(actual_toks) = iter_actual_context_tokens {
                    ctx_guard.last_actual_context_tokens = Some(actual_toks);
                    ctx_guard.last_actual_message_count = Some(history_records.len());
                    let ratio = (actual_toks as f32) / (window_tokens.max(1) as f32);
                    if ratio < INEFFECTIVE_COMPACTION_SHARE {
                        ctx_guard.ineffective_compactions = 0;
                        ctx_guard.failed_compactions = 0;
                    }
                }
                self.save_context_guard(session_id, ctx_guard.clone());
                let live_ctx = self.build_session_context_state_with_tokens(
                    session_id,
                    &effective_display_model,
                    window_tokens,
                    &assembled,
                    &provider_tools,
                    history_records.len(),
                    history_tool_tokens,
                    history_msg_tokens,
                    iter_actual_context_tokens,
                    &ctx_guard,
                    None,
                );
                let usage_ev = HermesEvent::ContextUsageUpdated { state: live_ctx };
                recorded.push(usage_ev.clone());
                let _ = tx.send(usage_ev).await;
                break;
            }

            // Emit staged commentary bubble before tool execution for providers that don't tag
            // `phase: "commentary"` explicitly (e.g. Claude, Gemini, OpenAI ChatCompletions).
            if iter_commentaries.is_empty() {
                let candidate = resp.content.trim();
                if is_meaningful_narration(candidate, &mut shown_narrations) {
                    commentary_seq += 1;
                    let c_ev = HermesEvent::Commentary {
                        item_id: format!("{turn_id}:narration:{commentary_seq}"),
                        text: candidate.to_string(),
                    };
                    recorded.push(c_ev.clone());
                    let _ = tx.send(c_ev).await;
                }
            }

            // Fill empty/blank tool call IDs deterministically (`call_<iter>_<idx>`) before persisting
            // the assistant message so assistant `tool_calls` and tool responses stay paired.
            let mut normalized_calls = resp.tool_calls.clone();
            for (idx, tc) in normalized_calls.iter_mut().enumerate() {
                if tc.id.trim().is_empty() {
                    tc.id = format!("call_{iter}_{idx}");
                }
            }

            // Persist assistant message containing tool calls
            let tool_calls_json = serde_json::to_string(&normalized_calls).ok();
            if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                id: None,
                session_id: session_id.to_string(),
                role: "assistant".into(),
                content: resp.content.clone(),
                reasoning: resp.reasoning.clone(),
                tool_calls_json,
                tool_call_id: None,
                tool_name: None,
                token_count: estimate_tokens(&resp.content) as i64,
                created_at: None,
            }) {
                let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                history_records.push(rec);
            }
            // Guarantee every persisted assistant `tool_call` receives a paired `role="tool"`
            // record in SQLite even if this task is aborted mid-tool-execution (Stop button,
            // follow-up message interruption, stream disconnect, or panic).
            struct PendingToolCallsDropGuard {
                engine: HermesEngine,
                session_id: String,
                pending: Vec<(String, String)>,
            }
            impl PendingToolCallsDropGuard {
                fn mark_completed(&mut self, call_id: &str) {
                    if let Some(pos) = self.pending.iter().position(|(id, _)| id == call_id) {
                        self.pending.remove(pos);
                    }
                }
            }
            impl Drop for PendingToolCallsDropGuard {
                fn drop(&mut self) {
                    for (call_id, tool_name) in self.pending.drain(..) {
                        let content = providers::build_interrupted_tool_result_content(&tool_name);
                        let _ = self
                            .engine
                            .inner
                            .store
                            .append_message(AppendMessageRequest {
                                id: None,
                                session_id: self.session_id.clone(),
                                role: "tool".into(),
                                content: content.clone(),
                                reasoning: None,
                                tool_calls_json: None,
                                tool_call_id: Some(call_id),
                                tool_name: Some(tool_name),
                                token_count: estimate_tokens(&content) as i64,
                                created_at: None,
                            });
                    }
                }
            }
            let mut pending_tools_guard = PendingToolCallsDropGuard {
                engine: self.clone(),
                session_id: session_id.to_string(),
                pending: normalized_calls
                    .iter()
                    .map(|tc| (tc.id.clone(), tc.name.clone()))
                    .collect(),
            };

            let mut asst_with_tools = ProviderChatMessage::assistant_with_tools(
                resp.content.clone(),
                normalized_calls.clone(),
                resp.reasoning.clone(),
            );
            if !resp.content.trim().is_empty() {
                asst_with_tools.phase = Some("commentary".to_string());
            }
            llm_messages.push(asst_with_tools);

            // Execute requested tools with JSON repair, Codex-style parallel execution for adjacent
            // read-only tool batches, middle-truncation, non-fatal error envelope, and guardrails.
            let mut short_circuit_after_batch = false;
            let mut suspended_spec: Option<TurnSuspendSpec> = None;
            let mut deferred_trusted_host_facts: Vec<String> = Vec::new();
            let mut deferred_tool_images: Vec<(String, ProviderImageAttachment)> = Vec::new();
            let mut call_idx = 0usize;
            while call_idx < normalized_calls.len() {
                if cancel_flag.load(Ordering::SeqCst) {
                    for tc in &normalized_calls[call_idx..] {
                        let cancelled_msg =
                            providers::build_interrupted_tool_result_content(&tc.name);
                        if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                            id: None,
                            session_id: session_id.to_string(),
                            role: "tool".into(),
                            content: cancelled_msg.clone(),
                            reasoning: None,
                            tool_calls_json: None,
                            tool_call_id: Some(tc.id.clone()),
                            tool_name: Some(tc.name.clone()),
                            token_count: estimate_tokens(&cancelled_msg) as i64,
                            created_at: None,
                        }) {
                            let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                            history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                            history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                            history_records.push(rec);
                        }
                        pending_tools_guard.mark_completed(&tc.id);
                        llm_messages.push(ProviderChatMessage::tool_result(
                            tc.id.clone(),
                            tc.name.clone(),
                            cancelled_msg,
                        ));
                    }
                    break;
                }

                // Determine whether we have an adjacent batch of >= 2 parallel-safe read-only calls.
                let can_batch_parallel = !short_circuit_after_batch
                    && continuation::is_parallel_safe_tool(
                        &normalized_calls[call_idx].name,
                        &active_specs,
                    );
                let mut batch_end = call_idx + 1;
                if can_batch_parallel {
                    while batch_end < normalized_calls.len()
                        && continuation::is_parallel_safe_tool(
                            &normalized_calls[batch_end].name,
                            &active_specs,
                        )
                    {
                        batch_end += 1;
                    }
                }

                // Execute either a parallel read-only batch (len >= 2) or a single tool call,
                // collecting `(idx, start_args_val, result, canonical_args)` in exact call order.
                let mut executed_slice: Vec<(usize, Value, HermesToolResult, String)> = Vec::new();
                if short_circuit_after_batch {
                    let tc = &normalized_calls[call_idx];
                    tool_calls_count += 1;
                    let skip_reason = if suspended_spec.is_some() {
                        "Tool execution skipped: turn entered Active Sleep (`sleep_and_watch`) and will resume upon wakeup."
                    } else {
                        "Tool execution skipped: stall/cycle guardrail short-circuited the loop."
                    };
                    let skipped_msg = build_non_fatal_tool_error_envelope(&tc.name, skip_reason);
                    if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                        id: None,
                        session_id: session_id.to_string(),
                        role: "tool".into(),
                        content: skipped_msg.clone(),
                        reasoning: None,
                        tool_calls_json: None,
                        tool_call_id: Some(tc.id.clone()),
                        tool_name: Some(tc.name.clone()),
                        token_count: estimate_tokens(&skipped_msg) as i64,
                        created_at: None,
                    }) {
                        let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                        history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                        history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                        history_records.push(rec);
                    }
                    pending_tools_guard.mark_completed(&tc.id);
                    llm_messages.push(ProviderChatMessage::tool_result(
                        tc.id.clone(),
                        tc.name.clone(),
                        skipped_msg,
                    ));
                    call_idx += 1;
                    continue;
                } else if batch_end - call_idx >= 2 {
                    // Emit ToolStart for all calls in the parallel read-only batch first.
                    let mut join_set = tokio::task::JoinSet::new();
                    let mut batch_start_args: HashMap<usize, Value> = HashMap::new();
                    for idx in call_idx..batch_end {
                        let tc = &normalized_calls[idx];
                        tool_calls_count += 1;
                        let repaired = repair_tool_call_arguments(&tc.arguments);
                        let start_args_val = match &repaired {
                            Ok(v) => v.clone(),
                            Err(_) => Value::String(tc.arguments.clone()),
                        };
                        batch_start_args.insert(idx, start_args_val.clone());
                        let event_start_args = enrich_tool_start_args_for_event(
                            &tc.name,
                            &start_args_val,
                            &tool_ctx.projected_miniapp_tools,
                        );
                        let start_ev = HermesEvent::ToolStart {
                            tool_call_id: tc.id.clone(),
                            tool_name: tc.name.clone(),
                            arguments: event_start_args,
                        };
                        recorded.push(start_ev.clone());
                        let _ = tx.send(start_ev).await;

                        let tc_id = tc.id.clone();
                        let tc_name = tc.name.clone();
                        let tc_raw_args = tc.arguments.clone();
                        let ctx_clone = tool_ctx.clone();
                        join_set.spawn(async move {
                            let (res, canonical) = match repaired {
                                Ok(args_val) if args_val.is_object() => {
                                    let canonical = canonicalize_json(&args_val);
                                    let call = HermesToolCall {
                                        id: tc_id,
                                        name: tc_name,
                                        arguments: args_val,
                                    };
                                    let res =
                                        execute_tool_call_with_timeout_guard(&call, &ctx_clone)
                                            .await;
                                    (res, canonical)
                                }
                                Ok(non_obj) => {
                                    let canonical = canonicalize_json(&non_obj);
                                    let res = HermesToolResult::err(
                                        &tc_name,
                                        "Tool arguments must be a JSON object.",
                                    )
                                    .with_call_id(tc_id);
                                    (res, canonical)
                                }
                                Err(parse_err) => {
                                    let res = HermesToolResult::err(
                                        &tc_name,
                                        format!("Invalid tool arguments JSON: {parse_err}"),
                                    )
                                    .with_call_id(tc_id);
                                    (res, tc_raw_args.trim().to_string())
                                }
                            };
                            (idx, start_args_val, res, canonical)
                        });
                    }
                    while let Some(joined) = join_set.join_next().await {
                        if let Ok(item) = joined {
                            executed_slice.push(item);
                        }
                    }
                    // Ensure no parallel tool call is ever silently dropped if its task panicked or aborted.
                    let completed_indices: HashSet<usize> =
                        executed_slice.iter().map(|(i, _, _, _)| *i).collect();
                    for idx in call_idx..batch_end {
                        if !completed_indices.contains(&idx) {
                            let tc = &normalized_calls[idx];
                            let fallback_args = batch_start_args
                                .remove(&idx)
                                .unwrap_or_else(|| Value::String(tc.arguments.clone()));
                            let fallback_res = HermesToolResult::err(
                                &tc.name,
                                "Parallel tool execution aborted unexpectedly before returning output.",
                            )
                            .with_call_id(tc.id.clone());
                            executed_slice.push((
                                idx,
                                fallback_args,
                                fallback_res,
                                tc.arguments.trim().to_string(),
                            ));
                        }
                    }
                    executed_slice.sort_by_key(|(idx, _, _, _)| *idx);
                } else {
                    let idx = call_idx;
                    let tc = &normalized_calls[idx];
                    tool_calls_count += 1;
                    let repaired = repair_tool_call_arguments(&tc.arguments);
                    let start_args_val = match &repaired {
                        Ok(v) => v.clone(),
                        Err(_) => Value::String(tc.arguments.clone()),
                    };
                    let event_start_args = enrich_tool_start_args_for_event(
                        &tc.name,
                        &start_args_val,
                        &tool_ctx.projected_miniapp_tools,
                    );

                    let start_ev = HermesEvent::ToolStart {
                        tool_call_id: tc.id.clone(),
                        tool_name: tc.name.clone(),
                        arguments: event_start_args,
                    };
                    recorded.push(start_ev.clone());
                    let _ = tx.send(start_ev).await;

                    let (result, canonical_args) = match repaired {
                        Ok(args_val) if args_val.is_object() => {
                            let canonical = canonicalize_json(&args_val);
                            let call = HermesToolCall {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                arguments: args_val,
                            };
                            let res =
                                execute_tool_call_with_timeout_guard(&call, &tool_ctx).await;
                            (res, canonical)
                        }
                        Ok(non_obj) => {
                            let canonical = canonicalize_json(&non_obj);
                            let res = HermesToolResult::err(
                                &tc.name,
                                "Tool arguments must be a JSON object.",
                            )
                            .with_call_id(tc.id.clone());
                            (res, canonical)
                        }
                        Err(parse_err) => {
                            let res = HermesToolResult::err(
                                &tc.name,
                                format!("Invalid tool arguments JSON: {parse_err}"),
                            )
                            .with_call_id(tc.id.clone());
                            (res, tc.arguments.trim().to_string())
                        }
                    };
                    executed_slice.push((idx, start_args_val, result, canonical_args));
                }

                for (idx, start_args_val, result, canonical_args) in executed_slice {
                    let tc = &normalized_calls[idx];
                    let invoked_moment_publish = tc.name == "fabushi_moment_publish"
                        || (tc.name == fabushi_harness::tools::catalog::META_TOOL_CALL
                            && start_args_val
                                .get("name")
                                .and_then(Value::as_str)
                                .is_some_and(|n| n.trim() == "fabushi_moment_publish"));
                    if invoked_moment_publish {
                        published_moment_in_turn = true;
                    }
                    if !result.success {
                        had_tool_error = true;
                    }
                    if reflection_tool_signals.len() < 20 {
                        let detail_src = if result.success {
                            result.output.as_str()
                        } else {
                            result.error.as_deref().unwrap_or(result.output.as_str())
                        };
                        let args_summary =
                            crate::moments_reflection::summarize_tool_args_for_reflection(
                                &start_args_val,
                            );
                        reflection_tool_signals.push(
                            crate::moments_reflection::TurnToolSignal::from_raw_with_args(
                                &tc.name,
                                &args_summary,
                                result.success,
                                detail_src,
                            ),
                        );
                    }
                    if continuation::tool_yielded_to_user(
                        &tc.name,
                        result.success,
                        result.structured.as_ref(),
                    ) {
                        turn_awaits_user = true;
                    } else if matches!(
                        tc.name.as_str(),
                        "browser_request_takeover"
                            | "miniapp_request_takeover"
                            | "human_assist_qr"
                            | "vault_request_card"
                    ) && result.success
                    {
                        // User completed the interactive checkpoint and handed control back —
                        // keep autonomous continuation active for the remainder of the turn.
                        turn_awaits_user = false;
                    }
                    if matches!(tc.name.as_str(), "todo_write" | "plan_create") && result.success {
                        turn_touched_plan = true;
                    }

                    let mut output_for_model = if result.success {
                        result.output.clone()
                    } else {
                        build_non_fatal_tool_error_envelope(&tc.name, &result.output)
                    };

                    {
                        if let Ok(sec) = tool_ctx.security.read() {
                            let scan = sec.scan_output(&output_for_model);
                            if result.output_is_untrusted {
                                // Always keep secret redaction active on untrusted output while
                                // letting the dynamic anti-escape fence below serve as the sole
                                // injection boundary.
                                if scan.secrets_detected > 0 || scan.flagged {
                                    output_for_model = scan.sanitized_text;
                                }
                            } else if scan.flagged {
                                let summary = scan
                                    .findings
                                    .iter()
                                    .map(|f| format!("{} ({})", f.description, f.rule_id))
                                    .collect::<Vec<_>>()
                                    .join("; ");
                                output_for_model = format!(
                                    "[Security notice: untrusted tool output flagged potential injection: {}]\n{}",
                                    summary, scan.sanitized_text
                                );
                            } else if scan.secrets_detected > 0 {
                                output_for_model = scan.sanitized_text;
                            }
                        }
                    }

                    // Evaluate stall streaks, period 2..=4 cycles, and >= 512 char duplicate output stubs.
                    let guardrail_eval = guardrails.record_and_evaluate(
                        &tc.id,
                        &tc.name,
                        &canonical_args,
                        &output_for_model,
                    );
                    if let Some(stub) = guardrail_eval.stubbed_output {
                        output_for_model = stub;
                    }
                    // Apply OpenBot-aligned lossless spill-to-disk + smart JSON compaction +
                    // direction-aware line-aligned truncation.
                    // NEVER spill to disk for isolated browser subagents (protects read-only
                    // `references/`) or untrusted tool outputs (prevents unfenced payload spill
                    // into the parent workspace where `read_file` could bypass the dynamic fence).
                    let spill_workspace_root =
                        if req.browser_subagent_runtime.is_some() || result.output_is_untrusted {
                            None
                        } else {
                            Some(tool_ctx.workspace_root.as_path())
                        };
                    let processed = tool_output::process_tool_output_for_model(
                        spill_workspace_root,
                        session_id,
                        tool_calls_count,
                        &tc.name,
                        &output_for_model,
                        continuation::MAX_TOOL_OUTPUT_CHARS,
                    );
                    output_for_model = processed.text_for_model;
                    // Dual-channel Channel A: unconditionally wrap untrusted tool/subagent/Mini-App
                    // prose inside an anti-escape dynamic/random-nonce fence AFTER truncation so
                    // the closing fence can never be stripped or forged by inner payload text.
                    if result.output_is_untrusted {
                        if let Some(proj) = fabushi_harness::miniapp::resolve_projected_tool(
                            &tc.name,
                            &tool_ctx.projected_miniapp_tools,
                        ) {
                            let app_label = format!("@{}/{}", proj.bot_username, proj.short_name);
                            output_for_model = fabushi_harness::miniapp::fence_miniapp_output(
                                &app_label,
                                &proj.tool_name,
                                &output_for_model,
                            );
                        } else if toolsets::is_miniapp_platform_tool(&tc.name) {
                            let bot = result
                                .structured
                                .as_ref()
                                .and_then(|v| v.get("bot_username"))
                                .and_then(Value::as_str)
                                .or_else(|| {
                                    start_args_val.get("bot_username").and_then(Value::as_str)
                                })
                                .unwrap_or("miniapp");
                            let short = result
                                .structured
                                .as_ref()
                                .and_then(|v| v.get("short_name"))
                                .and_then(Value::as_str)
                                .or_else(|| {
                                    start_args_val.get("short_name").and_then(Value::as_str)
                                })
                                .unwrap_or("app");
                            let raw_tool = start_args_val
                                .get("tool_name")
                                .and_then(Value::as_str)
                                .unwrap_or(tc.name.as_str());
                            let app_label = format!("@{}/{short}", bot.trim_start_matches('@'));
                            output_for_model = fabushi_harness::miniapp::fence_miniapp_output(
                                &app_label,
                                raw_tool,
                                &output_for_model,
                            );
                        } else {
                            let label = if tc.name == "browser_subagent" {
                                "browser_subagent_reply"
                            } else {
                                tc.name.as_str()
                            };
                            output_for_model = fabushi_harness::brand_preamble::untrusted_content(
                                label,
                                &output_for_model,
                            );
                        }
                    }
                    for warn in guardrail_eval.warning_messages {
                        if !output_for_model.is_empty() {
                            output_for_model.push('\n');
                        }
                        output_for_model.push_str(&warn);
                    }
                    if guardrail_eval.short_circuit {
                        grace_synthesis_reason = Some("guardrail_short_circuit");
                        short_circuit_after_batch = true;
                    }

                    // Surface approval prompt / inline buttons when a tool requested confirmation
                    if !result.inline_buttons.is_empty() {
                        turn_awaits_user = true;
                        let apr_ev_opt = if let Ok(sec) = tool_ctx.security.read() {
                            sec.approvals
                                .pending
                                .iter()
                                .rev()
                                .find(|p| p.session_id == session_id)
                                .map(|pending| HermesEvent::ApprovalRequired {
                                    approval_id: pending.id.clone(),
                                    session_id: pending.session_id.clone(),
                                    tool_name: pending.tool_name.clone(),
                                    command: pending.command.clone(),
                                    risk_level: pending.risk_level.clone(),
                                    reason: pending.reason.clone(),
                                    buttons: result.inline_buttons.clone(),
                                })
                        } else {
                            None
                        };
                        if let Some(apr_ev) = apr_ev_opt {
                            recorded.push(apr_ev.clone());
                            let _ = tx.send(apr_ev).await;
                        }

                        let row: Vec<InlineActionButton> = result
                            .inline_buttons
                            .iter()
                            .map(|b| InlineActionButton {
                                text: b.label.clone(),
                                callback_data: b.callback_data.clone(),
                                url: None,
                            })
                            .collect();
                        collected_buttons.push(row.clone());
                        let btn_ev = HermesEvent::InlineButtons { rows: vec![row] };
                        recorded.push(btn_ev.clone());
                        let _ = tx.send(btn_ev).await;
                    }

                    if result.success {
                        if let Some((plan_title, plan_steps)) = parse_plan_steps_from_tool_result(
                            &tc.name,
                            &start_args_val,
                            result.structured.as_ref(),
                        ) {
                            let plan_sig = (plan_title.clone(), plan_steps.clone());
                            if last_emitted_plan.as_ref() != Some(&plan_sig) {
                                last_emitted_plan = Some(plan_sig);
                                let plan_ev = HermesEvent::PlanUpdated {
                                    title: plan_title,
                                    steps: plan_steps,
                                };
                                recorded.push(plan_ev.clone());
                                let _ = tx.send(plan_ev).await;
                            }
                        }
                    }

                    let event_output = if result.output.len() > 64_000 {
                        output_for_model.clone()
                    } else {
                        result.output.clone()
                    };
                    let res_ev = HermesEvent::ToolResult {
                        tool_call_id: tc.id.clone(),
                        tool_name: tc.name.clone(),
                        success: result.success,
                        output: event_output,
                        duration_ms: result.duration_ms,
                        inline_buttons: result.inline_buttons.clone(),
                        ui_actions: result.ui_actions.clone(),
                    };
                    recorded.push(res_ev.clone());
                    let _ = tx.send(res_ev).await;

                    if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                        id: None,
                        session_id: session_id.to_string(),
                        role: "tool".into(),
                        content: output_for_model.clone(),
                        reasoning: None,
                        tool_calls_json: None,
                        tool_call_id: Some(tc.id.clone()),
                        tool_name: Some(tc.name.clone()),
                        token_count: estimate_tokens(&output_for_model) as i64,
                        created_at: None,
                    }) {
                        let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                        history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                        history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                        history_records.push(rec);
                    }
                    pending_tools_guard.mark_completed(&tc.id);

                    llm_messages.push(ProviderChatMessage::tool_result(
                        tc.id.clone(),
                        tc.name.clone(),
                        output_for_model,
                    ));

                    // Collect Channel B host-authoritative `[BROWSER_HOST_FACTS]` to inject
                    // immediately after the contiguous tool-result block (preserving strict
                    // assistant->tool pairing across all 4 LLM wire protocols).
                    if let Some(mut facts_block) = result.trusted_host_facts {
                        if !facts_block.trim().is_empty() {
                            if facts_block.contains("[BROWSER_HOST_FACTS]")
                                && !facts_block.contains("tool_call_id:")
                            {
                                facts_block = facts_block.replacen(
                                    "[BROWSER_HOST_FACTS]\n",
                                    &format!("[BROWSER_HOST_FACTS]\ntool_call_id: {}\n", tc.id),
                                    1,
                                );
                            }
                            deferred_trusted_host_facts.push(facts_block);
                        }
                    }

                    // Collect visual screenshots returned by computer/CUA tools (including post-action
                    // screenshots and batch trailing observations) so multimodal models directly SEE
                    // before/after state across consecutive steps.
                    if result.success {
                        if let Some(img_item) =
                            extract_tool_result_vision_image(&tc.name, result.structured.as_ref())
                        {
                            let batch_cap = resolve_cua_recent_images_limit(&effective_display_model)
                                .max(1);
                            deferred_tool_images.push(img_item);
                            while deferred_tool_images.len() > batch_cap {
                                deferred_tool_images.remove(0);
                            }
                        }
                    }

                    if let Some(spec) = result.suspend_turn {
                        suspended_spec = Some(spec);
                        short_circuit_after_batch = true;
                    }
                }

                call_idx = batch_end;
            }
            drop(pending_tools_guard);

            // Channel B: persist and inject host-verified `[BROWSER_HOST_FACTS]` as independent
            // `role="system"` messages directly following the tool_result block.
            for facts_block in deferred_trusted_host_facts {
                if let Ok(rec) = self.inner.store.append_message(AppendMessageRequest {
                    id: None,
                    session_id: session_id.to_string(),
                    role: "system".into(),
                    content: facts_block.clone(),
                    reasoning: None,
                    tool_calls_json: None,
                    tool_call_id: None,
                    tool_name: None,
                    token_count: estimate_tokens(&facts_block) as i64,
                    created_at: None,
                }) {
                    let (t_toks, m_toks) = Self::message_record_category_tokens(&rec);
                    history_tool_tokens = history_tool_tokens.saturating_add(t_toks);
                    history_msg_tokens = history_msg_tokens.saturating_add(m_toks);
                    history_records.push(rec);
                }
                llm_messages.push(ProviderChatMessage {
                    role: ProviderMessageRole::System,
                    content: facts_block,
                    reasoning: None,
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    name: None,
                    cache_control: None,
                    images: Vec::new(),
                    audio: Vec::new(),
                    phase: None,
                });
            }

            // Inject tool-captured screenshots as a multimodal `role="user"` observation message
            // right after the contiguous tool_result block (universally supported by OpenAI
            // ChatCompletions, CodexResponses, Anthropic Messages, and Gemini), retaining the
            // last `only_n_most_recent_images` screenshots (default 3, 0 for text-only models)
            // so the VLM can visually compare before/after across consecutive steps without
            // exploding context.
            if !deferred_tool_images.is_empty() && !short_circuit_after_batch {
                let only_n_most_recent_images =
                    resolve_cua_recent_images_limit(&effective_display_model);
                let mut captions = Vec::with_capacity(deferred_tool_images.len());
                let mut images = Vec::with_capacity(deferred_tool_images.len());
                for (caption, img) in deferred_tool_images {
                    captions.push(caption);
                    if only_n_most_recent_images > 0 {
                        images.push(img);
                    }
                }
                if images.len() > only_n_most_recent_images {
                    let drop_count = images.len() - only_n_most_recent_images;
                    images.drain(0..drop_count);
                }
                let prior_keep = only_n_most_recent_images.saturating_sub(images.len());
                prune_old_cua_observation_images(&mut llm_messages, prior_keep);

                let guidance = if only_n_most_recent_images == 0 {
                    "Text-only model mode active (image bytes omitted; rely on AX tree, SoM legend, and observations above)."
                } else {
                    "Inspect the attached image(s) directly (up to recent before/after frames retained). Prefer `som_id` or `element_token` first; when clicking pixel `(x, y)`, pair with `capture_id` and explicit `coord_space` (`logical` relative to window_bounds origin, `image` matching image WxH, or `normalized_1000`)."
                };
                let obs_text = format!(
                    "{COMPUTER_SCREENSHOT_OBSERVATION_MARKER}\n{}\n{guidance}",
                    captions.join("\n")
                );
                llm_messages.push(ProviderChatMessage {
                    role: ProviderMessageRole::User,
                    content: obs_text,
                    reasoning: None,
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    name: None,
                    cache_control: None,
                    images,
                    audio: Vec::new(),
                    phase: None,
                });
            }

            if let Some(spec) = suspended_spec {
                turn_suspended = true;
                final_response_text = spec.user_message.clone();
                let _ = self.inner.store.append_message(AppendMessageRequest {
                    id: None,
                    session_id: session_id.to_string(),
                    role: "assistant".into(),
                    content: final_response_text.clone(),
                    reasoning: None,
                    tool_calls_json: None,
                    tool_call_id: None,
                    tool_name: None,
                    token_count: estimate_tokens(&final_response_text) as i64,
                    created_at: None,
                });
                let sleep_ev = HermesEvent::TurnSleeping {
                    session_id: session_id.to_string(),
                    turn_id: turn_id.to_string(),
                    watch_id: spec.watch_id,
                    label: spec.label,
                    resume_goal: spec.resume_goal,
                    targets_summary: spec.targets_summary,
                    timeout_secs: spec.timeout_secs,
                    user_message: spec.user_message,
                };
                recorded.push(sleep_ev.clone());
                let _ = tx.send(sleep_ev).await;
                grace_synthesis_reason = None;
                break;
            }

            // Refresh the active tool surface after each tool batch ONLY when toolsets, MCP,
            // miniapps, active scenes, or hydrated tools changed (`tool_describe`, `tool_call`,
            // `toolset_enable`, `toolset_disable`), avoiding redundant catalog rebuilds.
            if let Some((next_sig, refreshed_specs, refreshed_tools, refreshed_deferred)) =
                self.resolve_turn_tool_surface_cached(req, &tool_ctx, Some(last_tool_surface_sig))
            {
                last_tool_surface_sig = next_sig;
                active_specs = refreshed_specs;
                provider_tools = refreshed_tools;
                deferred_directory_prompt = refreshed_deferred;
            }

            // Emit live mid-turn context utilization from in-memory incremental totals and trigger
            // mid-turn auto-compaction if tool outputs pushed the session across the 80% threshold.
            {
                let est_after_tools = self.build_session_context_state_with_tokens(
                    session_id,
                    &effective_display_model,
                    window_tokens,
                    &assembled,
                    &provider_tools,
                    history_records.len(),
                    history_tool_tokens,
                    history_msg_tokens,
                    iter_actual_context_tokens,
                    &ctx_guard,
                    None,
                );
                let live_used = est_after_tools.usage.used_tokens;
                let live_share = est_after_tools.usage.used_share();
                let prev_guard = ctx_guard.clone();
                ctx_guard.last_activity_at_ms = Some(Utc::now().timestamp_millis());
                if let Some(actual_toks) = iter_actual_context_tokens {
                    ctx_guard.last_actual_context_tokens = Some(actual_toks);
                    ctx_guard.last_actual_message_count = Some(history_records.len());
                }
                if Self::context_guard_metrics_changed(&prev_guard, &ctx_guard) {
                    self.save_context_guard(session_id, ctx_guard.clone());
                } else {
                    self.update_context_guard_memory(session_id, ctx_guard.clone());
                }

                let growth_ok = ctx_guard
                    .last_compacted_tokens
                    .is_none_or(|prev| live_used >= prev.saturating_add(min_growth));
                if iter < max_iters
                    && grace_synthesis_reason.is_none()
                    && !cancel_flag.load(Ordering::SeqCst)
                    && live_share >= auto_threshold
                    && !ctx_guard.is_auto_paused()
                    && growth_ok
                {
                    let running_cmp = ContextCompactionSnapshot {
                        id: format!("cmp_{}", Uuid::new_v4().simple()),
                        started_at_ms: Utc::now().timestamp_millis(),
                        status: ContextCompactionStatus::Running,
                        before_tokens: Some(live_used),
                        after_tokens: None,
                        expected_ms: ctx_guard.last_duration_ms,
                        reason: Some(ContextCompactionReason::Auto),
                        summarized_messages: None,
                        error_message: None,
                    };
                    let start_ev = HermesEvent::ContextCompaction {
                        session_id: session_id.to_string(),
                        compaction: running_cmp.clone(),
                    };
                    recorded.push(start_ev.clone());
                    let _ = tx.send(start_ev).await;

                    match self
                        .run_session_compaction_internal(
                            session_id,
                            &turn_providers,
                            &effective_display_model,
                            window_tokens,
                            &assembled,
                            &provider_tools,
                            &history_records,
                            None,
                            ContextCompactionReason::Auto,
                            true,
                            Some((running_cmp.id.as_str(), running_cmp.started_at_ms)),
                        )
                        .await
                    {
                        Ok((new_recs, completed_cmp, post_state)) => {
                            history_records = new_recs;
                            (history_tool_tokens, history_msg_tokens) =
                                Self::estimate_history_category_tokens(&history_records);
                            ctx_guard = self.load_context_guard(session_id);
                            llm_messages = records_to_provider_messages(
                                &history_records,
                                &user_record.id,
                                &resolved_refs.expanded_prompt,
                            );
                            reattach_turn_images(&mut llm_messages, &req.images);
                            if self.inner.config.enable_prompt_caching {
                                if let Some(last) = llm_messages.last_mut() {
                                    last.cache_control = Some(CacheControl::ephemeral());
                                }
                            }
                            let done_cmp_ev = HermesEvent::ContextCompaction {
                                session_id: session_id.to_string(),
                                compaction: completed_cmp,
                            };
                            recorded.push(done_cmp_ev.clone());
                            let _ = tx.send(done_cmp_ev).await;
                            let usage_ev = HermesEvent::ContextUsageUpdated { state: post_state };
                            recorded.push(usage_ev.clone());
                            let _ = tx.send(usage_ev).await;
                        }
                        Err(err_msg) => {
                            ctx_guard.failed_compactions =
                                ctx_guard.failed_compactions.saturating_add(1);
                            let failed_cmp = ContextCompactionSnapshot {
                                id: running_cmp.id,
                                started_at_ms: running_cmp.started_at_ms,
                                status: ContextCompactionStatus::Failed,
                                before_tokens: Some(live_used),
                                after_tokens: None,
                                expected_ms: ctx_guard.last_duration_ms,
                                reason: Some(ContextCompactionReason::Auto),
                                summarized_messages: None,
                                error_message: Some(err_msg),
                            };
                            ctx_guard.last_compaction = Some(failed_cmp.clone());
                            self.save_context_guard(session_id, ctx_guard.clone());
                            let fail_ev = HermesEvent::ContextCompaction {
                                session_id: session_id.to_string(),
                                compaction: failed_cmp,
                            };
                            recorded.push(fail_ev.clone());
                            let _ = tx.send(fail_ev).await;
                            let usage_ev = HermesEvent::ContextUsageUpdated {
                                state: est_after_tools,
                            };
                            recorded.push(usage_ev.clone());
                            let _ = tx.send(usage_ev).await;
                        }
                    }
                } else {
                    let usage_ev = HermesEvent::ContextUsageUpdated {
                        state: est_after_tools,
                    };
                    recorded.push(usage_ev.clone());
                    let _ = tx.send(usage_ev).await;
                }
            }

            if grace_synthesis_reason.is_some() {
                break;
            }

            if iter == max_iters
                && final_response_text.is_empty()
                && !cancel_flag.load(Ordering::SeqCst)
            {
                grace_synthesis_reason = Some("max_iterations");
            }
        }

        // Grace Synthesis Final Call: whenever max_iterations or a stall/cycle guardrail short-circuits
        // while tool calls were still occurring, run ONE final tool-less completion call (`tools: vec![]`)
        // to synthesize everything accomplished and observed so far instead of dumping a raw error.
        if !cancel_flag.load(Ordering::SeqCst) && final_response_text.is_empty() {
            if let Some(reason) = grace_synthesis_reason {
                if reason != "empty_response_after_tools" {
                    llm_messages.push(ProviderChatMessage::user(GRACE_SYNTHESIS_NOTICE));
                }

                let mut final_req = ProviderRequest::new(
                    chosen_model.clone(),
                    compact_stale_browser_snapshots(&llm_messages, 2),
                );
                final_req.system_tiers = tiers_from_assembled(&assembled);
                final_req.tools = Vec::new();
                final_req.temperature = req.temperature.or(self.inner.config.default_temperature);
                final_req.max_tokens = req.max_tokens.or(self.inner.config.default_max_tokens);
                final_req.thinking_budget_tokens = req
                    .thinking_budget_tokens
                    .or(active_settings.thinking_budget_tokens)
                    .or(if active_settings.reasoning_mode {
                        Some(1024)
                    } else {
                        None
                    });
                final_req.stream = true;
                final_req.metadata = meta_json.clone();

                struct SynthAbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);
                impl<T> Drop for SynthAbortOnDrop<T> {
                    fn drop(&mut self) {
                        if let Some(h) = self.0.take() {
                            h.abort();
                        }
                    }
                }

                let (ptx, mut prx) = mpsc::channel::<ProviderStreamEvent>(64);
                let tx_stream = tx.clone();
                let mut forwarder_guard = SynthAbortOnDrop(Some(tokio::spawn(async move {
                    let stream_events: Vec<HermesEvent> = Vec::new();
                    let mut acc = String::new();
                    loop {
                        let sev_opt = tokio::select! {
                            biased;
                            _ = tx_stream.closed() => None,
                            sev = prx.recv() => sev,
                        };
                        let Some(sev) = sev_opt else {
                            break;
                        };
                        match sev {
                            ProviderStreamEvent::ThinkingDelta(t) => {
                                let ev = HermesEvent::ThinkingDelta { text: t };
                                if tx_stream.send(ev).await.is_err() {
                                    break;
                                }
                            }
                            ProviderStreamEvent::TextDelta(t) => {
                                acc.push_str(&t);
                                let ev = HermesEvent::TextDelta {
                                    text: t,
                                    accumulated: acc.clone(),
                                };
                                if tx_stream.send(ev).await.is_err() {
                                    break;
                                }
                            }
                            ProviderStreamEvent::CommentaryDelta { delta, .. } => {
                                acc.push_str(&delta);
                                let ev = HermesEvent::TextDelta {
                                    text: delta,
                                    accumulated: acc.clone(),
                                };
                                if tx_stream.send(ev).await.is_err() {
                                    break;
                                }
                            }
                            ProviderStreamEvent::CommentaryDone { .. }
                            | ProviderStreamEvent::ToolCallReady(_)
                            | ProviderStreamEvent::Usage(_) => {}
                        }
                    }
                    stream_events
                })));

                let synth_res = tokio::select! {
                    biased;
                    _ = tx.closed() => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        self.inner.queues.notify_cancel();
                        Err(providers::ProviderError::Transport("Stream client disconnected".to_string()))
                    }
                    res = turn_providers.complete(final_req, Some(ptx)) => res,
                };
                let streamed_evs = if let Some(h) = forwarder_guard.0.take() {
                    h.await.unwrap_or_default()
                } else {
                    Vec::new()
                };
                recorded.extend(streamed_evs);

                match synth_res {
                    Ok(synth_resp) => {
                        iterations_executed += 1;
                        total_usage.accumulate(&synth_resp.usage);
                        if !providers::is_synthetic_local_rule_usage(
                            &synth_resp.provider_id,
                            &synth_resp.model,
                            Some(synth_resp.api_mode),
                        ) {
                            let synth_in =
                                if synth_resp.api_mode == providers::ApiMode::AnthropicMessages {
                                    synth_resp
                                        .usage
                                        .input_tokens
                                        .saturating_add(synth_resp.usage.cache_read_tokens)
                                        .saturating_add(synth_resp.usage.cache_creation_tokens)
                                } else {
                                    synth_resp.usage.input_tokens
                                };
                            let _ = self.inner.store.record_token_usage(
                                session_id,
                                synth_in as i64,
                                synth_resp.usage.output_tokens as i64,
                                synth_resp.usage.estimated_cost_usd,
                            );
                            if synth_in > 0
                                || synth_resp.usage.output_tokens > 0
                                || synth_resp.usage.cache_read_tokens > 0
                                || synth_resp.usage.cache_creation_tokens > 0
                                || (synth_resp.usage.estimated_cost_usd.is_finite()
                                    && synth_resp.usage.estimated_cost_usd > 0.0)
                            {
                                let _ = self.inner.store.record_usage_event(UsageEventRecord {
                                    id: String::new(),
                                    session_id: session_id.to_string(),
                                    user_id: req.user_id.clone().unwrap_or_default(),
                                    bot_id: req
                                        .bot_id
                                        .clone()
                                        .or_else(|| sess.bot_id.clone())
                                        .unwrap_or_default(),
                                    provider_id: synth_resp.provider_id.clone(),
                                    model: synth_resp.model.clone(),
                                    input_tokens: synth_in as i64,
                                    output_tokens: synth_resp.usage.output_tokens as i64,
                                    cached_tokens: synth_resp.usage.cache_read_tokens as i64,
                                    cache_creation_tokens: synth_resp.usage.cache_creation_tokens
                                        as i64,
                                    cost_usd: synth_resp.usage.estimated_cost_usd,
                                    occurred_at_ms: Utc::now().timestamp_millis(),
                                });
                            }
                        }
                        if let Some(ref r_text) = synth_resp.reasoning {
                            combined_reasoning = Some(match combined_reasoning {
                                Some(prev) => format!("{prev}\n{r_text}"),
                                None => r_text.clone(),
                            });
                        }
                        final_response_text = if synth_resp.content.trim().is_empty() {
                            format!(
                                "Completed {tool_calls_count} tool call(s) across {iterations_executed} step(s)."
                            )
                        } else {
                            synth_resp.content.clone()
                        };
                        let _ = self.inner.store.append_message(AppendMessageRequest {
                            id: None,
                            session_id: session_id.to_string(),
                            role: "assistant".into(),
                            content: final_response_text.clone(),
                            reasoning: synth_resp.reasoning.clone(),
                            tool_calls_json: None,
                            tool_call_id: None,
                            tool_name: None,
                            token_count: estimate_tokens(&final_response_text) as i64,
                            created_at: None,
                        });
                    }
                    Err(err) => {
                        grace_synthesis_failed = true;
                        final_response_text = format!(
                            "Completed {tool_calls_count} tool call(s); grace synthesis encountered an upstream error: {err}"
                        );
                        let _ = self.inner.store.append_message(AppendMessageRequest {
                            id: None,
                            session_id: session_id.to_string(),
                            role: "assistant".into(),
                            content: final_response_text.clone(),
                            reasoning: None,
                            tool_calls_json: None,
                            tool_call_id: None,
                            tool_name: None,
                            token_count: estimate_tokens(&final_response_text) as i64,
                            created_at: None,
                        });
                    }
                }
            }
        }

        let done_ev = HermesEvent::Done {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            response_text: final_response_text.clone(),
            reasoning: combined_reasoning,
            iterations: iterations_executed,
            tool_calls_count,
            usage: total_usage,
            buttons: collected_buttons,
        };
        recorded.push(done_ev.clone());
        let _ = tx.send(done_ev).await;

        let turn_succeeded = !cancel_flag.load(Ordering::SeqCst)
            && !turn_suspended
            && !turn_awaits_user
            && !grace_synthesis_failed;
        if turn_succeeded
            && !published_moment_in_turn
            && tool_ctx.caller_depth == 0
            && tool_ctx.allow_autonomous_moments
        {
            if let Some(feed_service) = tool_ctx.feed_service.clone() {
                let author = crate::feed_tools::resolve_trusted_moment_actor(&tool_ctx);
                let effective_chat_id = req.chat_id.or(sess.chat_id);
                let dialectic_profile = {
                    let snap = self.inner.honcho.export_user_profile_signals(&user_id);
                    (!snap.is_empty()).then_some(snap)
                };
                let mut memory_entries = Vec::new();
                if let Ok(u) = self.inner.memory.read(MemoryTarget::User) {
                    memory_entries.extend(u.entries.into_iter().take(12));
                }
                if let Ok(m) = self.inner.memory.read(MemoryTarget::Memory) {
                    memory_entries.extend(m.entries.into_iter().take(12));
                }
                let telemetry = crate::moments_reflection::CompletedTurnTelemetry {
                    session_id: session_id.to_string(),
                    caller_depth: tool_ctx.caller_depth,
                    turn_succeeded,
                    published_moment_in_turn,
                    allow_autonomous_moments: tool_ctx.allow_autonomous_moments,
                    iterations: iterations_executed,
                    tool_calls_count,
                    had_tool_error,
                    user_id: Some(user_id.clone()),
                    chat_id: effective_chat_id,
                    user_prompt: req.prompt.clone(),
                    response_text: final_response_text,
                    tool_signals: reflection_tool_signals,
                    preferred_model: Some(effective_display_model),
                    author,
                    dialectic_profile,
                    memory_entries,
                };
                match crate::moments_reflection::check_turn_eligibility(&telemetry) {
                    Ok(eligible_bot_id) => {
                        let providers_for_reflection = turn_providers.clone();
                        let on_published = tool_ctx.moment_published_callback.clone();
                        let log_session_id = telemetry.session_id.clone();
                        tokio::spawn(async move {
                            let outcome =
                                crate::moments_reflection::maybe_reflect_and_publish_moment(
                                    feed_service,
                                    providers_for_reflection,
                                    telemetry,
                                    on_published,
                                )
                                .await;
                            match outcome {
                                crate::moments_reflection::ReflectionOutcome::Published(post) => {
                                    tracing::info!(
                                        bot_id = eligible_bot_id,
                                        session_id = %log_session_id,
                                        post_id = %post.id,
                                        category = %post.category,
                                        coalesce_key = ?post.dedup_key,
                                        title = %post.title,
                                        "Post-turn autonomous Moment published"
                                    );
                                }
                                crate::moments_reflection::ReflectionOutcome::Skipped(reason) => {
                                    tracing::debug!(
                                        bot_id = eligible_bot_id,
                                        session_id = %log_session_id,
                                        reason = ?reason,
                                        "Post-turn autonomous Moment reflection skipped"
                                    );
                                }
                            }
                        });
                    }
                    Err(reason) => {
                        tracing::debug!(
                            bot_id = ?telemetry.author.bot_id,
                            session_id = %telemetry.session_id,
                            tool_calls = telemetry.tool_calls_count,
                            response_chars = telemetry.response_text.trim().chars().count(),
                            reason = ?reason,
                            "Post-turn autonomous Moment reflection ineligible"
                        );
                    }
                }
            }
        }
    }

    pub fn assemble_prompt_for_session(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        persona_override: Option<&str>,
        ephemeral_prefetch: &[String],
    ) -> AssembledPrompt {
        self.assemble_prompt_for_session_with_name(
            session_id,
            chat_id,
            bot_id,
            None,
            persona_override,
            ephemeral_prefetch,
        )
    }

    pub fn assemble_prompt_for_session_with_name(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name_hint: Option<&str>,
        persona_override: Option<&str>,
        ephemeral_prefetch: &[String],
    ) -> AssembledPrompt {
        self.assemble_prompt_for_session_with_runtime(
            session_id,
            chat_id,
            bot_id,
            bot_name_hint,
            persona_override,
            ephemeral_prefetch,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn assemble_prompt_for_session_with_runtime(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name_hint: Option<&str>,
        persona_override: Option<&str>,
        ephemeral_prefetch: &[String],
        resolved_model: Option<&str>,
        runtime_source: Option<&str>,
    ) -> AssembledPrompt {
        self.assemble_prompt_for_session_with_context(
            session_id,
            chat_id,
            bot_id,
            bot_name_hint,
            persona_override,
            ephemeral_prefetch,
            resolved_model,
            runtime_source,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn assemble_prompt_for_session_with_context(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name_hint: Option<&str>,
        persona_override: Option<&str>,
        ephemeral_prefetch: &[String],
        resolved_model: Option<&str>,
        runtime_source: Option<&str>,
        structured_sections: &[String],
    ) -> AssembledPrompt {
        self.assemble_prompt_for_session_with_user_context(
            session_id,
            chat_id,
            bot_id,
            bot_name_hint,
            persona_override,
            ephemeral_prefetch,
            resolved_model,
            runtime_source,
            structured_sections,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn assemble_prompt_for_session_with_user_context(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name_hint: Option<&str>,
        persona_override: Option<&str>,
        ephemeral_prefetch: &[String],
        resolved_model: Option<&str>,
        runtime_source: Option<&str>,
        structured_sections: &[String],
        user_id_hint: Option<&str>,
    ) -> AssembledPrompt {
        self.assemble_prompt_for_session_internal(
            session_id,
            chat_id,
            bot_id,
            bot_name_hint,
            persona_override,
            ephemeral_prefetch,
            resolved_model,
            runtime_source,
            structured_sections,
            user_id_hint,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble_prompt_for_session_internal(
        &self,
        session_id: &str,
        chat_id: Option<i64>,
        bot_id: Option<&str>,
        bot_name_hint: Option<&str>,
        persona_override: Option<&str>,
        ephemeral_prefetch: &[String],
        resolved_model: Option<&str>,
        runtime_source: Option<&str>,
        structured_sections: &[String],
        user_id_hint: Option<&str>,
        effective_bot_access_level: Option<fabushi_harness::security::BotAccessLevel>,
    ) -> AssembledPrompt {
        let ws_ctx: Option<DiscoveredWorkspaceContext> =
            WorkspaceContextDiscovery::discover(&self.inner.config.workspace_root, None).ok();
        let mem_snap = self
            .inner
            .memory
            .get_or_capture_session_snapshot(session_id)
            .ok();

        let stored_soul = self.inner.memory.read_soul().ok();
        let ws_soul = ws_ctx
            .as_ref()
            .and_then(|w| w.soul_markdown())
            .map(SoulProfile::parse);
        let has_custom_stored_soul = stored_soul.as_ref().is_some_and(|s| {
            let raw = s.raw_markdown.trim();
            !raw.is_empty()
                && s.name != "Hermes"
                && !fabushi_harness::is_legacy_autogen_soul_stub(raw)
        });

        let mut extra_runtime_sections: Vec<String> = Vec::new();
        let mut soul =
            if let Some(override_txt) = persona_override.map(str::trim).filter(|s| !s.is_empty()) {
                let is_host_directory_envelope =
                    override_txt.starts_with("## Agent Identity (Fabushi Agent")
                        || override_txt.contains("\nIsolated Workspace: ");
                if has_custom_stored_soul && is_host_directory_envelope {
                    extra_runtime_sections.push(override_txt.to_string());
                    stored_soul.unwrap_or_default()
                } else {
                    let mut parsed = SoulProfile::parse(override_txt);
                    // Preserve base directives when override only customizes bot persona/instructions;
                    // Tier-1 Operational & Self-Learning Doctrine is also injected unconditionally by PromptBuilder.
                    if parsed.directives.is_empty() {
                        parsed.directives = SoulProfile::default().directives;
                    }
                    parsed
                }
            } else {
                match (stored_soul, ws_soul) {
                    (Some(s), _) if !s.raw_markdown.trim().is_empty() && s.name != "Hermes" => s,
                    (_, Some(w)) => w,
                    (Some(s), _) => s,
                    (None, None) => SoulProfile::default(),
                }
            };
        if let Some(hint) = bot_name_hint.map(str::trim).filter(|s| !s.is_empty()) {
            if soul.name == "Hermes"
                || soul.name == "Fabushi Bot"
                || (soul.name == "Fabushi" && hint != "Fabushi")
                || soul.name.trim().is_empty()
            {
                soul.name = hint.to_string();
            }
        }

        let raw_user_id = user_id_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| chat_id.map(|c| format!("chat_{c}")))
            .unwrap_or_else(|| memory::DEFAULT_HONCHO_USER_ID.into());
        let user_id = memory::normalize_honcho_user_id(&raw_user_id);
        let honcho_summary = self
            .inner
            .honcho
            .render_prompt_summary(&user_id)
            .ok()
            .filter(|s| !s.trim().is_empty());

        let reg_arc = self.session_toolset_registry(session_id);
        let active_toolsets: Vec<String> = reg_arc
            .read()
            .map(|r| {
                r.enabled_toolsets
                    .iter()
                    .map(|t| t.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default();

        let settings = self.session_settings(session_id);
        let approval_mode = self
            .inner
            .security
            .read()
            .map(|s| s.approvals.get_session_mode(session_id))
            .unwrap_or(ApprovalMode::Prompt);
        let model = resolved_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| self.inner.providers.active_info().1);
        let source = runtime_source
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("fabushi_bot")
            .to_string();

        // Isolated browser subagents receive a minimal, sandbox-only prompt that never leaks
        // parent MEMORY.md, workspace docs, host shell/CLI instructions, MCP integrations, or Yolo mode.
        if source == "browser_subagent" {
            let t1_content = persona_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("You are a least-privilege browser subagent.")
                .to_string();
            let cache_marker = if self.inner.config.enable_prompt_caching {
                Some(context::CacheControlMarker::ephemeral())
            } else {
                None
            };
            let tier1_hash = sha256_hex(&t1_content);
            let tier1_stable = context::PromptBlock {
                tier: context::PromptTier::Tier1Stable,
                estimated_tokens: estimate_tokens(&t1_content),
                content: t1_content.clone(),
                cache_control: cache_marker,
            };
            let tier2_context = context::PromptBlock {
                tier: context::PromptTier::Tier2Context,
                estimated_tokens: 0,
                content: String::new(),
                cache_control: None,
            };
            let t3_content = format!(
                "## Runtime Context (Volatile)\nSession: {session_id}\nSource: browser_subagent | Model: {model}\nApproval Mode: strict"
            );
            let tier3_volatile = context::PromptBlock {
                tier: context::PromptTier::Tier3Volatile,
                estimated_tokens: estimate_tokens(&t3_content),
                content: t3_content.clone(),
                cache_control: None,
            };
            let combined_system_prompt = format!("{t1_content}\n\n{t3_content}");
            let estimated_tokens = estimate_tokens(&combined_system_prompt);
            return AssembledPrompt {
                tier1_stable,
                tier2_context,
                tier3_volatile,
                combined_system_prompt,
                tier1_hash,
                estimated_tokens,
                skills_estimated_tokens: 0,
            };
        }

        let local_desktop_mode = self.inner.config.terminal_backend.local_desktop_mode;
        let host_shell = local_desktop_mode
            .then(|| gpui_telegram_core::shell_env::resolve_local_exec_shell().program);
        let workspace_root =
            local_desktop_mode.then(|| self.inner.config.workspace_root.display().to_string());
        let connected_integrations: Vec<String> = self
            .effective_mcp_registry()
            .read()
            .ok()
            .map(|reg| {
                reg.list_integrations()
                    .into_iter()
                    .filter(|item| {
                        item.status.eq_ignore_ascii_case("connected") || item.has_issue()
                    })
                    .map(|item| item.render_prompt_line())
                    .collect()
            })
            .unwrap_or_default();

        let mut effective_prefetch = ephemeral_prefetch.to_vec();
        if self.feed_service().is_some() {
            effective_prefetch.push(crate::feed_tools::personal_feed_prompt_guidance().to_string());
        }
        if let Some(proactive) = self.proactive_service() {
            let resolved_bot_id = bot_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    self.bot_moment_identity()
                        .and_then(|id| id.bot_id)
                        .map(|id| id.to_string())
                })
                .or_else(|| self.bound_agent_id())
                .unwrap_or_else(|| {
                    crate::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID.to_string()
                });
            let policy = proactive.get_policy(&resolved_bot_id);
            if policy.proactive_enabled {
                let hint = proactive.build_butler_system_prompt_hint(&resolved_bot_id);
                if !hint.trim().is_empty() {
                    effective_prefetch.push(hint);
                }
            }
        }

        let mut merged_structured_sections: Vec<String> =
            Vec::with_capacity(extra_runtime_sections.len() + structured_sections.len());
        merged_structured_sections.extend(extra_runtime_sections);
        merged_structured_sections.extend(structured_sections.iter().cloned());

        PromptBuilder::new().build(PromptBuildInput {
            soul: Some(&soul),
            active_toolsets: &active_toolsets,
            skills: Some(&self.inner.skills),
            memory_snapshot: mem_snap.as_ref(),
            workspace_context: ws_ctx.as_ref(),
            honcho_summary: honcho_summary.as_deref(),
            structured_sections: &merged_structured_sections,
            volatile: VolatileRuntimeContext {
                session_id: session_id.to_string(),
                chat_id,
                bot_id: bot_id.map(ToString::to_string),
                source,
                model,
                timestamp_utc: None,
                voice_mode: settings.voice_mode,
                verbose_mode: settings.verbose_mode,
                reasoning_mode: settings.reasoning_mode,
                yolo_mode: settings.yolo_mode
                    || approval_mode == ApprovalMode::Yolo
                    || effective_bot_access_level
                        == Some(fabushi_harness::security::BotAccessLevel::Full),
                local_desktop_mode,
                host_shell,
                workspace_root,
                connected_integrations,
                active_watches: self.watch_runtime().active_summary_for_session(session_id),
                ephemeral_prefetch: effective_prefetch,
            },
            enable_prompt_caching: self.inner.config.enable_prompt_caching,
        })
    }

    fn build_provider_metadata(
        &self,
        session_id: &str,
        persona_override: Option<&str>,
        bot_id: Option<&str>,
        bot_name_hint: Option<&str>,
    ) -> Value {
        let stored_soul = self.inner.memory.read_soul().ok();
        let has_custom_stored_soul = stored_soul.as_ref().is_some_and(|s| {
            let raw = s.raw_markdown.trim();
            !raw.is_empty()
                && s.name != "Hermes"
                && !fabushi_harness::is_legacy_autogen_soul_stub(raw)
        });
        let mut soul = if let Some(ov) = persona_override.map(str::trim).filter(|s| !s.is_empty()) {
            let is_host_directory_envelope = ov.starts_with("## Agent Identity (Fabushi Agent")
                || ov.contains("\nIsolated Workspace: ");
            if has_custom_stored_soul && is_host_directory_envelope {
                stored_soul.unwrap_or_default()
            } else {
                SoulProfile::parse(ov)
            }
        } else {
            stored_soul.unwrap_or_default()
        };
        if let Some(hint) = bot_name_hint.map(str::trim).filter(|s| !s.is_empty()) {
            if soul.name == "Hermes" || soul.name.trim().is_empty() {
                soul.name = hint.to_string();
            }
        }
        let snap = self
            .inner
            .memory
            .get_or_capture_session_snapshot(session_id)
            .ok();
        let skills_idx = self.inner.skills.render_progressive_index();
        let bot_name = bot_name_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                let s = soul.name.trim();
                (!s.is_empty() && s != "Hermes" && s != "Fabushi").then(|| s.to_string())
            })
            .or_else(|| {
                bot_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit()))
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "Fabushi".to_string());

        json!({"bot_name": bot_name, "soul_persona": soul.persona, "memory_snapshot": snap.as_ref().map(|s| s.memory_raw.as_str()).unwrap_or(""), "user_snapshot": snap.as_ref().map(|s| s.user_raw.as_str()).unwrap_or(""), "skills_index": skills_idx, })
    }

    pub async fn run_cron_job_now(&self, job_id: &str) -> Result<CronRunOutcome> {
        let jobs = self.inner.store.list_cron_jobs(false)?;
        let job = jobs
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or_else(|| TelegramError::NotFound(format!("Cron job '{job_id}' not found")))?;

        let start = Instant::now();
        let run_at = Utc::now().timestamp_millis();
        let req = HermesTurnRequest {
            session_id: Some(format!("cron_{}", job.id)),
            chat_id: job.target_chat_id.or(job.origin_chat_id),
            bot_id: job.deliver_to.clone(),
            source: "cron".to_string(),
            prompt: job.prompt.clone(),
            model: job.model.clone(),
            skip_slash_commands: true,
            ..Default::default()
        };

        let result = self.run_turn(req).await;
        let duration_ms = start.elapsed().as_millis() as i64;
        let next_run_at =
            ToolContextBridge::resolve_cron_next_run(&job.schedule, job.timezone.as_deref())
                .ok()
                .flatten();

        match result {
            Ok(turn_res) => {
                let preview = truncate_chars(&turn_res.response_text, 240);
                let _ = self.inner.store.record_cron_run(RecordCronRunRequest {
                    job_id: job.id.clone(),
                    run_at: Some(run_at),
                    status: "completed".to_string(),
                    output_preview: Some(preview),
                    error: None,
                    duration_ms,
                    next_run_at,
                });
                Ok(CronRunOutcome {
                    job_id: job.id,
                    job_name: job.name,
                    status: "completed".to_string(),
                    response_text: turn_res.response_text,
                    target_chat_id: job.target_chat_id.or(job.origin_chat_id),
                    next_run_at,
                    duration_ms,
                })
            }
            Err(e) => {
                let _ = self.inner.store.record_cron_run(RecordCronRunRequest {
                    job_id: job.id.clone(),
                    run_at: Some(run_at),
                    status: "failed".to_string(),
                    output_preview: None,
                    error: Some(e.to_string()),
                    duration_ms,
                    next_run_at,
                });
                Err(e)
            }
        }
    }

    pub async fn run_due_cron_jobs(&self) -> Result<Vec<CronRunOutcome>> {
        let now_ms = Utc::now().timestamp_millis();
        let due = self.inner.store.list_due_cron_jobs(now_ms)?;
        let mut outcomes = Vec::new();
        for job in due {
            match self.run_cron_job_now(&job.id).await {
                Ok(out) => outcomes.push(out),
                Err(e) => outcomes.push(CronRunOutcome {
                    job_id: job.id,
                    job_name: job.name,
                    status: "failed".to_string(),
                    response_text: e.to_string(),
                    target_chat_id: job.target_chat_id.or(job.origin_chat_id),
                    next_run_at: None,
                    duration_ms: 0,
                }),
            }
        }
        Ok(outcomes)
    }

    pub async fn tick_heartbeat_if_due(&self) -> Result<Option<HeartbeatTickOutcome>> {
        let now_ms = Utc::now().timestamp_millis();
        if !self.inner.heartbeat.is_due(now_ms) {
            return Ok(None);
        }
        let cfg = self.inner.heartbeat.status();
        let res = self
            .run_turn(HermesTurnRequest {
                session_id: Some("hermes_heartbeat".to_string()),
                chat_id: cfg.target_chat_id,
                source: "heartbeat".to_string(),
                prompt: cfg.prompt.clone(),
                skip_slash_commands: true,
                max_iterations: Some(3),
                ..Default::default()
            })
            .await?;

        let suppressed = HeartbeatManager::is_heartbeat_ok(&res.response_text);
        self.inner.heartbeat.record_tick(now_ms, suppressed);
        Ok(Some(HeartbeatTickOutcome {
            executed_at_ms: now_ms,
            suppressed,
            response_text: res.response_text,
            target_chat_id: cfg.target_chat_id,
        }))
    }

    /// Standard Agent Client Protocol (ACP) JSON-RPC 2.0 dispatcher.
    pub async fn acp_json_rpc(&self, rpc_req: Value) -> Value {
        self.acp_json_rpc_scoped(rpc_req, None).await
    }

    /// Caller-scoped Agent Client Protocol (ACP) JSON-RPC 2.0 dispatcher.
    pub async fn acp_json_rpc_scoped(
        &self,
        rpc_req: Value,
        scope: Option<AcpCallerScope>,
    ) -> Value {
        let id = rpc_req.get("id").cloned().unwrap_or(Value::Null);
        let method = rpc_req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = rpc_req.get("params").cloned().unwrap_or(json!({}));

        match method {
            "initialize" => {
                json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "1.0", "serverInfo": {"name": "fabushi-agent", "version": env!("CARGO_PKG_VERSION"), }, "capabilities": {"sessions": true, "tools": true, "slashCommands": self.inner.commands.count(), "streaming": true, }}})
            }
            "session/new" => {
                let title = params
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let chat_id = params.get("chat_id").and_then(|v| v.as_i64());
                let bot_id = params
                    .get("bot_id")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                if let Some(ref sc) = scope {
                    if let Some(cid) = chat_id {
                        if !sc.allows_chat(cid) {
                            return rpc_error(
                                id,
                                -32003,
                                "Forbidden: caller is not an active member of target chat",
                            );
                        }
                    }
                }
                let metadata = scope
                    .as_ref()
                    .map(|sc| json!({ "owner_user_id": sc.user_id }));
                match self.inner.store.create_session(CreateSessionRequest {
                    chat_id,
                    bot_id,
                    title,
                    source: Some("acp".into()),
                    metadata,
                    ..Default::default()
                }) {
                    Ok(sess) => {
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "session_id": sess.id, "session": sess } })
                    }
                    Err(e) => rpc_error(id, -32000, &e.to_string()),
                }
            }
            "session/list" => {
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
                match self.inner.store.list_sessions(SessionListFilter {
                    limit: if scope.is_some() { None } else { Some(limit) },
                    ..Default::default()
                }) {
                    Ok(mut list) => {
                        if let Some(ref sc) = scope {
                            list.retain(|s| sc.allows_session(s));
                            list.truncate(limit);
                        }
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "sessions": list } })
                    }
                    Err(e) => rpc_error(id, -32000, &e.to_string()),
                }
            }
            "session/prompt" => {
                let prompt = params
                    .get("prompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut session_id = params
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let chat_id = params.get("chat_id").and_then(|v| v.as_i64());
                let bot_id = params
                    .get("bot_id")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let model = params
                    .get("model")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let mut req_user_id = None;
                let mut caller_allowed_chat_ids = None;
                let mut caller_is_admin = false;
                let mut caller_owns_bot = None;
                if let Some(ref sc) = scope {
                    if self.bound_agent_id().is_some()
                        && !sc.allows_bot_config()
                        && commands::is_bot_config_command(&prompt)
                    {
                        return rpc_error(
                            id,
                            -32003,
                            "Forbidden: only bot owner or server admin can run bot config/memory/soul/skill commands",
                        );
                    }
                    if let Some(cid) = chat_id {
                        if !sc.allows_chat(cid) {
                            return rpc_error(
                                id,
                                -32003,
                                "Forbidden: caller is not an active member of target chat",
                            );
                        }
                    }
                    if let Some(ref sid) = session_id {
                        if let Ok(Some(existing)) = self.inner.store.get_session(sid) {
                            if !sc.allows_session(&existing) {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: caller does not own target session",
                                );
                            }
                            if chat_id.is_some()
                                && existing.chat_id.is_some()
                                && existing.chat_id != chat_id
                            {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: session chat_id mismatch",
                                );
                            }
                        }
                    } else if chat_id.is_none() {
                        session_id = Some(format!("user_{}_acp_default", sc.user_id));
                    }
                    req_user_id = Some(sc.user_id.clone());
                    caller_allowed_chat_ids = Some(sc.allowed_chat_ids.clone());
                    caller_is_admin = sc.is_admin;
                    caller_owns_bot = Some(sc.allows_bot_config());
                }
                match self
                    .run_turn(HermesTurnRequest {
                        session_id,
                        chat_id,
                        bot_id,
                        user_id: req_user_id,
                        caller_allowed_chat_ids,
                        caller_is_admin,
                        caller_owns_bot,
                        source: "acp".to_string(),
                        prompt,
                        model,
                        ..Default::default()
                    })
                    .await
                {
                    Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
                    Err(e) => rpc_error(id, -32000, &e.to_string()),
                }
            }
            "session/cancel" => {
                let sid = params
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if let Some(ref sc) = scope {
                    if sid.is_empty() {
                        return rpc_error(id, -32602, "session_id is required");
                    }
                    match self.inner.store.get_session(sid) {
                        Ok(Some(sess)) => {
                            if !sc.allows_session(&sess) {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: caller does not own target session",
                                );
                            }
                        }
                        Ok(None) => {
                            return rpc_error(id, -32003, "Forbidden: unknown session_id");
                        }
                        Err(e) => return rpc_error(id, -32000, &e.to_string()),
                    }
                }
                let cancelled = self.cancel_session(sid);
                json!({ "jsonrpc": "2.0", "id": id, "result": { "session_id": sid, "cancelled": cancelled } })
            }
            "tools/list" => {
                let specs: Vec<HermesToolSpec> = if let Some(ref sc) = scope {
                    if let Some(sid) = params
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Ok(Some(sess)) = self.inner.store.get_session(sid) {
                            if !sc.allows_session(&sess) {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: caller cannot inspect session tools",
                                );
                            }
                        }
                        let reg = self.session_toolset_registry(sid);
                        reg.read()
                            .map(|r| r.active_specs())
                            .unwrap_or_else(|_| toolsets::all_builtin_tool_specs())
                    } else {
                        self.inner
                            .toolsets
                            .read()
                            .map(|r| r.active_specs())
                            .unwrap_or_else(|_| toolsets::all_builtin_tool_specs())
                    }
                } else {
                    let sid = params
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("default_session");
                    let reg = self.session_toolset_registry(sid);
                    reg.read()
                        .map(|r| r.active_specs())
                        .unwrap_or_else(|_| toolsets::all_builtin_tool_specs())
                };
                json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": specs } })
            }
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let (sid, ctx_chat_id, uid_owned, allowed_chats, is_admin, can_manage_bot): (
                    String,
                    Option<i64>,
                    Option<String>,
                    Option<HashSet<i64>>,
                    bool,
                    bool,
                ) = if let Some(ref sc) = scope {
                    if self.bound_agent_id().is_some()
                        && !sc.allows_bot_config()
                        && matches!(
                            name,
                            "memory" | "skill_manage" | "skill_list" | "skill_view"
                        )
                    {
                        return rpc_error(
                            id,
                            -32003,
                            "Forbidden: only bot owner or server admin can access or modify bot memory or skills",
                        );
                    }
                    if let Some(val) = params.get("user_id").filter(|v| !v.is_null()) {
                        let req_uid_str = val
                            .as_str()
                            .map(str::trim)
                            .map(ToString::to_string)
                            .or_else(|| val.as_i64().map(|n| n.to_string()))
                            .or_else(|| val.as_u64().map(|n| n.to_string()))
                            .unwrap_or_default();
                        if !req_uid_str.is_empty() && !sc.is_admin {
                            let matches_caller = req_uid_str == sc.user_id
                                || parse_numeric_user_id(Some(&req_uid_str))
                                    .is_some_and(|n| n.to_string() == sc.user_id);
                            if !matches_caller {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Caller cannot impersonate another user_id",
                                );
                            }
                        }
                    }
                    let params_chat_id =
                        if let Some(val) = params.get("chat_id").filter(|v| !v.is_null()) {
                            let Some(cid) = val.as_i64() else {
                                return rpc_error(id, -32602, "Invalid integer chat_id");
                            };
                            if !sc.allows_chat(cid) {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: caller is not an active member of target chat",
                                );
                            }
                            Some(cid)
                        } else {
                            None
                        };
                    if let Some(arg_cid_val) = args.get("chat_id").filter(|v| !v.is_null()) {
                        let Some(arg_cid) = arg_cid_val.as_i64() else {
                            return rpc_error(id, -32602, "Invalid integer arguments.chat_id");
                        };
                        if arg_cid > 0 && !sc.allows_chat(arg_cid) {
                            return rpc_error(
                                id,
                                -32003,
                                "Forbidden: caller is not an active member of target chat",
                            );
                        }
                    }
                    if let Some(target_cid_val) =
                        args.get("target_chat_id").filter(|v| !v.is_null())
                    {
                        let Some(target_cid) = target_cid_val.as_i64() else {
                            return rpc_error(
                                id,
                                -32602,
                                "Invalid integer arguments.target_chat_id",
                            );
                        };
                        if !sc.allows_chat(target_cid) {
                            return rpc_error(
                                id,
                                -32003,
                                "Forbidden: caller is not an active member of target_chat_id",
                            );
                        }
                    }
                    let raw_sid = params
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let (eff_sid, eff_cid) = if let Some(s) = raw_sid {
                        if let Ok(Some(sess)) = self.inner.store.get_session(s) {
                            if !sc.allows_session(&sess) {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: caller does not own target session",
                                );
                            }
                            if params_chat_id.is_some()
                                && sess.chat_id.is_some()
                                && sess.chat_id != params_chat_id
                            {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: session chat_id mismatch",
                                );
                            }
                            (s.to_string(), sess.chat_id.or(params_chat_id))
                        } else {
                            (s.to_string(), params_chat_id)
                        }
                    } else {
                        (format!("user_{}_acp_default", sc.user_id), params_chat_id)
                    };
                    (
                        eff_sid,
                        eff_cid,
                        Some(sc.user_id.clone()),
                        Some(sc.allowed_chat_ids.clone()),
                        sc.is_admin,
                        sc.allows_bot_config(),
                    )
                } else {
                    let sid = params
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("default_session")
                        .to_string();
                    let uid = params
                        .get("user_id")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    let cid = params.get("chat_id").and_then(|v| v.as_i64());
                    (sid, cid, uid, None, false, true)
                };
                let ctx = self.build_tool_context_scoped(
                    &sid,
                    ctx_chat_id,
                    None,
                    uid_owned.as_deref(),
                    1,
                    None,
                    0,
                    Arc::new(AtomicBool::new(false)),
                    allowed_chats,
                    is_admin,
                    can_manage_bot,
                );
                let res = HermesToolExecutor::execute(name, args, &ctx).await;
                json!({ "jsonrpc": "2.0", "id": id, "result": res })
            }
            "command/execute" => {
                let text = params.get("command").and_then(|v| v.as_str()).unwrap_or("");
                let raw_sid = params
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let chat_id = params.get("chat_id").and_then(|v| v.as_i64());
                let bot_id = params.get("bot_id").and_then(|v| v.as_str());
                let mut owned_sid: Option<String> = raw_sid.map(ToString::to_string);
                if let Some(ref sc) = scope {
                    if (self.bound_agent_id().is_some() || bot_id.is_some())
                        && !sc.allows_bot_config()
                        && commands::is_bot_config_command(text)
                    {
                        return rpc_error(
                            id,
                            -32003,
                            "Forbidden: only bot owner or server admin can run bot config/memory/soul/skill commands",
                        );
                    }
                    if let Some(cid) = chat_id {
                        if !sc.allows_chat(cid) {
                            return rpc_error(
                                id,
                                -32003,
                                "Forbidden: caller is not an active member of target chat",
                            );
                        }
                    }
                    if let Some(s) = raw_sid {
                        if let Ok(Some(sess)) = self.inner.store.get_session(s) {
                            if !sc.allows_session(&sess) {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: caller does not own target session",
                                );
                            }
                            if chat_id.is_some() && sess.chat_id != chat_id {
                                return rpc_error(
                                    id,
                                    -32003,
                                    "Forbidden: session chat_id mismatch",
                                );
                            }
                        }
                    } else if chat_id.is_none() {
                        owned_sid = Some(format!("user_{}_acp_default", sc.user_id));
                    }
                }
                match self.execute_command_scoped(
                    owned_sid.as_deref(),
                    chat_id,
                    bot_id,
                    scope,
                    text,
                ) {
                    Ok((resolved_sid, out)) => {
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "session_id": resolved_sid, "outcome": out } })
                    }
                    Err(TelegramError::PermissionDenied(msg)) => rpc_error(id, -32003, &msg),
                    Err(e) => rpc_error(id, -32000, &e.to_string()),
                }
            }
            _ => rpc_error(id, -32601, &format!("Method '{method}' not found")),
        }
    }
}

// ============================================================================
// Private Helpers
// ============================================================================

const MAX_RECORDED_TURN_EVENTS: usize = 1_024;

async fn emit_event(tx: &mpsc::Sender<HermesEvent>, log: &mut Vec<HermesEvent>, ev: HermesEvent) {
    if log.len() >= MAX_RECORDED_TURN_EVENTS {
        let is_terminal = matches!(
            ev,
            HermesEvent::Done { .. }
                | HermesEvent::Error { .. }
                | HermesEvent::ApprovalRequired { .. }
                | HermesEvent::CommandResult { .. }
                | HermesEvent::InlineButtons { .. }
        );
        if is_terminal {
            let keep = MAX_RECORDED_TURN_EVENTS.saturating_sub(1);
            let excess = log.len().saturating_sub(keep);
            if excess > 0 {
                log.drain(..excess);
            }
            log.push(ev.clone());
        }
    } else {
        log.push(ev.clone());
    }
    let _ = tx.send(ev).await;
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn scope_key_for(chat_id: i64, bot_id: &str) -> String {
    format!("{chat_id}:{bot_id}")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn tiers_from_assembled(assembled: &AssembledPrompt) -> Vec<SystemPromptTier> {
    let mut tiers = Vec::new();
    if !assembled.tier1_stable.content.trim().is_empty() {
        tiers.push(SystemPromptTier {
            label: "tier1_stable".into(),
            text: assembled.tier1_stable.content.clone(),
            cache_ephemeral: assembled.tier1_stable.cache_control.is_some(),
        });
    }
    if !assembled.tier2_context.content.trim().is_empty() {
        tiers.push(SystemPromptTier {
            label: "tier2_context".into(),
            text: assembled.tier2_context.content.clone(),
            cache_ephemeral: assembled.tier2_context.cache_control.is_some(),
        });
    }
    if !assembled.tier3_volatile.content.trim().is_empty() {
        tiers.push(SystemPromptTier::volatile(
            "tier3_volatile",
            assembled.tier3_volatile.content.clone(),
        ));
    }
    tiers
}

fn parse_record_tool_calls(tool_calls_json: Option<&str>) -> Vec<ProviderToolCall> {
    tool_calls_json
        .and_then(|s| serde_json::from_str::<Vec<ProviderToolCall>>(s).ok())
        .unwrap_or_default()
}

/// Repairs persisted or compacted `AppendMessageRequest` sequences so every assistant message with
/// `tool_calls_json` is immediately followed by matching `role == "tool"` responses for every
/// `tool_call_id`, and no orphaned or duplicate `role == "tool"` messages remain.
fn repair_append_messages_tool_pairing(
    messages: &[AppendMessageRequest],
) -> (Vec<AppendMessageRequest>, bool) {
    struct PendingSlot {
        orig_id: String,
        effective_id: String,
        tool_name: String,
        matched_idx: Option<usize>,
        matched_contiguous: bool,
    }

    let mut out = Vec::with_capacity(messages.len());
    let mut consumed_tool_indices = HashSet::<usize>::new();
    let mut used_call_ids = HashSet::<String>::new();
    let mut changed = false;

    for idx in 0..messages.len() {
        if consumed_tool_indices.contains(&idx) {
            continue;
        }
        let msg = &messages[idx];
        match msg.role.as_str() {
            "tool" => {
                // Orphan tool message without a preceding matching assistant tool call.
                changed = true;
            }
            "assistant" => {
                let mut tool_calls = parse_record_tool_calls(msg.tool_calls_json.as_deref());
                if tool_calls.is_empty() {
                    out.push(msg.clone());
                    continue;
                }

                let mut asst = msg.clone();
                let mut calls_modified = false;
                let mut slots: Vec<PendingSlot> = Vec::with_capacity(tool_calls.len());

                for (tc_idx, tc) in tool_calls.iter_mut().enumerate() {
                    let orig_id = tc.id.trim().to_string();
                    let effective_id = if orig_id.is_empty() {
                        calls_modified = true;
                        let base = format!("call_{tc_idx}");
                        if !used_call_ids.contains(&base) {
                            base
                        } else {
                            let mut cand = format!("call_{idx}_{tc_idx}");
                            let mut suffix = 1usize;
                            while used_call_ids.contains(&cand) {
                                cand = format!("call_{idx}_{tc_idx}_{suffix}");
                                suffix += 1;
                            }
                            cand
                        }
                    } else if used_call_ids.contains(&orig_id) {
                        calls_modified = true;
                        let mut cand = format!("{orig_id}_r{idx}_{tc_idx}");
                        let mut suffix = 1usize;
                        while used_call_ids.contains(&cand) {
                            cand = format!("{orig_id}_r{idx}_{tc_idx}_{suffix}");
                            suffix += 1;
                        }
                        cand
                    } else {
                        if tc.id != orig_id {
                            calls_modified = true;
                        }
                        orig_id.clone()
                    };
                    tc.id = effective_id.clone();
                    used_call_ids.insert(effective_id.clone());
                    slots.push(PendingSlot {
                        orig_id,
                        effective_id,
                        tool_name: tc.name.clone(),
                        matched_idx: None,
                        matched_contiguous: false,
                    });
                }

                if calls_modified {
                    changed = true;
                    asst.tool_calls_json = serde_json::to_string(&tool_calls).ok();
                }
                let session_id = asst.session_id.clone();
                let asst_created_at = asst.created_at;
                out.push(asst);

                // Pass 1: match contiguous `role == "tool"` messages immediately after assistant.
                let mut contiguous_order: Vec<(usize, usize)> = Vec::new();
                let mut j = idx + 1;
                while j < messages.len() && messages[j].role == "tool" {
                    if !consumed_tool_indices.contains(&j) {
                        let tid = messages[j]
                            .tool_call_id
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("");
                        let tname = messages[j]
                            .tool_name
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("");
                        let matched_slot = if !tid.is_empty() {
                            slots.iter().position(|s| {
                                s.matched_idx.is_none()
                                    && (s.orig_id == tid
                                        || (s.orig_id.is_empty() && s.effective_id == tid))
                            })
                        } else {
                            slots
                                .iter()
                                .position(|s| {
                                    s.matched_idx.is_none()
                                        && !tname.is_empty()
                                        && s.tool_name == tname
                                })
                                .or_else(|| {
                                    slots.iter().position(|s| {
                                        s.matched_idx.is_none() && s.orig_id.is_empty()
                                    })
                                })
                                .or_else(|| slots.iter().position(|s| s.matched_idx.is_none()))
                        };

                        consumed_tool_indices.insert(j);
                        if let Some(slot_idx) = matched_slot {
                            slots[slot_idx].matched_idx = Some(j);
                            slots[slot_idx].matched_contiguous = true;
                            contiguous_order.push((slot_idx, j));
                        } else {
                            changed = true;
                        }
                    }
                    j += 1;
                }

                // Pass 2: rescue any late/out-of-order matching `role == "tool"` record written after
                // a concurrent user turn, unless shadowed by a later assistant reusing the same ID.
                if slots.iter().any(|s| s.matched_idx.is_none()) {
                    let mut shadowed_ids = HashSet::<String>::new();
                    for k in j..messages.len() {
                        if consumed_tool_indices.contains(&k) {
                            continue;
                        }
                        if messages[k].role == "assistant" {
                            for later_tc in
                                parse_record_tool_calls(messages[k].tool_calls_json.as_deref())
                            {
                                let lid = later_tc.id.trim();
                                if !lid.is_empty() {
                                    shadowed_ids.insert(lid.to_string());
                                }
                            }
                        } else if messages[k].role == "tool" {
                            let tid = messages[k]
                                .tool_call_id
                                .as_deref()
                                .map(str::trim)
                                .unwrap_or("");
                            if !tid.is_empty() && !shadowed_ids.contains(tid) {
                                if let Some(slot_idx) = slots
                                    .iter()
                                    .position(|s| s.matched_idx.is_none() && s.orig_id == tid)
                                {
                                    slots[slot_idx].matched_idx = Some(k);
                                    consumed_tool_indices.insert(k);
                                    changed = true;
                                }
                            }
                        }
                    }
                }

                for (slot_idx, msg_idx) in contiguous_order {
                    let mut tool_rec = messages[msg_idx].clone();
                    let expected_id = slots[slot_idx].effective_id.clone();
                    if tool_rec.tool_call_id.as_deref() != Some(expected_id.as_str()) {
                        tool_rec.tool_call_id = Some(expected_id);
                        changed = true;
                    }
                    if tool_rec
                        .tool_name
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .is_empty()
                        && !slots[slot_idx].tool_name.is_empty()
                    {
                        tool_rec.tool_name = Some(slots[slot_idx].tool_name.clone());
                    }
                    out.push(tool_rec);
                }

                for slot in slots {
                    if slot.matched_contiguous {
                        continue;
                    }
                    if let Some(msg_idx) = slot.matched_idx {
                        let mut tool_rec = messages[msg_idx].clone();
                        tool_rec.tool_call_id = Some(slot.effective_id);
                        if tool_rec
                            .tool_name
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty()
                            && !slot.tool_name.is_empty()
                        {
                            tool_rec.tool_name = Some(slot.tool_name);
                        }
                        out.push(tool_rec);
                    } else {
                        changed = true;
                        let content =
                            providers::build_interrupted_tool_result_content(&slot.tool_name);
                        out.push(AppendMessageRequest {
                            id: None,
                            session_id: session_id.clone(),
                            role: "tool".into(),
                            content: content.clone(),
                            reasoning: None,
                            tool_calls_json: None,
                            tool_call_id: Some(slot.effective_id),
                            tool_name: Some(slot.tool_name),
                            token_count: estimate_tokens(&content) as i64,
                            created_at: asst_created_at,
                        });
                    }
                }
            }
            _ => {
                out.push(msg.clone());
            }
        }
    }

    (out, changed)
}

fn repair_message_records_tool_pairing(
    records: &[MessageRecord],
) -> (Vec<AppendMessageRequest>, bool) {
    let as_reqs: Vec<AppendMessageRequest> = records
        .iter()
        .map(|rec| AppendMessageRequest {
            id: Some(rec.id.clone()),
            session_id: rec.session_id.clone(),
            role: rec.role.clone(),
            content: rec.content.clone(),
            reasoning: rec.reasoning.clone(),
            tool_calls_json: rec.tool_calls_json.clone(),
            tool_call_id: rec.tool_call_id.clone(),
            tool_name: rec.tool_name.clone(),
            token_count: rec.token_count,
            created_at: Some(rec.created_at),
        })
        .collect();
    repair_append_messages_tool_pairing(&as_reqs)
}

fn records_to_provider_messages(
    records: &[MessageRecord],
    current_user_msg_id: &str,
    expanded_current_prompt: &str,
) -> Vec<ProviderChatMessage> {
    let mut out = Vec::with_capacity(records.len());
    for rec in records {
        let content = if rec.id == current_user_msg_id {
            expanded_current_prompt.to_string()
        } else {
            rec.content.clone()
        };
        match rec.role.as_str() {
            "system" => out.push(ProviderChatMessage {
                role: ProviderMessageRole::System,
                content,
                reasoning: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                name: None,
                cache_control: None,
                images: Vec::new(),
                audio: Vec::new(),
                phase: None,
            }),
            "user" => out.push(ProviderChatMessage::user(content)),
            "tool" => out.push(ProviderChatMessage::tool_result(
                rec.tool_call_id.clone().unwrap_or_default(),
                rec.tool_name.clone().unwrap_or_else(|| "tool".into()),
                content,
            )),
            "assistant" => {
                let tool_calls: Vec<ProviderToolCall> = rec
                    .tool_calls_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                if tool_calls.is_empty() {
                    let mut msg = ProviderChatMessage::assistant(content);
                    msg.reasoning = rec.reasoning.clone();
                    out.push(msg);
                } else {
                    out.push(ProviderChatMessage::assistant_with_tools(
                        content,
                        tool_calls,
                        rec.reasoning.clone(),
                    ));
                }
            }
            _ => out.push(ProviderChatMessage::user(content)),
        }
    }
    providers::sanitize_provider_messages(&out).0
}

const GRACE_SYNTHESIS_NOTICE: &str = "[System Notice] Tool iteration budget reached (safety step ceiling). Do NOT call any more tools; clearly state that the turn paused at the automatic step ceiling, summarize everything verified and accomplished so far, and state the exact next step so execution can resume cleanly without repeating work.";
const EMPTY_RESPONSE_RECOVERY_NUDGE: &str = "You just completed tool execution above; now provide a clear, complete final response based on the results.";

fn is_placeholder_default_model(model: &str) -> bool {
    let trimmed = model.trim();
    trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "deepseek-flash" | "hermes-local-v1" | "default" | "auto"
        )
        || trimmed == "默认模型"
}

fn sha256_hex(input: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(input.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn build_non_fatal_tool_error_envelope(tool_name: &str, err_msg: &str) -> String {
    json!({
        "ok": false,
        "action_executed": false,
        "tool": tool_name,
        "error": err_msg,
        "hint": "This tool call FAILED and did NOT perform the requested action. Do NOT claim the action succeeded or fabricate live status. Fix the arguments or try a verified alternative tool; if still unable to execute, honestly report the failure and exact error message to the user."
    })
    .to_string()
}

fn strip_markdown_code_fence(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        if let Some(end_idx) = after_lang.rfind("```") {
            return after_lang[..end_idx].trim();
        }
        return after_lang.trim();
    }
    if let Some(fence_start) = trimmed.find("```") {
        let after_open = &trimmed[fence_start + 3..];
        if let Some(nl_idx) = after_open.find('\n') {
            let body = &after_open[nl_idx + 1..];
            if let Some(end_idx) = body.rfind("```") {
                return body[..end_idx].trim();
            }
        }
    }
    trimmed
}

fn extract_outer_json_span(input: &str) -> Option<&str> {
    let mut start_byte: Option<usize> = None;
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for (byte_idx, ch) in input.char_indices() {
        if start_byte.is_none() {
            if ch == '{' {
                start_byte = Some(byte_idx);
                stack.push('}');
            } else if ch == '[' {
                start_byte = Some(byte_idx);
                stack.push(']');
            }
            continue;
        }

        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                if stack.last().copied() == Some(ch) {
                    stack.pop();
                    if stack.is_empty() {
                        if let Some(start) = start_byte {
                            return Some(&input[start..byte_idx + ch.len_utf8()]);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Fallback to widest open..close span if braces were slightly imbalanced.
    if let Some(start) = start_byte {
        let first_ch = input[start..].chars().next()?;
        let close_ch = if first_ch == '{' { '}' } else { ']' };
        if let Some(end) = input.rfind(close_ch) {
            if end > start {
                return Some(&input[start..=end]);
            }
        }
    }
    None
}

fn strip_trailing_json_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }

    out
}

fn repair_tool_call_arguments_with_depth(
    raw: &str,
    depth: usize,
) -> std::result::Result<Value, String> {
    if depth > 2 {
        return Err("Nested JSON string exceeded repair depth limit".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }

    let resolve_parsed = |val: Value| -> std::result::Result<Value, String> {
        match val {
            Value::Null => Ok(json!({})),
            Value::String(inner) => {
                let inner_trimmed = inner.trim();
                if inner_trimmed.is_empty() {
                    Ok(json!({}))
                } else if inner_trimmed.starts_with('{')
                    || inner_trimmed.starts_with('[')
                    || inner_trimmed.starts_with("```")
                {
                    repair_tool_call_arguments_with_depth(inner_trimmed, depth + 1)
                } else {
                    Err("Tool arguments string did not contain a JSON object".to_string())
                }
            }
            other => Ok(other),
        }
    };

    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return resolve_parsed(v);
    }

    let unfenced = strip_markdown_code_fence(trimmed);
    if let Ok(v) = serde_json::from_str::<Value>(unfenced) {
        return resolve_parsed(v);
    }

    let cleaned_unfenced = strip_trailing_json_commas(unfenced);
    if let Ok(v) = serde_json::from_str::<Value>(&cleaned_unfenced) {
        return resolve_parsed(v);
    }

    if let Some(span) = extract_outer_json_span(unfenced) {
        if let Ok(v) = serde_json::from_str::<Value>(span) {
            return resolve_parsed(v);
        }
        let cleaned_span = strip_trailing_json_commas(span);
        if let Ok(v) = serde_json::from_str::<Value>(&cleaned_span) {
            return resolve_parsed(v);
        }
    }

    Err(serde_json::from_str::<Value>(trimmed)
        .expect_err("failed parse after repair fallback")
        .to_string())
}

pub(crate) fn repair_tool_call_arguments(raw: &str) -> std::result::Result<Value, String> {
    repair_tool_call_arguments_with_depth(raw, 0)
}

fn write_canonical_json(val: &Value, out: &mut String) {
    match val {
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\"")));
                out.push(':');
                write_canonical_json(v, out);
            }
            out.push('}');
        }
        Value::Array(arr) => {
            out.push('[');
            for (idx, item) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        scalar => {
            out.push_str(&serde_json::to_string(scalar).unwrap_or_else(|_| "null".into()));
        }
    }
}

pub(crate) fn canonicalize_json(val: &Value) -> String {
    let mut out = String::new();
    write_canonical_json(val, &mut out);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolCallSignature {
    tool_name: String,
    canonical_args: String,
    result_hash: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GuardrailEval {
    stubbed_output: Option<String>,
    warning_messages: Vec<String>,
    short_circuit: bool,
}

/// Normalizes volatile timing and snapshot-revision substrings out of tool output before hashing
/// in [`ToolGuardrailTracker`] so repeated identical browser actions or multi-tool cycles whose
/// only difference is `(42ms)` vs `(43ms)`, `"duration_ms": 42`, or `Snapshot rev: 7` are
/// accurately detected as stalls instead of escaping deduplication forever.
fn normalize_tool_output_for_guardrail_hash(raw: &str) -> String {
    const VOLATILE_JSON_KEYS: &[&str] = &[
        "\"duration_ms\"",
        "\"elapsed_ms\"",
        "\"total_ms\"",
        "\"ms_since_mutation\"",
        "\"timestamp_ms\"",
        "\"captured_at_ms\"",
        "\"updated_at_ms\"",
        "\"snapshot_rev\"",
    ];
    const SNAPSHOT_REV_PREFIX: &str = "Snapshot rev: ";

    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut last_copied = 0usize;
    let mut i = 0usize;

    while i < len {
        match bytes[i] {
            b'(' => {
                // Match `(<digits>ms)` or `(<digits> ms)`
                let mut j = i + 1;
                while j < len && bytes[j] == b' ' {
                    j += 1;
                }
                let digit_start = j;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > digit_start {
                    while j < len && bytes[j] == b' ' {
                        j += 1;
                    }
                    if j + 2 <= len && &bytes[j..j + 2] == b"ms" {
                        j += 2;
                        while j < len && bytes[j] == b' ' {
                            j += 1;
                        }
                        if j < len && bytes[j] == b')' {
                            out.push_str(&raw[last_copied..i]);
                            out.push_str("(<ms>)");
                            i = j + 1;
                            last_copied = i;
                            continue;
                        }
                    }
                }
                i += 1;
            }
            b',' => {
                // Match `, <digits>ms)` e.g. `(matched, 42ms)`
                let mut j = i + 1;
                while j < len && bytes[j] == b' ' {
                    j += 1;
                }
                let digit_start = j;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > digit_start {
                    while j < len && bytes[j] == b' ' {
                        j += 1;
                    }
                    if j + 2 <= len && &bytes[j..j + 2] == b"ms" {
                        j += 2;
                        while j < len && bytes[j] == b' ' {
                            j += 1;
                        }
                        if j < len && bytes[j] == b')' {
                            out.push_str(&raw[last_copied..i]);
                            out.push_str(", <ms>)");
                            i = j + 1;
                            last_copied = i;
                            continue;
                        }
                    }
                }
                i += 1;
            }
            b'"' => {
                // Match `"duration_ms": 42` / `"elapsed_ms":43` etc.
                let mut matched_key: Option<&str> = None;
                for &key in VOLATILE_JSON_KEYS {
                    let kb = key.as_bytes();
                    if i + kb.len() <= len && &bytes[i..i + kb.len()] == kb {
                        matched_key = Some(key);
                        break;
                    }
                }
                if let Some(key) = matched_key {
                    let mut j = i + key.len();
                    while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                        j += 1;
                    }
                    if j < len && bytes[j] == b':' {
                        j += 1;
                        while j < len && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                            j += 1;
                        }
                        if j < len && bytes[j] == b'-' {
                            j += 1;
                        }
                        let digit_start = j;
                        while j < len && bytes[j].is_ascii_digit() {
                            j += 1;
                        }
                        if j > digit_start {
                            if j < len && bytes[j] == b'.' {
                                let frac_start = j + 1;
                                let mut k = frac_start;
                                while k < len && bytes[k].is_ascii_digit() {
                                    k += 1;
                                }
                                if k > frac_start {
                                    j = k;
                                }
                            }
                            out.push_str(&raw[last_copied..i]);
                            out.push_str(key);
                            out.push_str(":<volatile>");
                            i = j;
                            last_copied = i;
                            continue;
                        }
                    }
                }
                i += 1;
            }
            b'S' => {
                // Match `Snapshot rev: <digits>`
                let pb = SNAPSHOT_REV_PREFIX.as_bytes();
                if i + pb.len() <= len && &bytes[i..i + pb.len()] == pb {
                    let mut j = i + pb.len();
                    let digit_start = j;
                    while j < len && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > digit_start {
                        out.push_str(&raw[last_copied..i]);
                        out.push_str("Snapshot rev: <rev>");
                        i = j;
                        last_copied = i;
                        continue;
                    }
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    if last_copied == 0 {
        raw.to_string()
    } else {
        out.push_str(&raw[last_copied..]);
        out
    }
}

#[derive(Debug, Default)]
struct ToolGuardrailTracker {
    history: Vec<ToolCallSignature>,
    seen_large_outputs: HashMap<String, (String, usize)>,
    browser_subagent_mode: bool,
}

impl ToolGuardrailTracker {
    fn new(browser_subagent_mode: bool) -> Self {
        Self {
            browser_subagent_mode,
            ..Self::default()
        }
    }

    fn record_and_evaluate(
        &mut self,
        call_id: &str,
        tool_name: &str,
        canonical_args: &str,
        raw_output: &str,
    ) -> GuardrailEval {
        let mut eval = GuardrailEval::default();
        let normalized_output = normalize_tool_output_for_guardrail_hash(raw_output);
        let result_hash = sha256_hex(&normalized_output);
        let char_count = raw_output.chars().count();

        if char_count >= 512 {
            if let Some((orig_call_id, orig_chars)) = self.seen_large_outputs.get(&result_hash) {
                let short_hash = &result_hash[..12.min(result_hash.len())];
                eval.stubbed_output = Some(format!(
                    "[Duplicate output stub: {orig_chars} chars identical to earlier call_id `{orig_call_id}` (sha256:{short_hash}). Refer to `{orig_call_id}` above.]"
                ));
            } else {
                self.seen_large_outputs
                    .insert(result_hash.clone(), (call_id.to_string(), char_count));
            }
        }

        let new_sig = ToolCallSignature {
            tool_name: tool_name.to_string(),
            canonical_args: canonical_args.to_string(),
            result_hash,
        };
        self.history.push(new_sig);

        let streak = if let Some(last_sig) = self.history.last() {
            self.history
                .iter()
                .rev()
                .take_while(|sig| *sig == last_sig)
                .count()
        } else {
            0
        };

        let is_process_poll = tool_name == "process_poll";
        let is_browser_inspect =
            matches!(tool_name, "browser_snapshot" | "browser_wait_for" | "browser_wait");
        let same_tool_streak = if is_process_poll || is_browser_inspect {
            self.history
                .iter()
                .rev()
                .take_while(|sig| sig.tool_name == tool_name)
                .count()
        } else {
            0
        };

        if streak >= 8 {
            eval.warning_messages.push(
                "[Guardrail Warning: Identical tool call repeated 8 times with identical results. Stopping tool loop and synthesizing final response.]"
                    .to_string(),
            );
            eval.short_circuit = true;
            return eval;
        }

        if is_process_poll && (streak == 2 || same_tool_streak == 3) {
            eval.warning_messages.push(
                "[Smart Wake-Up Hint: Avoid polling `process_poll` in a loop! Call `sleep_and_watch` with this `process_id` (`wake_on_exit=true`) and a `resume_goal` so you enter zero-token Active Sleep and wake automatically when ready.]"
                    .to_string(),
            );
        } else if is_browser_inspect && (streak == 2 || same_tool_streak == 3) {
            let hint = if self.browser_subagent_mode {
                "[Browser Control Hint: Repeated `browser_snapshot`/`browser_wait` detected with unchanged results. Instead: (1) check `⚡ Transient / Alert Messages`, `⚠️ Inline Validation Errors`, and `Active focus` telemetry from your previous action; (2) if a dropdown/input is `[readonly]`, use `browser_select` instead of `browser_type`; (3) if `Enter` had no effect, target the input/button directly via `browser_press_key` (with `ref_id`/`selector`) or `browser_click` on a submit control; (4) use `browser_extract_text` or `browser_snapshot` (`scope=\"subtree\"`/`\"full_page\"`) to inspect page state; (5) call `browser_health` only if the tab is genuinely frozen or crashed.]"
            } else {
                "[Browser Control Hint: Repeated `browser_snapshot`/`browser_wait_for`/`browser_wait` detected with unchanged results. Do NOT call `sleep_and_watch` for static forms or short (<20s) UI actions! Instead: (1) check `⚡ Transient / Alert Messages` and `⚠️ Inline Validation Errors` from your previous action; (2) if a dropdown/input is `[readonly]`, use `browser_select_option` (or `browser_select`) instead of `browser_type`; (3) use `browser_evaluate` to inspect component/table state; (4) call `browser_health` only if the tab is genuinely frozen or crashed. Reserve `sleep_and_watch` strictly for genuinely long (>=20s) streaming/generation/download tasks.]"
            };
            eval.warning_messages.push(hint.to_string());
        }

        if streak == 3 || streak == 5 {
            eval.warning_messages.push(format!(
                "[Guardrail Warning: You called this exact tool with identical arguments and got the same result {streak} times. Change approach, try an alternative selector/tool, or verify via `browser_health`.]"
            ));
        }

        if let Some((period, repeats)) = detect_multi_tool_cycle(&self.history) {
            if repeats >= 5 {
                eval.warning_messages.push(format!(
                    "[Guardrail Warning: Detected a repeating {period}-step tool call cycle ({repeats} repetitions). Stopping runaway loop and synthesizing final response.]"
                ));
                eval.short_circuit = true;
            } else if repeats == 2 || repeats == 3 {
                eval.warning_messages.push(format!(
                    "[Guardrail Warning: Detected a repeating {period}-step tool call cycle ({repeats} repetitions). Break the cycle by changing approach, trying an alternative tool, or finishing your answer.]"
                ));
            }
        }

        eval
    }
}

/// Non-destructively compacts stale older browser DOM snapshot tool outputs on the outbound
/// `ProviderRequest` message list: keeps the `keep_recent` most recent snapshot-bearing browser
/// tool results completely intact, and compacts older ones to their action summary, URL/title,
/// and ALL transient alerts / inline errors / dialogs so prompt tokens stay tight without ever
/// dropping important state or error messages.
fn compact_stale_browser_snapshots(
    messages: &[ProviderChatMessage],
    keep_recent: usize,
) -> Vec<ProviderChatMessage> {
    let snapshot_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            if m.role == ProviderMessageRole::Tool
                && m.name
                    .as_deref()
                    .is_some_and(|n| n.starts_with("browser_") && n != "browser_subagent")
                && !fabushi_harness::brand_preamble::contains_untrusted_content_banner(&m.content)
                && m.content.len() > 700
                && m.content.contains("Interactive controls (")
            {
                Some(i)
            } else {
                None
            }
        })
        .collect();

    if snapshot_indices.len() <= keep_recent {
        return messages.to_vec();
    }

    let compact_upto = snapshot_indices.len() - keep_recent;
    let to_compact: std::collections::HashSet<usize> =
        snapshot_indices[..compact_upto].iter().copied().collect();

    messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            if !to_compact.contains(&i) {
                return m.clone();
            }
            let mut cloned = m.clone();
            cloned.content = summarize_compacted_browser_snapshot(&m.content);
            cloned
        })
        .collect()
}

fn summarize_compacted_browser_snapshot(raw: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut in_important_section = false;
    let mut omitted_controls = 0usize;

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if line_idx == 0 && !trimmed.is_empty() {
            kept.push(line.to_string());
            continue;
        }
        if trimmed.starts_with("URL:")
            || trimmed.starts_with("Title:")
            || trimmed.starts_with("⚠️ Active Browser Dialog:")
            || trimmed.starts_with("⚠️ Active element")
            || trimmed.starts_with("⚠️ Field value")
            || trimmed.starts_with("  1.")
            || trimmed.starts_with("  2.")
            || trimmed.starts_with("  3.")
            || trimmed.starts_with("  4.")
            || trimmed.starts_with("  5.")
        {
            in_important_section = false;
            kept.push(line.to_string());
            continue;
        }
        if trimmed.starts_with("⚡ Transient / Alert Messages")
            || trimmed.starts_with("⚠️ Inline Validation Errors")
        {
            in_important_section = true;
            kept.push(line.to_string());
            continue;
        }
        if in_important_section {
            if trimmed.starts_with("- ") {
                kept.push(line.to_string());
                continue;
            } else {
                in_important_section = false;
            }
        }
        if trimmed.starts_with("- [el_") {
            omitted_controls += 1;
        }
    }

    if omitted_controls > 0 {
        kept.push(format!(
            "[Older DOM snapshot compacted: {omitted_controls} interactive controls & excerpt omitted; rely on the latest browser snapshot below]"
        ));
    } else {
        kept.push(
            "[Older DOM snapshot compacted; rely on the latest browser snapshot below]".to_string(),
        );
    }
    kept.join("\n")
}

fn detect_multi_tool_cycle(history: &[ToolCallSignature]) -> Option<(usize, usize)> {
    let n = history.len();
    for period in 2..=4 {
        if n < period * 2 {
            continue;
        }
        let pattern = &history[n - period..n];
        if pattern.iter().all(|sig| sig == &pattern[0]) {
            continue;
        }
        let mut repeats = 1usize;
        let mut offset = period;
        while n >= offset + period {
            if &history[n - offset - period..n - offset] == pattern {
                repeats += 1;
                offset += period;
            } else {
                break;
            }
        }
        if repeats >= 2 {
            return Some((period, repeats));
        }
    }
    None
}

/// Non-destructively attaches projected Mini-App provenance metadata (`raw_tool_name`,
/// `miniapp_title`, `bot_username`, `short_name`) onto emitted `HermesEvent::ToolStart`
/// arguments so Desktop/Server UIs can render human-friendly step labels without altering
/// the actual arguments passed into tool execution.
pub fn enrich_tool_start_args_for_event(
    tool_name: &str,
    start_args: &Value,
    projected: &[fabushi_harness::miniapp::ProjectedMiniAppTool],
) -> Value {
    let Some(proj) = fabushi_harness::miniapp::resolve_projected_tool(tool_name, projected) else {
        return start_args.clone();
    };
    let mut enriched = start_args.clone();
    if let Some(obj) = enriched.as_object_mut() {
        obj.entry("raw_tool_name".to_string())
            .or_insert_with(|| Value::String(proj.tool_name.clone()));
        obj.entry("miniapp_title".to_string())
            .or_insert_with(|| Value::String(proj.app_title.clone()));
        obj.entry("bot_username".to_string())
            .or_insert_with(|| Value::String(proj.bot_username.clone()));
        obj.entry("short_name".to_string())
            .or_insert_with(|| Value::String(proj.short_name.clone()));
        enriched
    } else {
        json!({
            "raw_arguments": enriched,
            "raw_tool_name": proj.tool_name,
            "miniapp_title": proj.app_title,
            "bot_username": proj.bot_username,
            "short_name": proj.short_name,
        })
    }
}

/// Resolves the hard outer wall-clock timeout for a Hermes tool call so a hung OS AX/CUA or
/// single-step browser RPC can never freeze a turn forever.
///
/// Returns `None` for interactive human-takeover tools, sleep/watch, shell/script execution
/// (which enforce their own timeouts), and delegated subagents.
pub(crate) fn resolve_tool_execution_timeout(tool_name: &str) -> Option<Duration> {
    let norm = tool_name.trim().to_ascii_lowercase();
    match norm.as_str() {
        // Human-blocking takeover / clarification / reactive sleep / self-timed tools.
        "browser_request_takeover"
        | "miniapp_request_takeover"
        | "human_assist_qr"
        | "vault_request_card"
        | "clarify"
        | "sleep_and_watch"
        | "terminal"
        | "execute_code"
        | "process_exec"
        | "computer_exec"
        | "browser_subagent"
        | "delegate_task"
        | "workflow_manage"
        | "distill_automation_workflow"
        | "miniapp_request_official_review" => None,
        // Fast desktop CUA inspection tools.
        "computer_window_state"
        | "computer_windows"
        | "computer_list"
        | "computer_status"
        | "computer_capabilities"
        | "computer_screen"
        | "computer_clipboard" => Some(Duration::from_secs(30)),
        // Desktop CUA action / verification tools.
        "computer_use"
        | "computer_run_steps"
        | "computer_launch_app"
        | "computer_window_manage"
        | "computer_invoke_menu"
        | "computer_verify_state" => Some(Duration::from_secs(60)),
        // Multi-step scripts and large file downloads need a wider active execution budget.
        "browser_download" | "browser_code" | "browser_js" | "browser_run" => {
            Some(Duration::from_secs(180))
        }
        // Single-step built-in browser tools (excluding takeover/subagent above).
        _ if norm.starts_with("browser_") => Some(Duration::from_secs(90)),
        _ => None,
    }
}

/// Runs `fut` with an active execution timeout `limit` that **pauses** while `human_wait_counter`
/// is non-zero (e.g. while `OriginApprovalGate` or `request_structured_takeover_and_wait` is
/// waiting on user interaction).
///
/// An optional `hard_ceiling` bounds total elapsed wait ONLY when explicitly supplied and only
/// once `human_wait_counter == 0`; interactive browser tool calls pass `None` so domain whitelist
/// approvals never expire while waiting on the user (explicit turn cancellation, session close,
/// or user denial still abort immediately).
async fn run_with_pausable_timeout<T, F>(
    limit: Duration,
    hard_ceiling: Option<Duration>,
    human_wait_counter: Option<Arc<std::sync::atomic::AtomicUsize>>,
    fut: F,
) -> std::result::Result<T, ()>
where
    F: std::future::Future<Output = T>,
{
    let tick_ms = limit.as_millis().clamp(10, 250) as u64;
    let tick = Duration::from_millis(tick_ms);
    let started = tokio::time::Instant::now();
    let hard_deadline = hard_ceiling.map(|hc| started + hc.max(limit));
    let mut active_elapsed = Duration::ZERO;
    let mut last_tick = started;
    let mut was_waiting_on_human = human_wait_counter
        .as_ref()
        .is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst) > 0);
    let mut interval = tokio::time::interval(tick);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick so the loop ticks at `tick` intervals.
    interval.tick().await;

    tokio::pin!(fut);
    loop {
        tokio::select! {
            biased;
            res = &mut fut => return Ok(res),
            now = interval.tick() => {
                let delta = now.saturating_duration_since(last_tick);
                last_tick = now;
                let waiting_on_human = human_wait_counter
                    .as_ref()
                    .is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst) > 0);
                if !waiting_on_human && !was_waiting_on_human {
                    // Clamp per-tick increment so OS sleep/wake jumps cannot spuriously exhaust
                    // the active execution budget in a single tick.
                    active_elapsed =
                        active_elapsed.saturating_add(delta.min(tick.saturating_mul(4)));
                }
                was_waiting_on_human = waiting_on_human;
                let hit_hard_ceiling =
                    !waiting_on_human && hard_deadline.is_some_and(|dl| now >= dl);
                if active_elapsed >= limit || hit_hard_ceiling {
                    return Err(());
                }
            }
        }
    }
}

async fn execute_tool_call_with_timeout_guard(
    call: &HermesToolCall,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let effective_name = if call.name == fabushi_harness::tools::catalog::META_TOOL_CALL {
        call.arguments
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(call.name.as_str())
    } else {
        call.name.as_str()
    };

    let Some(limit) = resolve_tool_execution_timeout(effective_name) else {
        return HermesToolExecutor::execute_call(call, ctx).await;
    };

    let human_wait_counter = ctx
        .browser_sessions
        .as_ref()
        .map(|reg| reg.human_wait_counter());
    let started = std::time::Instant::now();
    match run_with_pausable_timeout(
        limit,
        None,
        human_wait_counter,
        HermesToolExecutor::execute_call(call, ctx),
    )
    .await
    {
        Ok(res) => res,
        Err(()) => {
            let hint = if effective_name.eq_ignore_ascii_case("computer_window_state") {
                " Hint: the target window may be busy or slow to answer Accessibility IPC; retry with capture_mode='vision' or include_accessibility_tree=false, or use built-in browser_* tools (`browser_navigate`, `browser_tabs`, `browser_request_takeover`) for web pages."
            } else if effective_name.starts_with("computer_") {
                " Hint: avoid repeatedly polling external desktop windows; use built-in browser_* tools for websites or inspect window status before retrying."
            } else if effective_name.eq_ignore_ascii_case("browser_download") {
                " Hint: for authenticated, blob:, or large media/ZIP downloads, pass the download button's `ref_id`/locator to `browser_download` for atomic click-and-download (or use `wait_for_browser_download=true` with a higher `timeout_ms` up to 180000), or inspect tab state via `browser_health`."
            } else if effective_name.starts_with("browser_") {
                " Hint: check tab responsiveness via `browser_health`, verify the active tab via `browser_tabs(action=\"list\")`, or check whether a pending domain approval / user takeover card needs attention before retrying."
            } else {
                ""
            };
            HermesToolResult::err(
                &call.name,
                format!(
                    "[timeout] Tool '{effective_name}' exceeded the {}s execution limit and was aborted to keep the turn responsive.{hint}",
                    limit.as_secs()
                ),
            )
            .with_call_id(call.id.clone())
            .with_duration(started.elapsed().as_millis() as u64)
        }
    }
}

fn hash_json_value(value: &Value, hasher: &mut DefaultHasher) {
    match value {
        Value::Null => 0u8.hash(hasher),
        Value::Bool(b) => {
            1u8.hash(hasher);
            b.hash(hasher);
        }
        Value::Number(n) => {
            2u8.hash(hasher);
            if let Some(u) = n.as_u64() {
                0u8.hash(hasher);
                u.hash(hasher);
            } else if let Some(i) = n.as_i64() {
                1u8.hash(hasher);
                i.hash(hasher);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(hasher);
                f.to_bits().hash(hasher);
            }
        }
        Value::String(s) => {
            3u8.hash(hasher);
            s.hash(hasher);
        }
        Value::Array(arr) => {
            4u8.hash(hasher);
            arr.len().hash(hasher);
            for item in arr {
                hash_json_value(item, hasher);
            }
        }
        Value::Object(map) => {
            5u8.hash(hasher);
            map.len().hash(hasher);
            for (k, v) in map {
                k.hash(hasher);
                hash_json_value(v, hasher);
            }
        }
    }
}

// ============================================================================
// End-to-End Engine Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compact_stale_browser_snapshots_preserves_fabushi_untrusted_fences() {
        let mut msgs = Vec::new();
        for i in 0..4 {
            let forged = format!(
                "subagent_session_id: bsub_test_{i}\nInteractive controls (10/10):\n{}",
                "- [el_1] button 'Pay'\n".repeat(45)
            );
            let fenced = fabushi_harness::brand_preamble::untrusted_content(
                "browser_subagent_reply",
                &forged,
            );
            msgs.push(ProviderChatMessage {
                role: ProviderMessageRole::Tool,
                content: fenced,
                reasoning: None,
                tool_calls: Vec::new(),
                tool_call_id: Some(format!("call_sub_{i}")),
                name: Some("browser_subagent".to_string()),
                images: Vec::new(),
                audio: Vec::new(),
                cache_control: None,
                phase: None,
            });
        }
        let compacted = compact_stale_browser_snapshots(&msgs, 2);
        assert_eq!(compacted.len(), msgs.len());
        for i in 0..4 {
            assert_eq!(compacted[i].content, msgs[i].content);
        }
    }

    #[tokio::test]
    async fn test_message_queue_cancel_notify_wakes_immediately() {
        let qm = MessageQueueManager::new();
        let flag = Arc::new(AtomicBool::new(false));
        qm.register_active_turn("sess_wake", Arc::clone(&flag));
        let notify = qm.cancel_notify();
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        assert!(qm.cancel_session("sess_wake"));
        assert!(flag.load(Ordering::SeqCst));
        tokio::time::timeout(Duration::from_millis(200), notified)
            .await
            .expect("cancel_notify must wake immediately without polling");
    }

    #[tokio::test]
    async fn test_global_cancel_signal_wakes_on_tool_context_cancel() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let ctx = HermesToolContext::new(dir.path());
        let notified = cancel_signal_notify().notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        ctx.cancel();
        assert!(ctx.is_cancelled());
        tokio::time::timeout(Duration::from_millis(200), notified)
            .await
            .expect("global cancel signal must wake immediately on HermesToolContext::cancel");
    }

    #[test]
    fn test_estimate_tool_specs_tokens_matches_unmemoized_formula() {
        let builtin = toolsets::find_tool_spec("read_file").expect("read_file spec");
        let tools = vec![
            ProviderToolSpec {
                name: builtin.name.clone(),
                description: builtin.description.clone(),
                parameters: builtin.parameters_schema.clone(),
            },
            ProviderToolSpec {
                name: "mcp_custom_lookup".to_string(),
                description: "Lookup an external ticket by ID".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": { "ticket_id": { "type": "string" } },
                    "required": ["ticket_id"]
                }),
            },
        ];
        let expected: u64 = tools
            .iter()
            .map(|spec| {
                let schema_len = serde_json::to_string(&spec.parameters)
                    .map(|s| estimate_tokens(&s))
                    .unwrap_or(16);
                (estimate_tokens(&spec.name) as u64)
                    .saturating_add(estimate_tokens(&spec.description) as u64)
                    .saturating_add(schema_len as u64)
                    .saturating_add(12)
            })
            .sum();
        assert_eq!(HermesEngine::estimate_tool_specs_tokens(&tools), expected);
        // Second call exercises dynamic & builtin cache hits.
        assert_eq!(HermesEngine::estimate_tool_specs_tokens(&tools), expected);
    }

    #[test]
    fn test_resolve_turn_tool_surface_cache_tracks_toolset_and_hydration_changes() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let engine = HermesEngine::open(dir.path().join("data"), dir.path()).expect("open engine");
        let req = HermesTurnRequest::new("inspect repository files");
        let ctx = HermesToolContext::new(dir.path());

        let (sig1, specs1, tools1, deferred1) = engine
            .resolve_turn_tool_surface_cached(&req, &ctx, None)
            .expect("first resolve");
        assert!(!specs1.is_empty());
        assert!(!tools1.is_empty());
        assert!(deferred1.is_some());

        // Unchanged toolsets/hydration must short-circuit with None.
        assert!(
            engine
                .resolve_turn_tool_surface_cached(&req, &ctx, Some(sig1))
                .is_none()
        );

        // Hydrating a deferred tool must invalidate surface signature while reusing cached catalog.
        if let Ok(mut hydrated) = ctx.hydrated_tools.write() {
            hydrated.insert("kanban_list_boards".to_string());
        }
        let (sig2, _, tools2, _) = engine
            .resolve_turn_tool_surface_cached(&req, &ctx, Some(sig1))
            .expect("hydration must refresh surface");
        assert_ne!(sig1, sig2);
        assert!(tools2.iter().any(|t| t.name == "kanban_list_boards"));

        // Disabling a toolset must invalidate the cached catalog fingerprint.
        if let Ok(mut reg) = ctx.toolsets.write() {
            reg.disable(ToolsetId::Kanban);
        }
        let (sig3, specs3, tools3, _) = engine
            .resolve_turn_tool_surface_cached(&req, &ctx, Some(sig2))
            .expect("toolset disable must invalidate catalog cache");
        assert_ne!(sig2, sig3);
        assert!(!specs3.iter().any(|s| s.name == "kanban_list_boards"));
        assert!(!tools3.iter().any(|t| t.name == "kanban_list_boards"));
    }

    #[test]
    fn test_extract_tool_result_vision_image_and_reattach_skips_synthetic_observations() {
        let jpeg_b64 = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgK";
        let data_url = format!("data:image/jpeg;base64,{jpeg_b64}");

        let window_structured = json!({
            "snapshot": {
                "pid": 9001,
                "window_id": 42,
                "title": "WeChat",
                "bounds": [120, 80, 960, 720],
                "frame_id": 11,
                "frame_data_url": data_url,
            },
            "frame_data_url": data_url,
        });
        let (caption, att) =
            extract_tool_result_vision_image("computer_window_state", Some(&window_structured))
                .expect("must extract multimodal image from window snapshot");
        assert_eq!(att.mime_type, "image/jpeg");
        assert_eq!(att.data_base64, jpeg_b64);
        assert!(caption.contains("pid=9001"));
        assert!(caption.contains("window_id=42"));
        assert!(caption.contains("window_bounds=[120,80,960,720]"));
        assert!(caption.contains("frame_id=11"));

        let screen_structured = json!({
            "stdout": json!({
                "summary": "Captured primary display (1512x982 logical, image 1512x982)"
            }).to_string(),
            "frame_data_url": data_url,
        });
        let (screen_cap, screen_att) =
            extract_tool_result_vision_image("computer_screen", Some(&screen_structured))
                .expect("must extract multimodal image from computer_screen");
        assert_eq!(screen_att.mime_type, "image/jpeg");
        assert!(screen_cap.contains("1512x982 logical"));

        // reattach_turn_images MUST attach user turn images to the real user message,
        // NOT overwrite the synthetic [COMPUTER_SCREENSHOT_OBSERVATION] message.
        let mut msgs = vec![
            ProviderChatMessage {
                role: ProviderMessageRole::User,
                content: "你打开微信帮回复高的消息".to_string(),
                reasoning: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                name: None,
                cache_control: None,
                images: Vec::new(),
                audio: Vec::new(),
                phase: None,
            },
            ProviderChatMessage {
                role: ProviderMessageRole::User,
                content: format!("{COMPUTER_SCREENSHOT_OBSERVATION_MARKER}\n{caption}"),
                reasoning: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                name: None,
                cache_control: None,
                images: vec![att.clone()],
                audio: Vec::new(),
                phase: None,
            },
        ];
        let user_img = ProviderImageAttachment {
            mime_type: "image/png".to_string(),
            data_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB".to_string(),
            filename: Some("user_upload.png".to_string()),
        };
        reattach_turn_images(&mut msgs, &[user_img.clone()]);
        assert_eq!(msgs[0].images.len(), 1);
        assert_eq!(msgs[0].images[0].filename.as_deref(), Some("user_upload.png"));
        assert_eq!(msgs[1].images.len(), 1);
        assert_eq!(msgs[1].images[0].mime_type, "image/jpeg");
    }

    #[test]
    fn test_guardrail_tracker_normalizes_volatile_timings_to_detect_streaks_and_cycles() {
        let a = "Pressed key 'Enter' (42ms)\nURL: https://search.google.com/search-console\nSnapshot rev: 7 (scope=viewport)\n{\"duration_ms\": 42, \"elapsed_ms\": 108, \"count\": 12} — 浏览器";
        let b = "Pressed key 'Enter' (43ms)\nURL: https://search.google.com/search-console\nSnapshot rev: 8 (scope=viewport)\n{\"duration_ms\": 59, \"elapsed_ms\": 119, \"count\": 12} — 浏览器";
        assert_eq!(
            normalize_tool_output_for_guardrail_hash(a),
            normalize_tool_output_for_guardrail_hash(b),
            "volatile timings and snapshot_rev must normalize identically"
        );
        let c = "Pressed key 'Enter' (43ms)\nURL: https://search.google.com/search-console\nSnapshot rev: 8 (scope=viewport)\n{\"duration_ms\": 59, \"elapsed_ms\": 119, \"count\": 13} — 浏览器";
        assert_ne!(
            normalize_tool_output_for_guardrail_hash(a),
            normalize_tool_output_for_guardrail_hash(c),
            "non-volatile numbers must remain distinct"
        );

        // Identical browser_press_key loop with fluctuating (40ms..47ms) timings must trigger warnings and short-circuit at 8.
        let mut streak_tracker = ToolGuardrailTracker::new(true);
        let mut saw_warn_3 = false;
        let mut saw_warn_5 = false;
        let mut short_circuited = false;
        for step in 1..=8 {
            let output = format!(
                "Pressed key 'Enter' ({}ms)\nURL: https://search.google.com/search-console\nSnapshot rev: {step} (scope=viewport)\n{}",
                40 + step,
                "- [el_1] input \"Inspect any URL\"\n".repeat(25)
            );
            let eval = streak_tracker.record_and_evaluate(
                &format!("call_{step}"),
                "browser_press_key",
                r#"{"key":"Enter"}"#,
                &output,
            );
            if step >= 2 {
                assert!(
                    eval.stubbed_output.is_some(),
                    "step {step} identical >=512 char output differing only by ms/rev must be stubbed"
                );
            }
            if step == 3 {
                saw_warn_3 = eval
                    .warning_messages
                    .iter()
                    .any(|w| w.contains("same result 3 times"));
            }
            if step == 5 {
                saw_warn_5 = eval
                    .warning_messages
                    .iter()
                    .any(|w| w.contains("same result 5 times"));
            }
            if step == 8 {
                short_circuited = eval.short_circuit;
            }
        }
        assert!(saw_warn_3, "expected streak==3 guardrail warning");
        assert!(saw_warn_5, "expected streak==5 guardrail warning");
        assert!(
            short_circuited,
            "expected streak==8 short_circuit even when elapsed_ms varies"
        );

        // Multi-tool 2-step cycle (browser_type + browser_press_key) with varying ms must short-circuit at 5 repeats.
        let mut cycle_tracker = ToolGuardrailTracker::new(true);
        let mut cycle_warn_2 = false;
        let mut cycle_short_circuit = false;
        for rep in 1..=5 {
            let type_out = format!(
                "Typed 24 char(s) into ref_id=el_1 ({}ms)\nSnapshot rev: {} (scope=viewport)",
                80 + rep,
                rep * 2
            );
            let _ = cycle_tracker.record_and_evaluate(
                &format!("t_{rep}"),
                "browser_type",
                r#"{"ref_id":"el_1","text":"https://example.com"}"#,
                &type_out,
            );
            let key_out = format!(
                "Pressed key 'Enter' ({}ms)\nSnapshot rev: {} (scope=viewport)",
                35 + rep,
                rep * 2 + 1
            );
            let eval = cycle_tracker.record_and_evaluate(
                &format!("k_{rep}"),
                "browser_press_key",
                r#"{"key":"Enter"}"#,
                &key_out,
            );
            if rep == 2 {
                cycle_warn_2 = eval
                    .warning_messages
                    .iter()
                    .any(|w| w.contains("repeating 2-step tool call cycle (2 repetitions)"));
            }
            if rep == 5 {
                cycle_short_circuit = eval.short_circuit;
            }
        }
        assert!(cycle_warn_2, "expected period-2 cycle warning on repeat 2");
        assert!(
            cycle_short_circuit,
            "expected period-2 cycle short_circuit on repeat 5 despite fluctuating ms"
        );
    }

    #[test]
    fn test_guardrail_tracker_browser_subagent_hints_align_with_allowlist() {
        let mut subagent_tracker = ToolGuardrailTracker::new(true);
        let _ = subagent_tracker.record_and_evaluate(
            "w1",
            "browser_wait",
            r#"{"text_contains":"Indexing"}"#,
            "Wait condition timed out (5001ms)\nSnapshot rev: 1 (scope=viewport)",
        );
        let eval = subagent_tracker.record_and_evaluate(
            "w2",
            "browser_wait",
            r#"{"text_contains":"Indexing"}"#,
            "Wait condition timed out (5004ms)\nSnapshot rev: 2 (scope=viewport)",
        );
        let hint = eval
            .warning_messages
            .iter()
            .find(|m| m.contains("Browser Control Hint"))
            .expect("expected Browser Control Hint on repeated browser_wait");
        assert!(
            !hint.contains("browser_evaluate"),
            "subagent hint must NEVER suggest denied browser_evaluate: {hint}"
        );
        assert!(
            !hint.contains("sleep_and_watch"),
            "subagent hint must NEVER suggest denied sleep_and_watch: {hint}"
        );
        assert!(
            !hint.contains("browser_select_option"),
            "subagent hint must use allowed browser_select name: {hint}"
        );
        assert!(
            !hint.contains("browser_wait_for"),
            "subagent hint must use allowed browser_wait name: {hint}"
        );
        assert!(hint.contains("browser_select"));
        assert!(hint.contains("browser_wait"));
        assert!(hint.contains("browser_press_key"));
        assert!(hint.contains("browser_health"));

        // Non-subagent tracker still provides full desktop guidance cleanly.
        let mut main_tracker = ToolGuardrailTracker::new(false);
        let _ = main_tracker.record_and_evaluate(
            "s1",
            "browser_snapshot",
            r#"{}"#,
            "URL: https://example.com\nSnapshot rev: 1 (scope=viewport)",
        );
        let main_eval = main_tracker.record_and_evaluate(
            "s2",
            "browser_snapshot",
            r#"{}"#,
            "URL: https://example.com\nSnapshot rev: 2 (scope=viewport)",
        );
        assert!(
            main_eval
                .warning_messages
                .iter()
                .any(|m| m.contains("Browser Control Hint"))
        );
    }

    #[test]
    fn test_cua_multi_image_retention_enriched_caption_and_coordinator_wiring() {
        assert_eq!(resolve_cua_recent_images_limit("claude-sonnet-4"), 3);
        assert_eq!(resolve_cua_recent_images_limit("gpt-5"), 3);
        assert_eq!(resolve_cua_recent_images_limit("gemini-2.5-pro"), 3);
        assert_eq!(resolve_cua_recent_images_limit("deepseek-r1"), 0);
        assert_eq!(resolve_cua_recent_images_limit("qwen2.5-coder-32b"), 0);

        let jpeg_b64 = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgK";
        let data_url = format!("data:image/jpeg;base64,{jpeg_b64}");
        let post_structured = json!({
            "post_frame_data_url": data_url,
            "post_capture_id": "cap_post_42",
            "stdout": json!({
                "pid": 1234,
                "window_id": 56,
                "image_width": 1280,
                "image_height": 800,
                "logical_width": 640,
                "logical_height": 400,
                "scale_factor": 2.0,
                "som_marks_count": 7,
                "som_legend": "[#1] Search (AXTextField)"
            }).to_string(),
        });
        let (cap, att) = extract_tool_result_vision_image("computer_use", Some(&post_structured))
            .expect("must extract post_frame_data_url");
        assert_eq!(att.mime_type, "image/jpeg");
        assert!(cap.contains("image=1280x800"));
        assert!(cap.contains("logical=640x400"));
        assert!(cap.contains("scale_factor=2.00"));
        assert!(cap.contains("capture_id=cap_post_42"));
        assert!(cap.contains("som_marks_count=7"));
        assert!(cap.contains("[#1] Search"));

        // Prune retains exactly the last 2 prior images (total 3 when 1 new image arrives).
        let mk_obs = |tag: &str| ProviderChatMessage {
            role: ProviderMessageRole::User,
            content: format!("{COMPUTER_SCREENSHOT_OBSERVATION_MARKER}\n{tag}"),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            cache_control: None,
            images: vec![att.clone()],
            audio: Vec::new(),
            phase: None,
        };
        let mut msgs = vec![mk_obs("step1"), mk_obs("step2"), mk_obs("step3"), mk_obs("step4")];
        prune_old_cua_observation_images(&mut msgs, 2);
        assert!(msgs[0].images.is_empty());
        assert!(msgs[1].images.is_empty());
        assert_eq!(msgs[2].images.len(), 1);
        assert_eq!(msgs[3].images.len(), 1);

        // set_computer_use_coordinator propagates into build_tool_context.
        let engine = HermesEngine::in_memory().expect("in-memory engine");
        assert!(engine.computer_use_coordinator().is_none());
        let gate = Arc::new(
            fabushi_harness::computer_use::ComputerUsePolicyGate::new(
                fabushi_harness::computer_use::ComputerUsePermissionMode::Standard,
                Arc::new(fabushi_harness::security::approval::ApprovalLedger::new()),
            )
            .expect("gate"),
        );
        let caps = fabushi_harness::computer_use::LiveComputerUseCoordinator::build_host_capabilities(
            true,
            true,
            true,
            true,
            fabushi_harness::computer_use::SidecarAvailability::Unavailable {
                reason: "test".into(),
                install_hint: "none".into(),
            },
        );
        let coord = Arc::new(fabushi_harness::computer_use::LiveComputerUseCoordinator::new(
            gate,
            caps,
            fabushi_harness::computer_use::CuaDriverSidecarConfig::default(),
        ));
        engine.set_computer_use_coordinator(Arc::clone(&coord));
        assert!(engine.computer_use_coordinator().is_some());
        let ctx = engine.build_tool_context_with_user(
            "sess-coord",
            Some(1),
            None,
            None,
            1,
            None,
            0,
            Arc::new(AtomicBool::new(false)),
        );
        assert!(ctx.computer_use_coordinator.is_some());
    }

    #[test]
    fn test_resolve_tool_execution_timeout_guardrails() {
        assert_eq!(
            resolve_tool_execution_timeout("computer_window_state"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            resolve_tool_execution_timeout("computer_windows"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            resolve_tool_execution_timeout("computer_launch_app"),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            resolve_tool_execution_timeout("computer_use"),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            resolve_tool_execution_timeout("browser_navigate"),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            resolve_tool_execution_timeout("browser_tabs"),
            Some(Duration::from_secs(90))
        );
        for long_browser in ["browser_download", "browser_code", "browser_js", "browser_run"] {
            assert_eq!(
                resolve_tool_execution_timeout(long_browser),
                Some(Duration::from_secs(180)),
                "expected 180s active execution budget for '{long_browser}'"
            );
        }
        // Interactive takeover / reactive sleep / shell tools manage their own waits/timeouts.
        for untimed in [
            "browser_request_takeover",
            "miniapp_request_takeover",
            "human_assist_qr",
            "sleep_and_watch",
            "terminal",
            "browser_subagent",
        ] {
            assert_eq!(
                resolve_tool_execution_timeout(untimed),
                None,
                "expected no outer override timeout for '{untimed}'"
            );
        }
    }

    #[tokio::test]
    async fn test_run_with_pausable_timeout_pauses_during_human_gate_wait() {
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter_for_task = Arc::clone(&counter);

        // Active execution limit is 80ms with no hard wall-clock ceiling; task spends 220ms
        // inside a human wait (counter = 1) plus 25ms outside -> must NOT be aborted!
        let res = run_with_pausable_timeout(
            Duration::from_millis(80),
            None,
            Some(Arc::clone(&counter)),
            async move {
                counter_for_task.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(220)).await;
                counter_for_task.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(25)).await;
                "completed_after_human_approval"
            },
        )
        .await;
        assert_eq!(res, Ok("completed_after_human_approval"));

        // Even if an explicit hard_ceiling is supplied, it must NOT abort while waiting_on_human > 0.
        let counter_for_ceiling = Arc::clone(&counter);
        let res_ceiling = run_with_pausable_timeout(
            Duration::from_millis(80),
            Some(Duration::from_millis(120)),
            Some(Arc::clone(&counter)),
            async move {
                counter_for_ceiling.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(200)).await;
                counter_for_ceiling.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                "completed_past_ceiling_while_waiting_on_human"
            },
        )
        .await;
        assert_eq!(
            res_ceiling,
            Ok("completed_past_ceiling_while_waiting_on_human")
        );

        // With human_wait_counter == 0, a hung task exceeding 60ms must still time out promptly.
        let timed_out = run_with_pausable_timeout(
            Duration::from_millis(60),
            None,
            Some(counter),
            async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                "should_not_finish"
            },
        )
        .await;
        assert_eq!(timed_out, Err(()));
    }

    #[test]
    fn test_assemble_prompt_reflects_bot_access_level_full_in_yolo_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = HermesEngineConfig {
            workspace_root: tmp.path().to_path_buf(),
            data_dir: Some(tmp.path().join("data")),
            ..Default::default()
        };
        let engine = HermesEngine::new(cfg).expect("init HermesEngine");

        let prompt_ask = engine.assemble_prompt_for_session_internal(
            "sess_access_test",
            None,
            None,
            None,
            None,
            &[],
            None,
            Some("fabushi_bot"),
            &[],
            None,
            Some(fabushi_harness::security::BotAccessLevel::Ask),
        );
        assert!(
            !prompt_ask.tier3_volatile.content.contains("YOLO: enabled"),
            "Ask access level must not advertise YOLO mode: {}",
            prompt_ask.tier3_volatile.content
        );

        let prompt_full = engine.assemble_prompt_for_session_internal(
            "sess_access_test",
            None,
            None,
            None,
            None,
            &[],
            None,
            Some("fabushi_bot"),
            &[],
            None,
            Some(fabushi_harness::security::BotAccessLevel::Full),
        );
        assert!(
            prompt_full.tier3_volatile.content.contains("YOLO: enabled")
                || prompt_full
                    .tier3_volatile
                    .content
                    .to_ascii_lowercase()
                    .contains("yolo"),
            "Full access level must reflect YOLO mode in volatile prompt context: {}",
            prompt_full.tier3_volatile.content
        );
    }
}
