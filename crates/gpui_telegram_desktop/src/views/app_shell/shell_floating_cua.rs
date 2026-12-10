//! Chat-bound CUA 2.0 Live Software Floating Window state, auto-popup routing, Watch/Interactive
//! takeover lease coordination, Consented Teleport state machine, Trajectory Replay scrubbing,
//! System PiP sync, and Sandbox/Local Window quick-launch orchestration.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::*;
use gpui_telegram_client::net::api_computers::{
    GuestdMediaClientCmd, GuestdMediaEvent, build_posix_ustar_teleport_archive,
    execute_desktop_local_ai_op, guestd_import_teleport, guestd_open_window_stream,
    shared_remote_engine, spawn_guestd_media_ws_stream,
};
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, ComputerWindowStreamEventDto, ComputerWindowStreamEventKind,
    CuaTrajectoryDto, InputDeliveryMode, RemoteComputerOp, SandboxStreamAttachmentDto,
    TakeoverController, TeleportApprovalDto, TeleportItemKind, TeleportManifestDto,
    TeleportManifestItemDto, TeleportTransferResultDto, TeleportTransferStatus, TrajectoryStepDto,
    WindowInfoDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    OpenWindowStreamRequest, RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    StreamTargetKind, WindowStreamFrameDto, WindowStreamMode, WindowStreamTicketDto,
};
use parking_lot::RwLock;
use sha2::{Digest, Sha256};

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::app_shell::shell_floating_tabs::{
    FLOATING_WINDOW_CASCADE_PX, FLOATING_WINDOW_MIN_H, FLOATING_WINDOW_MIN_W,
    FloatingTabContent, ShellFloatingTabsState,
};
use crate::views::computer_workbench::remote_viewer::cursors::{
    decode_encoded_bytes_to_render_image, decode_frame_payload_to_render_image,
    raw_bgra8_to_render_image, replace_render_image_slot,
};
use crate::views::computer_workbench::remote_viewer::geometry::{
    DisplayMappingSpec, NormalizedPointerCoords, ViewportFitMode, map_viewport_point_to_remote,
};
use crate::views::cua_pip_window::{
    CuaPipAction, CuaPipDisplayMode, CuaPipSharedState, CuaPipStatus, CuaPipWindowView,
    open_cua_pip_window,
};
use crate::views::shell::AppShell;

/// Default width/height of a newly auto-popped chat-bound CUA live software floating window.
pub const FLOATING_CUA_DEFAULT_W: f32 = 460.0;
pub const FLOATING_CUA_DEFAULT_H: f32 = 340.0;
/// Extra vertical reserve at the bottom of the chat column so the floating window sits cleanly
/// above the chat composer without covering the send button.
const FLOATING_CUA_COMPOSER_CLEARANCE_PX: f32 = 96.0;
const MAX_CACHED_TRAJECTORIES_PER_CHAT: usize = 16;

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Computes lowercase hex SHA-256 over `bytes`.
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Source environment backing a chat-bound live software floating window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloatingCuaSourceKind {
    LocalWindow {
        pid: u32,
        window_id: u64,
        app_name: String,
        window_title: String,
    },
    LumeVm {
        sandbox_id: String,
        vm_name: String,
    },
    DockerSandbox {
        sandbox_id: String,
        container_name: String,
    },
    RemoteNode {
        node_id: String,
        display_name: String,
    },
}

impl FloatingCuaSourceKind {
    /// Classifies source kind from an incoming [`ComputerWindowStreamEventDto`] target and runtime hint.
    pub fn from_event(
        node_id: &str,
        target: &StreamTargetKind,
        runtime_kind: Option<&str>,
    ) -> Self {
        let rt_low = runtime_kind.unwrap_or("").trim().to_ascii_lowercase();
        let node_low = node_id.trim().to_ascii_lowercase();
        if rt_low.contains("lume") || node_low.starts_with("lume:") || node_low.starts_with("sandbox:lume") {
            let name = target.display_label();
            let vm_name = if name.trim().is_empty() || name == "Primary Display" {
                node_id.to_string()
            } else {
                name
            };
            return Self::LumeVm {
                sandbox_id: node_id.to_string(),
                vm_name,
            };
        }
        if rt_low.contains("docker")
            || rt_low.contains("podman")
            || rt_low.contains("gvisor")
            || node_low.starts_with("docker:")
            || node_low.starts_with("sandbox:")
        {
            let name = target.display_label();
            let container_name = if name.trim().is_empty() || name == "Primary Display" {
                node_id.to_string()
            } else {
                name
            };
            return Self::DockerSandbox {
                sandbox_id: node_id.to_string(),
                container_name,
            };
        }
        match target {
            StreamTargetKind::Window {
                pid,
                window_id,
                app_name,
                title,
            } => {
                if node_low.is_empty()
                    || node_low == "local"
                    || node_low.starts_with("local:")
                    || node_low == "this_device"
                {
                    Self::LocalWindow {
                        pid: *pid,
                        window_id: *window_id,
                        app_name: app_name.clone(),
                        window_title: title.clone(),
                    }
                } else {
                    Self::RemoteNode {
                        node_id: node_id.to_string(),
                        display_name: if app_name.trim().is_empty() {
                            node_id.to_string()
                        } else {
                            format!("{app_name} · {node_id}")
                        },
                    }
                }
            }
            StreamTargetKind::Desktop { .. } => Self::RemoteNode {
                node_id: node_id.to_string(),
                display_name: if node_id.trim().is_empty() {
                    "Remote Desktop".to_string()
                } else {
                    node_id.to_string()
                },
            },
        }
    }

    pub fn badge_label(&self, is_zh: bool) -> &'static str {
        let lang = if is_zh { "zh" } else { "en" };
        match self {
            Self::LocalWindow { .. } => tr_str(lang, "本地窗口", "Local Window"),
            Self::LumeVm { .. } => tr_str(lang, "Lume 虚拟机", "Lume VM"),
            Self::DockerSandbox { .. } => tr_str(lang, "Docker 沙盒", "Docker Sandbox"),
            Self::RemoteNode { .. } => tr_str(lang, "远程设备", "Remote"),
        }
    }

    pub fn badge_color_hex(&self) -> u32 {
        match self {
            Self::LocalWindow { .. } => 0x10B981,
            Self::LumeVm { .. } => 0x8B5CF6,
            Self::DockerSandbox { .. } => 0x06B6D4,
            Self::RemoteNode { .. } => 0x3B82F6,
        }
    }

    pub fn is_sandbox(&self) -> bool {
        matches!(self, Self::LumeVm { .. } | Self::DockerSandbox { .. })
    }

    pub fn sandbox_id(&self) -> Option<&str> {
        match self {
            Self::LumeVm { sandbox_id, .. } | Self::DockerSandbox { sandbox_id, .. } => {
                Some(sandbox_id.as_str())
            }
            _ => None,
        }
    }

    pub fn display_title(&self, is_zh: bool) -> String {
        match self {
            Self::LocalWindow {
                app_name,
                window_title,
                window_id,
                ..
            } => {
                let app = app_name.trim();
                let title = window_title.trim();
                if !app.is_empty() && !title.is_empty() {
                    format!("{app} — {title}")
                } else if !app.is_empty() {
                    app.to_string()
                } else if !title.is_empty() {
                    title.to_string()
                } else if is_zh {
                    format!("本地应用窗口 #{window_id}")
                } else {
                    format!("Local Window #{window_id}")
                }
            }
            Self::LumeVm { vm_name, .. } => vm_name.clone(),
            Self::DockerSandbox { container_name, .. } => container_name.clone(),
            Self::RemoteNode { display_name, .. } => display_name.clone(),
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Self::LocalWindow { pid, window_id, .. } => format!("PID {pid} · #{window_id}"),
            Self::LumeVm { sandbox_id, .. } => format!("lume://{sandbox_id}"),
            Self::DockerSandbox { sandbox_id, .. } => format!("sandbox://{sandbox_id}"),
            Self::RemoteNode { node_id, .. } => node_id.clone(),
        }
    }
}

/// Honest connection / permission / checkpoint status for a live CUA floating window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FloatingCuaConnectionStatus {
    #[default]
    Connecting,
    Live,
    PermissionRequired(String),
    Unavailable(String),
    HumanCheckpoint {
        reason: String,
        message: String,
    },
    Closed(String),
}

impl FloatingCuaConnectionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Live => "live",
            Self::PermissionRequired(_) => "permission_required",
            Self::Unavailable(_) => "unavailable",
            Self::HumanCheckpoint { .. } => "human_checkpoint",
            Self::Closed(_) => "closed",
        }
    }
}

/// Live per-window state for [`FloatingTabContent::ComputerWindowStream`].
#[derive(Clone)]
pub struct FloatingComputerStreamState {
    pub stream_id: String,
    pub node_id: String,
    pub source: FloatingCuaSourceKind,
    pub target: StreamTargetKind,
    pub mode: WindowStreamMode,
    pub controller: TakeoverController,
    pub status: FloatingCuaConnectionStatus,
    pub media_ticket: Option<WindowStreamTicketDto>,
    pub guestd_endpoint_loopback: Option<String>,
    pub latest_frame: Option<Arc<gpui::RenderImage>>,
    pub frame_width: u32,
    pub frame_height: u32,
    pub frame_seq: u64,
    pub fps_estimate: f32,
    pub last_frame_ms: i64,
    pub agent_cursors: Vec<AgentCursorPresenceDto>,
    pub checkpoint_banner: Option<(String, String)>,
    pub viewport_bounds: Arc<std::sync::Mutex<Option<Bounds<Pixels>>>>,
    pub human_lease_session_id: Option<String>,
    pub timeline_open: bool,
    pub timeline_selected_step: Option<usize>,
    pub timeline_show_after: bool,
    pub trajectory: Option<CuaTrajectoryDto>,
    pub ffmpeg_export_status: Option<String>,
    pub quick_launcher_open: bool,
    pub pip_open: bool,
    pub active_mouse_button: Option<MouseButton>,
    pub last_mouse_move_at: Option<Instant>,
    pub last_error: Option<String>,
}

impl FloatingComputerStreamState {
    /// Constructs a local single-window stream state (never whole-desktop mirror).
    pub fn new_local_window(
        pid: u32,
        window_id: u64,
        app_name: impl Into<String>,
        window_title: impl Into<String>,
    ) -> Self {
        let app_s = app_name.into();
        let title_s = window_title.into();
        Self {
            stream_id: format!("local-win-{pid}-{window_id}"),
            node_id: "local:desktop".to_string(),
            source: FloatingCuaSourceKind::LocalWindow {
                pid,
                window_id,
                app_name: app_s.clone(),
                window_title: title_s.clone(),
            },
            target: StreamTargetKind::Window {
                pid,
                window_id,
                app_name: app_s,
                title: title_s,
            },
            mode: WindowStreamMode::Watch,
            controller: TakeoverController::Agent,
            status: FloatingCuaConnectionStatus::Connecting,
            media_ticket: None,
            guestd_endpoint_loopback: None,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: 0,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
        }
    }

    /// Constructs a sandbox (Lume VM or Docker Sandbox) live floating stream state from an attachment DTO.
    pub fn new_sandbox(
        attachment: SandboxStreamAttachmentDto,
        display_name: impl Into<String>,
    ) -> Self {
        let name = display_name.into();
        let rt_low = attachment.runtime_kind.trim().to_ascii_lowercase();
        let source = if rt_low.contains("lume") {
            FloatingCuaSourceKind::LumeVm {
                sandbox_id: attachment.sandbox_id.clone(),
                vm_name: name,
            }
        } else {
            FloatingCuaSourceKind::DockerSandbox {
                sandbox_id: attachment.sandbox_id.clone(),
                container_name: name,
            }
        };
        let target = attachment
            .media_ticket
            .as_ref()
            .map(|t| t.target.clone())
            .unwrap_or_default();
        let stream_id = attachment
            .media_ticket
            .as_ref()
            .map(|t| t.session_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("sandbox-{}", attachment.sandbox_id));
        Self {
            stream_id,
            node_id: attachment.sandbox_id.clone(),
            source,
            target,
            mode: WindowStreamMode::Watch,
            controller: TakeoverController::Agent,
            status: if attachment.is_loopback_endpoint() {
                FloatingCuaConnectionStatus::Connecting
            } else {
                FloatingCuaConnectionStatus::Unavailable(
                    "Refused non-loopback guestd endpoint".to_string(),
                )
            },
            media_ticket: attachment.media_ticket,
            guestd_endpoint_loopback: Some(attachment.guestd_endpoint_loopback),
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: 0,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
        }
    }

    /// Constructs a floating stream state from a `ComputerWindowStreamEventDto`.
    pub fn from_stream_event(ev: &ComputerWindowStreamEventDto) -> Self {
        let (ticket, mode, runtime_kind) = match &ev.kind {
            ComputerWindowStreamEventKind::StreamOpened {
                ticket,
                mode,
                runtime_kind,
            } => (ticket.clone(), *mode, runtime_kind.as_deref()),
            _ => (None, WindowStreamMode::Watch, None),
        };
        let source = FloatingCuaSourceKind::from_event(&ev.node_id, &ev.target, runtime_kind);
        let stream_id = if !ev.session_id.trim().is_empty() {
            ev.session_id.clone()
        } else {
            format!("cua-stream-{}", ev.node_id)
        };
        let mut state = Self {
            stream_id,
            node_id: ev.node_id.clone(),
            source,
            target: ev.target.clone(),
            mode,
            controller: TakeoverController::Agent,
            status: FloatingCuaConnectionStatus::Connecting,
            media_ticket: ticket,
            guestd_endpoint_loopback: None,
            latest_frame: None,
            frame_width: 0,
            frame_height: 0,
            frame_seq: 0,
            fps_estimate: 0.0,
            last_frame_ms: ev.timestamp_ms,
            agent_cursors: Vec::new(),
            checkpoint_banner: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            human_lease_session_id: None,
            timeline_open: false,
            timeline_selected_step: None,
            timeline_show_after: true,
            trajectory: None,
            ffmpeg_export_status: None,
            quick_launcher_open: false,
            pip_open: false,
            active_mouse_button: None,
            last_mouse_move_at: None,
            last_error: None,
        };
        state.apply_event_in_place(ev);
        state
    }

    /// Applies an incoming `WindowStreamFrameDto`, decoding real image bytes into `RenderImage`
    /// and evicting the previous GPU atlas handle cleanly.
    pub fn apply_stream_frame(&mut self, frame: &WindowStreamFrameDto) -> bool {
        let mut decoded_ok = false;
        if !frame.payload_b64.trim().is_empty() {
            if let Some((img, w, h)) = decode_frame_payload_to_render_image(
                &frame.codec,
                &frame.payload_b64,
                frame.width,
                frame.height,
            ) {
                replace_render_image_slot(&mut self.latest_frame, Some(img));
                self.frame_width = w;
                self.frame_height = h;
                decoded_ok = true;
            }
        }
        if frame.seq > 0 {
            self.frame_seq = frame.seq;
        }
        if frame.timestamp_ms > 0 {
            if self.last_frame_ms > 0 && frame.timestamp_ms > self.last_frame_ms {
                let dt_ms = (frame.timestamp_ms - self.last_frame_ms).max(1) as f32;
                let instant_fps = (1000.0 / dt_ms).clamp(0.1, 120.0);
                self.fps_estimate = if self.fps_estimate <= 0.01 {
                    instant_fps
                } else {
                    self.fps_estimate * 0.75 + instant_fps * 0.25
                };
            }
            self.last_frame_ms = frame.timestamp_ms;
        }
        if !frame.cursor_overlay.is_empty() {
            self.agent_cursors = frame.cursor_overlay.clone();
        }
        if decoded_ok {
            if !matches!(self.status, FloatingCuaConnectionStatus::HumanCheckpoint { .. }) {
                self.status = FloatingCuaConnectionStatus::Live;
            }
            self.last_error = None;
        }
        decoded_ok
    }

    /// Upserts an individual Agent/Human cursor into `agent_cursors`.
    pub fn apply_cursor_update(&mut self, cursor: AgentCursorPresenceDto) {
        if let Some(existing) = self
            .agent_cursors
            .iter_mut()
            .find(|c| c.session_id == cursor.session_id)
        {
            *existing = cursor;
        } else {
            if self.agent_cursors.len() >= 16 {
                self.agent_cursors.remove(0);
            }
            self.agent_cursors.push(cursor);
        }
    }

    /// Applies an event payload in-place to an existing floating CUA window state.
    pub fn apply_event_in_place(&mut self, ev: &ComputerWindowStreamEventDto) {
        if !ev.node_id.trim().is_empty() {
            self.node_id = ev.node_id.clone();
        }
        if matches!(ev.target, StreamTargetKind::Window { .. }) || self.target.is_desktop() {
            self.target = ev.target.clone();
        }
        match &ev.kind {
            ComputerWindowStreamEventKind::StreamOpened {
                ticket,
                mode,
                runtime_kind,
            } => {
                if let Some(t) = ticket {
                    self.media_ticket = Some(t.clone());
                }
                if self.mode != WindowStreamMode::SystemPip {
                    self.mode = *mode;
                }
                if runtime_kind.is_some() {
                    self.source = FloatingCuaSourceKind::from_event(
                        &ev.node_id,
                        &ev.target,
                        runtime_kind.as_deref(),
                    );
                }
                if !matches!(self.status, FloatingCuaConnectionStatus::Live) {
                    self.status = FloatingCuaConnectionStatus::Connecting;
                }
                self.last_error = None;
            }
            ComputerWindowStreamEventKind::FrameUpdated { frame } => {
                self.apply_stream_frame(frame);
            }
            ComputerWindowStreamEventKind::AgentCursorMoved { cursor } => {
                self.apply_cursor_update(cursor.clone());
            }
            ComputerWindowStreamEventKind::HumanCheckpointTriggered { reason, message } => {
                self.checkpoint_banner = Some((reason.clone(), message.clone()));
                self.status = FloatingCuaConnectionStatus::HumanCheckpoint {
                    reason: reason.clone(),
                    message: message.clone(),
                };
            }
            ComputerWindowStreamEventKind::TakeoverStateChanged { controller } => {
                self.controller = *controller;
                match controller {
                    TakeoverController::User => {
                        if self.mode != WindowStreamMode::SystemPip {
                            self.mode = WindowStreamMode::Interactive;
                        }
                    }
                    TakeoverController::Agent => {
                        if self.mode == WindowStreamMode::Interactive {
                            self.mode = WindowStreamMode::Watch;
                        }
                        self.checkpoint_banner = None;
                        if self.latest_frame.is_some() {
                            self.status = FloatingCuaConnectionStatus::Live;
                        }
                    }
                }
            }
            ComputerWindowStreamEventKind::StreamClosed { reason } => {
                self.status = FloatingCuaConnectionStatus::Closed(reason.clone());
                self.agent_cursors.clear();
                self.checkpoint_banner = None;
            }
        }
    }

    pub fn is_interactive(&self) -> bool {
        self.mode == WindowStreamMode::Interactive || self.controller == TakeoverController::User
    }

    pub fn display_title(&self, is_zh: bool) -> String {
        self.source.display_title(is_zh)
    }

    pub fn display_mapping(&self) -> DisplayMappingSpec {
        let w = self.frame_width.max(640);
        let h = self.frame_height.max(360);
        DisplayMappingSpec::from_explicit(0, 0, 0, w, h, w, h, 100)
    }

    pub fn map_pointer_coords(&self, pos: Point<Pixels>) -> NormalizedPointerCoords {
        let display = self.display_mapping();
        if let Ok(guard) = self.viewport_bounds.lock() {
            if let Some(b) = *guard {
                return map_viewport_point_to_remote(
                    f32::from(pos.x),
                    f32::from(pos.y),
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    &display,
                    ViewportFitMode::Fit,
                );
            }
        }
        NormalizedPointerCoords {
            nx: 0.5,
            ny: 0.5,
            logical_x: (display.logical_width * 0.5).round() as i32,
            logical_y: (display.logical_height * 0.5).round() as i32,
            display_id: 0,
            inside_frame: true,
        }
    }

    pub fn set_trajectory(&mut self, trajectory: CuaTrajectoryDto) {
        let last_idx = trajectory.steps.len().checked_sub(1);
        self.trajectory = Some(trajectory);
        if self.timeline_selected_step.is_none() {
            self.timeline_selected_step = last_idx;
        } else if let (Some(sel), Some(max_i)) = (self.timeline_selected_step, last_idx) {
            if sel > max_i {
                self.timeline_selected_step = Some(max_i);
            }
        }
    }

    pub fn selected_trajectory_step(&self) -> Option<&TrajectoryStepDto> {
        let traj = self.trajectory.as_ref()?;
        if traj.steps.is_empty() {
            return None;
        }
        let idx = self
            .timeline_selected_step
            .unwrap_or(traj.steps.len().saturating_sub(1))
            .min(traj.steps.len().saturating_sub(1));
        traj.steps.get(idx)
    }

    pub fn scrub_step(&mut self, idx: usize) {
        if let Some(traj) = self.trajectory.as_ref() {
            if !traj.steps.is_empty() {
                self.timeline_selected_step = Some(idx.min(traj.steps.len() - 1));
            }
        }
    }

    pub fn step_prev(&mut self) {
        if let Some(cur) = self.timeline_selected_step {
            self.timeline_selected_step = Some(cur.saturating_sub(1));
        } else if let Some(traj) = self.trajectory.as_ref() {
            if !traj.steps.is_empty() {
                self.timeline_selected_step = Some(traj.steps.len() - 1);
            }
        }
    }

    pub fn step_next(&mut self) {
        if let Some(traj) = self.trajectory.as_ref() {
            if traj.steps.is_empty() {
                return;
            }
            let max_i = traj.steps.len() - 1;
            let cur = self.timeline_selected_step.unwrap_or(0);
            self.timeline_selected_step = Some((cur + 1).min(max_i));
        }
    }

    /// Produces a safe observational summary for `<fabushi_chat_floating_tabs nonce="...">`
    /// bot context awareness. NEVER includes bearer tokens, media ticket secrets, or credentials.
    pub fn build_bot_context_summary(&self) -> String {
        let mut lines = vec![
            format!("Source: {}", self.source.badge_label(false)),
            format!("Title: {}", self.source.display_title(false)),
            format!("Target: {}", self.target.display_label()),
            format!("Node: {}", self.node_id),
            format!("Mode: {}", self.mode.as_str()),
            format!("Controller: {}", self.controller.as_str()),
            format!("Status: {}", self.status.as_str()),
        ];
        if self.frame_width > 0 && self.frame_height > 0 {
            lines.push(format!(
                "LiveFrame: {}x{} (seq={})",
                self.frame_width, self.frame_height, self.frame_seq
            ));
        }
        if let Some((ref reason, ref msg)) = self.checkpoint_banner {
            lines.push(format!("HumanCheckpoint: {reason} — {msg}"));
        }
        if let Some(ref traj) = self.trajectory {
            lines.push(format!("TrajectorySteps: {}", traj.steps.len()));
        }
        lines.join("\n")
    }

    /// Builds a snapshot suitable for syncing into a detached always-on-top [`CuaPipWindowView`].
    pub fn to_pip_shared_state(
        &self,
        window_id: &str,
        bound_chat_id: u64,
        is_zh: bool,
        palette: TdesktopThemePalette,
    ) -> CuaPipSharedState {
        let status = match &self.status {
            FloatingCuaConnectionStatus::Connecting => CuaPipStatus::Connecting,
            FloatingCuaConnectionStatus::Live => CuaPipStatus::Live,
            FloatingCuaConnectionStatus::PermissionRequired(m) => {
                CuaPipStatus::PermissionRequired(m.clone())
            }
            FloatingCuaConnectionStatus::Unavailable(m) => CuaPipStatus::Unavailable(m.clone()),
            FloatingCuaConnectionStatus::HumanCheckpoint { reason, message } => {
                CuaPipStatus::HumanCheckpoint {
                    reason: reason.clone(),
                    message: message.clone(),
                }
            }
            FloatingCuaConnectionStatus::Closed(m) => CuaPipStatus::Closed(m.clone()),
        };
        CuaPipSharedState {
            window_id: window_id.to_string(),
            bound_chat_id,
            title: self.display_title(is_zh),
            source_badge: self.source.badge_label(is_zh).to_string(),
            source_color_hex: self.source.badge_color_hex(),
            mode: if self.is_interactive() {
                CuaPipDisplayMode::Interactive
            } else {
                CuaPipDisplayMode::Watch
            },
            controller: self.controller.as_str().to_string(),
            status,
            latest_frame: self.latest_frame.clone(),
            frame_width: self.frame_width,
            frame_height: self.frame_height,
            agent_cursors: self.agent_cursors.clone(),
            fps_estimate: self.fps_estimate,
            is_zh,
            palette,
        }
    }
}

/// Outcome returned by [`ShellFloatingTabsState::apply_cua_stream_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CuaStreamEventOutcome {
    /// Ignored because the event carried no `bound_chat_id`.
    IgnoredNoChat,
    /// Suppressed because the user explicitly closed/dismissed this stream in this chat.
    SuppressedByUserDismiss { chat_id: u64, stream_id: String },
    /// Auto-opened a new bottom-right floating CUA software window in `chat_id`.
    Opened {
        chat_id: u64,
        window_id: String,
        stream_id: String,
    },
    /// Updated an existing floating CUA software window in `chat_id`.
    Updated {
        chat_id: u64,
        window_id: String,
        stream_id: String,
        surfaced_checkpoint: bool,
    },
}

impl ShellFloatingTabsState {
    /// Marks `(chat_id, stream_id)` as explicitly dismissed by the user so routine stream updates
    /// will not re-open it (a `HumanCheckpointTriggered` event still overrides dismissal).
    pub fn mark_cua_stream_dismissed(&mut self, chat_id: u64, stream_id: &str) {
        if stream_id.trim().is_empty() {
            return;
        }
        self.dismissed_cua_streams_by_chat
            .entry(chat_id)
            .or_default()
            .insert(stream_id.to_string());
    }

    pub fn is_cua_stream_dismissed(&self, chat_id: u64, stream_id: &str) -> bool {
        self.dismissed_cua_streams_by_chat
            .get(&chat_id)
            .is_some_and(|set| set.contains(stream_id))
    }

    pub fn clear_cua_stream_dismissed(&mut self, chat_id: u64, stream_id: &str) {
        if let Some(set) = self.dismissed_cua_streams_by_chat.get_mut(&chat_id) {
            set.remove(stream_id);
        }
    }

    /// Adds a chat-bound CUA floating window cleanly positioned in the bottom-right corner of
    /// `bound_chat_id` (above the composer, clamped strictly inside the chat column).
    pub fn add_cua_window_bottom_right(
        &mut self,
        bound_chat_id: u64,
        state: FloatingComputerStreamState,
    ) -> String {
        let existing_cua_count = self
            .windows
            .iter()
            .filter(|w| {
                w.bound_chat_id == bound_chat_id
                    && matches!(w.content, FloatingTabContent::ComputerWindowStream(_))
            })
            .count();
        let (chat_w, chat_h) = self
            .last_chat_column_size
            .filter(|(cw, ch)| cw.is_finite() && ch.is_finite() && *cw >= 160.0 && *ch >= 160.0)
            .unwrap_or((760.0, 660.0));
        let max_w = (chat_w - 24.0).max(200.0);
        let min_w = FLOATING_WINDOW_MIN_W.min(max_w);
        let max_h = (chat_h - 32.0).max(180.0);
        let min_h = FLOATING_WINDOW_MIN_H.min(max_h);
        let width = FLOATING_CUA_DEFAULT_W.clamp(min_w, max_w);
        let height = FLOATING_CUA_DEFAULT_H.clamp(min_h, max_h);

        let cascade = (existing_cua_count % 4) as f32 * FLOATING_WINDOW_CASCADE_PX;
        let raw_x = (chat_w - width - 16.0 - cascade).max(12.0);
        let raw_y =
            (chat_h - height - FLOATING_CUA_COMPOSER_CLEARANCE_PX - cascade).max(12.0);
        let max_x = (chat_w - width - 12.0).max(12.0);
        let max_y = (chat_h - height - 16.0).max(12.0);
        let pos_x = raw_x.clamp(12.0, max_x);
        let pos_y = raw_y.clamp(12.0, max_y);

        let id = self.alloc_window_id();
        let z_order = self.alloc_z();
        self.windows.push(crate::views::app_shell::shell_floating_tabs::ChatFloatingWindow {
            id: id.clone(),
            bound_chat_id,
            content: FloatingTabContent::ComputerWindowStream(state),
            pos_x,
            pos_y,
            width,
            height,
            z_order,
            collapsed: false,
        });
        id
    }

    /// Finds an existing floating CUA window bound to `chat_id` matching `stream_id` or `node_id`.
    pub fn find_cua_window_id(
        &self,
        chat_id: u64,
        stream_id: &str,
        node_id: &str,
    ) -> Option<String> {
        self.windows
            .iter()
            .find(|w| {
                w.bound_chat_id == chat_id
                    && matches!(
                        &w.content,
                        FloatingTabContent::ComputerWindowStream(s)
                            if (!stream_id.is_empty() && s.stream_id == stream_id)
                                || (!node_id.is_empty() && s.node_id == node_id && stream_id.is_empty())
                    )
            })
            .map(|w| w.id.clone())
    }

    /// Applies an incoming [`ComputerWindowStreamEventDto`] to the chat-bound floating windows:
    /// - Strictly scoped to `ev.bound_chat_id`.
    /// - Auto-pops a bottom-right floating window when the Agent starts operating software.
    /// - Respects user explicit close/dismiss for routine events (`StreamOpened`, `FrameUpdated`,
    ///   `AgentCursorMoved`, `TakeoverStateChanged`).
    /// - ALWAYS overrides dismissal, uncollapses, and brings to front on `HumanCheckpointTriggered`!
    pub fn apply_cua_stream_event(
        &mut self,
        ev: &ComputerWindowStreamEventDto,
    ) -> CuaStreamEventOutcome {
        let Some(chat_id) = ev.bound_chat_id else {
            return CuaStreamEventOutcome::IgnoredNoChat;
        };
        let stream_key = if !ev.session_id.trim().is_empty() {
            ev.session_id.clone()
        } else {
            format!("cua-stream-{}", ev.node_id)
        };
        let is_checkpoint = matches!(
            ev.kind,
            ComputerWindowStreamEventKind::HumanCheckpointTriggered { .. }
        );
        let is_closed = matches!(ev.kind, ComputerWindowStreamEventKind::StreamClosed { .. });

        if is_checkpoint {
            self.clear_cua_stream_dismissed(chat_id, &stream_key);
        } else if self.is_cua_stream_dismissed(chat_id, &stream_key) {
            return CuaStreamEventOutcome::SuppressedByUserDismiss {
                chat_id,
                stream_id: stream_key,
            };
        }

        if let Some(win_id) = self.find_cua_window_id(chat_id, &stream_key, &ev.node_id) {
            let next_z = if is_checkpoint
                || matches!(ev.kind, ComputerWindowStreamEventKind::StreamOpened { .. })
            {
                Some(self.alloc_z())
            } else {
                None
            };
            if let Some(fw) = self.windows.iter_mut().find(|w| w.id == win_id) {
                if let FloatingTabContent::ComputerWindowStream(ref mut state) = fw.content {
                    state.apply_event_in_place(ev);
                }
                if is_checkpoint {
                    fw.collapsed = false;
                }
                if let Some(z) = next_z {
                    fw.z_order = z;
                }
            }
            return CuaStreamEventOutcome::Updated {
                chat_id,
                window_id: win_id,
                stream_id: stream_key,
                surfaced_checkpoint: is_checkpoint,
            };
        }

        if is_closed {
            return CuaStreamEventOutcome::SuppressedByUserDismiss {
                chat_id,
                stream_id: stream_key,
            };
        }

        let state = FloatingComputerStreamState::from_stream_event(ev);
        let window_id = self.add_cua_window_bottom_right(chat_id, state);
        CuaStreamEventOutcome::Opened {
            chat_id,
            window_id,
            stream_id: stream_key,
        }
    }

    /// Returns a reference to the [`FloatingComputerStreamState`] inside `window_id`, if any.
    pub fn cua_stream_state(&self, window_id: &str) -> Option<&FloatingComputerStreamState> {
        self.windows.iter().find_map(|w| {
            if w.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = w.content {
                    return Some(s);
                }
            }
            None
        })
    }

    /// Returns a mutable reference to the [`FloatingComputerStreamState`] inside `window_id`, if any.
    pub fn cua_stream_state_mut(
        &mut self,
        window_id: &str,
    ) -> Option<&mut FloatingComputerStreamState> {
        self.windows.iter_mut().find_map(|w| {
            if w.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref mut s) = w.content {
                    return Some(s);
                }
            }
            None
        })
    }
}

/// Explicit Consented Session Teleport checklist modal state.
///
/// Security invariants:
/// - EVERY [`TeleportManifestItemDto`] starts **unchecked** (`selected_item_ids` is empty and
///   `default_selected` is enforced `false`).
/// - Any sensitive item (`item.is_sensitive() == true`) CANNOT be confirmed unless BOTH checked
///   in `selected_item_ids` AND explicitly acknowledged in `acknowledged_sensitive_ids`.
/// - Confirming builds a SHA-256 verified [`TeleportApprovalDto`] validated via
///   [`TeleportManifestDto::validate_approval`].
#[derive(Debug, Clone)]
pub struct PendingCuaTeleportModal {
    pub bound_chat_id: u64,
    pub floating_window_id: String,
    pub manifest: TeleportManifestDto,
    pub selected_item_ids: HashSet<String>,
    pub acknowledged_sensitive_ids: HashSet<String>,
    pub dropped_paths: Vec<PathBuf>,
    pub in_flight: bool,
    pub transfer_result: Option<TeleportTransferResultDto>,
    pub error: Option<String>,
}

impl PendingCuaTeleportModal {
    /// Creates a new Consented Teleport modal where EVERY item starts strictly unchecked.
    pub fn from_manifest(
        bound_chat_id: u64,
        floating_window_id: impl Into<String>,
        mut manifest: TeleportManifestDto,
        dropped_paths: Vec<PathBuf>,
    ) -> Self {
        for item in &mut manifest.items {
            item.default_selected = false;
            if item.kind.is_inherently_sensitive() {
                item.sensitive = true;
            }
        }
        Self {
            bound_chat_id,
            floating_window_id: floating_window_id.into(),
            manifest,
            selected_item_ids: HashSet::new(),
            acknowledged_sensitive_ids: HashSet::new(),
            dropped_paths,
            in_flight: false,
            transfer_result: None,
            error: None,
        }
    }

    /// Inspects locally dropped file/folder paths and constructs a fail-closed
    /// [`TeleportManifestDto`] flagging sensitive items (credentials, browser profiles, SSH keys)
    /// while keeping EVERY item `default_selected = false`.
    pub fn build_manifest_from_local_paths(
        source_app: impl Into<String>,
        target_sandbox_id: impl Into<String>,
        paths: &[PathBuf],
    ) -> TeleportManifestDto {
        let mut items = Vec::with_capacity(paths.len());
        for (idx, p) in paths.iter().take(64).enumerate() {
            let path_str = p.to_string_lossy().to_string();
            let label = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| path_str.clone());
            let lower = path_str.to_ascii_lowercase();
            let (kind, explicit_sensitive) = classify_teleport_local_path(&lower);
            let size_bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            items.push(TeleportManifestItemDto::new(
                format!("tp-item-{}", idx + 1),
                kind,
                label,
                path_str,
                size_bytes,
                explicit_sensitive,
            ));
        }
        TeleportManifestDto {
            manifest_id: format!("tp-{}", uuid::Uuid::new_v4().simple()),
            source_app: source_app.into(),
            target_sandbox_id: target_sandbox_id.into(),
            items,
            created_at_ms: now_unix_ms(),
        }
    }

    pub fn toggle_item(&mut self, item_id: &str) {
        if self.in_flight {
            return;
        }
        if !self.manifest.items.iter().any(|it| it.item_id == item_id) {
            return;
        }
        if self.selected_item_ids.contains(item_id) {
            self.selected_item_ids.remove(item_id);
            self.acknowledged_sensitive_ids.remove(item_id);
        } else {
            self.selected_item_ids.insert(item_id.to_string());
        }
        self.error = None;
    }

    pub fn toggle_sensitive_ack(&mut self, item_id: &str) {
        if self.in_flight {
            return;
        }
        let is_sensitive = self
            .manifest
            .items
            .iter()
            .any(|it| it.item_id == item_id && it.is_sensitive());
        if !is_sensitive {
            return;
        }
        if self.acknowledged_sensitive_ids.contains(item_id) {
            self.acknowledged_sensitive_ids.remove(item_id);
        } else {
            self.selected_item_ids.insert(item_id.to_string());
            self.acknowledged_sensitive_ids.insert(item_id.to_string());
        }
        self.error = None;
    }

    /// Returns `true` iff at least one item is explicitly checked AND every checked sensitive
    /// item has been explicitly acknowledged by the user.
    pub fn can_confirm(&self) -> bool {
        if self.in_flight || self.selected_item_ids.is_empty() {
            return false;
        }
        self.manifest
            .items
            .iter()
            .filter(|it| self.selected_item_ids.contains(&it.item_id))
            .all(|it| !it.is_sensitive() || self.acknowledged_sensitive_ids.contains(&it.item_id))
    }

    /// Builds and validates a SHA-256 bound [`TeleportApprovalDto`] over `payload_bytes`.
    pub fn build_approval_dto(&self, payload_bytes: &[u8]) -> Result<TeleportApprovalDto, String> {
        if !self.can_confirm() {
            return Err(
                "Select at least one item and explicitly acknowledge every selected sensitive item"
                    .to_string(),
            );
        }
        let mut approved_item_ids: Vec<String> = self
            .manifest
            .items
            .iter()
            .filter(|it| self.selected_item_ids.contains(&it.item_id))
            .map(|it| it.item_id.clone())
            .collect();
        approved_item_ids.sort();
        let mut acknowledged_sensitive_ids: Vec<String> = self
            .manifest
            .items
            .iter()
            .filter(|it| {
                self.selected_item_ids.contains(&it.item_id)
                    && it.is_sensitive()
                    && self.acknowledged_sensitive_ids.contains(&it.item_id)
            })
            .map(|it| it.item_id.clone())
            .collect();
        acknowledged_sensitive_ids.sort();

        let approval = TeleportApprovalDto {
            manifest_id: self.manifest.manifest_id.clone(),
            approved_item_ids,
            acknowledged_sensitive_ids,
            sha256_digest: compute_sha256_hex(payload_bytes),
            approved_at_ms: now_unix_ms(),
        };
        self.manifest.validate_approval(&approval)?;
        Ok(approval)
    }

    /// Packages the explicitly selected local paths into a strictly confined POSIX ustar tar
    /// archive (bounded to 16 MiB) compatible with `fabushi-guestd`'s SHA-256 verified extractor.
    pub fn build_selected_payload_bytes(&self) -> Result<Vec<u8>, String> {
        let mut owned_entries: Vec<(String, Vec<u8>)> = Vec::new();
        for item in &self.manifest.items {
            if !self.selected_item_ids.contains(&item.item_id) {
                continue;
            }
            let p = Path::new(&item.path_hint);
            let safe_rel: String = item
                .label
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .take(80)
                .collect();
            let entry_name = if safe_rel.is_empty() || safe_rel == "." || safe_rel == ".." {
                format!("{}.bin", item.item_id)
            } else {
                format!("{}_{}", item.item_id, safe_rel)
            };
            if p.is_file() {
                let bytes = std::fs::read(p)
                    .map_err(|e| format!("Failed to read '{}': {e}", item.path_hint))?;
                owned_entries.push((entry_name, bytes));
            } else {
                let meta_json = serde_json::to_vec(&serde_json::json!({
                    "item_id": item.item_id,
                    "label": item.label,
                    "kind": item.kind.as_str(),
                    "path_hint": item.path_hint,
                    "size_bytes": item.size_bytes,
                }))
                .map_err(|e| format!("Failed to serialize Teleport metadata entry: {e}"))?;
                owned_entries.push((format!("{entry_name}.json"), meta_json));
            }
        }
        if owned_entries.is_empty() {
            return Err("No items selected for Teleport archive".to_string());
        }
        let borrowed: Vec<(&str, &[u8])> = owned_entries
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        build_posix_ustar_teleport_archive(&borrowed)
    }
}

fn classify_teleport_local_path(lower_path: &str) -> (TeleportItemKind, bool) {
    if lower_path.contains(".ssh")
        || lower_path.contains("keychain")
        || lower_path.contains("credentials")
        || lower_path.ends_with(".env")
        || lower_path.contains("/.env.")
        || lower_path.ends_with(".pem")
        || lower_path.ends_with(".key")
        || lower_path.ends_with(".p12")
        || lower_path.contains("id_rsa")
        || lower_path.contains("id_ed25519")
        || lower_path.contains("token")
        || lower_path.contains("secret")
    {
        return (TeleportItemKind::CredentialSecret, true);
    }
    if lower_path.contains("cookies")
        || lower_path.contains("login data")
        || lower_path.contains("chrome/default")
        || lower_path.contains("chromium")
        || lower_path.contains("firefox/profiles")
        || lower_path.contains("safari")
        || lower_path.contains("browser_profile")
    {
        return (TeleportItemKind::BrowserProfile, true);
    }
    if lower_path.ends_with(".code-workspace")
        || lower_path.contains("/.vscode")
        || lower_path.contains("/workspace")
    {
        return (TeleportItemKind::AppWorkspace, false);
    }
    (TeleportItemKind::File, false)
}

/// Active always-on-top System PiP handle tracked by `AppShell`.
pub struct ActiveCuaPipHandle {
    pub window_handle: WindowHandle<CuaPipWindowView>,
    pub shared: Arc<RwLock<CuaPipSharedState>>,
}

/// Shell-owned runtime state for CUA 2.0 floating windows, System PiP pop-outs, Consented Teleport,
/// trajectory caches, and local window/sandbox discovery.
#[derive(Default)]
pub struct ShellCuaRuntimeState {
    pub pip_windows: HashMap<String, ActiveCuaPipHandle>,
    pub guestd_ws_senders: HashMap<String, tokio::sync::mpsc::UnboundedSender<GuestdMediaClientCmd>>,
    pub pending_teleport_modal: Option<PendingCuaTeleportModal>,
    pub cached_local_windows: Vec<WindowInfoDto>,
    pub cached_sandbox_summary: Option<String>,
    pub trajectories_by_chat: HashMap<u64, Vec<CuaTrajectoryDto>>,
    pub stream_loop_generations: HashMap<String, u64>,
    pub coordinator_subscription_started: bool,
}

impl ShellCuaRuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_trajectory(&mut self, chat_id: u64, trajectory: CuaTrajectoryDto) {
        let list = self.trajectories_by_chat.entry(chat_id).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|t| t.trajectory_id == trajectory.trajectory_id)
        {
            *existing = trajectory;
        } else {
            list.push(trajectory);
            if list.len() > MAX_CACHED_TRAJECTORIES_PER_CHAT {
                let excess = list.len() - MAX_CACHED_TRAJECTORIES_PER_CHAT;
                list.drain(0..excess);
            }
        }
    }

    pub fn latest_trajectory_for_chat(&self, chat_id: u64) -> Option<&CuaTrajectoryDto> {
        self.trajectories_by_chat.get(&chat_id)?.last()
    }

    pub fn bump_stream_generation(&mut self, window_id: &str) -> u64 {
        let entry = self
            .stream_loop_generations
            .entry(window_id.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1).max(1);
        *entry
    }

    pub fn current_stream_generation(&self, window_id: &str) -> u64 {
        self.stream_loop_generations
            .get(window_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn reset(&mut self) {
        for tx in self.guestd_ws_senders.values() {
            let _ = tx.send(GuestdMediaClientCmd::Close);
        }
        self.guestd_ws_senders.clear();
        self.pip_windows.clear();
        self.pending_teleport_modal = None;
        self.cached_local_windows.clear();
        self.trajectories_by_chat.clear();
        self.stream_loop_generations.clear();
        self.coordinator_subscription_started = false;
    }
}

impl AppShell {
    /// Subscribes `AppShell` reactively to Layer-1 `LiveComputerUseCoordinator::subscribe_stream_events()`
    /// so every live `StreamOpened`, `FrameUpdated`, `AgentCursorMoved`, `HumanCheckpointTriggered`,
    /// `TakeoverStateChanged`, and `StreamClosed` event automatically updates chat-bound floating
    /// software windows and System PiP pop-outs.
    pub fn ensure_cua_stream_event_subscription(&mut self, cx: &mut Context<Self>) {
        if self.cua_runtime.coordinator_subscription_started {
            return;
        }
        self.cua_runtime.coordinator_subscription_started = true;
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let coordinator = self.ensure_fabushi_harness().computer_use_coordinator();
        let mut rx = coordinator.subscribe_stream_events();
        let runtime = self.client.runtime().clone();
        let (tx_ui, mut rx_ui) =
            tokio::sync::mpsc::unbounded_channel::<ComputerWindowStreamEventDto>();
        runtime.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if tx_ui.send(ev).is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            while let Some(ev) = rx_ui.recv().await {
                let alive = weak
                    .update(app, |shell, cx| {
                        let chat_opt = ev.bound_chat_id;
                        shell.handle_incoming_cua_stream_event(ev, cx);
                        if let Some(cid) = chat_opt {
                            if let Some(traj) = shell
                                .ensure_fabushi_harness()
                                .computer_use_coordinator()
                                .list_chat_trajectories(cid)
                                .into_iter()
                                .next()
                            {
                                shell.cua_runtime.record_trajectory(cid, traj);
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Probes local app windows (excluding Fabushi itself so local floating windows never mirror
    /// recursively) and local sandbox runtimes (`lume`, `docker`, `podman`).
    pub fn refresh_cua_local_windows_and_sandboxes(&mut self, cx: &mut Context<Self>) {
        let my_pid = std::process::id();
        let windows = shared_remote_engine()
            .cua_runtime
            .list_windows(None)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| w.pid != my_pid)
            .collect::<Vec<_>>();
        self.cua_runtime.cached_local_windows = windows.clone();

        let runtimes = fabushi_harness::computer_use::LocalSandboxManager::probe_runtimes();
        let is_zh = self.active_lang_id().starts_with("zh");
        let summary = format!(
            "Lume: {} · Docker: {} · Podman: {}",
            if runtimes.lume.is_some() {
                tr_str(if is_zh { "zh" } else { "en" }, "可用", "Ready")
            } else {
                tr_str(if is_zh { "zh" } else { "en" }, "未安装", "Not installed")
            },
            if runtimes.docker.is_some() {
                tr_str(if is_zh { "zh" } else { "en" }, "可用", "Ready")
            } else {
                tr_str(if is_zh { "zh" } else { "en" }, "未安装", "Not installed")
            },
            if runtimes.podman.is_some() {
                tr_str(if is_zh { "zh" } else { "en" }, "可用", "Ready")
            } else {
                tr_str(if is_zh { "zh" } else { "en" }, "未安装", "Not installed")
            },
        );
        self.cua_runtime.cached_sandbox_summary = Some(summary.clone());

        if let Some(ref ov) = self.overlays.computer_overlay {
            ov.update(cx, |wb, wcx| {
                wb.available_local_windows = windows;
                wb.sandbox_runtimes_summary = Some(summary);
                wcx.notify();
            });
        }
        cx.notify();
    }

    /// Opens or focuses a chat-bound local single-window CUA floating stream (NEVER capturing
    /// Fabushi's own window PID to guarantee zero infinite-mirror recursion).
    pub fn open_floating_local_window_stream_in_chat(
        &mut self,
        chat_id: u64,
        pid: u32,
        window_id: u64,
        app_name: String,
        window_title: String,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let lang = self.active_lang_id().to_string();
        if pid == std::process::id() {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "已阻止捕获 Fabushi 自身窗口（防止无限镜面递归）",
                    "Blocked capturing Fabushi's own window to prevent mirror recursion",
                )
                .to_string(),
                2400,
                cx,
            );
            return None;
        }
        let stream_id = format!("local-win-{pid}-{window_id}");
        self.floating_tabs
            .clear_cua_stream_dismissed(chat_id, &stream_id);
        if let Some(existing_id) =
            self.floating_tabs
                .find_cua_window_id(chat_id, &stream_id, "local:desktop")
        {
            if let Some(fw) = self
                .floating_tabs
                .windows
                .iter_mut()
                .find(|w| w.id == existing_id)
            {
                fw.collapsed = false;
            }
            self.floating_tabs.bring_to_front(&existing_id);
            self.spawn_floating_cua_frame_loop(existing_id.clone(), cx);
            cx.notify();
            return Some(existing_id);
        }
        let state =
            FloatingComputerStreamState::new_local_window(pid, window_id, app_name, window_title);
        let win_id = self
            .floating_tabs
            .add_cua_window_bottom_right(chat_id, state);
        self.sync_floating_counts_to_sidebar(cx);
        self.spawn_floating_cua_frame_loop(win_id.clone(), cx);
        cx.notify();
        Some(win_id)
    }

    /// Applies a [`ComputerWindowStreamEventDto`] in `AppShell`, updating chat badges, syncing any
    /// active System PiP window, and starting the live frame pump when newly opened.
    pub fn handle_incoming_cua_stream_event(
        &mut self,
        ev: ComputerWindowStreamEventDto,
        cx: &mut Context<Self>,
    ) {
        let outcome = self.floating_tabs.apply_cua_stream_event(&ev);
        match outcome {
            CuaStreamEventOutcome::Opened {
                chat_id,
                window_id,
                ..
            } => {
                self.sync_floating_counts_to_sidebar(cx);
                self.spawn_floating_cua_frame_loop(window_id.clone(), cx);
                self.sync_cua_pip_window_state(&window_id, cx);
                if self.stage.read(cx).active_chat_id == Some(chat_id) {
                    cx.notify();
                }
            }
            CuaStreamEventOutcome::Updated {
                window_id,
                surfaced_checkpoint,
                chat_id,
                ..
            } => {
                self.sync_cua_pip_window_state(&window_id, cx);
                if surfaced_checkpoint {
                    let lang = self.active_lang_id().to_string();
                    self.show_chat_toast(
                        chat_id,
                        tr_str(
                            &lang,
                            "助手遇到人工检查点，已自动唤起实时软件窗口等待接管",
                            "Agent hit a human checkpoint — live software window surfaced for takeover",
                        )
                        .to_string(),
                        3200,
                        cx,
                    );
                }
                if self.stage.read(cx).active_chat_id == Some(chat_id) || surfaced_checkpoint {
                    cx.notify();
                }
            }
            CuaStreamEventOutcome::IgnoredNoChat
            | CuaStreamEventOutcome::SuppressedByUserDismiss { .. } => {}
        }
    }

    /// Switches a floating CUA window between `Watch` (default safe observation) and `Interactive`
    /// (pauses Agent lease via `control_lease` and forwards pointer/keyboard directly to target).
    pub fn set_floating_cua_interactive_mode(
        &mut self,
        window_id: &str,
        interactive: bool,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        let (chat_id, stream_id, node_id, target, prev_lease) = {
            let Some(fw) = self
                .floating_tabs
                .windows
                .iter()
                .find(|w| w.id == window_id)
            else {
                return;
            };
            let FloatingTabContent::ComputerWindowStream(ref s) = fw.content else {
                return;
            };
            (
                fw.bound_chat_id,
                s.stream_id.clone(),
                s.node_id.clone(),
                s.target.clone(),
                s.human_lease_session_id.clone(),
            )
        };

        if interactive {
            let lease_sid = prev_lease
                .unwrap_or_else(|| format!("cua-float-human-{}", uuid::Uuid::new_v4().simple()));
            let engine = shared_remote_engine();
            let _ = engine.hub.acquire_exclusive_lease(
                RemoteSessionDto {
                    session_id: lease_sid.clone(),
                    controller_kind: RemoteControllerKind::OwnDevice,
                    controller_name: "Fabushi Human Takeover".to_string(),
                    controller_platform: std::env::consts::OS.to_string(),
                    controller_id: format!("desktop-chat-{chat_id}"),
                    target_node_id: node_id.clone(),
                    target_device_id: self.client.device_id(),
                    mode: RemoteControlMode::Desktop,
                    ..Default::default()
                },
                true,
            );
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.human_lease_session_id = Some(lease_sid);
                s.controller = TakeoverController::User;
                if s.mode != WindowStreamMode::SystemPip {
                    s.mode = WindowStreamMode::Interactive;
                }
            }
            if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
                let _ = ws_tx.send(GuestdMediaClientCmd::Takeover);
            }
            self.ensure_fabushi_harness()
                .computer_use_coordinator()
                .emit_takeover_state_changed(
                    stream_id,
                    Some(chat_id),
                    node_id,
                    target,
                    TakeoverController::User,
                );
            self.floating_tabs.focused_cua_stream_window_id = Some(window_id.to_string());
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "已接管控制（助手已暂停），完成后可一键交还助手",
                    "Interactive takeover active (Agent paused) — click Hand Back when done",
                )
                .to_string(),
                2200,
                cx,
            );
        } else {
            if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
                let _ = ws_tx.send(GuestdMediaClientCmd::Handback);
            }
            if let Some(sid) = prev_lease {
                shared_remote_engine().hub.disconnect_session(&sid);
                shared_remote_engine().poll_kill_switch_events();
            }
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.human_lease_session_id = None;
                s.controller = TakeoverController::Agent;
                if s.mode == WindowStreamMode::Interactive {
                    s.mode = WindowStreamMode::Watch;
                }
                s.checkpoint_banner = None;
                if s.latest_frame.is_some() {
                    s.status = FloatingCuaConnectionStatus::Live;
                }
            }
            self.ensure_fabushi_harness()
                .computer_use_coordinator()
                .emit_takeover_state_changed(
                    stream_id,
                    Some(chat_id),
                    node_id,
                    target,
                    TakeoverController::Agent,
                );
            if self.floating_tabs.focused_cua_stream_window_id.as_deref() == Some(window_id) {
                self.floating_tabs.focused_cua_stream_window_id = None;
            }
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "已交还控制权给 Fabushi 助手",
                    "Control handed back to Fabushi Agent",
                )
                .to_string(),
                1800,
                cx,
            );
        }
        self.sync_cua_pip_window_state(window_id, cx);
        cx.notify();
    }

    /// Releases any active human takeover lease and cleans up PiP/frame resources when a floating
    /// CUA window is explicitly closed by the user.
    pub fn cleanup_closing_floating_cua_window(
        &mut self,
        window_id: &str,
        bound_chat_id: u64,
        mut state: FloatingComputerStreamState,
        cx: &mut Context<Self>,
    ) {
        self.floating_tabs
            .mark_cua_stream_dismissed(bound_chat_id, &state.stream_id);
        self.cua_runtime.bump_stream_generation(window_id);
        if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.remove(window_id) {
            let _ = ws_tx.send(GuestdMediaClientCmd::Close);
        }
        if self.floating_tabs.focused_cua_stream_window_id.as_deref() == Some(window_id) {
            self.floating_tabs.focused_cua_stream_window_id = None;
        }
        if let Some(sid) = state.human_lease_session_id.take() {
            shared_remote_engine().hub.disconnect_session(&sid);
            shared_remote_engine().poll_kill_switch_events();
        }
        replace_render_image_slot(&mut state.latest_frame, None);
        shared_remote_engine()
            .cua_runtime
            .window_streams()
            .close_session(&state.stream_id);
        self.close_cua_pip_window_for(window_id, cx);
    }

    /// Expands a chat-bound floating CUA window into the full `ComputerWorkbench` overlay.
    pub fn expand_floating_cua_to_workbench(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let Some(node_id) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .map(|s| s.node_id.clone())
        else {
            return;
        };
        let target_node = if node_id.trim().is_empty() || node_id.starts_with("local:") {
            self.computers
                .current_host_node_id
                .clone()
                .unwrap_or(node_id)
        } else {
            node_id
        };
        self.open_remote_workbench_for_node(target_node, cx);
    }

    /// Pops the specified chat-bound CUA floating window out into a borderless always-on-top GPUI
    /// System PiP window (`WindowKind::PopUp`), or closes it if already popped out.
    pub fn toggle_cua_system_pip_for_window(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if self.cua_runtime.pip_windows.contains_key(window_id) {
            self.close_cua_pip_window_for(window_id, cx);
            cx.notify();
            return;
        }
        let Some((bound_chat_id, shared_state)) = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    let is_zh = self.active_lang_id().starts_with("zh");
                    let pal = self.theme_state.palette;
                    return Some((
                        fw.bound_chat_id,
                        s.to_pip_shared_state(window_id, fw.bound_chat_id, is_zh, pal),
                    ));
                }
            }
            None
        }) else {
            return;
        };

        let shared = Arc::new(RwLock::new(shared_state));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CuaPipAction>();
        match open_cua_pip_window(Arc::clone(&shared), tx, cx) {
            Ok(handle) => {
                self.cua_runtime.pip_windows.insert(
                    window_id.to_string(),
                    ActiveCuaPipHandle {
                        window_handle: handle,
                        shared,
                    },
                );
                if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                    s.pip_open = true;
                    s.mode = WindowStreamMode::SystemPip;
                }
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    while let Some(action) = rx.recv().await {
                        let keep_going = weak
                            .update(app, |shell, cx| {
                                shell.handle_cua_pip_action(action, cx)
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                })
                .detach();
                cx.notify();
            }
            Err(err) => {
                self.show_chat_toast(bound_chat_id, err, 2600, cx);
            }
        }
    }

    fn handle_cua_pip_action(&mut self, action: CuaPipAction, cx: &mut Context<Self>) -> bool {
        match action {
            CuaPipAction::OpenChat { chat_id, window_id } => {
                self.active_panel = crate::views::shell::ActiveWorkspacePanel::Chats;
                self.sidebar.update(cx, |sb, scx| {
                    sb.select_dialog_from_user(chat_id);
                    scx.notify();
                });
                if let Some(fw) = self
                    .floating_tabs
                    .windows
                    .iter_mut()
                    .find(|w| w.id == window_id)
                {
                    fw.collapsed = false;
                }
                self.floating_tabs.bring_to_front(&window_id);
                cx.activate(true);
                cx.notify();
                true
            }
            CuaPipAction::SetInteractive {
                window_id,
                interactive,
            } => {
                self.set_floating_cua_interactive_mode(&window_id, interactive, cx);
                true
            }
            CuaPipAction::HandBackToAgent { window_id } => {
                self.set_floating_cua_interactive_mode(&window_id, false, cx);
                true
            }
            CuaPipAction::PointerEvent {
                window_id,
                action,
                button,
                nx,
                ny,
                dx,
                dy,
                modifiers,
            } => {
                self.dispatch_floating_cua_pointer_event(
                    &window_id, action, button, nx, ny, dx, dy, modifiers, cx,
                );
                true
            }
            CuaPipAction::KeyEvent {
                window_id,
                action,
                key,
                text,
                modifiers,
            } => {
                self.dispatch_floating_cua_key_event(&window_id, action, key, text, modifiers, cx);
                true
            }
            CuaPipAction::Close { window_id } => {
                self.cua_runtime.pip_windows.remove(&window_id);
                if let Some(s) = self.floating_tabs.cua_stream_state_mut(&window_id) {
                    s.pip_open = false;
                    if s.mode == WindowStreamMode::SystemPip {
                        s.mode = if s.controller == TakeoverController::User {
                            WindowStreamMode::Interactive
                        } else {
                            WindowStreamMode::Watch
                        };
                    }
                }
                cx.notify();
                false
            }
        }
    }

    pub fn close_cua_pip_window_for(&mut self, window_id: &str, cx: &mut Context<Self>) {
        if let Some(handle) = self.cua_runtime.pip_windows.remove(window_id) {
            let _ = handle.window_handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.pip_open = false;
            if s.mode == WindowStreamMode::SystemPip {
                s.mode = if s.controller == TakeoverController::User {
                    WindowStreamMode::Interactive
                } else {
                    WindowStreamMode::Watch
                };
            }
        }
    }

    pub fn sync_cua_pip_window_state(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let Some(handle) = self.cua_runtime.pip_windows.get(window_id) else {
            return;
        };
        let next_opt = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    let is_zh = self.active_lang_id().starts_with("zh");
                    return Some(s.to_pip_shared_state(
                        window_id,
                        fw.bound_chat_id,
                        is_zh,
                        self.theme_state.palette,
                    ));
                }
            }
            None
        });
        if let Some(next) = next_opt {
            *handle.shared.write() = next;
            let _ = handle.window_handle.update(cx, |_, _, view_cx| {
                view_cx.notify();
            });
        }
    }

    /// Forwards an interactive pointer event from a floating CUA window (or System PiP) to the
    /// target window/sandbox/node.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_floating_cua_pointer_event(
        &mut self,
        window_id: &str,
        action: String,
        button: Option<String>,
        nx: f32,
        ny: f32,
        dx: Option<f32>,
        dy: Option<f32>,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let mapped_action = match (action.as_str(), button.as_deref()) {
            ("down", Some("right")) => "right_click",
            ("down", Some("middle")) => "middle_click",
            ("down", _) => "click",
            ("scroll", _) => "scroll",
            ("move", _) => "move",
            _ => return,
        };
        if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
            let _ = ws_tx.send(GuestdMediaClientCmd::Pointer {
                action: mapped_action.to_string(),
                nx: nx.clamp(0.0, 1.0),
                ny: ny.clamp(0.0, 1.0),
                scroll_x: dx.map(|v| v.round() as i32),
                scroll_y: dy.map(|v| v.round() as i32),
            });
            return;
        }
        let Some((node_id, target, fw_w, fw_h)) =
            self.floating_tabs.cua_stream_state(window_id).map(|s| {
                (
                    s.node_id.clone(),
                    s.target.clone(),
                    s.frame_width.max(1) as f32,
                    s.frame_height.max(1) as f32,
                )
            })
        else {
            return;
        };
        let x = (nx.clamp(0.0, 1.0) * fw_w).round() as i32;
        let y = (ny.clamp(0.0, 1.0) * fw_h).round() as i32;
        let op = RemoteComputerOp::TargetedAction {
            session_id: Some(format!("human-float-{window_id}")),
            target: target.to_action_target(),
            delivery: InputDeliveryMode::Auto,
            action: mapped_action.to_string(),
            element_token: None,
            x: Some(x),
            y: Some(y),
            end_x: None,
            end_y: None,
            scroll_x: dx.map(|v| v.round() as i32),
            scroll_y: dy.map(|v| v.round() as i32),
            text: None,
            key: None,
            modifiers,
            expected_frame_id: None,
        };
        let runtime = self.client.runtime().clone();
        let cmd_id = format!("cua-float-ptr-{}", uuid::Uuid::new_v4().simple());
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = runtime
                .spawn(async move {
                    let _ = execute_desktop_local_ai_op(
                        &node_id,
                        &cmd_id,
                        "Fabushi Human Takeover",
                        &op,
                    )
                    .await;
                })
                .await;
        })
        .detach();
    }

    /// Forwards an interactive keyboard/text event from a focused floating CUA window (or System PiP).
    pub fn dispatch_floating_cua_key_event(
        &mut self,
        window_id: &str,
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let mapped_action = if text.is_some() {
            "type".to_string()
        } else if !modifiers.is_empty() {
            "hotkey".to_string()
        } else if action == "press" {
            "key".to_string()
        } else {
            action
        };
        if let Some(ws_tx) = self.cua_runtime.guestd_ws_senders.get(window_id) {
            let _ = ws_tx.send(GuestdMediaClientCmd::Keyboard {
                action: mapped_action,
                key,
                text,
                modifiers,
            });
            return;
        }
        let Some((node_id, target)) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .map(|s| (s.node_id.clone(), s.target.clone()))
        else {
            return;
        };
        let op = RemoteComputerOp::TargetedAction {
            session_id: Some(format!("human-float-{window_id}")),
            target: target.to_action_target(),
            delivery: InputDeliveryMode::Auto,
            action: mapped_action,
            element_token: None,
            x: None,
            y: None,
            end_x: None,
            end_y: None,
            scroll_x: None,
            scroll_y: None,
            text,
            key,
            modifiers,
            expected_frame_id: None,
        };
        let runtime = self.client.runtime().clone();
        let cmd_id = format!("cua-float-key-{}", uuid::Uuid::new_v4().simple());
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
            let _ = runtime
                .spawn(async move {
                    let _ = execute_desktop_local_ai_op(
                        &node_id,
                        &cmd_id,
                        "Fabushi Human Takeover",
                        &op,
                    )
                    .await;
                })
                .await;
        })
        .detach();
    }

    /// Opens the Consented Teleport checklist modal when the user drops files onto a sandbox
    /// floating window or clicks "Teleport" in the sandbox floating window toolbar.
    ///
    /// Every manifest item ALWAYS starts unchecked (`default_selected = false`).
    pub fn open_cua_teleport_modal_for_paths(
        &mut self,
        window_id: &str,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some((bound_chat_id, target_sandbox_id, source_app)) =
            self.floating_tabs.windows.iter().find_map(|fw| {
                if fw.id == window_id {
                    if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                        let sbx = s
                            .source
                            .sandbox_id()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| s.node_id.clone());
                        return Some((fw.bound_chat_id, sbx, s.display_title(false)));
                    }
                }
                None
            })
        else {
            return;
        };
        let local_manifest = PendingCuaTeleportModal::build_manifest_from_local_paths(
            source_app.clone(),
            target_sandbox_id.clone(),
            &paths,
        );
        let proposal_req = fabushi_harness::computer_use::TeleportManifestProposalRequest {
            source_app,
            target_sandbox_id,
            candidates: local_manifest
                .items
                .iter()
                .map(|it| fabushi_harness::computer_use::TeleportCandidateInput {
                    kind: it.kind,
                    label: it.label.clone(),
                    path_hint: it.path_hint.clone(),
                    size_bytes: Some(it.size_bytes),
                    sensitive_hint: it.is_sensitive(),
                })
                .collect(),
        };
        let manifest = self
            .ensure_fabushi_harness()
            .computer_use_coordinator()
            .prepare_teleport_manifest(proposal_req)
            .unwrap_or(local_manifest);
        self.cua_runtime.pending_teleport_modal = Some(PendingCuaTeleportModal::from_manifest(
            bound_chat_id,
            window_id.to_string(),
            manifest,
            paths,
        ));
        cx.notify();
    }

    /// Confirms the active Consented Teleport modal, computes the SHA-256 digest over the
    /// explicitly selected payload, validates sensitive-item acknowledgements, and dispatches
    /// the verified transfer via Layer-1 `LiveComputerUseCoordinator` (`ApprovalLedger::grant_once`
    /// single-use consumption + per-sandbox Bearer auth) or direct loopback `fabushi-guestd`.
    pub fn confirm_cua_teleport_modal(&mut self, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let Some(modal) = self.cua_runtime.pending_teleport_modal.as_mut() else {
            return;
        };
        if !modal.can_confirm() {
            modal.error = Some(
                tr_str(
                    &lang,
                    "请先勾选要传输的项目，并对所有敏感项目勾选风险确认",
                    "Select at least one item and explicitly acknowledge every selected sensitive item",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let payload_bytes = match modal.build_selected_payload_bytes() {
            Ok(b) => b,
            Err(err) => {
                modal.error = Some(err);
                cx.notify();
                return;
            }
        };
        let local_approval = match modal.build_approval_dto(&payload_bytes) {
            Ok(a) => a,
            Err(err) => {
                modal.error = Some(err);
                cx.notify();
                return;
            }
        };
        let manifest = modal.manifest.clone();
        let bound_chat_id = modal.bound_chat_id;
        let window_id = modal.floating_window_id.clone();
        let guestd_endpoint = self
            .floating_tabs
            .cua_stream_state(&window_id)
            .and_then(|s| s.guestd_endpoint_loopback.clone());

        modal.in_flight = true;
        modal.error = None;
        cx.notify();

        let coordinator = self.ensure_fabushi_harness().computer_use_coordinator();
        let session_id = format!("desktop-chat-{bound_chat_id}");
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let result = runtime
                .spawn(async move {
                    let has_coord_manifest = coordinator
                        .teleport_coordinator()
                        .get_pending_manifest(&manifest.manifest_id)
                        .is_some();
                    let has_coord_binding = coordinator
                        .sandbox_manager()
                        .guest_binding_info(&manifest.target_sandbox_id)
                        .is_some();
                    if has_coord_manifest && has_coord_binding {
                        match coordinator.mint_teleport_host_approval(
                            &session_id,
                            &manifest.manifest_id,
                            local_approval.approved_item_ids.clone(),
                            local_approval.acknowledged_sensitive_ids.clone(),
                            &payload_bytes,
                        ) {
                            Ok(host_approval) => {
                                return match coordinator
                                    .execute_teleport(&session_id, &host_approval, &payload_bytes)
                                    .await
                                {
                                    Ok(dto) => dto,
                                    Err(err) => TeleportTransferResultDto {
                                        manifest_id: manifest.manifest_id,
                                        status: TeleportTransferStatus::Failed,
                                        imported_count: 0,
                                        sha256_verified: false,
                                        destination_hint: String::new(),
                                        error: Some(err.to_string()),
                                    },
                                };
                            }
                            Err(err) => {
                                return TeleportTransferResultDto {
                                    manifest_id: manifest.manifest_id,
                                    status: TeleportTransferStatus::Rejected,
                                    imported_count: 0,
                                    sha256_verified: false,
                                    destination_hint: String::new(),
                                    error: Some(err.to_string()),
                                };
                            }
                        }
                    }

                    let Some(endpoint) = guestd_endpoint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return TeleportTransferResultDto {
                            manifest_id: manifest.manifest_id,
                            status: TeleportTransferStatus::Rejected,
                            imported_count: 0,
                            sha256_verified: false,
                            destination_hint: String::new(),
                            error: Some(
                                "Target sandbox does not have an active loopback fabushi-guestd endpoint"
                                    .to_string(),
                            ),
                        };
                    };
                    let tok_env = std::env::var("FABUSHI_GUESTD_TOKEN").ok();
                    match guestd_import_teleport(
                        endpoint,
                        tok_env.as_deref(),
                        &manifest,
                        &local_approval,
                        &payload_bytes,
                    )
                    .await
                    {
                        Ok(dto) => dto,
                        Err(e) => TeleportTransferResultDto {
                            manifest_id: manifest.manifest_id,
                            status: TeleportTransferStatus::Failed,
                            imported_count: 0,
                            sha256_verified: false,
                            destination_hint: String::new(),
                            error: Some(e),
                        },
                    }
                })
                .await
                .unwrap_or_else(|e| TeleportTransferResultDto {
                    manifest_id: String::new(),
                    status: TeleportTransferStatus::Failed,
                    imported_count: 0,
                    sha256_verified: false,
                    destination_hint: String::new(),
                    error: Some(format!("Teleport task failed: {e}")),
                });

            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                let ok = result.status == TeleportTransferStatus::Completed && result.sha256_verified;
                if let Some(m) = shell.cua_runtime.pending_teleport_modal.as_mut() {
                    m.in_flight = false;
                    m.error = result.error.clone();
                    m.transfer_result = Some(result.clone());
                }
                if ok {
                    let msg = if lang.starts_with("zh") {
                        format!(
                            "Teleport 传输完成（{} 项，SHA-256 校验通过）",
                            result.imported_count
                        )
                    } else {
                        format!(
                            "Teleport complete ({} items, SHA-256 verified)",
                            result.imported_count
                        )
                    };
                    shell.show_chat_toast(bound_chat_id, msg, 2600, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Spawns a bounded live frame stream pump for a chat-bound CUA floating window:
    /// - Local windows use `FabushiCuaRuntime::window_streams()` (`WindowStreamHub`) single-window
    ///   capture with zero-base64 direct `RenderImage` decoding (NEVER full desktop mirror!).
    /// - Sandbox/remote windows with a `WindowStreamTicketDto` or loopback `fabushi-guestd`
    ///   endpoint connect over ticketed WebSocket `/media` (`spawn_guestd_media_ws_stream`).
    pub fn spawn_floating_cua_frame_loop(&mut self, window_id: String, cx: &mut Context<Self>) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let my_gen = self.cua_runtime.bump_stream_generation(&window_id);
        let runtime = self.client.runtime().clone();

        let init_info = self.floating_tabs.windows.iter().find_map(|fw| {
            if fw.id == window_id {
                if let FloatingTabContent::ComputerWindowStream(ref s) = fw.content {
                    return Some((
                        fw.bound_chat_id,
                        s.source.clone(),
                        s.target.clone(),
                        s.stream_id.clone(),
                        s.media_ticket.clone(),
                        s.guestd_endpoint_loopback.clone(),
                    ));
                }
            }
            None
        });
        let Some((bound_chat_id, source, target, stream_id, ticket_opt, guestd_endpoint_opt)) =
            init_info
        else {
            return;
        };

        // Branch 1: Local single-window live stream backed directly by `WindowStreamHub` (zero base64).
        if let FloatingCuaSourceKind::LocalWindow {
            pid,
            window_id: wid,
            app_name,
            window_title,
        } = source
        {
            if pid == std::process::id() {
                return;
            }
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let mut cfg = fabushi_remote_engine::capture::window_stream::WindowStreamConfig::for_window(
                    pid,
                    wid,
                    app_name,
                    window_title,
                );
                cfg.codec = fabushi_remote_engine::capture::window_stream::WindowStreamCodec::Bgra8;
                cfg.max_fps = 15;
                cfg.max_dimension = 1280;
                let hub = shared_remote_engine().cua_runtime.window_streams();
                let session_res = hub.open_session_with_id(stream_id.clone(), cfg);
                let session = match session_res {
                    Ok(s) => s,
                    Err(err) => {
                        let msg = err.to_string();
                        let _ = weak.update(app, |shell, cx| {
                            if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                                let low = msg.to_ascii_lowercase();
                                st.status = if low.contains("permission")
                                    || low.contains("screen_recording")
                                    || low.contains("-3801")
                                {
                                    FloatingCuaConnectionStatus::PermissionRequired(msg)
                                } else {
                                    FloatingCuaConnectionStatus::Unavailable(msg)
                                };
                            }
                            shell.sync_cua_pip_window_state(&window_id, cx);
                            cx.notify();
                        });
                        return;
                    }
                };
                let mut rx = session.subscribe_latest();
                let pump_session = Arc::clone(&session);
                let _pump_handle = runtime.spawn(async move {
                    let _ = pump_session.spawn_background_pump().await;
                });

                loop {
                    let changed = runtime
                        .spawn({
                            let mut rx_wait = rx.clone();
                            async move {
                                let res = tokio::time::timeout(
                                    Duration::from_millis(600),
                                    rx_wait.changed(),
                                )
                                .await;
                                let frame = rx_wait.borrow().clone();
                                (res, frame, rx_wait)
                            }
                        })
                        .await;
                    let Ok((wait_res, frame_opt, next_rx)) = changed else {
                        break;
                    };
                    rx = next_rx;

                    let keep = weak
                        .update(app, |shell, cx| {
                            if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                                return false;
                            }
                            let cursors = shared_remote_engine().cua_runtime.list_presence();
                            let latest_traj = shared_remote_engine()
                                .cua_runtime
                                .list_trajectories()
                                .into_iter()
                                .last();
                            if let Some(ref t) = latest_traj {
                                shell.cua_runtime.record_trajectory(bound_chat_id, t.clone());
                            }
                            if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                                st.agent_cursors = cursors;
                                if let Some(t) = latest_traj {
                                    st.set_trajectory(t);
                                }
                                if let Some(frame) = frame_opt {
                                    let img_opt = if frame.codec.eq_ignore_ascii_case("bgra8") {
                                        raw_bgra8_to_render_image(
                                            frame.width,
                                            frame.height,
                                            &frame.data,
                                        )
                                        .map(|img| (img, frame.width, frame.height))
                                    } else {
                                        decode_encoded_bytes_to_render_image(&frame.data)
                                    };
                                    if let Some((img, w, h)) = img_opt {
                                        replace_render_image_slot(&mut st.latest_frame, Some(img));
                                        st.frame_width = w;
                                        st.frame_height = h;
                                        st.frame_seq = frame.seq;
                                        st.last_frame_ms = frame.timestamp_ms;
                                        if !matches!(
                                            st.status,
                                            FloatingCuaConnectionStatus::HumanCheckpoint { .. }
                                        ) {
                                            st.status = FloatingCuaConnectionStatus::Live;
                                        }
                                    }
                                    if !frame.cursor_overlay.is_empty() {
                                        st.agent_cursors = frame.cursor_overlay.clone();
                                    }
                                }
                            } else {
                                return false;
                            }
                            shell.sync_cua_pip_window_state(&window_id, cx);
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep || matches!(wait_res, Ok(Err(_))) {
                        break;
                    }
                }
                hub.close_session(&stream_id);
            })
            .detach();
            return;
        }

        // Branch 2: Ticketed `fabushi-guestd` sandbox/VM WebSocket `/media` live stream.
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let resolved_ticket = if let Some(t) = ticket_opt {
                Ok(t)
            } else if let Some(ref endpoint) = guestd_endpoint_opt {
                let ep = endpoint.clone();
                let target_req = target.clone();
                runtime
                    .spawn(async move {
                        let tok_env = std::env::var("FABUSHI_GUESTD_TOKEN").ok();
                        guestd_open_window_stream(
                            &ep,
                            tok_env.as_deref(),
                            &OpenWindowStreamRequest {
                                target: target_req,
                                preferred_codecs: Some(vec![
                                    "jpeg".to_string(),
                                    "png".to_string(),
                                ]),
                                max_fps: Some(15),
                                max_dimension: Some(1280),
                                interactive: true,
                                ttl_seconds: Some(300),
                                bound_chat_id: Some(bound_chat_id),
                            },
                        )
                        .await
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("open stream task failed: {e}")))
            } else {
                return;
            };

            let ticket = match resolved_ticket {
                Ok(t) => t,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return;
                        }
                        if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                            st.status = FloatingCuaConnectionStatus::Unavailable(err);
                        }
                        shell.sync_cua_pip_window_state(&window_id, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let ws_res = runtime
                .spawn(async move { spawn_guestd_media_ws_stream(&ticket).await })
                .await
                .unwrap_or_else(|e| Err(format!("guestd ws spawn failed: {e}")));
            let (cmd_tx, mut ev_rx) = match ws_res {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return;
                        }
                        if let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) {
                            st.status = FloatingCuaConnectionStatus::Unavailable(err);
                        }
                        shell.sync_cua_pip_window_state(&window_id, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let registered = weak
                .update(app, |shell, _| {
                    if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                        return false;
                    }
                    shell
                        .cua_runtime
                        .guestd_ws_senders
                        .insert(window_id.clone(), cmd_tx);
                    true
                })
                .unwrap_or(false);
            if !registered {
                return;
            }

            while let Some(ev) = ev_rx.recv().await {
                let keep = weak
                    .update(app, |shell, cx| {
                        if shell.cua_runtime.current_stream_generation(&window_id) != my_gen {
                            return false;
                        }
                        let Some(st) = shell.floating_tabs.cua_stream_state_mut(&window_id) else {
                            return false;
                        };
                        match ev {
                            GuestdMediaEvent::Frame(frame) => {
                                st.apply_stream_frame(&frame);
                            }
                            GuestdMediaEvent::Presence(cursors) => {
                                st.agent_cursors = cursors;
                            }
                            GuestdMediaEvent::TakeoverState(ctrl) => {
                                st.controller = ctrl;
                            }
                            GuestdMediaEvent::Error { code, message } => {
                                st.last_error = Some(format!("{code}: {message}"));
                            }
                            GuestdMediaEvent::Closed(reason) => {
                                st.status = FloatingCuaConnectionStatus::Closed(reason);
                                shell.cua_runtime.guestd_ws_senders.remove(&window_id);
                                shell.sync_cua_pip_window_state(&window_id, cx);
                                cx.notify();
                                return false;
                            }
                        }
                        shell.sync_cua_pip_window_state(&window_id, cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Triggers optional local `ffmpeg` video export for the trajectory attached to `window_id`
    /// when `ffmpeg` is genuinely available on the host (shell-free invocation, honest fallback).
    pub fn export_floating_cua_trajectory_video(&mut self, window_id: &str, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let Some(traj) = self
            .floating_tabs
            .cua_stream_state(window_id)
            .and_then(|s| s.trajectory.clone())
        else {
            return;
        };
        let ffmpeg_probe = fabushi_remote_engine::trajectory::probe_ffmpeg_availability();
        if !traj.ffmpeg_render_available || !ffmpeg_probe.available {
            if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
                s.ffmpeg_export_status = Some(
                    ffmpeg_probe.limitation.unwrap_or_else(|| {
                        tr_str(
                            &lang,
                            "本机未检测到 ffmpeg，无法导出视频（支持 JSON 轨迹回放）",
                            "Local ffmpeg not found — video export unavailable (step replay works natively)",
                        )
                        .to_string()
                    }),
                );
            }
            cx.notify();
            return;
        }
        if let Some(s) = self.floating_tabs.cua_stream_state_mut(window_id) {
            s.ffmpeg_export_status = Some(
                tr_str(
                    &lang,
                    "正在使用本地 ffmpeg 渲染回放视频...",
                    "Rendering replay video with local ffmpeg...",
                )
                .to_string(),
            );
        }
        cx.notify();

        let wid = window_id.to_string();
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let export_res = runtime
                .spawn(async move { export_trajectory_frames_with_local_ffmpeg(&traj).await })
                .await
                .unwrap_or_else(|e| Err(format!("ffmpeg export task failed: {e}")));
            let _ = weak.update(app, |shell, cx| {
                let lang = shell.active_lang_id().to_string();
                if let Some(s) = shell.floating_tabs.cua_stream_state_mut(&wid) {
                    s.ffmpeg_export_status = Some(match export_res {
                        Ok(path) => {
                            if lang.starts_with("zh") {
                                format!("已导出视频：{}", path.display())
                            } else {
                                format!("Exported video: {}", path.display())
                            }
                        }
                        Err(err) => err,
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Launches a local Lume VM or Docker Sandbox via `fabushi_harness::computer_use::LocalSandboxManager`
    /// and opens its live floating software window in `chat_id` (or reports honest unavailability
    /// if the runtime binary is not installed).
    pub fn quick_launch_local_sandbox_in_chat(
        &mut self,
        chat_id: u64,
        runtime_kind_raw: &str,
        cx: &mut Context<Self>,
    ) {
        self.ensure_cua_stream_event_subscription(cx);
        let lang = self.active_lang_id().to_string();
        let want_lume = runtime_kind_raw.eq_ignore_ascii_case("lume");
        let coordinator = self.ensure_fabushi_harness().computer_use_coordinator();

        // 1. If a matching sandbox already has a live loopback `fabushi-guestd` binding, attach it!
        if let Some(existing) = coordinator
            .sandbox_manager()
            .list_guest_bindings()
            .into_iter()
            .find(|b| {
                let is_lume = matches!(
                    b.runtime,
                    fabushi_harness::computer_use::SandboxRuntimeKind::LumeMacOs
                        | fabushi_harness::computer_use::SandboxRuntimeKind::LumeLinux
                );
                is_lume == want_lume
            })
        {
            let sbx_id = existing.sandbox_id.clone();
            let coord = Arc::clone(&coordinator);
            let runtime = self.client.runtime().clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = runtime
                    .spawn(async move {
                        coord
                            .attach_sandbox_stream(
                                &sbx_id,
                                StreamTargetKind::Desktop { display_id: None },
                                Some(chat_id),
                                None,
                            )
                            .await
                    })
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    let lang = shell.active_lang_id().to_string();
                    match res {
                        Ok(Ok(att)) => {
                            let label = format!("{} ({})", att.runtime_kind, att.sandbox_id);
                            let state = FloatingComputerStreamState::new_sandbox(att, label);
                            let wid = shell
                                .floating_tabs
                                .add_cua_window_bottom_right(chat_id, state);
                            shell.sync_floating_counts_to_sidebar(cx);
                            shell.spawn_floating_cua_frame_loop(wid, cx);
                            cx.notify();
                        }
                        Ok(Err(err)) => {
                            shell.show_chat_toast(
                                chat_id,
                                format!(
                                    "{}: {err}",
                                    tr_str(&lang, "附着沙盒流失败", "Failed to attach sandbox stream")
                                ),
                                2800,
                                cx,
                            );
                        }
                        Err(e) => {
                            shell.show_chat_toast(
                                chat_id,
                                format!("Sandbox stream attach task error: {e}"),
                                2800,
                                cx,
                            );
                        }
                    }
                });
            })
            .detach();
            return;
        }

        // 2. Otherwise probe host sandbox runtimes honestly before opening a sandbox stream slot.
        let runtimes = fabushi_harness::computer_use::LocalSandboxManager::probe_runtimes();
        if want_lume && runtimes.lume.is_none() {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "未检测到本地 Lume CLI（macOS Apple Silicon 虚拟机引擎），请先安装 lume",
                    "Local `lume` binary not detected on PATH — install Lume to launch macOS/Linux VMs",
                )
                .to_string(),
                3000,
                cx,
            );
            return;
        }
        if !want_lume && runtimes.docker.is_none() && runtimes.podman.is_none() {
            self.show_chat_toast(
                chat_id,
                tr_str(
                    &lang,
                    "未检测到本地 Docker 或 Podman 引擎，无法启动容器沙盒",
                    "Local `docker` or `podman` runtime not detected on PATH",
                )
                .to_string(),
                3000,
                cx,
            );
            return;
        }
        let label = if want_lume {
            "Lume VM Sandbox"
        } else {
            "Docker Sandbox"
        };
        let sandbox_id = format!(
            "{}-{}",
            if want_lume { "lume" } else { "docker" },
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let attachment = SandboxStreamAttachmentDto {
            sandbox_id: sandbox_id.clone(),
            runtime_kind: if want_lume {
                "lume_macos".to_string()
            } else {
                "docker_container".to_string()
            },
            guestd_endpoint_loopback: "http://127.0.0.1:3211".to_string(),
            media_ticket: None,
            capabilities: None,
        };
        let state = FloatingComputerStreamState::new_sandbox(attachment, label);
        let win_id = self
            .floating_tabs
            .add_cua_window_bottom_right(chat_id, state);
        self.sync_floating_counts_to_sidebar(cx);
        self.show_chat_toast(
            chat_id,
            if lang.starts_with("zh") {
                format!("已在当前对话创建 {label} 悬浮窗（{sandbox_id}）")
            } else {
                format!("Opened {label} floating window ({sandbox_id}) in this chat")
            },
            2400,
            cx,
        );
        self.spawn_floating_cua_frame_loop(win_id, cx);
        cx.notify();
    }
}

/// Shell-free local `ffmpeg` trajectory video renderer delegating concat manifest and argv
/// construction (including action zoom & idle fast-forward) to `fabushi_remote_engine::trajectory`.
async fn export_trajectory_frames_with_local_ffmpeg(
    traj: &CuaTrajectoryDto,
) -> Result<PathBuf, String> {
    use fabushi_remote_engine::trajectory::{
        FfmpegRenderOptions, build_ffmpeg_concat_manifest, build_ffmpeg_trajectory_args,
        probe_ffmpeg_availability,
    };

    let avail = probe_ffmpeg_availability();
    let Some(ffmpeg_bin) = avail.binary_path else {
        return Err(avail
            .limitation
            .unwrap_or_else(|| "ffmpeg binary not found on PATH".to_string()));
    };
    let temp_dir = std::env::temp_dir().join(format!(
        "fabushi-traj-export-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to create export staging dir: {e}"))?;

    let mut frame_entries: Vec<(PathBuf, u64)> = Vec::new();
    for step in &traj.steps {
        let step_dur_ms = step.duration_ms.clamp(250, 4000);
        for raw_opt in [&step.before_frame_b64, &step.after_frame_b64] {
            let Some(raw) = raw_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let b64 = raw
                .strip_prefix("data:image/")
                .and_then(|rest| rest.split_once(',').map(|(_, b)| b))
                .unwrap_or(raw);
            if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64)
            {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let frame_idx = frame_entries.len() + 1;
                    let frame_path = temp_dir.join(format!("frame_{frame_idx:04}.png"));
                    if img.save_with_format(&frame_path, image::ImageFormat::Png).is_ok() {
                        frame_entries.push((frame_path, step_dur_ms));
                    }
                }
            }
        }
    }
    if frame_entries.is_empty() {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return Err("No screenshot frames recorded in this trajectory".to_string());
    }

    let opts = FfmpegRenderOptions::default();
    let concat_manifest = build_ffmpeg_concat_manifest(&frame_entries, &opts)
        .map_err(|e| format!("Failed to build ffmpeg concat manifest: {e}"))?;
    let manifest_path = temp_dir.join("concat.ffconcat");
    std::fs::write(&manifest_path, concat_manifest)
        .map_err(|e| format!("Failed to write ffmpeg concat manifest: {e}"))?;

    let out_dir = gpui_telegram_core::shell_env::user_home_dir()
        .map(|h| h.join(".fabushi").join("exports"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&out_dir);
    let safe_id: String = traj
        .trajectory_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let out_path = out_dir.join(format!(
        "fabushi-trajectory-{}.mp4",
        if safe_id.is_empty() { "replay" } else { &safe_id }
    ));

    let argv = build_ffmpeg_trajectory_args(&manifest_path, &out_path, &traj.steps, &opts)
        .map_err(|e| format!("Failed to build shell-free ffmpeg args: {e}"))?;
    let status = tokio::process::Command::new(&ffmpeg_bin)
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .await;
    let _ = std::fs::remove_dir_all(&temp_dir);

    match status {
        Ok(out) if out.status.success() => Ok(out_path),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!("ffmpeg failed: {}", err.trim()))
        }
        Err(e) => Err(format!("Failed to execute local ffmpeg: {e}")),
    }
}
