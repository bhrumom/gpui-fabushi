pub mod cache;
pub mod client;
pub mod client_acp;
pub mod client_auth;
pub mod client_dialogs;
pub mod client_dispatch;
pub mod client_e2ee;
pub mod client_features;
pub mod client_m2_parity;
pub mod client_messaging;
pub mod community_runtime;
pub mod config;
pub mod e2ee;
pub mod media_transfer;
pub mod miniapp_auth_payments;
pub mod net;
pub mod outbox;
pub mod session_persistence;
pub mod sync;

pub use cache::{CachedChatHistorySnapshot, CachedMediaEntry, LocalStore};
pub use client::{ensure_rustls_crypto_provider, TelegramClient};
pub use client_dispatch::ClientDomainEvent;
pub use fabushi_proto::miniapp_auth_payments_contracts::*;
pub use community_runtime::{
    CommunityClientFacade, CommunityRuntimeMode, CreateBskyPostOptions, LocalCommunityRuntime,
    COMMUNITY_DB_FILENAME, LOCAL_GUEST_ACTOR_ID, LOCAL_GUEST_USER_ID,
};
pub use config::{AccountScopeKey, ClientConfig, ConfigSource, StoredSession};
pub use fabushi_community::{TelegramBotSyncInput, TelegramHumanSyncInput};
pub use e2ee::{
    compute_safety_number_emojis, verify_signed_prekey, DeviceIdentityKeys, DoubleRatchetSession,
    E2eeError, E2eeManager, E2eeStore, SenderKeyState,
};
pub use media_transfer::{
    index_file_chunks, read_chunk_at, ChunkedTransferManager, FileTransferRecord,
    FileTransferStore, TransferControl, TransferProgress, TransferStatus,
};
pub use outbox::{
    compute_base_backoff_ms, compute_jittered_backoff_ms, NetworkState, NetworkStatusListener,
    OutboxMessageRecord, OutboxStatus, OutboxStatusEvent, OutboxStore, OutboxWorker,
};
pub use net::{
    derive_peer_cipher_keys, detect_local_host_info, detect_local_hostname, detect_real_lan_ips,
    execute_desktop_local_ai_op, execute_desktop_local_cli_op, execute_local_computer_op,
    LocalOpOrigin, AddContactHttpRequest, AddContactHttpResponse, AgentRunRequest,
    AgentRunResponse, AlipayPollResponse, AlipayStartResponse, AlipayUserDto,
    ActionTarget, AgentCursorPresenceDto, AppInfoDto, ApproveComputerCommandRequest, AuthResponse,
    AuthStepOutcome, AuthorizedControllerEntry, AuthorizedControllerKind, BlockedUserDto,
    BotComputerProfileDto, CallInviteRequest, CallRecordDto, CallSignalRequest, CapabilityEntryDto,
    ChannelStatisticsDto, ChatDetailDto, ChatDetails, ChatFolderDto, ChatMemberItem, ChatSummary,
    ChunkedUploadInitRequest, ChunkedUploadStatusResponse, ClientProxyConfig, ClientProxyType, EgressGuardConfig, EgressGuardMode, EgressIpKind, EgressProbeSnapshot, PersistedEgressGuardState, ResidentialProxyConfig, EGRESS_GUARD_STATE_FILENAME,
    CloudAuthMethod, CommunityApiError, CommunityAuth, ComputerListResponse, RegisterBotActorResult,
    COMMUNITY_ACTOR_HEADER, HEADER_COMMUNITY_ACTOR_ID,
    ComputerNodeDto, ComputerNodeKind, ComputerRunPolicy, ConnectionStatus, ContactDto,
    CreateChatPayload, CreateChatRequest, CreateChatResponse, CreatePollHttpRequest,
    CreateStoryExtendedBody, DailyStatPoint, DerpClientFrame, DerpServerFrame, DiscoPayload,
    DraftDto, EditMessageHttpRequest, EmailRegisterRequest, EmailSendCodeRequest,
    EmailSendCodeResponse, FolderShareLinkDto, ForumTopicDto, ForumTopicItem, GifResultDto,
    HistoricalMessage, HistoricalMessageItem, HostCapabilitiesDto, HttpClient, HttpClientError,
    InlineKeyboardButton, InputDeliveryMode, InviteLinkDto, LoginRequest,
    MediaUploadCompleteResponse, MediaUploadInitResponse, MemberDto, PeerApiFrame,
    PendingComputerCommandDto, PhoneSendCodeRequest, PhoneSendCodeResponse, PhoneVerifyRequest,
    PinnedMessageDto, PollHttpResponse, PredicateEvalDto, PrivacyExceptionsDto, ProtoAuthResponse,
    ProtoUpdateProfileRequest, ProxyHealthReport, QrPairAcceptRequest, QrPairInitResponse,
    QrPairPollResponse, ReactionHttpRequest, ReactionHttpResponse, ReadChatHttpRequest,
    ReadChatHttpResponse, RegisterLocalComputerRequest, RegisterRequest,
    RemoteComputerCommandRequest, RemoteComputerCommandResult, RemoteComputerOp,
    RichSendMessageRequest, RichSendMessageResponse, SearchHitDto, SearchResponse,
    SearchResultItemDto, SendAsPeerDto, SendMessageHttpRequest, SendMessageHttpResponse,
    SendMessageResponse, ServerStatusResponse, SessionDto, StarGiftRequest, StatePredicateDto,
    StatePredicateKind, StatusResponse, StickerItemDto, StickerSetDto, StoryDto,
    SyncDifferenceResponse, TailnetEndpoint, TailnetEndpointKind, TailnetEngine, TailnetIdentity,
    TailnetNetMap, TailnetNodeStatus, TailnetPeerDescriptor, TailnetPeerLiveState,
    TailnetRegisterRequest, TailnetRelayMode, TailnetStunResponse, TwoFactorChallengeInfo,
    TwoFactorSetRequest, TwoFactorStatusResponse, TwoFactorVerifyRequest, UpdateBotComputerRequest,
    UpdateComputerPolicyRequest, UpdateProfileRequest, UpsertCloudComputerRequest, UserDto,
    UserMeResponse, UserPrivacySettingsDto, UserProfileDto, VerifyOutcome, VerifyStateResultDto,
    VotePollHttpRequest, WalletBalanceDto, WalletTransactionDto, WindowInfoDto,
    WindowStateSnapshotDto, WsChannel, WsConnectError, WsTransport,
    ApproveDeviceSyncRequest, ArchiveLocalBotReplyRequest, ArchiveLocalBotReplyResponse,
    Argon2KdfParamsDto, AuthCustodyUpdateResponse, ChangePasswordRequest,
    DeviceSyncActionResponse, DeviceSyncRequestBody, DeviceSyncRequestResponse,
    DeviceSyncStatusResponse, KdfParamsQuery, KdfParamsResponse, PendingDeviceSyncItem,
    PendingDeviceSyncListResponse, SplitKeyEmailRegisterRequest, SplitKeyLoginRequest,
    SplitKeyRegisterRequest, UpgradeSplitKeyRequest, UpsertUserVaultItemRequest,
    UpsertUserVaultItemResponse, UserVaultEnvelopeResponse, UserVaultItemDto,
    UserVaultKeyEnvelopeDto, UserVaultSyncPullResponse, DEVICE_SYNC_CODE_DOMAIN_V1,
    USER_VAULT_CATEGORY_AI_OAUTH, USER_VAULT_CATEGORY_BROWSER_COOKIE, USER_VAULT_CATEGORY_PASSWORD,
    USER_VAULT_KDF_ALG_ARGON2ID, USER_VAULT_KDF_ALG_DEVICE_KEYCHAIN_V2,
    USER_VAULT_KDF_ALG_SPLIT_KEY_V2,
    AutomationAppDetail, AutomationAppParameterDto, AutomationAppSummary,
    InstallAutomationAppResponse, InstalledAutomationApp, ListAutomationAppsQuery,
    ListAutomationAppsResponse, ListInstalledAutomationAppsResponse, PublishAutomationAppRequest,
    RecordAutomationRunRequest, RecordAutomationRunResponse, UninstallAutomationAppResponse,
    AUTOMATION_APP_SCHEMA_VERSION_V1, FabushiClient, FabushiClientError, OrcaClient, OrcaClientError,
    count_bsky_graphemes, decompress_jetstream_payload, extract_bsky_facets,
    format_accept_labelers, format_jetstream_ws_url, image_proxy_url, resolve_atproto_base_url,
    validate_atproto_proxy, validate_xrpc_header_value, validate_xrpc_nsid, AcceptLabelerSpec,
    AtProtoApiError, AtProtoAuth, AtProtoClient, AtProtoRequestOptions, AtProtoSessionState,
    BotDeclarationView, GetAuthorFeedOutput, GetBotDeclarationOutput, GetFeedOutput,
    GetFollowersOutput, GetFollowsOutput, GetGroupedNotificationsOutput, GetLikesOutput,
    GetListOutput, GetListsOutput, GetPostThreadOutput, GetPostsOutput, GetProfilesOutput,
    GetQuotesOutput, GetRepostedByOutput, GetTimelineOutput, JetstreamClient, JetstreamStream,
    JetstreamSubscribeOptions, OzoneMetadataDto, OzoneQueryEventsParams, OzoneQueryStatusesParams,
    SearchActorsOutput, SearchActorsTypeaheadOutput, SearchPostsOutput, SearchPostsParams,
    XrpcHealthOutput, XrpcResponse, DEFAULT_ATPROTO_BASE_URL, HEADER_ATPROTO_ACCEPT_LABELERS,
    HEADER_ATPROTO_CONTENT_LABELERS, HEADER_ATPROTO_PROXY, HEADER_ATPROTO_REPO_REV,
    HEADER_SOCKET_ENCODING, MAX_ACCEPT_LABELERS, MAX_JETSTREAM_DECOMPRESSED_BYTES,
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, ApiKeysListResponse,
    ApiWireError, AttemptStateDto, AttemptTimeDto, AutoRechargeResponse, AutoRechargeRule,
    BillingClient, BillingClientError, BillingInvoice, BillingModelCatalogEntry,
    BillingPaymentRail, BillingPlanId, BillingPlansCatalogResponse, BillingPortalResponse,
    BillingSource, BillingSubscriptionInfo, BillingSummary, BillingUsageExportRow,
    BudgetAudienceType, BudgetCoverage, BudgetPer, BudgetPolicy, BudgetScope, BudgetUsageSummary,
    BudgetsListResponse, ByokCustomCostRequest, ByokProvidersListResponse,
    CancelSubscriptionRequest, CancelSubscriptionResponse, CheckoutRequest, CheckoutResponse,
    CommandAttemptStatusResponse, CompleteOAuthRequest, ConnectExternalRequest, ConnectKeyRequest,
    CreateApiKeyRequest, CreateBudgetRequest, CreateCredentialRequest, CredentialSummaryDto,
    CredentialValueDto, CredentialsExportPayloadDto, DeleteBudgetResponse,
    DeleteByokProviderResponse, DeleteCredentialResponse, ExportedCredentialRecordDto,
    ExtraUsageRequest, ExtraUsageResponse, GoAllowanceWindow, GoAllowanceWindows, GoUsageResponse,
    ImportCredentialsResponse, IntegrationConnectMethod, IntegrationConnectMethodKind,
    IntegrationConnectionDto, IntegrationConnectionKind, IntegrationFormField,
    IntegrationFormFieldType, IntegrationFormOption, IntegrationFormPredicate,
    IntegrationOAuthMode, IntegrationViewDto, IntegrationsClient, IntegrationsClientError,
    JwkEcPublicKeyDto, JwksDocumentDto, ListCredentialsResponse, ListIntegrationsResponse,
    OAuthAttemptStatusResponse, OpenCodeTokenBreakdown, OpenCodeUsageDetail, PatchBudgetRequest,
    PatchCredentialRequest, PaySubscriptionWithCreditRequest, PayWithCreditResponse,
    PlanCatalogEntry, PriorityLaneDispatcher, RedeemCodeRequest, RedeemCodeResponse,
    RegisterWellKnownRequest, RegisterWellKnownResponse, RevokeApiKeyResponse, RevokeReportDto,
    ScopedApiKey, StartCommandRequest, StartOAuthRequest, StartOAuthResponse,
    UpsertByokProviderRequest, UsageCostEnvelope, UsageExportJsonResponse, UsageLimitsInfo,
    UsageWorkspaceInfo, VerifyIapRequest, VerifyIapResponse, WorkspaceByokProvider,
    DEFAULT_API_TIMEOUT_SECS, DEFAULT_MAX_CONCURRENT_REQUESTS, HEADER_OPENCODE_ORG_ID,
    ContentReportDto, ContentReportsListResponse, ContentVisibility,
    FABUSHI_MODERATION_BOT_DISPLAY_NAME, FABUSHI_MODERATION_BOT_USER_ID,
    FABUSHI_MODERATION_BOT_USERNAME, MODERATION_RUBRIC_VERSION_V1, ModerationAuditDto,
    ModerationAuditsListResponse, ModerationContentDomain, ModerationDimensionScoreDto,
    ModerationOutcomeStatus, ModerationVerdictDto, ModerationViolationDto,
    OfficialModerationDomainPolicyDto, OfficialModerationModelDescriptorDto,
    OfficialModerationModelsResponse, ReportReasonCategory, SubmitContentReportRequest,
    SubmitContentReportResponse, UpdateContentVisibilityRequest, UpdateContentVisibilityResponse,
};
pub use net::m2_dtos::*;
pub use session_persistence::{
    AccountSessionRecord, ActiveDeviceSession, PersistedClientState, ProxyEndpointRecord,
    SessionPersistenceBridge, WalletTransactionRecord,
};
pub use sync::{ClientSyncCoordinator, SyncOutcome};

pub mod data;
pub use data::*;
pub mod storage;
pub use storage::*;
pub mod export;
pub use export::*;

pub mod dialogs;
pub mod history;
pub use history::*;
