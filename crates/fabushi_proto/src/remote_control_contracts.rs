//! Remote desktop control, remote assist, persistent PTY terminal, streaming settings,
//! file transfer, local IPC, and official MCP OAuth grant contracts.

use crate::tailnet_contracts::TailnetRelayMode;
use serde::{Deserialize, Serialize};

fn default_jsonrpc_version() -> String {
    "2.0".to_string()
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Classification of the actor controlling a computer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RemoteControllerKind {
    #[default]
    OwnDevice,
    AssistGuest,
    AiMcp,
    Cli,
}

impl RemoteControllerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OwnDevice => "own_device",
            Self::AssistGuest => "assist_guest",
            Self::AiMcp => "ai_mcp",
            Self::Cli => "cli",
        }
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::OwnDevice => "本账号设备",
            Self::AssistGuest => "远程协助设备",
            Self::AiMcp => "AI Agent (MCP)",
            Self::Cli => "本地 CLI",
        }
    }

    pub fn label_en(&self) -> &'static str {
        match self {
            Self::OwnDevice => "Own Device",
            Self::AssistGuest => "Assist Guest",
            Self::AiMcp => "AI Agent (MCP)",
            Self::Cli => "Local CLI",
        }
    }
}

/// Active remote control modality for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RemoteControlMode {
    #[default]
    Desktop,
    Terminal,
    FileTransfer,
    AiControl,
}

impl RemoteControlMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Terminal => "terminal",
            Self::FileTransfer => "file_transfer",
            Self::AiControl => "ai_control",
        }
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Desktop => "远程桌面",
            Self::Terminal => "远程终端",
            Self::FileTransfer => "文件传输",
            Self::AiControl => "AI 操控",
        }
    }

    pub fn label_en(&self) -> &'static str {
        match self {
            Self::Desktop => "Remote Desktop",
            Self::Terminal => "Remote Terminal",
            Self::FileTransfer => "File Transfer",
            Self::AiControl => "AI Control",
        }
    }
}

/// Live active remote-control session tracked by host control hub and coordinator server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteSessionDto {
    pub session_id: String,
    pub controller_kind: RemoteControllerKind,
    pub controller_name: String,
    pub controller_platform: String,
    pub controller_id: String,
    pub target_node_id: String,
    pub target_device_id: String,
    pub mode: RemoteControlMode,
    pub started_at_ms: i64,
    pub last_activity_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    pub relay_mode: TailnetRelayMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packet_loss_pct: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<RemoteAssistPermissionsDto>,
}

/// Verification code policy for cross-account Remote Assist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssistCodeMode {
    #[default]
    Temporary,
    Custom,
}

/// Device's Remote Assist configuration (permanent 9-digit assist ID + temporary/custom code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteAssistConfigDto {
    /// Permanent 9-digit device assist identifier (e.g. "482910375").
    pub assist_id: String,
    pub allow_assist: bool,
    pub code_mode: AssistCodeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Request to start a cross-account Remote Assist session via 9-digit ID + verification code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AssistStartRequest {
    pub assist_id: String,
    pub access_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_platform: Option<String>,
    pub mode: RemoteControlMode,
}

/// Response returned after validating a Remote Assist ID + code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AssistStartResponse {
    pub session_id: String,
    pub target_node_id: String,
    pub target_device_id: String,
    pub temp_relay_token: String,
    pub requires_host_confirm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Request payload for `POST /api/v1/remote/assist/allow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AssistAllowRequest {
    pub allow_assist: bool,
}

/// Request payload for `POST /api/v1/remote/assist/set-code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AssistSetCodeRequest {
    pub code: String,
}

/// Request payload for `POST /api/v1/remote/sessions/disconnect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteSessionDisconnectRequest {
    pub session_id: String,
}

/// Response payload for `GET /api/v1/remote/sessions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteSessionsResponse {
    pub sessions: Vec<RemoteSessionDto>,
}

/// Preferred video codec for remote desktop streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StreamCodec {
    #[default]
    Auto,
    H264,
    H265,
    Vp8,
    JpegFallback,
}

/// Stream visual quality preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    #[default]
    Auto,
    Smooth,
    Hd,
    Ultra4K,
    Original,
}

/// Chroma subsampling mode for remote desktop video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorSubsampling {
    #[default]
    Yuv420,
    TrueColor444,
}

/// Streaming, audio, privacy, and input tuning configuration for a remote desktop session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteStreamSettingsDto {
    pub codec: StreamCodec,
    pub target_fps: u32,
    pub quality: StreamQuality,
    pub color_mode: ColorSubsampling,
    pub hdr: bool,
    pub audio_enabled: bool,
    pub mute_remote_speaker: bool,
    pub mic_passthrough: bool,
    pub privacy_screen: bool,
    pub relative_mouse: bool,
    pub lock_cursor_in_window: bool,
    pub macos_hotkey_mapping: bool,
    pub display_index: u32,
}

impl Default for RemoteStreamSettingsDto {
    fn default() -> Self {
        Self {
            codec: StreamCodec::Auto,
            target_fps: 60,
            quality: StreamQuality::Auto,
            color_mode: ColorSubsampling::Yuv420,
            hdr: false,
            audio_enabled: true,
            mute_remote_speaker: false,
            mic_passthrough: false,
            privacy_screen: false,
            relative_mouse: false,
            lock_cursor_in_window: false,
            macos_hotkey_mapping: true,
            display_index: 0,
        }
    }
}

/// Physical or virtual monitor descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DisplayInfoDto {
    pub display_id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub scale_factor_x100: u32,
    pub is_primary: bool,
    pub is_virtual: bool,
    pub refresh_hz: u32,
    #[serde(default)]
    pub origin_x: i32,
    #[serde(default)]
    pub origin_y: i32,
    #[serde(default)]
    pub logical_width: u32,
    #[serde(default)]
    pub logical_height: u32,
    #[serde(default)]
    pub native_display_id: u32,
}

/// Persistent PTY multiplexer session descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TerminalSessionDto {
    pub session_id: String,
    pub name: String,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub attached_clients: u32,
    pub created_at_ms: i64,
    pub last_activity_ms: i64,
    pub alive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Non-interactive or sentinel-framed command execution output inside a persistent PTY.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TerminalExecResultDto {
    pub session_id: String,
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
}

/// Conflict resolution strategy when transferring files to an existing destination path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileConflictPolicy {
    #[default]
    Overwrite,
    Skip,
    Rename,
    ApplyAll,
}

/// Transfer direction between local initiator and remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileTransferDirection {
    #[default]
    Upload,
    Download,
}

/// Lifecycle state of a chunked resumable file transfer task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileTransferStatus {
    #[default]
    Queued,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

/// Resumable chunked file transfer descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FileTransferTaskDto {
    pub transfer_id: String,
    pub direction: FileTransferDirection,
    pub local_path: String,
    pub remote_path: String,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub chunk_size: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub status: FileTransferStatus,
    pub conflict_policy: FileConflictPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Power management and Wake-on-LAN actions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PowerActionKind {
    Lock,
    Sleep,
    Reboot,
    Shutdown,
    ScheduleShutdown {
        delay_minutes: u32,
    },
    WakeOnLan {
        mac_address: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        broadcast_ip: Option<String>,
    },
}

impl Default for PowerActionKind {
    fn default() -> Self {
        Self::Lock
    }
}

/// Clipboard synchronization payload carrying loop-prevention origin tag and monotonic sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ClipboardPayloadDto {
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_b64: Option<String>,
    pub origin_id: String,
    pub seq: u64,
}

/// Structured error payload inside `LocalIpcEnvelope` and `LocalIpcResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LocalIpcError {
    pub code: String,
    pub message: String,
}

impl LocalIpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Uniform CLI / Local IPC envelope `{ success, data, error, timestamp }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LocalIpcEnvelope<T> {
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<LocalIpcError>,
    pub timestamp: String,
}

impl<T> LocalIpcEnvelope<T> {
    pub fn ok(data: T) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
            timestamp: now_rfc3339(),
        }
    }

    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            success: false,
            data: None,
            error: Some(LocalIpcError::new(code, message)),
            timestamp: now_rfc3339(),
        }
    }
}

/// Local IPC JSON-RPC 2.0 request frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalIpcRequest {
    #[serde(default = "default_jsonrpc_version")]
    pub jsonrpc: String,
    pub id: String,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

impl Default for LocalIpcRequest {
    fn default() -> Self {
        Self {
            jsonrpc: default_jsonrpc_version(),
            id: String::new(),
            method: String::new(),
            params: serde_json::Value::Null,
        }
    }
}

impl LocalIpcRequest {
    pub fn new(
        id: impl Into<String>,
        method: impl Into<String>,
        params: serde_json::Value,
    ) -> Self {
        Self {
            jsonrpc: default_jsonrpc_version(),
            id: id.into(),
            method: method.into(),
            params,
        }
    }
}

/// Local IPC JSON-RPC 2.0 response frame carrying the uniform envelope fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalIpcResponse {
    #[serde(default = "default_jsonrpc_version")]
    pub jsonrpc: String,
    pub id: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<LocalIpcError>,
    pub timestamp: String,
}

impl Default for LocalIpcResponse {
    fn default() -> Self {
        Self {
            jsonrpc: default_jsonrpc_version(),
            id: String::new(),
            success: false,
            data: None,
            error: None,
            timestamp: now_rfc3339(),
        }
    }
}

impl LocalIpcResponse {
    pub fn ok(id: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            jsonrpc: default_jsonrpc_version(),
            id: id.into(),
            success: true,
            data: Some(data),
            error: None,
            timestamp: now_rfc3339(),
        }
    }

    pub fn err(id: impl Into<String>, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: default_jsonrpc_version(),
            id: id.into(),
            success: false,
            data: None,
            error: Some(LocalIpcError::new(code, message)),
            timestamp: now_rfc3339(),
        }
    }
}

/// Summary of an active OAuth 2.1 token-family grant issued to an AI MCP client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct McpOAuthGrantSummaryDto {
    pub family_id: String,
    pub client_id: String,
    pub client_name: String,
    pub scopes: Vec<String>,
    pub allowed_node_ids: Vec<String>,
    #[serde(default)]
    pub allowed_connector_ids: Vec<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_ms: Option<i64>,
    pub expires_at_ms: i64,
}

/// Response payload for `GET /api/v1/mcp/grants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct McpOAuthGrantsResponse {
    pub grants: Vec<McpOAuthGrantSummaryDto>,
}

/// Snapshot node of the host accessibility tree returned by `RemoteComputerOp::AccessibilityTree`
/// and `RemoteComputerOp::GetWindowState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AccessibilityNodeDto {
    pub element_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[i32; 4]>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub children: Vec<AccessibilityNodeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_actions: Vec<String>,
}

/// Cursor overlay metadata accompanying a captured remote desktop frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteCursorDto {
    pub nx: f32,
    pub ny: f32,
    pub visible: bool,
    pub shape: String,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
}

/// Changed pixel rectangle within a remote desktop frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteDirtyRectDto {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Adaptive remote desktop stream frame payload returned by `RemoteComputerOp::CaptureFrame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteStreamFrameDto {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub codec: String,
    pub unchanged: bool,
    pub frame_hash: u64,
    pub encode_ms: u32,
    pub data_b64: String,
    #[serde(default)]
    pub dirty_rects: Vec<RemoteDirtyRectDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<RemoteCursorDto>,
}

/// Live streaming quality & network telemetry reported for a remote session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteSessionTelemetryDto {
    pub session_id: String,
    pub rtt_ms: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub packet_loss_pct: f32,
    pub encode_ms: u32,
    pub decode_ms: u32,
    pub codec: String,
    pub relay_mode: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame_age_ms: Option<u64>,
    #[serde(default)]
    pub target_idle: bool,
}

/// Granular permissions granted by a host when accepting a Remote Assist session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteAssistPermissionsDto {
    pub view_only: bool,
    pub allow_clipboard: bool,
    pub allow_file_transfer: bool,
    pub allow_audio: bool,
    pub allow_terminal: bool,
}

impl Default for RemoteAssistPermissionsDto {
    fn default() -> Self {
        Self {
            view_only: false,
            allow_clipboard: true,
            allow_file_transfer: false,
            allow_audio: true,
            allow_terminal: false,
        }
    }
}

/// Host response payload for `POST /api/v1/fabushi/remote/assist/sessions/{session_id}/respond`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteAssistRespondRequest {
    pub accept: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<RemoteAssistPermissionsDto>,
}

/// Single remote control command/session audit trail entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteAuditEntryDto {
    pub command_id: String,
    pub node_id: String,
    pub caller_label: String,
    pub op_summary: String,
    pub ok: bool,
    pub exit_code: i32,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_kind: Option<String>,
}

/// Response payload for `GET /api/v1/fabushi/remote/audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemoteAuditListResponse {
    pub entries: Vec<RemoteAuditEntryDto>,
    #[serde(default)]
    pub total: usize,
}

/// Target scope for a live software window or full-desktop media stream.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamTargetKind {
    Desktop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<u32>,
    },
    Window {
        pid: u32,
        window_id: u64,
        #[serde(default)]
        app_name: String,
        #[serde(default)]
        title: String,
    },
}

impl Default for StreamTargetKind {
    fn default() -> Self {
        Self::Desktop { display_id: None }
    }
}

impl StreamTargetKind {
    pub fn is_window(&self) -> bool {
        matches!(self, Self::Window { .. })
    }

    pub fn is_desktop(&self) -> bool {
        matches!(self, Self::Desktop { .. })
    }

    pub fn display_label(&self) -> String {
        match self {
            Self::Desktop {
                display_id: Some(id),
            } => format!("Desktop #{id}"),
            Self::Desktop { display_id: None } => "Desktop".to_string(),
            Self::Window {
                window_id,
                app_name,
                title,
                ..
            } => {
                let trimmed_app = app_name.trim();
                let trimmed_title = title.trim();
                match (trimmed_app.is_empty(), trimmed_title.is_empty()) {
                    (false, false) => format!("{trimmed_app} — {trimmed_title}"),
                    (false, true) => trimmed_app.to_string(),
                    (true, false) => trimmed_title.to_string(),
                    (true, true) => format!("Window #{window_id}"),
                }
            }
        }
    }

    pub fn to_action_target(&self) -> crate::computer_contracts::ActionTarget {
        match self {
            Self::Window { pid, window_id, .. } => crate::computer_contracts::ActionTarget::Window {
                pid: *pid,
                window_id: *window_id,
            },
            Self::Desktop { display_id } => crate::computer_contracts::ActionTarget::Desktop {
                display_id: display_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "primary".to_string()),
            },
        }
    }
}

/// Viewing and interaction mode for a chat-bound or popped-out live software window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowStreamMode {
    #[default]
    Watch,
    Interactive,
    SystemPip,
}

impl WindowStreamMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Interactive => "interactive",
            Self::SystemPip => "system_pip",
        }
    }

    pub fn is_interactive(&self) -> bool {
        matches!(self, Self::Interactive)
    }
}

/// Security and resource policy enforced on a ticketed live window/desktop media stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStreamPolicyDto {
    pub allow_input: bool,
    pub allow_clipboard: bool,
    pub loopback_only: bool,
    pub max_frame_bytes: u32,
    pub max_viewers: u8,
    pub revoke_on_token_rotation: bool,
}

impl Default for WindowStreamPolicyDto {
    fn default() -> Self {
        Self {
            allow_input: false,
            allow_clipboard: false,
            loopback_only: true,
            max_frame_bytes: 4 * 1024 * 1024,
            max_viewers: 1,
            revoke_on_token_rotation: true,
        }
    }
}

/// Request payload for `POST /api/v1/guest/media/open` to mint a short-lived stream ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OpenWindowStreamRequest {
    pub target: StreamTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_codecs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_dimension: Option<u32>,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_chat_id: Option<u64>,
}

/// Short-lived ticket granting bounded WebSocket media access to a single window or desktop.
///
/// Security note: `media_ws_url` and `ticket_token` are bearer capabilities and must never
/// be logged verbatim or exposed to LLM tool parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStreamTicketDto {
    pub session_id: String,
    pub target: StreamTargetKind,
    pub media_ws_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_token: Option<String>,
    pub ticket_expires_at_ms: i64,
    pub codecs: Vec<String>,
    pub max_fps: u32,
    pub max_dimension: u32,
    pub interactive: bool,
    pub policy: WindowStreamPolicyDto,
}

impl Default for WindowStreamTicketDto {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            target: StreamTargetKind::default(),
            media_ws_url: String::new(),
            ticket_token: None,
            ticket_expires_at_ms: 0,
            codecs: Vec::new(),
            max_fps: 30,
            max_dimension: 1920,
            interactive: false,
            policy: WindowStreamPolicyDto::default(),
        }
    }
}

impl WindowStreamTicketDto {
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.ticket_expires_at_ms <= now_ms
    }
}

/// Single encoded frame emitted over a live window or desktop stream session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowStreamFrameDto {
    pub session_id: String,
    pub seq: u64,
    pub timestamp_ms: i64,
    pub width: u32,
    pub height: u32,
    pub codec: String,
    pub is_keyframe: bool,
    pub payload_b64: String,
    #[serde(default)]
    pub cursor_overlay: Vec<crate::computer_contracts::AgentCursorPresenceDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_rect: Option<RemoteDirtyRectDto>,
}

/// Portable 14-variant semantic cursor shape vocabulary shared across presence streams,
/// native cursor overlays, and remote desktop viewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    #[default]
    Arrow,
    #[serde(rename = "i_beam", alias = "ibeam", alias = "text")]
    IBeam,
    Pointer,
    Grab,
    Grabbing,
    Crosshair,
    Move,
    #[serde(rename = "resize_ns")]
    ResizeNs,
    #[serde(rename = "resize_ew")]
    ResizeEw,
    #[serde(rename = "resize_nesw")]
    ResizeNesw,
    #[serde(rename = "resize_nwse")]
    ResizeNwse,
    Wait,
    Progress,
    NotAllowed,
}

impl CursorShape {
    pub const ALL: [Self; 14] = [
        Self::Arrow,
        Self::IBeam,
        Self::Pointer,
        Self::Grab,
        Self::Grabbing,
        Self::Crosshair,
        Self::Move,
        Self::ResizeNs,
        Self::ResizeEw,
        Self::ResizeNesw,
        Self::ResizeNwse,
        Self::Wait,
        Self::Progress,
        Self::NotAllowed,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::IBeam => "i_beam",
            Self::Pointer => "pointer",
            Self::Grab => "grab",
            Self::Grabbing => "grabbing",
            Self::Crosshair => "crosshair",
            Self::Move => "move",
            Self::ResizeNs => "resize_ns",
            Self::ResizeEw => "resize_ew",
            Self::ResizeNesw => "resize_nesw",
            Self::ResizeNwse => "resize_nwse",
            Self::Wait => "wait",
            Self::Progress => "progress",
            Self::NotAllowed => "not_allowed",
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "arrow" | "default" => Some(Self::Arrow),
            "i_beam" | "ibeam" | "text" | "caret" => Some(Self::IBeam),
            "pointer" | "hand" | "pointing_hand" => Some(Self::Pointer),
            "grab" | "open_hand" => Some(Self::Grab),
            "grabbing" | "closed_hand" => Some(Self::Grabbing),
            "crosshair" | "cross" => Some(Self::Crosshair),
            "move" | "all_scroll" => Some(Self::Move),
            "resize_ns" | "ns_resize" => Some(Self::ResizeNs),
            "resize_ew" | "ew_resize" => Some(Self::ResizeEw),
            "resize_nesw" | "nesw_resize" => Some(Self::ResizeNesw),
            "resize_nwse" | "nwse_resize" => Some(Self::ResizeNwse),
            "wait" | "busy" => Some(Self::Wait),
            "progress" => Some(Self::Progress),
            "not_allowed" | "forbidden" | "no_drop" => Some(Self::NotAllowed),
            _ => None,
        }
    }
}

/// Physical trajectory planning style for the 120Hz living Agent cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorMotionStyle {
    #[default]
    SignatureArc,
    SpringSettle,
    Magnetic,
    CometSwoop,
    Adaptive,
    Classic,
}

impl CursorMotionStyle {
    pub const ALL: [Self; 6] = [
        Self::SignatureArc,
        Self::SpringSettle,
        Self::Magnetic,
        Self::CometSwoop,
        Self::Adaptive,
        Self::Classic,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SignatureArc => "signature_arc",
            Self::SpringSettle => "spring_settle",
            Self::Magnetic => "magnetic",
            Self::CometSwoop => "comet_swoop",
            Self::Adaptive => "adaptive",
            Self::Classic => "classic",
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "signature_arc" | "arc" => Some(Self::SignatureArc),
            "spring_settle" | "spring" => Some(Self::SpringSettle),
            "magnetic" => Some(Self::Magnetic),
            "comet_swoop" | "comet" => Some(Self::CometSwoop),
            "adaptive" => Some(Self::Adaptive),
            "classic" => Some(Self::Classic),
            _ => None,
        }
    }
}

/// Visual rendering style for the native click-through Agent cursor overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NativeCursorOverlayStyle {
    Classic,
    Magnetic,
    #[default]
    Adaptive,
}

impl NativeCursorOverlayStyle {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Magnetic => "magnetic",
            Self::Adaptive => "adaptive",
        }
    }

    pub fn to_motion_style(self) -> CursorMotionStyle {
        match self {
            Self::Classic => CursorMotionStyle::Classic,
            Self::Magnetic => CursorMotionStyle::Magnetic,
            Self::Adaptive => CursorMotionStyle::SignatureArc,
        }
    }
}

/// Configuration for the native non-activating click-through Agent cursor overlay
/// rendered over visible local desktop windows during CUA actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NativeCursorOverlayConfigDto {
    pub enabled: bool,
    pub style: NativeCursorOverlayStyle,
    pub halo: bool,
    pub click_ripple: bool,
    pub session_color_hex: String,
}

impl Default for NativeCursorOverlayConfigDto {
    fn default() -> Self {
        Self {
            enabled: true,
            style: NativeCursorOverlayStyle::Adaptive,
            halo: true,
            click_ripple: true,
            session_color_hex: "#3B82F6".to_string(),
        }
    }
}

impl NativeCursorOverlayConfigDto {
    /// Returns `true` when `session_color_hex` is a valid `#RRGGBB` or `#RRGGBBAA` hex string.
    pub fn is_valid_color_hex(&self) -> bool {
        let Some(hex) = self.session_color_hex.strip_prefix('#') else {
            return false;
        };
        (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_contracts::{
        ActionTarget, AgentCursorPresenceDto, ComputerNodeDto, RemoteComputerOp,
    };
    use crate::tailnet_contracts::{DerpClientFrame, DerpServerFrame};

    #[test]
    fn backward_compatible_deserialization_of_legacy_payloads() {
        let display: DisplayInfoDto = serde_json::from_str(
            r#"{"display_id":0,"name":"Main","width":2560,"height":1600,"scale_factor_x100":200,"is_primary":true,"is_virtual":false,"refresh_hz":60}"#,
        )
        .expect("legacy DisplayInfoDto must deserialize");
        assert_eq!(display.origin_x, 0);
        assert_eq!(display.logical_width, 0);
        assert_eq!(display.native_display_id, 0);

        let node: ComputerNodeDto = serde_json::from_str(
            r#"{"node_id":"local:1:dev-1","owner_user_id":1,"display_name":"Mac","online":true}"#,
        )
        .expect("legacy ComputerNodeDto must deserialize");
        assert!(!node.derp_connected);
        assert!(node.capabilities.is_empty());
        assert_eq!(node.tailnet_ip, None);

        let hello: DerpClientFrame = serde_json::from_str(
            r#"{"type":"hello","device_id":"dev-1","node_public_key":"pk","disco_public_key":"dk"}"#,
        )
        .expect("legacy DerpClientFrame::Hello must deserialize");
        match hello {
            DerpClientFrame::Hello {
                signature_hex,
                challenge_nonce_hex,
                auth_token,
                ..
            } => {
                assert!(signature_hex.is_none());
                assert!(challenge_nonce_hex.is_none());
                assert!(auth_token.is_none());
            }
            _ => panic!("expected Hello"),
        }

        let challenge: DerpServerFrame =
            serde_json::from_str(r#"{"type":"challenge","nonce_hex":"abcd"}"#)
                .expect("DerpServerFrame::Challenge must deserialize");
        assert!(matches!(challenge, DerpServerFrame::Challenge { nonce_hex } if nonce_hex == "abcd"));

        let legacy_tel: RemoteSessionTelemetryDto = serde_json::from_str(
            r#"{"session_id":"s1","rtt_ms":10,"fps":30,"bitrate_kbps":1200,"packet_loss_pct":0.0,"encode_ms":4,"decode_ms":2,"codec":"jpeg","relay_mode":"direct","width":1280,"height":720}"#,
        )
        .expect("legacy RemoteSessionTelemetryDto must deserialize");
        assert_eq!(legacy_tel.last_frame_age_ms, None);
        assert!(!legacy_tel.target_idle);
    }

    #[test]
    fn new_remote_computer_ops_roundtrip_without_tag_collision() {
        let ops = vec![
            RemoteComputerOp::CaptureFrame {
                display_id: Some(1),
                quality: Some(72),
                max_width: Some(1920),
                max_height: Some(1080),
                include_cursor: Some(true),
                last_frame_hash: Some(42),
                format: Some("jpeg".into()),
            },
            RemoteComputerOp::PointerEvent {
                action: "move".into(),
                button: None,
                nx: 0.5,
                ny: 0.25,
                display_id: Some(0),
                dx: None,
                dy: None,
                modifiers: vec!["shift".into()],
            },
            RemoteComputerOp::KeyEvent {
                action: "down".into(),
                key: Some("a".into()),
                scancode: Some(0),
                text: Some("a".into()),
                modifiers: vec!["ctrl".into()],
                macos_remap: Some(true),
            },
            RemoteComputerOp::SetStreamConfig {
                settings: RemoteStreamSettingsDto::default(),
            },
            RemoteComputerOp::SyncClipboard {
                op: "set".into(),
                text: Some("hello".into()),
                seq: Some(3),
                origin: Some("peer-1".into()),
            },
            RemoteComputerOp::TerminalStreamRead {
                session_id: "main".into(),
                since_seq: Some(12),
                max_bytes: Some(4096),
            },
            RemoteComputerOp::FileTransferOp {
                op: "chunk".into(),
                transfer_id: Some("tx-1".into()),
                local_path: Some("/tmp/a".into()),
                remote_path: Some("/tmp/b".into()),
                chunk_index: Some(0),
                chunk_b64: Some("YWJj".into()),
                total_size: Some(3),
                sha256_hex: None,
            },
            RemoteComputerOp::GetSessionTelemetry,
        ];
        for op in ops {
            let json = serde_json::to_string(&op).expect("serialize RemoteComputerOp");
            let parsed: RemoteComputerOp =
                serde_json::from_str(&json).expect("deserialize RemoteComputerOp");
            assert_eq!(parsed, op);
        }
    }

    #[test]
    fn window_stream_ticket_frame_mode_and_target_roundtrip() {
        let win_target = StreamTargetKind::Window {
            pid: 4242,
            window_id: 9001,
            app_name: "Safari".to_string(),
            title: "Docs".to_string(),
        };
        assert!(win_target.is_window());
        assert!(!win_target.is_desktop());
        assert_eq!(win_target.display_label(), "Safari — Docs");
        assert_eq!(
            win_target.to_action_target(),
            ActionTarget::Window {
                pid: 4242,
                window_id: 9001,
            }
        );

        let target_json = serde_json::to_string(&win_target).expect("serialize StreamTargetKind");
        let target_val: serde_json::Value =
            serde_json::from_str(&target_json).expect("parse StreamTargetKind json");
        assert_eq!(target_val["kind"], "window");
        let parsed_target: StreamTargetKind =
            serde_json::from_str(&target_json).expect("deserialize StreamTargetKind");
        assert_eq!(parsed_target, win_target);

        let sparse_desktop: StreamTargetKind =
            serde_json::from_str(r#"{"kind":"desktop"}"#).expect("sparse desktop target");
        assert_eq!(sparse_desktop, StreamTargetKind::Desktop { display_id: None });
        assert!(sparse_desktop.is_desktop());
        assert_eq!(sparse_desktop.display_label(), "Desktop");
        assert_eq!(
            sparse_desktop.to_action_target(),
            ActionTarget::Desktop {
                display_id: "primary".to_string(),
            }
        );

        assert_eq!(WindowStreamMode::default(), WindowStreamMode::Watch);
        assert!(!WindowStreamMode::Watch.is_interactive());
        assert!(WindowStreamMode::Interactive.is_interactive());
        assert!(!WindowStreamMode::SystemPip.is_interactive());
        for (mode, expected) in [
            (WindowStreamMode::Watch, "\"watch\""),
            (WindowStreamMode::Interactive, "\"interactive\""),
            (WindowStreamMode::SystemPip, "\"system_pip\""),
        ] {
            let encoded = serde_json::to_string(&mode).expect("serialize WindowStreamMode");
            assert_eq!(encoded, expected);
            let decoded: WindowStreamMode =
                serde_json::from_str(&encoded).expect("deserialize WindowStreamMode");
            assert_eq!(decoded, mode);
            assert_eq!(format!("\"{}\"", mode.as_str()), expected);
        }

        let open_req = OpenWindowStreamRequest {
            target: win_target.clone(),
            preferred_codecs: Some(vec!["h264".to_string(), "png".to_string()]),
            max_fps: Some(24),
            max_dimension: Some(1600),
            interactive: false,
            ttl_seconds: Some(120),
            bound_chat_id: Some(77),
        };
        let parsed_req: OpenWindowStreamRequest = serde_json::from_str(
            &serde_json::to_string(&open_req).expect("serialize OpenWindowStreamRequest"),
        )
        .expect("deserialize OpenWindowStreamRequest");
        assert_eq!(parsed_req, open_req);

        let ticket = WindowStreamTicketDto {
            session_id: "ws-sess-1".to_string(),
            target: win_target,
            media_ws_url: "ws://127.0.0.1:3211/media?ticket=opaque".to_string(),
            ticket_token: Some("opaque".to_string()),
            ticket_expires_at_ms: 1_765_000_060_000,
            codecs: vec!["h264".to_string(), "png".to_string()],
            max_fps: 30,
            max_dimension: 1920,
            interactive: true,
            policy: WindowStreamPolicyDto {
                allow_input: true,
                ..WindowStreamPolicyDto::default()
            },
        };
        assert!(!ticket.is_expired(1_765_000_059_999));
        assert!(ticket.is_expired(1_765_000_060_000));
        let parsed_ticket: WindowStreamTicketDto = serde_json::from_str(
            &serde_json::to_string(&ticket).expect("serialize WindowStreamTicketDto"),
        )
        .expect("deserialize WindowStreamTicketDto");
        assert_eq!(parsed_ticket, ticket);

        let sparse_ticket: WindowStreamTicketDto =
            serde_json::from_str(r#"{"session_id":"s1","media_ws_url":"ws://127.0.0.1:3211/media"}"#)
                .expect("sparse WindowStreamTicketDto must deserialize");
        assert_eq!(sparse_ticket.max_fps, 30);
        assert_eq!(sparse_ticket.max_dimension, 1920);
        assert!(sparse_ticket.policy.loopback_only);
        assert!(!sparse_ticket.policy.allow_input);

        let frame = WindowStreamFrameDto {
            session_id: "ws-sess-1".to_string(),
            seq: 12,
            timestamp_ms: 1_765_000_000_120,
            width: 1280,
            height: 800,
            codec: "png".to_string(),
            is_keyframe: true,
            payload_b64: "iVBORw0KGgo=".to_string(),
            cursor_overlay: vec![AgentCursorPresenceDto {
                session_id: "ws-sess-1".to_string(),
                label: "Fabushi Agent".to_string(),
                x: 320,
                y: 240,
                nx: 0.25,
                ny: 0.30,
                shape: "pointer".to_string(),
                badge: Some("AI".to_string()),
                active_action: Some("click".to_string()),
                is_human: false,
                updated_at_ms: 1_765_000_000_120,
                cursor_shape: Some(CursorShape::Pointer),
                motion_style: Some(CursorMotionStyle::SignatureArc),
                key_combo_chip: None,
                delivery_chip: Some("bg".to_string()),
                target_chip: Some("som".to_string()),
                target_window_bounds: Some([0, 0, 1280, 800]),
            }],
            dirty_rect: Some(RemoteDirtyRectDto {
                x: 10,
                y: 20,
                width: 400,
                height: 300,
            }),
        };
        let parsed_frame: WindowStreamFrameDto = serde_json::from_str(
            &serde_json::to_string(&frame).expect("serialize WindowStreamFrameDto"),
        )
        .expect("deserialize WindowStreamFrameDto");
        assert_eq!(parsed_frame, frame);
    }

    #[test]
    fn cursor_shape_and_motion_style_all_variants_roundtrip() {
        assert_eq!(CursorShape::ALL.len(), 14);
        for shape in CursorShape::ALL {
            let encoded = serde_json::to_string(&shape).expect("serialize CursorShape");
            let decoded: CursorShape =
                serde_json::from_str(&encoded).expect("deserialize CursorShape");
            assert_eq!(decoded, shape);
            assert_eq!(CursorShape::parse_opt(shape.as_str()), Some(shape));
        }
        assert_eq!(CursorMotionStyle::ALL.len(), 6);
        for style in CursorMotionStyle::ALL {
            let encoded = serde_json::to_string(&style).expect("serialize CursorMotionStyle");
            let decoded: CursorMotionStyle =
                serde_json::from_str(&encoded).expect("deserialize CursorMotionStyle");
            assert_eq!(decoded, style);
            assert_eq!(CursorMotionStyle::parse_opt(style.as_str()), Some(style));
        }
    }

    #[test]
    fn native_cursor_overlay_config_roundtrip_and_color_validation() {
        let default_cfg = NativeCursorOverlayConfigDto::default();
        assert!(default_cfg.enabled);
        assert_eq!(default_cfg.style, NativeCursorOverlayStyle::Adaptive);
        assert!(default_cfg.halo);
        assert!(default_cfg.click_ripple);
        assert!(default_cfg.is_valid_color_hex());

        for (style, expected) in [
            (NativeCursorOverlayStyle::Classic, "\"classic\""),
            (NativeCursorOverlayStyle::Magnetic, "\"magnetic\""),
            (NativeCursorOverlayStyle::Adaptive, "\"adaptive\""),
        ] {
            let encoded = serde_json::to_string(&style).expect("serialize NativeCursorOverlayStyle");
            assert_eq!(encoded, expected);
            let decoded: NativeCursorOverlayStyle =
                serde_json::from_str(&encoded).expect("deserialize NativeCursorOverlayStyle");
            assert_eq!(decoded, style);
            assert_eq!(format!("\"{}\"", style.as_str()), expected);
        }

        let custom = NativeCursorOverlayConfigDto {
            enabled: true,
            style: NativeCursorOverlayStyle::Magnetic,
            halo: false,
            click_ripple: true,
            session_color_hex: "#10B981CC".to_string(),
        };
        assert!(custom.is_valid_color_hex());
        let parsed: NativeCursorOverlayConfigDto = serde_json::from_str(
            &serde_json::to_string(&custom).expect("serialize NativeCursorOverlayConfigDto"),
        )
        .expect("deserialize NativeCursorOverlayConfigDto");
        assert_eq!(parsed, custom);

        let bad_color = NativeCursorOverlayConfigDto {
            session_color_hex: "blue".to_string(),
            ..NativeCursorOverlayConfigDto::default()
        };
        assert!(!bad_color.is_valid_color_hex());
    }
}
