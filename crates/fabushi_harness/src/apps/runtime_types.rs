//! Wire DTOs and canonical JSON-RPC error codes for `fabushi.host.v1`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::manifest::{AppPlatform, FABUSHI_HOST_PROTOCOL_V1};
use crate::skills::SkillScanReport;


/// Canonical `fabushi.host.v1` JSON-RPC error codes.
pub const RPC_ERR_INVALID_REQUEST: i32 = -32600;
pub const RPC_ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const RPC_ERR_INVALID_PARAMS: i32 = -32602;
pub const RPC_ERR_INTERNAL_ERROR: i32 = -32603;
pub const RPC_ERR_PERMISSION_DENIED: i32 = -32001;
pub const RPC_ERR_APPROVAL_REQUIRED: i32 = -32002;
pub const RPC_ERR_CAPABILITY_UNSUPPORTED: i32 = -32003;
pub const RPC_ERR_NETWORK_BLOCKED: i32 = -32004;
pub const RPC_ERR_QUOTA_EXCEEDED: i32 = -32005;
pub const RPC_ERR_APP_QUARANTINED: i32 = -32006;
pub const RPC_ERR_INTEGRITY_FAILED: i32 = -32007;
pub const RPC_ERR_TIMEOUT: i32 = -32008;
pub const RPC_ERR_OFFLINE_UNAVAILABLE: i32 = -32009;
pub const RPC_ERR_AUTH_CANCELLED: i32 = -32010;
pub const RPC_ERR_SCOPE_DENIED: i32 = -32011;
pub const RPC_ERR_PAYMENT_CANCELLED: i32 = -32012;
pub const RPC_ERR_PAYMENT_FAILED: i32 = -32013;
pub const RPC_ERR_COMPLIANCE_BLOCKED: i32 = -32014;

fn default_host_protocol_v1() -> String {
    FABUSHI_HOST_PROTOCOL_V1.to_string()
}

/// App -> Host JSON-RPC request envelope (`fabushi.host.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeRequest {
    #[serde(default = "default_host_protocol_v1")]
    pub protocol: String,
    pub id: String,
    pub app_id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Structured error payload inside [`HostBridgeResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeError {
    pub code: i32,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Host -> App JSON-RPC response envelope (`fabushi.host.v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeResponse {
    #[serde(default = "default_host_protocol_v1")]
    pub protocol: String,
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<HostBridgeError>,
}

impl HostBridgeResponse {
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(
        id: impl Into<String>,
        code: i32,
        kind: impl Into<String>,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: false,
            result: None,
            error: Some(HostBridgeError {
                code,
                kind: kind.into(),
                message: message.into(),
                details,
            }),
        }
    }
}

/// Snapshot returned by `host.getCapabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCapabilitiesSnapshot {
    pub protocol: String,
    pub host_api_version: String,
    pub platform: AppPlatform,
    pub offline_mode: bool,
    pub granted_capabilities: Vec<String>,
    pub unsupported_capabilities: Vec<String>,
    pub allowed_hosts: Vec<String>,
    pub ai_tools_enabled: bool,
    pub takeover_active: bool,
}

/// Outbound UI/chat/workflow action recorded by the bridge for host-shell consumption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostShellAction {
    pub app_id: String,
    pub method: String,
    pub payload: Value,
}

/// Summary returned after activating an installed app's AI tools, bundled skills, and workflows.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppActivationSummary {
    pub app_id: String,
    pub registered_tools: Vec<String>,
    pub loaded_workflows: Vec<String>,
    pub scanned_skills: BTreeMap<String, SkillScanReport>,
}

/// Preferred execution mode for an installed `.fapp` AI tool contribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiToolExecutionMode {
    /// Try Tier-1 Headless WASM first when `entry.logicWasm` is declared and `!requires_ui`,
    /// automatically falling back to Tier-2 WebMCP WebView when needed.
    #[default]
    Auto,
    /// Strictly execute via Headless WASM (never launch WebView on unavailability).
    #[serde(alias = "wasmOnly")]
    WasmOnly,
    /// Always route to Tier-2 live WebView WebMCP (equivalent to `requiresUi: true`).
    #[serde(alias = "webMcpOnly")]
    WebMcpOnly,
}

impl AiToolExecutionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::WasmOnly => "wasm_only",
            Self::WebMcpOnly => "web_mcp_only",
        }
    }
}

impl super::manifest::AiToolContribution {
    /// Resolves the effective execution mode, giving `requires_ui == Some(true)` safety precedence.
    pub fn effective_execution_mode(&self) -> AiToolExecutionMode {
        if self.requires_ui == Some(true) {
            AiToolExecutionMode::WebMcpOnly
        } else {
            self.execution_mode.unwrap_or(AiToolExecutionMode::Auto)
        }
    }
}

