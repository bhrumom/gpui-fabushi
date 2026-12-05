//! Self-contained wire contracts for Fabushi Harness & legacy `/api/v1/orca/*` compatibility
//! (zero `orca_core` dependency).
//!
//! Canonical `Fabushi*` type aliases are exported in [`crate::fabushi_harness_contracts`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical Unified RPC protocol version.
pub const RUNTIME_PROTOCOL_VERSION: u32 = 3;

/// Canonical nested error detail inside [`OrcaErrorEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaErrorDetail {
    pub code: String,
    pub message: String,
}

/// Canonical REST error envelope: `{"error": {"code": "<snake_case>", "message": "..."}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaErrorEnvelope {
    pub error: OrcaErrorDetail,
}

impl OrcaErrorEnvelope {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error: OrcaErrorDetail {
                code: code.into(),
                message: message.into(),
            },
        }
    }
}

/// Caller scope for Unified RPC v3 envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrcaCallerScope {
    #[default]
    Desktop,
    Cli,
    Bot,
    Server,
    Web,
}

/// Structured RPC error payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaRpcErrorPayload {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
}

/// Unified RPC v3 request envelope (`POST /api/v1/fabushi/rpc`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrcaRpcRequest {
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default = "default_rpc_protocol_version")]
    pub protocol_version: u32,
    #[serde(default)]
    pub caller_scope: OrcaCallerScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

fn default_rpc_protocol_version() -> u32 {
    RUNTIME_PROTOCOL_VERSION
}

/// Unified RPC v3 response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrcaRpcResponse {
    pub ok: bool,
    #[serde(default = "default_rpc_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<OrcaRpcErrorPayload>,
}

impl OrcaRpcResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            protocol_version: RUNTIME_PROTOCOL_VERSION,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            protocol_version: RUNTIME_PROTOCOL_VERSION,
            result: None,
            error: Some(OrcaRpcErrorPayload {
                code: code.into(),
                message: message.into(),
                retryable: None,
            }),
        }
    }
}

/// Wire request for creating a Fabushi harness agent/bot (`POST /api/v1/fabushi/bots`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrcaCreateBotRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, alias = "soul_md", skip_serializing_if = "Option::is_none")]
    pub soul_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(
        default,
        alias = "avatar_color",
        skip_serializing_if = "Option::is_none"
    )]
    pub avatar_color: Option<String>,
    #[serde(default, alias = "first_run", skip_serializing_if = "Option::is_none")]
    pub first_run: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

/// Wire request for updating a Fabushi harness agent/bot (`PATCH /api/v1/fabushi/bots/{id}`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrcaUpdateBotRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, alias = "soul_md", skip_serializing_if = "Option::is_none")]
    pub soul_md: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(
        default,
        alias = "avatar_color",
        skip_serializing_if = "Option::is_none"
    )]
    pub avatar_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcaDeleteBotResponse {
    pub deleted: bool,
    pub bot_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrcaRelayStartResponse {
    pub running: bool,
    pub endpoint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrcaRelayStatusResponse {
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

// Compatibility JSON-object wire aliases for flexible REST payloads
pub type OrcaFromTemplateRequest = Value;
pub type OrcaBotMemberRemovalDto = Value;
pub type OrcaBotConnectorPatchDto = Value;
pub type OrcaBotOfferAnswerUpdateDto = Value;
pub type OrcaMemoryWriteRequest = Value;
pub type OrcaMemoryForgetRequest = Value;
pub type OrcaMemoryUndoRequest = Value;
pub type OrcaTidyUpConfigureDto = Value;
pub type OrcaTidyUpRequest = Value;
pub type OrcaTidyUpUndoRequest = Value;
pub type OrcaCreateItemRequest = Value;
pub type OrcaUpdateItemRequest = Value;
pub type OrcaItemCommentRequest = Value;
pub type OrcaItemSnoozeRequest = Value;
pub type OrcaLookAroundPatchDto = Value;
pub type OrcaLookAroundRequest = Value;
pub type OrcaUpNextActionRequest = Value;
pub type OrcaCreateBotChatRequest = Value;
pub type OrcaBotChatReplyRequest = Value;
pub type OrcaCreateGroupRequest = Value;
pub type OrcaCreateGroupThreadRequest = Value;
pub type OrcaSendGroupMessageRequest = Value;
pub type OrcaHandOverRequest = Value;
pub type OrcaChatTreeRequest = Value;
pub type OrcaCreateAccessRequest = Value;
pub type OrcaDecideAccessRequest = Value;
pub type OrcaPackageExportRequest = Value;
pub type OrcaPackageImportRequest = Value;
pub type OrcaShareSealRequest = Value;
pub type OrcaShareOpenRequest = Value;
pub type OrcaImportRootsDto = Value;
pub type OrcaImportDiscoverRequest = Value;
pub type OrcaRelayToolAuthDto = Value;
pub type OrcaRelayOAuthSeedDto = Value;
pub type OrcaRelayRegisterToolRequest = Value;
pub type OrcaRelayRegisterGrantRequest = Value;
pub type OrcaRelayRevokeRequest = Value;
pub type OrcaWebhookCreateRequest = Value;
pub type OrcaWebhookPatchRequest = Value;
pub type OrcaAutomationCreateRequest = Value;
pub type OrcaAutomationPatchRequest = Value;
pub type OrcaWatchPrRequest = Value;
pub type OrcaTelegramLinkRequest = Value;
pub type OrcaTelegramCardPostRequest = Value;
