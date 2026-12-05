//! OpenBot Core Runtime Engine (`OB-F06`..`OB-F10`).
//!
//! Pure-Rust implementation of the OpenBot agent runtime:
//! - 18 provider harnesses, custom OpenAI/Anthropic endpoints, local model server discovery,
//!   and `<= 8` backup-model failover with `usageLimitReturn` and `<= 32k` handoff packets
//! - Agent lifecycle (`<= 100` agents, AI profile generation with `Muse` refusal, `.openbot-stage`
//!   atomic duplication, `.openbot`/Grok `.zip`/Hermes/Template import-export, privilege guard)
//! - Multi-lane `DrainScheduler`, 80% `ContextCompactor`, `AttentionRegistry` (`10m` TTL + secret
//!   redaction), side threads, branching, zero-DB `ask_side_question`, RGI reactions, pins,
//!   `1..=32` `Mailbox` barrier + `interrupt_agent`, and `dm-<sha256>` DMs
//! - Full Multi-Bot Group-Chat `ChannelService` & `ChannelHistoryBuilder` (NFD `@mention` ranking,
//!   Lead JSON router, `CHANNEL_PARALLEL_LIMIT=2`, `CHANNEL_ASSIGNMENT_LIMIT=8`,
//!   `CHANNEL_REPLY_LIMIT=2` quarantine & deadlock prevention, DAG cycle guard, resource mutexes)
//! - 160-tool `ToolCatalog`, 3-tier memory & `SharedAgentDataDb` SQL routing (`OpenBotToolRouter`),
//!   `SkillService` (`SKILL.md`, `<= 32`), `McpGateway` (`<= 100`, PKCE S256, `computer_use`),
//!   `VaultService` (`ChaCha20Poly1305`, `0600` keys, RFC 6238 TOTP, Link payment), and
//!   `BrowserService` (`<= 25` tabs, `<= 200` steps, `submit_secret`, `fill_card` exfiltration lock).

pub mod agent_lifecycle;
pub mod attention_registry;
pub mod browser_service;
pub mod channel_history;
pub mod channel_service;
pub mod context_compactor;
pub mod drain_scheduler;
pub mod error;
pub mod host_runtime;
pub mod platform;
pub mod providers;
pub mod runtime_downloads;
pub mod skill_mcp_service;
pub mod tool_catalog;
pub mod tool_router;
pub mod vault_service;

pub use agent_lifecycle::{
    AgentLifecycleService, AgentTemplateSpec, CreateAgentRequest, ExportArchiveResult,
    GenerateProfileRequest, GeneratedProfileOutcome, ImportAgentsResult, TemplateSkillSpec,
};
pub use attention_registry::{
    ATTENTION_TTL_MS, ActiveAttentionSnapshot, ApprovalDecision, ApprovalKind,
    ApprovalRequestInput, ApprovalStatus, AskUiInput, AskUserInput, AttentionRegistry,
    BrowserTakeoverRecord, PendingApprovalRecord, PendingQuestionRecord, PendingUiBlockRecord,
    QuestionResolutionOutcome, RegisterTakeoverInput, SecretTokenHandle, TakeoverReason,
    TakeoverStatus, UiBlockResolutionOutcome,
};
pub use browser_service::{
    BROWSER_SCRIPT_MAX_STEPS, BotBrowserOrchestratorBridge, BrowserBackendBridge,
    BrowserRunScriptResult, BrowserRunStepsRequest, BrowserService, BrowserSnapshotView,
    BrowserTabSummary, BrowserTarget, CardFillTargets, FillCardRequest, FillCardResult,
    FillFieldEntry, FillFieldsRequest, FillFieldsResult, MAX_BROWSER_TABS,
    RealBrowserNavigationData, RealBrowserScreenshot, SubmitSecretRequest, SubmitSecretResult,
    TakeoverRequest, TakeoverState,
};
pub use channel_history::{
    BoundedHistoryPage, ChannelHistoryBuilder, ChannelHistorySlice, PacketMode,
    PreparePacketOptions, PreparedChannelPacket,
};
pub use channel_service::{
    ChannelAssignInput, ChannelAssignResult, ChannelCancelInput, ChannelCancelResult,
    ChannelContinueInput, ChannelHistoryPacketInput, ChannelReassignInput, ChannelReplyInput,
    ChannelReplyResult, ChannelResultInput, ChannelResultOutput, ChannelService,
    ChannelToolExecutionContext, ChannelTransferInput, ChannelTransferResult,
    CreateChannelInput, PostChannelMessageInput, PostChannelMessageResult, RankedChannelMention,
    UpdateChannelInput, fold_nfd_lower,
};
pub use context_compactor::{
    CONTEXT_COMPACTION_THRESHOLD, CompactionOutcome, CompactionReason, CompactionStatus,
    ContextCompactor, ContextStateSnapshot, ThreadContextBudget,
};
pub use drain_scheduler::{
    ActiveTurnOwnerHint, BootRecoveryReport, BranchThreadInput, BranchThreadOutcome,
    DrainScheduler, InterruptAgentInput, InterruptAgentOutcome, MailboxSendInput,
    MailboxSendOutcome, PinActor, PinMessageInput, PinMessageOutcome, QueueAddInput,
    QueueAddOutcome, QueueEditResult, QueueListItem, QueueListOutcome, QueuePauseOutcome,
    QueueResumeOutcome, QueueSteerInput, QueueSteerOutcome, ReactMessageInput,
    ReactMessageOutcome, SchedulerLane, SendChatMessageInput, SendChatMessageOutcome,
    SendToChannelInput, SendToChannelOutcome, SideQuestionInput, SideQuestionOutcome,
    SideQuestionTurn, TurnDispatchOutcome,
};
pub use error::{FailoverCause, OpenBotRuntimeError, RuntimeResult, SoftRefusal};
pub use host_runtime::{
    OpenBotHostRuntime, resolve_default_runtime_data_dir,
    resolve_default_runtime_data_dir_with_env, resolve_existing_runtime_path_with_env,
    resolve_runtime_env,
};
pub use platform::{
    AutomationHttpServer, AutomationServerConfig, AutomationServerHandle, BridgeEvalOutcome,
    BridgeEvalRequest, ConnectedAppRecord, CreditMediaOutcome, CrmProposeOutcome,
    CrmProposeRequest, CrmService, CrmSyncOutcome, CrmSyncRequest, DEFAULT_GITHUB_APP_SLUG,
    DEFAULT_GITHUB_DEVICE_CLIENT_ID, DEFAULT_SELF_HOSTED_BOT_API_BASE, DISCORD_BOT_PERMISSIONS,
    ExternalBridgeOrchestrator, GITHUB_ACCESS_TOKEN_URL, GITHUB_DEVICE_CODE_URL,
    GITHUB_OAUTH_AUTHORIZE_URL, GitHubDeviceCode, GitHubDeviceTokenSet, GitHubRepoSummary,
    HtmlAndCreditMediaService, HtmlRenderMode, HtmlRenderOutcome, HtmlRenderRequest,
    JoinedServerClient, MarketplaceItem, MarketplaceSearchOutcome, MarketplaceSearchRequest,
    MarketplaceService, MarketplaceTab, NativeConnectorVerified, OpenBotPageRpcOutcome,
    OpenBotServeConfig, OpenBotServeHandle, PlatformServices, PlatformToolDelegate, RoutineEngine,
    RoutineExecutionInput, RoutineExecutionOutcome, RoutineExecutor, RoutineRunOutcome,
    RoutineRunRequest, RoutineSaveOutcome, RoutineSaveRequest, RoutineTimer,
    SLACK_BOT_SCOPES, StaticSiteDeleteOutcome, StaticSiteDeleteRequest, StaticSitePublishRequest,
    StaticSiteRecord, StaticSiteService, TeamApiConfig, TeamApiHandle, TeamApiServer,
    TeamProtocolEvalOutcome, TeamProtocolEvalRequest, VaultCliProbeStatus, VoiceEvalMode,
    VoiceEvalOutcome, VoiceEvalRequest, VoiceService, WebhookPostOutcome, WebhookPostRequest,
    WhatsAppDecision, WhatsAppSenderFacts, WhatsAppSenderRules, WorkflowAgentStepInput,
    WorkflowEngine, WorkflowImageStepInput, WorkflowLlmStepInput, WorkflowNodeExecutor,
    WorkflowRunOutcome, WorkflowRunRequest, WorkflowSaveOutcome, WorkflowSaveRequest,
    WorkflowStepExecutionOutcome, WorkflowStepReport, build_discord_oauth_authorize_url, build_github_oauth_authorize_url,
    build_github_oauth_authorize_url_at, build_self_hosted_bot_link_url,
    build_slack_app_manifest_url, build_slack_oauth_authorize_url, build_telegram_link_url, ct_eq,
    exchange_github_oauth_code, exchange_github_oauth_code_at, execute_native_connector_tool,
    fetch_github_repositories, fetch_github_repositories_from_base, generate_base64url_token_32,
    github_app_install_url, github_app_revoke_url, native_connector_real_endpoint,
    native_connector_tools, poll_github_device_token, poll_github_device_token_at,
    probe_vault_cli_status, refresh_github_user_token, refresh_github_user_token_at,
    request_github_device_code, request_github_device_code_at, resolve_github_app_config,
    resolve_github_client_secret, run_proton_pass_browser_login, verify_native_connector,
};
pub use providers::{
    HANDOFF_MAX_CHARS, HANDOFF_START, ProviderBackend, ProviderCliProbe, ProviderCompletionInput,
    ProviderHarnessInfo, ProviderProtocolKind, ProviderRuntimeManager, StartTurnRequest,
    TurnExecutionOutcome, all_provider_harnesses, build_handoff_packet, provider_harness_info,
};
pub use runtime_downloads::{
    LocalProviderPrefsStore, MANAGED_RUNTIME_PROVIDER_IDS, ManagedRuntimeSpec,
    ProviderModelVisibilityStore, ProviderRuntimeProbeState, RuntimeArchiveFormat,
    RuntimeDownloadProgress, RuntimeDownloadTarget, RuntimeInstallPhase,
    download_and_install_provider_runtime, download_and_install_with_spec,
    fetch_live_runtime_updates, find_provider_cli_executable, is_managed_runtime_provider,
    is_older_version, managed_runtimes_root, probe_all_provider_runtimes, probe_provider_runtime,
    remove_downloaded_provider_runtime, resolve_latest_runtime_spec, resolve_managed_runtime_spec,
};
pub use skill_mcp_service::{
    ComputerUseDescriptor, InstalledSkillEntry, InstalledSkillsManifest, MCP_OAUTH_PREFERRED_PORT,
    MCP_OAUTH_REDIRECT_PATH, McpDiscoveredTool, McpGateway, McpLoopbackOAuthSession,
    McpOAuthDiscovery, McpOAuthRegisteredClient, McpOAuthTokenResponse, McpProbeOutcome,
    McpToolCallOutcome, PkceS256Challenge, RegisterMcpServerInput, SaveSkillInput,
    SaveSkillOutcome, SkillFrontmatter, SkillService, call_http_mcp_endpoint_jsonrpc,
    discover_mcp_oauth, exchange_mcp_oauth_code, exchange_mcp_oauth_code_full, generate_pkce_s256,
    parse_discovered_tools, probe_http_mcp_endpoint, refresh_mcp_oauth_token,
    register_mcp_oauth_client, register_mcp_oauth_client_full, verify_pkce_s256,
};
pub use tool_catalog::{
    CHANNEL_TOOLS_COUNT, DIRECT_BROWSER_COUNT, DIRECT_OPENBOT_COUNT, DeveloperInstructionsInput,
    FULL_CATALOG_COUNT, OPENBOT_BROWSER_NAMESPACE, OPENBOT_NAMESPACE, ToolCatalog,
    ToolCatalogList, ToolDescribeResult, ToolDescriptor, ToolSearchMatch, ToolSearchResult,
};
pub use tool_router::{
    ExternalToolDelegate, MemoryPutInput, MemoryPutOutcome, MemorySearchInput,
    MemorySearchOutcome, OpenBotToolRouter, ToolCallContext, ToolCallOutcome,
};
pub use vault_service::{
    CardForFill, ExternalLoginRef, LINK_PAYMENT_MIN_CONTEXT_CHARS, LinkPaymentRequest,
    LinkPaymentResult, LoginProviderKind, SavedApiKeyFile, SecretFillMethod, VaultCardBrand,
    VaultItemKind, VaultItemSummary, VaultLoginEntry, VaultSaveInput, VaultService, VaultState,
    VaultTwoStepCode, compute_totp, compute_totp_from_uri, mask_card_last4,
};
