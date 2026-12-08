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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_contracts::{ComputerNodeDto, RemoteComputerOp};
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
}
