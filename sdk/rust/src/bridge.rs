#![forbid(unsafe_code)]

//! `fabushi.host.v1` JSON-RPC bridge request/response/event codecs and capability helpers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::HOST_PROTOCOL_V1;
use crate::ui::UiSchema;

/// Canonical JSON-RPC error codes locked in `fabushi.host.v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostErrorCode {
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    InternalError,
    PermissionDenied,
    ApprovalRequired,
    CapabilityUnsupported,
    NetworkBlocked,
    QuotaExceeded,
    AppQuarantined,
    IntegrityFailed,
    Timeout,
    OfflineUnavailable,
}

impl HostErrorCode {
    pub fn code(self) -> i32 {
        match self {
            Self::InvalidRequest => -32600,
            Self::MethodNotFound => -32601,
            Self::InvalidParams => -32602,
            Self::InternalError => -32603,
            Self::PermissionDenied => -32001,
            Self::ApprovalRequired => -32002,
            Self::CapabilityUnsupported => -32003,
            Self::NetworkBlocked => -32004,
            Self::QuotaExceeded => -32005,
            Self::AppQuarantined => -32006,
            Self::IntegrityFailed => -32007,
            Self::Timeout => -32008,
            Self::OfflineUnavailable => -32009,
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::MethodNotFound => "METHOD_NOT_FOUND",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::InternalError => "INTERNAL_ERROR",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::ApprovalRequired => "APPROVAL_REQUIRED",
            Self::CapabilityUnsupported => "CAPABILITY_UNSUPPORTED",
            Self::NetworkBlocked => "NETWORK_BLOCKED",
            Self::QuotaExceeded => "QUOTA_EXCEEDED",
            Self::AppQuarantined => "APP_QUARANTINED",
            Self::IntegrityFailed => "INTEGRITY_FAILED",
            Self::Timeout => "TIMEOUT",
            Self::OfflineUnavailable => "OFFLINE_UNAVAILABLE",
        }
    }

    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            -32600 => Some(Self::InvalidRequest),
            -32601 => Some(Self::MethodNotFound),
            -32602 => Some(Self::InvalidParams),
            -32603 => Some(Self::InternalError),
            -32001 => Some(Self::PermissionDenied),
            -32002 => Some(Self::ApprovalRequired),
            -32003 => Some(Self::CapabilityUnsupported),
            -32004 => Some(Self::NetworkBlocked),
            -32005 => Some(Self::QuotaExceeded),
            -32006 => Some(Self::AppQuarantined),
            -32007 => Some(Self::IntegrityFailed),
            -32008 => Some(Self::Timeout),
            -32009 => Some(Self::OfflineUnavailable),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeRequest {
    pub protocol: String,
    pub id: String,
    pub app_id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeError {
    pub code: i32,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl HostBridgeError {
    pub fn new(code: HostErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.code(),
            kind: code.kind().to_string(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostBridgeResponse {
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
            protocol: HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, error: HostBridgeError) -> Self {
        Self {
            protocol: HOST_PROTOCOL_V1.to_string(),
            id: id.into(),
            ok: false,
            result: None,
            error: Some(error),
        }
    }

    pub fn into_result(self) -> Result<Value, HostBridgeError> {
        if self.ok {
            Ok(self.result.unwrap_or(Value::Null))
        } else {
            Err(self.error.unwrap_or_else(|| {
                HostBridgeError::new(HostErrorCode::InternalError, "unspecified host error")
            }))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostEvent {
    pub protocol: String,
    pub event: String,
    #[serde(default)]
    pub payload: Value,
}

impl HostEvent {
    pub fn new(event: impl Into<String>, payload: Value) -> Self {
        Self {
            protocol: HOST_PROTOCOL_V1.to_string(),
            event: event.into(),
            payload,
        }
    }
}

/// Snapshot returned by `host.getCapabilities` for automatic graceful degradation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HostCapabilitiesSnapshot {
    #[serde(default)]
    pub protocol: String,
    pub platform: String,
    pub host_api_version: String,
    #[serde(default, alias = "offline")]
    pub offline_mode: bool,
    #[serde(default, alias = "granted")]
    pub granted_capabilities: Vec<String>,
    #[serde(default, alias = "unsupported")]
    pub unsupported_capabilities: Vec<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub ai_tools_enabled: bool,
    #[serde(default)]
    pub takeover_active: bool,
}

impl HostCapabilitiesSnapshot {
    pub fn supports(&self, capability: &str) -> bool {
        self.granted_capabilities.iter().any(|c| c == capability)
    }

    pub fn prefers_offline_storage(&self) -> bool {
        self.offline_mode || !self.supports("net.fetch")
    }
}

/// Ergonomic typed builder for canonical `fabushi.host.v1` JSON-RPC requests.
#[derive(Debug, Clone)]
pub struct HostRpcBuilder {
    app_id: String,
    next_id: u64,
}

impl HostRpcBuilder {
    pub fn new(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> HostBridgeRequest {
        let id = format!("rpc-{}", self.next_id);
        self.next_id += 1;
        HostBridgeRequest {
            protocol: HOST_PROTOCOL_V1.to_string(),
            id,
            app_id: self.app_id.clone(),
            method: method.to_string(),
            params,
        }
    }

    pub fn get_capabilities(&mut self) -> HostBridgeRequest {
        self.request("host.getCapabilities", json!({}))
    }

    pub fn get_context(&mut self) -> HostBridgeRequest {
        self.request("host.getContext", json!({}))
    }

    pub fn storage_local_get(&mut self, keys: &[&str]) -> HostBridgeRequest {
        self.request("storage.local.get", json!({ "keys": keys }))
    }

    pub fn storage_local_set(&mut self, items: BTreeMap<String, String>) -> HostBridgeRequest {
        self.request("storage.local.set", json!({ "items": items }))
    }

    pub fn storage_sync_get(&mut self, keys: &[&str]) -> HostBridgeRequest {
        self.request("storage.sync.get", json!({ "keys": keys }))
    }

    pub fn storage_sync_set(&mut self, items: BTreeMap<String, String>) -> HostBridgeRequest {
        self.request("storage.sync.set", json!({ "items": items }))
    }

    pub fn vault_get(&mut self, key: &str) -> HostBridgeRequest {
        self.request("vault.get", json!({ "key": key }))
    }

    pub fn vault_set(&mut self, key: &str, value: &str) -> HostBridgeRequest {
        self.request("vault.set", json!({ "key": key, "value": value }))
    }

    pub fn net_fetch(
        &mut self,
        url: &str,
        method: &str,
        headers: Option<BTreeMap<String, String>>,
        body: Option<Value>,
        timeout_ms: Option<u64>,
    ) -> HostBridgeRequest {
        self.request(
            "net.fetch",
            json!({
                "url": url,
                "method": method,
                "headers": headers,
                "body": body,
                "timeoutMs": timeout_ms,
            }),
        )
    }

    pub fn ui_toast(&mut self, message: &str, level: Option<&str>) -> HostBridgeRequest {
        self.request(
            "ui.toast",
            json!({ "message": message, "level": level.unwrap_or("info") }),
        )
    }

    pub fn ui_haptics(&mut self, style: &str) -> HostBridgeRequest {
        self.request("ui.haptics", json!({ "style": style }))
    }

    pub fn chat_send_card(
        &mut self,
        chat_id: Option<i64>,
        ui_schema: &UiSchema,
        text: Option<&str>,
    ) -> HostBridgeRequest {
        self.request(
            "chat.sendCard",
            json!({
                "chatId": chat_id,
                "uiSchema": ui_schema,
                "text": text,
            }),
        )
    }

    pub fn chat_send_data(&mut self, data: &str) -> HostBridgeRequest {
        self.request("chat.sendData", json!({ "data": data }))
    }

    pub fn ai_register_tools(&mut self, tools: Value) -> HostBridgeRequest {
        self.request("ai.registerTools", json!({ "tools": tools }))
    }

    pub fn ai_emit_state(&mut self, state: Value) -> HostBridgeRequest {
        self.request("ai.emitState", json!({ "state": state }))
    }

    pub fn workflow_trigger(&mut self, workflow_id: &str, inputs: Value) -> HostBridgeRequest {
        self.request(
            "workflow.trigger",
            json!({ "workflowId": workflow_id, "inputs": inputs }),
        )
    }
}
