//! Computer & Cloud Server control-plane contracts.
//!
//! Defines device registration, cloud server/sandbox configuration, authorization policies,
//! bot-to-computer bindings, and remote operation/approval DTOs shared across proto, client,
//! server, and desktop crates.

use crate::remote_control_contracts::PowerActionKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Classification of a controllable computer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ComputerNodeKind {
    #[default]
    LocalDevice,
    CloudServer,
    CloudSandbox,
    LocalVm,
}

impl ComputerNodeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LocalDevice => "local_device",
            Self::CloudServer => "cloud_server",
            Self::CloudSandbox => "cloud_sandbox",
            Self::LocalVm => "local_vm",
        }
    }

    pub fn default_tier_badge(&self) -> &'static str {
        match self {
            Self::LocalDevice => "本地",
            Self::CloudServer => "云电脑",
            Self::CloudSandbox => "免费",
            Self::LocalVm => "本地VM",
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
            ComputerNodeKind::CloudServer
            | ComputerNodeKind::CloudSandbox
            | ComputerNodeKind::LocalVm => Self::AlwaysAllowAuthorized,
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

fn default_primary_display() -> String {
    "primary".to_string()
}

/// Target scope for a CUA 2.0 input or verification action.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionTarget {
    Window {
        pid: u32,
        window_id: u64,
    },
    Desktop {
        #[serde(default = "default_primary_display")]
        display_id: String,
    },
}

impl Default for ActionTarget {
    fn default() -> Self {
        Self::Desktop {
            display_id: default_primary_display(),
        }
    }
}

/// Preferred input delivery mode for `RemoteComputerOp::TargetedAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InputDeliveryMode {
    Background,
    Foreground,
    #[default]
    Auto,
}

impl InputDeliveryMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
            Self::Auto => "auto",
        }
    }
}

/// Observation capture mode for `RemoteComputerOp::GetWindowState`.
///
/// - `Som` (default): Set-of-Mark hybrid (accessibility tree + single-window screenshot).
/// - `Ax`: Accessibility tree only (zero screen capture overhead).
/// - `Vision`: Single-window screenshot only (skip accessibility tree walk).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowCaptureMode {
    #[default]
    Som,
    Ax,
    Vision,
}

impl WindowCaptureMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Som => "som",
            Self::Ax => "ax",
            Self::Vision => "vision",
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "som" | "hybrid" | "both" => Some(Self::Som),
            "ax" | "a11y" | "accessibility" | "tree" => Some(Self::Ax),
            "vision" | "screenshot" | "image" | "px" => Some(Self::Vision),
            _ => None,
        }
    }
}

/// Semantic postcondition predicate kind evaluated by `RemoteComputerOp::VerifyState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StatePredicateKind {
    #[default]
    WindowExists,
    WindowBounds,
    ElementExists,
    ElementValueEquals,
    ElementValueContains,
    ElementEnabled,
    ElementSelected,
}

/// Single semantic postcondition predicate checked during `RemoteComputerOp::VerifyState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StatePredicateDto {
    pub kind: StatePredicateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_contains: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_bool: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_bounds: Option<[i32; 4]>,
    #[serde(default)]
    pub negate: bool,
}

/// Tri-state verification outcome for semantic postcondition checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    Satisfied,
    Unsatisfied,
    #[default]
    Unknown,
}

/// Per-predicate evaluation entry within `VerifyStateResultDto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PredicateEvalDto {
    pub index: usize,
    pub kind: StatePredicateKind,
    pub outcome: VerifyOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Aggregated tri-state verification result returned by `RemoteComputerOp::VerifyState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct VerifyStateResultDto {
    pub outcome: VerifyOutcome,
    pub stable_samples_observed: u8,
    pub elapsed_ms: u64,
    pub predicates: Vec<PredicateEvalDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_data_url: Option<String>,
}

/// Running GUI application summary returned by `RemoteComputerOp::ListApps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppInfoDto {
    pub pid: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub focused: bool,
    pub window_count: u32,
}

/// Top-level window metadata returned by `RemoteComputerOp::ListWindows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowInfoDto {
    pub pid: u32,
    pub window_id: u64,
    pub title: String,
    pub app_name: String,
    pub bounds: [i32; 4],
    pub focused: bool,
    pub minimized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<u32>,
}

/// Session-scoped window snapshot returned by `RemoteComputerOp::GetWindowState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowStateSnapshotDto {
    pub snapshot_id: String,
    pub frame_id: u64,
    pub session_id: String,
    pub pid: u32,
    pub window_id: u64,
    pub title: String,
    pub bounds: [i32; 4],
    pub scale_factor_x100: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub focused: bool,
    pub minimized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<crate::remote_control_contracts::AccessibilityNodeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_data_url: Option<String>,
    pub captured_at_ms: i64,
}

/// Self-describing per-feature support status inside `HostCapabilitiesDto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CapabilityEntryDto {
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}

/// Self-describing host capability matrix returned by `RemoteComputerOp::GetCapabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HostCapabilitiesDto {
    pub os: String,
    pub arch: String,
    pub daemon_version: String,
    pub runtime_kind: String,
    pub a11y: CapabilityEntryDto,
    pub background_input: CapabilityEntryDto,
    pub window_capture: CapabilityEntryDto,
    pub desktop_stream: CapabilityEntryDto,
    pub h264_hw: CapabilityEntryDto,
    pub audio_loopback: CapabilityEntryDto,
    pub cursor_shape: CapabilityEntryDto,
    pub local_vm: CapabilityEntryDto,
    #[serde(default)]
    pub features: BTreeMap<String, CapabilityEntryDto>,
    #[serde(default)]
    pub single_window_capture_supported: bool,
    #[serde(default)]
    pub background_pixel_input_supported: bool,
    #[serde(default)]
    pub focus_auto_restore_supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_cua_backend: Option<String>,
}

/// Multiplayer cursor presence indicator returned by `RemoteComputerOp::ListPresence`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentCursorPresenceDto {
    pub session_id: String,
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub nx: f32,
    pub ny: f32,
    pub shape: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_action: Option<String>,
    pub is_human: bool,
    pub updated_at_ms: i64,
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
    GetCapabilities,
    ListApps,
    ListWindows {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
    },
    GetWindowState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_depth: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_screenshot: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture_mode: Option<WindowCaptureMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        crop_bounds: Option<[i32; 4]>,
    },
    TargetedAction {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        target: ActionTarget,
        #[serde(default)]
        delivery: InputDeliveryMode,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        element_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scroll_y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_frame_id: Option<u64>,
    },
    VerifyState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        pid: u32,
        window_id: u64,
        predicates: Vec<StatePredicateDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stable_samples: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_screenshot: Option<bool>,
    },
    ListPresence,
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
            | Self::GetSessionTelemetry
            | Self::GetCapabilities
            | Self::ListApps
            | Self::ListWindows { .. }
            | Self::GetWindowState { .. }
            | Self::VerifyState { .. }
            | Self::ListPresence => true,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_control_contracts::AccessibilityNodeDto;

    #[test]
    fn local_vm_node_kind_policy_and_serde_roundtrip() {
        assert_eq!(ComputerNodeKind::LocalVm.as_str(), "local_vm");
        assert_eq!(ComputerNodeKind::LocalVm.default_tier_badge(), "本地VM");
        assert_eq!(
            ComputerRunPolicy::default_for_kind(ComputerNodeKind::LocalVm),
            ComputerRunPolicy::AlwaysAllowAuthorized
        );

        let json = serde_json::to_string(&ComputerNodeKind::LocalVm)
            .expect("serialize ComputerNodeKind::LocalVm");
        assert_eq!(json, "\"local_vm\"");
        let parsed: ComputerNodeKind =
            serde_json::from_str(&json).expect("deserialize ComputerNodeKind::LocalVm");
        assert_eq!(parsed, ComputerNodeKind::LocalVm);
    }

    #[test]
    fn action_target_and_input_delivery_mode_roundtrip() {
        let win = ActionTarget::Window {
            pid: 4242,
            window_id: 9001,
        };
        let win_json = serde_json::to_string(&win).expect("serialize window ActionTarget");
        let win_val: serde_json::Value =
            serde_json::from_str(&win_json).expect("parse window ActionTarget JSON");
        assert_eq!(win_val["kind"], "window");
        assert_eq!(win_val["pid"], 4242);
        assert_eq!(win_val["window_id"], 9001);
        let parsed_win: ActionTarget =
            serde_json::from_str(&win_json).expect("deserialize window ActionTarget");
        assert_eq!(parsed_win, win);

        let default_desktop: ActionTarget = serde_json::from_str(r#"{"kind":"desktop"}"#)
            .expect("deserialize desktop ActionTarget with default display_id");
        assert_eq!(
            default_desktop,
            ActionTarget::Desktop {
                display_id: "primary".to_string(),
            }
        );
        assert_eq!(ActionTarget::default(), default_desktop);

        let custom_desktop = ActionTarget::Desktop {
            display_id: "display-2".to_string(),
        };
        let custom_json =
            serde_json::to_string(&custom_desktop).expect("serialize desktop ActionTarget");
        let parsed_desktop: ActionTarget =
            serde_json::from_str(&custom_json).expect("deserialize desktop ActionTarget");
        assert_eq!(parsed_desktop, custom_desktop);

        assert_eq!(InputDeliveryMode::default(), InputDeliveryMode::Auto);
        for (mode, expected) in [
            (InputDeliveryMode::Background, "\"background\""),
            (InputDeliveryMode::Foreground, "\"foreground\""),
            (InputDeliveryMode::Auto, "\"auto\""),
        ] {
            let encoded = serde_json::to_string(&mode).expect("serialize InputDeliveryMode");
            assert_eq!(encoded, expected);
            let decoded: InputDeliveryMode =
                serde_json::from_str(&encoded).expect("deserialize InputDeliveryMode");
            assert_eq!(decoded, mode);
        }
    }

    #[test]
    fn cua_v2_dtos_json_roundtrip_and_legacy_a11y_compat() {
        let legacy_node: AccessibilityNodeDto = serde_json::from_str(
            r#"{"element_id":"macos-ax:10:0","role":"AXButton","name":"Save","actions":["press"]}"#,
        )
        .expect("legacy AccessibilityNodeDto must deserialize");
        assert_eq!(legacy_node.element_token, None);
        assert_eq!(legacy_node.enabled, None);
        assert_eq!(legacy_node.selected, None);
        assert_eq!(legacy_node.focused, None);
        assert!(legacy_node.custom_actions.is_empty());

        let snapshot = WindowStateSnapshotDto {
            snapshot_id: "s00000001".to_string(),
            frame_id: 7,
            session_id: "sess-a".to_string(),
            pid: 512,
            window_id: 88,
            title: "Fabushi Editor".to_string(),
            bounds: [10, 20, 1280, 800],
            scale_factor_x100: 200,
            logical_width: 1280,
            logical_height: 800,
            focused: true,
            minimized: false,
            tree: Some(AccessibilityNodeDto {
                element_id: "macos-ax:512:root".to_string(),
                role: "AXWindow".to_string(),
                name: Some("Fabushi Editor".to_string()),
                value: None,
                bounds: Some([10, 20, 1280, 800]),
                actions: vec!["focus".to_string()],
                children: vec![AccessibilityNodeDto {
                    element_id: "macos-ax:512:0".to_string(),
                    role: "AXButton".to_string(),
                    name: Some("Send".to_string()),
                    value: None,
                    bounds: Some([1180, 740, 80, 32]),
                    actions: vec!["press".to_string()],
                    children: Vec::new(),
                    element_token: Some("s00000001:1".to_string()),
                    enabled: Some(true),
                    selected: Some(false),
                    focused: Some(true),
                    custom_actions: vec!["AXShowMenu".to_string()],
                }],
                element_token: Some("s00000001:0".to_string()),
                enabled: Some(true),
                selected: None,
                focused: Some(true),
                custom_actions: Vec::new(),
            }),
            frame_data_url: Some("data:image/jpeg;base64,AAAA".to_string()),
            captured_at_ms: 1_765_000_000_000,
        };
        let snap_json = serde_json::to_string(&snapshot).expect("serialize WindowStateSnapshotDto");
        let parsed_snap: WindowStateSnapshotDto =
            serde_json::from_str(&snap_json).expect("deserialize WindowStateSnapshotDto");
        assert_eq!(parsed_snap, snapshot);

        let app = AppInfoDto {
            pid: 512,
            name: "Fabushi".to_string(),
            bundle_id: Some("com.fabushi.desktop".to_string()),
            focused: true,
            window_count: 2,
        };
        let parsed_app: AppInfoDto = serde_json::from_str(
            &serde_json::to_string(&app).expect("serialize AppInfoDto"),
        )
        .expect("deserialize AppInfoDto");
        assert_eq!(parsed_app, app);

        let window = WindowInfoDto {
            pid: 512,
            window_id: 88,
            title: "Fabushi Editor".to_string(),
            app_name: "Fabushi".to_string(),
            bounds: [10, 20, 1280, 800],
            focused: true,
            minimized: false,
            display_id: Some(1),
        };
        let parsed_window: WindowInfoDto = serde_json::from_str(
            &serde_json::to_string(&window).expect("serialize WindowInfoDto"),
        )
        .expect("deserialize WindowInfoDto");
        assert_eq!(parsed_window, window);

        let sparse_pred: StatePredicateDto =
            serde_json::from_str(r#"{"kind":"element_exists"}"#)
                .expect("deserialize sparse StatePredicateDto");
        assert_eq!(sparse_pred.kind, StatePredicateKind::ElementExists);
        assert!(!sparse_pred.negate);
        assert_eq!(sparse_pred.element_token, None);

        let verify_result = VerifyStateResultDto {
            outcome: VerifyOutcome::Satisfied,
            stable_samples_observed: 2,
            elapsed_ms: 145,
            predicates: vec![
                PredicateEvalDto {
                    index: 0,
                    kind: StatePredicateKind::WindowBounds,
                    outcome: VerifyOutcome::Satisfied,
                    reason: None,
                },
                PredicateEvalDto {
                    index: 1,
                    kind: StatePredicateKind::ElementValueContains,
                    outcome: VerifyOutcome::Unknown,
                    reason: Some("ax attribute unavailable".to_string()),
                },
            ],
            frame_data_url: None,
        };
        let parsed_verify: VerifyStateResultDto = serde_json::from_str(
            &serde_json::to_string(&verify_result).expect("serialize VerifyStateResultDto"),
        )
        .expect("deserialize VerifyStateResultDto");
        assert_eq!(parsed_verify, verify_result);

        let mut features = BTreeMap::new();
        features.insert(
            "focus_guard".to_string(),
            CapabilityEntryDto {
                supported: true,
                backend: Some("macos_ax".to_string()),
                limitation: None,
            },
        );
        let caps = HostCapabilitiesDto {
            os: "macos".to_string(),
            arch: "aarch64".to_string(),
            daemon_version: "2.19.0".to_string(),
            runtime_kind: "native".to_string(),
            a11y: CapabilityEntryDto {
                supported: true,
                backend: Some("AXUIElement".to_string()),
                limitation: None,
            },
            background_input: CapabilityEntryDto {
                supported: true,
                backend: Some("AXUIElement".to_string()),
                limitation: Some("pixel fallback requires foreground".to_string()),
            },
            window_capture: CapabilityEntryDto {
                supported: true,
                backend: Some("ScreenCaptureKit".to_string()),
                limitation: None,
            },
            desktop_stream: CapabilityEntryDto {
                supported: true,
                backend: Some("ScreenCaptureKit".to_string()),
                limitation: None,
            },
            h264_hw: CapabilityEntryDto {
                supported: true,
                backend: Some("VideoToolbox".to_string()),
                limitation: None,
            },
            audio_loopback: CapabilityEntryDto {
                supported: false,
                backend: None,
                limitation: Some("requires ScreenCaptureKit audio permission".to_string()),
            },
            cursor_shape: CapabilityEntryDto {
                supported: true,
                backend: Some("NSCursor".to_string()),
                limitation: None,
            },
            local_vm: CapabilityEntryDto {
                supported: true,
                backend: Some("lume".to_string()),
                limitation: None,
            },
            features,
            single_window_capture_supported: true,
            background_pixel_input_supported: true,
            focus_auto_restore_supported: true,
            active_cua_backend: Some("Fabushi Native CUA 2.0 (Background)".to_string()),
        };
        let parsed_caps: HostCapabilitiesDto = serde_json::from_str(
            &serde_json::to_string(&caps).expect("serialize HostCapabilitiesDto"),
        )
        .expect("deserialize HostCapabilitiesDto");
        assert_eq!(parsed_caps, caps);

        let legacy_caps: HostCapabilitiesDto = serde_json::from_str(
            r#"{"os":"macos","arch":"aarch64","daemon_version":"2.30.0","runtime_kind":"native"}"#,
        )
        .expect("legacy HostCapabilitiesDto JSON without new fields must deserialize");
        assert!(!legacy_caps.single_window_capture_supported);
        assert!(!legacy_caps.background_pixel_input_supported);
        assert!(!legacy_caps.focus_auto_restore_supported);
        assert_eq!(legacy_caps.active_cua_backend, None);

        assert_eq!(WindowCaptureMode::default(), WindowCaptureMode::Som);
        for (mode, expected) in [
            (WindowCaptureMode::Som, "\"som\""),
            (WindowCaptureMode::Ax, "\"ax\""),
            (WindowCaptureMode::Vision, "\"vision\""),
        ] {
            let encoded = serde_json::to_string(&mode).expect("serialize WindowCaptureMode");
            assert_eq!(encoded, expected);
            let decoded: WindowCaptureMode =
                serde_json::from_str(&encoded).expect("deserialize WindowCaptureMode");
            assert_eq!(decoded, mode);
            assert_eq!(WindowCaptureMode::parse_opt(mode.as_str()), Some(mode));
        }

        let presence = AgentCursorPresenceDto {
            session_id: "sess-a".to_string(),
            label: "Coder Agent".to_string(),
            x: 640,
            y: 360,
            nx: 0.5,
            ny: 0.5,
            shape: "pointer".to_string(),
            badge: Some("AI".to_string()),
            active_action: Some("click s00000001:1".to_string()),
            is_human: false,
            updated_at_ms: 1_765_000_000_123,
        };
        let parsed_presence: AgentCursorPresenceDto = serde_json::from_str(
            &serde_json::to_string(&presence).expect("serialize AgentCursorPresenceDto"),
        )
        .expect("deserialize AgentCursorPresenceDto");
        assert_eq!(parsed_presence, presence);
    }

    #[test]
    fn cua_v2_remote_computer_ops_roundtrip_and_is_read_only() {
        let read_only_ops = vec![
            RemoteComputerOp::GetCapabilities,
            RemoteComputerOp::ListApps,
            RemoteComputerOp::ListWindows { pid: Some(512) },
            RemoteComputerOp::GetWindowState {
                session_id: Some("sess-a".to_string()),
                pid: 512,
                window_id: Some(88),
                max_depth: Some(6),
                include_screenshot: Some(true),
                capture_mode: Some(WindowCaptureMode::Som),
                crop_bounds: Some([10, 20, 300, 200]),
            },
            RemoteComputerOp::VerifyState {
                session_id: Some("sess-a".to_string()),
                pid: 512,
                window_id: 88,
                predicates: vec![
                    StatePredicateDto {
                        kind: StatePredicateKind::WindowExists,
                        ..Default::default()
                    },
                    StatePredicateDto {
                        kind: StatePredicateKind::ElementValueEquals,
                        element_token: Some("s00000001:1".to_string()),
                        expected_value: Some("Done".to_string()),
                        ..Default::default()
                    },
                    StatePredicateDto {
                        kind: StatePredicateKind::ElementEnabled,
                        role: Some("AXButton".to_string()),
                        name_contains: Some("Submit".to_string()),
                        expected_bool: Some(true),
                        ..Default::default()
                    },
                    StatePredicateDto {
                        kind: StatePredicateKind::ElementSelected,
                        expected_bool: Some(false),
                        negate: true,
                        ..Default::default()
                    },
                ],
                timeout_ms: Some(5000),
                stable_samples: Some(2),
                include_screenshot: Some(false),
            },
            RemoteComputerOp::ListPresence,
        ];

        for op in read_only_ops {
            assert!(op.is_read_only(), "expected read-only op: {op:?}");
            let json = serde_json::to_string(&op).expect("serialize read-only CUA 2.0 op");
            let parsed: RemoteComputerOp =
                serde_json::from_str(&json).expect("deserialize read-only CUA 2.0 op");
            assert_eq!(parsed, op);
        }

        let legacy_win_state: RemoteComputerOp = serde_json::from_str(
            r#"{"op":"get_window_state","pid":512,"window_id":88}"#,
        )
        .expect("legacy GetWindowState JSON without capture_mode/crop_bounds must deserialize");
        assert_eq!(
            legacy_win_state,
            RemoteComputerOp::GetWindowState {
                session_id: None,
                pid: 512,
                window_id: Some(88),
                max_depth: None,
                include_screenshot: None,
                capture_mode: None,
                crop_bounds: None,
            }
        );

        let targeted = RemoteComputerOp::TargetedAction {
            session_id: Some("sess-a".to_string()),
            target: ActionTarget::Window {
                pid: 512,
                window_id: 88,
            },
            delivery: InputDeliveryMode::Background,
            action: "drag".to_string(),
            element_token: Some("s00000001:1".to_string()),
            x: Some(10),
            y: Some(20),
            end_x: Some(200),
            end_y: Some(240),
            scroll_x: Some(0),
            scroll_y: Some(-120),
            text: None,
            key: None,
            modifiers: vec!["cmd".to_string()],
            expected_frame_id: Some(7),
        };
        assert!(!targeted.is_read_only());
        let targeted_json =
            serde_json::to_string(&targeted).expect("serialize TargetedAction");
        let parsed_targeted: RemoteComputerOp =
            serde_json::from_str(&targeted_json).expect("deserialize TargetedAction");
        assert_eq!(parsed_targeted, targeted);

        let minimal_targeted: RemoteComputerOp = serde_json::from_str(
            r#"{"op":"targeted_action","target":{"kind":"desktop"},"action":"click","x":100,"y":200}"#,
        )
        .expect("deserialize minimal TargetedAction");
        assert_eq!(
            minimal_targeted,
            RemoteComputerOp::TargetedAction {
                session_id: None,
                target: ActionTarget::Desktop {
                    display_id: "primary".to_string(),
                },
                delivery: InputDeliveryMode::Auto,
                action: "click".to_string(),
                element_token: None,
                x: Some(100),
                y: Some(200),
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: Vec::new(),
                expected_frame_id: None,
            }
        );
    }
}
