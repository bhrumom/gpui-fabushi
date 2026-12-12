//! Canonical types, error taxonomy, and security boundary definitions for Layer 1
//! `fabushi_harness::browser_service`.

use std::path::PathBuf;

use bot_browser::{BrowserRunRequest, SnapshotCaptureOptions};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Canonical Fabushi Browser RPC & guide version aligned with v2.60.0.
pub const BROWSER_RPC_VERSION: &str = "2.60.0";

/// Default timeout in milliseconds for RPC browser actions & scripts.
pub const DEFAULT_BROWSER_RPC_TIMEOUT_MS: u64 = 30_000;

/// Maximum timeout in milliseconds allowed per RPC call.
pub const MAX_BROWSER_RPC_TIMEOUT_MS: u64 = 180_000;

/// Maximum JavaScript source size accepted by `browser.js` / `browser.code` (256 KiB).
pub const MAX_BROWSER_CODE_BYTES: usize = 256 * 1024;

/// Maximum length for space display names and emergency-stop reasons.
pub const MAX_LABEL_CHARS: usize = 256;

/// All canonical `browser.*` RPC methods handled by [`super::rpc::FabushiBrowserRpcHandler`].
pub const BROWSER_RPC_METHODS: &[&str] = &[
    "browser.status",
    "browser.spaces",
    "browser.tabs",
    "browser.snapshot",
    "browser.run",
    "browser.js",
    "browser.code",
    "browser.profiles",
    "browser.emergency_stop",
];

/// Returns `true` when `method` is one of the canonical `browser.*` RPC methods.
pub fn is_browser_rpc_method(method: &str) -> bool {
    BROWSER_RPC_METHODS.contains(&method.trim())
}

/// Trust-claim, privilege escalation, policy-bypass, and ownership-spoofing parameter keys
/// that MUST NEVER be accepted from untrusted LLM or external RPC payloads.
pub const UNTRUSTED_BROWSER_RPC_FIELDS: &[&str] = &[
    "allowedRoots",
    "allowed_roots",
    "approveNode",
    "approve_node",
    "rejectNode",
    "reject_node",
    "activeTurnOwner",
    "active_turn_owner",
    "userControlled",
    "user_controlled",
    "costCredits",
    "cost_credits",
    "walletBalance",
    "wallet_balance",
    "approvalThreshold",
    "approval_threshold",
    "agentsCreditsAllowed",
    "agents_credits_allowed",
    "permissionSet",
    "permission_set",
    "permissions",
    "grantPermissions",
    "grant_permissions",
    "preApproved",
    "pre_approved",
    "preApprovedByCaller",
    "pre_approved_by_caller",
    "approvalDecision",
    "approval_decision",
    "bypassPolicy",
    "bypass_policy",
    "bypassProxyPolicy",
    "bypass_proxy_policy",
    "allowPrivateProxy",
    "allow_private_proxy",
    "rawProxyPasswordRead",
    "raw_proxy_password_read",
    "proxyPasswordRead",
    "proxy_password_read",
    "allowDirectFallback",
    "allow_direct_fallback",
    "disableFailClosed",
    "disable_fail_closed",
    "bypassSsrf",
    "bypass_ssrf",
    "vaultMasterKey",
    "vault_master_key",
    "skipGuard",
    "skip_guard",
    "allowlistOverride",
    "allowlist_override",
    "originPolicyOverride",
    "origin_policy_override",
    "ownershipOverride",
    "ownership_override",
];

/// Host-authoritative caller context injected by the transport boundary (Server AuthBearer,
/// Official MCP OAuth token, or Local Desktop/Daemon IPC). Never deserialized from RPC params.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserRpcContext {
    pub member_id: String,
    pub caller_scope: String,
    pub requester_id: Option<String>,
}

impl Default for BrowserRpcContext {
    fn default() -> Self {
        Self {
            member_id: "local".to_string(),
            caller_scope: "internal".to_string(),
            requester_id: None,
        }
    }
}

impl BrowserRpcContext {
    pub fn new(member_id: impl Into<String>, caller_scope: impl Into<String>) -> Self {
        let member = member_id.into();
        let clean_member = if member.trim().is_empty() {
            "local".to_string()
        } else {
            member.trim().to_string()
        };
        let scope = caller_scope.into();
        let clean_scope = if scope.trim().is_empty() {
            "internal".to_string()
        } else {
            scope.trim().to_string()
        };
        Self {
            member_id: clean_member,
            caller_scope: clean_scope,
            requester_id: None,
        }
    }

    pub fn with_requester(mut self, requester_id: impl Into<String>) -> Self {
        let raw = requester_id.into();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            self.requester_id = Some(trimmed.to_string());
        }
        self
    }

    pub fn effective_member_id<'a>(&'a self, fallback: &'a str) -> &'a str {
        let trimmed = self.member_id.trim();
        if trimmed.is_empty() {
            fallback
        } else {
            trimmed
        }
    }
}

/// Structured error returned by [`super::rpc::FabushiBrowserRpcHandler`].
#[derive(Debug, Clone, Error)]
pub enum BrowserRpcError {
    #[error("{0}")]
    InvalidArgument(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    PermissionDenied(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{message} Remediation: {remediation}")]
    Unavailable { message: String, remediation: String },
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    Internal(String),
}

impl BrowserRpcError {
    pub fn unavailable(message: impl Into<String>, remediation: impl Into<String>) -> Self {
        Self::Unavailable {
            message: message.into(),
            remediation: remediation.into(),
        }
    }

    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::PermissionDenied(_) => "permission_denied",
            Self::Conflict(_) => "conflict",
            Self::Unavailable { .. } => "browser_unavailable",
            Self::Timeout(_) => "browser_timeout",
            Self::Internal(_) => "browser_internal_error",
        }
    }

    pub const fn http_status_code(&self) -> u16 {
        match self {
            Self::InvalidArgument(_) => 400,
            Self::NotFound(_) => 404,
            Self::PermissionDenied(_) => 403,
            Self::Conflict(_) => 409,
            Self::Unavailable { .. } => 503,
            Self::Timeout(_) => 504,
            Self::Internal(_) => 500,
        }
    }

    pub fn remediation(&self) -> Option<&str> {
        match self {
            Self::Unavailable { remediation, .. } => Some(remediation.as_str()),
            _ => None,
        }
    }
}

/// Configuration for [`super::live::LiveBrowserRpcService`].
#[derive(Debug, Clone)]
pub struct LiveBrowserRpcConfig {
    pub data_dir: PathBuf,
    pub browser_instance_id: Option<String>,
    pub default_member_id: String,
    pub default_timeout_ms: u64,
    pub max_code_bytes: usize,
}

impl LiveBrowserRpcConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            browser_instance_id: None,
            default_member_id: "local".to_string(),
            default_timeout_ms: DEFAULT_BROWSER_RPC_TIMEOUT_MS,
            max_code_bytes: MAX_BROWSER_CODE_BYTES,
        }
    }

    pub fn with_default_member_id(mut self, member_id: impl Into<String>) -> Self {
        let raw = member_id.into();
        if !raw.trim().is_empty() {
            self.default_member_id = raw.trim().to_string();
        }
        self
    }

    pub fn with_browser_instance_id(mut self, instance_id: impl Into<String>) -> Self {
        let raw = instance_id.into();
        if !raw.trim().is_empty() {
            self.browser_instance_id = Some(raw.trim().to_string());
        }
        self
    }
}

/// Lifecycle state of an Agent TaskSpace tracked by `LiveBrowserRpcService`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSpaceStatus {
    #[default]
    Ready,
    UserControl,
    Finished,
    Closed,
}

impl TaskSpaceStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::UserControl => "user_control",
            Self::Finished => "finished",
            Self::Closed => "closed",
        }
    }
}

/// Persisted metadata for one TaskSpace in the local index (paired with immutable `PageLedgerStore`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpaceRecord {
    pub space_id: u64,
    pub name: String,
    pub status: TaskSpaceStatus,
    pub ownership: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub kept_tabs: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// External JSON summary of a managed tab inside a TaskSpace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceTabSummary {
    pub label: String,
    pub target_id: String,
    pub opened_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub active: bool,
    pub source: String,
}

/// External JSON summary of a TaskSpace returned by `browser.spaces` / `browser.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpaceSummary {
    pub space_id: String,
    pub numeric_id: u64,
    pub name: String,
    pub status: TaskSpaceStatus,
    pub ownership: String,
    pub user_control_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub tab_count: usize,
    pub tabs: Vec<SpaceTabSummary>,
    pub kept_tabs: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Normalized action for `browser.spaces`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSpaceAction {
    List,
    Create,
    Claim,
    HandOff,
    TakeOver,
    Finish,
}

impl BrowserSpaceAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Create => "create",
            Self::Claim => "claim",
            Self::HandOff => "hand_off",
            Self::TakeOver => "take_over",
            Self::Finish => "finish",
        }
    }
}

/// Normalized action for `browser.tabs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserTabsAction {
    List,
    Open,
    Close,
    Switch,
}

impl BrowserTabsAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Open => "open",
            Self::Close => "close",
            Self::Switch => "switch",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedSpacesParams {
    pub action: BrowserSpaceAction,
    pub space_id: Option<u64>,
    pub name: Option<String>,
    pub keep: bool,
    pub url: Option<String>,
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedTabsParams {
    pub action: BrowserTabsAction,
    pub space_id: Option<u64>,
    pub session_id: Option<String>,
    pub url: Option<String>,
    pub tab_id: Option<String>,
    pub source: Option<String>,
    pub timeout_ms: Option<u64>,
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedSnapshotParams {
    pub tab_id: Option<String>,
    pub space_id: Option<u64>,
    pub session_id: Option<String>,
    pub options: SnapshotCaptureOptions,
    pub scope_name: String,
    pub all_frames: bool,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ParsedRunParams {
    pub request: BrowserRunRequest,
    pub space_id: Option<u64>,
    pub tab_id: Option<String>,
    pub session_id: Option<String>,
    pub timeout_ms: Option<u64>,
    pub distill: bool,
}

#[derive(Debug, Clone)]
pub struct ParsedJsParams {
    pub code: String,
    pub space_id: Option<u64>,
    pub tab_id: Option<String>,
    pub session_id: Option<String>,
    pub timeout_ms: Option<u64>,
    pub distill: bool,
    pub args: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct ParsedEmergencyStopParams {
    pub reason: String,
    pub space_id: Option<u64>,
}
