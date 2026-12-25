pub mod acp;
pub mod community_tools;
pub mod computer;
pub mod fabushi_bot;
pub mod feed_tools;
pub mod hermes;
pub mod mcp;
pub mod moments_reflection;
pub mod opencode;
pub mod proactive_driver;
pub mod talk;
pub mod tasks;
pub mod wallet;

pub(crate) mod sync_lock {
    use std::sync::{
        Mutex as StdMutex, MutexGuard, PoisonError, RwLock as StdRwLock, RwLockReadGuard,
        RwLockWriteGuard,
    };

    #[derive(Debug, Default)]
    pub(crate) struct Mutex<T: ?Sized>(StdMutex<T>);

    impl<T> Mutex<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self(StdMutex::new(value))
        }
    }

    impl<T: ?Sized> Mutex<T> {
        pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner)
        }

        pub(crate) fn get_mut(&mut self) -> &mut T {
            self.0.get_mut().unwrap_or_else(PoisonError::into_inner)
        }
    }

    #[derive(Debug, Default)]
    pub(crate) struct RwLock<T: ?Sized>(StdRwLock<T>);

    impl<T> RwLock<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self(StdRwLock::new(value))
        }
    }

    impl<T: ?Sized> RwLock<T> {
        pub(crate) fn read(&self) -> RwLockReadGuard<'_, T> {
            self.0.read().unwrap_or_else(PoisonError::into_inner)
        }

        pub(crate) fn write(&self) -> RwLockWriteGuard<'_, T> {
            self.0.write().unwrap_or_else(PoisonError::into_inner)
        }
    }
}

/// Canonical unified Fabushi Agent facade combining the multi-bot host (`fabushi_bot`),
/// the embedded pure-Rust agent execution runtime (`hermes`), and the absorbed pure-Rust
/// agentic capabilities (`opencode`).
pub mod fabushi {
    pub use crate::fabushi_bot::*;
    pub use crate::hermes::state_db::HermesStateStore as FabushiStateStore;
    pub use crate::hermes::toolsets::{
        HermesToolContext as FabushiToolContext, HermesToolExecutor as FabushiToolExecutor,
    };
    pub use crate::hermes::browser_session::{
        forward_events_to_mpsc, BrowserAutomationEvent, BrowserAutomationSession,
        BrowserSafetyPolicy, BrowserSessionConfig, BrowserSessionRegistry,
        BrowserTabVisibilityScope, OriginAllowAlwaysCallback, OriginApprovalDecision,
        OriginApprovalGate, PendingOriginApproval, StepGateInfo, TakeoverOutcome,
    };
    pub use crate::hermes::browser_subagent::{
        BrowserSubagentCallContext, BrowserSubagentManager, BrowserSubagentRequest,
        BrowserSubagentResponse, BrowserSubagentRuntimeBinding, BrowserSubagentStatus,
        BrowserSubagentTransport, LocalBrowserSubagentTransport,
        DEFAULT_BROWSER_SUBAGENT_IDLE_TTL_SECS, DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS,
        MAX_BROWSER_SUBAGENT_MAX_ITERATIONS,
    };
    pub use crate::hermes::commands::{CommandDistilledScriptResult, CommandUiEffect};
    pub use crate::hermes::{
        CronRunOutcome, HeartbeatConfig, HeartbeatManager, HeartbeatTickOutcome,
        HermesEngine as FabushiAgentEngine, HermesEngineConfig as FabushiEngineConfig,
        HermesEvent as FabushiEvent, HermesTurnRequest as FabushiTurnRequest,
        HermesTurnResult as FabushiTurnResult, MessageQueueManager, QueuedMessage,
        RecordedToolStep, SessionRuntimeSettings,
    };
    pub use crate::feed_tools::{
        execute_moment_tool_in_context, execute_personal_feed_tool, is_moment_tool,
        is_personal_feed_tool, moment_tool_specs, personal_feed_prompt_guidance,
        personal_feed_tool_specs, resolve_trusted_moment_actor, FabushiFeedDriverImpl,
        MOMENT_TOOL_NAMES, PERSONAL_FEED_TOOL_NAMES,
    };
    pub use crate::moments_reflection::{
        build_reflection_prompts_with_history, check_turn_eligibility,
        maybe_reflect_and_publish_moment, parse_reflection_decision,
        summarize_tool_args_for_reflection, CompletedTurnTelemetry, ReflectionDecision,
        ReflectionOutcome, ReflectionQualityScores, ReflectionSkipReason, TurnToolSignal,
        MOMENT_REFLECTION_COOLDOWN_MS,
    };
    pub use crate::proactive_driver::{
        execute_proactive_tool_in_context, is_proactive_tool, parse_proactive_turn_decision,
        proactive_tool_specs, resolve_host_proactive_tool_context, AgentProactiveProbeBackend,
        AgentProactiveTurnExecutor, PROACTIVE_TOOL_NAMES, SAFE_REAUTH_RECOMMENDATION,
    };
    pub use crate::mcp::{register_reverse_mcp_bridge_tools, McpRuntimeBridge};
    pub use crate::opencode::tool_io::ToolOutputSpiller as ToolOutputSpooler;
    pub use crate::opencode::*;
    pub use bot_browser::{BrowserControlGate, BrowserControlMode};
    pub type FabushiAgentHost = crate::fabushi_bot::FabushiBotHost;
}

pub use fabushi::{
    FabushiAgentEngine, FabushiAgentHost, FabushiEngineConfig, FabushiEvent, FabushiStateStore,
    FabushiToolContext, FabushiToolExecutor, FabushiTurnRequest, FabushiTurnResult,
};

pub use fabushi_harness::group_coord::{
    evaluate_group_wake_gate, evaluate_outbound_turn_review, is_explicit_pass_sentinel,
    FloorControlQueue, FloorPriority, FloorTurnGrant, GroupWakeBotCandidate, GroupWakeBotScore,
    GroupWakeGateDecision, GroupWakeGateInput, GroupWakeReason, GroupWorkspaceBridge,
    InMemoryGroupWorkspaceBridge, LoopBudget, LoopBudgetExceededError, OutboundReviewReason,
    OutboundTurnReviewInput, OutboundTurnVerdict, RoomMemberTurnOutcome, ScopedCapabilityToken,
    SharedGroupWorkspace, SharedGroupWorkspaceAdapter, SharedWorkspaceEntry, TurnDeliveryIntake,
    DEFAULT_MAX_LOOP_HOPS,
};

pub use fabushi_bot::{
    build_group_turn_guidance, is_room_session_key, parse_room_session_chat_id, room_session_key,
    GroupTurnPromptContext, ROOM_SESSION_KEY_PREFIX,
};

pub use acp::{
    AcpRunner, AgentTurnInput, AgentTurnOutput, HostSubagentLineage, SubagentArtifactReceipt,
    SubagentLifecycleStatus, SubagentLineage, SubagentNode, SubagentTreeNode, TextDeltaCallback,
};
pub use community_tools::{
    community_tool_specs, is_community_tool, validate_community_tool_args, COMMUNITY_TOOL_NAMES,
};
pub use feed_tools::{
    execute_moment_tool_in_context, execute_personal_feed_tool, is_moment_tool,
    is_personal_feed_tool, moment_tool_specs, personal_feed_prompt_guidance,
    personal_feed_tool_specs, resolve_trusted_moment_actor, FabushiFeedDriverImpl,
    MOMENT_TOOL_NAMES, PERSONAL_FEED_TOOL_NAMES,
};
pub use moments_reflection::{
    build_reflection_prompts_with_history, check_turn_eligibility,
    maybe_reflect_and_publish_moment, parse_reflection_decision,
    summarize_tool_args_for_reflection, CompletedTurnTelemetry, ReflectionDecision,
    ReflectionOutcome, ReflectionQualityScores, ReflectionSkipReason, TurnToolSignal,
    MOMENT_REFLECTION_COOLDOWN_MS,
};
pub use proactive_driver::{
    execute_proactive_tool_in_context, is_proactive_tool, parse_proactive_turn_decision,
    proactive_tool_specs, resolve_host_proactive_tool_context, AgentProactiveProbeBackend,
    AgentProactiveTurnExecutor, PROACTIVE_TOOL_NAMES, SAFE_REAUTH_RECOMMENDATION,
};
pub use computer::{
    parse_cloud_credentials_from_prompt, redact_cloud_secrets, AgentCloudServerConfigInput,
    AgentComputerExecInput, AgentComputerExecOutput, AgentComputerNodeSummary,
    ComputerCloudProvider, ComputerControlLease, ComputerLeaseBroker, CuaAction, CuaExecutor,
    LeaseState, CUA_BACKEND_UNAVAILABLE_ERR,
};
pub use hermes::browser_session::{
    forward_events_to_mpsc, BrowserAutomationEvent, BrowserAutomationSession, BrowserSessionConfig,
    BrowserSessionRegistry, BrowserTabVisibilityScope, NativeBrowserBackendFactory,
    OriginAllowAlwaysCallback, OriginApprovalDecision, OriginApprovalGate, PendingOriginApproval,
    StepGateInfo, TakeoverOutcome,
};
pub use hermes::browser_subagent::{
    BrowserSubagentCallContext, BrowserSubagentManager, BrowserSubagentRequest,
    BrowserSubagentResponse, BrowserSubagentRuntimeBinding, BrowserSubagentStatus,
    BrowserSubagentTransport, LocalBrowserSubagentTransport,
    DEFAULT_BROWSER_SUBAGENT_IDLE_TTL_SECS, DEFAULT_BROWSER_SUBAGENT_MAX_ITERATIONS,
    MAX_BROWSER_SUBAGENT_MAX_ITERATIONS,
};
pub use hermes::commands::{
    CommandDescriptor, CommandDistilledScriptResult, CommandExecutionOutcome, CommandUiEffect,
    InlineActionButton, SlashCommandParser, SlashCommandRegistry,
};
pub use hermes::context::{
    build_context_categories, minimum_compaction_growth, resolve_model_context_window,
    AssembledPrompt, CompressionConfig, ContextCategory, ContextCategoryUsage,
    ContextCompactionGuardState, ContextCompactionReason, ContextCompactionSnapshot,
    ContextCompactionStatus, ContextCompressor, ContextRefResolver, ContextUsageSnapshot,
    PromptBuilder, SessionContextState, WorkspaceContextDiscovery,
    CACHE_EXPIRY_COMPACTION_MIN_TOKENS, CONTEXT_COMPACTION_THRESHOLD, DEFAULT_MODEL_CONTEXT_WINDOW,
    FAILED_COMPACTION_LIMIT, INEFFECTIVE_COMPACTION_LIMIT, INEFFECTIVE_COMPACTION_SHARE,
};
pub use hermes::memory::{
    HonchoDialectics, MemoryManager, MemoryQuarantineQueue, MemoryRollupEntry, MemoryRollupHorizon,
    MemoryTarget, QuarantineStatus, QuarantinedMemoryProposal, SoulProfile,
};
pub use hermes::providers::{ApiMode, MagpiePresetApplyInput, MoaCoordinator, ProviderConfig, ProviderRouter};
pub use hermes::security::{
    compute_content_sha256, ApprovalConsumeError, ApprovalDecisionAction, ApprovalMode,
    AutoReviewPolicy, AutoReviewVerdict, SecurityEngine, ToolApprovalTier,
    ValueBoundApprovalLedger, ValueBoundApprovalToken, DEFAULT_VALUE_BOUND_APPROVAL_TTL_MS,
};
pub use hermes::skills::SkillsManager;
pub use hermes::state_db::HermesStateStore;
pub use hermes::tools_agentic::{
    DesktopPanelState, IntegrationConnection, KanbanBoard, KanbanCard, LocalAgenticStore,
    LocalCronJob, LocalSkillEntry,
};
pub use hermes::toolsets::{
    AgenticStateBackend, HermesToolContext, HermesToolExecutor, LockedToolPolicy, PlatformImBridge,
    PlatformImCaller, ToolsetId, ToolsetPreset, BROWSER_SUBAGENT_ALLOWED_TOOLS,
};
pub use hermes::trajectory::{SecretRedactor, TrajectoryExporter, TrajectoryFormat};
pub use hermes::{
    CronRunOutcome, HeartbeatConfig, HeartbeatManager, HeartbeatTickOutcome, HermesEngine,
    HermesEngineConfig, HermesEvent, HermesTurnRequest, HermesTurnResult, MessageQueueManager,
    QueuedMessage, RecordedToolStep, SessionRuntimeSettings,
};
pub use mcp::{
    ConnectedIntegrationSummary, McpRegistry, McpToolDefinition, McpToolHandler,
    ToolPermissionDock, ToolPermissionRequest, ToolRiskLevel,
};
pub use talk::{TalkCoordinator, TalkSessionState, VadBargeInDetector, MAX_AUDIO_BUFFER_CHUNKS};
pub use tasks::{
    compile_cron_matcher, compute_next_run_at, parse_every_interval_ms,
    summarize_schedule_next_7_days, ApprovalDecision, ApprovalGate, AutomationScheduleSummary,
    CronExecutionRecord, CronMatcher, CronRoutine, TaskFsm, TaskState,
    SAND_AUTO_REVIEW_APPROVAL_TTL_MS,
};
