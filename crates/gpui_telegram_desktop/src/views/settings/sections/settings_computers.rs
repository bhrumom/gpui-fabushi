//! Fabushi Remote Control Hub & Settings Computers Section.
//!
//! Renders either:
//! - Full-bleed **Fabushi Remote Hub** (`standalone_mode == true`, mounted directly inside
//!   `ActiveWorkspacePanel::RemoteComputers` beside the 52px `PageRail`), or
//! - Clean native **Settings -> This Computer -> Computers** page (`standalone_mode == false`,
//!   zero nested sidebar, zero duplicate close button, zero trapped scrolling).

#[path = "remote_hub/mod.rs"]
pub(crate) mod remote_hub;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::remote_control_contracts::{
    AssistCodeMode, AssistStartRequest, McpOAuthGrantSummaryDto, RemoteAssistConfigDto,
    RemoteControlMode, RemoteSessionDto,
};
use gpui_telegram_proto::{
    CloudAuthMethod, ComputerNodeDto, ComputerRunPolicy, TailnetNodeStatus, TailnetPeerLiveState,
    TailnetRelayMode, UpdateComputerPolicyRequest, UpsertCloudComputerRequest,
};

pub use self::remote_hub::{
    RemoteDeviceFilter, compute_grid_columns, format_assist_expiry_countdown,
    format_last_seen_relative, parse_assist_invite_paste, policy_description,
};
use crate::app::cli_installer::CliInstallStatus;
use crate::components::macos_permission_modal::render_gemini_permission_modal;
use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    MacPermissionsSnapshot, ScreenPermissionState, cached_permissions_snapshot,
    clear_active_permission_setup, has_active_permission_setup, permissions_event_notify,
    permissions_snapshot_generation, request_permissions_refresh,
};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::decode_data_url_image;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SettingsComputersPage {
    #[default]
    Overview,
    Detail(String),
    CloudForm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsComputersTab {
    #[default]
    MyDevices,
    RemoteAssist,
    CloudComputers,
    AiMcpHub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssistInputField {
    #[default]
    None,
    CustomCode,
    TargetAssistId,
    TargetAccessCode,
    HubSearch,
    QuickConnectId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClientPreset {
    Antigravity,
    Claude,
    Cursor,
    VsCode,
}

impl McpClientPreset {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Claude => "Claude",
            Self::Cursor => "Cursor",
            Self::VsCode => "VS Code",
        }
    }
}

pub fn format_assist_id_display(assist_id: &str) -> String {
    let digits: String = assist_id.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 9 {
        format!("{} {} {}", &digits[0..3], &digits[3..6], &digits[6..9])
    } else if assist_id.trim().is_empty() {
        "--- --- ---".to_string()
    } else {
        assist_id.to_string()
    }
}

pub fn is_valid_custom_assist_code(code: &str) -> bool {
    let trimmed = code.trim();
    let len = trimmed.len();
    (8..=16).contains(&len) && trimmed.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn build_mcp_client_config_json(preset: McpClientPreset, endpoint_url: &str) -> String {
    let url = if endpoint_url.trim().is_empty() {
        "https://mcp.ombhrum.com/mcp"
    } else {
        endpoint_url.trim()
    };
    match preset {
        McpClientPreset::Antigravity => serde_json::json!({
            "mcpServers": {
                "fabushi": {
                    "serverUrl": url
                }
            }
        }),
        McpClientPreset::Claude => serde_json::json!({
            "mcpServers": {
                "fabushi": {
                    "type": "http",
                    "url": url
                }
            }
        }),
        McpClientPreset::Cursor => serde_json::json!({
            "mcpServers": {
                "fabushi": {
                    "url": url
                }
            }
        }),
        McpClientPreset::VsCode => serde_json::json!({
            "servers": {
                "fabushi": {
                    "type": "http",
                    "url": url
                }
            }
        }),
    }
    .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudFormField {
    #[default]
    None,
    DisplayName,
    Host,
    Port,
    Username,
    Credential,
    AgentUrl,
    Workdir,
}

#[derive(Debug, Clone)]
pub enum SettingsComputersEvent {
    SelectNode(String),
    BackToOverview,
    OpenCreateCloudModal,
    SaveCloudServer(UpsertCloudComputerRequest),
    UpdatePolicy {
        node_id: String,
        req: UpdateComputerPolicyRequest,
    },
    DeleteNode(String),
    TestNode(String),
    OpenRemoteWorkbench(String),
    OpenRemoteTerminal(String),
    RefreshComputers,
    RefreshAssistInfo,
    ResetAssistTempCode,
    SetAssistCustomCode(String),
    SetAssistAllow(bool),
    SetLocalAiControlEnabled(bool),
    ResumeRemoteControl,
    CopyAssistInvite {
        invite_text: String,
    },
    StartAssistConnect(AssistStartRequest),
    DisconnectAllRemoteControl,
    RefreshMcpGrants,
    RevokeMcpGrant(String),
    CopyMcpClientConfig {
        client_name: String,
        config_json: String,
    },
    RefreshCliStatus,
    InstallFabushiCli,
    OpenRemoteComputersHub,
    CopyText {
        label: String,
        text: String,
    },
    WakeDevice {
        node_id: String,
        mac_address: String,
    },
    CloseRequested,
    BackToSettings,
}

pub struct SettingsComputersSections {
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub standalone_mode: bool,
    /// Explicitly driven by `AppShell` and `SettingsRouter` so background poll loops
    /// stop completely (0.00 Hz) whenever Remote Hub / Settings -> Computers is hidden.
    pub panel_visible: bool,
    pub account_label: String,
    pub page: SettingsComputersPage,
    pub overview_tab: SettingsComputersTab,
    pub computers: Vec<ComputerNodeDto>,
    pub thumbnail_cache: HashMap<String, (String, Arc<gpui::Image>)>,
    pub tailnet_status: Option<TailnetNodeStatus>,
    pub known_bots: Vec<(u64, String)>,
    pub current_bot_id: Option<u64>,
    pub status_message: Option<String>,
    pub policy_menu_open: bool,
    pub device_picker_open: bool,
    pub bot_picker_open: bool,
    pub detail_more_open: bool,
    pub pending_event: Option<SettingsComputersEvent>,

    // Hub filtering, search, quick-connect, inline 2-step delete confirmation
    pub device_filter: RemoteDeviceFilter,
    pub hub_search_query: String,
    pub quick_connect_draft: String,
    pub input_hub_search: Option<Entity<TextInputController>>,
    pub input_quick_connect: Option<Entity<TextInputController>>,
    pub confirm_delete_node_id: Option<String>,

    // Separated Local AI control plane vs Inbound Remote Control plane state
    pub local_ai_control_enabled: bool,
    pub remote_kill_switch_engaged: bool,

    // Remote Control / Assist / AI MCP / CLI Hub state
    pub active_sessions: Vec<RemoteSessionDto>,
    pub assist_config: Option<RemoteAssistConfigDto>,
    pub assist_focus: AssistInputField,
    pub assist_custom_code_draft: String,
    pub assist_target_id_draft: String,
    pub assist_target_code_draft: String,
    pub assist_show_partner_code: bool,
    pub assist_connect_mode: RemoteControlMode,
    pub input_assist_custom_code: Option<Entity<TextInputController>>,
    pub input_assist_target_id: Option<Entity<TextInputController>>,
    pub input_assist_target_code: Option<Entity<TextInputController>>,
    pub mcp_endpoint_url: String,
    pub mcp_grants: Vec<McpOAuthGrantSummaryDto>,
    pub cli_status: Option<CliInstallStatus>,

    // Cloud Server Form state + TextInputControllers
    pub editing_node_id: Option<String>,
    pub form_focus: CloudFormField,
    pub form_session_gen: u64,
    pub form_name: String,
    pub form_host: String,
    pub form_port: String,
    pub form_username: String,
    pub form_auth_method: CloudAuthMethod,
    pub form_credential: String,
    pub form_agent_url: String,
    pub form_workdir: String,
    pub form_bind_to_current_bot: bool,

    pub input_name: Option<Entity<TextInputController>>,
    pub input_host: Option<Entity<TextInputController>>,
    pub input_port: Option<Entity<TextInputController>>,
    pub input_username: Option<Entity<TextInputController>>,
    pub input_credential: Option<Entity<TextInputController>>,
    pub input_agent_url: Option<Entity<TextInputController>>,
    pub input_workdir: Option<Entity<TextInputController>>,

    // macOS permission setup modal & live polling state
    pub permission_modal_open: bool,
    panel_visibility_notify: Arc<tokio::sync::Notify>,
    permission_poll_started: bool,
    assist_countdown_started: bool,
    last_perm_gen: u64,
    last_perm_screen_state: ScreenPermissionState,
    last_perm_ax_active: bool,
    last_perm_hud_visible: bool,
    last_perm_stale_screen: bool,
    last_perm_stale_ax: bool,
    last_perm_drag_seq: u64,
}

impl SettingsComputersSections {
    pub fn new_live(palette: TdesktopThemePalette, lang: &str) -> Self {
        Self {
            palette,
            language_id: lang.to_string(),
            standalone_mode: false,
            panel_visible: false,
            account_label: String::new(),
            page: SettingsComputersPage::Overview,
            overview_tab: SettingsComputersTab::MyDevices,
            computers: Vec::new(),
            thumbnail_cache: HashMap::new(),
            tailnet_status: None,
            known_bots: Vec::new(),
            current_bot_id: None,
            status_message: None,
            policy_menu_open: false,
            device_picker_open: false,
            bot_picker_open: false,
            detail_more_open: false,
            pending_event: None,
            device_filter: RemoteDeviceFilter::All,
            hub_search_query: String::new(),
            quick_connect_draft: String::new(),
            input_hub_search: None,
            input_quick_connect: None,
            confirm_delete_node_id: None,
            local_ai_control_enabled: true,
            remote_kill_switch_engaged: false,
            active_sessions: Vec::new(),
            assist_config: None,
            assist_focus: AssistInputField::None,
            assist_custom_code_draft: String::new(),
            assist_target_id_draft: String::new(),
            assist_target_code_draft: String::new(),
            assist_show_partner_code: false,
            assist_connect_mode: RemoteControlMode::Desktop,
            input_assist_custom_code: None,
            input_assist_target_id: None,
            input_assist_target_code: None,
            mcp_endpoint_url: "https://mcp.ombhrum.com/mcp".to_string(),
            mcp_grants: Vec::new(),
            cli_status: None,
            editing_node_id: None,
            form_focus: CloudFormField::None,
            form_session_gen: 0,
            form_name: String::new(),
            form_host: String::new(),
            form_port: "22".to_string(),
            form_username: "root".to_string(),
            form_auth_method: CloudAuthMethod::SshPassword,
            form_credential: String::new(),
            form_agent_url: String::new(),
            form_workdir: "/workspace".to_string(),
            form_bind_to_current_bot: false,
            input_name: None,
            input_host: None,
            input_port: None,
            input_username: None,
            input_credential: None,
            input_agent_url: None,
            input_workdir: None,
            permission_modal_open: false,
            panel_visibility_notify: Arc::new(tokio::sync::Notify::new()),
            permission_poll_started: false,
            assist_countdown_started: false,
            last_perm_gen: 0,
            last_perm_screen_state: ScreenPermissionState::NotGranted,
            last_perm_ax_active: false,
            last_perm_hud_visible: false,
            last_perm_stale_screen: false,
            last_perm_stale_ax: false,
            last_perm_drag_seq: 0,
        }
    }

    /// Updates explicit panel visibility from `AppShell` / `SettingsRouter`.
    /// When hidden (`false`), wakes and stops both permission-probe and assist-countdown tasks
    /// completely (`0.00 Hz`) and expires transient setup windows. When shown (`true`), performs
    /// a single on-enter permission check if needed and re-arms active UI loops.
    pub fn set_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        let changed = self.panel_visible != visible;
        self.panel_visible = visible;
        if changed {
            self.panel_visibility_notify.notify_waiters();
        }
        if visible {
            if changed
                && cfg!(target_os = "macos")
                && !cfg!(test)
                && std::env::var_os("GPUI_OFFLINE_TEST").is_none()
            {
                let snap = cached_permissions_snapshot();
                if snap.any_missing() || snap.hud_visible {
                    request_permissions_refresh(true);
                }
            }
            self.ensure_permission_poll_loop(cx);
            self.ensure_assist_countdown_ticker(cx);
        } else if !self.permission_modal_open {
            clear_active_permission_setup();
        }
    }

    pub(crate) fn should_keep_permission_poll_alive(&self, snap: &MacPermissionsSnapshot) -> bool {
        self.panel_visible || self.permission_modal_open || snap.hud_visible
    }

    pub(crate) fn should_run_assist_countdown(&self) -> bool {
        self.panel_visible
            && self.standalone_mode
            && self.page == SettingsComputersPage::Overview
            && self.overview_tab == SettingsComputersTab::RemoteAssist
            && self.assist_config.as_ref().is_some_and(|c| {
                c.code_mode == AssistCodeMode::Temporary && c.expires_at_ms.is_some()
            })
    }

    fn ensure_permission_poll_loop(&mut self, cx: &mut Context<Self>) {
        let init_snap = cached_permissions_snapshot();
        if self.permission_poll_started
            || !cfg!(target_os = "macos")
            || cfg!(test)
            || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
            || !self.should_keep_permission_poll_alive(&init_snap)
        {
            return;
        }
        self.permission_poll_started = true;
        self.last_perm_gen = permissions_snapshot_generation();
        self.last_perm_screen_state = init_snap.screen_state;
        self.last_perm_ax_active = init_snap.accessibility_granted;
        self.last_perm_hud_visible = init_snap.hud_visible;
        self.last_perm_stale_screen = init_snap.stale_screen_suspected;
        self.last_perm_stale_ax = init_snap.stale_ax_suspected;
        self.last_perm_drag_seq = init_snap.last_drag_seq;
        if init_snap.any_missing() {
            request_permissions_refresh(true);
        }

        let perm_notify = permissions_event_notify();
        let vis_notify = Arc::clone(&self.panel_visibility_notify);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            enum PermWaitMode {
                Stop,
                ActiveSetup(Duration),
                ParkUntilEvent,
            }

            loop {
                let perm_fut = perm_notify.notified();
                let vis_fut = vis_notify.notified();
                tokio::pin!(perm_fut);
                tokio::pin!(vis_fut);
                perm_fut.as_mut().enable();
                vis_fut.as_mut().enable();

                let mode = weak
                    .update(app, |this, cx| {
                        let before_snap = cached_permissions_snapshot();
                        if !this.should_keep_permission_poll_alive(&before_snap) {
                            this.permission_poll_started = false;
                            return PermWaitMode::Stop;
                        }
                        let active_setup =
                            before_snap.hud_visible || has_active_permission_setup();
                        if active_setup {
                            request_permissions_refresh(false);
                        }
                        let snap = cached_permissions_snapshot();
                        let perm_gen = permissions_snapshot_generation();
                        if perm_gen != this.last_perm_gen
                            || snap.screen_state != this.last_perm_screen_state
                            || snap.accessibility_granted != this.last_perm_ax_active
                            || snap.hud_visible != this.last_perm_hud_visible
                            || snap.stale_screen_suspected != this.last_perm_stale_screen
                            || snap.stale_ax_suspected != this.last_perm_stale_ax
                            || snap.last_drag_seq != this.last_perm_drag_seq
                        {
                            this.last_perm_gen = perm_gen;
                            this.last_perm_screen_state = snap.screen_state;
                            this.last_perm_ax_active = snap.accessibility_granted;
                            this.last_perm_hud_visible = snap.hud_visible;
                            this.last_perm_stale_screen = snap.stale_screen_suspected;
                            this.last_perm_stale_ax = snap.stale_ax_suspected;
                            this.last_perm_drag_seq = snap.last_drag_seq;
                            cx.notify();
                        }
                        if active_setup {
                            PermWaitMode::ActiveSetup(Duration::from_millis(1_500))
                        } else {
                            PermWaitMode::ParkUntilEvent
                        }
                    })
                    .unwrap_or(PermWaitMode::Stop);

                match mode {
                    PermWaitMode::Stop => break,
                    PermWaitMode::ActiveSetup(delay) => {
                        let timer = std::pin::pin!(app.background_executor().timer(delay));
                        let event_fut = futures::future::select(perm_fut, vis_fut);
                        let _ = futures::future::select(timer, event_fut).await;
                    }
                    PermWaitMode::ParkUntilEvent => {
                        let _ = futures::future::select(perm_fut, vis_fut).await;
                    }
                }
            }
        })
        .detach();
    }

    fn ensure_assist_countdown_ticker(&mut self, cx: &mut Context<Self>) {
        if self.assist_countdown_started
            || cfg!(test)
            || std::env::var_os("GPUI_OFFLINE_TEST").is_some()
            || !self.should_run_assist_countdown()
        {
            return;
        }
        self.assist_countdown_started = true;
        let vis_notify = Arc::clone(&self.panel_visibility_notify);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let vis_fut = vis_notify.notified();
                tokio::pin!(vis_fut);
                vis_fut.as_mut().enable();
                let timer = std::pin::pin!(app.background_executor().timer(Duration::from_secs(1)));
                let _ = futures::future::select(timer, vis_fut).await;
                let keep = weak
                    .update(app, |this, cx| {
                        if this.should_run_assist_countdown() {
                            cx.notify();
                            true
                        } else {
                            this.assist_countdown_started = false;
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, lang: &str) {
        self.language_id = lang.to_string();
    }

    pub fn sync_computers(&mut self, computers: Vec<ComputerNodeDto>) {
        self.thumbnail_cache
            .retain(|nid, _| computers.iter().any(|c| c.node_id == *nid));
        for node in &computers {
            // Never cache a self-screenshot thumbnail for This Device (eliminates hall-of-mirrors).
            if node.is_current_device {
                self.thumbnail_cache.remove(&node.node_id);
                continue;
            }
            match node.latest_frame_data_url.as_deref() {
                Some(url) if !url.is_empty() => {
                    let unchanged = self
                        .thumbnail_cache
                        .get(&node.node_id)
                        .is_some_and(|(cached_url, _)| cached_url == url);
                    if !unchanged {
                        if let Some(img) = decode_data_url_image(url) {
                            self.thumbnail_cache
                                .insert(node.node_id.clone(), (url.to_string(), img));
                        }
                    }
                }
                _ => {
                    self.thumbnail_cache.remove(&node.node_id);
                }
            }
        }
        self.computers = computers;
    }

    pub fn sync_account_label(&mut self, label: String) {
        self.account_label = label;
    }

    pub fn sync_tailnet_status(&mut self, status: Option<TailnetNodeStatus>) {
        self.tailnet_status = status;
    }

    pub fn sync_known_bots(&mut self, bots: Vec<(u64, String)>, current_bot_id: Option<u64>) {
        self.known_bots = bots;
        self.current_bot_id = current_bot_id;
    }

    pub fn sync_active_sessions(&mut self, sessions: Vec<RemoteSessionDto>) {
        self.active_sessions = sessions;
    }

    pub fn sync_assist_config(&mut self, config: Option<RemoteAssistConfigDto>) {
        self.assist_config = config;
    }

    pub fn sync_control_planes(
        &mut self,
        local_ai_enabled: bool,
        remote_kill_switch_engaged: bool,
    ) {
        self.local_ai_control_enabled = local_ai_enabled;
        self.remote_kill_switch_engaged = remote_kill_switch_engaged;
    }

    pub fn sync_mcp_grants(
        &mut self,
        endpoint_url: Option<String>,
        grants: Vec<McpOAuthGrantSummaryDto>,
    ) {
        if let Some(url) = endpoint_url.filter(|u| !u.trim().is_empty()) {
            self.mcp_endpoint_url = url;
        }
        self.mcp_grants = grants;
    }

    pub fn sync_cli_status(&mut self, status: Option<CliInstallStatus>) {
        self.cli_status = status;
    }

    pub fn set_overview_tab(&mut self, tab: SettingsComputersTab) {
        self.overview_tab = tab;
        self.assist_focus = AssistInputField::None;
        self.confirm_delete_node_id = None;
        match tab {
            SettingsComputersTab::RemoteAssist => {
                if self.assist_config.is_none() {
                    self.pending_event = Some(SettingsComputersEvent::RefreshAssistInfo);
                }
            }
            SettingsComputersTab::AiMcpHub => {
                if self.mcp_grants.is_empty() {
                    self.pending_event = Some(SettingsComputersEvent::RefreshMcpGrants);
                }
            }
            _ => {}
        }
    }

    pub fn formatted_assist_invite_text(&self) -> String {
        let cfg = self.assist_config.as_ref();
        let raw_id = cfg.map(|c| c.assist_id.as_str()).unwrap_or("");
        let id = format_assist_id_display(raw_id);
        let code = cfg
            .and_then(|c| c.current_code.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("------");
        if self.language_id.starts_with("zh") {
            format!("Fabushi 远程协助设备码: {id}  验证码: {code}")
        } else {
            format!("Fabushi Remote Assist ID: {id}  Code: {code}")
        }
    }

    pub(crate) fn emit_copy_text(&mut self, label: &str, text: &str, cx: &mut Context<Self>) {
        self.status_message = Some(format!(
            "{} {label}: {text}",
            tr_str(&self.language_id, "已复制", "Copied")
        ));
        self.pending_event = Some(SettingsComputersEvent::CopyText {
            label: label.to_string(),
            text: text.to_string(),
        });
        cx.notify();
    }

    pub fn submit_assist_custom_code(&mut self) -> bool {
        let code = self.assist_custom_code_draft.trim().to_string();
        if !is_valid_custom_assist_code(&code) {
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "自定义验证码需为 8-16 位数字或字母",
                    "Custom access code must be 8-16 alphanumeric characters",
                )
                .to_string(),
            );
            return false;
        }
        self.assist_focus = AssistInputField::None;
        self.status_message = None;
        self.pending_event = Some(SettingsComputersEvent::SetAssistCustomCode(code));
        true
    }

    pub fn submit_assist_connect(&mut self) -> bool {
        let digits: String = self
            .assist_target_id_draft
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let code = self.assist_target_code_draft.trim().to_string();
        if digits.len() != 9 || code.is_empty() {
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "请输入 9 位设备协助码和验证码",
                    "Please enter a 9-digit Assist ID and access code",
                )
                .to_string(),
            );
            return false;
        }
        self.assist_focus = AssistInputField::None;
        self.status_message = None;
        self.pending_event = Some(SettingsComputersEvent::StartAssistConnect(
            AssistStartRequest {
                assist_id: digits,
                access_code: code,
                requester_device_id: None,
                requester_name: None,
                requester_platform: None,
                mode: self.assist_connect_mode,
            },
        ));
        true
    }

    pub(crate) fn submit_quick_connect(&mut self) {
        let raw = self.quick_connect_draft.trim().to_string();
        if raw.is_empty() {
            return;
        }
        if let Some((id_digits, maybe_code)) = parse_assist_invite_paste(&raw) {
            self.assist_target_id_draft = format_assist_id_display(&id_digits);
            self.quick_connect_draft.clear();
            if let Some(code) = maybe_code {
                self.assist_target_code_draft = code;
                self.page = SettingsComputersPage::Overview;
                self.overview_tab = SettingsComputersTab::RemoteAssist;
                self.submit_assist_connect();
                return;
            }
            self.page = SettingsComputersPage::Overview;
            self.overview_tab = SettingsComputersTab::RemoteAssist;
            self.assist_focus = AssistInputField::TargetAccessCode;
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "已填入 9 位协助码，请输入对方验证码以连接",
                    "Prefilled 9-digit Assist ID — enter the access code to connect",
                )
                .to_string(),
            );
        } else {
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "请输入有效的 9 位设备协助码或粘贴完整邀请文本",
                    "Enter a valid 9-digit Assist ID or paste a full invite message",
                )
                .to_string(),
            );
        }
    }

    pub fn trigger_copy_mcp_preset(&mut self, preset: McpClientPreset) {
        let json = build_mcp_client_config_json(preset, &self.mcp_endpoint_url);
        let name = preset.display_name().to_string();
        self.status_message = Some(format!(
            "{} {}",
            tr_str(&self.language_id, "已复制 MCP 配置：", "Copied MCP config for"),
            name
        ));
        self.pending_event = Some(SettingsComputersEvent::CopyMcpClientConfig {
            client_name: name,
            config_json: json,
        });
    }

    pub fn open_overview(&mut self) {
        self.page = SettingsComputersPage::Overview;
        self.form_focus = CloudFormField::None;
        self.assist_focus = AssistInputField::None;
        self.policy_menu_open = false;
        self.device_picker_open = false;
        self.bot_picker_open = false;
        self.detail_more_open = false;
        self.confirm_delete_node_id = None;
    }

    pub fn open_detail(&mut self, node_id: &str) {
        self.page = SettingsComputersPage::Detail(node_id.to_string());
        self.form_focus = CloudFormField::None;
        self.assist_focus = AssistInputField::None;
        self.policy_menu_open = false;
        self.device_picker_open = false;
        self.bot_picker_open = false;
        self.detail_more_open = false;
        self.confirm_delete_node_id = None;
    }

    pub fn open_cloud_form(
        &mut self,
        bind_bot_id: Option<u64>,
        edit_node: Option<&ComputerNodeDto>,
    ) {
        self.page = SettingsComputersPage::CloudForm;
        self.form_focus = CloudFormField::DisplayName;
        self.form_session_gen = self.form_session_gen.wrapping_add(1);
        self.assist_focus = AssistInputField::None;
        self.policy_menu_open = false;
        self.device_picker_open = false;
        self.bot_picker_open = false;
        self.detail_more_open = false;
        self.confirm_delete_node_id = None;
        if let Some(id) = bind_bot_id {
            self.current_bot_id = Some(id);
            self.form_bind_to_current_bot = true;
        } else {
            self.form_bind_to_current_bot = false;
        }

        if let Some(node) = edit_node {
            self.editing_node_id = Some(node.node_id.clone());
            self.form_name = node.display_name.clone();
            self.form_host = node.host.clone().unwrap_or_else(|| node.ip_address.clone());
            self.form_port = node.ssh_port.unwrap_or(22).to_string();
            self.form_username = node.ssh_username.clone().unwrap_or_else(|| "root".to_string());
            self.form_auth_method = node.auth_method.unwrap_or(CloudAuthMethod::SshPassword);
            self.form_credential.clear();
            self.form_agent_url = node.agent_endpoint_url.clone().unwrap_or_default();
            self.form_workdir = node.workdir.clone().unwrap_or_else(|| "/workspace".to_string());
        } else {
            self.editing_node_id = None;
            self.form_name.clear();
            self.form_host.clear();
            self.form_port = "22".to_string();
            self.form_username = "root".to_string();
            self.form_auth_method = CloudAuthMethod::SshPassword;
            self.form_credential.clear();
            self.form_agent_url.clear();
            self.form_workdir = "/workspace".to_string();
        }
    }

    pub fn take_event(&mut self) -> Option<SettingsComputersEvent> {
        self.pending_event.take()
    }

    pub(crate) fn policy_label(policy: ComputerRunPolicy, lang: &str) -> &'static str {
        if lang.starts_with("zh") {
            policy.label_zh()
        } else {
            policy.label_en()
        }
    }

    pub(crate) fn node_endpoint(node: &ComputerNodeDto) -> String {
        let host_opt = node
            .host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ip = node.ip_address.trim();
        match (node.kind, host_opt) {
            (gpui_telegram_proto::ComputerNodeKind::LocalDevice, Some(ts_ip))
                if !ip.is_empty() && ts_ip != ip =>
            {
                format!("{ts_ip} · {ip}")
            }
            (_, Some(h)) => h.to_string(),
            (_, None) => ip.to_string(),
        }
    }

    pub(crate) fn find_tailnet_peer(&self, node: &ComputerNodeDto) -> Option<&TailnetPeerLiveState> {
        let ts = self.tailnet_status.as_ref()?;
        ts.peers.iter().find(|p| {
            p.node_id == node.node_id
                || node
                    .device_id
                    .as_deref()
                    .is_some_and(|did| !did.is_empty() && p.device_id == did)
        })
    }

    pub(crate) fn is_node_online(&self, node: &ComputerNodeDto) -> bool {
        node.online
            || node.derp_connected
            || self.find_tailnet_peer(node).is_some_and(|p| p.online)
    }

    pub(crate) fn node_latency_ms(&self, node: &ComputerNodeDto) -> Option<u32> {
        self.find_tailnet_peer(node)
            .and_then(|p| p.rtt_ms)
            .or(node.latency_ms)
    }

    pub(crate) fn relay_mode_label(mode: TailnetRelayMode, lang: &str) -> &'static str {
        if lang.starts_with("zh") {
            mode.label_zh()
        } else {
            mode.label_en()
        }
    }

    pub(crate) fn format_peer_transport(peer: &TailnetPeerLiveState, lang: &str) -> String {
        let mode = Self::relay_mode_label(peer.relay_mode, lang);
        match peer.rtt_ms {
            Some(ms) => format!("{mode} · {ms}ms"),
            None => mode.to_string(),
        }
    }

    fn render_overview(
        &self,
        avail_w: f32,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .when_some(self.status_message.as_ref(), |col, msg| {
                col.child(
                    div()
                        .px(px(12.0))
                        .py(px(9.0))
                        .rounded(px(9.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.28))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_primary))
                        .child(msg.clone()),
                )
            });

        content = match self.overview_tab {
            SettingsComputersTab::MyDevices => {
                content.child(self.render_my_devices_tab(avail_w, pal, lang, cx))
            }
            SettingsComputersTab::RemoteAssist => {
                content.child(self.render_remote_assist_tab(pal, lang, cx))
            }
            SettingsComputersTab::CloudComputers => {
                content.child(self.render_cloud_computers_tab(avail_w, pal, lang, cx))
            }
            SettingsComputersTab::AiMcpHub => {
                content.child(self.render_ai_mcp_hub_tab(pal, lang, cx))
            }
        };

        content.into_any_element()
    }
}

impl Render for SettingsComputersSections {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.panel_visible = true;
        self.ensure_form_inputs(cx);
        self.ensure_permission_poll_loop(cx);
        self.ensure_assist_countdown_ticker(cx);
        let pal = self.palette;
        let lang = self.language_id.clone();

        // Embedded inside Settings -> This Computer -> Computers:
        // Render clean native Settings page (zero nested sidebar, zero duplicate close button, zero scroll trap).
        if !self.standalone_mode {
            let embedded_body: AnyElement = match self.page.clone() {
                SettingsComputersPage::Overview => self.render_embedded_settings_page(pal, &lang, cx),
                SettingsComputersPage::Detail(node_id) => {
                    self.render_detail(&node_id, pal, &lang, cx)
                }
                SettingsComputersPage::CloudForm => self.render_cloud_form(pal, &lang, cx),
            };
            return div()
                .relative()
                .w_full()
                .flex()
                .flex_col()
                .child(embedded_body)
                .when(self.permission_modal_open && cfg!(target_os = "macos"), |el| {
                    let snap = cached_permissions_snapshot();
                    el.child(render_gemini_permission_modal(
                        &snap,
                        pal,
                        &lang,
                        cx.listener(|this, _, _, cx| {
                            this.permission_modal_open = false;
                            cx.notify();
                        }),
                        cx.listener(|this, _, _, cx| {
                            this.permission_modal_open = false;
                            cx.notify();
                        }),
                    ))
                })
                .into_any_element();
        }

        // Full-bleed Fabushi Remote Hub workspace (`ActiveWorkspacePanel::RemoteComputers`):
        let vp_w = f32::from(window.viewport_size().width);
        let avail_w = if vp_w > 0.0 {
            (vp_w - 52.0 - 200.0 - 44.0).max(320.0)
        } else {
            980.0
        };
        let is_overview = self.page == SettingsComputersPage::Overview;
        let page_view = match self.page.clone() {
            SettingsComputersPage::Overview => self.render_overview(avail_w, pal, &lang, cx),
            SettingsComputersPage::Detail(node_id) => self.render_detail(&node_id, pal, &lang, cx),
            SettingsComputersPage::CloudForm => self.render_cloud_form(pal, &lang, cx),
        };

        div()
            .id("fabushi-remote-hub-root")
            .relative()
            .size_full()
            .bg(rgb(pal.window_bg))
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(self.render_hub_sidebar(pal, &lang, cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.render_hub_header(pal, &lang, cx))
                    .child(
                        div()
                            .id("fabushi-remote-content-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .overflow_y_scroll()
                            .when(is_overview, |el| el.p(px(20.0)))
                            .child(page_view),
                    ),
            )
            .when(self.permission_modal_open && cfg!(target_os = "macos"), |el| {
                let snap = cached_permissions_snapshot();
                el.child(render_gemini_permission_modal(
                    &snap,
                    pal,
                    &lang,
                    cx.listener(|this, _, _, cx| {
                        this.permission_modal_open = false;
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.permission_modal_open = false;
                        cx.notify();
                    }),
                ))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn test_smart_assist_invite_paste_extraction() {
        let zh = "Fabushi 远程协助设备码: 482 910 375  验证码: 123456";
        assert_eq!(
            parse_assist_invite_paste(zh),
            Some(("482910375".to_string(), Some("123456".to_string())))
        );

        let en = "Fabushi Remote Assist ID: 482 910 375\nCode: Xy99Ab12";
        assert_eq!(
            parse_assist_invite_paste(en),
            Some(("482910375".to_string(), Some("Xy99Ab12".to_string())))
        );

        let id_only = "482-910-375";
        assert_eq!(
            parse_assist_invite_paste(id_only),
            Some(("482910375".to_string(), None))
        );
    }

    #[std::prelude::v1::test]
    fn test_expiry_countdown_policy_desc_and_responsive_columns() {
        let now = 1_700_000_000_000i64;
        assert_eq!(
            format_assist_expiry_countdown(now + 125_000, now, "zh-CN"),
            "有效 02:05"
        );
        assert_eq!(
            format_assist_expiry_countdown(now - 1_000, now, "en"),
            "Expired — refresh"
        );
        assert_eq!(compute_grid_columns(500.0), 1);
        assert_eq!(compute_grid_columns(820.0), 2);
        assert_eq!(compute_grid_columns(1200.0), 3);

        assert_ne!(
            policy_description(ComputerRunPolicy::AskEveryTime, "zh-CN"),
            policy_description(ComputerRunPolicy::AlwaysAllowAuthorized, "zh-CN")
        );
        assert_ne!(
            policy_description(ComputerRunPolicy::AllowReadOnly, "en"),
            policy_description(ComputerRunPolicy::Disabled, "en")
        );
        assert_eq!(
            format_last_seen_relative(now - 7_200_000, now, "zh-CN"),
            "离线 · 2 小时前"
        );
        assert_eq!(
            format_last_seen_relative(now - 172_800_000, now, "en"),
            "Offline · 2d ago"
        );
    }

    #[std::prelude::v1::test]
    fn test_quick_connect_full_invite_and_human_readable_approval_ops() {
        let pal = TdesktopThemePalette::default();
        let mut sc = SettingsComputersSections::new_live(pal, "zh-CN");
        sc.quick_connect_draft = "Fabushi 远程协助设备码: 482 910 375  验证码: Pass2026".into();
        sc.submit_quick_connect();
        assert_eq!(sc.overview_tab, SettingsComputersTab::RemoteAssist);
        assert!(matches!(
            sc.take_event(),
            Some(SettingsComputersEvent::StartAssistConnect(ref req))
                if req.assist_id == "482910375" && req.access_code == "Pass2026"
        ));

        use crate::views::app_shell::shell_overlays_render::format_remote_op_human_readable;
        use gpui_telegram_proto::computer_contracts::RemoteComputerOp;
        let mouse_msg = format_remote_op_human_readable(
            &RemoteComputerOp::PointerEvent {
                action: "click".into(),
                button: Some("right".into()),
                nx: 0.5,
                ny: 0.25,
                display_id: Some(0),
                dx: None,
                dy: None,
                modifiers: vec![],
            },
            "zh-CN",
        );
        assert!(mouse_msg.contains("右键") && !mouse_msg.contains("Some("));
        let key_msg = format_remote_op_human_readable(
            &RemoteComputerOp::KeyEvent {
                action: "press".into(),
                key: Some("c".into()),
                scancode: None,
                text: None,
                modifiers: vec!["Meta".into()],
                macos_remap: Some(true),
            },
            "en",
        );
        assert!(key_msg.contains("Meta+c") && !key_msg.contains("None"));

        use gpui_telegram_proto::computer_contracts::{
            ActionTarget, ComputerNodeKind, InputDeliveryMode, StatePredicateDto,
            StatePredicateKind,
        };
        assert!(!format_remote_op_human_readable(&RemoteComputerOp::GetCapabilities, "en").is_empty());
        assert!(!format_remote_op_human_readable(&RemoteComputerOp::ListApps, "zh-CN").is_empty());
        let win_list_msg = format_remote_op_human_readable(
            &RemoteComputerOp::ListWindows { pid: Some(42) },
            "en",
        );
        assert!(win_list_msg.contains("42"));
        let win_state_msg = format_remote_op_human_readable(
            &RemoteComputerOp::GetWindowState {
                session_id: Some("s1".into()),
                pid: 42,
                window_id: Some(7),
                max_depth: Some(4),
                include_screenshot: Some(true),
                capture_mode: None,
                crop_bounds: None,
                since: None,
                query: None,
                tree_format: None,
                include_accessibility_tree: None,
                max_image_dimension: None,
            },
            "zh-CN",
        );
        assert!(win_state_msg.contains("42") && win_state_msg.contains("截图"));
        let targeted_msg = format_remote_op_human_readable(
            &RemoteComputerOp::TargetedAction {
                session_id: Some("s1".into()),
                target: ActionTarget::Window {
                    pid: 42,
                    window_id: 7,
                },
                delivery: InputDeliveryMode::Background,
                action: "press".into(),
                element_token: Some("s00000001:3".into()),
                x: None,
                y: None,
                end_x: None,
                end_y: None,
                scroll_x: None,
                scroll_y: None,
                text: None,
                key: None,
                modifiers: vec![],
                expected_frame_id: Some(1),
                som_id: None,
                capture_id: None,
                coord_space: None,
                include_post_screenshot: None,
                rich_action: None,
            },
            "en",
        );
        assert!(
            targeted_msg.contains("background")
                && targeted_msg.contains("press")
                && targeted_msg.contains("s00000001:3")
        );
        assert!(
            format_remote_op_human_readable(
                &RemoteComputerOp::InvokeMenu {
                    session_id: None,
                    pid: 42,
                    window_id: Some(7),
                    path: vec!["File".into(), "Save".into()],
                    delivery: InputDeliveryMode::Auto,
                },
                "en",
            )
            .contains("File > Save")
        );
        assert!(
            format_remote_op_human_readable(
                &RemoteComputerOp::WindowManage {
                    session_id: None,
                    pid: 42,
                    window_id: 7,
                    op: "maximize".into(),
                    x: None,
                    y: None,
                    width: None,
                    height: None,
                },
                "en",
            )
            .contains("maximize")
        );
        assert!(
            format_remote_op_human_readable(
                &RemoteComputerOp::LaunchApp {
                    target: "WeChat".into(),
                    args: vec![],
                    urls: vec![],
                },
                "zh-CN",
            )
            .contains("WeChat")
        );
        assert!(
            format_remote_op_human_readable(
                &RemoteComputerOp::KillApp {
                    pid: Some(42),
                    bundle_id: None,
                },
                "en",
            )
            .contains("42")
        );
        assert!(
            !format_remote_op_human_readable(
                &RemoteComputerOp::ClipboardRead { include_text: true },
                "en",
            )
            .is_empty()
        );
        assert!(
            format_remote_op_human_readable(
                &RemoteComputerOp::ClipboardWrite {
                    text: Some("hello".into()),
                    image_path: None,
                    file_path: None,
                },
                "en",
            )
            .contains("5 chars")
        );
        let verify_msg = format_remote_op_human_readable(
            &RemoteComputerOp::VerifyState {
                session_id: None,
                pid: 42,
                window_id: 7,
                predicates: vec![StatePredicateDto {
                    kind: StatePredicateKind::WindowExists,
                    ..Default::default()
                }],
                timeout_ms: Some(1000),
                stable_samples: Some(2),
                include_screenshot: None,
            },
            "en",
        );
        assert!(verify_msg.contains("1 predicates"));
        assert!(!format_remote_op_human_readable(&RemoteComputerOp::ListPresence, "en").is_empty());

        let vm_node = ComputerNodeDto {
            kind: ComputerNodeKind::LocalVm,
            os_name: "macOS 15 (Lume VM)".into(),
            ..Default::default()
        };
        assert_eq!(
            super::remote_hub::node_os_short_label(&vm_node, false, "en"),
            "macOS VM"
        );
    }

    #[std::prelude::v1::test]
    fn test_hidden_panel_stops_permission_and_assist_loops() {
        let pal = TdesktopThemePalette::default();
        let mut sc = SettingsComputersSections::new_live(pal, "zh-CN");
        let hidden_snap = cached_permissions_snapshot();

        // Hidden by default -> neither permission poller nor assist countdown should stay alive!
        assert!(!sc.panel_visible);
        assert!(!sc.should_keep_permission_poll_alive(&hidden_snap));

        sc.standalone_mode = true;
        sc.overview_tab = SettingsComputersTab::RemoteAssist;
        sc.assist_config = Some(RemoteAssistConfigDto {
            assist_id: "482910375".into(),
            allow_assist: true,
            code_mode: AssistCodeMode::Temporary,
            current_code: Some("123456".into()),
            expires_at_ms: Some(1_900_000_000_000),
        });
        assert!(
            !sc.should_run_assist_countdown(),
            "assist countdown MUST NOT tick while Remote Hub panel is hidden"
        );

        sc.panel_visible = true;
        assert!(sc.should_keep_permission_poll_alive(&hidden_snap));
        assert!(sc.should_run_assist_countdown());

        // Switching back to Chats (panel_visible=false) immediately disarms both loops.
        sc.panel_visible = false;
        assert!(!sc.should_keep_permission_poll_alive(&hidden_snap));
        assert!(!sc.should_run_assist_countdown());
    }
}
