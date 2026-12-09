//! Full-bleed Parsec / Apple Screen Sharing grade Active Remote Desktop Viewer,
//! Interactive Multi-Tab Terminal host, and Remote File Browser / Transfer workspace.

#[path = "remote_viewer/mod.rs"]
pub mod remote_viewer;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::remote_control_contracts::{
    ColorSubsampling, DisplayInfoDto, FileConflictPolicy, FileTransferStatus,
    FileTransferTaskDto, PowerActionKind, RemoteStreamFrameDto, RemoteStreamSettingsDto,
    StreamCodec, StreamQuality,
};
use gpui_telegram_proto::{
    AgentCursorPresenceDto, ComputerNodeDto, ComputerNodeKind, ComputerRunPolicy,
    HostCapabilitiesDto, TailnetPeerLiveState,
};

use crate::components::macos_permission_modal::{
    render_gemini_permission_modal, render_remote_host_permission_modal,
};
use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    ScreenPermissionState, cached_permissions_snapshot, permissions_snapshot_generation,
    request_permissions_refresh,
};
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::remote_terminal_view::{RemoteTerminalAction, RemoteTerminalView};
use serde::{Deserialize, Serialize};

pub use self::remote_viewer::geometry::{
    DisplayMappingSpec, NormalizedPointerCoords, RenderedImageRect, ViewportFitMode,
    compute_rendered_image_rect, map_viewport_point_to_remote, parse_resolution_dims,
};
pub use self::remote_viewer::input_codec::{
    gpui_modifiers_to_vec, is_disconnect_chord, is_special_remote_key, is_valid_unicast_wol_mac,
    normalize_remote_key_name, pointer_button_str,
};
pub use self::remote_viewer::telemetry::{
    MeasuredStreamTelemetry, StreamConnectionState, capture_params_for_quality, format_bytes,
    format_codec_label, format_os_badge, format_power_action_label, format_transfer_progress,
    format_transfer_status,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDeviceSpec {
    pub name: String,
    pub ip_address: String,
    pub os_name: String,
    pub resolution: String,
    pub latency_ms: u32,
    pub fps: u32,
    pub is_tunnel_encrypted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkbenchTab {
    #[default]
    DesktopScreen,
    RemoteTerminal,
    RemoteFiles,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLogEntry {
    pub command: String,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub cwd: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseControlMode {
    #[default]
    Absolute,
    GameRelative,
    CursorLock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchHudPopover {
    Quality,
    Displays,
    Hotkeys,
    Audio,
    InputClip,
    Power,
    Telemetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchHotkeyPreset {
    CtrlAltDel,
    AppSwitcher,
    SpotlightOrStart,
    LockScreen,
    Copy,
    Paste,
    CloseWindow,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkbenchCommand {
    RefreshScreen,
    SendGuiClick {
        x: i32,
        y: i32,
    },
    SendGuiText {
        text: String,
    },
    SendPointerEvent {
        action: String,
        button: Option<String>,
        nx: f32,
        ny: f32,
        display_id: u32,
        dx: Option<f32>,
        dy: Option<f32>,
        modifiers: Vec<String>,
    },
    SendKeyEvent {
        action: String,
        key: Option<String>,
        text: Option<String>,
        modifiers: Vec<String>,
        macos_remap: bool,
    },
    SyncClipboard {
        op: String,
        text: Option<String>,
    },
    RunShell {
        command: String,
        cwd: Option<String>,
    },
    ListFiles {
        path: String,
    },
    ReadRemoteFile {
        path: String,
    },
    UploadLocalFile {
        remote_dir: String,
    },
    DownloadRemoteFile {
        remote_path: String,
    },
    SetStreamSettings(RemoteStreamSettingsDto),
    ListDisplays,
    SwitchDisplay {
        display_index: u32,
    },
    ToggleVirtualDisplay {
        enabled: bool,
        width: u32,
        height: u32,
    },
    TogglePrivacyScreen {
        enabled: bool,
        message: Option<String>,
    },
    SendRelativeMouseDelta {
        dx: i32,
        dy: i32,
    },
    SendHotkey {
        key: String,
        modifiers: Vec<String>,
    },
    PowerAction(PowerActionKind),
    TakeScreenshot,
    ReconnectNow,
    FileTransferAction {
        transfer_id: String,
        action: String,
        conflict_policy: FileConflictPolicy,
    },
    CancelFileTransfer {
        transfer_id: String,
    },
    TerminalAction(RemoteTerminalAction),
    KillSwitchTakeover,
}

/// Decodes raw base64 image payload with explicit format hint into `(Arc<gpui::Image>, raw_bytes, gpui::ImageFormat)`.
pub fn decode_codec_frame_image(
    codec_or_mime: &str,
    b64: &str,
) -> Option<(Arc<gpui::Image>, Vec<u8>, gpui::ImageFormat)> {
    let lower = codec_or_mime.to_ascii_lowercase();
    let fmt = if lower.contains("jpeg") || lower.contains("jpg") {
        gpui::ImageFormat::Jpeg
    } else if lower.contains("webp") {
        gpui::ImageFormat::Webp
    } else if lower.contains("gif") {
        gpui::ImageFormat::Gif
    } else {
        gpui::ImageFormat::Png
    };
    let bytes = decode_base64_bytes(b64)?;
    if bytes.is_empty() {
        return None;
    }
    let img = Arc::new(gpui::Image::from_bytes(fmt, bytes.clone()));
    Some((img, bytes, fmt))
}

/// Decodes an inline `data:image/<fmt>;base64,...` frame URL into a cached GPUI `Image`.
pub fn decode_data_url_image(data_url: &str) -> Option<Arc<gpui::Image>> {
    let rest = data_url.strip_prefix("data:image/")?;
    let (meta, b64) = rest.split_once(',')?;
    let meta_lower = meta.to_ascii_lowercase();
    if !meta_lower.contains(";base64") {
        return None;
    }
    decode_codec_frame_image(&meta_lower, b64).map(|(img, _, _)| img)
}

/// Decodes an inline `data:image/<fmt>;base64,...` frame URL into `(Arc<gpui::Image>, raw_bytes, ImageFormat)`.
pub fn decode_data_url_image_with_bytes(
    data_url: &str,
) -> Option<(Arc<gpui::Image>, Vec<u8>, gpui::ImageFormat)> {
    let rest = data_url.strip_prefix("data:image/")?;
    let (meta, b64) = rest.split_once(',')?;
    let meta_lower = meta.to_ascii_lowercase();
    if !meta_lower.contains(";base64") {
        return None;
    }
    decode_codec_frame_image(&meta_lower, b64)
}

fn decode_base64_bytes(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let mut cleaned = Vec::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        cleaned.push(b);
    }
    if cleaned.is_empty() || cleaned.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() * 3) / 4);
    let mut i = 0;
    while i < cleaned.len() {
        let a = val(cleaned[i])?;
        let b = val(*cleaned.get(i + 1)?)?;
        let c_byte = *cleaned.get(i + 2).unwrap_or(&b'=');
        let d_byte = *cleaned.get(i + 3).unwrap_or(&b'=');
        out.push((a << 2) | (b >> 4));
        if c_byte != b'=' {
            let c = val(c_byte)?;
            out.push((b << 4) | (c >> 2));
            if d_byte != b'=' {
                let d = val(d_byte)?;
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    Some(out)
}

/// Renders an editable field's committed text, IME preedit underline, and blinking caret indicator.
pub fn render_ime_text_preview(
    committed: &str,
    preedit: Option<&str>,
    placeholder: &str,
    focused: bool,
    masked: bool,
    text_color: u32,
    pal: TdesktopThemePalette,
) -> AnyElement {
    let colors = crate::components::ui::unified_input_colors(&pal);
    let effective_text_color = if pal.is_apple_style() {
        colors.text
    } else {
        rgb(text_color).into()
    };
    crate::components::ui::render_single_line_input_text(
        crate::components::ui::SingleLineInputProps {
            text: committed,
            preedit,
            placeholder,
            focused,
            masked,
            selected_all: false,
            font_size_px: 12.5,
            text_color: effective_text_color,
            placeholder_color: colors.placeholder,
            caret_color: colors.caret,
            preedit_color: colors.preedit_text,
            preedit_underline_color: colors.preedit_underline,
            selection_bg: colors.selection_bg,
            anchor_key: crate::components::ui::ImeAnchorKey::Generic,
        },
    )
}

pub struct ComputerWorkbench {
    pub device: HostDeviceSpec,
    pub is_mouse_captured: bool,
    pub is_keyboard_captured: bool,
    pub is_clipboard_synced: bool,
    pub is_quality_hd: bool,
    pub is_connected: bool,
    pub should_close: bool,
    pub frame_source: Option<String>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_action: Option<String>,

    // Extended multi-device, streaming, telemetry & assist state
    pub node_id: Option<String>,
    pub node_kind: ComputerNodeKind,
    pub run_policy: ComputerRunPolicy,
    pub active_tab: WorkbenchTab,
    pub fit_mode: ViewportFitMode,
    pub connection_state: StreamConnectionState,
    pub telemetry: MeasuredStreamTelemetry,
    pub pending_power_confirm: Option<PowerActionKind>,
    pub toast_message: Option<(String, bool)>,
    pub assist_session_id: Option<String>,
    pub assist_relay_token: Option<String>,
    pub view_only: bool,
    pub terminal_input: Option<Entity<TextInputController>>,
    pub terminal_view: Option<Entity<RemoteTerminalView>>,
    pub terminal_draft: String,
    pub terminal_focused: bool,
    pub terminal_history: Vec<TerminalLogEntry>,
    pub remote_cwd: String,
    pub remote_files: Vec<String>,
    pub file_preview: Option<(String, String)>,
    pub status_banner: Option<String>,
    pub pending_command: Option<WorkbenchCommand>,
    pub pending_commands: VecDeque<WorkbenchCommand>,
    pub tailnet_peer: Option<TailnetPeerLiveState>,
    pub is_local_device: bool,
    pub needs_screen_permission_guide: bool,
    pub needs_accessibility_permission_guide: bool,
    pub force_local_permission_modal: bool,
    pub remote_permission_error: Option<String>,
    pub hud_expanded: bool,
    pub hud_active_popover: Option<WorkbenchHudPopover>,
    pub stream_settings: RemoteStreamSettingsDto,
    pub mouse_mode: MouseControlMode,
    pub virtual_display_enabled: bool,
    pub displays: Vec<DisplayInfoDto>,
    pub file_transfers: Vec<FileTransferTaskDto>,
    pub transfer_speeds_bps: HashMap<String, u64>,
    pub file_conflict_policy: FileConflictPolicy,
    pub file_drawer_open: bool,
    pub wol_mac_address: String,
    pub last_remote_clipboard_seq: u64,
    pub last_synced_clipboard_text: Option<String>,
    pub last_frame_bytes: Option<(Vec<u8>, gpui::ImageFormat)>,
    pub stream_generation: u64,
    pub desktop_ime_preedit: Option<String>,
    pub active_agent_cursors: Vec<AgentCursorPresenceDto>,
    pub host_capabilities: Option<HostCapabilitiesDto>,
    cached_frame_src: Option<String>,
    cached_frame_image: Option<Arc<gpui::Image>>,
    viewport_bounds: Arc<std::sync::Mutex<Option<Bounds<Pixels>>>>,
    last_mouse_move_at: Option<Instant>,
    last_mouse_pos: Option<(f32, f32)>,
    active_mouse_button: Option<MouseButton>,
    permission_poll_started: bool,
    last_perm_gen: u64,
    last_perm_screen_state: ScreenPermissionState,
    last_perm_ax_active: bool,
    last_perm_hud_visible: bool,
    last_perm_stale_screen: bool,
    last_perm_stale_ax: bool,
    last_perm_drag_seq: u64,
}

impl ComputerWorkbench {
    pub fn new(device_name: String) -> Self {
        Self {
            device: HostDeviceSpec {
                name: device_name,
                ip_address: "10.0.4.12".to_string(),
                os_name: "Ubuntu 24.04 LTS (x86_64)".to_string(),
                resolution: "1920x1080 @ 60Hz".to_string(),
                latency_ms: 14,
                fps: 60,
                is_tunnel_encrypted: true,
            },
            is_mouse_captured: true,
            is_keyboard_captured: true,
            is_clipboard_synced: true,
            is_quality_hd: true,
            is_connected: true,
            should_close: false,
            frame_source: None,
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12),
            language_id: "en".to_string(),
            pending_action: None,
            node_id: None,
            node_kind: ComputerNodeKind::LocalDevice,
            run_policy: ComputerRunPolicy::AskEveryTime,
            active_tab: WorkbenchTab::DesktopScreen,
            fit_mode: ViewportFitMode::Fit,
            connection_state: StreamConnectionState::Connected,
            telemetry: MeasuredStreamTelemetry::default(),
            pending_power_confirm: None,
            toast_message: None,
            assist_session_id: None,
            assist_relay_token: None,
            view_only: false,
            terminal_input: None,
            terminal_view: None,
            terminal_draft: String::new(),
            terminal_focused: false,
            terminal_history: Vec::new(),
            remote_cwd: "~".to_string(),
            remote_files: Vec::new(),
            file_preview: None,
            status_banner: None,
            pending_command: None,
            pending_commands: VecDeque::new(),
            tailnet_peer: None,
            is_local_device: false,
            needs_screen_permission_guide: false,
            needs_accessibility_permission_guide: false,
            force_local_permission_modal: false,
            remote_permission_error: None,
            hud_expanded: false,
            hud_active_popover: None,
            stream_settings: RemoteStreamSettingsDto::default(),
            mouse_mode: MouseControlMode::Absolute,
            virtual_display_enabled: false,
            displays: vec![DisplayInfoDto {
                display_id: 0,
                name: "Primary Display".to_string(),
                width: 1920,
                height: 1080,
                scale_factor_x100: 100,
                is_primary: true,
                is_virtual: false,
                refresh_hz: 60,
                origin_x: 0,
                origin_y: 0,
                logical_width: 1920,
                logical_height: 1080,
                native_display_id: 0,
            }],
            file_transfers: Vec::new(),
            transfer_speeds_bps: HashMap::new(),
            file_conflict_policy: FileConflictPolicy::Overwrite,
            file_drawer_open: false,
            wol_mac_address: String::new(),
            last_remote_clipboard_seq: 0,
            last_synced_clipboard_text: None,
            last_frame_bytes: None,
            stream_generation: 1,
            desktop_ime_preedit: None,
            active_agent_cursors: Vec::new(),
            host_capabilities: None,
            cached_frame_src: None,
            cached_frame_image: None,
            viewport_bounds: Arc::new(std::sync::Mutex::new(None)),
            last_mouse_move_at: None,
            last_mouse_pos: None,
            active_mouse_button: None,
            permission_poll_started: false,
            last_perm_gen: 0,
            last_perm_screen_state: ScreenPermissionState::NotGranted,
            last_perm_ax_active: false,
            last_perm_hud_visible: false,
            last_perm_stale_screen: false,
            last_perm_stale_ax: false,
            last_perm_drag_seq: 0,
        }
    }

    pub fn new_live(device_name: String, palette: TdesktopThemePalette, language_id: &str) -> Self {
        let mut s = Self::new(device_name);
        s.device.ip_address = String::new();
        s.device.os_name = String::new();
        s.device.resolution = String::new();
        s.device.latency_ms = 0;
        s.device.fps = 0;
        s.displays.clear();
        s.is_connected = false;
        s.hud_expanded = false;
        s.connection_state = StreamConnectionState::Connecting;
        s.telemetry.reset();
        s.palette = palette;
        s.language_id = language_id.to_string();
        s
    }

    pub fn ensure_permission_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.permission_poll_started
            || !cfg!(target_os = "macos")
            || cfg!(test)
            || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
        {
            return;
        }
        self.permission_poll_started = true;
        let init_snap = cached_permissions_snapshot();
        self.last_perm_gen = permissions_snapshot_generation();
        self.last_perm_screen_state = init_snap.screen_state;
        self.last_perm_ax_active = init_snap.accessibility_granted;
        self.last_perm_hud_visible = init_snap.hud_visible;
        self.last_perm_stale_screen = init_snap.stale_screen_suspected;
        self.last_perm_stale_ax = init_snap.stale_ax_suspected;
        self.last_perm_drag_seq = init_snap.last_drag_seq;

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut next_delay = Duration::from_millis(450);
            loop {
                app.background_executor().timer(next_delay).await;
                let delay_opt = weak
                    .update(app, |this, cx| {
                        let before_snap = cached_permissions_snapshot();
                        let modal_open = this.needs_screen_permission_guide
                            || this.needs_accessibility_permission_guide
                            || this.force_local_permission_modal;
                        let active = (modal_open
                            && (this.is_local_device || this.force_local_permission_modal))
                            || before_snap.hud_visible;
                        if active {
                            request_permissions_refresh(false);
                            let snap = cached_permissions_snapshot();
                            let perm_gen = permissions_snapshot_generation();
                            let screen_state = snap.screen_state;
                            let ax_active = snap.accessibility_granted;
                            let changed = perm_gen != this.last_perm_gen
                                || screen_state != this.last_perm_screen_state
                                || ax_active != this.last_perm_ax_active
                                || snap.hud_visible != this.last_perm_hud_visible
                                || snap.stale_screen_suspected != this.last_perm_stale_screen
                                || snap.stale_ax_suspected != this.last_perm_stale_ax
                                || snap.last_drag_seq != this.last_perm_drag_seq;

                            if changed {
                                let prev_screen_active = this.last_perm_screen_state.is_active();
                                let screen_just_became_active =
                                    !prev_screen_active && screen_state.is_active();
                                this.last_perm_gen = perm_gen;
                                this.last_perm_screen_state = screen_state;
                                this.last_perm_ax_active = ax_active;
                                this.last_perm_hud_visible = snap.hud_visible;
                                this.last_perm_stale_screen = snap.stale_screen_suspected;
                                this.last_perm_stale_ax = snap.stale_ax_suspected;
                                this.last_perm_drag_seq = snap.last_drag_seq;

                                if ax_active {
                                    this.needs_accessibility_permission_guide = false;
                                }
                                if screen_state.needs_restart() && this.is_local_device {
                                    this.show_toast(
                                        tr_str(
                                            &this.language_id,
                                            "录屏权限已在系统设置中开启，请点击「重启 Fabushi」使其生效",
                                            "Screen Recording enabled in Settings — click Restart Fabushi to apply",
                                        ),
                                        false,
                                    );
                                }
                                if screen_just_became_active {
                                    this.needs_screen_permission_guide = false;
                                    if ax_active {
                                        this.force_local_permission_modal = false;
                                    }
                                    this.enqueue_command(WorkbenchCommand::RefreshScreen);
                                }
                                cx.notify();
                            }
                            Duration::from_millis(450)
                        } else {
                            Duration::from_secs(10)
                        }
                    })
                    .ok();
                let Some(delay) = delay_opt else {
                    break;
                };
                next_delay = delay;
            }
        })
        .detach();
    }

    pub fn ensure_terminal_input(&mut self, cx: &mut Context<Self>) {
        if self.terminal_input.is_none() {
            self.terminal_input = Some(cx.new(|_| TextInputController::new()));
        }
    }

    pub fn ensure_terminal_view(&mut self, cx: &mut Context<Self>) {
        if self.terminal_view.is_none() {
            let pal = self.palette;
            let lang = self.language_id.clone();
            let entity = cx.new(|_| RemoteTerminalView::new(pal, &lang));
            // Drain initial NewSession emitted by RemoteTerminalView::new immediately so the remote PTY spawns!
            let init_acts = entity.update(cx, |t, _| t.take_actions());
            for act in init_acts {
                self.enqueue_command(WorkbenchCommand::TerminalAction(act));
            }
            cx.observe(&entity, |this, term, cx| {
                let acts = term.update(cx, |t, _| t.take_actions());
                for act in acts {
                    this.enqueue_command(WorkbenchCommand::TerminalAction(act));
                }
                cx.notify();
            })
            .detach();
            self.terminal_view = Some(entity);
        }
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        let s = msg.into();
        self.toast_message = Some((s.clone(), is_error));
        self.status_banner = Some(s);
    }

    pub fn clear_toast(&mut self) {
        self.toast_message = None;
        self.status_banner = None;
    }

    pub fn toggle_popover(&mut self, target: WorkbenchHudPopover) {
        if self.hud_active_popover == Some(target) {
            self.hud_active_popover = None;
            self.pending_power_confirm = None;
        } else {
            self.hud_active_popover = Some(target);
        }
    }

    pub fn switch_tab(&mut self, tab: WorkbenchTab, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        if self.active_tab == WorkbenchTab::DesktopScreen && self.is_keyboard_captured {
            self.emit_release_all_keys();
        }
        self.active_tab = tab;
        self.hud_active_popover = None;
        self.pending_power_confirm = None;
        match tab {
            WorkbenchTab::DesktopScreen => {
                self.terminal_focused = false;
                if let Some(term) = self.terminal_view.as_ref() {
                    term.update(cx, |t, _| t.is_focused = false);
                }
                self.enqueue_command(WorkbenchCommand::RefreshScreen);
            }
            WorkbenchTab::RemoteTerminal => {
                self.terminal_focused = true;
                self.ensure_terminal_view(cx);
                if let Some(term) = self.terminal_view.as_ref() {
                    term.update(cx, |t, _| t.is_focused = true);
                }
            }
            WorkbenchTab::RemoteFiles => {
                self.terminal_focused = false;
                if let Some(term) = self.terminal_view.as_ref() {
                    term.update(cx, |t, _| t.is_focused = false);
                }
                let path = self.remote_cwd.clone();
                self.enqueue_command(WorkbenchCommand::ListFiles { path });
            }
        }
    }

    pub fn set_fit_mode(&mut self, mode: ViewportFitMode) {
        self.fit_mode = mode;
    }

    pub fn request_disconnect(&mut self) {
        self.emit_release_all_keys();
        self.should_close = true;
    }

    pub fn emit_release_all_keys(&mut self) {
        self.enqueue_command(WorkbenchCommand::SendKeyEvent {
            action: "release_all".to_string(),
            key: None,
            text: None,
            modifiers: Vec::new(),
            macos_remap: self.stream_settings.macos_hotkey_mapping,
        });
    }

    pub fn trigger_reconnect_now(&mut self) {
        self.connection_state = StreamConnectionState::Connecting;
        self.telemetry.last_frame_hash = None;
        self.stream_generation = self.stream_generation.wrapping_add(1);
        self.enqueue_command(WorkbenchCommand::ReconnectNow);
    }

    pub fn sync_lease(
        &mut self,
        device: HostDeviceSpec,
        frame_source: Option<String>,
        connected: bool,
    ) {
        self.device = device;
        self.update_frame_url(frame_source);
        self.is_connected = connected;
        self.connection_state = if connected {
            StreamConnectionState::Connected
        } else {
            StreamConnectionState::Disconnected { reason: None }
        };
    }

    pub fn set_target_node(&mut self, node: &ComputerNodeDto) {
        if self.node_id.as_deref() != Some(node.node_id.as_str()) {
            self.needs_screen_permission_guide = false;
            self.needs_accessibility_permission_guide = false;
            self.force_local_permission_modal = false;
            self.remote_permission_error = None;
            self.telemetry.reset();
            self.pending_power_confirm = None;
            self.active_agent_cursors.clear();
            self.host_capabilities = None;
        }
        self.node_id = Some(node.node_id.clone());
        self.node_kind = node.kind;
        self.is_local_device = node.is_current_device;
        self.run_policy = node.run_policy;
        self.is_connected = node.online;
        self.tailnet_peer = None;
        self.wol_mac_address = node.wol_mac_address.clone().unwrap_or_default();
        let ip_or_host = node
            .tailnet_ip
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| node.host.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or(&node.ip_address)
            .to_string();
        let measured_rtt = node.latency_ms.unwrap_or(0);
        self.telemetry.rtt_ms = measured_rtt;
        if let Some(ref mode) = node.relay_mode {
            if !mode.trim().is_empty() {
                self.telemetry.relay_mode = mode.clone();
            }
        } else if node.is_current_device {
            self.telemetry.relay_mode = "Local".to_string();
        }
        self.connection_state = if node.online {
            StreamConnectionState::Connecting
        } else {
            StreamConnectionState::Disconnected { reason: None }
        };
        self.device = HostDeviceSpec {
            name: node.display_name.clone(),
            ip_address: ip_or_host,
            os_name: node.os_name.clone(),
            resolution: node.resolution.clone(),
            latency_ms: measured_rtt,
            fps: 0,
            is_tunnel_encrypted: true,
        };
        if let Some(wd) = node.workdir.as_ref().filter(|s| !s.trim().is_empty()) {
            self.remote_cwd = wd.clone();
        }
        self.update_frame_url(node.latest_frame_data_url.clone());
    }

    /// Updates active multiplayer AI/human cursors rendered over the viewport.
    /// Returns `true` only when the presence list actually changed.
    pub fn set_agent_cursors(&mut self, cursors: Vec<AgentCursorPresenceDto>) -> bool {
        if self.active_agent_cursors == cursors {
            return false;
        }
        self.active_agent_cursors = cursors;
        true
    }

    /// Updates self-describing host capability pills displayed in the workbench HUD.
    /// Returns `true` only when capabilities changed.
    pub fn set_host_capabilities(&mut self, caps: Option<HostCapabilitiesDto>) -> bool {
        if self.host_capabilities == caps {
            return false;
        }
        self.host_capabilities = caps;
        true
    }

    /// Triggers the unified Kill-Switch (`USER_OVERRIDE_EPOCH` / `disconnect_all`) to immediately
    /// preempt active AI agent control from the workbench overlay.
    pub fn trigger_kill_switch_takeover(&mut self) {
        self.active_agent_cursors.clear();
        self.enqueue_command(WorkbenchCommand::KillSwitchTakeover);
        self.show_toast(
            tr_str(
                &self.language_id,
                "已触发接管保护：正在停止所有 AI 远程控制会话",
                "Human takeover triggered: stopping active AI control sessions",
            ),
            false,
        );
    }

    pub fn refresh_target_node_status(&mut self, node: &ComputerNodeDto) {
        self.run_policy = node.run_policy;
        self.is_connected = node.online;
        self.device.name = node.display_name.clone();
        if !node.os_name.trim().is_empty() {
            self.device.os_name = node.os_name.clone();
        }
        if let Some(ref mac) = node.wol_mac_address {
            if !mac.trim().is_empty() {
                self.wol_mac_address = mac.clone();
            }
        }
        self.device.ip_address = node
            .tailnet_ip
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| node.host.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or(&node.ip_address)
            .to_string();
        if let Some(rtt) = node.latency_ms {
            if self.telemetry.rtt_ms == 0 {
                self.telemetry.rtt_ms = rtt;
                self.device.latency_ms = rtt;
            }
        }
        if self.cached_frame_image.is_none() && node.latest_frame_data_url.is_some() {
            self.update_frame_url(node.latest_frame_data_url.clone());
        }
    }

    pub fn sync_tailnet_peer_state(&mut self, peer: Option<&TailnetPeerLiveState>) {
        self.tailnet_peer = peer.cloned();
        self.telemetry
            .set_relay_mode_from_tailnet(peer.map(|p| p.relay_mode), self.is_local_device);
        if let Some(peer) = peer {
            if peer.online {
                self.is_connected = true;
            }
            if !peer.tailnet_ip.trim().is_empty() {
                self.device.ip_address = peer.tailnet_ip.clone();
            }
            if let Some(rtt) = peer.rtt_ms {
                if self.telemetry.rtt_ms == 0 {
                    self.telemetry.rtt_ms = rtt;
                }
                self.device.latency_ms = self.telemetry.rtt_ms;
            }
            self.device.is_tunnel_encrypted = true;
        }
    }

    pub fn update_frame_url(&mut self, url: Option<String>) {
        if self.cached_frame_src != url {
            if let Some(decoded) = url.as_deref().and_then(decode_data_url_image_with_bytes) {
                self.cached_frame_image = Some(decoded.0);
                self.last_frame_bytes = Some((decoded.1, decoded.2));
            } else {
                self.cached_frame_image = None;
            }
            self.cached_frame_src = url.clone();
        }
        self.frame_source = url;
    }

    /// Applies an incoming `RemoteStreamFrameDto` from the continuous `CaptureFrame` loop,
    /// measuring real decode time, bitrate, FPS, and skipping decode when `unchanged == true`.
    pub fn apply_stream_frame(&mut self, frame: &RemoteStreamFrameDto, rtt_ms: u32, now_ms: u64) {
        self.needs_screen_permission_guide = false;
        self.remote_permission_error = None;
        self.is_connected = true;
        self.connection_state = StreamConnectionState::Connected;

        if frame.logical_width >= 64 && frame.logical_height >= 64 {
            self.device.resolution = format!("{}x{}", frame.logical_width, frame.logical_height);
        } else if frame.width >= 64 && frame.height >= 64 {
            self.device.resolution = format!("{}x{}", frame.width, frame.height);
        }

        let mut decode_ms = 0u32;
        let mut payload_bytes = 0usize;
        if !frame.unchanged && !frame.data_b64.is_empty() {
            let decode_start = Instant::now();
            if let Some((img, bytes, fmt)) = decode_codec_frame_image(&frame.codec, &frame.data_b64)
            {
                decode_ms = decode_start.elapsed().as_millis().min(u32::MAX as u128) as u32;
                payload_bytes = bytes.len();
                self.cached_frame_image = Some(img);
                self.last_frame_bytes = Some((bytes, fmt));
                self.cached_frame_src = None;
            }
        }

        self.telemetry.record_frame(
            payload_bytes,
            rtt_ms,
            frame.encode_ms,
            decode_ms,
            frame.unchanged,
            &frame.codec,
            frame.width,
            frame.height,
            Some(frame.frame_hash),
            now_ms,
        );
        self.device.fps = self.telemetry.measured_fps;
        self.device.latency_ms = self.telemetry.rtt_ms;
    }

    pub fn active_display_mapping(&self) -> DisplayMappingSpec {
        if let Some(d) = self
            .displays
            .iter()
            .find(|d| d.display_id == self.stream_settings.display_index)
            .or_else(|| self.displays.first())
        {
            DisplayMappingSpec::from_display_info(d)
        } else {
            DisplayMappingSpec::from_fallback_resolution(
                self.stream_settings.display_index,
                &self.device.resolution,
            )
        }
    }

    pub fn map_pointer_coords(&self, pos: Point<Pixels>) -> NormalizedPointerCoords {
        let display = self.active_display_mapping();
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
                    self.fit_mode,
                );
            }
        }
        NormalizedPointerCoords {
            nx: 0.5,
            ny: 0.5,
            logical_x: display.origin_x + (display.logical_width * 0.5).round() as i32,
            logical_y: display.origin_y + (display.logical_height * 0.5).round() as i32,
            display_id: display.display_id,
            inside_frame: true,
        }
    }

    /// Returns `true` when the Desktop viewport should capture keyboard & IME events directly.
    pub fn is_desktop_keyboard_captured(&self) -> bool {
        self.active_tab == WorkbenchTab::DesktopScreen
            && self.is_keyboard_captured
            && !self.view_only
            && !self.needs_screen_permission_guide
            && !self.needs_accessibility_permission_guide
            && !self.force_local_permission_modal
    }

    pub fn push_desktop_committed_text(&mut self, text: &str) {
        self.desktop_ime_preedit = None;
        if text.is_empty() || !self.is_desktop_keyboard_captured() {
            return;
        }
        self.enqueue_command(WorkbenchCommand::SendKeyEvent {
            action: "text".to_string(),
            key: None,
            text: Some(text.to_string()),
            modifiers: Vec::new(),
            macos_remap: self.stream_settings.macos_hotkey_mapping,
        });
    }

    pub fn push_desktop_key_event(
        &mut self,
        action: &str,
        key: &str,
        mods: Modifiers,
        text: Option<String>,
    ) {
        if !self.is_desktop_keyboard_captured() {
            return;
        }
        self.enqueue_command(WorkbenchCommand::SendKeyEvent {
            action: action.to_string(),
            key: Some(normalize_remote_key_name(key)),
            text,
            modifiers: gpui_modifiers_to_vec(mods),
            macos_remap: self.stream_settings.macos_hotkey_mapping,
        });
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }
    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }
    pub fn take_action(&mut self) -> Option<String> {
        self.pending_action.take()
    }
    pub fn enqueue_command(&mut self, cmd: WorkbenchCommand) {
        if let Some(prev) = self.pending_command.take() {
            self.pending_commands.push_back(prev);
        }
        self.pending_commands.push_back(cmd);
    }
    pub fn take_command(&mut self) -> Option<WorkbenchCommand> {
        self.pending_commands
            .pop_front()
            .or_else(|| self.pending_command.take())
    }
    pub fn take_commands(&mut self) -> Vec<WorkbenchCommand> {
        let mut out: Vec<WorkbenchCommand> = self.pending_commands.drain(..).collect();
        if let Some(last) = self.pending_command.take() {
            out.push(last);
        }
        out
    }
    pub fn toggle_mouse_capture(&mut self) {
        self.is_mouse_captured = !self.is_mouse_captured;
    }
    pub fn toggle_keyboard_capture(&mut self) {
        self.is_keyboard_captured = !self.is_keyboard_captured;
        if !self.is_keyboard_captured {
            self.emit_release_all_keys();
        }
    }
    pub fn toggle_clipboard_sync(&mut self) {
        self.is_clipboard_synced = !self.is_clipboard_synced;
        if self.is_clipboard_synced {
            self.enqueue_command(WorkbenchCommand::SyncClipboard {
                op: "pull".to_string(),
                text: None,
            });
        }
    }
    pub fn trigger_send_clipboard(&mut self) {
        self.enqueue_command(WorkbenchCommand::SyncClipboard {
            op: "push".to_string(),
            text: None,
        });
    }
    pub fn toggle_quality(&mut self) {
        self.is_quality_hd = !self.is_quality_hd;
        self.stream_settings.quality = if self.is_quality_hd {
            StreamQuality::Hd
        } else {
            StreamQuality::Smooth
        };
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_hud_expanded(&mut self) {
        self.hud_expanded = !self.hud_expanded;
        if !self.hud_expanded {
            self.hud_active_popover = None;
            self.pending_power_confirm = None;
        }
    }
    pub fn set_stream_fps(&mut self, fps: u32) {
        self.stream_settings.target_fps = fps;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn set_stream_quality(&mut self, quality: StreamQuality) {
        self.stream_settings.quality = quality;
        self.is_quality_hd = matches!(
            quality,
            StreamQuality::Hd | StreamQuality::Ultra4K | StreamQuality::Original
        );
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn set_stream_codec(&mut self, codec: StreamCodec) {
        self.stream_settings.codec = codec;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_truecolor_444(&mut self) {
        self.stream_settings.color_mode = match self.stream_settings.color_mode {
            ColorSubsampling::Yuv420 => ColorSubsampling::TrueColor444,
            ColorSubsampling::TrueColor444 => ColorSubsampling::Yuv420,
        };
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_hdr(&mut self) {
        self.stream_settings.hdr = !self.stream_settings.hdr;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn set_mouse_mode(&mut self, mode: MouseControlMode) {
        self.mouse_mode = mode;
        self.last_mouse_pos = None;
        self.stream_settings.relative_mouse =
            matches!(mode, MouseControlMode::GameRelative | MouseControlMode::CursorLock);
        self.stream_settings.lock_cursor_in_window = matches!(mode, MouseControlMode::CursorLock);
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_macos_key_remap(&mut self) {
        self.stream_settings.macos_hotkey_mapping = !self.stream_settings.macos_hotkey_mapping;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_audio_enabled(&mut self) {
        self.stream_settings.audio_enabled = !self.stream_settings.audio_enabled;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_mute_remote_speaker(&mut self) {
        self.stream_settings.mute_remote_speaker = !self.stream_settings.mute_remote_speaker;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn toggle_mic_passthrough(&mut self) {
        self.stream_settings.mic_passthrough = !self.stream_settings.mic_passthrough;
        self.enqueue_command(WorkbenchCommand::SetStreamSettings(
            self.stream_settings.clone(),
        ));
    }
    pub fn set_displays(&mut self, displays: Vec<DisplayInfoDto>) {
        if !displays.is_empty() {
            self.displays = displays;
        }
    }
    pub fn switch_display(&mut self, display_index: u32) {
        self.stream_settings.display_index = display_index;
        self.telemetry.last_frame_hash = None;
        self.hud_active_popover = None;
        self.enqueue_command(WorkbenchCommand::SwitchDisplay { display_index });
    }
    pub fn toggle_virtual_display(&mut self) {
        let next = !self.virtual_display_enabled;
        self.virtual_display_enabled = next;
        self.enqueue_command(WorkbenchCommand::ToggleVirtualDisplay {
            enabled: next,
            width: 1920,
            height: 1080,
        });
    }
    pub fn toggle_privacy_screen(&mut self) {
        let next = !self.stream_settings.privacy_screen;
        self.stream_settings.privacy_screen = next;
        self.enqueue_command(WorkbenchCommand::TogglePrivacyScreen {
            enabled: next,
            message: if next {
                Some("Remote session privacy screen active".to_string())
            } else {
                None
            },
        });
    }
    pub fn trigger_hotkey(&mut self, preset: WorkbenchHotkeyPreset) {
        let remap_to_meta = self.stream_settings.macos_hotkey_mapping
            && self.device.os_name.to_ascii_lowercase().contains("mac");
        let (key, modifiers): (&str, Vec<String>) = match preset {
            WorkbenchHotkeyPreset::CtrlAltDel => (
                "Delete",
                vec!["Control".to_string(), "Alt".to_string()],
            ),
            WorkbenchHotkeyPreset::AppSwitcher => (
                "Tab",
                vec![if remap_to_meta { "Meta" } else { "Alt" }.to_string()],
            ),
            WorkbenchHotkeyPreset::SpotlightOrStart => (
                if remap_to_meta { "Space" } else { "Meta" },
                if remap_to_meta {
                    vec!["Meta".to_string()]
                } else {
                    vec![]
                },
            ),
            WorkbenchHotkeyPreset::LockScreen => {
                if remap_to_meta {
                    ("q", vec!["Control".to_string(), "Meta".to_string()])
                } else {
                    ("l", vec!["Meta".to_string()])
                }
            }
            WorkbenchHotkeyPreset::Copy => (
                "c",
                vec![if remap_to_meta { "Meta" } else { "Control" }.to_string()],
            ),
            WorkbenchHotkeyPreset::Paste => (
                "v",
                vec![if remap_to_meta { "Meta" } else { "Control" }.to_string()],
            ),
            WorkbenchHotkeyPreset::CloseWindow => (
                if remap_to_meta { "w" } else { "F4" },
                vec![if remap_to_meta { "Meta" } else { "Alt" }.to_string()],
            ),
        };
        self.hud_active_popover = None;
        self.enqueue_command(WorkbenchCommand::SendHotkey {
            key: key.to_string(),
            modifiers,
        });
    }

    /// Requests a power action; destructive `Reboot` and `Shutdown` require mandatory 2-step confirmation!
    pub fn request_power_action(&mut self, action: PowerActionKind) -> bool {
        if matches!(
            action,
            PowerActionKind::Reboot
                | PowerActionKind::Shutdown
                | PowerActionKind::ScheduleShutdown { .. }
        ) {
            self.pending_power_confirm = Some(action);
            false
        } else {
            self.pending_power_confirm = None;
            self.trigger_power_action(action);
            true
        }
    }

    /// Confirms and dispatches a previously armed destructive power action (`Reboot` / `Shutdown`).
    pub fn confirm_pending_power_action(&mut self) -> bool {
        let Some(action) = self.pending_power_confirm.take() else {
            return false;
        };
        self.trigger_power_action(action);
        true
    }

    pub fn cancel_pending_power_action(&mut self) {
        self.pending_power_confirm = None;
    }

    pub fn trigger_power_action(&mut self, action: PowerActionKind) {
        self.hud_active_popover = None;
        self.pending_power_confirm = None;
        self.enqueue_command(WorkbenchCommand::PowerAction(action));
    }

    /// Sends Wake-on-LAN strictly using the device's configured unicast MAC (NEVER `FF:FF:FF:FF:FF:FF`).
    pub fn trigger_wake_on_lan(&mut self) -> bool {
        if !is_valid_unicast_wol_mac(&self.wol_mac_address) {
            self.show_toast(
                tr_str(
                    &self.language_id,
                    "未配置有效的设备 WOL MAC 地址，无法发送网络唤醒包",
                    "Wake-on-LAN unavailable: valid device MAC address is not configured",
                ),
                true,
            );
            return false;
        }
        let mac = self.wol_mac_address.trim().to_string();
        self.trigger_power_action(PowerActionKind::WakeOnLan {
            mac_address: mac,
            broadcast_ip: None,
        });
        true
    }

    pub fn trigger_screenshot(&mut self) {
        self.hud_active_popover = None;
        self.enqueue_command(WorkbenchCommand::TakeScreenshot);
    }

    pub fn set_file_conflict_policy(&mut self, policy: FileConflictPolicy) {
        self.file_conflict_policy = policy;
        for task in &mut self.file_transfers {
            if matches!(
                task.status,
                FileTransferStatus::Queued | FileTransferStatus::Paused
            ) {
                task.conflict_policy = policy;
            }
        }
    }
    pub fn upsert_file_transfer(&mut self, task: FileTransferTaskDto) {
        if let Some(existing) = self
            .file_transfers
            .iter_mut()
            .find(|t| t.transfer_id == task.transfer_id)
        {
            *existing = task;
        } else {
            self.file_transfers.push(task);
        }
    }
    pub fn resume_file_transfer(&mut self, transfer_id: &str) {
        if let Some(t) = self
            .file_transfers
            .iter_mut()
            .find(|t| t.transfer_id == transfer_id)
        {
            t.status = FileTransferStatus::Running;
        }
        self.enqueue_command(WorkbenchCommand::FileTransferAction {
            transfer_id: transfer_id.to_string(),
            action: "resume".to_string(),
            conflict_policy: self.file_conflict_policy,
        });
    }
    pub fn pause_file_transfer(&mut self, transfer_id: &str) {
        if let Some(t) = self
            .file_transfers
            .iter_mut()
            .find(|t| t.transfer_id == transfer_id)
        {
            t.status = FileTransferStatus::Paused;
        }
        self.enqueue_command(WorkbenchCommand::FileTransferAction {
            transfer_id: transfer_id.to_string(),
            action: "pause".to_string(),
            conflict_policy: self.file_conflict_policy,
        });
    }
    pub fn cancel_file_transfer(&mut self, transfer_id: &str) {
        if let Some(t) = self
            .file_transfers
            .iter_mut()
            .find(|t| t.transfer_id == transfer_id)
        {
            t.status = FileTransferStatus::Cancelled;
        }
        self.transfer_speeds_bps.remove(transfer_id);
        self.enqueue_command(WorkbenchCommand::CancelFileTransfer {
            transfer_id: transfer_id.to_string(),
        });
    }

    pub fn push_terminal_output(
        &mut self,
        command: String,
        stdout: String,
        stderr: String,
        exit_code: i32,
        new_cwd: Option<String>,
    ) {
        if let Some(cwd) = new_cwd.filter(|s| !s.trim().is_empty()) {
            self.remote_cwd = cwd;
        }
        self.terminal_history.push(TerminalLogEntry {
            command,
            stdout,
            stderr,
            exit_code,
            cwd: self.remote_cwd.clone(),
        });
        if self.terminal_history.len() > 80 {
            let excess = self.terminal_history.len() - 80;
            self.terminal_history.drain(0..excess);
        }
    }

    pub fn set_remote_files(&mut self, cwd: String, files: Vec<String>) {
        if !cwd.trim().is_empty() {
            self.remote_cwd = cwd;
        }
        self.remote_files = files;
    }

    pub fn set_file_preview(&mut self, path: String, content: String) {
        self.file_preview = Some((path, content));
    }

    pub fn submit_terminal_draft(&mut self) -> bool {
        let cmd = self.terminal_draft.trim().to_string();
        if cmd.is_empty() {
            return false;
        }
        self.terminal_draft.clear();
        let cwd = Some(self.remote_cwd.clone()).filter(|s| !s.is_empty());
        self.enqueue_command(WorkbenchCommand::RunShell { command: cmd, cwd });
        self.pending_action = Some("command_enqueued".to_string());
        true
    }

    pub fn is_terminal_input_active(&self) -> bool {
        self.active_tab == WorkbenchTab::RemoteTerminal && self.terminal_focused
    }

    pub fn is_interactive_pty_focused(&self, cx: &App) -> bool {
        self.active_tab == WorkbenchTab::RemoteTerminal
            && self.terminal_view.as_ref().is_some_and(|t| {
                let view = t.read(cx);
                view.is_focused || view.renaming_tab_index.is_some()
            })
    }

    pub fn feed_pty_output(
        &mut self,
        session_id: Option<&str>,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) {
        if let Some(term) = self.terminal_view.as_ref() {
            term.update(cx, |t, tcx| {
                let target_id = session_id
                    .map(|s| s.to_string())
                    .or_else(|| t.active_tab().map(|tab| tab.session_id.clone()));
                if let Some(id) = target_id {
                    t.feed_session_output(&id, bytes);
                }
                tcx.notify();
            });
            cx.notify();
        }
    }

    pub fn terminal_text_and_preedit(&self, cx: &App) -> (String, Option<String>) {
        if self.is_interactive_pty_focused(cx) {
            if let Some(term) = self.terminal_view.as_ref() {
                if let Some(pre) = term.read(cx).ime_preedit.clone() {
                    return (self.terminal_draft.clone(), Some(pre));
                }
            }
        }
        if let Some(ctrl) = self.terminal_input.as_ref() {
            return ctrl.read(cx).text_and_preedit(self.terminal_draft.clone());
        }
        (self.terminal_draft.clone(), None)
    }

    pub fn clear_terminal_input(&mut self, cx: &mut Context<Self>) {
        self.terminal_draft.clear();
        if let Some(ctrl) = self.terminal_input.as_ref() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(term) = self.terminal_view.as_ref() {
            term.update(cx, |t, tcx| {
                t.ime_preedit = None;
                tcx.notify();
            });
        }
        cx.notify();
    }

    pub fn push_terminal_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.is_interactive_pty_focused(cx) {
            if let Some(term) = self.terminal_view.as_ref() {
                let handled = term.update(cx, |t, tcx| {
                    let ok = t.push_committed_text(text);
                    if ok {
                        tcx.notify();
                    }
                    ok
                });
                if handled {
                    cx.notify();
                    return;
                }
            }
        }
        if let Some(ctrl) = self.terminal_input.as_ref() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        self.terminal_draft.push_str(text);
        cx.notify();
    }

    pub fn handle_terminal_key_stroke(
        &mut self,
        key: &str,
        shift: bool,
        ctrl: bool,
        alt: bool,
        platform: bool,
        key_char: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_interactive_pty_focused(cx) {
            return false;
        }
        if let Some(term) = self.terminal_view.as_ref() {
            let handled = term.update(cx, |t, tcx| {
                let ok = t.handle_key_stroke(key, shift, ctrl, alt, platform, key_char);
                if ok {
                    tcx.notify();
                }
                ok
            });
            if handled {
                cx.notify();
            }
            return handled;
        }
        false
    }

    pub fn handle_terminal_non_char_key(
        &mut self,
        key: &str,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_terminal_input_active() && !self.is_interactive_pty_focused(cx) {
            return false;
        }
        if self.is_interactive_pty_focused(cx)
            && self.handle_terminal_key_stroke(key, false, false, is_alt, false, None, cx)
        {
            return true;
        }
        match key {
            "backspace" | "delete" => {
                let changed = if is_alt {
                    crate::components::ui::delete_prev_word(&mut self.terminal_draft)
                } else {
                    crate::components::ui::pop_last_char(&mut self.terminal_draft)
                };
                if changed {
                    cx.notify();
                }
                true
            }
            "enter" => {
                if self.submit_terminal_draft() {
                    cx.notify();
                }
                true
            }
            _ => false,
        }
    }

    pub fn replace_and_mark_terminal_input(
        &mut self,
        new_text: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.is_interactive_pty_focused(cx) {
            if let Some(term) = self.terminal_view.as_ref() {
                term.update(cx, |t, tcx| {
                    t.ime_preedit = if new_text.is_empty() {
                        None
                    } else {
                        Some(new_text.to_string())
                    };
                    tcx.notify();
                });
                cx.notify();
                return None;
            }
        }
        self.ensure_terminal_input(cx);
        let commit = self
            .terminal_input
            .as_ref()
            .and_then(|c| c.update(cx, |ctrl, _| ctrl.handle_replace_and_mark(new_text)));
        if let Some(text) = commit.as_ref() {
            self.terminal_draft.push_str(text);
        }
        cx.notify();
        commit
    }

    fn handle_viewport_mouse_down(
        &mut self,
        button: MouseButton,
        ev: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        self.hud_active_popover = None;
        self.pending_power_confirm = None;
        self.terminal_focused = false;
        if self.view_only || !self.is_mouse_captured {
            self.show_toast(
                if self.view_only {
                    tr_str(&self.language_id, "当前会话为仅观看模式", "Session is view-only")
                } else {
                    tr_str(
                        &self.language_id,
                        "鼠标控制已暂停，可在顶部 HUD 中重新开启",
                        "Mouse capture is paused — re-enable in the HUD",
                    )
                },
                false,
            );
            cx.notify();
            return;
        }
        let coords = self.map_pointer_coords(ev.position);
        self.active_mouse_button = Some(button);
        self.last_mouse_pos = Some((f32::from(ev.position.x), f32::from(ev.position.y)));
        self.enqueue_command(WorkbenchCommand::SendPointerEvent {
            action: "down".to_string(),
            button: Some(pointer_button_str(button).to_string()),
            nx: coords.nx,
            ny: coords.ny,
            display_id: coords.display_id,
            dx: None,
            dy: None,
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
        self.pending_action = Some(format!(
            "pointer_down:{}:{}:{}",
            pointer_button_str(button),
            coords.logical_x,
            coords.logical_y
        ));
        cx.notify();
    }

    fn handle_viewport_mouse_up(
        &mut self,
        button: MouseButton,
        ev: &MouseUpEvent,
        cx: &mut Context<Self>,
    ) {
        if self.active_mouse_button == Some(button) {
            self.active_mouse_button = None;
        }
        if self.view_only || !self.is_mouse_captured {
            return;
        }
        let coords = self.map_pointer_coords(ev.position);
        self.enqueue_command(WorkbenchCommand::SendPointerEvent {
            action: "up".to_string(),
            button: Some(pointer_button_str(button).to_string()),
            nx: coords.nx,
            ny: coords.ny,
            display_id: coords.display_id,
            dx: None,
            dy: None,
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
        cx.notify();
    }

    fn handle_viewport_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.view_only || !self.is_mouse_captured || self.hud_active_popover.is_some() {
            return;
        }
        let now = Instant::now();
        if let Some(prev_at) = self.last_mouse_move_at {
            if now.duration_since(prev_at) < Duration::from_millis(16) {
                return;
            }
        }
        self.last_mouse_move_at = Some(now);

        let cur_x = f32::from(ev.position.x);
        let cur_y = f32::from(ev.position.y);
        let prev = self.last_mouse_pos.replace((cur_x, cur_y));
        let coords = self.map_pointer_coords(ev.position);
        let btn = ev
            .pressed_button
            .or(self.active_mouse_button)
            .map(|b| pointer_button_str(b).to_string());

        match self.mouse_mode {
            MouseControlMode::Absolute => {
                self.enqueue_command(WorkbenchCommand::SendPointerEvent {
                    action: "move".to_string(),
                    button: btn,
                    nx: coords.nx,
                    ny: coords.ny,
                    display_id: coords.display_id,
                    dx: None,
                    dy: None,
                    modifiers: gpui_modifiers_to_vec(ev.modifiers),
                });
            }
            MouseControlMode::GameRelative | MouseControlMode::CursorLock => {
                if let Some((px_x, px_y)) = prev {
                    let dx = cur_x - px_x;
                    let dy = cur_y - px_y;
                    if dx.abs() > 0.25 || dy.abs() > 0.25 {
                        self.enqueue_command(WorkbenchCommand::SendPointerEvent {
                            action: "relative_move".to_string(),
                            button: btn,
                            nx: coords.nx,
                            ny: coords.ny,
                            display_id: coords.display_id,
                            dx: Some(dx),
                            dy: Some(dy),
                            modifiers: gpui_modifiers_to_vec(ev.modifiers),
                        });
                    }
                }
            }
        }
        cx.notify();
    }

    fn handle_viewport_scroll(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        if self.view_only || !self.is_mouse_captured {
            return;
        }
        let (dx, dy) = match ev.delta {
            ScrollDelta::Lines(p) => (p.x * 3.0, p.y * 3.0),
            ScrollDelta::Pixels(p) => (f32::from(p.x) / 24.0, f32::from(p.y) / 24.0),
        };
        if dx.abs() < 0.05 && dy.abs() < 0.05 {
            return;
        }
        let coords = self.map_pointer_coords(ev.position);
        self.enqueue_command(WorkbenchCommand::SendPointerEvent {
            action: "scroll".to_string(),
            button: None,
            nx: coords.nx,
            ny: coords.ny,
            display_id: coords.display_id,
            dx: Some(dx),
            dy: Some(dy),
            modifiers: gpui_modifiers_to_vec(ev.modifiers),
        });
        cx.notify();
    }

    fn render_screen_pane(
        &self,
        pal: &TdesktopThemePalette,
        lang: &str,
        dev: &HostDeviceSpec,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fit_mode = self.fit_mode;
        let display_spec = self.active_display_mapping();
        let preview = if let Some(ref arc_img) = self.cached_frame_image {
            match fit_mode {
                ViewportFitMode::NativeOneToOne => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(arc_img.clone())
                            .w(px(display_spec.logical_width))
                            .h(px(display_spec.logical_height)),
                    )
                    .into_any_element(),
                ViewportFitMode::Fit | ViewportFitMode::Fullscreen => img(arc_img.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
            }
        } else if let Some(src) = self
            .frame_source
            .as_ref()
            .filter(|s| !s.starts_with("data:"))
        {
            img(src.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .size_full()
                .bg(rgb(0x090D16))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(tg_icon(IconName::ComputerDesktop, 44.0, 0x64748B))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xE2E8F0))
                        .child(if self.is_connected {
                            tr_str(
                                lang,
                                "正在建立实时桌面画面流...",
                                "Establishing live remote desktop stream...",
                            )
                        } else {
                            tr_str(
                                lang,
                                "远程设备当前离线或正在重连",
                                "Remote device is offline or reconnecting",
                            )
                        }),
                )
                .when(dev.is_tunnel_encrypted, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon(IconName::Lock, 12.0, pal.success))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x94A3B8))
                                    .child(tr_str(
                                        lang,
                                        "Fabushi Tailnet 端到端加密通道 (X25519 + ChaCha20-Poly1305)",
                                        "Fabushi Tailnet E2E Encrypted Channel (X25519 + ChaCha20-Poly1305)",
                                    )),
                            ),
                    )
                })
                .into_any_element()
        };

        let vp_bounds_for_canvas = self.viewport_bounds.clone();
        let bounds_tracker = canvas(
            |bounds, _, _| bounds,
            move |bounds, _, _, _| {
                if let Ok(mut guard) = vp_bounds_for_canvas.lock() {
                    *guard = Some(bounds);
                }
            },
        )
        .absolute()
        .inset_0();

        div()
            .id("workbench-desktop-viewport")
            .relative()
            .size_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_hidden()
            .bg(rgb(0x050811))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.handle_viewport_mouse_down(MouseButton::Left, ev, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.handle_viewport_mouse_down(MouseButton::Right, ev, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.handle_viewport_mouse_down(MouseButton::Middle, ev, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.handle_viewport_mouse_up(MouseButton::Left, ev, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.handle_viewport_mouse_up(MouseButton::Right, ev, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                    this.handle_viewport_mouse_up(MouseButton::Middle, ev, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.handle_viewport_mouse_move(ev, cx);
            }))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                this.handle_viewport_scroll(ev, cx);
            }))
            .child(preview)
            .child(bounds_tracker)
            .when_some(
                self.render_agent_cursors_overlay(&display_spec, pal, lang, cx),
                |vp, overlay| vp.child(overlay),
            )
            .child(
                div()
                    .id("wb-hud-top-overlay")
                    .absolute()
                    .top(px(8.0))
                    .left(px(12.0))
                    .right(px(12.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(remote_viewer::hud_bar::render_floating_hud(
                        self, pal, lang, cx,
                    )),
            )
            .when_some(
                self.render_capabilities_hud_pills(pal, lang),
                |vp, pills| vp.child(pills),
            )
            .when(self.file_drawer_open, |vp| {
                vp.child(
                    div()
                        .absolute()
                        .top(px(52.0))
                        .right(px(12.0))
                        .child(remote_viewer::file_drawer::render_file_transfer_drawer(
                            self, pal, lang, cx,
                        )),
                )
            })
            .when_some(self.desktop_ime_preedit.as_ref(), |vp, pre| {
                vp.child(
                    div()
                        .absolute()
                        .bottom(px(18.0))
                        .left(px(18.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(rgba(0x0B1120E8))
                        .border_1()
                        .border_color(rgb(pal.accent))
                        .text_xs()
                        .text_color(rgb(0xF8FAFC))
                        .child(format!("IME: {pre}")),
                )
            })
            .when(self.stream_settings.privacy_screen, |vp| {
                vp.child(
                    div()
                        .id("wb-privacy-badge")
                        .absolute()
                        .bottom(px(12.0))
                        .left(px(12.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(999.0))
                        .bg(rgba(0x0F766EE0))
                        .border_1()
                        .border_color(rgb(0x14B8A6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(tr_str(
                            lang,
                            "被控端隐私屏已启用",
                            "Host privacy screen active",
                        )),
                )
            })
            .when_some(
                remote_viewer::hud_bar::render_reconnect_overlay(self, pal, lang, cx),
                |vp, ov| vp.child(ov),
            )
            .when(
                (self.needs_screen_permission_guide
                    || self.needs_accessibility_permission_guide
                    || self.force_local_permission_modal)
                    && (cfg!(target_os = "macos") || !self.is_local_device),
                |vp| {
                    if (self.is_local_device || self.force_local_permission_modal)
                        && cfg!(target_os = "macos")
                    {
                        let snap = cached_permissions_snapshot();
                        vp.child(render_gemini_permission_modal(
                            &snap,
                            *pal,
                            lang,
                            cx.listener(|this, _, _, cx| {
                                this.needs_screen_permission_guide = false;
                                this.needs_accessibility_permission_guide = false;
                                this.force_local_permission_modal = false;
                                this.remote_permission_error = None;
                                cx.notify();
                            }),
                            cx.listener(|this, _, _, cx| {
                                let snap = cached_permissions_snapshot();
                                this.needs_screen_permission_guide = false;
                                this.needs_accessibility_permission_guide = false;
                                this.force_local_permission_modal = false;
                                this.remote_permission_error = None;
                                if !this.is_local_device
                                    || !cfg!(target_os = "macos")
                                    || snap.screen_state.is_active()
                                {
                                    this.enqueue_command(WorkbenchCommand::RefreshScreen);
                                }
                                cx.notify();
                            }),
                        ))
                    } else if !self.is_local_device {
                        vp.child(render_remote_host_permission_modal(
                            &dev.name,
                            self.needs_screen_permission_guide,
                            self.needs_accessibility_permission_guide,
                            self.remote_permission_error.as_deref(),
                            *pal,
                            lang,
                            cx.listener(|this, _, _, cx| {
                                this.needs_screen_permission_guide = false;
                                this.needs_accessibility_permission_guide = false;
                                this.remote_permission_error = None;
                                cx.notify();
                            }),
                            cx.listener(|this, _, _, cx| {
                                this.needs_screen_permission_guide = false;
                                this.needs_accessibility_permission_guide = false;
                                this.remote_permission_error = None;
                                this.enqueue_command(WorkbenchCommand::RefreshScreen);
                                cx.notify();
                            }),
                            cx.listener(|this, _, _, cx| {
                                this.force_local_permission_modal = true;
                                request_permissions_refresh(true);
                                cx.notify();
                            }),
                        ))
                    } else {
                        vp
                    }
                },
            )
            .into_any_element()
    }

    fn render_agent_cursors_overlay(
        &self,
        display_spec: &DisplayMappingSpec,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.active_agent_cursors.is_empty() {
            return None;
        }
        let frame_rect = self
            .viewport_bounds
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|b| {
                compute_rendered_image_rect(
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    display_spec.logical_width,
                    display_spec.logical_height,
                    self.fit_mode,
                )
            });

        let ai_count = self
            .active_agent_cursors
            .iter()
            .filter(|c| !c.is_human)
            .count();

        let mut layer = div().absolute().inset_0();
        if let Some(rect) = frame_rect {
            for (idx, cursor) in self.active_agent_cursors.iter().take(16).enumerate() {
                let pin_x = rect.x + cursor.nx.clamp(0.0, 1.0) * rect.width;
                let pin_y = rect.y + cursor.ny.clamp(0.0, 1.0) * rect.height;
                let pin_color = if cursor.is_human { 0x38BDF8 } else { pal.accent };
                let label = if cursor.label.trim().is_empty() {
                    if cursor.is_human {
                        "Human".to_string()
                    } else {
                        "AI Agent".to_string()
                    }
                } else {
                    cursor.label.clone()
                };
                let action_badge = cursor
                    .active_action
                    .as_deref()
                    .or(cursor.badge.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                layer = layer.child(
                    div()
                        .id(("wb-agent-cursor", idx))
                        .absolute()
                        .left(px(pin_x))
                        .top(px(pin_y))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded(px(999.0))
                                .bg(rgb(pin_color))
                                .border_1()
                                .border_color(rgb(0xFFFFFF))
                                .shadow_lg(),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(rgba(0x0B1120E6))
                                .border_1()
                                .border_color(rgb(pin_color))
                                .shadow_lg()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xF8FAFC))
                                        .child(label),
                                )
                                .when_some(action_badge, |pill, act| {
                                    pill.child(
                                        div()
                                            .px(px(4.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                pin_color, 0.28,
                                            ))
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xE2E8F0))
                                            .child(act),
                                    )
                                }),
                        ),
                );
            }
        }

        if ai_count > 0 {
            let status_text = if lang.starts_with("zh") {
                format!("AI 控制中 ({ai_count})")
            } else {
                format!("AI Active ({ai_count})")
            };
            layer = layer.child(
                div()
                    .id("wb-ai-takeover-banner")
                    .absolute()
                    .top(px(52.0))
                    .left(px(12.0))
                    .px(px(9.0))
                    .py(px(4.5))
                    .rounded(px(999.0))
                    .bg(rgba(0x0B1120E8))
                    .border_1()
                    .border_color(rgb(pal.accent))
                    .shadow_lg()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded(px(999.0))
                            .bg(rgb(pal.accent)),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(status_text),
                    )
                    .child(
                        div()
                            .id("wb-ai-kill-switch-btn")
                            .cursor_pointer()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(rgb(pal.danger))
                            .hover(|s| s.opacity(0.9))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.trigger_kill_switch_takeover();
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "接管控制", "Take Over")),
                    ),
            );
        }

        Some(layer.into_any_element())
    }

    fn render_capabilities_hud_pills(
        &self,
        pal: &TdesktopThemePalette,
        lang: &str,
    ) -> Option<AnyElement> {
        let caps = self.host_capabilities.as_ref()?;
        let is_zh = lang.starts_with("zh");
        let cap_pill = |id: &'static str, label: &'static str, supported: bool| {
            let dot_color = if supported { 0x22C55E } else { 0x64748B };
            div()
                .id(id)
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(999.0))
                .bg(if supported {
                    rgba(0x0B1120DC)
                } else {
                    rgba(0x0B1120A8)
                })
                .border_1()
                .border_color(if supported {
                    rgba(0x22C55E55)
                } else {
                    rgba(0xFFFFFF1E)
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .w(px(5.5))
                        .h(px(5.5))
                        .rounded(px(999.0))
                        .bg(rgb(dot_color)),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if supported { 0xE2E8F0 } else { 0x94A3B8 }))
                        .child(label),
                )
        };

        let active_backend_label: String = caps
            .active_cua_backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| "Fabushi Native CUA 2.0".to_string());
        let is_sidecar_backend = active_backend_label
            .to_ascii_lowercase()
            .contains("cua-driver");

        let ax_label: &'static str = match caps.os.to_ascii_lowercase().as_str() {
            "macos" | "darwin" => "AX",
            "windows" => "UIA",
            "linux" => "AT-SPI",
            _ => "AX/UIA/AT-SPI",
        };
        let bg_input_supported =
            caps.background_input.supported || caps.background_pixel_input_supported;
        let window_capture_supported =
            caps.single_window_capture_supported || caps.window_capture.supported;
        let focus_restore_supported = caps.focus_auto_restore_supported;

        let limitation_hint = caps
            .background_input
            .limitation
            .as_deref()
            .filter(|_| !bg_input_supported)
            .or_else(|| caps.a11y.limitation.as_deref().filter(|_| !caps.a11y.supported))
            .or_else(|| {
                caps.window_capture
                    .limitation
                    .as_deref()
                    .filter(|_| !window_capture_supported)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let mut truncated: String = s.chars().take(52).collect();
                if s.chars().count() > 52 {
                    truncated.push('…');
                }
                truncated
            });

        let status_banner_text: Option<&'static str> = if bg_input_supported {
            Some(if is_zh {
                "Fabushi 后台非侵入控制 · AI 在后台直接操作窗口，不抢占焦点、不移动光标；需短暂前台提权时自动还原焦点与光标"
            } else {
                "Fabushi background control · AI operates windows without stealing focus or moving your cursor, and auto-restores focus on brief foreground escalation"
            })
        } else if focus_restore_supported {
            Some(if is_zh {
                "Fabushi 焦点保护模式 · 短暂前台操作完成后自动还原您之前的窗口与光标"
            } else {
                "Fabushi focus protection · Automatically restores your prior window and cursor after brief foreground actions"
            })
        } else {
            None
        };

        let bottom_offset = if self.stream_settings.privacy_screen {
            46.0
        } else {
            12.0
        };
        let hint_prefix = if is_zh { "限制: " } else { "Limit: " };

        Some(
            div()
                .id("wb-cua-capabilities-pills")
                .absolute()
                .bottom(px(bottom_offset))
                .left(px(12.0))
                .right(px(12.0))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(4.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when_some(status_banner_text, |col, banner| {
                    col.child(
                        div()
                            .id("wb-cua-bg-status-banner")
                            .max_w(px(640.0))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(8.0))
                            .bg(rgba(0x0B1120E0))
                            .border_1()
                            .border_color(if bg_input_supported {
                                rgba(0x22C55E44)
                            } else {
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.35)
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(if bg_input_supported {
                                        0x22C55E
                                    } else {
                                        pal.accent
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(rgb(0xE2E8F0))
                                    .child(banner),
                            ),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .id("wb-cap-backend")
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(999.0))
                                .bg(rgba(0x0B1120E6))
                                .border_1()
                                .border_color(if is_sidecar_backend {
                                    rgba(0x38BDF866)
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.5)
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .w(px(5.5))
                                        .h(px(5.5))
                                        .rounded(px(999.0))
                                        .bg(rgb(if is_sidecar_backend {
                                            0x38BDF8
                                        } else {
                                            pal.accent
                                        })),
                                )
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xF8FAFC))
                                        .child(active_backend_label),
                                ),
                        )
                        .child(cap_pill("wb-cap-ax", ax_label, caps.a11y.supported))
                        .child(cap_pill(
                            "wb-cap-bg",
                            if is_zh { "后台输入" } else { "BG Input" },
                            bg_input_supported,
                        ))
                        .child(cap_pill(
                            "wb-cap-win-cap",
                            if is_zh {
                                "单窗截图"
                            } else {
                                "Window Capture"
                            },
                            window_capture_supported,
                        ))
                        .child(cap_pill(
                            "wb-cap-focus-restore",
                            if is_zh {
                                "焦点还原"
                            } else {
                                "Focus Auto-Restore"
                            },
                            focus_restore_supported,
                        ))
                        .child(cap_pill(
                            "wb-cap-vm",
                            "LocalVM",
                            caps.local_vm.supported,
                        ))
                        .when_some(limitation_hint, |row, hint| {
                            row.child(
                                div()
                                    .id("wb-cap-limitation-pill")
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(rgba(0x0B1120DC))
                                    .border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        pal.accent, 0.35,
                                    ))
                                    .text_size(px(9.5))
                                    .text_color(rgb(0xCBD5E1))
                                    .child(format!("{hint_prefix}{hint}")),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_terminal_pane(&self) -> AnyElement {
        if let Some(term) = self.terminal_view.as_ref() {
            div()
                .id("wb-pty-view-host")
                .flex_1()
                .min_h(px(0.0))
                .p(px(10.0))
                .flex()
                .flex_col()
                .child(term.clone())
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        }
    }
}

pub(crate) fn parent_path(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "~" {
        return "~".to_string();
    }
    match trimmed.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
        None => "~".to_string(),
    }
}

pub(crate) fn join_remote_path(base: &str, child: &str) -> String {
    if child.starts_with('/') {
        return child.to_string();
    }
    let clean_base = base.trim_end_matches('/');
    if clean_base.is_empty() {
        child.to_string()
    } else {
        format!("{clean_base}/{child}")
    }
}

impl Default for ComputerWorkbench {
    fn default() -> Self {
        Self::new("Dev-Workstation-01".to_string())
    }
}

impl Render for ComputerWorkbench {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active_tab == WorkbenchTab::RemoteTerminal {
            self.ensure_terminal_view(cx);
        }
        self.ensure_permission_poll_loop(cx);
        let pal = self.palette;
        let lang = self.language_id.clone();
        let dev = self.device.clone();
        let active_tab = self.active_tab;

        div()
            .id("computer-workbench-root")
            .relative()
            .size_full()
            .bg(rgb(0x050811))
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(active_tab != WorkbenchTab::DesktopScreen, |col| {
                col.child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .bg(rgb(0x0B1120))
                        .border_b_1()
                        .border_color(rgba(0xFFFFFF18))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(remote_viewer::hud_bar::render_floating_hud(
                            self, &pal, &lang, cx,
                        )),
                )
            })
            .child(match active_tab {
                WorkbenchTab::DesktopScreen => self.render_screen_pane(&pal, &lang, &dev, cx),
                WorkbenchTab::RemoteTerminal => self.render_terminal_pane(),
                WorkbenchTab::RemoteFiles => {
                    remote_viewer::file_drawer::render_files_workspace_pane(self, &pal, &lang, cx)
                }
            })
            .when_some(self.toast_message.as_ref(), |root, (msg, is_err)| {
                let border = if *is_err { pal.danger } else { pal.accent };
                root.child(
                    div()
                        .id("wb-floating-toast")
                        .absolute()
                        .bottom(px(16.0))
                        .right(px(16.0))
                        .max_w(px(420.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(9.0))
                        .bg(rgba(0x0B1120EE))
                        .border_1()
                        .border_color(rgb(border))
                        .shadow_lg()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.clear_toast();
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xF8FAFC))
                                .child(msg.clone()),
                        )
                        .child(div().text_xs().text_color(rgb(0x94A3B8)).child("×")),
                )
            })
    }
}
