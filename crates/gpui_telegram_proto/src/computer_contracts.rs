//! Computer & Cloud Server control-plane contracts.
//!
//! Defines device registration, cloud server/sandbox configuration, authorization policies,
//! bot-to-computer bindings, and remote operation/approval DTOs shared across proto, client,
//! server, and desktop crates.

use crate::remote_control_contracts::PowerActionKind;
use serde::{Deserialize, Serialize};

/// Classification of a controllable computer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ComputerNodeKind {
    #[default]
    LocalDevice,
    CloudServer,
    CloudSandbox,
}

impl ComputerNodeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LocalDevice => "local_device",
            Self::CloudServer => "cloud_server",
            Self::CloudSandbox => "cloud_sandbox",
        }
    }

    pub fn default_tier_badge(&self) -> &'static str {
        match self {
            Self::LocalDevice => "本地",
            Self::CloudServer => "云电脑",
            Self::CloudSandbox => "免费",
        }
    }
}

/// Execution authorization policy for a computer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ComputerRunPolicy {
    #[default]
    AskEveryTime,
    AllowReadOnly,
    AlwaysAllowAuthorized,
    Disabled,
}

impl ComputerRunPolicy {
    pub fn default_for_kind(kind: ComputerNodeKind) -> Self {
        match kind {
            ComputerNodeKind::LocalDevice => Self::AskEveryTime,
            ComputerNodeKind::CloudServer | ComputerNodeKind::CloudSandbox => {
                Self::AlwaysAllowAuthorized
            }
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AskEveryTime => "ask_every_time",
            Self::AllowReadOnly => "allow_read_only",
            Self::AlwaysAllowAuthorized => "always_allow_authorized",
            Self::Disabled => "disabled",
        }
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::AskEveryTime => "每次询问",
            Self::AllowReadOnly => "自动允许只读",
            Self::AlwaysAllowAuthorized => "始终允许已授权",
            Self::Disabled => "禁止运行",
        }
    }

    pub fn label_en(&self) -> &'static str {
        match self {
            Self::AskEveryTime => "Ask Every Time",
            Self::AllowReadOnly => "Allow Read-Only",
            Self::AlwaysAllowAuthorized => "Always Allow Authorized",
            Self::Disabled => "Disabled",
        }
    }
}

/// Credential/transport method used to connect to a cloud computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloudAuthMethod {
    #[default]
    SshPassword,
    SshPrivateKey,
    AgentHttpToken,
}

impl CloudAuthMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SshPassword => "ssh_password",
            Self::SshPrivateKey => "ssh_private_key",
            Self::AgentHttpToken => "agent_http_token",
        }
    }
}

/// Type of entity authorized to issue remote commands to a computer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizedControllerKind {
    #[default]
    Device,
    Bot,
    AccountAllBots,
}

/// Authorized controller entry attached to a computer node's ACL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AuthorizedControllerEntry {
    pub controller_id: String,
    pub kind: AuthorizedControllerKind,
    pub display_name: String,
    pub added_at_ms: i64,
}

/// Public view of a registered local device, cloud server, or cloud sandbox.
/// Raw credentials are never exposed in this DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ComputerNodeDto {
    pub node_id: String,
    pub owner_user_id: u64,
    pub kind: ComputerNodeKind,
    pub display_name: String,
    pub ip_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<CloudAuthMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_endpoint_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    pub has_saved_credential: bool,
    pub os_name: String,
    pub resolution: String,
    pub online: bool,
    pub is_current_device: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub tier_badge: String,
    pub run_policy: ComputerRunPolicy,
    pub authorized_controllers: Vec<AuthorizedControllerEntry>,
    pub bound_bot_ids: Vec<u64>,
    pub last_seen_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_frame_data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_ip: Option<String>,
    #[serde(default)]
    pub derp_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub active_session_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_fingerprint: Option<String>,
    #[serde(default)]
    pub is_favorite: bool,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wol_mac_address: Option<String>,
}

/// Request payload for registering or heartbeating the current local device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RegisterLocalComputerRequest {
    pub device_id: String,
    pub display_name: String,
    pub ip_address: String,
    pub os_name: String,
    pub resolution: String,
}

/// Request payload for creating or updating a cloud server node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UpsertCloudComputerRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub display_name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_method: CloudAuthMethod,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_endpoint_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind_bot_id: Option<u64>,
    pub verify_connection: bool,
}

/// Request payload for updating a computer node's run policy, display name, or authorized controllers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UpdateComputerPolicyRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_policy: Option<ComputerRunPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_controller: Option<AuthorizedControllerEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_controller_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Bot-level computer binding and execution preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BotComputerProfileDto {
    pub bot_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_node_id: Option<String>,
    pub persona_prompt: String,
    pub preferred_model: String,
    pub approval_mode: ComputerRunPolicy,
    pub allow_cross_device_control: bool,
    pub allow_cloud_self_config: bool,
    pub updated_at_ms: i64,
}

/// Request payload for updating a bot's bound computer and persona/approval profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UpdateBotComputerRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_node_id: Option<String>,
    pub clear_bound_node: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persona_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ComputerRunPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_cross_device_control: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_cloud_self_config: Option<bool>,
}

/// Operation to execute on a target computer node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteComputerOp {
    ShellExec {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    ReadFile {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<usize>,
    },
    WriteFile {
        path: String,
        content: String,
        #[serde(default)]
        create_dirs: bool,
    },
    ListDir {
        path: String,
    },
    CaptureScreen,
    CaptureFrame {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_cursor: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_frame_hash: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    GuiInput {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    MouseAction {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dx: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dy: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clicks: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_y: Option<i32>,
        #[serde(default)]
        relative: bool,
    },
    PointerEvent {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
        #[serde(default)]
        nx: f32,
        #[serde(default)]
        ny: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dx: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dy: Option<f32>,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    KeyboardAction {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    KeyEvent {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scancode: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        macos_remap: Option<bool>,
    },
    SetStreamConfig {
        #[serde(default)]
        settings: crate::remote_control_contracts::RemoteStreamSettingsDto,
    },
    ClipboardGet,
    ClipboardSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_b64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
    SyncClipboard {
        #[serde(rename = "clipboard_op", alias = "sub_op")]
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    PowerAction {
        action: PowerActionKind,
    },
    DisplayList,
    DisplaySwitch {
        display_index: u32,
    },
    PrivacyScreenToggle {
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    TerminalOp {
        #[serde(rename = "terminal_op", alias = "sub_op")]
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cols: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_name: Option<String>,
    },
    TerminalStreamRead {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<usize>,
    },
    AccessibilityTree {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_depth: Option<u32>,
    },
    SemanticAction {
        element_id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    FileChunkOp {
        #[serde(rename = "chunk_op", alias = "sub_op")]
        op: String,
        transfer_id: String,
        path: String,
        offset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data_b64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_size: Option<u64>,
    },
    FileTransferOp {
        #[serde(rename = "transfer_op", alias = "sub_op")]
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transfer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chunk_index: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chunk_b64: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_size: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256_hex: Option<String>,
    },
    GetSessionTelemetry,
    #[default]
    TestConnection,
}

impl RemoteComputerOp {
    /// Returns true when the operation only inspects state without mutating files, processes, or GUI.
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::ReadFile { .. }
            | Self::ListDir { .. }
            | Self::CaptureScreen
            | Self::CaptureFrame { .. }
            | Self::TestConnection
            | Self::ClipboardGet
            | Self::DisplayList
            | Self::AccessibilityTree { .. }
            | Self::TerminalStreamRead { .. }
            | Self::GetSessionTelemetry => true,
            Self::TerminalOp { op, .. } => matches!(op.as_str(), "ls" | "has" | "read"),
            Self::SyncClipboard { op, .. } => matches!(op.as_str(), "get" | "poll" | "status"),
            Self::FileTransferOp { op, .. } => matches!(op.as_str(), "list" | "status" | "stat"),
            _ => false,
        }
    }
}

/// Request payload for executing a remote operation on a computer node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteComputerCommandRequest {
    pub node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_bot_id: Option<u64>,
    pub caller_label: String,
    pub operation: RemoteComputerOp,
}

/// Queued command waiting for local host polling or user approval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PendingComputerCommandDto {
    pub command_id: String,
    pub node_id: String,
    pub target_device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_bot_id: Option<u64>,
    pub caller_label: String,
    pub requires_user_approval: bool,
    pub approved: bool,
    pub operation: RemoteComputerOp,
    pub created_at_ms: i64,
}

/// Approval decision payload for a pending remote computer command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ApproveComputerCommandRequest {
    pub approved: bool,
}

/// Result returned after executing a remote computer operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteComputerCommandResult {
    pub command_id: String,
    pub node_id: String,
    pub ok: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub entries: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_data_url: Option<String>,
    pub executed_by: String,
    pub duration_ms: u64,
}

/// Combined response for `GET /api/v1/computers`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ComputerListResponse {
    pub computers: Vec<ComputerNodeDto>,
    pub pending_approvals: Vec<PendingComputerCommandDto>,
}
