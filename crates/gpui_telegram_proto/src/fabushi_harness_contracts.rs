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
}
