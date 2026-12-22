//! Unified Fabushi Agent Harness core (`fabushi_harness`).
//!
//! Consolidates the canonical branding resolver, security guardrails (single-use
//! approvals, monotonic capability attenuation, SSRF-hardened HTTP policy, OS sandbox
//! supervision), two-tier progressive BM25 tool catalog, versioned WAL SQLite state
//! storage with crash recovery and atomic idempotency, OS keyring secret vault,
//! isolated git worktree leases, and foundational `opencode_core` / `browser_policy` /
//! `bot_browser::host_facts` primitives into one cohesive crate.

pub mod activity;
pub mod activity_recovery;
pub mod activity_topics;
pub mod apps;
pub mod atomic_io;
pub mod brand;
pub mod brand_preamble;
pub mod browser_service;
pub mod computer_use;
pub mod drivers;
pub mod engine;
pub mod federation;
pub mod feed;
pub mod fworld;
pub mod gateway;
pub mod group_coord;
pub mod marketplace;
pub mod mcp;
pub mod memory;
pub mod miniapp;
pub mod moderation;
pub mod opencode_ops;
pub mod point_and_chat;
pub mod proactive;
pub mod runtime_downloads;
pub mod scenes;
pub mod scheduler;
pub mod security;
pub mod server_ops;
pub mod skills;
pub mod storage;
mod storage_pool;
pub mod tools;
pub mod vault;
pub mod web_search;
pub mod workflows;
pub mod workspace;

#[cfg(test)]
mod perf_proof_tests;

/// Re-exported `browser_policy` network, origin, local filesystem, and CDP guardrails.
pub use browser_policy;

/// Re-exported host-authoritative browser ground-truth types from `bot-browser`.
pub mod browser_facts {
    pub use bot_browser::host_facts::{
        BlockedOriginEvent, BrowserHostFacts, HostFactsCollector, OriginObservation,
        UserDeniedOriginEvent, redact_sensitive_url,
    };
}

/// Integrated `opencode_core` state-machine, queuing, streaming, and 0600 journal primitives.
pub mod runtime_core {
    pub use opencode_core::draft_journal::{
        DEFAULT_COALESCE_MS, DraftEntry, DraftJournal, DraftJournalError, FlushReason,
        enforce_owner_only_0600,
    };
    pub use opencode_core::kernel::{
        PriorityWriteRouter, RoutedWrite, WireError, WireKind, WriteLane, classify_http_response,
    };
    pub use opencode_core::state_machine::{
        Attempt, AttemptCounter, Delivery, LiveActivity, QueueEffect, QueueEvent, QueueMachine,
        QueueMutationOp, QueueState, QueuedPrompt, RetryInfo, RunEvent, RunSignals,
        SessionRunState, Ticket, derive_live_activity,
    };
    pub use opencode_core::streaming::{
        CodeModeFlattener, CollapsedToolRow, DEFAULT_END_DRAIN_MS, ExecuteScriptPart,
        FLATTEN_THRESHOLD, FlattenedExecute, InnerToolCall, InnerToolStatus, LineReveal,
        LineRevealConfig, MAX_REFRESH_HZ, MIN_REFRESH_HZ, StepTiming, TurnTpsCalculator,
        snap_stream_slice,
    };

    /// Session turn coordinator combining [`AttemptCounter`] fencing with
    /// [`SessionRunState`] so late events from cancelled/superseded turns are dropped.
    #[derive(Debug, Clone)]
    pub struct HarnessTurnFence {
        session_id: String,
        attempts: AttemptCounter,
        state: SessionRunState,
    }

    impl HarnessTurnFence {
        pub fn new(session_id: impl Into<String>) -> Self {
            Self {
                session_id: session_id.into(),
                attempts: AttemptCounter::new(),
                state: SessionRunState::Idle,
            }
        }

        pub fn session_id(&self) -> &str {
            &self.session_id
        }

        pub fn state(&self) -> &SessionRunState {
            &self.state
        }

        pub fn current_attempt(&self) -> Attempt {
            self.attempts.current()
        }

        /// Starts a new fenced turn, invalidating any previous attempt ticket.
        pub fn start_turn(&mut self, signals: RunSignals) -> Ticket<&'static str> {
            let attempt = self.attempts.next();
            self.state.transition(RunEvent::TurnStarted { signals });
            Ticket::new("turn", self.session_id.clone(), attempt)
        }

        /// Applies an activity update only if `ticket` is still current and the session is not stopping.
        pub fn apply_activity(
            &mut self,
            ticket: &Ticket<&'static str>,
            signals: RunSignals,
        ) -> bool {
            if !ticket.is_current_for(&self.attempts, &self.session_id) {
                return false;
            }
            self.state.transition(RunEvent::ActivityUpdated { signals })
        }

        /// Requests cancellation of the active turn and advances the attempt fence so late events cannot resurrect it.
        pub fn request_stop(&mut self, now_ms: u64) -> bool {
            self.attempts.invalidate();
            self.state.transition(RunEvent::StopRequested { now_ms })
        }

        /// Marks the turn finished (completed or interrupted).
        pub fn finish_turn(&mut self, interrupted: bool, now_ms: u64) -> bool {
            self.state.transition(RunEvent::TurnFinished {
                interrupted,
                now_ms,
            })
        }
    }
}

pub use activity::{
    BotActivityKind, BotActivityRecord, BotActivityStatus, BotActivityStore,
    RecordBotActivityInput,
};
pub use activity_recovery::{repair_raw_wakeup_topic_title, sanitize_settled_activity_summary};
pub use activity_topics::{
    BotActivityTopicRecord, BotActivityTopicThread, UpsertBotActivityTopicInput,
    derive_topic_title_from_prompt, group_ungrouped_events_into_topics,
    humanize_tool_activity_title, is_meta_discovery_tool, merge_explicit_and_legacy_topics,
    summarize_activity_text,
};
pub use apps::{
    AUTOMATIONS_MANIFEST_PATH, AutomationPluginPackageRequest, CANONICAL_MINIAPP_CATEGORIES,
    DEFAULT_MINIAPP_CATEGORY, FABUSHI_AUTOMATIONS_SCHEMA_V1, HostBridgeWorkflowWasmBackend,
    PackagedAutomationPlugin, PluginAutomationAsset, PluginAutomationRuntime, PluginAutomationSpec,
    PluginAutomationSyncOptions, PluginAutomationSyncReport, PluginScriptAsset,
    PluginScriptSafetyIssue, install_standard_archive_and_sync_automations,
    is_game_miniapp_category, miniapp_category_display_label, miniapp_category_matches_filter,
    normalize_miniapp_category, package_automation_plugin, package_workflow_record_as_plugin,
    plugin_scoped_workflow_id, remove_plugin_automations, render_game_starter_html,
    render_game_starter_ui_schema, set_plugin_automations_enabled,
    sync_installed_plugin_automations,
};
pub use atomic_io::{
    floor_char_boundary, harden_sqlite_permissions, truncate_utf8_bytes, write_file_atomic,
};
pub use brand::{
    BRAND_NAME, BRAND_SLUG, BrandConfigPaths, BrandEnvResolver, KeyringServicePolicy,
    LEGACY_CONFIG_DIR_REL_PATHS, LEGACY_ENV_PREFIXES, LEGACY_KEYRING_SERVICES,
    PRIMARY_CONFIG_DIR_NAME, PRIMARY_ENV_PREFIX, PRIMARY_KEYRING_SERVICE, PathSource,
    ResolvedEnvVar, ResolvedPath,
};
pub use browser_facts::{BrowserHostFacts, HostFactsCollector};
pub use browser_service::{
    BROWSER_PROFILE_BM25_TAGS, BROWSER_PROFILE_MUTATING_TOOLS, BROWSER_PROFILE_READONLY_TOOLS,
    BROWSER_PROFILE_TOOL_NAMES, BrowserProfileToolSpec, BrowserProfilesRuntime,
    browser_profile_tool_specs, is_browser_profile_tool,
    register_browser_profile_tools_into_catalog,
};
pub use engine::{
    AgentMailbox, DagError, DagExecutionPlan, DagRunReport, DagTaskNode, DagTaskSpec,
    DagTaskStatus, DagWorkerContext, DagWorkerExecutor, EngineError, FabushiAgentEngine,
    MailboxMessage, MailboxMessageKind, SessionTurnContext, ToolDispatchOutcome, ToolExecutor,
};
pub use feed::{
    AddMomentCommentInput, ArchetypeAffinity, AuthorAffinity, AutonomousCandidateHints,
    AutonomousMomentQualityVerdict, AutonomousPacingStats, AutonomousPostCandidate,
    AutonomousPublishAuditRow, AutonomousRateLimitBlock, AutonomousSemanticMatch,
    AutonomousValueBreakdown, AutonomousValueDecision, BOT_AUTONOMOUS_COOLDOWN_MS,
    BOT_AUTONOMOUS_DAILY_CAP_GLOBAL, BOT_AUTONOMOUS_DAILY_CAP_PER_BOT,
    BOT_AUTONOMOUS_DEDUP_WINDOW_MS, BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS,
    BOT_AUTONOMOUS_SEMANTIC_DEDUP_WINDOW_MS, CreateFeedPostInput, DEFAULT_COVER_PRESET,
    DEFAULT_FEED_BRIEF, DEFAULT_GOODS_CATEGORY, DEFAULT_GOODS_CURRENCY, FEED_SCHEDULER_JOB_ID,
    FEED_TOOL_NAMES, FabushiFeedService, FeedActionKind, FeedAuthorIdentity, FeedAuthorKind,
    FeedBrief, FeedBriefUpdateResult, FeedContextGatherRequest, FeedDriverError, FeedEngagement,
    FeedEngagementKind, FeedError, FeedEvent, FeedExternalContext, FeedExternalSnippet,
    FeedGenerationDriver, FeedGenerationOutcome, FeedGenerationStage, FeedMainChatTurn,
    FeedMomentComment, FeedMomentLike, FeedMomentMedia, FeedMomentProfile, FeedPost,
    FeedPostOrigin, FeedPreviewCard, FeedRankedItem, FeedScheduleState, FeedSnapshot,
    FeedSourceLink, FeedTasteProfile, FeedToolSpec, FeedTriggerKind, GOODS_SCENE_NAME,
    GOODS_TOOL_NAMES, GoodsCreateArgs, GoodsDeleteArgs, GoodsListArgs, GoodsToolSpec,
    GoodsUpdateArgs, MAX_GOODS_CATEGORY_CHARS, MAX_GOODS_DESCRIPTION_CHARS, MAX_GOODS_IMAGES,
    MAX_GOODS_LIST_LIMIT, MAX_GOODS_PRICE_CENTS, MAX_GOODS_STOCK, MAX_GOODS_TITLE_CHARS,
    MAX_MOMENT_BODY_CHARS, MAX_MOMENT_COMMENT_CHARS, MAX_MOMENT_MEDIA_ITEMS, MAX_MOMENT_TAGS,
    MAX_MOMENT_TITLE_CHARS, MOMENT_TOOL_NAMES, MomentActorIdentity, MomentFeedbackKind,
    MomentFeedbackOutcome, MomentRankMode, MomentToolSpec, MomentsListFilter,
    PLUMBING_HARD_THRESHOLD, ParsedGoodsToolCall, PlumbingAssessment, PreScreenDecision,
    PublishMomentInput, RECO_EMBED_DIM, RECENT_WINDOW_MS, RankedMoment, RecommendationReason,
    TopicAffinity, UpdateFeedPostPatch, UserContentSignal, UserContentSignalKind,
    UserInterestProfile, UserRecommendationBrief, assess_internal_plumbing, blend_signed_ema_128,
    cosine_128, embed_text_128, evaluate_autonomous_baseline_hygiene,
    evaluate_autonomous_moment_quality, evaluate_autonomous_pacing, evaluate_autonomous_value_gate,
    execute_feed_tool, execute_feed_tool_with_author, execute_moment_tool,
    execute_moment_tool_with_policy, extract_interest_topics, fabushi_feed_tool_specs,
    find_semantic_duplicate, goods_tool_specs, is_feed_tool, is_goods_tool, is_moment_tool,
    moment_tool_specs, normalize_goods_status, parse_goods_create_args, parse_goods_delete_args,
    parse_goods_list_args, parse_goods_price_to_cents, parse_goods_tool_call,
    parse_goods_update_args, prescreen_turn_for_user, rank_moments_for_user,
    rank_posts_with_profile, register_feed_and_moment_tools_into_catalog,
    register_feed_tools_into_catalog, register_goods_tools_into_catalog,
    register_moment_tools_into_catalog, sanitize_autonomous_tags, validate_goods_image_url,
};
pub use mcp::{
    BotRelayGrant, FabushiMcpHub, LoopbackToolRelay, LoopbackToolRelayConfig,
    McpAuthorizationOutcome, McpHubError, McpRegisteredTool, McpRegistry, McpServerDescriptor,
    McpServerHealth, McpToolRiskLevel, RelayError, RelayToolAuth, RelayToolRegistration,
    StderrRingBuffer, StdioMcpError, StdioMcpPool, StdioMcpServerConfig,
};
pub use memory::{
    BotMarkdownDocKind, FabushiMemoryService, FrozenWorkingMemory, L1MemoryLimits,
    MEMORY_DOC_MAX_CHARS, MemoryAddOutcome, MemoryError, MemoryFactSummary, MemorySearchHit,
    MemorySectionKind, SOUL_DOC_MAX_CHARS, TidyMemoryOutcome, TranscriptSearchHit,
    about_bot_markdown_doc_note, classify_memory_section, default_memory_markdown_template,
    default_soul_markdown_template, ensure_memory_markdown_doc, ensure_soul_markdown_doc,
    format_muse_card_date, insert_markdown_memory_entry, is_legacy_autogen_soul_stub,
    is_markdown_memory_doc, normalize_memory_entry_key, parse_markdown_memory_entries,
    remove_markdown_memory_entry, replace_markdown_memory_entry, strip_html_comments_for_prompt,
    tidy_memory_markdown,
};
pub use moderation::{
    DEFAULT_REPORT_COOLDOWN_SECS, DEFAULT_REPORT_DAILY_LIMIT, DomainModerationThresholds,
    DomainRubricSpec, FencedModerationPrompt, MAX_REPORT_EVIDENCE_URLS,
    MAX_REPORT_REASON_DETAIL_CHARS, MODERATION_RUBRIC_VERSION, ModerationAiDriver,
    ModerationArtifactField, ModerationDriverError, ModerationEngineError, ModerationMode,
    ModerationNotificationMessage, ModerationRawCompletion, ModerationReportContext,
    ModerationRunOutput, ModerationSubmission, ReportEligibilityInput, ReportGuardError,
    Stage1Finding, Stage1PreflightReport, build_fenced_user_prompt, build_json_repair_prompt,
    build_publish_rejected_notification, build_report_dismissed_reporter_notification,
    build_report_takedown_author_notification, build_report_takedown_reporter_notification,
    build_system_prompt, check_report_eligibility, compute_submission_content_sha256,
    designated_models_for_domain, enforce_post_guardrails, is_safe_moderation_url,
    rubric_for_domain, run_domain_moderation, run_stage1_preflight,
};
pub use point_and_chat::{
    MAX_HARNESS_ATTACHED_REGIONS, MAX_HARNESS_SCREEN_TEXT_BYTES, POINT_AND_CHAT_CONFIG_REL_PATH,
    PointAndChatHarnessConfig, PointAndChatRegionContext, build_point_and_chat_structured_context,
};
pub use proactive::{
    BudgetLedgerRow, ButlerMomentArchetype, ButlerMomentDraft, ButlerMomentUpsertOutcome,
    CommitmentKind, CommitmentStatus, CreateCommitmentInput, DEFAULT_CHECK_INTERVAL_SECS,
    DEFAULT_MAX_CHECKS, DeliveryChannel, DeliveryGateDecision, DeliveryGateInput, DreamingReport,
    EvaluationReport, FabushiProactiveService, InterventionAction, MAX_ACTIVE_COMMITMENTS_PER_BOT,
    MAX_ALLOWED_CHECKS, MAX_CONSECUTIVE_FAILURES, MIN_CHECK_INTERVAL_SECS, OccurrenceKind,
    PROACTIVE_DREAMING_JOB_ID, PROACTIVE_JOB_PREFIX, PROACTIVE_TICK_JOB_ID, PROACTIVE_TOOL_NAMES,
    PROACTIVE_TOOL_SCENE_NAME, ProactiveBudgetSnapshot, ProactiveCheckRun, ProactiveCommitment,
    ProactiveError, ProactiveEvent, ProactiveFeedbackKind, ProactiveProbeBackend,
    ProactiveSchedulerExecutor, ProactiveStore, ProactiveToolContext, ProactiveToolSpec,
    ProactiveTurnDecision, ProactiveTurnExecutor, ProactiveTurnRequest, ProbeOutcome,
    Tier0ProbeKind, Tier0ProbeSpec, UpdateCommitmentPatch, compute_next_backoff_secs,
    day_key_for_policy, evaluate_delivery_gate, execute_proactive_tool, is_proactive_tool,
    is_quiet_hours_active, proactive_tool_specs, register_proactive_tools_into_catalog,
    run_tier0_probe,
};
pub use runtime_core::HarnessTurnFence;
pub use scenes::{
    AotGovernorConfig, DynamicSceneRegistration, LocalSceneRuntimeServer, ParsedSceneToolCall,
    SCENE_TOOL_NAME_PUBLISH, SCENE_TOOL_NAMES, SCENE_TOOL_SCENE_NAME, SceneBridgeEvent,
    SceneBridgeEventKind, SceneInteractionMode, ScenePerfProfile, ScenePosterCache,
    ScenePublishArgs, SceneToolSpec, THREE_R180_VENDOR_PREFIX, WEBGL_GOVERNOR_CACHE_EPOCH,
    bundled_three_r180_core_js, bundled_three_r180_module_js, compute_aot_governor_config,
    is_scene_tool, normalize_scene_runtime_kind, parse_scene_publish_args, parse_scene_tool_call,
    prepare_scene_html_for_runtime, profile_scene_html, register_scene_tools_into_catalog,
    render_video_stage_html, resolve_vendor_three_asset, sanitize_scene_slug, scene_tool_specs,
    three_core_js_bytes, three_module_js_bytes, validate_scene_html_bundle,
    validate_scene_resource_url,
};
pub use scheduler::{
    CompiledCron, FabushiScheduler, FileWatchEvent, JobExecutionContext, JobExecutor,
    JobRunRecord, JobRunStatus, MisfirePolicy, ParsedCronExpression, ScheduleSpec,
    ScheduledFirePreview, ScheduledJob, SchedulerConfig, SchedulerError, SchedulerStore,
    compute_next_cron_run_ms, format_schedule_timestamp, parse_cron_expression,
    parse_every_interval_ms, parse_timezone, preview_next_runs, preview_next_runs_formatted,
    validate_schedule_spec,
};
pub use security::approval::{
    ApprovalCheckResult, ApprovalLedger, ApprovalPolicyError, SanitizedArguments,
    UNTRUSTED_ARG_TRUST_FIELDS, canonical_args_sha256, is_safe_readonly_command,
    is_safe_readonly_command_in_workspace, sanitize_tool_arguments,
    tool_arguments_need_sanitization,
};
pub use security::capability::{CapabilityError, CapabilityToken, SubagentCapabilityRequest};
pub use security::http_client::{
    SafeHttpClient, SafePublicDnsResolver, is_desktop_tun_fake_ip_allowed,
    is_safe_resolved_ip_for_host, is_tun_fake_ip_v4, read_body_bounded,
    set_desktop_tun_fake_ip_allowed,
};
pub use security::http_download::{
    DEFAULT_DOWNLOAD_HTTP_TIMEOUT_SECS, SafeDownloadFileResult, stream_response_to_writer_bounded,
};
pub use security::policy::{
    HttpPolicyError, SafeHttpConfig, SafeHttpPolicy, SafeHttpResponse, UntrustedDataFence,
    ValidatedEndpoint, wrap_untrusted_data,
};
pub use security::landlock_guard::{
    LandlockError, LandlockProbeStatus, MIN_LANDLOCK_ABI_VERSION, MemoryFsStatus,
    enforce_landlock_write_guard_current_process, probe_landlock_abi, probe_subreaper_diagnostics,
    verify_tmpfs_or_ramfs,
};
pub use security::sandbox::{
    SandboxBackend, SandboxCapability, SandboxError, SandboxProfile, SupervisedChild,
    SupervisedCommandSpec, SupervisedOutput, TimeoutReason, probe_sandbox_capability,
};
pub use security::supply_chain::{
    OperationJournal, OperationJournalRecord, SignedPackageManifestPayload, SignedPackageVerifier,
    SshHostKeyStore, SshHostVerifyOutcome, SupplyChainError, ed25519_key_id,
    should_strip_auth_on_redirect,
};
pub use security::udp_egress::{
    BoundUdpSocket, PhysicalEgressInterface, UDP_BYPASS_TUN_ENV_VAR, UdpEgressSocketPool,
    is_udp_tun_bypass_enabled,
};
pub use skills::{
    DeferredSkillDescriptor, FabushiSkillsManager, MAX_ASSIGNED_SKILLS_PER_STEP,
    ParsedSkillDocument, PlannerSkillCatalogEntry, SkillExecutionProfile, SkillIndexBudget,
    SkillIndexEntry, SkillKind, SkillProgressiveIndex, SkillProposalStatus, SkillRoleRouter,
    SkillRoutingError, SkillScanFinding, SkillScanReport, SkillScanSeverity, SkillWriteProposal,
    SkillsError, extract_markdown_h2_section, parse_skill_document, scan_skill_content,
};
pub use storage::{
    CURRENT_SCHEMA_VERSION, CrashRecoveryReport, FabushiStateDb, IdempotentOutcome, StorageError,
    TaskRecord, TaskStatus,
};
pub use tools::catalog::{
    CatalogError, DeferredToolSummary, DirectToolSchema, FabushiToolCatalog, MINIAPP_SCENE_NAME,
    ToolDefinition, ToolExposureTier, ToolPromptPayload, ToolSchemaDetail, ToolSearchHit,
    ToolSource,
};
pub use vault::{
    KeyringBackend, OsKeyringProvider, SecretOrigin, SecretReadResult, SecretStore, VaultError,
};
pub use workflows::{
    AUTOMATION_PROTOCOL_VERSION, AiStepOutcome, AiStepRequest, AutomationArtifact,
    AutomationExitCode, AutomationScriptInput, AutomationScriptOutput, BotBrowserWorkflowBackend,
    BrowserExecutionTarget, BrowserRouteError, BrowserRunOutcome, BrowserRunRequest,
    COMPUTER_SCRIPT_SCHEMA_VERSION, ComputerParameter, ComputerRunOutcome, ComputerRunRequest,
    ComputerScriptApp, ComputerStep, ComputerWorkflowStatus, CreateWorkflowInput,
    DistillAutomationRequest, DistillSegment, DistilledWorkflowArtifact, DryRunVerificationReport,
    DurableWorkflow, DurableWorkflowEngine, ENV_FABUSHI_INPUT, ENV_FABUSHI_OUTPUT,
    ENV_FABUSHI_STATE_FILE, EXIT_CODE_NEEDS_HUMAN, EXIT_CODE_NO_OP, EXIT_CODE_SUCCESS,
    ExecutionSurface, FABUSHI_INTERNAL_RUNTIME, FabushiWorkflowService, FlowNode, FlowNodeKind,
    MAX_PLUGIN_INVOKE_DEPTH, NodeErrorPolicy, NodeExecutionTrace, Pep723Metadata,
    PluginInvokeOutcome, PluginInvokeRequest, PredicateExpr, QuickBrowserWorkflowRequest,
    QuickComputerWorkflowRequest, QuickScriptWorkflowRequest, RegistryWorkflowJobPayload,
    ResolvedBrowserRoute, ResumeDecision, RunOp, SCRIPT_STATE_KV_KEY, SafeWorkflowHttpClient,
    ScheduledWorkflowPayload, ScriptSafetyFinding, ScriptSafetyKind, SelfHealPatchProposal,
    SelfHealPolicy, ServicePluginBackend, TakeoverRequest, UpdateWorkflowInput, ValidationIssue,
    ValidationReport, VaultWorkflowSecretResolver, WasmAutomationOutcome, WasmAutomationRequest,
    WorkflowAiDriver, WorkflowBootRecoveryReport, WorkflowBrowserBackend, WorkflowComputerBackend,
    WorkflowEngineError, WorkflowEventSink, WorkflowExecutionMode, WorkflowHttpClient,
    WorkflowPermissionSummary, WorkflowPluginBackend, WorkflowRecord, WorkflowRegistry,
    WorkflowRunOptions, WorkflowRunReport, WorkflowRunState, WorkflowRunStatus,
    WorkflowRuntimeEvent, WorkflowSchedulerAdapter, WorkflowSecretResolver, WorkflowServiceError,
    WorkflowStateStore, WorkflowWasmBackend, detect_external_scheduler_command,
    detect_remote_pipe_to_shell, distill_computer_steps_to_app, distill_zero_token_workflow,
    has_path_traversal, parse_pep723_metadata, parse_stdout_last_line_json,
    resolve_computer_param_template, scan_script_safety, select_browser_route,
    summarize_workflow_report, validate_workflow,
};
pub use workspace::{
    OrphanCleanupReport, WorkspaceError, WorkspaceLease, WorkspaceLeaseKind, WorkspaceManager,
    WorktreeEntry,
};

#[cfg(test)]
mod tests {
    use super::browser_facts::HostFactsCollector;
    use super::runtime_core::{HarnessTurnFence, LiveActivity, RunSignals, SessionRunState};

    #[test]
    fn turn_fence_blocks_stale_and_post_stop_updates() {
        let mut fence = HarnessTurnFence::new("sess-1");
        let ticket_1 = fence.start_turn(RunSignals {
            preparing: true,
            ..RunSignals::default()
        });
        assert_eq!(
            fence.state(),
            &SessionRunState::Running(LiveActivity::Preparing)
        );
        assert!(fence.apply_activity(
            &ticket_1,
            RunSignals {
                thinking: true,
                ..RunSignals::default()
            }
        ));
        assert_eq!(
            fence.state(),
            &SessionRunState::Running(LiveActivity::Thinking)
        );

        assert!(fence.request_stop(1_000));
        assert_eq!(
            fence.state(),
            &SessionRunState::Stopping { since_ms: 1_000 }
        );
        // Late event carrying old ticket must never resurrect Running.
        assert!(!fence.apply_activity(
            &ticket_1,
            RunSignals {
                thinking: true,
                ..RunSignals::default()
            }
        ));
        assert_eq!(
            fence.state(),
            &SessionRunState::Stopping { since_ms: 1_000 }
        );
        assert!(fence.finish_turn(true, 1_200));
        assert_eq!(
            fence.state(),
            &SessionRunState::Interrupted { at_ms: 1_200 }
        );
    }

    #[test]
    fn reexported_browser_host_facts_and_policy_work_together() {
        assert!(browser_policy::is_public_http_url(
            "https://example.com/docs"
        ));
        assert!(!browser_policy::is_public_http_url(
            "http://127.0.0.1/admin"
        ));

        let collector = HostFactsCollector::new("sub-1", "br-1");
        collector.record_origin_observation(
            "navigate",
            "https://example.com",
            "https://example.com/docs?token=secret123",
        );
        let rendered = collector.render_system_block(Some("call-1"));
        assert!(rendered.contains("[BROWSER_HOST_FACTS]"));
        assert!(rendered.contains("token=[REDACTED]"));
        assert!(!rendered.contains("secret123"));
    }
}
