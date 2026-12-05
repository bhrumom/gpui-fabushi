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
    AuthorizedControllerEntry, AuthorizedControllerKind, CloudAuthMethod, ComputerNodeDto,
    ComputerNodeKind, ComputerRunPolicy, TailnetNodeStatus, TailnetPeerLiveState, TailnetRelayMode,
    UpdateComputerPolicyRequest, UpsertCloudComputerRequest,
};

use crate::app::cli_installer::CliInstallStatus;
use crate::components::macos_permission_modal::{
    render_gemini_permission_modal, render_permission_rows_card,
};
use crate::components::ui::{
    TextInputController, delete_prev_word, pop_last_char, sanitize_paste_text,
};
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    ScreenPermissionState, cached_permissions_snapshot, hide_drag_hud,
    permissions_snapshot_generation, request_permissions_refresh,
};
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::{decode_data_url_image, render_ime_text_preview};
use crate::views::settings::settings_theme_ui::{
    settings_card, settings_container, settings_subsection_title,
};

const UU_BLUE: u32 = 0x1E6BFF;
const UU_BLUE_HOVER: u32 = 0x1557DB;
const UU_ONLINE_GREEN: u32 = 0x22C55E;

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
    CloseRequested,
    BackToSettings,
}

pub struct SettingsComputersSections {
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub standalone_mode: bool,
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

    // Remote Control / Assist / AI MCP / CLI Hub state
    pub active_sessions: Vec<RemoteSessionDto>,
    pub assist_config: Option<RemoteAssistConfigDto>,
    pub assist_focus: AssistInputField,
    pub assist_custom_code_draft: String,
    pub assist_target_id_draft: String,
    pub assist_target_code_draft: String,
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

    // macOS Gemini-style permission setup modal & live polling state
    pub permission_modal_open: bool,
    permission_poll_started: bool,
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
            active_sessions: Vec::new(),
            assist_config: None,
            assist_focus: AssistInputField::None,
            assist_custom_code_draft: String::new(),
            assist_target_id_draft: String::new(),
            assist_target_code_draft: String::new(),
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

    fn ensure_permission_poll_loop(&mut self, cx: &mut Context<Self>) {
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
        if init_snap.any_missing() {
            request_permissions_refresh(true);
        }

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut next_delay = Duration::from_millis(450);
            loop {
                app.background_executor().timer(next_delay).await;
                let delay_opt = weak
                    .update(app, |this, cx| {
                        let before_snap = cached_permissions_snapshot();
                        let perm_ui_visible = this.permission_modal_open
                            || (this.page == SettingsComputersPage::Overview
                                && this.overview_tab == SettingsComputersTab::MyDevices);
                        let needs_fast_poll =
                            (perm_ui_visible && before_snap.any_missing()) || before_snap.hud_visible;
                        if perm_ui_visible || before_snap.hud_visible {
                            if before_snap.any_missing() || before_snap.hud_visible {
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
                        }
                        if needs_fast_poll {
                            Duration::from_millis(450)
                        } else {
                            Duration::from_secs(10)
                        }
                    })
                    .ok();
                let Some(d) = delay_opt else {
                    break;
                };
                next_delay = d;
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
                mode: RemoteControlMode::Desktop,
            },
        ));
        true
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
    }

    pub fn open_detail(&mut self, node_id: &str) {
        self.page = SettingsComputersPage::Detail(node_id.to_string());
        self.form_focus = CloudFormField::None;
        self.assist_focus = AssistInputField::None;
        self.policy_menu_open = false;
        self.device_picker_open = false;
        self.bot_picker_open = false;
        self.detail_more_open = false;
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

    fn ensure_form_inputs(&mut self, cx: &mut Context<Self>) {
        if self.input_name.is_none() {
            self.input_name = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_host.is_none() {
            self.input_host = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_port.is_none() {
            self.input_port = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_username.is_none() {
            self.input_username = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_credential.is_none() {
            self.input_credential = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_agent_url.is_none() {
            self.input_agent_url = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_workdir.is_none() {
            self.input_workdir = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_assist_custom_code.is_none() {
            self.input_assist_custom_code = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_assist_target_id.is_none() {
            self.input_assist_target_id = Some(cx.new(|_| TextInputController::new()));
        }
        if self.input_assist_target_code.is_none() {
            self.input_assist_target_code = Some(cx.new(|_| TextInputController::new()));
        }
    }

    pub fn is_input_active(&self) -> bool {
        (self.page == SettingsComputersPage::CloudForm && self.form_focus != CloudFormField::None)
            || (self.page == SettingsComputersPage::Overview
                && self.overview_tab == SettingsComputersTab::RemoteAssist
                && self.assist_focus != AssistInputField::None)
    }

    fn active_controller(&self) -> Option<&Entity<TextInputController>> {
        if self.page == SettingsComputersPage::CloudForm {
            return match self.form_focus {
                CloudFormField::DisplayName => self.input_name.as_ref(),
                CloudFormField::Host => self.input_host.as_ref(),
                CloudFormField::Port => self.input_port.as_ref(),
                CloudFormField::Username => self.input_username.as_ref(),
                CloudFormField::Credential => self.input_credential.as_ref(),
                CloudFormField::AgentUrl => self.input_agent_url.as_ref(),
                CloudFormField::Workdir => self.input_workdir.as_ref(),
                CloudFormField::None => None,
            };
        }
        if self.page == SettingsComputersPage::Overview
            && self.overview_tab == SettingsComputersTab::RemoteAssist
        {
            return match self.assist_focus {
                AssistInputField::CustomCode => self.input_assist_custom_code.as_ref(),
                AssistInputField::TargetAssistId => self.input_assist_target_id.as_ref(),
                AssistInputField::TargetAccessCode => self.input_assist_target_code.as_ref(),
                AssistInputField::None => None,
            };
        }
        None
    }

    pub fn active_field_text(&self) -> &str {
        if self.page == SettingsComputersPage::CloudForm {
            return match self.form_focus {
                CloudFormField::DisplayName => &self.form_name,
                CloudFormField::Host => &self.form_host,
                CloudFormField::Port => &self.form_port,
                CloudFormField::Username => &self.form_username,
                CloudFormField::Credential => &self.form_credential,
                CloudFormField::AgentUrl => &self.form_agent_url,
                CloudFormField::Workdir => &self.form_workdir,
                CloudFormField::None => "",
            };
        }
        if self.page == SettingsComputersPage::Overview
            && self.overview_tab == SettingsComputersTab::RemoteAssist
        {
            return match self.assist_focus {
                AssistInputField::CustomCode => &self.assist_custom_code_draft,
                AssistInputField::TargetAssistId => &self.assist_target_id_draft,
                AssistInputField::TargetAccessCode => &self.assist_target_code_draft,
                AssistInputField::None => "",
            };
        }
        ""
    }

    fn active_field_mut(&mut self) -> Option<&mut String> {
        if self.page == SettingsComputersPage::CloudForm {
            return match self.form_focus {
                CloudFormField::DisplayName => Some(&mut self.form_name),
                CloudFormField::Host => Some(&mut self.form_host),
                CloudFormField::Port => Some(&mut self.form_port),
                CloudFormField::Username => Some(&mut self.form_username),
                CloudFormField::Credential => Some(&mut self.form_credential),
                CloudFormField::AgentUrl => Some(&mut self.form_agent_url),
                CloudFormField::Workdir => Some(&mut self.form_workdir),
                CloudFormField::None => None,
            };
        }
        if self.page == SettingsComputersPage::Overview
            && self.overview_tab == SettingsComputersTab::RemoteAssist
        {
            return match self.assist_focus {
                AssistInputField::CustomCode => Some(&mut self.assist_custom_code_draft),
                AssistInputField::TargetAssistId => Some(&mut self.assist_target_id_draft),
                AssistInputField::TargetAccessCode => Some(&mut self.assist_target_code_draft),
                AssistInputField::None => None,
            };
        }
        None
    }

    pub fn active_input_text_and_preedit(&self, cx: &App) -> (String, Option<String>) {
        let committed = self.active_field_text().to_string();
        if let Some(ctrl) = self.active_controller() {
            ctrl.read(cx).text_and_preedit(committed)
        } else {
            (committed, None)
        }
    }

    pub fn clear_active_input(&mut self, cx: &mut Context<Self>) {
        if let Some(ctrl) = self.active_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_field_mut() {
            dst.clear();
        }
        cx.notify();
    }

    pub fn push_input_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let allow_nl = self.page == SettingsComputersPage::CloudForm
            && self.form_focus == CloudFormField::Credential
            && self.form_auth_method == CloudAuthMethod::SshPrivateKey;
        let clean = sanitize_paste_text(text, allow_nl);
        if clean.is_empty() {
            return;
        }
        if let Some(ctrl) = self.active_controller().cloned() {
            ctrl.update(cx, |c, _| c.clear_preedit());
        }
        if let Some(dst) = self.active_field_mut() {
            dst.push_str(&clean);
        }
        cx.notify();
    }

    pub fn handle_non_char_key(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_input_active() {
            return false;
        }
        match key {
            "backspace" | "delete" => {
                if let Some(dst) = self.active_field_mut() {
                    let changed = if is_alt {
                        delete_prev_word(dst)
                    } else {
                        pop_last_char(dst)
                    };
                    if changed {
                        cx.notify();
                    }
                }
                true
            }
            "tab" => {
                if self.page == SettingsComputersPage::CloudForm {
                    let order = [
                        CloudFormField::DisplayName,
                        CloudFormField::Host,
                        CloudFormField::Port,
                        CloudFormField::Username,
                        CloudFormField::Credential,
                        CloudFormField::AgentUrl,
                        CloudFormField::Workdir,
                    ];
                    if let Some(pos) = order.iter().position(|f| *f == self.form_focus) {
                        let next = if is_shift {
                            (pos + order.len() - 1) % order.len()
                        } else {
                            (pos + 1) % order.len()
                        };
                        self.form_focus = order[next];
                        cx.notify();
                    }
                    return true;
                }
                if self.overview_tab == SettingsComputersTab::RemoteAssist {
                    self.assist_focus = match self.assist_focus {
                        AssistInputField::TargetAssistId => AssistInputField::TargetAccessCode,
                        AssistInputField::TargetAccessCode => AssistInputField::TargetAssistId,
                        other => other,
                    };
                    cx.notify();
                }
                true
            }
            "enter" => {
                if self.page == SettingsComputersPage::CloudForm {
                    self.submit_cloud_form();
                } else if self.overview_tab == SettingsComputersTab::RemoteAssist {
                    match self.assist_focus {
                        AssistInputField::CustomCode => {
                            self.submit_assist_custom_code();
                        }
                        AssistInputField::TargetAssistId | AssistInputField::TargetAccessCode => {
                            self.submit_assist_connect();
                        }
                        AssistInputField::None => {}
                    }
                }
                cx.notify();
                true
            }
            _ => false,
        }
    }

    pub fn replace_and_mark_input(
        &mut self,
        new_text: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.ensure_form_inputs(cx);
        let commit = self
            .active_controller()
            .cloned()
            .and_then(|c| c.update(cx, |ctrl, _| ctrl.handle_replace_and_mark(new_text)));
        if let Some(txt) = commit.as_ref() {
            if let Some(dst) = self.active_field_mut() {
                dst.push_str(txt);
            }
        }
        cx.notify();
        commit
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<&str>, cx: &mut Context<Self>) {
        self.ensure_form_inputs(cx);
        if let Some(ctrl) = self.active_controller().cloned() {
            ctrl.update(cx, |c, _| {
                c.ime_preedit = preedit.filter(|s| !s.is_empty()).map(str::to_string);
            });
            cx.notify();
        }
    }

    pub fn clear_all_preedits(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        let controllers = [
            self.input_name.clone(),
            self.input_host.clone(),
            self.input_port.clone(),
            self.input_username.clone(),
            self.input_credential.clone(),
            self.input_agent_url.clone(),
            self.input_workdir.clone(),
            self.input_assist_custom_code.clone(),
            self.input_assist_target_id.clone(),
            self.input_assist_target_code.clone(),
        ];
        for ctrl in controllers.into_iter().flatten() {
            let needs_clear = {
                let r = ctrl.read(cx);
                r.ime_preedit.is_some() || r.just_committed_ime || r.last_ime_commit_at.is_some()
            };
            if needs_clear {
                ctrl.update(cx, |c, _| {
                    c.clear_ime_state();
                });
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
        changed
    }

    pub fn submit_cloud_form(&mut self) -> bool {
        let host = self.form_host.trim().to_string();
        if host.is_empty() {
            self.status_message = Some(
                tr_str(
                    &self.language_id,
                    "请填写云服务器的主机地址或 IP",
                    "Please enter a cloud host or IP address",
                )
                .to_string(),
            );
            return false;
        }
        let port = self.form_port.trim().parse::<u16>().unwrap_or(22);
        let display_name = if self.form_name.trim().is_empty() {
            host.clone()
        } else {
            self.form_name.trim().to_string()
        };
        let username = if self.form_username.trim().is_empty() {
            "root".to_string()
        } else {
            self.form_username.trim().to_string()
        };
        let secret = (!self.form_credential.trim().is_empty())
            .then(|| self.form_credential.trim().to_string());
        let agent_endpoint_url = (!self.form_agent_url.trim().is_empty())
            .then(|| self.form_agent_url.trim().to_string());
        let workdir = (!self.form_workdir.trim().is_empty())
            .then(|| self.form_workdir.trim().to_string());
        let bind_bot_id = if self.form_bind_to_current_bot {
            self.current_bot_id
        } else {
            None
        };

        self.form_focus = CloudFormField::None;
        self.status_message = None;
        self.pending_event = Some(SettingsComputersEvent::SaveCloudServer(
            UpsertCloudComputerRequest {
                node_id: self.editing_node_id.clone(),
                display_name,
                host,
                port,
                username,
                auth_method: self.form_auth_method,
                secret,
                agent_endpoint_url,
                workdir,
                bind_bot_id,
                verify_connection: true,
            },
        ));
        true
    }

    fn policy_label(policy: ComputerRunPolicy, lang: &str) -> &'static str {
        if lang.starts_with("zh") {
            policy.label_zh()
        } else {
            policy.label_en()
        }
    }

    fn node_endpoint(node: &ComputerNodeDto) -> String {
        let host_opt = node
            .host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ip = node.ip_address.trim();
        match (node.kind, host_opt) {
            (ComputerNodeKind::LocalDevice, Some(ts_ip)) if !ip.is_empty() && ts_ip != ip => {
                format!("{ts_ip} · {ip}")
            }
            (_, Some(h)) => h.to_string(),
            (_, None) => ip.to_string(),
        }
    }

    fn find_tailnet_peer(&self, node: &ComputerNodeDto) -> Option<&TailnetPeerLiveState> {
        let ts = self.tailnet_status.as_ref()?;
        ts.peers.iter().find(|p| {
            p.node_id == node.node_id
                || node
                    .device_id
                    .as_deref()
                    .is_some_and(|did| !did.is_empty() && p.device_id == did)
        })
    }

    fn relay_mode_label(mode: TailnetRelayMode, lang: &str) -> &'static str {
        if lang.starts_with("zh") {
            mode.label_zh()
        } else {
            mode.label_en()
        }
    }

    fn format_peer_transport(peer: &TailnetPeerLiveState, lang: &str) -> String {
        let mode = Self::relay_mode_label(peer.relay_mode, lang);
        match peer.rtt_ms {
            Some(ms) => format!("{mode} · {ms}ms"),
            None => mode.to_string(),
        }
    }

}

impl Render for SettingsComputersSections {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let lang = &self.language_id;
        div()
            .id("settings-computers-root")
            .flex_1()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "远程设备与计算节点", "Remote Computers & Nodes")),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(format!("{} devices", self.computers.len())),
            )
    }
}

