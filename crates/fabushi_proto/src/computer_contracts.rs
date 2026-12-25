//! Computer & Cloud Server control-plane contracts.
//!
//! Defines device registration, cloud server/sandbox configuration, authorization policies,
//! bot-to-computer bindings, and remote operation/approval DTOs shared across proto, client,
//! server, and desktop crates.

use crate::remote_control_contracts::{
    CursorMotionStyle, CursorShape, PowerActionKind, StreamTargetKind, WindowStreamFrameDto,
    WindowStreamMode, WindowStreamTicketDto,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_factor: Option<f32>,
    #[serde(default)]
    pub som_marks_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ax_diff_markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub som_legend: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_shape: Option<CursorShape>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_style: Option<CursorMotionStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_combo_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window_bounds: Option<[i32; 4]>,
}

/// Single drag stroke descriptor for [`RichCuaAction::ParallelMouseDrag`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ParallelDragStrokeDto {
    pub from_x: i32,
    pub from_y: i32,
    pub to_x: i32,
    pub to_y: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u32>,
}

/// Rich typed CUA 2.0 action payloads executed natively by `FabushiCuaRuntime`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rich_action", rename_all = "snake_case")]
pub enum RichCuaAction {
    InvokeMenu {
        path: Vec<String>,
    },
    WindowManage {
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
    },
    LaunchApp {
        target: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        urls: Vec<String>,
    },
    KillApp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bundle_id: Option<String>,
    },
    ClipboardRead {
        #[serde(default)]
        include_text: bool,
    },
    ClipboardWrite {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
    },
    MouseDown {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
    },
    MouseUp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
    },
    ParallelMouseDrag {
        strokes: Vec<ParallelDragStrokeDto>,
    },
    FocusAndType {
        x: i32,
        y: i32,
        text: String,
        #[serde(default)]
        replace: bool,
        #[serde(default)]
        submit_enter: bool,
    },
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree_format: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_accessibility_tree: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_image_dimension: Option<u32>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        som_id: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capture_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coord_space: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_post_screenshot: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rich_action: Option<RichCuaAction>,
    },
    InvokeMenu {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<u64>,
        path: Vec<String>,
        #[serde(default)]
        delivery: InputDeliveryMode,
    },
    WindowManage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        pid: u32,
        window_id: u64,
        #[serde(rename = "window_op", alias = "action")]
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
    },
    LaunchApp {
        target: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        urls: Vec<String>,
    },
    KillApp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bundle_id: Option<String>,
    },
    ClipboardRead {
        #[serde(default)]
        include_text: bool,
    },
    ClipboardWrite {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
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
            | Self::ClipboardRead { .. }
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

/// Active input controller for a live software/computer stream session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverController {
    #[default]
    Agent,
    User,
}

impl TakeoverController {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::User => "user",
        }
    }
}

/// Event-specific payload carried by [`ComputerWindowStreamEventDto`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ComputerWindowStreamEventKind {
    StreamOpened {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket: Option<WindowStreamTicketDto>,
        #[serde(default)]
        mode: WindowStreamMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime_kind: Option<String>,
    },
    FrameUpdated {
        frame: WindowStreamFrameDto,
    },
    AgentCursorMoved {
        cursor: AgentCursorPresenceDto,
    },
    HumanCheckpointTriggered {
        reason: String,
        message: String,
    },
    TakeoverStateChanged {
        controller: TakeoverController,
    },
    StreamClosed {
        reason: String,
    },
}

impl Default for ComputerWindowStreamEventKind {
    fn default() -> Self {
        Self::StreamClosed {
            reason: String::new(),
        }
    }
}

/// Live CUA 2.0 software window / sandbox stream event broadcast from
/// `LiveComputerUseCoordinator` to Desktop UI and chat-bound floating windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ComputerWindowStreamEventDto {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_chat_id: Option<u64>,
    pub node_id: String,
    pub target: StreamTargetKind,
    pub timestamp_ms: i64,
    pub kind: ComputerWindowStreamEventKind,
}

/// Category of host state that may be inspected and explicitly approved for Sandbox Teleport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TeleportItemKind {
    #[default]
    File,
    BrowserProfile,
    AppWorkspace,
    CredentialSecret,
}

impl TeleportItemKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::File => "file",
            Self::BrowserProfile => "browser_profile",
            Self::AppWorkspace => "app_workspace",
            Self::CredentialSecret => "credential_secret",
        }
    }

    /// Returns `true` for item kinds that always carry sensitive credentials, cookies,
    /// or session tokens and require explicit per-item user acknowledgement.
    pub fn is_inherently_sensitive(&self) -> bool {
        matches!(self, Self::BrowserProfile | Self::CredentialSecret)
    }
}

fn deserialize_must_be_false<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = bool::deserialize(deserializer)?;
    if value {
        return Err(serde::de::Error::custom(
            "TeleportManifestItemDto.default_selected must always be false",
        ));
    }
    Ok(false)
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Single inspectable candidate entry inside a [`TeleportManifestDto`].
///
/// Security invariant: `default_selected` MUST ALWAYS be `false` so no host file,
/// browser profile, workspace, or secret can ever be exported silently by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportManifestItemDto {
    pub item_id: String,
    pub kind: TeleportItemKind,
    pub label: String,
    pub path_hint: String,
    pub size_bytes: u64,
    pub sensitive: bool,
    #[serde(default, deserialize_with = "deserialize_must_be_false")]
    pub default_selected: bool,
}

impl TeleportManifestItemDto {
    /// Constructs a Teleport item enforcing `default_selected = false` and forcing
    /// `sensitive = true` for inherently sensitive kinds (`BrowserProfile`, `CredentialSecret`).
    pub fn new(
        item_id: impl Into<String>,
        kind: TeleportItemKind,
        label: impl Into<String>,
        path_hint: impl Into<String>,
        size_bytes: u64,
        sensitive: bool,
    ) -> Self {
        Self {
            item_id: item_id.into(),
            kind,
            label: label.into(),
            path_hint: path_hint.into(),
            size_bytes,
            sensitive: sensitive || kind.is_inherently_sensitive(),
            default_selected: false,
        }
    }

    /// Returns `true` if this item is flagged sensitive or belongs to an inherently sensitive kind.
    pub fn is_sensitive(&self) -> bool {
        self.sensitive || self.kind.is_inherently_sensitive()
    }

    /// Validates fail-closed security invariants for this manifest item.
    pub fn validate(&self) -> Result<(), String> {
        if self.item_id.trim().is_empty() {
            return Err("teleport manifest item_id must not be empty".to_string());
        }
        if self.default_selected {
            return Err(format!(
                "teleport manifest item '{}' violates invariant: default_selected must be false",
                self.item_id
            ));
        }
        if self.kind.is_inherently_sensitive() && !self.sensitive {
            return Err(format!(
                "teleport manifest item '{}' of kind '{}' must be flagged sensitive",
                self.item_id,
                self.kind.as_str()
            ));
        }
        Ok(())
    }
}

/// Inspectable session Teleport proposal presented to the user for explicit consent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportManifestDto {
    pub manifest_id: String,
    pub source_app: String,
    pub target_sandbox_id: String,
    pub items: Vec<TeleportManifestItemDto>,
    pub created_at_ms: i64,
}

impl TeleportManifestDto {
    /// Validates manifest-level and per-item invariants (fail-closed).
    pub fn validate(&self) -> Result<(), String> {
        if self.manifest_id.trim().is_empty() {
            return Err("teleport manifest_id must not be empty".to_string());
        }
        let mut seen = BTreeSet::new();
        for item in &self.items {
            item.validate()?;
            if !seen.insert(item.item_id.as_str()) {
                return Err(format!(
                    "duplicate teleport manifest item_id '{}'",
                    item.item_id
                ));
            }
        }
        Ok(())
    }

    /// Verifies that a host-minted [`TeleportApprovalDto`] explicitly approves valid items,
    /// explicitly acknowledges every selected sensitive item, and carries a valid SHA-256 digest.
    pub fn validate_approval(&self, approval: &TeleportApprovalDto) -> Result<(), String> {
        self.validate()?;
        if approval.manifest_id.trim().is_empty() || approval.manifest_id != self.manifest_id {
            return Err("teleport approval manifest_id mismatch".to_string());
        }
        if approval.approved_item_ids.is_empty() {
            return Err("teleport approval must include at least one approved item".to_string());
        }
        if !is_valid_sha256_hex(&approval.sha256_digest) {
            return Err("teleport approval sha256_digest must be a 64-character hex string".to_string());
        }
        for approved_id in &approval.approved_item_ids {
            let Some(item) = self.items.iter().find(|entry| entry.item_id == *approved_id) else {
                return Err(format!(
                    "teleport approval references unknown item_id '{approved_id}'"
                ));
            };
            if item.is_sensitive()
                && !approval
                    .acknowledged_sensitive_ids
                    .iter()
                    .any(|ack_id| ack_id == approved_id)
            {
                return Err(format!(
                    "sensitive teleport item '{approved_id}' was not explicitly acknowledged"
                ));
            }
        }
        Ok(())
    }
}

/// Host-minted explicit user consent payload required before executing a Teleport transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportApprovalDto {
    pub manifest_id: String,
    pub approved_item_ids: Vec<String>,
    pub acknowledged_sensitive_ids: Vec<String>,
    pub sha256_digest: String,
    pub approved_at_ms: i64,
}

/// Lifecycle status of a consented Teleport import transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TeleportTransferStatus {
    #[default]
    Pending,
    Completed,
    Rejected,
    Failed,
}

impl TeleportTransferStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
        }
    }
}

/// Result returned after verifying and importing consented Teleport items into a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TeleportTransferResultDto {
    pub manifest_id: String,
    pub status: TeleportTransferStatus,
    pub imported_count: u32,
    pub sha256_verified: bool,
    pub destination_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Single recorded CUA action step with bounded before/after thumbnails and verification state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TrajectoryStepDto {
    pub step_index: u32,
    pub timestamp_ms: i64,
    pub action_name: String,
    pub target_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_y: Option<i32>,
    pub delivery_mode: InputDeliveryMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_frame_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_frame_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_marker_frame_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_summary: Option<String>,
    pub duration_ms: u64,
}

/// Structured replayable CUA action trajectory bound to a computer node and optional chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaTrajectoryDto {
    pub trajectory_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<u64>,
    pub node_id: String,
    pub title: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub steps: Vec<TrajectoryStepDto>,
    #[serde(default)]
    pub ffmpeg_render_available: bool,
}

/// Loopback guest daemon endpoint, live media ticket, and host capabilities
/// attached to a running local VM or container sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SandboxStreamAttachmentDto {
    pub sandbox_id: String,
    pub runtime_kind: String,
    pub guestd_endpoint_loopback: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_ticket: Option<WindowStreamTicketDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<HostCapabilitiesDto>,
}

impl SandboxStreamAttachmentDto {
    /// Returns `true` only when `guestd_endpoint_loopback` uses `http://` or `https://`
    /// and targets a strict loopback host (`127.0.0.1`, `[::1]`, or `localhost`).
    pub fn is_loopback_endpoint(&self) -> bool {
        let trimmed = self.guestd_endpoint_loopback.trim();
        let rest = if let Some(r) = trimmed.strip_prefix("http://") {
            r
        } else if let Some(r) = trimmed.strip_prefix("https://") {
            r
        } else {
            return false;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return false;
        }
        if let Some(after_bracket) = authority.strip_prefix("[::1]") {
            return after_bracket.is_empty()
                || after_bracket
                    .strip_prefix(':')
                    .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        }
        let (host, port_opt) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if let Some(port) = port_opt {
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
        }
        host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost")
    }
}

// ============================================================================
// Fabushi Computer-Use 3.0 Fusion Wire Contracts
// ============================================================================

/// Execution mode governing how Fabushi interacts with the host desktop or target app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CuaInteractionModeDto {
    /// Plans commands and verifies targeting without synthesizing OS input.
    #[default]
    #[serde(alias = "dry-run")]
    DryRun,
    /// Acts inside a target app via AX/UIA/AT-SPI or PID-scoped events without moving the user's pointer.
    Background,
    /// Real foreground HID mouse & keyboard control; requires explicit `drive_consent`.
    Drive,
    /// Teaching & screen-annotation mode only; never synthesizes OS input.
    Guide,
}

impl CuaInteractionModeDto {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Background => "background",
            Self::Drive => "drive",
            Self::Guide => "guide",
        }
    }
}

/// Capture privacy scope negotiated for a Fabushi Computer-Use session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum CapturePrivacyScopeDto {
    /// Full-display capture (excluding Fabushi's own protected windows).
    #[default]
    Screen,
    /// Private single-application capture bound to process identity (`pid` + `process_start_time_us`).
    #[serde(alias = "app-private")]
    AppPrivate {
        #[serde(default)]
        pid: u32,
        #[serde(default)]
        process_start_time_us: u64,
        #[serde(default)]
        app_name: String,
    },
}

/// Pointer movement tolerance preset governing automatic human-priority yield.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PointerToleranceDto {
    /// 2 pointer moves within 250ms.
    Sensitive,
    /// 3 pointer moves within 250ms (default).
    #[default]
    Standard,
    /// 3 pointer moves within 500ms and >= 48pt straight-line displacement (assistive pointers).
    Assistive,
}

impl PointerToleranceDto {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sensitive => "sensitive",
            Self::Standard => "standard",
            Self::Assistive => "assistive",
        }
    }
}

/// Active Fabushi screen overlay annotation or Markdown answer card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaDrawItemDto {
    pub id: String,
    pub verb: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub color_hex: String,
    pub keep: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_index: Option<u32>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub brand_header: String,
    pub brand_mark: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

/// Six-Clock latency waterfall breakdown for a single Fabushi Computer-Use command (milliseconds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaSixClocksDto {
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_response_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_wait_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<f64>,
}

/// Per-vendor screen-sharing disclosure status & explicit user consent record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaVendorDisclosureDto {
    pub vendor: String,
    pub consented: bool,
    pub status_label: String,
}

/// Synchronized Fabushi Computer-Use 3.0 session state snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaFusionStateDto {
    pub session_id: String,
    pub mode: CuaInteractionModeDto,
    pub drive_consent: bool,
    pub capture_scope: CapturePrivacyScopeDto,
    pub pointer_tolerance: PointerToleranceDto,
    pub draw_visible: bool,
    pub consented_vendors: Vec<String>,
    pub active_drawings: Vec<CuaDrawItemDto>,
    pub recent_clocks: Vec<CuaSixClocksDto>,
    pub private_guard_tripped: bool,
    pub repeat_strikes: u32,
}

/// Request updating mode, consent, capture scope, pointer tolerance, draw visibility, or vendor disclosure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaModeUpdateRequestDto {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<CuaInteractionModeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_consent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_scope: Option<CapturePrivacyScopeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_tolerance: Option<PointerToleranceDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_visible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_disclosure_grant: Option<CuaVendorDisclosureDto>,
}

/// Request applying or clearing a Fabushi Guide / Draw overlay command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaDrawRequestDto {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(default)]
    pub clear: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_visible: Option<bool>,
}

/// Request evaluating a zero-model deterministic instant command against the active session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaInstantRequestDto {
    pub session_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_height: Option<u32>,
}

/// Response from evaluating a zero-model deterministic instant command through safety & mode preflight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CuaInstantResponseDto {
    pub matched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verb: Option<String>,
    #[serde(default)]
    pub requires_confirmation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_control_contracts::{
        AccessibilityNodeDto, RemoteDirtyRectDto, WindowStreamPolicyDto,
    };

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
            capture_id: Some("cap_00000001".to_string()),
            image_width: Some(1280),
            image_height: Some(800),
            scale_factor: Some(2.0),
            som_marks_count: 1,
            observations: vec!["Status: Ready".to_string()],
            ax_diff_markdown: Some("+ [1] AXButton \"Send\"".to_string()),
            tree_markdown: Some("[0] AXWindow \"Fabushi Editor\"\n  [1] AXButton \"Send\"".to_string()),
            som_legend: Some("[#1] AXButton \"Send\" token=s00000001:1".to_string()),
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
            cursor_shape: Some(CursorShape::Pointer),
            motion_style: Some(CursorMotionStyle::SignatureArc),
            key_combo_chip: Some("⌘C".to_string()),
            delivery_chip: Some("bg".to_string()),
            target_chip: Some("ax".to_string()),
            target_window_bounds: Some([10, 20, 1280, 800]),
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
                since: Some("latest".to_string()),
                query: Some("Save|Submit".to_string()),
                tree_format: Some("markdown".to_string()),
                include_accessibility_tree: Some(true),
                max_image_dimension: Some(1280),
            },
            RemoteComputerOp::ClipboardRead { include_text: true },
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
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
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
            som_id: Some(3),
            capture_id: Some("cap_00000001".to_string()),
            coord_space: Some("image".to_string()),
            include_post_screenshot: Some(true),
            rich_action: Some(RichCuaAction::FocusAndType {
                x: 100,
                y: 200,
                text: "你好 Fabushi".to_string(),
                replace: true,
                submit_enter: false,
            }),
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
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            }
        );

        let mutating_rich_ops = vec![
            RemoteComputerOp::InvokeMenu {
                session_id: Some("sess-a".to_string()),
                pid: 512,
                window_id: Some(88),
                path: vec!["File".to_string(), "Save".to_string()],
                delivery: InputDeliveryMode::Auto,
            },
            RemoteComputerOp::WindowManage {
                session_id: Some("sess-a".to_string()),
                pid: 512,
                window_id: 88,
                op: "set_frame".to_string(),
                x: Some(100),
                y: Some(120),
                width: Some(1024),
                height: Some(768),
            },
            RemoteComputerOp::LaunchApp {
                target: "WeChat".to_string(),
                args: vec![],
                urls: vec![],
            },
            RemoteComputerOp::KillApp {
                pid: Some(512),
                bundle_id: None,
            },
            RemoteComputerOp::ClipboardWrite {
                text: Some("hello".to_string()),
                image_path: None,
                file_path: None,
            },
        ];
        for op in mutating_rich_ops {
            assert!(!op.is_read_only());
            let encoded = serde_json::to_string(&op).expect("serialize rich op");
            let decoded: RemoteComputerOp =
                serde_json::from_str(&encoded).expect("deserialize rich op");
            assert_eq!(decoded, op);
        }
    }

    #[test]
    fn computer_window_stream_event_all_variants_roundtrip() {
        assert_eq!(TakeoverController::default(), TakeoverController::Agent);
        assert_eq!(
            serde_json::to_string(&TakeoverController::Agent).expect("serialize Agent"),
            "\"agent\""
        );
        assert_eq!(
            serde_json::to_string(&TakeoverController::User).expect("serialize User"),
            "\"user\""
        );
        assert_eq!(TakeoverController::Agent.as_str(), "agent");
        assert_eq!(TakeoverController::User.as_str(), "user");

        let target = StreamTargetKind::Window {
            pid: 700,
            window_id: 1234,
            app_name: "Finder".to_string(),
            title: "Downloads".to_string(),
        };
        let events = vec![
            ComputerWindowStreamEventDto {
                session_id: "sess-stream-1".to_string(),
                bound_chat_id: Some(9001),
                node_id: "local:1:dev-a".to_string(),
                target: target.clone(),
                timestamp_ms: 1_765_000_001_000,
                kind: ComputerWindowStreamEventKind::StreamOpened {
                    ticket: Some(WindowStreamTicketDto {
                        session_id: "sess-stream-1".to_string(),
                        target: target.clone(),
                        media_ws_url: "ws://127.0.0.1:3211/media?ticket=tok123".to_string(),
                        ticket_token: Some("tok123".to_string()),
                        ticket_expires_at_ms: 1_765_000_061_000,
                        codecs: vec!["h264".to_string(), "png".to_string()],
                        max_fps: 24,
                        max_dimension: 1440,
                        interactive: false,
                        policy: WindowStreamPolicyDto::default(),
                    }),
                    mode: WindowStreamMode::Watch,
                    runtime_kind: Some("local_window".to_string()),
                },
            },
            ComputerWindowStreamEventDto {
                session_id: "sess-stream-1".to_string(),
                bound_chat_id: Some(9001),
                node_id: "local:1:dev-a".to_string(),
                target: target.clone(),
                timestamp_ms: 1_765_000_001_050,
                kind: ComputerWindowStreamEventKind::FrameUpdated {
                    frame: WindowStreamFrameDto {
                        session_id: "sess-stream-1".to_string(),
                        seq: 1,
                        timestamp_ms: 1_765_000_001_050,
                        width: 1280,
                        height: 720,
                        codec: "png".to_string(),
                        is_keyframe: true,
                        payload_b64: "AAAA".to_string(),
                        cursor_overlay: Vec::new(),
                        dirty_rect: Some(RemoteDirtyRectDto {
                            x: 0,
                            y: 0,
                            width: 1280,
                            height: 720,
                        }),
                    },
                },
            },
            ComputerWindowStreamEventDto {
                session_id: "sess-stream-1".to_string(),
                bound_chat_id: Some(9001),
                node_id: "local:1:dev-a".to_string(),
                target: target.clone(),
                timestamp_ms: 1_765_000_001_100,
                kind: ComputerWindowStreamEventKind::AgentCursorMoved {
                    cursor: AgentCursorPresenceDto {
                        session_id: "sess-stream-1".to_string(),
                        label: "Fabushi Agent".to_string(),
                        x: 240,
                        y: 180,
                        nx: 0.2,
                        ny: 0.25,
                        shape: "pointer".to_string(),
                        badge: Some("AI".to_string()),
                        active_action: Some("click".to_string()),
                        is_human: false,
                        updated_at_ms: 1_765_000_001_100,
                        cursor_shape: Some(CursorShape::Pointer),
                        motion_style: Some(CursorMotionStyle::SignatureArc),
                        key_combo_chip: None,
                        delivery_chip: Some("bg".to_string()),
                        target_chip: Some("ax".to_string()),
                        target_window_bounds: None,
                    },
                },
            },
            ComputerWindowStreamEventDto {
                session_id: "sess-stream-1".to_string(),
                bound_chat_id: Some(9001),
                node_id: "local:1:dev-a".to_string(),
                target: target.clone(),
                timestamp_ms: 1_765_000_001_200,
                kind: ComputerWindowStreamEventKind::HumanCheckpointTriggered {
                    reason: "login_wall".to_string(),
                    message: "Please sign in to continue.".to_string(),
                },
            },
            ComputerWindowStreamEventDto {
                session_id: "sess-stream-1".to_string(),
                bound_chat_id: Some(9001),
                node_id: "local:1:dev-a".to_string(),
                target: target.clone(),
                timestamp_ms: 1_765_000_001_300,
                kind: ComputerWindowStreamEventKind::TakeoverStateChanged {
                    controller: TakeoverController::User,
                },
            },
            ComputerWindowStreamEventDto {
                session_id: "sess-stream-1".to_string(),
                bound_chat_id: None,
                node_id: "local:1:dev-a".to_string(),
                target,
                timestamp_ms: 1_765_000_001_400,
                kind: ComputerWindowStreamEventKind::StreamClosed {
                    reason: "user_closed".to_string(),
                },
            },
        ];

        for event in events {
            let encoded =
                serde_json::to_string(&event).expect("serialize ComputerWindowStreamEventDto");
            let decoded: ComputerWindowStreamEventDto =
                serde_json::from_str(&encoded).expect("deserialize ComputerWindowStreamEventDto");
            assert_eq!(decoded, event);
        }
    }

    #[test]
    fn consented_teleport_invariants_and_roundtrip() {
        assert!(!TeleportItemKind::File.is_inherently_sensitive());
        assert!(!TeleportItemKind::AppWorkspace.is_inherently_sensitive());
        assert!(TeleportItemKind::BrowserProfile.is_inherently_sensitive());
        assert!(TeleportItemKind::CredentialSecret.is_inherently_sensitive());
        assert!(!TeleportManifestItemDto::default().default_selected);

        // Constructor must always keep default_selected = false and force sensitive on secret kinds.
        let file_item = TeleportManifestItemDto::new(
            "item-doc",
            TeleportItemKind::File,
            "Project Brief",
            "~/Documents/brief.md",
            4096,
            false,
        );
        assert!(!file_item.default_selected);
        assert!(!file_item.is_sensitive());

        let profile_item = TeleportManifestItemDto::new(
            "item-chrome",
            TeleportItemKind::BrowserProfile,
            "Chrome Profile",
            "~/Library/Application Support/Google/Chrome/Default",
            10_485_760,
            false,
        );
        assert!(!profile_item.default_selected);
        assert!(profile_item.sensitive);
        assert!(profile_item.is_sensitive());

        // Deserializing default_selected = true MUST fail closed.
        let forged_true = serde_json::from_str::<TeleportManifestItemDto>(
            r#"{"item_id":"x","kind":"file","label":"x","path_hint":"/tmp/x","size_bytes":10,"sensitive":false,"default_selected":true}"#,
        );
        assert!(
            forged_true.is_err(),
            "default_selected=true must be rejected during deserialization"
        );

        // Omitting default_selected deserializes safely to false.
        let omitted_default: TeleportManifestItemDto = serde_json::from_str(
            r#"{"item_id":"y","kind":"app_workspace","label":"Workspace","path_hint":"/tmp/ws","size_bytes":512,"sensitive":false}"#,
        )
        .expect("omitted default_selected should default to false");
        assert!(!omitted_default.default_selected);

        let manifest = TeleportManifestDto {
            manifest_id: "tp-001".to_string(),
            source_app: "Fabushi".to_string(),
            target_sandbox_id: "sbx-lume-1".to_string(),
            items: vec![file_item, profile_item],
            created_at_ms: 1_765_000_010_000,
        };
        assert!(manifest.validate().is_ok());
        let parsed_manifest: TeleportManifestDto = serde_json::from_str(
            &serde_json::to_string(&manifest).expect("serialize TeleportManifestDto"),
        )
        .expect("deserialize TeleportManifestDto");
        assert_eq!(parsed_manifest, manifest);

        let valid_sha = "a".repeat(64);
        // Selecting a sensitive item without acknowledging it MUST fail closed.
        let unack_approval = TeleportApprovalDto {
            manifest_id: "tp-001".to_string(),
            approved_item_ids: vec!["item-doc".to_string(), "item-chrome".to_string()],
            acknowledged_sensitive_ids: Vec::new(),
            sha256_digest: valid_sha.clone(),
            approved_at_ms: 1_765_000_015_000,
        };
        assert!(manifest.validate_approval(&unack_approval).is_err());

        // Invalid SHA-256 hex MUST fail closed.
        let bad_sha_approval = TeleportApprovalDto {
            manifest_id: "tp-001".to_string(),
            approved_item_ids: vec!["item-doc".to_string()],
            acknowledged_sensitive_ids: Vec::new(),
            sha256_digest: "not-a-sha256".to_string(),
            approved_at_ms: 1_765_000_015_000,
        };
        assert!(manifest.validate_approval(&bad_sha_approval).is_err());

        // Valid approval acknowledging the sensitive item passes and round-trips.
        let valid_approval = TeleportApprovalDto {
            manifest_id: "tp-001".to_string(),
            approved_item_ids: vec!["item-doc".to_string(), "item-chrome".to_string()],
            acknowledged_sensitive_ids: vec!["item-chrome".to_string()],
            sha256_digest: valid_sha,
            approved_at_ms: 1_765_000_015_000,
        };
        assert!(manifest.validate_approval(&valid_approval).is_ok());
        let parsed_approval: TeleportApprovalDto = serde_json::from_str(
            &serde_json::to_string(&valid_approval).expect("serialize TeleportApprovalDto"),
        )
        .expect("deserialize TeleportApprovalDto");
        assert_eq!(parsed_approval, valid_approval);

        // Manually violated struct invariant also fails validate().
        let mut tampered_manifest = manifest.clone();
        tampered_manifest.items[0].default_selected = true;
        assert!(tampered_manifest.validate().is_err());

        let result = TeleportTransferResultDto {
            manifest_id: "tp-001".to_string(),
            status: TeleportTransferStatus::Completed,
            imported_count: 2,
            sha256_verified: true,
            destination_hint: "/var/lib/fabushi/teleport/tp-001".to_string(),
            error: None,
        };
        assert_eq!(result.status.as_str(), "completed");
        let parsed_result: TeleportTransferResultDto = serde_json::from_str(
            &serde_json::to_string(&result).expect("serialize TeleportTransferResultDto"),
        )
        .expect("deserialize TeleportTransferResultDto");
        assert_eq!(parsed_result, result);
    }

    #[test]
    fn trajectory_and_sandbox_stream_attachment_roundtrip() {
        let trajectory = CuaTrajectoryDto {
            trajectory_id: "traj-42".to_string(),
            chat_id: Some(777),
            node_id: "local:1:dev-a".to_string(),
            title: "Submit expense report".to_string(),
            started_at_ms: 1_765_000_100_000,
            ended_at_ms: Some(1_765_000_105_250),
            steps: vec![
                TrajectoryStepDto {
                    step_index: 0,
                    timestamp_ms: 1_765_000_100_100,
                    action_name: "click".to_string(),
                    target_summary: "AXButton 'Submit'".to_string(),
                    cursor_x: Some(640),
                    cursor_y: Some(420),
                    delivery_mode: InputDeliveryMode::Background,
                    before_frame_b64: Some("YmVmb3Jl".to_string()),
                    after_frame_b64: Some("YWZ0ZXI=".to_string()),
                    click_marker_frame_b64: Some("Y2xpY2s=".to_string()),
                    verify_passed: Some(true),
                    verify_summary: Some("status changed to Submitted".to_string()),
                    duration_ms: 180,
                },
                TrajectoryStepDto {
                    step_index: 1,
                    timestamp_ms: 1_765_000_100_500,
                    action_name: "verify_state".to_string(),
                    target_summary: "WindowExists".to_string(),
                    cursor_x: None,
                    cursor_y: None,
                    delivery_mode: InputDeliveryMode::Auto,
                    before_frame_b64: None,
                    after_frame_b64: None,
                    click_marker_frame_b64: None,
                    verify_passed: Some(true),
                    verify_summary: None,
                    duration_ms: 45,
                },
            ],
            ffmpeg_render_available: false,
        };
        let parsed_traj: CuaTrajectoryDto = serde_json::from_str(
            &serde_json::to_string(&trajectory).expect("serialize CuaTrajectoryDto"),
        )
        .expect("deserialize CuaTrajectoryDto");
        assert_eq!(parsed_traj, trajectory);

        let attachment = SandboxStreamAttachmentDto {
            sandbox_id: "sbx-lume-1".to_string(),
            runtime_kind: "lume_macos".to_string(),
            guestd_endpoint_loopback: "http://127.0.0.1:3211".to_string(),
            media_ticket: Some(WindowStreamTicketDto {
                session_id: "ws-sbx-1".to_string(),
                target: StreamTargetKind::Desktop { display_id: Some(0) },
                media_ws_url: "ws://127.0.0.1:3211/media?ticket=abc".to_string(),
                ticket_token: Some("abc".to_string()),
                ticket_expires_at_ms: 1_765_000_200_000,
                codecs: vec!["h264".to_string(), "png".to_string()],
                max_fps: 30,
                max_dimension: 1920,
                interactive: true,
                policy: WindowStreamPolicyDto {
                    allow_input: true,
                    ..WindowStreamPolicyDto::default()
                },
            }),
            capabilities: Some(HostCapabilitiesDto {
                os: "macos".to_string(),
                arch: "aarch64".to_string(),
                daemon_version: "2.38.0".to_string(),
                runtime_kind: "lume_macos".to_string(),
                ..HostCapabilitiesDto::default()
            }),
        };
        assert!(attachment.is_loopback_endpoint());
        let parsed_att: SandboxStreamAttachmentDto = serde_json::from_str(
            &serde_json::to_string(&attachment).expect("serialize SandboxStreamAttachmentDto"),
        )
        .expect("deserialize SandboxStreamAttachmentDto");
        assert_eq!(parsed_att, attachment);

        for (endpoint, expected) in [
            ("http://127.0.0.1:3211", true),
            ("https://127.0.0.1:3211/health", true),
            ("http://[::1]:3211", true),
            ("http://localhost:3211", true),
            ("http://127.0.0.1.evil.com:3211", false),
            ("http://127.0.0.1@evil.com:3211", false),
            ("http://0.0.0.0:3211", false),
            ("http://192.168.1.50:3211", false),
            ("ws://127.0.0.1:3211", false),
            ("http://127.0.0.1:notaport", false),
        ] {
            let probe = SandboxStreamAttachmentDto {
                guestd_endpoint_loopback: endpoint.to_string(),
                ..SandboxStreamAttachmentDto::default()
            };
            assert_eq!(
                probe.is_loopback_endpoint(),
                expected,
                "unexpected loopback check result for {endpoint}"
            );
        }
    }

    #[test]
    fn cua_fusion_v3_dtos_roundtrip_and_backwards_compatible_defaults() {
        assert_eq!(CuaInteractionModeDto::DryRun.as_str(), "dry_run");
        assert_eq!(CuaInteractionModeDto::Background.as_str(), "background");
        assert_eq!(CuaInteractionModeDto::Drive.as_str(), "drive");
        assert_eq!(CuaInteractionModeDto::Guide.as_str(), "guide");
        assert_eq!(PointerToleranceDto::Sensitive.as_str(), "sensitive");
        assert_eq!(PointerToleranceDto::Standard.as_str(), "standard");
        assert_eq!(PointerToleranceDto::Assistive.as_str(), "assistive");

        // Kebab-case wire aliases deserialize identically to snake_case.
        let kebab_mode: CuaInteractionModeDto =
            serde_json::from_str(r#""dry-run""#).expect("kebab-case dry-run mode");
        assert_eq!(kebab_mode, CuaInteractionModeDto::DryRun);
        let kebab_scope: CapturePrivacyScopeDto = serde_json::from_str(
            r#"{"scope":"app-private","pid":4242,"process_start_time_us":999999,"app_name":"Notes"}"#,
        )
        .expect("kebab-case app-private scope");
        assert_eq!(
            kebab_scope,
            CapturePrivacyScopeDto::AppPrivate {
                pid: 4242,
                process_start_time_us: 999_999,
                app_name: "Notes".to_string(),
            }
        );

        let state = CuaFusionStateDto {
            session_id: "sess-fusion-1".to_string(),
            mode: CuaInteractionModeDto::Guide,
            drive_consent: false,
            capture_scope: kebab_scope,
            pointer_tolerance: PointerToleranceDto::Assistive,
            draw_visible: true,
            consented_vendors: vec!["OpenAI".to_string(), "Anthropic".to_string()],
            active_drawings: vec![CuaDrawItemDto {
                id: "step-1".to_string(),
                verb: "arrow".to_string(),
                label: Some("Click Settings".to_string()),
                text: None,
                color_hex: "#FF9500FF".to_string(),
                keep: true,
                element_index: Some(12),
                x: 120.0,
                y: 80.0,
                width: 140.0,
                height: 36.0,
                brand_header: "Fabushi".to_string(),
                brand_mark: "F".to_string(),
                expires_at_ms: None,
            }],
            recent_clocks: vec![CuaSixClocksDto {
                turn_id: "c_000000000001".to_string(),
                observation_ms: Some(14.5),
                transport_ms: Some(42.0),
                inference_ms: Some(310.0),
                line_ms: Some(18.0),
                dispatch_ms: Some(7.5),
                app_response_ms: Some(95.0),
                feedback_ms: Some(12.0),
                confirm_wait_ms: Some(0.0),
                total_ms: Some(392.0),
            }],
            private_guard_tripped: false,
            repeat_strikes: 1,
        };
        let parsed_state: CuaFusionStateDto = serde_json::from_str(
            &serde_json::to_string(&state).expect("serialize CuaFusionStateDto"),
        )
        .expect("deserialize CuaFusionStateDto");
        assert_eq!(parsed_state, state);

        let mode_req = CuaModeUpdateRequestDto {
            session_id: "sess-fusion-1".to_string(),
            mode: Some(CuaInteractionModeDto::Background),
            drive_consent: Some(false),
            capture_scope: Some(CapturePrivacyScopeDto::Screen),
            pointer_tolerance: Some(PointerToleranceDto::Sensitive),
            draw_visible: Some(false),
            vendor_disclosure_grant: Some(CuaVendorDisclosureDto {
                vendor: "Anthropic".to_string(),
                consented: true,
                status_label: "Shared with Anthropic when you ask".to_string(),
            }),
        };
        let parsed_mode_req: CuaModeUpdateRequestDto = serde_json::from_str(
            &serde_json::to_string(&mode_req).expect("serialize CuaModeUpdateRequestDto"),
        )
        .expect("deserialize CuaModeUpdateRequestDto");
        assert_eq!(parsed_mode_req, mode_req);

        let draw_req = CuaDrawRequestDto {
            session_id: "sess-fusion-1".to_string(),
            line: Some(r#"box #12 "Confirm" color=orange keep"#.to_string()),
            clear: false,
            draw_visible: Some(true),
        };
        let parsed_draw_req: CuaDrawRequestDto = serde_json::from_str(
            &serde_json::to_string(&draw_req).expect("serialize CuaDrawRequestDto"),
        )
        .expect("deserialize CuaDrawRequestDto");
        assert_eq!(parsed_draw_req, draw_req);

        let instant_req = CuaInstantRequestDto {
            session_id: "sess-fusion-1".to_string(),
            text: "scroll down half page".to_string(),
            pointer_x: Some(640.0),
            pointer_y: Some(400.0),
            frame_width: Some(1280),
            frame_height: Some(800),
        };
        let parsed_instant_req: CuaInstantRequestDto = serde_json::from_str(
            &serde_json::to_string(&instant_req).expect("serialize CuaInstantRequestDto"),
        )
        .expect("deserialize CuaInstantRequestDto");
        assert_eq!(parsed_instant_req, instant_req);

        let instant_resp = CuaInstantResponseDto {
            matched: true,
            action_summary: Some("scroll 640 400 0 680".to_string()),
            verb: Some("scroll".to_string()),
            requires_confirmation: false,
            refused_reason: None,
        };
        let parsed_instant_resp: CuaInstantResponseDto = serde_json::from_str(
            &serde_json::to_string(&instant_resp).expect("serialize CuaInstantResponseDto"),
        )
        .expect("deserialize CuaInstantResponseDto");
        assert_eq!(parsed_instant_resp, instant_resp);

        // Sparse / legacy JSON payloads deserialize cleanly via #[serde(default)].
        let legacy_state: CuaFusionStateDto =
            serde_json::from_str(r#"{"session_id":"legacy-1"}"#).expect("legacy CuaFusionStateDto");
        assert_eq!(legacy_state.session_id, "legacy-1");
        assert_eq!(legacy_state.mode, CuaInteractionModeDto::DryRun);
        assert_eq!(legacy_state.capture_scope, CapturePrivacyScopeDto::Screen);
        assert_eq!(legacy_state.pointer_tolerance, PointerToleranceDto::Standard);
        assert!(!legacy_state.drive_consent);
        assert!(legacy_state.active_drawings.is_empty());

        let legacy_mode_req: CuaModeUpdateRequestDto =
            serde_json::from_str("{}").expect("empty CuaModeUpdateRequestDto");
        assert!(legacy_mode_req.mode.is_none());
        let legacy_draw_req: CuaDrawRequestDto =
            serde_json::from_str("{}").expect("empty CuaDrawRequestDto");
        assert!(!legacy_draw_req.clear);
        let legacy_instant_resp: CuaInstantResponseDto =
            serde_json::from_str("{}").expect("empty CuaInstantResponseDto");
        assert!(!legacy_instant_resp.matched);
    }
}
