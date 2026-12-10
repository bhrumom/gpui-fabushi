//! Canonical data models and error taxonomy for unified server-side harness operations
//! (`fabushi_harness::server_ops`), replacing the legacy `orca_core`/`orca_bots`/`orca_ide` split.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Canonical local execution host identifier (formerly `orca_core::LOCAL_EXECUTION_HOST_ID`).
pub const LOCAL_EXECUTION_HOST_ID: &str = "local";

/// Structured error type for [`super::FabushiServerOps`] with HTTP status mapping.
#[derive(Debug, Error)]
pub enum ServerOpsError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("service unavailable: {0}")]
    Unavailable(String),
    #[error("storage error: {0}")]
    Storage(#[from] crate::storage::StorageError),
    #[error("memory error: {0}")]
    Memory(#[from] crate::memory::MemoryError),
    #[error("workspace error: {0}")]
    Workspace(#[from] crate::workspace::WorkspaceError),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

impl ServerOpsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::InvalidArgument(_) => "invalid_argument",
            Self::Conflict(_) => "conflict",
            Self::Unauthorized(_) => "unauthorized",
            Self::PermissionDenied(_) => "permission_denied",
            Self::Unavailable(_) => "unavailable",
            Self::Workspace(ws_err) => match ws_err {
                crate::workspace::WorkspaceError::PathEscape { .. } => "workspace_path_escape",
                crate::workspace::WorkspaceError::NotAGitRepository { .. }
                | crate::workspace::WorkspaceError::InvalidWorkspaceDir { .. }
                | crate::workspace::WorkspaceError::InvalidBranchName { .. }
                | crate::workspace::WorkspaceError::UnbornHead { .. } => "invalid_argument",
                crate::workspace::WorkspaceError::BranchAlreadyCheckedOut { .. }
                | crate::workspace::WorkspaceError::UnregisteredExistingPath { .. } => "conflict",
                _ => "internal_error",
            },
            Self::Storage(_) | Self::Memory(_) | Self::Serde(_) => "internal_error",
        }
    }

    pub fn http_status_code(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::InvalidArgument(_) => 400,
            Self::Conflict(_) => 409,
            Self::Unauthorized(_) => 401,
            Self::PermissionDenied(_) => 403,
            Self::Unavailable(_) => 503,
            Self::Workspace(ws_err) => match ws_err {
                crate::workspace::WorkspaceError::PathEscape { .. } => 403,
                crate::workspace::WorkspaceError::NotAGitRepository { .. }
                | crate::workspace::WorkspaceError::InvalidWorkspaceDir { .. }
                | crate::workspace::WorkspaceError::InvalidBranchName { .. }
                | crate::workspace::WorkspaceError::UnbornHead { .. } => 400,
                crate::workspace::WorkspaceError::BranchAlreadyCheckedOut { .. }
                | crate::workspace::WorkspaceError::UnregisteredExistingPath { .. } => 409,
                _ => 500,
            },
            Self::Storage(_) | Self::Memory(_) | Self::Serde(_) => 500,
        }
    }

    /// Actionable recovery hint returned in `/api/v1/fabushi/*` error envelopes.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::NotFound(_) => {
                "Verify the resource ID exists in your current account workspace via the corresponding GET list endpoint under /api/v1/fabushi/."
            }
            Self::InvalidArgument(_) => {
                "Check the required field names, JSON types, and constraints described in the error message and retry."
            }
            Self::Conflict(_) => {
                "Choose a unique identifier or update the existing resource via PATCH instead of POST."
            }
            Self::Unauthorized(_) => {
                "Provide the webhook signing secret via `X-Webhook-Secret` or `Authorization: Bearer <secret>` and retry."
            }
            Self::PermissionDenied(_) => {
                "Verify ownership, resource enabled state, and required approval grants before retrying."
            }
            Self::Unavailable(_) => {
                "Verify required backend dependencies or provider credentials are configured under Fabushi settings and retry."
            }
            Self::Workspace(crate::workspace::WorkspaceError::PathEscape { .. }) => {
                "Specify a Git repository strictly inside your isolated workspace root."
            }
            Self::Workspace(
                crate::workspace::WorkspaceError::NotAGitRepository { .. }
                | crate::workspace::WorkspaceError::InvalidWorkspaceDir { .. }
                | crate::workspace::WorkspaceError::InvalidBranchName { .. }
                | crate::workspace::WorkspaceError::UnbornHead { .. },
            ) => {
                "Pass a valid Git repository directory with at least one commit and a valid branch name."
            }
            Self::Workspace(
                crate::workspace::WorkspaceError::BranchAlreadyCheckedOut { .. }
                | crate::workspace::WorkspaceError::UnregisteredExistingPath { .. },
            ) => {
                "Choose an unused branch name or clean up existing worktrees and retry."
            }
            Self::Storage(_) | Self::Memory(_) | Self::Workspace(_) | Self::Serde(_) => {
                "Retry once; if the issue persists, inspect server logs correlated by `x-request-id`."
            }
        }
    }
}

impl From<crate::browser_service::BrowserRpcError> for ServerOpsError {
    fn from(err: crate::browser_service::BrowserRpcError) -> Self {
        match err {
            crate::browser_service::BrowserRpcError::InvalidArgument(msg) => {
                Self::InvalidArgument(msg)
            }
            crate::browser_service::BrowserRpcError::NotFound(msg) => Self::NotFound(msg),
            crate::browser_service::BrowserRpcError::PermissionDenied(msg) => {
                Self::PermissionDenied(msg)
            }
            crate::browser_service::BrowserRpcError::Conflict(msg) => Self::Conflict(msg),
            crate::browser_service::BrowserRpcError::Unavailable {
                message,
                remediation,
            } => Self::Unavailable(format!("{message} Remediation: {remediation}")),
            crate::browser_service::BrowserRpcError::Timeout(msg) => Self::Unavailable(msg),
            crate::browser_service::BrowserRpcError::Internal(msg) => Self::Unavailable(msg),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotRecord {
    pub id: String,
    pub name: String,
    pub agent: String,
    #[serde(default)]
    pub soul_md: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub avatar_color: Option<String>,
    #[serde(default)]
    pub skill_projects: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateBotInput {
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub soul_md: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub avatar_color: Option<String>,
    #[serde(default)]
    pub skill_projects: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PatchBotInput {
    pub name: Option<String>,
    pub agent: Option<String>,
    pub soul_md: Option<String>,
    pub avatar: Option<String>,
    pub avatar_color: Option<String>,
    pub skill_projects: Option<Vec<String>>,
    pub metadata: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotItemRecord {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub status: String,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotGroupRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub member_bot_ids: Vec<String>,
    #[serde(default)]
    pub description: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpNextEntry {
    pub id: String,
    pub bot_id: String,
    pub prompt: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookRecord {
    pub id: String,
    pub bot_id: String,
    pub name: String,
    pub secret_sha256: String,
    pub enabled: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookCallRecord {
    pub call_id: String,
    pub hook_id: String,
    pub event: String,
    pub payload: Value,
    pub status: String,
    pub received_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationWatchRecord {
    pub id: String,
    pub bot_id: String,
    pub kind: String,
    pub target: String,
    pub status: String,
    #[serde(default)]
    pub config: Value,
    pub created_at: String,
    pub last_woken_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeEntry {
    pub id: String,
    pub repo_root: String,
    pub path: String,
    pub branch: String,
    pub status: String,
    #[serde(default)]
    pub proxy_port: Option<u16>,
    #[serde(default)]
    pub label: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffAnnotationRecord {
    pub id: String,
    pub worktree_id: Option<String>,
    pub file_path: String,
    pub line: u32,
    pub comment: String,
    pub author: String,
    pub resolved: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub content_type: String,
    pub body: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationRunRecord {
    pub run_id: String,
    pub title: String,
    pub status: String,
    pub host_id: String,
    pub generation: u64,
    #[serde(default)]
    pub metadata: Value,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationTaskRecord {
    pub task_id: String,
    pub run_id: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub output: Option<Value>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationMessageRecord {
    pub message_id: String,
    pub run_id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationGateRecord {
    pub gate_id: String,
    pub run_id: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub resolution: Option<Value>,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionHostRecord {
    pub host_id: String,
    pub display_name: String,
    pub endpoint: Option<String>,
    pub status: String,
    pub is_selected: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultIndexDoc {
    pub doc_id: String,
    pub title: String,
    pub path: String,
    pub body: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntryRecord {
    pub entry_id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerOpsSummary {
    pub bots_count: usize,
    pub groups_count: usize,
    pub webhooks_count: usize,
    pub automations_count: usize,
    pub worktrees_count: usize,
    pub orchestration_runs_count: usize,
    pub artifacts_count: usize,
}
