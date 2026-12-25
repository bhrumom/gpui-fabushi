//! Canonical `Fabushi`-branded Harness wire contracts for REST, WebSocket, and Unified RPC v3.
//!
//! This module establishes the single canonical contract surface for the unified Fabushi Agent
//! Harness (`/api/v1/fabushi/*`), exporting:
//! - Harness health, brand path diagnostics, progressive tool catalog & MCP summaries, and
//!   approval-policy overviews ([`FabushiHarnessHealthDto`], [`FabushiHarnessOverviewDto`]).
//! - Clearly named `Fabushi*` Agent, Workspace, Orchestration, Webhook, Automation, Relay, and
//!   Approval contracts compatible with legacy `Orca*` wire payloads (preserving 100% wire
//!   compatibility while unifying outward branding).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::orca_contracts;

// ---------------------------------------------------------------------------
// 1. Canonical Harness Health, Diagnostics & Capability Overview DTOs
// ---------------------------------------------------------------------------

/// Canonical API prefix and deprecated legacy prefix metadata advertised by the server.
pub const FABUSHI_CANONICAL_API_PREFIX: &str = "/api/v1/fabushi";

/// Deprecated legacy API prefixes that remain available via thin compatibility routing
/// with `Deprecation: true` and `X-Fabushi-Canonical-Prefix: /api/v1/fabushi` headers.
pub const FABUSHI_DEPRECATED_API_PREFIXES: &[&str] = &[
    "/api/v1/hermes",
    "/api/v1/orca",
    "/api/v1/magpie",
    "/api/v1/openbot",
];

/// HTTP response header naming the canonical replacement prefix for deprecated routes.
pub const FABUSHI_CANONICAL_PREFIX_HEADER: &str = "x-fabushi-canonical-prefix";

/// Descriptor mapping a deprecated API prefix to its canonical Fabushi replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiDeprecatedPrefixDto {
    pub legacy_prefix: String,
    pub canonical_prefix: String,
    pub deprecated: bool,
}

/// Resolved brand configuration paths and environment variable provenance (never exposes secrets).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiHarnessBrandPathsDto {
    pub brand_name: String,
    pub primary_config_dir: String,
    pub data_root: String,
    pub primary_env_prefix: String,
    #[serde(default)]
    pub legacy_config_dirs_detected: Vec<String>,
    #[serde(default)]
    pub env_sources: BTreeMap<String, String>,
}

/// Summary of the unified two-tier progressive [`FabushiToolCatalog`] and [`FabushiMcpHub`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiHarnessToolSummaryDto {
    pub total_registered: usize,
    pub direct_schema_count: usize,
    pub deferred_directory_count: usize,
    pub mcp_servers_total: usize,
    pub mcp_healthy_servers: usize,
    pub mcp_unhealthy_servers: usize,
    pub mcp_tools_total: usize,
}

/// Summary of host-enforced approval policy state for the unified harness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiHarnessApprovalSummaryDto {
    pub pending_approvals: usize,
    pub single_use_policy_enforced: bool,
    pub shell_prefix_generalization_blocked: bool,
    pub untrusted_arg_stripping_enabled: bool,
}

/// Health snapshot of the unified `FabushiHarnessService` exposed at
/// `GET /api/v1/fabushi/harness/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiHarnessHealthDto {
    pub healthy: bool,
    pub brand: String,
    pub engine: String,
    pub canonical_api_prefix: String,
    #[serde(default)]
    pub deprecated_prefixes: Vec<String>,
    pub state_db_ok: bool,
    pub state_db_schema_version: u32,
    pub state_db_journal_mode: String,
    pub memory_service_ok: bool,
    pub recovered_tasks_on_startup: usize,
    pub cleared_in_flight_receipts_on_startup: usize,
    pub mcp_healthy_servers: usize,
    pub mcp_unhealthy_servers: usize,
    pub active_user_agents: usize,
    pub active_user_workspaces: usize,
}

/// Comprehensive capability and diagnostics overview of the unified Fabushi Harness
/// exposed at `GET /api/v1/fabushi/harness/overview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiHarnessOverviewDto {
    pub health: FabushiHarnessHealthDto,
    pub brand_paths: FabushiHarnessBrandPathsDto,
    pub tools: FabushiHarnessToolSummaryDto,
    pub approvals: FabushiHarnessApprovalSummaryDto,
    pub host_id: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub deprecated_routes: Vec<FabushiDeprecatedPrefixDto>,
}

/// Compact tool search hit returned by `GET /api/v1/fabushi/harness/tools?q=...`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiHarnessToolHitDto {
    pub name: String,
    pub short_summary: String,
    pub source: String,
    pub tier: String,
    pub score: f64,
}

/// Response payload for `GET /api/v1/fabushi/harness/tools`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FabushiHarnessToolCatalogResponse {
    pub summary: FabushiHarnessToolSummaryDto,
    #[serde(default)]
    pub direct_tools: Vec<String>,
    #[serde(default)]
    pub deferred_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search_hits: Vec<FabushiHarnessToolHitDto>,
}

/// Structured unavailable payload emitted when an operation requires a real configured
/// LLM provider instead of silently fabricating or copying output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiProviderUnavailableDto {
    pub error: FabushiErrorDetail,
    pub outcome: String,
    pub provider_configured: bool,
    pub memory_service_ready: bool,
}

// ---------------------------------------------------------------------------
// 2. Canonical Error & Unified RPC v3 Contracts
// ---------------------------------------------------------------------------

pub type FabushiErrorDetail = orca_contracts::OrcaErrorDetail;
pub type FabushiErrorEnvelope = orca_contracts::OrcaErrorEnvelope;
pub type FabushiRpcRequest = orca_contracts::OrcaRpcRequest;
pub type FabushiRpcResponse = orca_contracts::OrcaRpcResponse;
pub type FabushiCallerScope = orca_contracts::OrcaCallerScope;
pub type FabushiRpcErrorPayload = orca_contracts::OrcaRpcErrorPayload;

// ---------------------------------------------------------------------------
// 3. Canonical Agent Fleet, Memory & Tidy-Up Contracts
// ---------------------------------------------------------------------------

pub type FabushiCreateAgentRequest = orca_contracts::OrcaCreateBotRequest;
pub type FabushiUpdateAgentRequest = orca_contracts::OrcaUpdateBotRequest;
pub type FabushiDeleteAgentResponse = orca_contracts::OrcaDeleteBotResponse;
pub type FabushiAgentFromTemplateRequest = orca_contracts::OrcaFromTemplateRequest;
pub type FabushiAgentMemberRemovalDto = orca_contracts::OrcaBotMemberRemovalDto;
pub type FabushiAgentConnectorPatchDto = orca_contracts::OrcaBotConnectorPatchDto;
pub type FabushiAgentOfferAnswerUpdateDto = orca_contracts::OrcaBotOfferAnswerUpdateDto;

pub type FabushiMemoryWriteRequest = orca_contracts::OrcaMemoryWriteRequest;
pub type FabushiMemoryForgetRequest = orca_contracts::OrcaMemoryForgetRequest;
pub type FabushiMemoryUndoRequest = orca_contracts::OrcaMemoryUndoRequest;
pub type FabushiTidyUpConfigureDto = orca_contracts::OrcaTidyUpConfigureDto;
pub type FabushiTidyUpRequest = orca_contracts::OrcaTidyUpRequest;
pub type FabushiTidyUpUndoRequest = orca_contracts::OrcaTidyUpUndoRequest;

// ---------------------------------------------------------------------------
// 4. Canonical Workspace, Items, Groups, Chat & Orchestration Contracts
// ---------------------------------------------------------------------------

pub type FabushiCreateItemRequest = orca_contracts::OrcaCreateItemRequest;
pub type FabushiUpdateItemRequest = orca_contracts::OrcaUpdateItemRequest;
pub type FabushiItemCommentRequest = orca_contracts::OrcaItemCommentRequest;
pub type FabushiItemSnoozeRequest = orca_contracts::OrcaItemSnoozeRequest;
pub type FabushiLookAroundPatchDto = orca_contracts::OrcaLookAroundPatchDto;
pub type FabushiLookAroundRequest = orca_contracts::OrcaLookAroundRequest;
pub type FabushiUpNextActionRequest = orca_contracts::OrcaUpNextActionRequest;

pub type FabushiCreateAgentChatRequest = orca_contracts::OrcaCreateBotChatRequest;
pub type FabushiAgentChatReplyRequest = orca_contracts::OrcaBotChatReplyRequest;
pub type FabushiCreateGroupRequest = orca_contracts::OrcaCreateGroupRequest;
pub type FabushiCreateGroupThreadRequest = orca_contracts::OrcaCreateGroupThreadRequest;
pub type FabushiSendGroupMessageRequest = orca_contracts::OrcaSendGroupMessageRequest;
pub type FabushiHandOverRequest = orca_contracts::OrcaHandOverRequest;
pub type FabushiChatTreeRequest = orca_contracts::OrcaChatTreeRequest;

/// Canonical workspace lease / worktree descriptor for `/api/v1/fabushi/worktrees/*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiWorkspaceSummaryDto {
    pub workspace_id: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub lease_kind: String,
    pub active: bool,
}

/// Canonical orchestration run summary for `/api/v1/fabushi/orchestration/*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiOrchestrationSummaryDto {
    pub run_id: String,
    pub status: String,
    pub total_tasks: usize,
    pub completed_tasks: usize,
    pub pending_gates: usize,
}

// ---------------------------------------------------------------------------
// 5. Canonical Approval, Access, Relay, Package & Share Contracts
// ---------------------------------------------------------------------------

pub type FabushiCreateAccessRequest = orca_contracts::OrcaCreateAccessRequest;
pub type FabushiDecideAccessRequest = orca_contracts::OrcaDecideAccessRequest;
pub type FabushiPackageExportRequest = orca_contracts::OrcaPackageExportRequest;
pub type FabushiPackageImportRequest = orca_contracts::OrcaPackageImportRequest;
pub type FabushiShareSealRequest = orca_contracts::OrcaShareSealRequest;
pub type FabushiShareOpenRequest = orca_contracts::OrcaShareOpenRequest;
pub type FabushiImportRootsDto = orca_contracts::OrcaImportRootsDto;
pub type FabushiImportDiscoverRequest = orca_contracts::OrcaImportDiscoverRequest;

pub type FabushiRelayStartResponse = orca_contracts::OrcaRelayStartResponse;
pub type FabushiRelayStatusResponse = orca_contracts::OrcaRelayStatusResponse;
pub type FabushiRelayToolAuthDto = orca_contracts::OrcaRelayToolAuthDto;
pub type FabushiRelayOAuthSeedDto = orca_contracts::OrcaRelayOAuthSeedDto;
pub type FabushiRelayRegisterToolRequest = orca_contracts::OrcaRelayRegisterToolRequest;
pub type FabushiRelayRegisterGrantRequest = orca_contracts::OrcaRelayRegisterGrantRequest;
pub type FabushiRelayRevokeRequest = orca_contracts::OrcaRelayRevokeRequest;

/// Canonical approval decision request for host-enforced tool/gate approvals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiApprovalDecisionRequest {
    pub approval_id: String,
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// 6. Canonical Webhook, Automation & IM Bridge Contracts
// ---------------------------------------------------------------------------

pub type FabushiWebhookCreateRequest = orca_contracts::OrcaWebhookCreateRequest;
pub type FabushiWebhookPatchRequest = orca_contracts::OrcaWebhookPatchRequest;
pub type FabushiAutomationCreateRequest = orca_contracts::OrcaAutomationCreateRequest;
pub type FabushiAutomationPatchRequest = orca_contracts::OrcaAutomationPatchRequest;
pub type FabushiWatchPrRequest = orca_contracts::OrcaWatchPrRequest;
pub type FabushiImLinkRequest = orca_contracts::OrcaTelegramLinkRequest;
pub type FabushiImCardPostRequest = orca_contracts::OrcaTelegramCardPostRequest;

// ---------------------------------------------------------------------------
// 7. Canonical Personal Editorial Feed ("动态") Contracts (`/api/v1/fabushi/feed/*`)
// ---------------------------------------------------------------------------

/// Grounded public HTTP(S) source link attached to an editorial feed post.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedSourceLinkDto {
    #[serde(default)]
    pub label: String,
    pub url: String,
    #[serde(default)]
    pub domain: String,
}

/// Rich editorial preview card attached to a feed post.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedPreviewCardDto {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub excerpt: String,
    pub url: String,
    #[serde(default)]
    pub site_name: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// Single checklist item inside a structured [`FabushiFeedAttachmentCardDto::Checklist`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedChecklistItemDto {
    pub label: String,
    #[serde(default)]
    pub done: bool,
}

fn default_feed_card_tone() -> String {
    "info".to_string()
}

fn default_feed_signal_kind() -> String {
    "digest_briefing".to_string()
}

fn default_feed_severity() -> String {
    "normal".to_string()
}

fn default_feed_icon_kind() -> String {
    "sparkle_insight".to_string()
}

/// Structured embedded attachment card rendered inside an editorial feed post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FabushiFeedAttachmentCardDto {
    Deadline {
        title: String,
        #[serde(default)]
        subtitle: String,
        due_at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        month_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        day_number: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weekday_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_label: Option<String>,
        #[serde(default = "default_feed_card_tone")]
        tone: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_url: Option<String>,
    },
    Status {
        badge_label: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta_left: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta_right: Option<String>,
        #[serde(default = "default_feed_card_tone")]
        tone: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_url: Option<String>,
    },
    Checklist {
        title: String,
        #[serde(default)]
        items: Vec<FabushiFeedChecklistItemDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_url: Option<String>,
    },
}

/// Wire representation of one personal editorial feed post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedPostDto {
    pub id: String,
    pub title: String,
    pub body: String,
    pub icon: String,
    pub category: String,
    pub why_shown: String,
    #[serde(default)]
    pub source_links: Vec<FabushiFeedSourceLinkDto>,
    #[serde(default)]
    pub preview_cards: Vec<FabushiFeedPreviewCardDto>,
    pub action_kind: String,
    pub action_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at_ms: Option<i64>,
    pub is_read: bool,
    pub is_liked: bool,
    #[serde(default)]
    pub is_bookmarked: bool,
    #[serde(default)]
    pub is_reposted: bool,
    #[serde(default)]
    pub like_count: u32,
    #[serde(default)]
    pub reply_count: u32,
    #[serde(default)]
    pub repost_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_rank: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_agent_id: Option<String>,
    pub author_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    pub trigger_kind: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default = "default_feed_signal_kind")]
    pub signal_kind: String,
    #[serde(default = "default_feed_severity")]
    pub severity: String,
    #[serde(default = "default_feed_icon_kind")]
    pub icon_kind: String,
    #[serde(default)]
    pub attachment_cards: Vec<FabushiFeedAttachmentCardDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_hint: Option<String>,
}

/// Ranked editorial feed entry returned by `GET /api/v1/fabushi/feed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiFeedRankedItemDto {
    pub post: FabushiFeedPostDto,
    pub usefulness_score: f64,
    pub is_recent_bucket: bool,
}

/// Editable editorial brief controlling tone, cadence, and topic focus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedBriefDto {
    pub id: String,
    pub brief_text: String,
    pub updated_at_ms: i64,
    pub updated_by: String,
    pub revision: i64,
}

/// Compact distilled taste profile learned from main-chat turns and feed reactions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiFeedTasteProfileDto {
    pub id: String,
    pub summary_text: String,
    #[serde(default)]
    pub preferred_topics: Vec<String>,
    #[serde(default)]
    pub avoid_topics: Vec<String>,
    #[serde(default)]
    pub reaction_signals: Vec<String>,
    #[serde(default)]
    pub main_chat_signals: Vec<String>,
    pub activity_score: f64,
    pub updated_at_ms: i64,
}

/// Autonomous local morning/evening scheduler state for the personal editorial feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiFeedScheduleDto {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    pub last_window: String,
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub consecutive_empty: i64,
    pub activity_score: f64,
    pub runs_today: i64,
    pub updated_at_ms: i64,
}

/// Full personal editorial feed snapshot returned by `GET /api/v1/fabushi/feed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiFeedSnapshotResponse {
    #[serde(default)]
    pub items: Vec<FabushiFeedRankedItemDto>,
    pub brief: FabushiFeedBriefDto,
    pub taste: FabushiFeedTasteProfileDto,
    pub schedule: FabushiFeedScheduleDto,
    pub unread_count: usize,
    pub is_generating: bool,
}

/// Request payload for `POST /api/v1/fabushi/feed/generate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedGenerateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_instruction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<i64>,
}

/// Response payload for `POST /api/v1/fabushi/feed/generate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedGenerateResponse {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<FabushiFeedPostDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request payload for `POST /api/v1/fabushi/feed/posts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedCreatePostRequest {
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_shown: Option<String>,
    #[serde(default)]
    pub source_links: Vec<FabushiFeedSourceLinkDto>,
    #[serde(default)]
    pub preview_cards: Vec<FabushiFeedPreviewCardDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_rank: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_kind: Option<String>,
    #[serde(default)]
    pub attachment_cards: Vec<FabushiFeedAttachmentCardDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_hint: Option<String>,
}

/// Request payload for `PATCH /api/v1/fabushi/feed/posts/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedUpdatePostRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_shown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_links: Option<Vec<FabushiFeedSourceLinkDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_cards: Option<Vec<FabushiFeedPreviewCardDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_prompt: Option<String>,
    #[serde(default)]
    pub clear_action_prompt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at_ms: Option<i64>,
    #[serde(default)]
    pub clear_deadline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_read: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_liked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_bookmarked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_reposted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_rank: Option<i64>,
    #[serde(default)]
    pub clear_manual_rank: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_cards: Option<Vec<FabushiFeedAttachmentCardDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub clear_source_origin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default)]
    pub clear_dedup_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_hint: Option<String>,
    #[serde(default)]
    pub clear_target_chat_hint: bool,
}

/// Request payload for `POST /api/v1/fabushi/feed/reorder`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedReorderRequest {
    #[serde(default)]
    pub ordered_post_ids: Vec<String>,
}

/// Response payload for `POST /api/v1/fabushi/feed/reorder`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FabushiFeedReorderResponse {
    pub reordered_count: usize,
    #[serde(default)]
    pub items: Vec<FabushiFeedRankedItemDto>,
}

/// Request payload for `PUT /api/v1/fabushi/feed/brief`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedUpdateBriefRequest {
    pub brief_text: String,
}

/// Response payload for `PUT /api/v1/fabushi/feed/brief`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedUpdateBriefResponse {
    pub brief: FabushiFeedBriefDto,
    pub changed: bool,
    pub triggered_generation: bool,
}

/// Request payload for `POST /api/v1/fabushi/feed/posts/{id}/read`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedMarkReadRequest {
    #[serde(default)]
    pub is_read: Option<bool>,
}

/// Response payload for `DELETE /api/v1/fabushi/feed/posts/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiFeedDeleteResponse {
    pub post_id: String,
    pub deleted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_health_and_overview_roundtrip_serde() {
        let health = FabushiHarnessHealthDto {
            healthy: true,
            brand: "Fabushi".to_string(),
            engine: "fabushi-harness".to_string(),
            canonical_api_prefix: FABUSHI_CANONICAL_API_PREFIX.to_string(),
            deprecated_prefixes: FABUSHI_DEPRECATED_API_PREFIXES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            state_db_ok: true,
            state_db_schema_version: 2,
            state_db_journal_mode: "wal".to_string(),
            memory_service_ok: true,
            recovered_tasks_on_startup: 1,
            cleared_in_flight_receipts_on_startup: 0,
            mcp_healthy_servers: 2,
            mcp_unhealthy_servers: 0,
            active_user_agents: 1,
            active_user_workspaces: 1,
        };
        let mut env_sources = BTreeMap::new();
        env_sources.insert("DATA_DIR".to_string(), "FABUSHI_DATA_DIR".to_string());
        let overview = FabushiHarnessOverviewDto {
            health: health.clone(),
            brand_paths: FabushiHarnessBrandPathsDto {
                brand_name: "Fabushi".to_string(),
                primary_config_dir: "/home/alice/.fabushi".to_string(),
                data_root: "/tmp/fabushi".to_string(),
                primary_env_prefix: "FABUSHI_".to_string(),
                legacy_config_dirs_detected: vec![".hermes".to_string()],
                env_sources,
            },
            tools: FabushiHarnessToolSummaryDto {
                total_registered: 12,
                direct_schema_count: 5,
                deferred_directory_count: 7,
                mcp_servers_total: 2,
                mcp_healthy_servers: 2,
                mcp_unhealthy_servers: 0,
                mcp_tools_total: 4,
            },
            approvals: FabushiHarnessApprovalSummaryDto {
                pending_approvals: 0,
                single_use_policy_enforced: true,
                shell_prefix_generalization_blocked: true,
                untrusted_arg_stripping_enabled: true,
            },
            host_id: "local".to_string(),
            capabilities: vec![
                "fabushi_harness".to_string(),
                "progressive_tools".to_string(),
            ],
            deprecated_routes: vec![FabushiDeprecatedPrefixDto {
                legacy_prefix: "/api/v1/orca".to_string(),
                canonical_prefix: FABUSHI_CANONICAL_API_PREFIX.to_string(),
                deprecated: true,
            }],
        };

        let raw = serde_json::to_string(&overview).expect("serialize overview");
        let parsed: FabushiHarnessOverviewDto =
            serde_json::from_str(&raw).expect("deserialize overview");
        assert_eq!(parsed, overview);
        assert_eq!(parsed.health, health);
    }

    #[test]
    fn canonical_fabushi_aliases_preserve_orca_wire_compatibility() {
        let raw = r#"{"name":"Release Bot","agent":"claude","firstRun":true}"#;
        let canonical: FabushiCreateAgentRequest =
            serde_json::from_str(raw).expect("parse FabushiCreateAgentRequest");
        let legacy: orca_contracts::OrcaCreateBotRequest =
            serde_json::from_str(raw).expect("parse OrcaCreateBotRequest");
        assert_eq!(canonical.name, legacy.name);
        assert_eq!(canonical.agent, legacy.agent);
        assert_eq!(canonical.first_run, legacy.first_run);
    }

    #[test]
    fn feed_contract_dtos_roundtrip_serde() {
        let snapshot = FabushiFeedSnapshotResponse {
            items: vec![FabushiFeedRankedItemDto {
                post: FabushiFeedPostDto {
                    id: "fpost_1".to_string(),
                    title: "Rust 1.90 Notes".to_string(),
                    body: "Concise highlights for your workspace.".to_string(),
                    icon: "🦀".to_string(),
                    category: "Rust".to_string(),
                    why_shown: "Matches your Rust interest.".to_string(),
                    source_links: vec![FabushiFeedSourceLinkDto {
                        label: "Rust Blog".to_string(),
                        url: "https://blog.rust-lang.org/".to_string(),
                        domain: "blog.rust-lang.org".to_string(),
                    }],
                    preview_cards: vec![FabushiFeedPreviewCardDto {
                        title: "Rust Blog".to_string(),
                        excerpt: "Release notes".to_string(),
                        url: "https://blog.rust-lang.org/".to_string(),
                        site_name: "Rust".to_string(),
                        domain: "blog.rust-lang.org".to_string(),
                        image_url: None,
                    }],
                    action_kind: "discuss".to_string(),
                    action_label: "讨论".to_string(),
                    action_prompt: None,
                    deadline_at_ms: None,
                    is_read: false,
                    is_liked: true,
                    is_bookmarked: true,
                    is_reposted: false,
                    like_count: 1,
                    reply_count: 2,
                    repost_count: 0,
                    manual_rank: Some(1),
                    author_bot_id: Some(777_000),
                    author_agent_id: Some("fabushi-ai-bot".to_string()),
                    author_name: "Fabushi".to_string(),
                    author_handle: Some("fabushi_ai_bot".to_string()),
                    author_avatar_shape: Some("fox".to_string()),
                    author_avatar_color: Some("cobalt".to_string()),
                    author_avatar_url: None,
                    trigger_kind: "on_demand".to_string(),
                    created_at_ms: 1_700_000_000_000,
                    updated_at_ms: 1_700_000_000_000,
                    signal_kind: "deadline".to_string(),
                    severity: "high".to_string(),
                    icon_kind: "calendar_deadline".to_string(),
                    attachment_cards: vec![
                        FabushiFeedAttachmentCardDto::Deadline {
                            title: "Simular Box main 删除".to_string(),
                            subtitle: "启动一次 main，保住这台 Box".to_string(),
                            due_at_ms: 1_700_100_000_000,
                            month_label: Some("Dec".to_string()),
                            day_number: Some("8".to_string()),
                            weekday_label: Some("Tue".to_string()),
                            time_label: Some("18:42".to_string()),
                            tone: "critical".to_string(),
                            action_url: Some("fabushi://chat/main".to_string()),
                        },
                        FabushiFeedAttachmentCardDto::Status {
                            badge_label: "等待人工确认".to_string(),
                            title: "Workflow checkpoint".to_string(),
                            subtitle: "Browser login required".to_string(),
                            meta_left: Some("workflow:nightly".to_string()),
                            meta_right: Some("run_1".to_string()),
                            tone: "warning".to_string(),
                            action_url: Some("fabushi://workflows/run_1".to_string()),
                        },
                        FabushiFeedAttachmentCardDto::Checklist {
                            title: "Release Checklist".to_string(),
                            items: vec![
                                FabushiFeedChecklistItemDto {
                                    label: "Run guardrails".to_string(),
                                    done: true,
                                },
                                FabushiFeedChecklistItemDto {
                                    label: "Tag v2.14.0".to_string(),
                                    done: false,
                                },
                            ],
                            action_url: None,
                        },
                    ],
                    source_origin: Some("workflow:nightly".to_string()),
                    dedup_key: Some("wf:nightly:run_1".to_string()),
                    dismissed: false,
                    target_chat_hint: Some("main".to_string()),
                },
                usefulness_score: 52.5,
                is_recent_bucket: true,
            }],
            brief: FabushiFeedBriefDto {
                id: "default".to_string(),
                brief_text: "Focus on Rust systems engineering.".to_string(),
                updated_at_ms: 1_700_000_000_000,
                updated_by: "user".to_string(),
                revision: 2,
            },
            taste: FabushiFeedTasteProfileDto {
                id: "default".to_string(),
                summary_text: "Prefers Rust and GPUI.".to_string(),
                preferred_topics: vec!["Rust".to_string()],
                avoid_topics: vec!["clickbait".to_string()],
                reaction_signals: vec!["liked:Rust".to_string()],
                main_chat_signals: vec!["gpui".to_string()],
                activity_score: 0.72,
                updated_at_ms: 1_700_000_000_000,
            },
            schedule: FabushiFeedScheduleDto {
                id: "default".to_string(),
                last_run_at_ms: Some(1_700_000_000_000),
                next_run_at_ms: Some(1_700_040_000_000),
                last_window: "morning".to_string(),
                last_status: "ok".to_string(),
                last_error: None,
                consecutive_empty: 0,
                activity_score: 0.72,
                runs_today: 1,
                updated_at_ms: 1_700_000_000_000,
            },
            unread_count: 1,
            is_generating: false,
        };

        let raw = serde_json::to_string(&snapshot).expect("serialize feed snapshot");
        let parsed: FabushiFeedSnapshotResponse =
            serde_json::from_str(&raw).expect("deserialize feed snapshot");
        assert_eq!(parsed, snapshot);

        let legacy_raw = r#"{"id":"fpost_legacy","title":"Old","body":"Body","icon":"💬","category":"tech","why_shown":"Why","action_kind":"discuss","action_label":"讨论","is_read":false,"is_liked":false,"author_name":"Fabushi","trigger_kind":"on_demand","created_at_ms":1,"updated_at_ms":1}"#;
        let legacy_dto: FabushiFeedPostDto =
            serde_json::from_str(legacy_raw).expect("deserialize legacy FabushiFeedPostDto");
        assert_eq!(legacy_dto.author_bot_id, None);
        assert!(!legacy_dto.is_bookmarked);
        assert!(!legacy_dto.is_reposted);
        assert_eq!(legacy_dto.like_count, 0);
        assert_eq!(legacy_dto.reply_count, 0);
        assert_eq!(legacy_dto.repost_count, 0);
    }

    #[test]
    fn feed_post_dto_backward_compatible_with_legacy_json() {
        let legacy_json = r#"{
            "id": "fpost_legacy",
            "title": "Legacy Post",
            "body": "Still parses cleanly.",
            "icon": "✨",
            "category": "Tech",
            "why_shown": "Brief match",
            "action_kind": "discuss",
            "action_label": "讨论",
            "is_read": false,
            "is_liked": false,
            "author_name": "Fabushi",
            "trigger_kind": "on_demand",
            "created_at_ms": 1700000000000,
            "updated_at_ms": 1700000000000
        }"#;
        let parsed: FabushiFeedPostDto =
            serde_json::from_str(legacy_json).expect("legacy post json must parse");
        assert_eq!(parsed.signal_kind, "digest_briefing");
        assert_eq!(parsed.severity, "normal");
        assert_eq!(parsed.icon_kind, "sparkle_insight");
        assert!(parsed.attachment_cards.is_empty());
        assert_eq!(parsed.source_origin, None);
        assert_eq!(parsed.dedup_key, None);
        assert!(!parsed.dismissed);
        assert_eq!(parsed.target_chat_hint, None);

        let legacy_create = r#"{"title":"New","body":"Body"}"#;
        let parsed_create: FabushiFeedCreatePostRequest =
            serde_json::from_str(legacy_create).expect("legacy create json must parse");
        assert!(parsed_create.attachment_cards.is_empty());
        assert!(!parsed_create.dismissed);

        let legacy_patch = r#"{"title":"Updated"}"#;
        let parsed_patch: FabushiFeedUpdatePostRequest =
            serde_json::from_str(legacy_patch).expect("legacy patch json must parse");
        assert_eq!(parsed_patch.dismissed, None);
        assert_eq!(parsed_patch.attachment_cards, None);
    }
}
