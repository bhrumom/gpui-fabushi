//! Multi-device & cloud computer synchronization, continuous adaptive remote streaming,
//! interactive PTY streaming, chunked file transfer, tray actions, and remote assist orchestration.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use gpui::{
    App, AppContext, AsyncApp, ClipboardEntry, ClipboardItem, Context, Entity, WeakEntity,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_client::net::shared_remote_engine;
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, ComputerListResponse, ComputerNodeDto, ComputerNodeKind,
    HostCapabilitiesDto, PendingComputerCommandDto, RemoteComputerCommandRequest, RemoteComputerOp,
    UpdateBotComputerRequest,
};
use gpui_telegram_proto::remote_control_contracts::{
    DisplayInfoDto, FileConflictPolicy, FileTransferDirection, FileTransferStatus,
    FileTransferTaskDto, PowerActionKind, RemoteAssistPermissionsDto, RemoteAssistRespondRequest,
    RemoteControllerKind, RemoteSessionDto, RemoteStreamFrameDto, TerminalSessionDto,
};
use gpui_telegram_proto::{TailnetNodeStatus, TailnetRelayMode};

use crate::app::cli_installer::{
    detect_cli_install_status, install_fabushi_cli_one_click, startup_ensure_cli_linked_if_bundled,
};
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    cached_permissions_snapshot, hide_drag_hud, request_permissions_refresh,
    should_defer_local_capture_for_permissions,
};
use crate::platform::mac::tray_mac::{TrayQuickDevice, tray_action_ids};
use crate::views::app_shell::desktop_ipc_host::DesktopLocalIpcHandler;
use crate::views::app_shell::shell_actions::resolve_active_target_chat_id;
use crate::views::app_shell::shell_truth::ClientCallFence;
use crate::views::computer_workbench::{
    ComputerWorkbench, StreamConnectionState, WorkbenchCommand, WorkbenchTab,
    capture_params_for_quality, decode_data_url_image_with_bytes,
};
use crate::views::drawer::downloads_manager::{
    allocate_unique_download_path, resolve_default_downloads_dir, sanitize_download_filename,
};
use crate::views::drawer::inspector_tabs::{InspectorAction, InspectorSubpage};
use crate::views::nav_rail::NavDestination;
use crate::views::remote_terminal_view::RemoteTerminalAction;
use crate::views::settings::sections::SettingsComputersEvent;
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

async fn run_on_tokio<F, T>(client: &Arc<TelegramClient>, fut: F) -> Result<T, String>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    client
        .runtime()
        .spawn(fut)
        .await
        .map_err(|e| format!("tokio task join error: {e}"))
}

async fn execute_remote_op_any_token(
    client: &TelegramClient,
    account_token: &str,
    epoch: u64,
    assist_relay_token: Option<&str>,
    req: &RemoteComputerCommandRequest,
) -> Result<gpui_telegram_proto::computer_contracts::RemoteComputerCommandResult, String> {
    if let Some(assist_tok) = assist_relay_token.filter(|s| !s.trim().is_empty()) {
        client
            .execute_remote_computer_op_with_assist_token(assist_tok, req)
            .await
            .map_err(|e| e.to_string())
    } else {
        client
            .execute_remote_computer_op_with_token(account_token, epoch, req)
            .await
            .map_err(|e| e.to_string())
    }
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn relay_poll_wake_notify() -> Arc<tokio::sync::Notify> {
    static NOTIFY: std::sync::OnceLock<Arc<tokio::sync::Notify>> = std::sync::OnceLock::new();
    Arc::clone(NOTIFY.get_or_init(|| Arc::new(tokio::sync::Notify::new())))
}

fn workbench_wake_notify() -> &'static Arc<tokio::sync::Notify> {
    static NOTIFY: std::sync::OnceLock<Arc<tokio::sync::Notify>> = std::sync::OnceLock::new();
    NOTIFY.get_or_init(|| Arc::new(tokio::sync::Notify::new()))
}

fn computers_list_semantically_eq(a: &[ComputerNodeDto], b: &[ComputerNodeDto]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(x, y)| {
        x.node_id == y.node_id
            && x.owner_user_id == y.owner_user_id
            && x.kind == y.kind
            && x.display_name == y.display_name
            && x.ip_address == y.ip_address
            && x.host == y.host
            && x.ssh_port == y.ssh_port
            && x.ssh_username == y.ssh_username
            && x.auth_method == y.auth_method
            && x.agent_endpoint_url == y.agent_endpoint_url
            && x.workdir == y.workdir
            && x.has_saved_credential == y.has_saved_credential
            && x.os_name == y.os_name
            && x.resolution == y.resolution
            && x.online == y.online
            && x.is_current_device == y.is_current_device
            && x.device_id == y.device_id
            && x.tier_badge == y.tier_badge
            && x.run_policy == y.run_policy
            && x.authorized_controllers == y.authorized_controllers
            && x.bound_bot_ids == y.bound_bot_ids
            && x.tailnet_ip == y.tailnet_ip
            && x.derp_connected == y.derp_connected
            && x.relay_mode == y.relay_mode
            && x.app_version == y.app_version
            && x.capabilities == y.capabilities
            && x.active_session_count == y.active_session_count
            && x.is_favorite == y.is_favorite
            && x.tags == y.tags
            && x.wol_mac_address == y.wol_mac_address
    })
}

fn tailnet_status_semantically_eq(
    a: Option<&TailnetNodeStatus>,
    b: Option<&TailnetNodeStatus>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.running == y.running
                && x.device_id == y.device_id
                && x.tailnet_ip == y.tailnet_ip
                && x.lan_ip == y.lan_ip
                && x.derp_connected == y.derp_connected
                && x.relay_mode == y.relay_mode
                && x.peers.len() == y.peers.len()
                && x.peers.iter().zip(y.peers.iter()).all(|(px, py)| {
                    px.node_id == py.node_id
                        && px.device_id == py.device_id
                        && px.tailnet_ip == py.tailnet_ip
                        && px.lan_ip == py.lan_ip
                        && px.relay_mode == py.relay_mode
                        && px.online == py.online
                })
        }
        _ => false,
    }
}

fn sessions_semantically_eq(a: &[RemoteSessionDto], b: &[RemoteSessionDto]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(x, y)| {
        x.session_id == y.session_id
            && x.controller_kind == y.controller_kind
            && x.controller_name == y.controller_name
            && x.controller_platform == y.controller_platform
            && x.controller_id == y.controller_id
            && x.target_node_id == y.target_node_id
            && x.target_device_id == y.target_device_id
            && x.mode == y.mode
            && x.active_tool == y.active_tool
            && x.relay_mode == y.relay_mode
            && x.consent_status == y.consent_status
    })
}

/// Compares cached remote-control state snapshots and suppresses false-positive full-window
/// redraws caused solely by volatile telemetry (`last_seen_ms`, `latency_ms`, `derp_rtt_ms`,
/// `rtt_ms`, `netmap_seq`, `last_activity_ms`) whenever `include_volatile_telemetry` is `false`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn computers_sync_state_changed(
    prev_computers: &[ComputerNodeDto],
    next_computers: &[ComputerNodeDto],
    prev_host_id: &Option<String>,
    next_host_id: &Option<String>,
    prev_approvals: &[PendingComputerCommandDto],
    next_approvals: &[PendingComputerCommandDto],
    prev_tailnet: &Option<TailnetNodeStatus>,
    next_tailnet: &Option<TailnetNodeStatus>,
    prev_sessions: &[RemoteSessionDto],
    next_sessions: &[RemoteSessionDto],
    include_volatile_telemetry: bool,
) -> bool {
    if prev_host_id != next_host_id || prev_approvals != next_approvals {
        return true;
    }
    if include_volatile_telemetry {
        prev_computers != next_computers
            || prev_tailnet != next_tailnet
            || prev_sessions != next_sessions
    } else {
        !computers_list_semantically_eq(prev_computers, next_computers)
            || !tailnet_status_semantically_eq(prev_tailnet.as_ref(), next_tailnet.as_ref())
            || !sessions_semantically_eq(prev_sessions, next_sessions)
    }
}

fn format_host_status_label(
    tailnet: Option<&TailnetNodeStatus>,
    allow_remote: bool,
    active_sessions: usize,
    lang: &str,
) -> String {
    let is_zh = lang.starts_with("zh");
    if active_sessions > 0 {
        return if is_zh {
            format!("本机被控中 ({active_sessions})")
        } else {
            format!("Controlled ({active_sessions})")
        };
    }
    if !allow_remote {
        return if is_zh {
            "远控已暂停".to_string()
        } else {
            "Remote Paused".to_string()
        };
    }
    if let Some(ts) = tailnet {
        let best_p2p_rtt = ts
            .peers
            .iter()
            .filter(|p| p.online && p.relay_mode == TailnetRelayMode::DirectUdp)
            .filter_map(|p| p.rtt_ms)
            .min();
        if let Some(rtt) = best_p2p_rtt {
            return if is_zh {
                format!("本机就绪 · Tailnet P2P {rtt}ms")
            } else {
                format!("Host Ready · Tailnet P2P {rtt}ms")
            };
        }
        if ts.derp_connected {
            return if is_zh {
                "本机就绪 · DERP 中继".to_string()
            } else {
                "Host Ready · DERP Relay".to_string()
            };
        }
        if !ts.tailnet_ip.trim().is_empty() {
            return if is_zh {
                "本机就绪 · Tailnet".to_string()
            } else {
                "Host Ready · Tailnet".to_string()
            };
        }
    }
    if is_zh {
        "本机就绪".to_string()
    } else {
        "Host Ready".to_string()
    }
}

fn format_assist_clipboard_text_cross_platform(
    assist_id: &str,
    code: Option<&str>,
    lang: &str,
) -> String {
    let digits: String = assist_id.chars().filter(|c| c.is_ascii_digit()).collect();
    let formatted = if digits.len() == 9 {
        format!("{} {} {}", &digits[0..3], &digits[3..6], &digits[6..9])
    } else {
        assist_id.trim().to_string()
    };
    let is_zh = lang.starts_with("zh");
    match code.filter(|c| !c.trim().is_empty()) {
        Some(c) if is_zh => format!("Fabushi 远程协助设备码: {formatted}\n验证码: {c}"),
        Some(c) => format!("Fabushi Remote Assist ID: {formatted}\nAccess Code: {c}"),
        None if is_zh => format!("Fabushi 远程协助设备码: {formatted}"),
        None => format!("Fabushi Remote Assist ID: {formatted}"),
    }
}

fn save_remote_screenshot_png(
    raw_bytes: &[u8],
    fmt: gpui::ImageFormat,
    fallback_root: &std::path::Path,
) -> Result<(PathBuf, Vec<u8>), String> {
    let png_bytes = if fmt == gpui::ImageFormat::Png {
        raw_bytes.to_vec()
    } else {
        let dyn_img = image::load_from_memory(raw_bytes)
            .map_err(|e| format!("failed to decode frame for PNG export: {e}"))?;
        let mut cursor = std::io::Cursor::new(Vec::new());
        dyn_img
            .write_to(&mut cursor, image::ImageFormat::Png)
            .map_err(|e| format!("failed to encode PNG screenshot: {e}"))?;
        cursor.into_inner()
    };

    let target_dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join("Desktop"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| resolve_default_downloads_dir(fallback_root));
    let _ = std::fs::create_dir_all(&target_dir);
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let filename = format!("fabushi-remote-{ts}.png");
    let dest = allocate_unique_download_path(&target_dir, &filename);
    std::fs::write(&dest, &png_bytes)
        .map_err(|e| format!("failed to write screenshot {}: {e}", dest.display()))?;
    Ok((dest, png_bytes))
}

fn parse_terminal_stream_output(stdout: &str) -> (Vec<u8>, Option<u64>, Option<bool>) {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) {
        let next_seq = val.get("next_seq").and_then(|v| v.as_u64());
        let alive = val.get("alive").and_then(|v| v.as_bool());
        if let Some(b64) = val
            .get("data_b64")
            .or_else(|| val.get("bytes_b64"))
            .and_then(|v| v.as_str())
        {
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64) {
                return (decoded, next_seq, alive);
            }
        }
        if let Some(txt) = val
            .get("output")
            .or_else(|| val.get("data"))
            .and_then(|v| v.as_str())
        {
            return (txt.as_bytes().to_vec(), next_seq, alive);
        }
        return (Vec::new(), next_seq, alive);
    }
    (stdout.as_bytes().to_vec(), None, None)
}

fn parse_clipboard_sync_response(stdout: &str) -> (Option<String>, Option<u64>) {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) {
        let text = val
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty());
        let seq = val.get("seq").and_then(|v| v.as_u64());
        return (text, seq);
    }
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        (None, None)
    } else {
        (Some(stdout.to_string()), None)
    }
}

#[derive(Clone)]
struct ComputerAuthFence {
    call: ClientCallFence,
    relay_generation: u64,
}

impl ComputerAuthFence {
    fn client(&self) -> &Arc<TelegramClient> {
        &self.call.client
    }

    fn token(&self) -> &str {
        &self.call.token
    }

    fn client_epoch(&self) -> u64 {
        self.call.client_epoch
    }

    async fn preflight_ui(&self, weak: &WeakEntity<AppShell>, app: &mut AsyncApp) -> bool {
        weak.update(app, |shell, _| shell.computer_fence_matches(self))
            .unwrap_or(false)
    }
}

impl AppShell {
    fn enqueue_computer_toast(
        &mut self,
        zh: &str,
        en: &str,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let lang = self.active_lang_id().to_string();
        self.show_non_chat_toast(tr_str(&lang, zh, en), duration_ms, cx);
    }

    fn computer_fence(&self) -> Option<ComputerAuthFence> {
        let call = self.capture_client_fence()?;
        Some(ComputerAuthFence {
            call,
            relay_generation: self.computers.relay_generation,
        })
    }

    fn computer_fence_matches(&self, fence: &ComputerAuthFence) -> bool {
        self.computers.relay_generation == fence.relay_generation && fence.call.is_valid(self)
    }

    /// Collects unique AI Bot `(bot_id, display_name)` pairs known to this workspace.
    pub fn known_bots_for_computers(&self, cx: &App) -> Vec<(u64, String)> {
        let mut by_id: BTreeMap<u64, String> = BTreeMap::new();
        for rc in self.session_sync.rich_chats_by_id.values() {
            if rc.is_bot {
                let id = rc.peer_user_id.unwrap_or_else(|| rc.chat_id.max(0) as u64);
                if id > 0 {
                    let name = rc
                        .peer_display_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&rc.title)
                        .to_string();
                    by_id.entry(id).or_insert(name);
                }
            }
        }
        for app in self
            .miniapps
            .installed_miniapps
            .iter()
            .chain(self.miniapps.catalog_miniapps.iter())
        {
            if app.bot_user_id > 0 {
                let id = app.bot_user_id as u64;
                by_id
                    .entry(id)
                    .or_insert_with(|| format!("@{} ({})", app.bot_username, app.title));
            }
        }
        let sb = self.sidebar.read(cx);
        for cid in &sb.bot_ids {
            if let Some(chat) = sb.dialogs.iter().find(|c| c.id == *cid) {
                let resolved_id = self
                    .session_sync
                    .rich_chats_by_id
                    .get(cid)
                    .and_then(|rc| rc.peer_user_id)
                    .unwrap_or(*cid);
                if resolved_id > 0 {
                    by_id
                        .entry(resolved_id)
                        .or_insert_with(|| chat.peer_name.clone());
                }
            }
        }
        let insp = self.inspector.read(cx);
        if insp.profile.is_bot && insp.profile.bot_id > 0 && !insp.profile.name.is_empty() {
            by_id.insert(insp.profile.bot_id, insp.profile.name.clone());
        }
        by_id.into_iter().collect()
    }

    pub(crate) fn effective_inspector_bot_id(&self, cx: &App) -> Option<u64> {
        let insp = self.inspector.read(cx);
        if !insp.profile.is_bot {
            return None;
        }
        if insp.profile.bot_id > 0 {
            return Some(insp.profile.bot_id);
        }
        let selected_chat = self.sidebar.read(cx).active_chat_id?;
        Some(
            self.session_sync
                .rich_chats_by_id
                .get(&selected_chat)
                .and_then(|rc| rc.peer_user_id)
                .unwrap_or(selected_chat),
        )
    }

    /// Synchronizes cached computers and bot computer profiles into Inspector, Hub, Tray, and Workbench.
    pub fn sync_computers_to_views(&mut self, cx: &mut Context<Self>) {
        let nodes = self.computers.computers.clone();
        let tailnet_status = self.computers.tailnet_status.clone();
        let bots = self.known_bots_for_computers(cx);
        let active_bot_id = self.effective_inspector_bot_id(cx);
        let active_bot_profile =
            active_bot_id.and_then(|id| self.computers.bot_profiles.get(&id).cloned());
        let assist_cfg = self.computers.assist_config.clone();
        let active_sessions = self.combined_remote_sessions();
        let active_controlled_count = active_sessions
            .iter()
            .filter(|s| s.consent_status.as_deref() != Some("pending_host_consent"))
            .count();
        let local_ai_enabled = shared_remote_engine().is_local_ai_control_enabled();
        let remote_kill_switch = shared_remote_engine().is_kill_switch_engaged();
        let mcp_grants = self.computers.mcp_grants.clone();
        let mcp_url = self.computers.mcp_endpoint_url.clone().or_else(|| {
            Some(resolve_official_mcp_endpoint_url(
                &self.client.config.server_url,
            ))
        });
        let cli_status = self.computers.cli_status.clone();

        self.inspector.update(cx, |insp, icx| {
            insp.sync_computers(nodes.clone());
            if let Some(id) = active_bot_id {
                if insp.profile.is_bot && insp.profile.bot_id == 0 {
                    insp.profile.bot_id = id;
                }
            }
            if insp.profile.is_bot {
                if let Some(prof) = active_bot_profile {
                    insp.sync_bot_computer_profile(Some(prof));
                }
            }
            icx.notify();
        });

        let allow_remote = assist_cfg.as_ref().map_or(true, |c| c.allow_assist);
        let host_status_label = format_host_status_label(
            tailnet_status.as_ref(),
            allow_remote && !remote_kill_switch,
            active_controlled_count,
            self.active_lang_id(),
        );
        let sr_computers_opt = self.settings_router.read(cx).settings_computers.clone();
        if let Some(sc_ent) = sr_computers_opt {
            sc_ent.update(cx, |sc, sc_cx| {
                sc.sync_account_label(host_status_label.clone());
                sc.sync_computers(nodes.clone());
                sc.sync_known_bots(bots, active_bot_id);
                sc.sync_tailnet_status(tailnet_status.clone());
                sc.sync_assist_config(assist_cfg.clone());
                sc.sync_control_planes(local_ai_enabled, remote_kill_switch);
                sc.sync_active_sessions(active_sessions.clone());
                sc.sync_mcp_grants(mcp_url.clone(), mcp_grants.clone());
                sc.sync_cli_status(cli_status.clone());
                sc_cx.notify();
            });
        }

        if let Some(ref handler) = self.remote_host.ipc_handler {
            handler.set_local_node_id(self.computers.current_host_node_id.clone());
        }
        self.sync_remote_tray_status(cx);

        if let Some(ref wb_ent) = self.overlays.computer_overlay.clone() {
            let target_id = wb_ent.read(cx).node_id.clone();
            if let Some(tid) = target_id {
                let node_opt = self
                    .computers
                    .computers
                    .iter()
                    .find(|n| n.node_id == tid)
                    .cloned();
                let peer_opt = tailnet_status.as_ref().and_then(|ts| {
                    ts.peers.iter().find(|p| {
                        p.node_id == tid
                            || node_opt
                                .as_ref()
                                .and_then(|n| n.device_id.as_deref())
                                .is_some_and(|did| !did.is_empty() && p.device_id == did)
                    })
                });
                if node_opt.is_some() || peer_opt.is_some() {
                    wb_ent.update(cx, |wb, wcx| {
                        if let Some(ref node_clone) = node_opt {
                            wb.refresh_target_node_status(node_clone);
                        }
                        wb.sync_tailnet_peer_state(peer_opt);
                        wcx.notify();
                    });
                }
            }
        }
    }

    pub fn combined_remote_sessions(&self) -> Vec<RemoteSessionDto> {
        let has_local_hub_remote = shared_remote_engine().hub.active_remote_count() > 0;
        if !has_local_hub_remote && self.computers.active_sessions.is_empty() {
            return Vec::new();
        }
        let mut sessions = if has_local_hub_remote {
            shared_remote_engine().hub.active_remote_sessions()
        } else {
            Vec::new()
        };
        for s in &self.computers.active_sessions {
            if !sessions.iter().any(|x| x.session_id == s.session_id) {
                sessions.push(s.clone());
            }
        }
        sessions.sort_by_key(|s| s.started_at_ms);
        sessions
    }

    /// Synchronizes `SettingsComputersSections::panel_visible` and `TailnetEngine` on-demand
    /// Disco hole-punching state with the currently active `AppShell` panel and overlays.
    /// Cheap O(1) read check when unchanged; zero `cx.notify()`.
    pub(crate) fn sync_computers_visibility_and_tailnet_demand(&self, cx: &mut Context<Self>) {
        let computers_visible = match self.active_panel {
            ActiveWorkspacePanel::RemoteComputers => true,
            ActiveWorkspacePanel::Settings => {
                let sr = self.settings_router.read(cx);
                sr.is_open && sr.settings_section == SettingsSectionType::Computers
            }
            _ => false,
        };
        if let Some(sc) = self.settings_router.read(cx).settings_computers.clone() {
            if sc.read(cx).panel_visible != computers_visible {
                sc.update(cx, |view, vcx| view.set_panel_visible(computers_visible, vcx));
            }
        }
        let tailnet_demand = computers_visible
            || self.overlays.computer_overlay.is_some()
            || !self.computers.active_sessions.is_empty()
            || !self.computers.pending_approvals.is_empty()
            || (self.remote_host.services_bootstrapped
                && shared_remote_engine().hub.active_remote_count() > 0);
        self.client.tailnet.set_disco_demand_active(tailnet_demand);
    }

    /// Initializes local IPC host (`LocalIpcServer` + `PtyMuxServer` + `RemoteControlHub`),
    /// first-run `fabushi` CLI symlink detection, and native system tray menu bar indicator.
    pub fn ensure_remote_host_runtime_bootstrapped(&mut self, cx: &mut Context<Self>) {
        if self.remote_host.services_bootstrapped {
            return;
        }
        self.remote_host.services_bootstrapped = true;

        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }

        let cli_status = startup_ensure_cli_linked_if_bundled();
        self.computers.cli_status = Some(cli_status);

        let handler = Arc::new(DesktopLocalIpcHandler::new(self.client.clone()));
        handler.set_local_node_id(self.computers.current_host_node_id.clone());
        self.remote_host.ipc_handler = Some(handler.clone());
        let ipc_client = self.client.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let h = handler.clone();
            let bind_res = run_on_tokio(&ipc_client, async move {
                fabushi_remote_engine::ipc::LocalIpcServer::bind_default(h)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, _| match bind_res {
                Ok(srv) => {
                    shell.remote_host.ipc_server = Some(srv);
                }
                Err(err) => {
                    eprintln!("[desktop-ipc] failed to bind desktop LocalIpcServer: {err}");
                }
            });
        })
        .detach();

        let _ = self.remote_host.tray_mac.create_icon();
        let _ = self.remote_host.tray_win.tray();
        let _ = self.remote_host.tray_linux.create_icon();
        self.sync_remote_tray_status(cx);
        self.spawn_remote_host_poll_loop(cx);
    }

    pub fn sync_remote_tray_status(&mut self, cx: &App) {
        let _ = cx;
        let lang = self.active_lang_id().to_string();
        let sessions: Vec<RemoteSessionDto> = self
            .combined_remote_sessions()
            .into_iter()
            .filter(|s| s.consent_status.as_deref() != Some("pending_host_consent"))
            .collect();
        let count = sessions.len();
        let by_ai = sessions
            .iter()
            .any(|s| s.controller_kind == RemoteControllerKind::AiMcp);
        let online = self.is_authenticated;
        let allow_remote = self
            .computers
            .assist_config
            .as_ref()
            .map_or(true, |c| c.allow_assist)
            && !shared_remote_engine().is_kill_switch_engaged();
        let assist_id = self
            .computers
            .assist_config
            .as_ref()
            .map(|c| c.assist_id.clone())
            .unwrap_or_default();
        let assist_code = self
            .computers
            .assist_config
            .as_ref()
            .and_then(|c| c.current_code.clone());

        let quick_devices: Vec<TrayQuickDevice> = self
            .computers
            .computers
            .iter()
            .filter(|n| n.online && !n.is_current_device)
            .take(8)
            .map(|n| {
                let peer = self.computers.tailnet_status.as_ref().and_then(|ts| {
                    ts.peers.iter().find(|p| {
                        p.node_id == n.node_id
                            || n.device_id
                                .as_deref()
                                .is_some_and(|did| !did.is_empty() && p.device_id == did)
                    })
                });
                // Keep transport labels stable (strip volatile per-ms RTT jitter) so macOS
                // `NSStatusItem` / `NSMenu` / `NSImage` are never rebuilt on 1ms latency noise.
                let transport_label = if let Some(p) = peer {
                    match p.relay_mode {
                        TailnetRelayMode::DirectUdp => "P2P".to_string(),
                        TailnetRelayMode::DerpRelay => "DERP".to_string(),
                        _ => "Online".to_string(),
                    }
                } else if n.kind == ComputerNodeKind::CloudServer {
                    "Cloud".to_string()
                } else {
                    "Online".to_string()
                };
                TrayQuickDevice {
                    node_id: n.node_id.clone(),
                    display_name: n.display_name.clone(),
                    transport_label,
                }
            })
            .collect();

        let pt_hotkey_label = (!self.point_and_chat.hotkey_status.display_label.trim().is_empty())
            .then(|| self.point_and_chat.hotkey_status.display_label.clone());
        self.remote_host
            .tray_mac
            .set_point_and_chat_hotkey_label(pt_hotkey_label.clone());
        self.remote_host
            .tray_win
            .set_point_and_chat_hotkey_label(pt_hotkey_label.clone());
        self.remote_host
            .tray_linux
            .set_point_and_chat_hotkey_label(pt_hotkey_label);

        self.remote_host
            .tray_mac
            .set_remote_control_state_and_devices(
                online,
                count,
                by_ai,
                allow_remote,
                assist_id.clone(),
                assist_code.clone(),
                &lang,
                quick_devices.clone(),
            );

        self.remote_host
            .tray_win
            .set_online_quick_devices(quick_devices.clone());
        self.remote_host
            .tray_linux
            .set_online_quick_devices(quick_devices);

        self.remote_host.tray_win.set_remote_control_status(
            online,
            count,
            by_ai,
            allow_remote,
            assist_id.clone(),
            assist_code.clone(),
            &lang,
        );
        self.remote_host.tray_linux.set_remote_control_status(
            online,
            count,
            by_ai,
            allow_remote,
            assist_id,
            assist_code,
            &lang,
        );
    }

    pub fn disconnect_all_remote_control(&mut self, cx: &mut Context<Self>) {
        let local_count = shared_remote_engine().hub.disconnect_all();
        self.computers.active_sessions.clear();
        self.sync_computers_to_views(cx);

        let Some(fence) = self.computer_fence() else {
            self.enqueue_computer_toast(
                if local_count > 0 {
                    "已立即断开所有远程控制与 AI MCP 会话"
                } else {
                    "已触发全局远控抢占保护"
                },
                "Disconnected all remote control sessions",
                2200,
                cx,
            );
            cx.notify();
            return;
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let _ = run_on_tokio(&c.clone(), async move {
                c.disconnect_all_remote_sessions_with_token(&tok, epoch)
                    .await
                    .ok()
            })
            .await;
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                shell.enqueue_computer_toast(
                    if local_count > 0 {
                        "已立即断开所有远程控制与 AI MCP 会话"
                    } else {
                        "已触发全局远控抢占保护"
                    },
                    "Disconnected all remote control sessions",
                    2200,
                    cx,
                );
                shell.sync_computers_to_views(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn disconnect_remote_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        shared_remote_engine().hub.disconnect_session(&session_id);
        self.computers
            .active_sessions
            .retain(|s| s.session_id != session_id);
        self.sync_computers_to_views(cx);

        if let Some(fence) = self.computer_fence() {
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let c = fence.client().clone();
                let tok = fence.token().to_string();
                let epoch = fence.client_epoch();
                let sid = session_id.clone();
                let _ = run_on_tokio(&c.clone(), async move {
                    c.disconnect_remote_session_with_token(&tok, epoch, &sid)
                        .await
                        .ok()
                })
                .await;
                let _ = weak.update(app, |shell, cx| {
                    if !shell.computer_fence_matches(&fence) {
                        return;
                    }
                    shell.sync_computers_to_views(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn refresh_remote_assist_and_grants(&mut self, cx: &mut Context<Self>) {
        let status = detect_cli_install_status();
        self.computers.cli_status = Some(status);
        let Some(fence) = self.computer_fence() else {
            self.sync_computers_to_views(cx);
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let (assist_res, sessions_res, grants_res) = run_on_tokio(&c.clone(), async move {
                let assist = c
                    .get_remote_assist_info_with_token(&tok, epoch)
                    .await
                    .map_err(|e| e.to_string());
                let sess = c
                    .list_remote_sessions_with_token(&tok, epoch)
                    .await
                    .map_err(|e| e.to_string());
                let grants = c
                    .list_mcp_grants_with_token(&tok, epoch)
                    .await
                    .map_err(|e| e.to_string());
                (assist, sess, grants)
            })
            .await
            .unwrap_or_else(|e| (Err(e.clone()), Err(e.clone()), Err(e)));

            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                if let Ok(cfg) = assist_res {
                    if !cfg.allow_assist {
                        shared_remote_engine().set_remote_control_enabled(false);
                    }
                    shell.computers.assist_config = Some(cfg);
                }
                if let Ok(s) = sessions_res {
                    shell.computers.active_sessions = s.sessions;
                }
                if let Ok(g) = grants_res {
                    shell.computers.mcp_grants = g.grants;
                }
                shell.sync_computers_to_views(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn fire_graceful_host_offline(&self) {
        let Some(node_id) = self.computers.current_host_node_id.clone() else {
            return;
        };
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let c = fence.client().clone();
        let tok = fence.token().to_string();
        let epoch = fence.client_epoch();
        self.client.runtime().spawn(async move {
            let _ = c
                .notify_device_offline_with_token(&tok, epoch, &node_id)
                .await;
        });
    }

    pub fn handle_tray_action(&mut self, action_id: &str, cx: &mut Context<Self>) {
        if let Some(node_id) = action_id.strip_prefix(tray_action_ids::CONNECT_DEVICE_PREFIX) {
            if !node_id.trim().is_empty() {
                self.open_remote_workbench_for_node(node_id.trim().to_string(), cx);
                cx.activate(true);
            }
            return;
        }
        match action_id {
            tray_action_ids::POINT_AND_CHAT => {
                self.trigger_point_and_chat(None, cx);
            }
            tray_action_ids::SHOW_FABUSHI => {
                cx.activate(true);
            }
            tray_action_ids::OPEN_REMOTE_COMPUTERS | tray_action_ids::OPEN_ALIAS => {
                self.open_remote_computers_hub(cx);
                cx.activate(true);
            }
            tray_action_ids::DISCONNECT_ALL => {
                self.disconnect_all_remote_control(cx);
            }
            tray_action_ids::TOGGLE_ALLOW_REMOTE => {
                let prev = self
                    .computers
                    .assist_config
                    .as_ref()
                    .map_or(true, |c| c.allow_assist)
                    && !shared_remote_engine().is_kill_switch_engaged();
                let next = !prev;
                if let Some(cfg) = self.computers.assist_config.as_mut() {
                    cfg.allow_assist = next;
                }
                shared_remote_engine().set_remote_control_enabled(next);
                if !next {
                    self.disconnect_all_remote_control(cx);
                    self.fire_graceful_host_offline();
                }
                self.sync_computers_to_views(cx);
                if let Some(fence) = self.computer_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client().clone();
                        let tok = fence.token().to_string();
                        let epoch = fence.client_epoch();
                        let res = run_on_tokio(&c.clone(), async move {
                            let updated = c
                                .set_remote_assist_allow_with_token(&tok, epoch, next)
                                .await
                                .map_err(|e| e.to_string())?;
                            if next {
                                let _ = c
                                    .register_current_host_computer_with_token(&tok, epoch)
                                    .await;
                            }
                            Ok::<_, String>(updated)
                        })
                        .await
                        .and_then(|inner| inner);
                        let _ = weak.update(app, |shell, cx| {
                            if !shell.computer_fence_matches(&fence) {
                                return;
                            }
                            match res {
                                Ok(cfg) => {
                                    shared_remote_engine()
                                        .set_remote_control_enabled(cfg.allow_assist);
                                    shell.computers.assist_config = Some(cfg);
                                    shell.sync_computers_to_views(cx);
                                }
                                Err(e) => {
                                    if let Some(cfg) = shell.computers.assist_config.as_mut() {
                                        if cfg.allow_assist == next {
                                            cfg.allow_assist = prev;
                                        }
                                    }
                                    shared_remote_engine().set_remote_control_enabled(prev);
                                    shell.sync_computers_to_views(cx);
                                    let pfx = tr_str(
                                        shell.active_lang_id(),
                                        "切换允许远控状态失败",
                                        "Failed to update remote assist setting",
                                    );
                                    shell.show_non_chat_toast(format!("{pfx}: {e}"), 2400, cx);
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
            tray_action_ids::COPY_ASSIST => {
                let clip_opt = self
                    .computers
                    .assist_config
                    .as_ref()
                    .filter(|c| !c.assist_id.trim().is_empty())
                    .map(|c| {
                        format_assist_clipboard_text_cross_platform(
                            &c.assist_id,
                            c.current_code.as_deref(),
                            self.active_lang_id(),
                        )
                    })
                    .or_else(|| {
                        if !self.remote_host.tray_win.assist_id.trim().is_empty() {
                            Some(self.remote_host.tray_win.formatted_assist_clipboard_text())
                        } else if !self.remote_host.tray_mac.assist_id.trim().is_empty() {
                            Some(self.remote_host.tray_mac.formatted_assist_clipboard_text())
                        } else if !self.remote_host.tray_linux.assist_id.trim().is_empty() {
                            Some(
                                self.remote_host
                                    .tray_linux
                                    .formatted_assist_clipboard_text(),
                            )
                        } else {
                            None
                        }
                    });
                if let Some(clip) = clip_opt {
                    cx.write_to_clipboard(ClipboardItem::new_string(clip));
                    self.enqueue_computer_toast(
                        "已复制设备协助码与验证码",
                        "Copied Assist ID & code",
                        2000,
                        cx,
                    );
                } else {
                    self.refresh_remote_assist_and_grants(cx);
                }
            }
            tray_action_ids::QUIT => {
                self.fire_graceful_host_offline();
                cx.quit();
            }
            _ => {}
        }
    }

    fn spawn_remote_host_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.remote_host.hub_events_started {
            return;
        }
        self.remote_host.hub_events_started = true;
        #[derive(Clone, Copy)]
        enum RemoteHostWake {
            HubOrTray,
            GlobalHotkey,
            PointAndChatIpc,
        }
        let (wake_tx, mut wake_rx) = futures::channel::mpsc::unbounded::<RemoteHostWake>();
        let mut hub_rx = shared_remote_engine().hub.subscribe_events();
        let mac_notify = crate::platform::mac::tray_mac::TrayMacMac::action_notify();
        let win_notify = crate::platform::win::tray_win::TrayWinWin::action_notify();
        let linux_notify = crate::platform::linux::tray_linux::TrayLinuxLinux::action_notify();
        let hotkey_notify = self.point_and_chat.hotkey_manager.trigger_notify();
        let ipc_point_notify = DesktopLocalIpcHandler::point_and_chat_notify();
        self.client.runtime().spawn(async move {
            loop {
                tokio::select! {
                    ev = hub_rx.recv() => {
                        match ev {
                            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                if wake_tx.unbounded_send(RemoteHostWake::HubOrTray).is_err() {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = mac_notify.notified() => {
                        if wake_tx.unbounded_send(RemoteHostWake::HubOrTray).is_err() {
                            break;
                        }
                    }
                    _ = win_notify.notified() => {
                        if wake_tx.unbounded_send(RemoteHostWake::HubOrTray).is_err() {
                            break;
                        }
                    }
                    _ = linux_notify.notified() => {
                        if wake_tx.unbounded_send(RemoteHostWake::HubOrTray).is_err() {
                            break;
                        }
                    }
                    _ = hotkey_notify.notified() => {
                        if wake_tx.unbounded_send(RemoteHostWake::GlobalHotkey).is_err() {
                            break;
                        }
                    }
                    _ = ipc_point_notify.notified() => {
                        if wake_tx.unbounded_send(RemoteHostWake::PointAndChatIpc).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            use futures::StreamExt;
            let mut last_count = 0usize;
            while let Some(wake) = wake_rx.next().await {
                let keep = weak
                    .update(app, |shell, cx| {
                        match wake {
                            RemoteHostWake::GlobalHotkey => {
                                if shell.preferences.point_and_chat_enabled {
                                    shell.trigger_point_and_chat(None, cx);
                                }
                            }
                            RemoteHostWake::PointAndChatIpc => {
                                let mut triggered = false;
                                while let Some(req) =
                                    DesktopLocalIpcHandler::pop_pending_point_and_chat_trigger()
                                {
                                    let bot_override = req.bot_user_id.or_else(|| {
                                        req.bot_id.as_deref().and_then(|s| s.trim().parse::<i64>().ok())
                                    });
                                    shell.trigger_point_and_chat(bot_override, cx);
                                    triggered = true;
                                }
                                if !triggered {
                                    shell.trigger_point_and_chat(None, cx);
                                }
                            }
                            RemoteHostWake::HubOrTray => {
                                while let Some(act) =
                                    shell.remote_host.tray_mac.poll_native_action()
                                {
                                    shell.handle_tray_action(&act, cx);
                                }
                                while let Some(act) =
                                    shell.remote_host.tray_win.poll_native_action()
                                {
                                    shell.handle_tray_action(&act, cx);
                                }
                                while let Some(act) =
                                    shell.remote_host.tray_linux.poll_native_action()
                                {
                                    shell.handle_tray_action(&act, cx);
                                }
                                let current_sessions = shell.combined_remote_sessions();
                                let count = current_sessions.len();
                                if count != last_count {
                                    last_count = count;
                                    shell.sync_remote_tray_status(cx);
                                    shell.sync_computers_to_views(cx);
                                    cx.notify();
                                }
                            }
                        }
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

    fn apply_computer_list_response(&mut self, resp: ComputerListResponse) {
        self.computers.computers = resp.computers;
        if let Some(host_node) = self
            .computers
            .computers
            .iter()
            .find(|n| n.is_current_device)
        {
            self.computers.current_host_node_id = Some(host_node.node_id.clone());
        }
        self.computers.pending_approvals = resp.pending_approvals;
    }

    fn merge_pending_approvals(&mut self, incoming: Vec<PendingComputerCommandDto>) {
        for item in incoming {
            if item.requires_user_approval && !item.approved {
                if !self
                    .computers
                    .pending_approvals
                    .iter()
                    .any(|p| p.command_id == item.command_id)
                {
                    self.computers.pending_approvals.push(item);
                }
            }
        }
    }

    fn dispatch_computer_approval_attention(
        &mut self,
        cmd: &PendingComputerCommandDto,
        cx: &mut Context<Self>,
    ) {
        cx.activate(true);
        let lang = self.active_lang_id().to_string();
        let title = tr_str(&lang, "远程操作审批", "Remote Action Approval").to_string();
        let caller = if cmd.caller_label.trim().is_empty() {
            cmd.caller_bot_id
                .map(|bid| format!("AI Bot #{bid}"))
                .unwrap_or_else(|| tr_str(&lang, "远程客户端", "Remote Client").to_string())
        } else {
            cmd.caller_label.trim().to_string()
        };
        let op_summary =
            crate::views::app_shell::shell_overlays_render::format_remote_op_human_readable(
                &cmd.operation,
                &lang,
            );
        let body = format!("{caller}: {op_summary}");
        self.window_runtime.notifications.schedule_notification(
            0,
            &title,
            &body,
            self.preferences.notifications.sound_enabled,
        );
        if !cfg!(test) && std::env::var_os("GPUI_OFFLINE_TEST").is_none() {
            let parsed = crate::platform::mac::UNNotificationParsed::new(
                1,
                cmd.caller_bot_id.unwrap_or(0),
                cmd.created_at_ms.max(1),
            );
            let _ = self
                .window_runtime
                .mac_notifications
                .show_system_notification(
                    &title,
                    &caller,
                    &op_summary,
                    self.preferences.notifications.sound_enabled,
                    parsed,
                );
        }
    }

    fn spawn_approved_local_computer_command_execution(
        &mut self,
        cmd: PendingComputerCommandDto,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let should_emit_cua_hud = matches!(
            cmd.operation,
            RemoteComputerOp::CaptureScreen
                | RemoteComputerOp::CaptureFrame { .. }
                | RemoteComputerOp::GuiInput { .. }
                | RemoteComputerOp::MouseAction { .. }
                | RemoteComputerOp::PointerEvent { .. }
                | RemoteComputerOp::KeyboardAction { .. }
                | RemoteComputerOp::KeyEvent { .. }
                | RemoteComputerOp::GetWindowState { .. }
                | RemoteComputerOp::TargetedAction { .. }
                | RemoteComputerOp::VerifyState { .. }
                | RemoteComputerOp::InvokeMenu { .. }
                | RemoteComputerOp::WindowManage { .. }
                | RemoteComputerOp::LaunchApp { .. }
                | RemoteComputerOp::KillApp { .. }
        );
        let cua_coord = if should_emit_cua_hud {
            self.ensure_cua_stream_event_subscription(cx);
            Some((
                self.ensure_fabushi_harness().computer_use_coordinator(),
                self.stage.read(cx).active_chat_id.or(Some(0)),
            ))
        } else {
            None
        };
        let c = fence.client().clone();
        let rt = c.runtime().clone();
        let tok = fence.token().to_string();
        let epoch = fence.client_epoch();
        rt.spawn(async move {
            if !c.is_same_session_epoch(epoch) {
                return;
            }
            let pre_target: Option<gpui_telegram_proto::remote_control_contracts::StreamTargetKind> =
                match &cmd.operation {
                    RemoteComputerOp::GetWindowState { pid, window_id, .. } => {
                        window_id.filter(|&w| w > 0).map(|wid| {
                            gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Window {
                                pid: *pid,
                                window_id: wid,
                                app_name: String::new(),
                                title: String::new(),
                            }
                        })
                    }
                    RemoteComputerOp::TargetedAction { target, .. } => match target {
                        gpui_telegram_proto::computer_contracts::ActionTarget::Window {
                            pid,
                            window_id,
                        } if *window_id > 0 => Some(
                            gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Window {
                                pid: *pid,
                                window_id: *window_id,
                                app_name: String::new(),
                                title: String::new(),
                            },
                        ),
                        _ => Some(
                            gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Desktop {
                                display_id: None,
                            },
                        ),
                    },
                    RemoteComputerOp::InvokeMenu { pid, window_id, .. } => {
                        window_id.filter(|&w| w > 0).map(|wid| {
                            gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Window {
                                pid: *pid,
                                window_id: wid,
                                app_name: String::new(),
                                title: String::new(),
                            }
                        })
                    }
                    RemoteComputerOp::WindowManage { pid, window_id, .. } if *window_id > 0 => {
                        Some(
                            gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Window {
                                pid: *pid,
                                window_id: *window_id,
                                app_name: String::new(),
                                title: String::new(),
                            },
                        )
                    }
                    _ => Some(
                        gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Desktop {
                            display_id: None,
                        },
                    ),
                };
            let cua_session_id = format!("pushed-local-{}", cmd.node_id);
            let mut emitted_open = false;
            if let (Some((coord, bound_chat_id)), Some(tgt)) = (&cua_coord, &pre_target) {
                coord.emit_stream_opened(
                    cua_session_id.clone(),
                    *bound_chat_id,
                    cmd.node_id.clone(),
                    tgt.clone(),
                    None,
                    gpui_telegram_proto::remote_control_contracts::WindowStreamMode::SystemPip,
                    None,
                );
                emitted_open = true;
            }
            let Some(exec_res) = gpui_telegram_client::net::api_computers::execute_approved_local_computer_command_once(
                &cmd,
            )
            .await
            else {
                return;
            };
            if let Some((ref coord, bound_chat_id)) = cua_coord {
                let parsed_stdout = serde_json::from_str::<serde_json::Value>(&exec_res.stdout).ok();
                let cua_target = pre_target.unwrap_or_else(|| {
                    let fallback_pid = match &cmd.operation {
                        RemoteComputerOp::GetWindowState { pid, .. }
                        | RemoteComputerOp::InvokeMenu { pid, .. }
                        | RemoteComputerOp::WindowManage { pid, .. } => *pid,
                        _ => 0,
                    };
                    let resolved_wid = parsed_stdout
                        .as_ref()
                        .and_then(|v| v.get("window_id").and_then(|w| w.as_u64()))
                        .unwrap_or(0);
                    let resolved_pid = parsed_stdout
                        .as_ref()
                        .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
                        .and_then(|p| u32::try_from(p).ok())
                        .filter(|&p| p > 0)
                        .unwrap_or(fallback_pid);
                    if resolved_wid > 0 && resolved_pid > 0 {
                        let app_name = parsed_stdout
                            .as_ref()
                            .and_then(|v| v.get("app_name").and_then(|s| s.as_str()))
                            .unwrap_or("")
                            .to_string();
                        let title = parsed_stdout
                            .as_ref()
                            .and_then(|v| v.get("title").and_then(|s| s.as_str()))
                            .unwrap_or("")
                            .to_string();
                        gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Window {
                            pid: resolved_pid,
                            window_id: resolved_wid,
                            app_name,
                            title,
                        }
                    } else {
                        // Never emit CGWindowID 0; fall back to Desktop stream cleanly.
                        gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Desktop {
                            display_id: None,
                        }
                    }
                });
                if !emitted_open {
                    coord.emit_stream_opened(
                        cua_session_id.clone(),
                        bound_chat_id,
                        cmd.node_id.clone(),
                        cua_target.clone(),
                        None,
                        gpui_telegram_proto::remote_control_contracts::WindowStreamMode::SystemPip,
                        None,
                    );
                }
                let ts = chrono::Utc::now().timestamp_millis();
                if let Some(frame_url) = exec_res
                    .frame_data_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = coord.publish_stream_event(
                        gpui_telegram_proto::computer_contracts::ComputerWindowStreamEventDto {
                            session_id: cua_session_id.clone(),
                            bound_chat_id,
                            node_id: cmd.node_id.clone(),
                            target: cua_target.clone(),
                            timestamp_ms: ts,
                            kind: gpui_telegram_proto::computer_contracts::ComputerWindowStreamEventKind::FrameUpdated {
                                frame: gpui_telegram_proto::remote_control_contracts::WindowStreamFrameDto {
                                    session_id: cua_session_id.clone(),
                                    seq: 0,
                                    timestamp_ms: ts,
                                    width: 0,
                                    height: 0,
                                    codec: "jpeg".to_string(),
                                    is_keyframe: true,
                                    payload_b64: frame_url.to_string(),
                                    cursor_overlay: Vec::new(),
                                    dirty_rect: None,
                                },
                            },
                        },
                    );
                }
                let live_cursors =
                    gpui_telegram_client::net::api_computers::shared_remote_engine()
                        .cua_runtime
                        .list_presence();
                for cursor in live_cursors {
                    coord.emit_agent_cursor_moved(
                        cua_session_id.clone(),
                        bound_chat_id,
                        cmd.node_id.clone(),
                        cua_target.clone(),
                        cursor,
                    );
                }
            }
            if !c.is_same_session_epoch(epoch) {
                return;
            }
            let _ = c
                .http_client
                .complete_computer_command(&tok, &cmd.command_id, &exec_res)
                .await;
        });
    }

    /// Handles a real-time computer command pushed over main WebSocket or Tailnet DERP/P2P.
    pub(crate) fn handle_pushed_computer_command(
        &mut self,
        cmd: PendingComputerCommandDto,
        cx: &mut Context<Self>,
    ) {
        let local_dev = self.client.device_id();
        if !cmd.target_device_id.trim().is_empty()
            && !local_dev.trim().is_empty()
            && cmd.target_device_id.trim() != local_dev.trim()
        {
            return;
        }
        if cmd.requires_user_approval && !cmd.approved {
            let is_new = !self
                .computers
                .pending_approvals
                .iter()
                .any(|p| p.command_id == cmd.command_id);
            if is_new {
                self.computers.pending_approvals.push(cmd.clone());
                self.dispatch_computer_approval_attention(&cmd, cx);
                self.sync_computers_to_views(cx);
                relay_poll_wake_notify().notify_waiters();
                cx.notify();
            }
            return;
        }
        let had_pending = self
            .computers
            .pending_approvals
            .iter()
            .any(|p| p.command_id == cmd.command_id);
        if had_pending {
            self.computers
                .pending_approvals
                .retain(|p| p.command_id != cmd.command_id);
            self.sync_computers_to_views(cx);
            cx.notify();
        }
        self.spawn_approved_local_computer_command_execution(cmd, cx);
    }

    /// Removes a timed-out or cancelled pending computer command approval banner immediately.
    pub(crate) fn handle_cancelled_computer_command(
        &mut self,
        command_id: &str,
        cx: &mut Context<Self>,
    ) {
        let before = self.computers.pending_approvals.len();
        self.computers
            .pending_approvals
            .retain(|p| p.command_id != command_id);
        if self.computers.pending_approvals.len() != before {
            self.sync_computers_to_views(cx);
            cx.notify();
        }
    }

    /// Registers the current local machine on login and starts the background local-command relay loop.
    pub fn register_current_host_and_start_relay(&mut self, cx: &mut Context<Self>) {
        self.ensure_remote_host_runtime_bootstrapped(cx);
        let Some(fence) = self.computer_fence() else {
            return;
        };
        if self.computers.relay_loop_started {
            return;
        }
        self.computers.relay_loop_started = true;
        self.client
            .bind_persistent_identity_dir(&self.preferences_dir);
        self.client.start_tailnet_mesh();

        // Subscribe to real-time unapproved computer commands pushed over Tailnet DERP / P2P
        // so desktop wakes immediately (<1ms) instead of waiting on the periodic HTTP poll timer.
        {
            let push_fence = fence.clone();
            let (push_tx, mut push_rx) =
                futures::channel::mpsc::unbounded::<PendingComputerCommandDto>();
            let mut tailnet_push_rx = self.client.tailnet.subscribe_computer_command_pushes();
            self.client.runtime().spawn(async move {
                loop {
                    match tailnet_push_rx.recv().await {
                        Ok(cmd) => {
                            if push_tx.unbounded_send(cmd).is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                use futures::StreamExt;
                while let Some(cmd) = push_rx.next().await {
                    let keep = weak
                        .update(app, |shell, cx| {
                            if !shell.computer_fence_matches(&push_fence) {
                                return false;
                            }
                            shell.handle_pushed_computer_command(cmd, cx);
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

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let reg_client = fence.client().clone();
            let reg_token = fence.token().to_string();
            let reg_epoch = fence.client_epoch();
            let (reg_res, list_res, tailnet_st, tailnet_waiting, assist_res, sess_res, grants_res) =
                run_on_tokio(&reg_client.clone(), async move {
                    let reg = reg_client
                        .register_current_host_computer_with_token(&reg_token, reg_epoch)
                        .await;
                    let list = reg_client
                        .list_computers_with_token(&reg_token, reg_epoch)
                        .await;
                    let (ts, waiting) = if reg_client.is_same_session_epoch(reg_epoch) {
                        (
                            Some(reg_client.tailnet_status()),
                            reg_client.tailnet_pending_approvals(),
                        )
                    } else {
                        (None, Vec::new())
                    };
                    let assist = reg_client
                        .get_remote_assist_info_with_token(&reg_token, reg_epoch)
                        .await
                        .ok();
                    let sess = reg_client
                        .list_remote_sessions_with_token(&reg_token, reg_epoch)
                        .await
                        .ok();
                    let grants = reg_client
                        .list_mcp_grants_with_token(&reg_token, reg_epoch)
                        .await
                        .ok();
                    (reg, list, ts, waiting, assist, sess, grants)
                })
                .await
                .map(|(reg, list, ts, waiting, assist, sess, grants)| {
                    (
                        reg.map_err(|e| e.to_string()),
                        list.map_err(|e| e.to_string()),
                        ts,
                        waiting,
                        assist,
                        sess,
                        grants,
                    )
                })
                .unwrap_or_else(|e| (Err(e.clone()), Err(e), None, Vec::new(), None, None, None));

            let keep = weak
                .update(app, |shell, cx| {
                    if !shell.computer_fence_matches(&fence) {
                        return false;
                    }
                    if let Ok(node) = reg_res {
                        shell.computers.current_host_node_id = Some(node.node_id);
                    }
                    if let Ok(list) = list_res {
                        shell.apply_computer_list_response(list);
                    }
                    if let Some(ts) = tailnet_st {
                        shell.computers.tailnet_status = Some(ts);
                    }
                    if let Some(cfg) = assist_res {
                        if !cfg.allow_assist {
                            shared_remote_engine().set_remote_control_enabled(false);
                        }
                        shell.computers.assist_config = Some(cfg);
                    }
                    if let Some(sr) = sess_res {
                        shell.computers.active_sessions = sr.sessions;
                    }
                    if let Some(gr) = grants_res {
                        shell.computers.mcp_grants = gr.grants;
                    }
                    shell.merge_pending_approvals(tailnet_waiting);
                    shell.sync_computers_to_views(cx);
                    cx.notify();
                    true
                })
                .unwrap_or(false);

            if !keep {
                return;
            }

            let relay_wake = relay_poll_wake_notify();
            let mut tick_count: u64 = 0;
            let mut last_heartbeat_at = std::time::Instant::now();
            loop {
                let wake_fut = relay_wake.notified();
                tokio::pin!(wake_fut);
                wake_fut.as_mut().enable();

                let poll_plan = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return None;
                        }
                        let viewing_remote = shell.overlays.computer_overlay.is_some()
                            || shell.active_panel == ActiveWorkspacePanel::RemoteComputers
                            || (shell.active_panel == ActiveWorkspacePanel::Settings
                                && shell.settings_router.read(cx).settings_section
                                    == SettingsSectionType::Computers);
                        let has_active_remote = !shell.computers.active_sessions.is_empty()
                            || !shell.computers.pending_approvals.is_empty()
                            || shared_remote_engine().hub.active_remote_count() > 0;
                        let active_remote_ui = viewing_remote || has_active_remote;
                        shell.client.tailnet.set_disco_demand_active(active_remote_ui);
                        let allow_remote = shell
                            .computers
                            .assist_config
                            .as_ref()
                            .map_or(true, |c| c.allow_assist);
                        let derp_healthy = shell.client.tailnet.is_derp_connected();
                        let ws_connected = shell.client.is_connected();
                        let push_healthy = derp_healthy || ws_connected;
                        let delay = if active_remote_ui {
                            Duration::from_secs(3)
                        } else if push_healthy {
                            Duration::from_secs(180)
                        } else {
                            Duration::from_secs(4)
                        };
                        Some((delay, active_remote_ui, push_healthy, allow_remote))
                    })
                    .ok()
                    .flatten();
                let Some((delay, active_remote_ui, push_healthy, allow_remote)) = poll_plan else {
                    break;
                };
                let timer = std::pin::pin!(app.background_executor().timer(delay));
                let _ = futures::future::select(timer, wake_fut).await;
                tick_count = tick_count.wrapping_add(1);

                if !fence.preflight_ui(&weak, app).await {
                    break;
                }

                let heartbeat_interval = if !active_remote_ui && push_healthy {
                    Duration::from_secs(180)
                } else {
                    Duration::from_secs(60)
                };
                let do_heartbeat =
                    allow_remote && last_heartbeat_at.elapsed() >= heartbeat_interval;
                if do_heartbeat {
                    last_heartbeat_at = std::time::Instant::now();
                }
                let skip_http_command_poll = !active_remote_ui && push_healthy;
                let poll_client = fence.client().clone();
                let poll_token = fence.token().to_string();
                let poll_epoch = fence.client_epoch();
                let (relay_res, list_res, tailnet_st, tailnet_waiting, sess_res) =
                    run_on_tokio(&poll_client.clone(), async move {
                        if do_heartbeat {
                            let _ = poll_client
                                .register_current_host_computer_with_token(&poll_token, poll_epoch)
                                .await;
                        }
                        let relay = if skip_http_command_poll {
                            Ok(Vec::new())
                        } else {
                            poll_client
                                .process_ready_local_computer_commands_with_token(
                                    &poll_token,
                                    poll_epoch,
                                )
                                .await
                        };
                        let list = poll_client
                            .list_computers_with_token(&poll_token, poll_epoch)
                            .await;
                        let (ts, waiting) = if poll_client.is_same_session_epoch(poll_epoch) {
                            (
                                Some(poll_client.tailnet_status()),
                                poll_client.tailnet_pending_approvals(),
                            )
                        } else {
                            (None, Vec::new())
                        };
                        let sess = if tick_count % 3 == 0 || active_remote_ui {
                            poll_client
                                .list_remote_sessions_with_token(&poll_token, poll_epoch)
                                .await
                                .ok()
                        } else {
                            None
                        };
                        (relay, list, ts, waiting, sess)
                    })
                    .await
                    .map(|(r, l, ts, waiting, sess)| {
                        (
                            r.map_err(|e| e.to_string()),
                            l.map_err(|e| e.to_string()),
                            ts,
                            waiting,
                            sess,
                        )
                    })
                    .unwrap_or_else(|e| (Err(e.clone()), Err(e), None, Vec::new(), None));

                let cont = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return false;
                        }
                        let prev_computers = shell.computers.computers.clone();
                        let prev_host_id = shell.computers.current_host_node_id.clone();
                        let prev_approvals = shell.computers.pending_approvals.clone();
                        let prev_tailnet = shell.computers.tailnet_status.clone();
                        let prev_sessions = shell.computers.active_sessions.clone();

                        if let Ok(list) = list_res {
                            shell.apply_computer_list_response(list);
                        }
                        if let Ok(waiting) = relay_res {
                            shell.merge_pending_approvals(waiting);
                        }
                        if let Some(ts) = tailnet_st {
                            shell.computers.tailnet_status = Some(ts);
                        }
                        if let Some(sr) = sess_res {
                            shell.computers.active_sessions = sr.sessions;
                        }
                        shell.merge_pending_approvals(tailnet_waiting);

                        let include_volatile_telemetry = shell.overlays.computer_overlay.is_some()
                            || shell.active_panel == ActiveWorkspacePanel::RemoteComputers
                            || (shell.active_panel == ActiveWorkspacePanel::Settings
                                && shell.settings_router.read(cx).settings_section
                                    == SettingsSectionType::Computers);

                        let state_changed = computers_sync_state_changed(
                            &prev_computers,
                            &shell.computers.computers,
                            &prev_host_id,
                            &shell.computers.current_host_node_id,
                            &prev_approvals,
                            &shell.computers.pending_approvals,
                            &prev_tailnet,
                            &shell.computers.tailnet_status,
                            &prev_sessions,
                            &shell.computers.active_sessions,
                            include_volatile_telemetry,
                        );
                        if state_changed {
                            shell.sync_computers_to_views(cx);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);

                if !cont {
                    break;
                }
            }
        })
        .detach();
    }

    /// Refreshes the computer inventory and pending approvals off the UI thread.
    pub fn refresh_computers(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let (res, ts, waiting) = run_on_tokio(&c.clone(), async move {
                let list = c
                    .list_computers_with_token(&tok, epoch)
                    .await
                    .map_err(|e| e.to_string());
                let (ts, waiting) = if c.is_same_session_epoch(epoch) {
                    (Some(c.tailnet_status()), c.tailnet_pending_approvals())
                } else {
                    (None, Vec::new())
                };
                (list, ts, waiting)
            })
            .await
            .unwrap_or_else(|e| (Err(e), None, Vec::new()));
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                if let Some(ts) = ts {
                    shell.computers.tailnet_status = Some(ts);
                }
                let ok = res.is_ok();
                if let Ok(list) = res {
                    shell.apply_computer_list_response(list);
                }
                shell.merge_pending_approvals(waiting);
                if ok || shell.computers.tailnet_status.is_some() {
                    shell.sync_computers_to_views(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Ensures the active Inspector AI Bot gets its computer inventory, `BotComputerProfileDto`,
    /// and live Settings AI model catalog.
    pub fn sync_active_bot_computer_to_inspector(&mut self, cx: &mut Context<Self>) {
        self.sync_computers_to_views(cx);
        self.sync_cached_ai_models_to_inspector(cx);
        let Some(bot_id) = self.effective_inspector_bot_id(cx) else {
            return;
        };
        let local_policy = self.resolve_effective_bot_runtime_policy(bot_id as i64);
        self.inspector.update(cx, |insp, icx| {
            insp.apply_bot_runtime_policy(&local_policy);
            icx.notify();
        });
        let Some(fence) = self.computer_fence() else {
            return;
        };
        if self.computers.computers.is_empty() {
            self.refresh_computers(cx);
        }
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                c.get_bot_computer_profile_with_token(&tok, epoch, bot_id)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                if let Ok(profile) = res {
                    shell.computers.bot_profiles.insert(bot_id, profile.clone());
                    if shell.effective_inspector_bot_id(cx) == Some(bot_id) {
                        let effective_policy =
                            shell.resolve_effective_bot_runtime_policy(bot_id as i64);
                        shell.inspector.update(cx, |insp, icx| {
                            insp.sync_bot_computer_profile(Some(profile));
                            insp.apply_bot_runtime_policy(&effective_policy);
                            icx.notify();
                        });
                    }
                    shell.sync_model_picker_to_stage(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the interactive `ComputerWorkbench` overlay bound to `node_id` on the Desktop tab.
    pub fn open_remote_workbench_for_node(&mut self, node_id: String, cx: &mut Context<Self>) {
        self.open_remote_workbench_for_node_with_tab(node_id, WorkbenchTab::DesktopScreen, cx);
    }

    /// Opens the interactive `ComputerWorkbench` overlay bound to `node_id` on `initial_tab`.
    pub fn open_remote_workbench_for_node_with_tab(
        &mut self,
        node_id: String,
        initial_tab: WorkbenchTab,
        cx: &mut Context<Self>,
    ) {
        self.open_remote_workbench_for_node_with_assist(node_id, initial_tab, None, None, cx);
    }

    /// Opens `ComputerWorkbench` for `node_id`, optionally carrying a cross-account Remote Assist
    /// `session_id` and `temp_relay_token`.
    pub fn open_remote_workbench_for_node_with_assist(
        &mut self,
        node_id: String,
        initial_tab: WorkbenchTab,
        assist_session_id: Option<String>,
        assist_relay_token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let node_opt = self
            .computers
            .computers
            .iter()
            .find(|c| c.node_id == node_id)
            .cloned();
        let fallback_name = node_opt
            .as_ref()
            .map(|n| n.display_name.clone())
            .unwrap_or_else(|| node_id.clone());
        let peer_opt = self
            .computers
            .tailnet_status
            .as_ref()
            .and_then(|ts| {
                ts.peers.iter().find(|p| {
                    p.node_id == node_id
                        || node_opt
                            .as_ref()
                            .and_then(|n| n.device_id.as_deref())
                            .is_some_and(|did| !did.is_empty() && p.device_id == did)
                })
            })
            .cloned();

        let is_local_node = node_opt.as_ref().is_some_and(|n| n.is_current_device);
        let initial_local_perm_snap = if is_local_node && cfg!(target_os = "macos") {
            request_permissions_refresh(true);
            Some(cached_permissions_snapshot())
        } else {
            None
        };
        let defer_initial_capture = initial_tab == WorkbenchTab::DesktopScreen
            && initial_local_perm_snap.as_ref().is_some_and(|snap| {
                should_defer_local_capture_for_permissions(
                    is_local_node,
                    cfg!(target_os = "macos"),
                    snap.screen_state,
                )
            });

        let overlay = cx.new(|wcx| {
            let mut wb = ComputerWorkbench::new_live(fallback_name, pal, &lang);
            if let Some(ref node) = node_opt {
                wb.set_target_node(node);
            } else {
                wb.node_id = Some(node_id.clone());
            }
            if peer_opt.is_some() {
                wb.sync_tailnet_peer_state(peer_opt.as_ref());
            }
            wb.assist_session_id = assist_session_id.clone();
            wb.assist_relay_token = assist_relay_token.clone();
            if wb.assist_relay_token.is_some() {
                wb.is_connected = true;
                wb.connection_state = StreamConnectionState::Connecting;
            }
            wb.active_tab = initial_tab;
            if initial_tab == WorkbenchTab::RemoteTerminal {
                wb.terminal_focused = true;
                wb.ensure_terminal_view(wcx);
                if let Some(term) = wb.terminal_view.as_ref() {
                    term.update(wcx, |t, _| t.is_focused = true);
                }
            }
            if defer_initial_capture {
                if let Some(ref snap) = initial_local_perm_snap {
                    wb.needs_screen_permission_guide = true;
                    if !snap.accessibility_granted {
                        wb.needs_accessibility_permission_guide = true;
                    }
                    wb.show_toast(
                        if snap.screen_state.needs_restart() {
                            tr_str(
                                &wb.language_id,
                                "录屏权限已在系统设置中开启，请点击「重启 Fabushi」使其生效",
                                "Screen Recording enabled in Settings — click Restart Fabushi to apply",
                            )
                        } else {
                            tr_str(
                                &wb.language_id,
                                "未获取到录屏权限：请点击「在设置中开启」并将悬浮卡片中的 Fabushi 拖入系统设置列表",
                                "Screen Recording required: click Open in Settings and drag Fabushi into the list",
                            )
                        },
                        true,
                    );
                }
            }
            wb.ensure_terminal_input(wcx);
            wb
        });

        let nid_for_obs = node_id.clone();
        let wb_wake_notify = Arc::clone(workbench_wake_notify());
        let wb_wake_for_obs = Arc::clone(&wb_wake_notify);
        let mut prev_term_focus: Option<(WorkbenchTab, bool, bool, Option<usize>)> = None;
        cx.observe(&overlay, move |shell, ov, cx| {
            wb_wake_for_obs.notify_waiters();
            let (close, cmds, cur_term_focus) = ov.update(cx, |w, wcx| {
                let (pty_focused, renaming_tab) = w
                    .terminal_view
                    .as_ref()
                    .map(|t| {
                        let tv = t.read(wcx);
                        (tv.is_focused, tv.renaming_tab_index)
                    })
                    .unwrap_or((false, None));
                let focus = (w.active_tab == WorkbenchTab::RemoteTerminal
                    && (w.terminal_focused || pty_focused || renaming_tab.is_some()))
                .then_some((w.active_tab, w.terminal_focused, pty_focused, renaming_tab));
                (w.should_close, w.take_commands(), focus)
            });
            if close {
                hide_drag_hud();
                shell.hide_remote_computer(cx);
                return;
            }
            if shell.is_authenticated
                && !shell.overlays.is_passcode_locked
                && (prev_term_focus.is_some() || cur_term_focus.is_some())
                && cur_term_focus != prev_term_focus
            {
                shell.clear_all_ime_preedits(cx);
            }
            prev_term_focus = cur_term_focus;
            for command in cmds {
                shell.handle_workbench_command(nid_for_obs.clone(), command, ov.clone(), cx);
            }
        })
        .detach();

        self.occlude_browser_for_overlay(cx);
        self.prepare_for_computer_overlay_open(cx);
        self.overlays.computer_overlay = Some(overlay.clone());
        self.sync_computers_visibility_and_tailnet_demand(cx);
        relay_poll_wake_notify().notify_waiters();
        self.reconcile_chat_scoped_toasts(cx);

        // Drain any initial commands queued during workbench construction (e.g. initial PTY NewSession).
        let init_cmds = overlay.update(cx, |w, _| w.take_commands());
        for cmd in init_cmds {
            self.handle_workbench_command(node_id.clone(), cmd, overlay.clone(), cx);
        }

        // Query multi-monitor layout & CUA 2.0 host capabilities immediately.
        self.handle_workbench_command(
            node_id.clone(),
            WorkbenchCommand::ListDisplays,
            overlay.clone(),
            cx,
        );
        self.fetch_remote_host_capabilities(node_id.clone(), overlay.clone(), cx);
        if initial_tab == WorkbenchTab::RemoteFiles {
            let cwd = overlay.read(cx).remote_cwd.clone();
            self.handle_workbench_command(
                node_id.clone(),
                WorkbenchCommand::ListFiles { path: cwd },
                overlay.clone(),
                cx,
            );
        }

        // Start continuous adaptive frame streaming loop & incremental PTY output stream loop.
        self.spawn_remote_stream_loop(
            node_id.clone(),
            overlay.clone(),
            Arc::clone(&wb_wake_notify),
            cx,
        );
        self.spawn_remote_terminal_stream_loop(node_id, overlay, wb_wake_notify, cx);
        cx.notify();
    }

    /// Invoked from `AppShell::hide_remote_computer` before dropping `computer_overlay`:
    /// cancels active streaming loops and emits `KeyEvent { action: "release_all" }` so
    /// held modifier keys never stick on the remote host.
    pub(crate) fn on_remote_workbench_closing(&mut self, cx: &mut Context<Self>) {
        let Some(ov) = self.overlays.computer_overlay.clone() else {
            return;
        };
        let (node_id_opt, macos_remap, relay_token) = ov.update(cx, |wb, wcx| {
            wb.stream_generation = wb.stream_generation.wrapping_add(1);
            wcx.notify();
            (
                wb.node_id.clone(),
                wb.stream_settings.macos_hotkey_mapping,
                wb.assist_relay_token.clone(),
            )
        });
        let Some(node_id) = node_id_opt else {
            return;
        };
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let c = fence.client().clone();
        let req = RemoteComputerCommandRequest {
            node_id,
            caller_device_id: Some(c.device_id()),
            caller_bot_id: None,
            caller_label,
            operation: RemoteComputerOp::KeyEvent {
                action: "release_all".to_string(),
                key: None,
                scancode: None,
                text: None,
                modifiers: Vec::new(),
                macos_remap: Some(macos_remap),
            },
        };
        let tok = fence.token().to_string();
        let epoch = fence.client_epoch();
        self.client.runtime().spawn(async move {
            let _ =
                execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await;
        });
    }

    /// Responds to an incoming Remote Assist host-consent request (`accept` / `view_only` / deny).
    pub(crate) fn respond_pending_assist_consent(
        &mut self,
        session_id: String,
        accept: bool,
        view_only: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        if !accept {
            self.computers
                .active_sessions
                .retain(|s| s.session_id != session_id);
        } else if let Some(sess) = self
            .computers
            .active_sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            sess.consent_status = Some("approved".to_string());
            sess.permissions = Some(RemoteAssistPermissionsDto {
                view_only,
                allow_clipboard: !view_only,
                allow_file_transfer: false,
                allow_audio: true,
                allow_terminal: false,
            });
        }
        self.sync_computers_to_views(cx);
        cx.notify();

        let body = RemoteAssistRespondRequest {
            accept,
            permissions: accept.then_some(RemoteAssistPermissionsDto {
                view_only,
                allow_clipboard: !view_only,
                allow_file_transfer: false,
                allow_audio: true,
                allow_terminal: false,
            }),
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let sid = session_id.clone();
            let res = run_on_tokio(&c.clone(), async move {
                c.respond_remote_assist_with_token(&tok, epoch, &sid, &body)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
            .await
            .and_then(|inner| inner);

            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                match res {
                    Ok(()) => {
                        if accept {
                            if view_only {
                                shell.enqueue_computer_toast(
                                    "已接受远程协助（仅允许观看）",
                                    "Remote assist accepted (view-only)",
                                    2200,
                                    cx,
                                );
                            } else {
                                shell.enqueue_computer_toast(
                                    "已接受远程协助控制请求",
                                    "Remote assist control accepted",
                                    2200,
                                    cx,
                                );
                            }
                        } else {
                            shell.enqueue_computer_toast(
                                "已拒绝远程协助请求",
                                "Remote assist request declined",
                                2000,
                                cx,
                            );
                        }
                        shell.refresh_remote_assist_and_grants(cx);
                    }
                    Err(err) => {
                        let pfx = tr_str(
                            shell.active_lang_id(),
                            "响应远程协助失败",
                            "Failed to respond to assist request",
                        );
                        shell.show_non_chat_toast(format!("{pfx}: {err}"), 2600, cx);
                        shell.refresh_remote_assist_and_grants(cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Continuous adaptive frame streaming loop using `RemoteComputerOp::CaptureFrame` (Tailnet P2P first)
    /// with measured RTT/FPS/bitrate/decode_ms telemetry, idle frame-hash skip, and exponential backoff reconnect.
    fn spawn_remote_stream_loop(
        &mut self,
        node_id: String,
        overlay: Entity<ComputerWorkbench>,
        wb_wake_notify: Arc<tokio::sync::Notify>,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let my_gen = overlay.read(cx).stream_generation;
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut reconnect_attempt: u32 = 0;
            let mut last_clip_poll_at = Instant::now();
            let mut last_presence_poll_at = Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now);

            loop {
                let wake_fut = wb_wake_notify.notified();
                tokio::pin!(wake_fut);
                wake_fut.as_mut().enable();

                let tick_cfg = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence)
                            || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                        {
                            return None;
                        }
                        let wb = overlay.read(cx);
                        if wb.stream_generation != my_gen || wb.should_close {
                            return None;
                        }
                        let paused = wb.active_tab != WorkbenchTab::DesktopScreen
                            || wb.needs_screen_permission_guide
                            || wb.force_local_permission_modal;
                        Some((
                            paused,
                            wb.stream_settings.clone(),
                            wb.telemetry.last_frame_hash,
                            wb.is_clipboard_synced,
                            wb.last_remote_clipboard_seq,
                            wb.assist_relay_token.clone(),
                        ))
                    })
                    .ok()
                    .flatten();

                let Some((
                    paused,
                    settings,
                    last_hash,
                    clip_sync_enabled,
                    last_clip_seq,
                    relay_token,
                )) = tick_cfg
                else {
                    break;
                };

                if paused {
                    let safety_timer =
                        std::pin::pin!(app.background_executor().timer(Duration::from_secs(30)));
                    let _ = futures::future::select(wake_fut, safety_timer).await;
                    continue;
                }

                let (quality, max_w, max_h) = capture_params_for_quality(settings.quality);
                let c = fence.client().clone();
                let tok = fence.token().to_string();
                let epoch = fence.client_epoch();
                let req = RemoteComputerCommandRequest {
                    node_id: node_id.clone(),
                    caller_device_id: Some(c.device_id()),
                    caller_bot_id: None,
                    caller_label: caller_label.clone(),
                    operation: RemoteComputerOp::CaptureFrame {
                        display_id: Some(settings.display_index),
                        quality: Some(quality),
                        max_width: max_w,
                        max_height: max_h,
                        include_cursor: Some(true),
                        last_frame_hash: last_hash,
                        format: Some("jpeg".to_string()),
                    },
                };

                let t0 = Instant::now();
                let res = run_on_tokio(&c.clone(), async move {
                    execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
                })
                .await
                .and_then(|inner| inner);
                let rtt_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                let now_ms = unix_now_ms().max(0) as u64;

                let next_wait_ms = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence)
                            || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                        {
                            return None;
                        }
                        if overlay.read(cx).stream_generation != my_gen {
                            return None;
                        }
                        match res {
                            Ok(out) if out.ok => {
                                reconnect_attempt = 0;
                                let delay = overlay.update(cx, |wb, wcx| {
                                    if let Ok(frame) =
                                        serde_json::from_str::<RemoteStreamFrameDto>(&out.stdout)
                                    {
                                        wb.apply_stream_frame(&frame, rtt_ms, now_ms);
                                    } else if let Some(ref data_url) = out.frame_data_url {
                                        let dec_t0 = Instant::now();
                                        let bytes_len =
                                            decode_data_url_image_with_bytes(data_url)
                                                .map(|(_, b, _)| b.len())
                                                .unwrap_or(0);
                                        wb.update_frame_url(Some(data_url.clone()));
                                        let dec_ms = dec_t0.elapsed().as_millis() as u32;
                                        wb.is_connected = true;
                                        wb.connection_state = StreamConnectionState::Connected;
                                        wb.telemetry.record_frame(
                                            bytes_len,
                                            rtt_ms,
                                            out.duration_ms as u32,
                                            dec_ms,
                                            false,
                                            "PNG",
                                            0,
                                            0,
                                            None,
                                            now_ms,
                                        );
                                        wb.device.fps = wb.telemetry.measured_fps;
                                        wb.device.latency_ms = wb.telemetry.rtt_ms;
                                    }
                                    let wait = wb.telemetry.recommended_next_interval_ms(
                                        wb.stream_settings.target_fps,
                                        false,
                                    );
                                    wcx.notify();
                                    wait
                                });
                                if clip_sync_enabled
                                    && last_clip_poll_at.elapsed() >= Duration::from_millis(2500)
                                {
                                    last_clip_poll_at = Instant::now();
                                    shell.poll_remote_clipboard_once(
                                        node_id.clone(),
                                        last_clip_seq,
                                        overlay.clone(),
                                        cx,
                                    );
                                }
                                if last_presence_poll_at.elapsed() >= Duration::from_millis(2000) {
                                    last_presence_poll_at = Instant::now();
                                    shell.poll_remote_presence_once(
                                        node_id.clone(),
                                        overlay.clone(),
                                        cx,
                                    );
                                }
                                Some(delay.max(12))
                            }
                            Ok(out) => {
                                let lower_err = out.stderr.to_ascii_lowercase();
                                let is_perm = out.stdout.contains("fallback_png_permission_denied")
                                    || lower_err.contains("permission")
                                    || lower_err.contains("tcc")
                                    || lower_err.contains("screen_recording")
                                    || out.stderr.contains("-3801")
                                    || out.stderr.contains("录屏");
                                let is_pending = lower_err.contains("approval")
                                    || lower_err.contains("pending")
                                    || out.stderr.contains("审批");
                                if is_perm {
                                    overlay.update(cx, |wb, wcx| {
                                        wb.needs_screen_permission_guide = true;
                                        wb.remote_permission_error = if !out.stderr.is_empty() {
                                            Some(out.stderr.clone())
                                        } else {
                                            None
                                        };
                                        if wb.is_local_device {
                                            request_permissions_refresh(true);
                                        }
                                        wcx.notify();
                                    });
                                    Some(500)
                                } else if is_pending {
                                    overlay.update(cx, |wb, wcx| {
                                        wb.show_toast(out.stderr.clone(), false);
                                        wcx.notify();
                                    });
                                    Some(1500)
                                } else {
                                    reconnect_attempt = reconnect_attempt.saturating_add(1);
                                    let retry_ms =
                                        StreamConnectionState::backoff_delay_ms(reconnect_attempt);
                                    overlay.update(cx, |wb, wcx| {
                                        wb.is_connected = false;
                                        wb.telemetry.last_frame_hash = None;
                                        wb.connection_state =
                                            StreamConnectionState::Reconnecting {
                                                attempt: reconnect_attempt,
                                                next_retry_ms: retry_ms,
                                                last_error: out.stderr.clone(),
                                            };
                                        wcx.notify();
                                    });
                                    Some(retry_ms)
                                }
                            }
                            Err(err) => {
                                reconnect_attempt = reconnect_attempt.saturating_add(1);
                                let retry_ms =
                                    StreamConnectionState::backoff_delay_ms(reconnect_attempt);
                                overlay.update(cx, |wb, wcx| {
                                    wb.is_connected = false;
                                    wb.telemetry.last_frame_hash = None;
                                    wb.connection_state = StreamConnectionState::Reconnecting {
                                        attempt: reconnect_attempt,
                                        next_retry_ms: retry_ms,
                                        last_error: err,
                                    };
                                    wcx.notify();
                                });
                                Some(retry_ms)
                            }
                        }
                    })
                    .ok()
                    .flatten();

                let Some(wait_ms) = next_wait_ms else {
                    break;
                };
                app.background_executor()
                    .timer(Duration::from_millis(wait_ms))
                    .await;
            }
        })
        .detach();
    }

    /// Continuous incremental PTY byte stream reader active only when `RemoteTerminal` tab is selected.
    fn spawn_remote_terminal_stream_loop(
        &mut self,
        node_id: String,
        overlay: Entity<ComputerWorkbench>,
        wb_wake_notify: Arc<tokio::sync::Notify>,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            loop {
                let wake_fut = wb_wake_notify.notified();
                tokio::pin!(wake_fut);
                wake_fut.as_mut().enable();

                let cursor_opt = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence)
                            || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                        {
                            return None;
                        }
                        let wb = overlay.read(cx);
                        if wb.should_close {
                            return None;
                        }
                        if wb.active_tab != WorkbenchTab::RemoteTerminal {
                            return Some(None);
                        }
                        let cursor = wb
                            .terminal_view
                            .as_ref()
                            .and_then(|tv| tv.read(cx).active_remote_stream_cursor());
                        Some(cursor.map(|(sid, seq)| (sid, seq, wb.assist_relay_token.clone())))
                    })
                    .ok()
                    .flatten();

                let Some(maybe_active) = cursor_opt else {
                    break;
                };
                let Some((session_id, since_seq, relay_token)) = maybe_active else {
                    let safety_timer =
                        std::pin::pin!(app.background_executor().timer(Duration::from_secs(30)));
                    let _ = futures::future::select(wake_fut, safety_timer).await;
                    continue;
                };

                let c = fence.client().clone();
                let tok = fence.token().to_string();
                let epoch = fence.client_epoch();
                let req = RemoteComputerCommandRequest {
                    node_id: node_id.clone(),
                    caller_device_id: Some(c.device_id()),
                    caller_bot_id: None,
                    caller_label: caller_label.clone(),
                    operation: RemoteComputerOp::TerminalStreamRead {
                        session_id: session_id.clone(),
                        since_seq: Some(since_seq),
                        max_bytes: Some(32 * 1024),
                    },
                };

                let res = run_on_tokio(&c.clone(), async move {
                    execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
                })
                .await
                .and_then(|inner| inner);

                let got_bytes = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence)
                            || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                        {
                            return None;
                        }
                        let mut had_data = false;
                        if let Ok(out) = res {
                            if out.ok {
                                let (bytes, next_seq, alive) =
                                    parse_terminal_stream_output(&out.stdout);
                                if !bytes.is_empty() || next_seq.is_some() || alive == Some(false) {
                                    had_data = !bytes.is_empty();
                                    overlay.update(cx, |wb, wcx| {
                                        if !bytes.is_empty() {
                                            wb.feed_pty_output(Some(&session_id), &bytes, wcx);
                                        }
                                        if let Some(term) = wb.terminal_view.as_ref() {
                                            term.update(wcx, |t, tcx| {
                                                if let Some(seq) = next_seq {
                                                    t.advance_output_seq(&session_id, seq);
                                                }
                                                if alive == Some(false) {
                                                    t.mark_session_exited(&session_id, 0);
                                                }
                                                tcx.notify();
                                            });
                                        }
                                        wcx.notify();
                                    });
                                }
                            }
                        }
                        Some(had_data)
                    })
                    .ok()
                    .flatten();

                let Some(had_data) = got_bytes else {
                    break;
                };
                let delay = if had_data { 50 } else { 150 };
                app.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
            }
        })
        .detach();
    }

    fn poll_remote_clipboard_once(
        &mut self,
        node_id: String,
        since_seq: u64,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let relay_token = overlay.read(cx).assist_relay_token.clone();
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let c = fence.client().clone();
        let device_id = c.device_id();
        let req = RemoteComputerCommandRequest {
            node_id,
            caller_device_id: Some(device_id.clone()),
            caller_bot_id: None,
            caller_label,
            operation: RemoteComputerOp::SyncClipboard {
                op: "get".to_string(),
                text: None,
                seq: Some(since_seq),
                origin: Some(device_id),
            },
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence)
                    || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                {
                    return;
                }
                if let Ok(out) = res {
                    if out.ok {
                        let (txt_opt, seq_opt) = parse_clipboard_sync_response(&out.stdout);
                        if let Some(txt) = txt_opt {
                            let should_apply = overlay.update(cx, |wb, _| {
                                if !wb.is_clipboard_synced {
                                    return false;
                                }
                                if wb.last_synced_clipboard_text.as_deref() == Some(txt.as_str()) {
                                    return false;
                                }
                                if let Some(s) = seq_opt {
                                    if s <= wb.last_remote_clipboard_seq {
                                        return false;
                                    }
                                    wb.last_remote_clipboard_seq = s;
                                }
                                wb.last_synced_clipboard_text = Some(txt.clone());
                                true
                            });
                            if should_apply {
                                cx.write_to_clipboard(ClipboardItem::new_string(txt));
                            }
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn fetch_remote_host_capabilities(
        &mut self,
        node_id: String,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) || std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return;
        }
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let relay_token = overlay.read(cx).assist_relay_token.clone();
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let c = fence.client().clone();
        let req = RemoteComputerCommandRequest {
            node_id,
            caller_device_id: Some(c.device_id()),
            caller_bot_id: None,
            caller_label,
            operation: RemoteComputerOp::GetCapabilities,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence)
                    || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                {
                    return;
                }
                if let Ok(out) = res {
                    if out.ok {
                        if let Ok(caps) = serde_json::from_str::<HostCapabilitiesDto>(&out.stdout) {
                            overlay.update(cx, |wb, wcx| {
                                if wb.set_host_capabilities(Some(caps)) {
                                    wcx.notify();
                                }
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn poll_remote_presence_once(
        &mut self,
        node_id: String,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let relay_token = overlay.read(cx).assist_relay_token.clone();
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let c = fence.client().clone();
        let req = RemoteComputerCommandRequest {
            node_id,
            caller_device_id: Some(c.device_id()),
            caller_bot_id: None,
            caller_label,
            operation: RemoteComputerOp::ListPresence,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence)
                    || shell.overlays.computer_overlay.as_ref() != Some(&overlay)
                {
                    return;
                }
                if let Ok(out) = res {
                    if out.ok {
                        if let Ok(cursors) =
                            serde_json::from_str::<Vec<AgentCursorPresenceDto>>(&out.stdout)
                        {
                            overlay.update(cx, |wb, wcx| {
                                if wb.set_agent_cursors(cursors) {
                                    wcx.notify();
                                }
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn capture_and_save_remote_screenshot(
        &mut self,
        node_id: String,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        let cached = overlay.read(cx).last_frame_bytes.clone();
        if let Some((raw_bytes, fmt)) = cached {
            match save_remote_screenshot_png(&raw_bytes, fmt, &self.app_root_dir) {
                Ok((saved_path, png_bytes)) => {
                    let img = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes);
                    cx.write_to_clipboard(ClipboardItem::from(ClipboardEntry::from(img)));
                    let fname = saved_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("screenshot.png")
                        .to_string();
                    overlay.update(cx, |wb, wcx| {
                        let msg = if wb.language_id.starts_with("zh") {
                            format!("截屏已保存并复制到剪贴板: {fname}")
                        } else {
                            format!("Screenshot saved & copied: {fname}")
                        };
                        wb.show_toast(msg, false);
                        wcx.notify();
                    });
                }
                Err(err) => {
                    overlay.update(cx, |wb, wcx| {
                        wb.show_toast(err, true);
                        wcx.notify();
                    });
                }
            }
            return;
        }

        // No cached frame yet — fetch a fresh high-res PNG capture then save + copy!
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let relay_token = overlay.read(cx).assist_relay_token.clone();
        let display_id = overlay.read(cx).stream_settings.display_index;
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let c = fence.client().clone();
        let req = RemoteComputerCommandRequest {
            node_id,
            caller_device_id: Some(c.device_id()),
            caller_bot_id: None,
            caller_label,
            operation: RemoteComputerOp::CaptureFrame {
                display_id: Some(display_id),
                quality: Some(95),
                max_width: None,
                max_height: None,
                include_cursor: Some(true),
                last_frame_hash: None,
                format: Some("png".to_string()),
            },
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                match res {
                    Ok(out) if out.ok => {
                        let raw_opt = serde_json::from_str::<RemoteStreamFrameDto>(&out.stdout)
                            .ok()
                            .and_then(|f| {
                                crate::views::computer_workbench::decode_codec_frame_image(
                                    &f.codec,
                                    &f.data_b64,
                                )
                                .map(|(_, bytes, fmt)| (bytes, fmt))
                            })
                            .or_else(|| {
                                out.frame_data_url
                                    .as_deref()
                                    .and_then(decode_data_url_image_with_bytes)
                                    .map(|(_, bytes, fmt)| (bytes, fmt))
                            });
                        if let Some((bytes, fmt)) = raw_opt {
                            match save_remote_screenshot_png(&bytes, fmt, &shell.app_root_dir) {
                                Ok((path, png_bytes)) => {
                                    let img =
                                        gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes);
                                    cx.write_to_clipboard(ClipboardItem::from(
                                        ClipboardEntry::from(img),
                                    ));
                                    let fname = path
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("screenshot.png")
                                        .to_string();
                                    overlay.update(cx, |wb, wcx| {
                                        let msg = if wb.language_id.starts_with("zh") {
                                            format!("截屏已保存并复制到剪贴板: {fname}")
                                        } else {
                                            format!("Screenshot saved & copied: {fname}")
                                        };
                                        wb.show_toast(msg, false);
                                        wcx.notify();
                                    });
                                }
                                Err(err) => {
                                    overlay.update(cx, |wb, wcx| {
                                        wb.show_toast(err, true);
                                        wcx.notify();
                                    });
                                }
                            }
                        } else {
                            overlay.update(cx, |wb, wcx| {
                                wb.show_toast(
                                    tr_str(
                                        &wb.language_id,
                                        "截屏未返回图像数据",
                                        "Screenshot returned no image data",
                                    ),
                                    true,
                                );
                                wcx.notify();
                            });
                        }
                    }
                    Ok(out) => {
                        overlay.update(cx, |wb, wcx| {
                            wb.show_toast(out.stderr, true);
                            wcx.notify();
                        });
                    }
                    Err(err) => {
                        overlay.update(cx, |wb, wcx| {
                            wb.show_toast(err, true);
                            wcx.notify();
                        });
                    }
                }
            });
        })
        .detach();
    }

    fn start_remote_file_upload(
        &mut self,
        node_id: String,
        remote_dir: String,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let prompt_title = tr_str(
            self.active_lang_id(),
            "选择要上传到远程电脑的文件",
            "Choose file(s) to upload to remote computer",
        );
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(gpui::SharedString::from(prompt_title)),
        });
        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let relay_token = overlay.read(cx).assist_relay_token.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            const CHUNK_SIZE: usize = 256 * 1024;
            for local_path in paths {
                let Ok(bytes) = std::fs::read(&local_path) else {
                    continue;
                };
                let file_name = local_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(sanitize_download_filename)
                    .unwrap_or_else(|| "upload.bin".to_string());
                let remote_path = if remote_dir.trim().is_empty() || remote_dir.trim() == "~" {
                    format!("~/{file_name}")
                } else {
                    format!("{}/{}", remote_dir.trim_end_matches('/'), file_name)
                };
                let total_bytes = bytes.len() as u64;
                let transfer_id = format!("up-{}-{}", unix_now_ms(), file_name);
                let now = unix_now_ms();
                let task = FileTransferTaskDto {
                    transfer_id: transfer_id.clone(),
                    direction: FileTransferDirection::Upload,
                    local_path: local_path.to_string_lossy().to_string(),
                    remote_path: remote_path.clone(),
                    total_bytes,
                    transferred_bytes: 0,
                    chunk_size: CHUNK_SIZE as u32,
                    sha256: None,
                    status: FileTransferStatus::Running,
                    conflict_policy: FileConflictPolicy::Overwrite,
                    error: None,
                    created_at_ms: now,
                    updated_at_ms: now,
                };
                let alive = weak
                    .update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return false;
                        }
                        overlay.update(cx, |wb, wcx| {
                            wb.file_drawer_open = true;
                            wb.upsert_file_transfer(task.clone());
                            wcx.notify();
                        });
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }

                let c = fence.client().clone();
                let tok = fence.token().to_string();
                let epoch = fence.client_epoch();
                let start_t = Instant::now();
                let mut offset: usize = 0;
                let mut chunk_idx: u32 = 0;
                let mut failed_err: Option<String> = None;

                // Initialize upload session on remote host FileTransferManager.
                let init_req = RemoteComputerCommandRequest {
                    node_id: node_id.clone(),
                    caller_device_id: Some(c.device_id()),
                    caller_bot_id: None,
                    caller_label: caller_label.clone(),
                    operation: RemoteComputerOp::FileTransferOp {
                        op: "init_upload".to_string(),
                        transfer_id: Some(transfer_id.clone()),
                        local_path: Some(local_path.to_string_lossy().to_string()),
                        remote_path: Some(remote_path.clone()),
                        chunk_index: None,
                        chunk_b64: None,
                        total_size: Some(total_bytes),
                        sha256_hex: None,
                    },
                };
                let c_init = c.clone();
                let tok_init = tok.clone();
                let assist_init = relay_token.clone();
                let init_res = run_on_tokio(&c_init.clone(), async move {
                    execute_remote_op_any_token(
                        &c_init,
                        &tok_init,
                        epoch,
                        assist_init.as_deref(),
                        &init_req,
                    )
                    .await
                })
                .await
                .and_then(|inner| inner);
                let remote_transfer_id = match init_res {
                    Ok(out) if out.ok => serde_json::from_str::<FileTransferTaskDto>(&out.stdout)
                        .ok()
                        .map(|dto| dto.transfer_id)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| transfer_id.clone()),
                    Ok(out) => {
                        failed_err = Some(if out.stderr.is_empty() {
                            "init_upload rejected".to_string()
                        } else {
                            out.stderr
                        });
                        transfer_id.clone()
                    }
                    Err(e) => {
                        failed_err = Some(e);
                        transfer_id.clone()
                    }
                };

                while failed_err.is_none()
                    && (offset < bytes.len() || (bytes.is_empty() && chunk_idx == 0))
                {
                    // Honor pause / cancel state cleanly between chunks!
                    let status_opt = weak
                        .update(app, |_, cx| {
                            overlay
                                .read(cx)
                                .file_transfers
                                .iter()
                                .find(|t| t.transfer_id == transfer_id)
                                .map(|t| t.status)
                        })
                        .ok()
                        .flatten();
                    match status_opt {
                        Some(FileTransferStatus::Cancelled) | None => {
                            failed_err = Some("cancelled".to_string());
                            break;
                        }
                        Some(FileTransferStatus::Paused) => {
                            app.background_executor()
                                .timer(Duration::from_millis(250))
                                .await;
                            continue;
                        }
                        _ => {}
                    }

                    let end = (offset + CHUNK_SIZE).min(bytes.len());
                    let chunk = &bytes[offset..end];
                    let chunk_b64 = base64::engine::general_purpose::STANDARD.encode(chunk);
                    let req = RemoteComputerCommandRequest {
                        node_id: node_id.clone(),
                        caller_device_id: Some(c.device_id()),
                        caller_bot_id: None,
                        caller_label: caller_label.clone(),
                        operation: RemoteComputerOp::FileTransferOp {
                            op: "write_chunk".to_string(),
                            transfer_id: Some(remote_transfer_id.clone()),
                            local_path: Some(local_path.to_string_lossy().to_string()),
                            remote_path: Some(remote_path.clone()),
                            chunk_index: Some(chunk_idx),
                            chunk_b64: Some(chunk_b64),
                            total_size: Some(total_bytes),
                            sha256_hex: None,
                        },
                    };
                    let c_step = c.clone();
                    let tok_step = tok.clone();
                    let assist_step = relay_token.clone();
                    let res = run_on_tokio(&c_step.clone(), async move {
                        execute_remote_op_any_token(
                            &c_step,
                            &tok_step,
                            epoch,
                            assist_step.as_deref(),
                            &req,
                        )
                        .await
                    })
                    .await
                    .and_then(|inner| inner);

                    match res {
                        Ok(out) if out.ok => {
                            offset = end;
                            chunk_idx = chunk_idx.saturating_add(1);
                            let elapsed_ms = start_t.elapsed().as_millis().max(1) as u64;
                            let speed_bps = (offset as u64).saturating_mul(1000) / elapsed_ms;
                            let _ = weak.update(app, |_, cx| {
                                overlay.update(cx, |wb, wcx| {
                                    if let Some(t) = wb
                                        .file_transfers
                                        .iter_mut()
                                        .find(|t| t.transfer_id == transfer_id)
                                    {
                                        t.transferred_bytes = offset as u64;
                                        t.updated_at_ms = unix_now_ms();
                                    }
                                    wb.transfer_speeds_bps.insert(transfer_id.clone(), speed_bps);
                                    wcx.notify();
                                });
                            });
                            if bytes.is_empty() {
                                break;
                            }
                        }
                        Ok(out) => {
                            failed_err = Some(if out.stderr.is_empty() {
                                "upload chunk rejected".to_string()
                            } else {
                                out.stderr
                            });
                            break;
                        }
                        Err(e) => {
                            failed_err = Some(e);
                            break;
                        }
                    }
                }

                let _ = weak.update(app, |shell, cx| {
                    overlay.update(cx, |wb, wcx| {
                        wb.transfer_speeds_bps.remove(&transfer_id);
                        if let Some(t) = wb
                            .file_transfers
                            .iter_mut()
                            .find(|t| t.transfer_id == transfer_id)
                        {
                            t.updated_at_ms = unix_now_ms();
                            if let Some(ref err) = failed_err {
                                if err == "cancelled" {
                                    t.status = FileTransferStatus::Cancelled;
                                } else {
                                    t.status = FileTransferStatus::Failed;
                                    t.error = Some(err.clone());
                                }
                            } else {
                                t.transferred_bytes = t.total_bytes;
                                t.status = FileTransferStatus::Completed;
                            }
                        }
                        if failed_err.is_none() {
                            let msg = if wb.language_id.starts_with("zh") {
                                format!("文件上传完成: {file_name}")
                            } else {
                                format!("Upload complete: {file_name}")
                            };
                            wb.show_toast(msg, false);
                        } else if let Some(ref err) = failed_err {
                            if err != "cancelled" {
                                wb.show_toast(err.clone(), true);
                            }
                        }
                        wcx.notify();
                    });
                    if failed_err.is_none() {
                        shell.handle_workbench_command(
                            node_id.clone(),
                            WorkbenchCommand::ListFiles {
                                path: remote_dir.clone(),
                            },
                            overlay.clone(),
                            cx,
                        );
                    }
                });
            }
        })
        .detach();
    }

    fn start_remote_file_download(
        &mut self,
        node_id: String,
        remote_path: String,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let raw_name = remote_path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("remote-file.bin");
        let safe_name = sanitize_download_filename(raw_name);
        let downloads_dir = resolve_default_downloads_dir(&self.app_root_dir);
        let _ = std::fs::create_dir_all(&downloads_dir);
        let local_dest = allocate_unique_download_path(&downloads_dir, &safe_name);
        let transfer_id = format!("dl-{}-{}", unix_now_ms(), safe_name);
        let now = unix_now_ms();
        let task = FileTransferTaskDto {
            transfer_id: transfer_id.clone(),
            direction: FileTransferDirection::Download,
            local_path: local_dest.to_string_lossy().to_string(),
            remote_path: remote_path.clone(),
            total_bytes: 0,
            transferred_bytes: 0,
            chunk_size: 256 * 1024,
            sha256: None,
            status: FileTransferStatus::Running,
            conflict_policy: FileConflictPolicy::Rename,
            error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        overlay.update(cx, |wb, wcx| {
            wb.file_drawer_open = true;
            wb.upsert_file_transfer(task);
            wcx.notify();
        });

        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let relay_token = overlay.read(cx).assist_relay_token.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let start_t = Instant::now();
            let mut collected: Vec<u8> = Vec::new();
            let mut chunk_idx: u32 = 0;
            let mut total_size: u64 = 0;
            let mut failed_err: Option<String> = None;

            // Initialize download session on remote host FileTransferManager.
            let init_req = RemoteComputerCommandRequest {
                node_id: node_id.clone(),
                caller_device_id: Some(c.device_id()),
                caller_bot_id: None,
                caller_label: caller_label.clone(),
                operation: RemoteComputerOp::FileTransferOp {
                    op: "init_download".to_string(),
                    transfer_id: Some(transfer_id.clone()),
                    local_path: Some(local_dest.to_string_lossy().to_string()),
                    remote_path: Some(remote_path.clone()),
                    chunk_index: None,
                    chunk_b64: None,
                    total_size: None,
                    sha256_hex: None,
                },
            };
            let c_init = c.clone();
            let tok_init = tok.clone();
            let assist_init = relay_token.clone();
            let init_res = run_on_tokio(&c_init.clone(), async move {
                execute_remote_op_any_token(
                    &c_init,
                    &tok_init,
                    epoch,
                    assist_init.as_deref(),
                    &init_req,
                )
                .await
            })
            .await
            .and_then(|inner| inner);
            let remote_transfer_id = match init_res {
                Ok(out) if out.ok => {
                    if let Ok(dto) = serde_json::from_str::<FileTransferTaskDto>(&out.stdout) {
                        total_size = dto.total_bytes;
                        if !dto.transfer_id.trim().is_empty() {
                            dto.transfer_id
                        } else {
                            transfer_id.clone()
                        }
                    } else {
                        transfer_id.clone()
                    }
                }
                Ok(out) => {
                    failed_err = Some(if out.stderr.is_empty() {
                        "init_download rejected".to_string()
                    } else {
                        out.stderr
                    });
                    transfer_id.clone()
                }
                Err(e) => {
                    failed_err = Some(e);
                    transfer_id.clone()
                }
            };

            while failed_err.is_none() {
                let status_opt = weak
                    .update(app, |_, cx| {
                        overlay
                            .read(cx)
                            .file_transfers
                            .iter()
                            .find(|t| t.transfer_id == transfer_id)
                            .map(|t| t.status)
                    })
                    .ok()
                    .flatten();
                match status_opt {
                    Some(FileTransferStatus::Cancelled) | None => {
                        failed_err = Some("cancelled".to_string());
                        break;
                    }
                    Some(FileTransferStatus::Paused) => {
                        app.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;
                        continue;
                    }
                    _ => {}
                }

                let req = RemoteComputerCommandRequest {
                    node_id: node_id.clone(),
                    caller_device_id: Some(c.device_id()),
                    caller_bot_id: None,
                    caller_label: caller_label.clone(),
                    operation: RemoteComputerOp::FileTransferOp {
                        op: "read_chunk".to_string(),
                        transfer_id: Some(remote_transfer_id.clone()),
                        local_path: Some(local_dest.to_string_lossy().to_string()),
                        remote_path: Some(remote_path.clone()),
                        chunk_index: Some(chunk_idx),
                        chunk_b64: None,
                        total_size: None,
                        sha256_hex: None,
                    },
                };
                let c_step = c.clone();
                let tok_step = tok.clone();
                let assist_step = relay_token.clone();
                let res = run_on_tokio(&c_step.clone(), async move {
                    execute_remote_op_any_token(
                        &c_step,
                        &tok_step,
                        epoch,
                        assist_step.as_deref(),
                        &req,
                    )
                    .await
                })
                .await
                .and_then(|inner| inner);

                match res {
                    Ok(out) if out.ok => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&out.stdout) {
                            if let Some(tot) = val
                                .get("total_bytes")
                                .or_else(|| val.get("total_size"))
                                .and_then(|v| v.as_u64())
                            {
                                total_size = tot;
                            }
                            let chunk_bytes = val
                                .get("chunk_b64")
                                .or_else(|| val.get("data_b64"))
                                .and_then(|v| v.as_str())
                                .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
                                .unwrap_or_default();
                            let eof = val
                                .get("eof")
                                .or_else(|| val.get("is_last"))
                                .or_else(|| val.get("done"))
                                .and_then(|v| v.as_bool())
                                .unwrap_or_else(|| {
                                    chunk_bytes.is_empty()
                                        || (total_size > 0
                                            && (collected.len() + chunk_bytes.len()) as u64
                                                >= total_size)
                                });
                            collected.extend_from_slice(&chunk_bytes);
                            chunk_idx = chunk_idx.saturating_add(1);
                            let elapsed_ms = start_t.elapsed().as_millis().max(1) as u64;
                            let speed_bps =
                                (collected.len() as u64).saturating_mul(1000) / elapsed_ms;
                            let cur_len = collected.len() as u64;
                            let cur_tot = total_size.max(cur_len);
                            let _ = weak.update(app, |_, cx| {
                                overlay.update(cx, |wb, wcx| {
                                    if let Some(t) = wb
                                        .file_transfers
                                        .iter_mut()
                                        .find(|t| t.transfer_id == transfer_id)
                                    {
                                        t.total_bytes = cur_tot;
                                        t.transferred_bytes = cur_len;
                                        t.updated_at_ms = unix_now_ms();
                                    }
                                    wb.transfer_speeds_bps.insert(transfer_id.clone(), speed_bps);
                                    wcx.notify();
                                });
                            });
                            if eof {
                                break;
                            }
                        } else {
                            // Plain stdout fallback
                            collected.extend_from_slice(out.stdout.as_bytes());
                            total_size = collected.len() as u64;
                            break;
                        }
                    }
                    Ok(out) => {
                        failed_err = Some(if out.stderr.is_empty() {
                            "download failed".to_string()
                        } else {
                            out.stderr
                        });
                        break;
                    }
                    Err(e) => {
                        failed_err = Some(e);
                        break;
                    }
                }
            }

            if failed_err.is_none() {
                if let Err(err) = std::fs::write(&local_dest, &collected) {
                    failed_err = Some(format!("failed to write {}: {err}", local_dest.display()));
                }
            }

            let _ = weak.update(app, |_, cx| {
                overlay.update(cx, |wb, wcx| {
                    wb.transfer_speeds_bps.remove(&transfer_id);
                    if let Some(t) = wb
                        .file_transfers
                        .iter_mut()
                        .find(|t| t.transfer_id == transfer_id)
                    {
                        t.updated_at_ms = unix_now_ms();
                        if let Some(ref err) = failed_err {
                            if err == "cancelled" {
                                t.status = FileTransferStatus::Cancelled;
                            } else {
                                t.status = FileTransferStatus::Failed;
                                t.error = Some(err.clone());
                            }
                        } else {
                            let final_len = collected.len() as u64;
                            t.total_bytes = total_size.max(final_len);
                            t.transferred_bytes = final_len;
                            t.status = FileTransferStatus::Completed;
                        }
                    }
                    if failed_err.is_none() {
                        let msg = if wb.language_id.starts_with("zh") {
                            format!("已下载到 Downloads: {safe_name}")
                        } else {
                            format!("Downloaded to Downloads: {safe_name}")
                        };
                        wb.show_toast(msg, false);
                    } else if let Some(ref err) = failed_err {
                        if err != "cancelled" {
                            wb.show_toast(err.clone(), true);
                        }
                    }
                    wcx.notify();
                });
            });
        })
        .detach();
    }

    /// Executes an interactive `WorkbenchCommand` on `node_id` and feeds results back into `overlay`.
    pub fn handle_workbench_command(
        &mut self,
        node_id: String,
        cmd: WorkbenchCommand,
        overlay: Entity<ComputerWorkbench>,
        cx: &mut Context<Self>,
    ) {
        match &cmd {
            WorkbenchCommand::TerminalAction(RemoteTerminalAction::CopyToClipboard(text)) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                overlay.update(cx, |wb, wcx| {
                    wb.show_toast(
                        tr_str(
                            &wb.language_id,
                            "已复制终端选区到剪贴板",
                            "Copied terminal selection",
                        ),
                        false,
                    );
                    wcx.notify();
                });
                return;
            }
            WorkbenchCommand::TakeScreenshot => {
                self.capture_and_save_remote_screenshot(node_id, overlay, cx);
                return;
            }
            WorkbenchCommand::ReconnectNow => {
                self.spawn_remote_stream_loop(
                    node_id,
                    overlay,
                    Arc::clone(workbench_wake_notify()),
                    cx,
                );
                return;
            }
            WorkbenchCommand::UploadLocalFile { remote_dir } => {
                self.start_remote_file_upload(node_id, remote_dir.clone(), overlay, cx);
                return;
            }
            WorkbenchCommand::DownloadRemoteFile { remote_path } => {
                self.start_remote_file_download(node_id, remote_path.clone(), overlay, cx);
                return;
            }
            WorkbenchCommand::KillSwitchTakeover => {
                let is_viewing_current_host = self
                    .computers
                    .current_host_node_id
                    .as_deref()
                    .is_some_and(|cur| cur == node_id);
                if is_viewing_current_host {
                    self.disconnect_all_remote_control(cx);
                } else if let Some(fence) = self.computer_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client().clone();
                        let tok = fence.token().to_string();
                        let epoch = fence.client_epoch();
                        let _ = run_on_tokio(&c.clone(), async move {
                            c.disconnect_all_remote_sessions_with_token(&tok, epoch)
                                .await
                                .ok()
                        })
                        .await;
                        let _ = weak.update(app, |shell, cx| {
                            if !shell.computer_fence_matches(&fence) {
                                return;
                            }
                            shell.enqueue_computer_toast(
                                "已请求接管远程电脑并中止该设备上的 AI 远控会话",
                                "Requested takeover on remote computer",
                                2200,
                                cx,
                            );
                            shell.sync_computers_to_views(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                overlay.update(cx, |wb, wcx| {
                    wb.active_agent_cursors.clear();
                    wcx.notify();
                });
                return;
            }
            WorkbenchCommand::RefreshLocalWindows => {
                self.refresh_cua_local_windows_and_sandboxes(cx);
                return;
            }
            WorkbenchCommand::AttachLocalWindowInChat {
                pid,
                window_id,
                app_name,
                title,
            } => {
                let target_chat = self
                    .stage
                    .read(cx)
                    .active_chat_id
                    .or_else(|| self.sidebar.read(cx).active_chat_id)
                    .unwrap_or(1);
                let _ = self.open_floating_local_window_stream_in_chat(
                    target_chat,
                    *pid,
                    *window_id,
                    app_name.clone(),
                    title.clone(),
                    cx,
                );
                self.hide_remote_computer(cx);
                cx.notify();
                return;
            }
            WorkbenchCommand::LaunchLocalSandbox { runtime_kind } => {
                let target_chat = self
                    .stage
                    .read(cx)
                    .active_chat_id
                    .or_else(|| self.sidebar.read(cx).active_chat_id)
                    .unwrap_or(1);
                let kind_owned = runtime_kind.clone();
                self.quick_launch_local_sandbox_in_chat(target_chat, &kind_owned, cx);
                self.hide_remote_computer(cx);
                cx.notify();
                return;
            }
            WorkbenchCommand::PopOutSystemPip => {
                let target_chat = self
                    .stage
                    .read(cx)
                    .active_chat_id
                    .or_else(|| self.sidebar.read(cx).active_chat_id)
                    .unwrap_or(1);
                let existing_wid = self
                    .floating_tabs
                    .windows_for_chat(target_chat)
                    .into_iter()
                    .rev()
                    .find(|fw| {
                        matches!(
                            fw.content,
                            crate::views::app_shell::FloatingTabContent::ComputerWindowStream(_)
                        )
                    })
                    .map(|fw| fw.id.clone());
                let wid = existing_wid.unwrap_or_else(|| {
                    let display_name = overlay.read(cx).device.name.clone();
                    let ev = gpui_telegram_proto::computer_contracts::ComputerWindowStreamEventDto {
                        session_id: format!("workbench-{node_id}"),
                        bound_chat_id: Some(target_chat),
                        node_id: node_id.clone(),
                        target: gpui_telegram_proto::remote_control_contracts::StreamTargetKind::Desktop {
                            display_id: None,
                        },
                        timestamp_ms: unix_now_ms(),
                        kind: gpui_telegram_proto::computer_contracts::ComputerWindowStreamEventKind::StreamOpened {
                            ticket: None,
                            mode: gpui_telegram_proto::remote_control_contracts::WindowStreamMode::SystemPip,
                            runtime_kind: Some(display_name),
                        },
                    };
                    let local_dev = self.client.device_id();
                    let host_nid = self.computers.current_host_node_id.clone();
                    let state = crate::views::app_shell::FloatingComputerStreamState::from_stream_event_with_local_device(
                        &ev,
                        Some(local_dev.as_str()),
                        host_nid.as_deref(),
                    );
                    self.floating_tabs
                        .add_cua_window_bottom_right(target_chat, state)
                });
                self.spawn_floating_cua_frame_loop(wid.clone(), cx);
                self.toggle_cua_system_pip_for_window(&wid, cx);
                self.hide_remote_computer(cx);
                cx.notify();
                return;
            }
            _ => {}
        }

        // Handle local clipboard push read BEFORE going async on Tokio.
        let push_clip_text = if let WorkbenchCommand::SyncClipboard { op, text } = &cmd {
            if op == "push" {
                let txt = text
                    .clone()
                    .or_else(|| cx.read_from_clipboard().and_then(|item| item.text()));
                if txt.as_deref().unwrap_or("").is_empty() {
                    overlay.update(cx, |wb, wcx| {
                        wb.show_toast(
                            tr_str(
                                &wb.language_id,
                                "本机剪贴板为空，无文本可发送",
                                "Local clipboard is empty",
                            ),
                            false,
                        );
                        wcx.notify();
                    });
                    return;
                }
                txt
            } else {
                None
            }
        } else {
            None
        };

        let Some(fence) = self.computer_fence() else {
            return;
        };

        // Wake adaptive stream pacing back to full speed immediately upon user pointer/key input.
        if matches!(
            cmd,
            WorkbenchCommand::SendPointerEvent { .. }
                | WorkbenchCommand::SendKeyEvent { .. }
                | WorkbenchCommand::SendGuiClick { .. }
                | WorkbenchCommand::SendGuiText { .. }
                | WorkbenchCommand::SendHotkey { .. }
                | WorkbenchCommand::SwitchDisplay { .. }
        ) {
            overlay.update(cx, |wb, _| {
                wb.telemetry.unchanged_streak = 0;
            });
        }

        let (relay_token, display_index, last_clip_seq) = {
            let wb = overlay.read(cx);
            (
                wb.assist_relay_token.clone(),
                wb.stream_settings.display_index,
                wb.last_remote_clipboard_seq,
            )
        };
        let device_id = self.client.device_id();

        let operation = match &cmd {
            WorkbenchCommand::RefreshScreen => RemoteComputerOp::CaptureFrame {
                display_id: Some(display_index),
                quality: Some(78),
                max_width: Some(1920),
                max_height: Some(1080),
                include_cursor: Some(true),
                last_frame_hash: None,
                format: Some("jpeg".to_string()),
            },
            WorkbenchCommand::SendGuiClick { x, y } => RemoteComputerOp::GuiInput {
                action: "click".to_string(),
                x: Some(*x),
                y: Some(*y),
                text: None,
                key: None,
            },
            WorkbenchCommand::SendGuiText { text } => RemoteComputerOp::KeyEvent {
                action: "text".to_string(),
                key: None,
                scancode: None,
                text: Some(text.clone()),
                modifiers: Vec::new(),
                macos_remap: Some(false),
            },
            WorkbenchCommand::SendPointerEvent {
                action,
                button,
                nx,
                ny,
                display_id,
                dx,
                dy,
                modifiers,
            } => RemoteComputerOp::PointerEvent {
                action: action.clone(),
                button: button.clone(),
                nx: *nx,
                ny: *ny,
                display_id: Some(*display_id),
                dx: *dx,
                dy: *dy,
                modifiers: modifiers.clone(),
            },
            WorkbenchCommand::SendKeyEvent {
                action,
                key,
                text,
                modifiers,
                macos_remap,
            } => RemoteComputerOp::KeyEvent {
                action: action.clone(),
                key: key.clone(),
                scancode: None,
                text: text.clone(),
                modifiers: modifiers.clone(),
                macos_remap: Some(*macos_remap),
            },
            WorkbenchCommand::SyncClipboard { op, .. } => {
                if op == "push" {
                    RemoteComputerOp::SyncClipboard {
                        op: "set".to_string(),
                        text: push_clip_text.clone(),
                        seq: Some(last_clip_seq.saturating_add(1)),
                        origin: Some(device_id.clone()),
                    }
                } else {
                    RemoteComputerOp::SyncClipboard {
                        op: "get".to_string(),
                        text: None,
                        seq: Some(last_clip_seq),
                        origin: Some(device_id.clone()),
                    }
                }
            }
            WorkbenchCommand::SetStreamSettings(settings) => RemoteComputerOp::SetStreamConfig {
                settings: settings.clone(),
            },
            WorkbenchCommand::ToggleVirtualDisplay {
                enabled,
                width,
                height,
            } => RemoteComputerOp::SemanticAction {
                element_id: "fabushi.remote.virtual_display".to_string(),
                action: if *enabled {
                    "enable_virtual_display".to_string()
                } else {
                    "disable_virtual_display".to_string()
                },
                value: Some(format!("{width}x{height}")),
            },
            WorkbenchCommand::FileTransferAction {
                transfer_id,
                action,
                ..
            } => RemoteComputerOp::FileTransferOp {
                op: action.clone(),
                transfer_id: Some(transfer_id.clone()),
                local_path: None,
                remote_path: None,
                chunk_index: None,
                chunk_b64: None,
                total_size: None,
                sha256_hex: None,
            },
            WorkbenchCommand::CancelFileTransfer { transfer_id } => {
                RemoteComputerOp::FileTransferOp {
                    op: "cancel".to_string(),
                    transfer_id: Some(transfer_id.clone()),
                    local_path: None,
                    remote_path: None,
                    chunk_index: None,
                    chunk_b64: None,
                    total_size: None,
                    sha256_hex: None,
                }
            }
            WorkbenchCommand::RunShell { command, cwd } => RemoteComputerOp::ShellExec {
                command: command.clone(),
                cwd: cwd.clone(),
                timeout_ms: Some(15_000),
            },
            WorkbenchCommand::ListFiles { path } => {
                RemoteComputerOp::ListDir { path: path.clone() }
            }
            WorkbenchCommand::ReadRemoteFile { path } => RemoteComputerOp::ReadFile {
                path: path.clone(),
                max_bytes: Some(64 * 1024),
            },
            WorkbenchCommand::ListDisplays => RemoteComputerOp::DisplayList,
            WorkbenchCommand::SwitchDisplay { display_index } => RemoteComputerOp::DisplaySwitch {
                display_index: *display_index,
            },
            WorkbenchCommand::TogglePrivacyScreen { enabled, message } => {
                RemoteComputerOp::PrivacyScreenToggle {
                    enabled: *enabled,
                    message: message.clone(),
                }
            }
            WorkbenchCommand::SendRelativeMouseDelta { dx, dy } => RemoteComputerOp::PointerEvent {
                action: "relative_move".to_string(),
                button: None,
                nx: 0.5,
                ny: 0.5,
                display_id: Some(display_index),
                dx: Some(*dx as f32),
                dy: Some(*dy as f32),
                modifiers: Vec::new(),
            },
            WorkbenchCommand::SendHotkey { key, modifiers } => RemoteComputerOp::KeyEvent {
                action: "press".to_string(),
                key: Some(key.clone()),
                scancode: None,
                text: None,
                modifiers: modifiers.clone(),
                macos_remap: Some(overlay.read(cx).stream_settings.macos_hotkey_mapping),
            },
            WorkbenchCommand::PowerAction(action) => RemoteComputerOp::PowerAction {
                action: action.clone(),
            },
            WorkbenchCommand::TerminalAction(act) => match act {
                RemoteTerminalAction::NewSession {
                    name,
                    shell,
                    cols,
                    rows,
                } => RemoteComputerOp::TerminalOp {
                    op: "new".to_string(),
                    session_name: Some(name.clone()),
                    shell: shell.clone(),
                    input: None,
                    command: None,
                    cols: Some(*cols),
                    rows: Some(*rows),
                    timeout_ms: None,
                    new_name: None,
                },
                RemoteTerminalAction::RenameSession {
                    session_id,
                    new_name,
                } => RemoteComputerOp::TerminalOp {
                    op: "rename".to_string(),
                    session_name: Some(session_id.clone()),
                    shell: None,
                    input: None,
                    command: None,
                    cols: None,
                    rows: None,
                    timeout_ms: None,
                    new_name: Some(new_name.clone()),
                },
                RemoteTerminalAction::KillSession { session_id } => RemoteComputerOp::TerminalOp {
                    op: "kill".to_string(),
                    session_name: Some(session_id.clone()),
                    shell: None,
                    input: None,
                    command: None,
                    cols: None,
                    rows: None,
                    timeout_ms: None,
                    new_name: None,
                },
                RemoteTerminalAction::SendInput { session_id, data } => {
                    RemoteComputerOp::TerminalOp {
                        op: "write".to_string(),
                        session_name: Some(session_id.clone()),
                        shell: None,
                        input: Some(data.clone()),
                        command: None,
                        cols: None,
                        rows: None,
                        timeout_ms: None,
                        new_name: None,
                    }
                }
                RemoteTerminalAction::Resize {
                    session_id,
                    cols,
                    rows,
                } => RemoteComputerOp::TerminalOp {
                    op: "resize".to_string(),
                    session_name: Some(session_id.clone()),
                    shell: None,
                    input: None,
                    command: None,
                    cols: Some(*cols),
                    rows: Some(*rows),
                    timeout_ms: None,
                    new_name: None,
                },
                RemoteTerminalAction::RefreshSession { session_id } => {
                    RemoteComputerOp::TerminalStreamRead {
                        session_id: session_id.clone(),
                        since_seq: None,
                        max_bytes: Some(32 * 1024),
                    }
                }
                RemoteTerminalAction::CopyToClipboard(_) => unreachable!(),
            },
            WorkbenchCommand::TakeScreenshot
            | WorkbenchCommand::ReconnectNow
            | WorkbenchCommand::UploadLocalFile { .. }
            | WorkbenchCommand::DownloadRemoteFile { .. }
            | WorkbenchCommand::KillSwitchTakeover
            | WorkbenchCommand::RefreshLocalWindows
            | WorkbenchCommand::AttachLocalWindowInChat { .. }
            | WorkbenchCommand::LaunchLocalSandbox { .. }
            | WorkbenchCommand::PopOutSystemPip => unreachable!(),
        };

        let caller_label = self
            .session_sync
            .username
            .clone()
            .unwrap_or_else(|| "Desktop".to_string());
        let req = RemoteComputerCommandRequest {
            node_id: node_id.clone(),
            caller_device_id: Some(device_id),
            caller_bot_id: None,
            caller_label,
            operation,
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let t0 = Instant::now();
            let res = run_on_tokio(&c.clone(), async move {
                execute_remote_op_any_token(&c, &tok, epoch, relay_token.as_deref(), &req).await
            })
            .await
            .and_then(|inner| inner);
            let rtt_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let now_ms = unix_now_ms().max(0) as u64;

            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                match res {
                    Ok(out) => {
                        let pending_hint = !out.ok
                            && (out.stderr.contains("approval")
                                || out.stderr.contains("pending")
                                || out.stderr.contains("审批"));
                        if let Some(ref frame) = out.frame_data_url {
                            if let Some(node) = shell
                                .computers
                                .computers
                                .iter_mut()
                                .find(|n| n.node_id == node_id)
                            {
                                node.latest_frame_data_url = Some(frame.clone());
                            }
                            shell.sync_computers_to_views(cx);
                        }
                        let mut pull_clip_to_apply: Option<String> = None;
                        overlay.update(cx, |wb, wcx| {
                            match &cmd {
                                WorkbenchCommand::RefreshScreen => {
                                    if out.ok {
                                        if let Ok(frame) =
                                            serde_json::from_str::<RemoteStreamFrameDto>(&out.stdout)
                                        {
                                            wb.apply_stream_frame(&frame, rtt_ms, now_ms);
                                        } else if out.frame_data_url.is_some() {
                                            wb.needs_screen_permission_guide = false;
                                            wb.remote_permission_error = None;
                                            wb.update_frame_url(out.frame_data_url.clone());
                                        }
                                    } else if !out.stderr.is_empty() {
                                        let lower = out.stderr.to_ascii_lowercase();
                                        if lower.contains("permission")
                                            || lower.contains("tcc")
                                            || lower.contains("screen_recording")
                                            || out.stderr.contains("-3801")
                                            || out.stderr.contains("录屏")
                                        {
                                            wb.needs_screen_permission_guide = true;
                                            wb.remote_permission_error = Some(out.stderr.clone());
                                        }
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::SendPointerEvent { .. }
                                | WorkbenchCommand::SendKeyEvent { .. }
                                | WorkbenchCommand::SendGuiClick { .. }
                                | WorkbenchCommand::SendGuiText { .. }
                                | WorkbenchCommand::SendHotkey { .. }
                                | WorkbenchCommand::SendRelativeMouseDelta { .. } => {
                                    if out.ok {
                                        wb.needs_accessibility_permission_guide = false;
                                        wb.remote_permission_error = None;
                                    } else if !out.stderr.is_empty() {
                                        let lower = out.stderr.to_ascii_lowercase();
                                        if out.stderr.contains("辅助功能")
                                            || lower.contains("accessibility")
                                            || lower.contains("permission")
                                        {
                                            wb.needs_accessibility_permission_guide = true;
                                            wb.remote_permission_error = Some(out.stderr.clone());
                                            if wb.is_local_device {
                                                request_permissions_refresh(true);
                                            }
                                            wb.show_toast(out.stderr.clone(), true);
                                        } else if pending_hint {
                                            wb.show_toast(out.stderr.clone(), false);
                                        }
                                    }
                                }
                                WorkbenchCommand::SetStreamSettings(settings) => {
                                    if out.ok {
                                        wb.show_toast(
                                            format!(
                                                "{} ({}fps)",
                                                tr_str(
                                                    &wb.language_id,
                                                    "远程流配置已同步",
                                                    "Remote stream config applied"
                                                ),
                                                settings.target_fps
                                            ),
                                            false,
                                        );
                                    } else if !out.stderr.is_empty() {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::SyncClipboard { op, .. } => {
                                    if out.ok {
                                        if op == "push" {
                                            if let Some(ref pushed) = push_clip_text {
                                                wb.last_synced_clipboard_text =
                                                    Some(pushed.clone());
                                            }
                                            wb.show_toast(
                                                tr_str(
                                                    &wb.language_id,
                                                    "已发送本机剪贴板至远程设备",
                                                    "Clipboard sent to remote host",
                                                ),
                                                false,
                                            );
                                        } else {
                                            let (txt_opt, seq_opt) =
                                                parse_clipboard_sync_response(&out.stdout);
                                            if let Some(s) = seq_opt {
                                                wb.last_remote_clipboard_seq = s;
                                            }
                                            if let Some(txt) = txt_opt {
                                                wb.last_synced_clipboard_text = Some(txt.clone());
                                                pull_clip_to_apply = Some(txt);
                                                wb.show_toast(
                                                    tr_str(
                                                        &wb.language_id,
                                                        "已同步远程剪贴板",
                                                        "Synced remote clipboard",
                                                    ),
                                                    false,
                                                );
                                            }
                                        }
                                    } else if !out.stderr.is_empty() {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::ToggleVirtualDisplay { enabled, .. } => {
                                    if out.ok {
                                        wb.show_toast(
                                            if *enabled {
                                                tr_str(
                                                    &wb.language_id,
                                                    "远程虚拟显示器已启用",
                                                    "Remote virtual display enabled",
                                                )
                                            } else {
                                                tr_str(
                                                    &wb.language_id,
                                                    "远程虚拟显示器已关闭",
                                                    "Remote virtual display disabled",
                                                )
                                            },
                                            false,
                                        );
                                    } else {
                                        // Honest rollback: never leave UI claiming virtual display succeeded if host reported Unavailable!
                                        wb.virtual_display_enabled = !enabled;
                                        let reason = if out.stderr.trim().is_empty() {
                                            tr_str(
                                                &wb.language_id,
                                                "被控端当前系统不支持虚拟显示器",
                                                "Virtual display is unavailable on remote host",
                                            )
                                            .to_string()
                                        } else {
                                            out.stderr.clone()
                                        };
                                        wb.show_toast(reason, true);
                                    }
                                }
                                WorkbenchCommand::TogglePrivacyScreen { enabled, .. } => {
                                    if out.ok {
                                        wb.show_toast(
                                            if *enabled {
                                                tr_str(
                                                    &wb.language_id,
                                                    "被控端隐私屏已开启",
                                                    "Host privacy screen enabled",
                                                )
                                            } else {
                                                tr_str(
                                                    &wb.language_id,
                                                    "被控端隐私屏已关闭",
                                                    "Host privacy screen disabled",
                                                )
                                            },
                                            false,
                                        );
                                    } else {
                                        // Honest rollback on failure!
                                        wb.stream_settings.privacy_screen = !enabled;
                                        let reason = if out.stderr.trim().is_empty() {
                                            tr_str(
                                                &wb.language_id,
                                                "被控端当前环境不支持隐私屏",
                                                "Privacy screen unavailable on remote host",
                                            )
                                            .to_string()
                                        } else {
                                            out.stderr.clone()
                                        };
                                        wb.show_toast(reason, true);
                                    }
                                }
                                WorkbenchCommand::RunShell { command, .. } => {
                                    wb.push_terminal_output(
                                        command.clone(),
                                        out.stdout.clone(),
                                        out.stderr.clone(),
                                        out.exit_code,
                                        None,
                                    );
                                    if pending_hint {
                                        wb.show_toast(out.stderr.clone(), false);
                                    }
                                }
                                WorkbenchCommand::ListFiles { path } => {
                                    wb.set_remote_files(path.clone(), out.entries.clone());
                                    if !out.ok && !out.stderr.is_empty() {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::ReadRemoteFile { path } => {
                                    if out.ok {
                                        wb.set_file_preview(path.clone(), out.stdout.clone());
                                    } else if !out.stderr.is_empty() {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::ListDisplays => {
                                    if let Ok(displays) =
                                        serde_json::from_str::<Vec<DisplayInfoDto>>(&out.stdout)
                                    {
                                        wb.set_displays(displays);
                                    }
                                }
                                WorkbenchCommand::SwitchDisplay { display_index } => {
                                    if out.ok {
                                        wb.telemetry.last_frame_hash = None;
                                        wb.show_toast(
                                            format!(
                                                "{} #{display_index}",
                                                tr_str(
                                                    &wb.language_id,
                                                    "已切换远程显示器",
                                                    "Switched to display"
                                                )
                                            ),
                                            false,
                                        );
                                    } else if !out.stderr.is_empty() {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::PowerAction(act) => {
                                    let is_zh = wb.language_id.starts_with("zh");
                                    let lbl = crate::views::computer_workbench::format_power_action_label(act, is_zh);
                                    if out.ok {
                                        wb.show_toast(
                                            format!(
                                                "{}: {lbl}",
                                                tr_str(
                                                    &wb.language_id,
                                                    "电源指令已执行",
                                                    "Power action executed"
                                                )
                                            ),
                                            false,
                                        );
                                    } else {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::TerminalAction(act) => match act {
                                    RemoteTerminalAction::NewSession { name, .. } => {
                                        if out.ok {
                                            if let Ok(dto) =
                                                serde_json::from_str::<TerminalSessionDto>(&out.stdout)
                                            {
                                                if let Some(term) = wb.terminal_view.as_ref() {
                                                    term.update(wcx, |t, tcx| {
                                                        t.bind_remote_session(
                                                            name,
                                                            Some(dto.session_id),
                                                            Some(dto.shell),
                                                            dto.cwd,
                                                        );
                                                        tcx.notify();
                                                    });
                                                }
                                            }
                                        } else if !out.stderr.is_empty() {
                                            wb.show_toast(out.stderr.clone(), true);
                                        }
                                    }
                                    RemoteTerminalAction::SendInput { .. } => {
                                        // Real PTY output arrives via the incremental TerminalStreamRead loop —
                                        // NEVER feed "wrote N bytes" status strings into the terminal grid!
                                        if !out.ok && !out.stderr.is_empty() {
                                            wb.show_toast(out.stderr.clone(), true);
                                        }
                                    }
                                    RemoteTerminalAction::RefreshSession { session_id } => {
                                        if out.ok {
                                            let (bytes, next_seq, _) =
                                                parse_terminal_stream_output(&out.stdout);
                                            if !bytes.is_empty() {
                                                wb.feed_pty_output(Some(session_id), &bytes, wcx);
                                            }
                                            if let (Some(seq), Some(term)) =
                                                (next_seq, wb.terminal_view.as_ref())
                                            {
                                                term.update(wcx, |t, _| {
                                                    t.advance_output_seq(session_id, seq);
                                                });
                                            }
                                        } else if !out.stderr.is_empty() {
                                            wb.show_toast(out.stderr.clone(), true);
                                        }
                                    }
                                    _ => {
                                        if !out.ok && !out.stderr.is_empty() {
                                            wb.show_toast(out.stderr.clone(), true);
                                        }
                                    }
                                },
                                WorkbenchCommand::FileTransferAction { .. }
                                | WorkbenchCommand::CancelFileTransfer { .. } => {
                                    if !out.ok && !out.stderr.is_empty() {
                                        wb.show_toast(out.stderr.clone(), true);
                                    }
                                }
                                WorkbenchCommand::TakeScreenshot
                                | WorkbenchCommand::ReconnectNow
                                | WorkbenchCommand::UploadLocalFile { .. }
                                | WorkbenchCommand::DownloadRemoteFile { .. }
                                | WorkbenchCommand::KillSwitchTakeover
                                | WorkbenchCommand::RefreshLocalWindows
                                | WorkbenchCommand::AttachLocalWindowInChat { .. }
                                | WorkbenchCommand::LaunchLocalSandbox { .. }
                                | WorkbenchCommand::PopOutSystemPip => {}
                            }
                            wcx.notify();
                        });
                        if let Some(txt) = pull_clip_to_apply {
                            cx.write_to_clipboard(ClipboardItem::new_string(txt));
                        }
                        if pending_hint {
                            shell.refresh_computers(cx);
                        }
                    }
                    Err(e) => {
                        overlay.update(cx, |wb, wcx| {
                            // Suppress noisy toast on background move events; show on explicit actions
                            if !matches!(
                                cmd,
                                WorkbenchCommand::SendPointerEvent { ref action, .. }
                                    if action == "move" || action == "relative_move"
                            ) {
                                wb.show_toast(
                                    format!(
                                        "{}: {e}",
                                        tr_str(
                                            &wb.language_id,
                                            "远程操作失败",
                                            "Remote command failed"
                                        )
                                    ),
                                    true,
                                );
                            }
                            wcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Handles computer-related actions emitted from `ContextInspector`. Returns `true` when consumed.
    pub fn handle_computer_inspector_action(
        &mut self,
        action: InspectorAction,
        cx: &mut Context<Self>,
    ) -> bool {
        let fallback_bot_id = self.effective_inspector_bot_id(cx);
        match action {
            InspectorAction::OpenBotComputersSubpage => {
                self.refresh_computers(cx);
                true
            }
            InspectorAction::CloseBotComputersSubpage => true,
            InspectorAction::OpenRemoteWorkbench { node_id } => {
                self.open_remote_workbench_for_node(node_id, cx);
                true
            }
            InspectorAction::OpenComputerDetailInSettings { node_id } => {
                self.open_computers_settings_page(Some(node_id), None, cx);
                true
            }
            InspectorAction::OpenCreateCloudComputerModal { bind_bot_id } => {
                let target_bot = bind_bot_id.or(fallback_bot_id);
                self.open_computers_settings_page(None, Some(target_bot), cx);
                true
            }
            InspectorAction::BindBotToComputer { bot_id, node_id } => {
                let resolved_bot = if bot_id > 0 {
                    Some(bot_id)
                } else {
                    fallback_bot_id
                };
                if let Some(bid) = resolved_bot {
                    let req = UpdateBotComputerRequest {
                        bound_node_id: node_id.clone(),
                        clear_bound_node: node_id.is_none(),
                        ..Default::default()
                    };
                    self.persist_bot_computer_profile(bid, req, false, cx);
                }
                true
            }
            InspectorAction::SaveBotComputerConfig {
                bot_id,
                persona_prompt,
                preferred_model,
                approval_mode,
                allow_cross_device_control,
                allow_cloud_self_config,
            } => {
                let resolved_bot = if bot_id > 0 {
                    Some(bot_id)
                } else {
                    fallback_bot_id
                };
                if let Some(bid) = resolved_bot {
                    let trimmed_model = preferred_model.trim().to_string();
                    let persona_for_local = persona_prompt.trim().to_string();
                    let cua_enabled =
                        approval_mode != gpui_telegram_proto::ComputerRunPolicy::Disabled;
                    let mut policy = self.resolve_effective_bot_runtime_policy(bid as i64);
                    policy.computer_use = cua_enabled;
                    policy.persona_override =
                        (!persona_for_local.is_empty()).then_some(persona_for_local);
                    if let Ok(saved) = self
                        .ensure_fabushi_harness()
                        .bot_policies()
                        .save(bid, policy)
                    {
                        self.apply_bot_runtime_policy_to_local_host(bid as i64, &saved, false);
                        self.inspector.update(cx, |insp, icx| {
                            insp.apply_bot_runtime_policy(&saved);
                            icx.notify();
                        });
                    }
                    let req = UpdateBotComputerRequest {
                        persona_prompt: Some(persona_prompt),
                        preferred_model: Some(trimmed_model),
                        approval_mode: Some(approval_mode),
                        allow_cross_device_control: Some(allow_cross_device_control),
                        allow_cloud_self_config: Some(allow_cloud_self_config),
                        ..Default::default()
                    };
                    self.persist_bot_computer_profile(bid, req, true, cx);
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn persist_bot_computer_profile(
        &mut self,
        bot_id: u64,
        req: UpdateBotComputerRequest,
        return_to_main_subpage: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        let target_cid = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let captured_panel = self.active_panel;
        let captured_plus_open = self.sidebar.read(cx).is_plus_menu_open;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                c.update_bot_computer_profile_with_token(&tok, epoch, bot_id, &req)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await
            .and_then(|inner| inner);
            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                let cur_stage_cid = shell.stage.read(cx).active_chat_id;
                let cur_active = resolve_active_target_chat_id(
                    cur_stage_cid,
                    shell.sidebar.read(cx).active_chat_id,
                );
                let still_in_target_context = match target_cid {
                    Some(cid) => cur_stage_cid == Some(cid),
                    None => {
                        shell.active_panel == captured_panel
                            && cur_active.is_none()
                            && shell.sidebar.read(cx).is_plus_menu_open == captured_plus_open
                    }
                };
                match res {
                    Ok(profile) => {
                        shell.computers.bot_profiles.insert(bot_id, profile.clone());
                        for fb in &mut shell.miniapps.fabushi_bots {
                            if fb.bot_user_id == bot_id as i64 {
                                fb.preferred_model = profile.preferred_model.clone();
                                if !profile.persona_prompt.is_empty() {
                                    fb.description = profile.persona_prompt.clone();
                                }
                            }
                        }
                        for cached in shell.miniapps.bot_profiles_cache.values_mut() {
                            if cached.bot.bot_user_id == bot_id as i64 {
                                cached.bot.preferred_model = profile.preferred_model.clone();
                                if !profile.persona_prompt.is_empty() {
                                    cached.bot.ai_persona = profile.persona_prompt.clone();
                                }
                            }
                        }
                        if still_in_target_context {
                            shell.inspector.update(cx, |insp, icx| {
                                if insp.profile.is_bot
                                    && (insp.profile.bot_id == 0 || insp.profile.bot_id == bot_id)
                                {
                                    if !profile.persona_prompt.is_empty() {
                                        insp.profile.bot_persona_prompt =
                                            profile.persona_prompt.clone();
                                    }
                                    if let Some(ref mut fab) = insp.active_fabushi_bot {
                                        if fab.bot_user_id == bot_id as i64 {
                                            fab.preferred_model = profile.preferred_model.clone();
                                            if !profile.persona_prompt.is_empty() {
                                                fab.description = profile.persona_prompt.clone();
                                            }
                                        }
                                    }
                                    insp.sync_bot_computer_profile(Some(profile));
                                    if return_to_main_subpage {
                                        insp.subpage = InspectorSubpage::Main;
                                    }
                                    icx.notify();
                                }
                            });
                        }
                        shell.sync_model_picker_to_stage(cx);
                        let msg = tr_str(
                            shell.active_lang_id(),
                            "Bot 电脑与运行配置已保存",
                            "Bot computer configuration saved",
                        );
                        if let Some(cid) = target_cid {
                            if cur_stage_cid == Some(cid) {
                                shell.show_chat_toast(cid, msg, 2000, cx);
                            }
                        } else if still_in_target_context {
                            shell.show_non_chat_toast(msg, 2000, cx);
                        }
                        shell.refresh_computers(cx);
                    }
                    Err(e) => {
                        shell.sync_model_picker_to_stage(cx);
                        let pfx = tr_str(
                            shell.active_lang_id(),
                            "保存 Bot 配置失败",
                            "Failed to save bot config",
                        );
                        let msg = format!("{pfx}: {e}");
                        if let Some(cid) = target_cid {
                            if cur_stage_cid == Some(cid) {
                                shell.show_chat_toast(cid, msg, 2600, cx);
                            }
                        } else if still_in_target_context {
                            shell.show_non_chat_toast(msg, 2600, cx);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Opens the full-bleed Fabushi Remote Control workspace panel (triggered from
    /// the PageRail, main menu, tray, Settings launch card, or `/computer`).
    pub fn open_remote_computers_hub(&mut self, cx: &mut Context<Self>) {
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.rtc_talk.talk_mode_overlay = None;
        self.rtc_talk.active_talk_session_is_ai = false;
        self.overlays.media_viewer_overlay = None;
        self.overlays.iv_viewer_overlay = None;
        if self.overlays.computer_overlay.is_some() {
            self.on_remote_workbench_closing(cx);
            self.overlays.computer_overlay = None;
        }
        self.main_menu_drawer.update(cx, |d, _| d.close());
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.cancel_compose_mode();
            sb.is_account_popover_open = false;
            sb_cx.notify();
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        self.stage.update(cx, |st, st_cx| {
            st.more_menu_open = false;
            st.ttl_submenu_open = false;
            st_cx.notify();
        });
        if cfg!(target_os = "macos") {
            request_permissions_refresh(true);
        }
        self.settings_router.update(cx, |sr, scx| {
            sr.standalone_computers_mode = true;
            sr.navigate_to(SettingsSectionType::Computers, true, scx);
            let sc = sr.ensure_computers(scx);
            sc.update(scx, |view, vcx| {
                view.standalone_mode = true;
                view.open_overview();
                view.set_panel_visible(true, vcx);
                vcx.notify();
            });
            scx.notify();
        });
        self.active_panel = ActiveWorkspacePanel::RemoteComputers;
        self.sync_nav_rail_destination_silent(NavDestination::RemoteComputer, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.sync_computers_visibility_and_tailnet_demand(cx);
        relay_poll_wake_notify().notify_waiters();
        self.reconcile_chat_scoped_toasts(cx);
        self.sync_computers_to_views(cx);
        self.refresh_computers(cx);
        self.refresh_remote_assist_and_grants(cx);
        cx.notify();
    }

    fn open_computers_settings_page(
        &mut self,
        detail_node_id: Option<String>,
        create_cloud_for_bot: Option<Option<u64>>,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.cancel_compose_mode();
            sb.is_account_popover_open = false;
            sb_cx.notify();
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        self.stage.update(cx, |st, st_cx| {
            st.more_menu_open = false;
            st.ttl_submenu_open = false;
            st_cx.notify();
        });
        self.settings_router.update(cx, |sr, scx| {
            sr.standalone_computers_mode = false;
            sr.navigate_to(SettingsSectionType::Computers, true, scx);
            let sc = sr.ensure_computers(scx);
            sc.update(scx, |view, vcx| {
                view.standalone_mode = false;
                if let Some(nid) = detail_node_id {
                    view.open_detail(&nid);
                } else if let Some(bot_opt) = create_cloud_for_bot {
                    view.open_cloud_form(bot_opt, None);
                } else {
                    view.open_overview();
                }
                view.set_panel_visible(true, vcx);
                vcx.notify();
            });
            scx.notify();
        });
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.active_panel = ActiveWorkspacePanel::Settings;
        self.sync_nav_rail_destination_silent(NavDestination::Settings, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.sync_computers_visibility_and_tailnet_demand(cx);
        relay_poll_wake_notify().notify_waiters();
        self.reconcile_chat_scoped_toasts(cx);
        self.sync_computers_to_views(cx);
        self.refresh_computers(cx);
        self.refresh_remote_assist_and_grants(cx);
        cx.notify();
    }

    /// Handles events emitted by `SettingsComputersSections` via `SettingsRouter`.
    pub fn handle_computer_settings_event(
        &mut self,
        ev: &SettingsComputersEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated
            && matches!(
                ev,
                SettingsComputersEvent::OpenRemoteWorkbench(_)
                    | SettingsComputersEvent::OpenRemoteTerminal(_)
                    | SettingsComputersEvent::SaveCloudServer(_)
                    | SettingsComputersEvent::UpdatePolicy { .. }
                    | SettingsComputersEvent::DeleteNode(_)
                    | SettingsComputersEvent::TestNode(_)
                    | SettingsComputersEvent::ResetAssistTempCode
                    | SettingsComputersEvent::SetAssistCustomCode(_)
                    | SettingsComputersEvent::SetAssistAllow(_)
                    | SettingsComputersEvent::ResumeRemoteControl
                    | SettingsComputersEvent::StartAssistConnect(_)
            )
        {
            let _ = self.require_auth_or_prompt_login(
                "登录后即可连接与控制远程电脑",
                "Sign in to connect and control remote computers",
                cx,
            );
            return;
        }
        match ev {
            SettingsComputersEvent::OpenRemoteComputersHub => {
                self.open_remote_computers_hub(cx);
            }
            SettingsComputersEvent::CopyText { label, text } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                let pfx = tr_str(self.active_lang_id(), "已复制", "Copied");
                self.show_non_chat_toast(format!("{pfx}: {label}"), 1800, cx);
            }
            SettingsComputersEvent::WakeDevice {
                node_id,
                mac_address,
            } => {
                let mac = mac_address.trim().to_string();
                if !crate::views::computer_workbench::is_valid_unicast_wol_mac(&mac) {
                    self.enqueue_computer_toast(
                        "未配置有效的 WOL MAC 地址",
                        "Invalid or missing WOL MAC address",
                        2200,
                        cx,
                    );
                    return;
                }
                // Try local LAN magic packet first (for sleeping LAN machines), and notify remote/server if online peer can relay.
                let local_res = fabushi_remote_engine::power::send_wake_on_lan(&mac, None);
                match local_res {
                    Ok(()) => {
                        self.enqueue_computer_toast(
                            "已发送网络唤醒 (Wake-on-LAN) 魔术包",
                            "Wake-on-LAN magic packet sent",
                            2200,
                            cx,
                        );
                    }
                    Err(local_err) => {
                        if let Some(fence) = self.computer_fence() {
                            let nid = node_id.clone();
                            let caller_label = self
                                .session_sync
                                .username
                                .clone()
                                .unwrap_or_else(|| "Desktop".to_string());
                            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                                if !fence.preflight_ui(&weak, app).await {
                                    return;
                                }
                                let c = fence.client().clone();
                                let tok = fence.token().to_string();
                                let epoch = fence.client_epoch();
                                let req = RemoteComputerCommandRequest {
                                    node_id: nid,
                                    caller_device_id: Some(c.device_id()),
                                    caller_bot_id: None,
                                    caller_label,
                                    operation: RemoteComputerOp::PowerAction {
                                        action: PowerActionKind::WakeOnLan {
                                            mac_address: mac,
                                            broadcast_ip: None,
                                        },
                                    },
                                };
                                let res = run_on_tokio(&c.clone(), async move {
                                    c.execute_remote_computer_op_with_token(&tok, epoch, &req)
                                        .await
                                        .map_err(|e| e.to_string())
                                })
                                .await
                                .and_then(|inner| inner);
                                let _ = weak.update(app, |shell, cx| {
                                    if !shell.computer_fence_matches(&fence) {
                                        return;
                                    }
                                    match res {
                                        Ok(r) if r.ok => shell.enqueue_computer_toast(
                                            "已发送网络唤醒 (Wake-on-LAN) 魔术包",
                                            "Wake-on-LAN magic packet sent",
                                            2200,
                                            cx,
                                        ),
                                        _ => shell.show_non_chat_toast(
                                            format!("Wake-on-LAN failed: {local_err}"),
                                            2600,
                                            cx,
                                        ),
                                    }
                                });
                            })
                            .detach();
                        } else {
                            self.show_non_chat_toast(
                                format!("Wake-on-LAN failed: {local_err}"),
                                2600,
                                cx,
                            );
                        }
                    }
                }
            }
            SettingsComputersEvent::SelectNode(_) => {
                self.refresh_computers(cx);
            }
            SettingsComputersEvent::BackToOverview => {
                self.sync_computers_to_views(cx);
            }
            SettingsComputersEvent::OpenCreateCloudModal => {}
            SettingsComputersEvent::RefreshComputers => {
                self.refresh_computers(cx);
            }
            SettingsComputersEvent::OpenRemoteWorkbench(node_id) => {
                self.open_remote_workbench_for_node(node_id.clone(), cx);
            }
            SettingsComputersEvent::OpenRemoteTerminal(node_id) => {
                self.open_remote_workbench_for_node_with_tab(
                    node_id.clone(),
                    WorkbenchTab::RemoteTerminal,
                    cx,
                );
            }
            SettingsComputersEvent::CloseRequested | SettingsComputersEvent::BackToSettings => {}
            SettingsComputersEvent::SaveCloudServer(req) => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let req = req.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.upsert_cloud_computer_with_token(&tok, epoch, &req)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(node) => {
                                let detail_id = node.node_id.clone();
                                if let Some(sc_ent) =
                                    shell.settings_router.read(cx).settings_computers.clone()
                                {
                                    sc_ent.update(cx, |sc, sc_cx| {
                                        sc.status_message = Some(
                                            tr_str(
                                                &sc.language_id,
                                                "云服务器连接验证通过并已保存",
                                                "Cloud server verified & saved",
                                            )
                                            .to_string(),
                                        );
                                        sc.open_detail(&detail_id);
                                        sc_cx.notify();
                                    });
                                }
                                shell.enqueue_computer_toast(
                                    "云服务器已保存到云端",
                                    "Cloud server saved",
                                    2200,
                                    cx,
                                );
                                shell.refresh_computers(cx);
                            }
                            Err(e) => {
                                let err_msg = format!(
                                    "{}: {e}",
                                    tr_str(
                                        shell.active_lang_id(),
                                        "保存云服务器失败",
                                        "Failed to save cloud server"
                                    )
                                );
                                if let Some(sc_ent) =
                                    shell.settings_router.read(cx).settings_computers.clone()
                                {
                                    sc_ent.update(cx, |sc, sc_cx| {
                                        sc.status_message = Some(err_msg.clone());
                                        sc_cx.notify();
                                    });
                                }
                                shell.show_non_chat_toast(err_msg, 2800, cx);
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            SettingsComputersEvent::UpdatePolicy { node_id, req } => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let nid = node_id.clone();
                let req = req.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.update_computer_policy_with_token(&tok, epoch, &nid, &req)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(updated) => {
                                if let Some(slot) = shell
                                    .computers
                                    .computers
                                    .iter_mut()
                                    .find(|n| n.node_id == updated.node_id)
                                {
                                    *slot = updated;
                                } else {
                                    shell.computers.computers.push(updated);
                                }
                                shell.sync_computers_to_views(cx);
                                shell.enqueue_computer_toast(
                                    "电脑权限与策略已更新",
                                    "Computer authorization policy updated",
                                    1800,
                                    cx,
                                );
                                cx.notify();
                            }
                            Err(e) => {
                                let pfx = tr_str(
                                    shell.active_lang_id(),
                                    "策略更新失败",
                                    "Policy update failed",
                                );
                                shell.show_non_chat_toast(format!("{pfx}: {e}"), 2400, cx);
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            SettingsComputersEvent::DeleteNode(node_id) => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let nid = node_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let nid_task = nid.clone();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.delete_computer_with_token(&tok, epoch, &nid_task)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        let is_local = shell
                            .computers
                            .computers
                            .iter()
                            .find(|n| n.node_id == nid)
                            .is_some_and(|n| n.kind == ComputerNodeKind::LocalDevice);
                        match res {
                            Ok(()) => {
                                shell.computers.computers.retain(|n| n.node_id != nid);
                                if let Some(sc_ent) =
                                    shell.settings_router.read(cx).settings_computers.clone()
                                {
                                    sc_ent.update(cx, |sc, sc_cx| {
                                        sc.open_overview();
                                        sc_cx.notify();
                                    });
                                }
                                shell.sync_computers_to_views(cx);
                                if is_local {
                                    shell.enqueue_computer_toast(
                                        "离线设备已移除",
                                        "Device removed",
                                        2000,
                                        cx,
                                    );
                                } else {
                                    shell.enqueue_computer_toast(
                                        "云服务器已删除",
                                        "Cloud server deleted",
                                        2000,
                                        cx,
                                    );
                                }
                                cx.notify();
                            }
                            Err(e) => {
                                let pfx = if is_local {
                                    tr_str(
                                        shell.active_lang_id(),
                                        "移除设备失败",
                                        "Failed to remove device",
                                    )
                                } else {
                                    tr_str(
                                        shell.active_lang_id(),
                                        "删除云服务器失败",
                                        "Failed to delete cloud server",
                                    )
                                };
                                shell.show_non_chat_toast(format!("{pfx}: {e}"), 2600, cx);
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            SettingsComputersEvent::TestNode(node_id) => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let nid = node_id.clone();
                let is_local = self
                    .computers
                    .computers
                    .iter()
                    .find(|n| n.node_id == nid)
                    .is_some_and(|n| n.kind == ComputerNodeKind::LocalDevice);
                let caller_label = self
                    .session_sync
                    .username
                    .clone()
                    .unwrap_or_else(|| "Desktop".to_string());
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        if is_local {
                            let req = RemoteComputerCommandRequest {
                                node_id: nid,
                                caller_device_id: Some(c.device_id()),
                                caller_bot_id: None,
                                caller_label,
                                operation: RemoteComputerOp::TestConnection,
                            };
                            c.execute_remote_computer_op_with_token(&tok, epoch, &req)
                                .await
                                .map_err(|e| e.to_string())
                        } else {
                            c.test_computer_connection_with_token(&tok, epoch, &nid)
                                .await
                                .map_err(|e| e.to_string())
                        }
                    })
                    .await
                    .and_then(|inner| inner);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        let msg = match res {
                            Ok(r) if r.ok => format!(
                                "{} ({}ms) {}",
                                tr_str(shell.active_lang_id(), "连接正常", "Connection OK"),
                                r.duration_ms,
                                r.stdout.trim()
                            ),
                            Ok(r) => format!(
                                "{}: {}",
                                tr_str(shell.active_lang_id(), "连接测试失败", "Connection failed"),
                                if r.stderr.is_empty() {
                                    "error"
                                } else {
                                    r.stderr.trim()
                                }
                            ),
                            Err(e) => format!(
                                "{}: {e}",
                                tr_str(shell.active_lang_id(), "连接测试异常", "Connection error")
                            ),
                        };
                        if let Some(sc_ent) =
                            shell.settings_router.read(cx).settings_computers.clone()
                        {
                            sc_ent.update(cx, |sc, sc_cx| {
                                sc.status_message = Some(msg.clone());
                                sc_cx.notify();
                            });
                        }
                        shell.show_non_chat_toast(msg, 2400, cx);
                        shell.refresh_computers(cx);
                    });
                })
                .detach();
            }
            SettingsComputersEvent::RefreshAssistInfo => {
                self.refresh_remote_assist_and_grants(cx);
            }
            SettingsComputersEvent::ResetAssistTempCode => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.reset_remote_assist_code_with_token(&tok, epoch)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|x| x);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(cfg) => {
                                shell.computers.assist_config = Some(cfg);
                                shell.enqueue_computer_toast(
                                    "已生成新临时验证码",
                                    "Temporary assist code rotated",
                                    2000,
                                    cx,
                                );
                            }
                            Err(e) => {
                                shell.show_non_chat_toast(
                                    format!("Assist reset failed: {e}"),
                                    2400,
                                    cx,
                                );
                            }
                        }
                        shell.sync_computers_to_views(cx);
                    });
                })
                .detach();
            }
            SettingsComputersEvent::SetAssistCustomCode(code) => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let code = code.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.set_remote_assist_code_with_token(&tok, epoch, &code)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|x| x);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(cfg) => {
                                shell.computers.assist_config = Some(cfg);
                                shell.enqueue_computer_toast(
                                    "已保存自定义协助验证码",
                                    "Custom assist code saved",
                                    2000,
                                    cx,
                                );
                            }
                            Err(e) => {
                                shell.show_non_chat_toast(format!("Failed: {e}"), 2400, cx);
                            }
                        }
                        shell.sync_computers_to_views(cx);
                    });
                })
                .detach();
            }
            SettingsComputersEvent::SetAssistAllow(allow) => {
                let allow = *allow;
                let prev = self
                    .computers
                    .assist_config
                    .as_ref()
                    .map_or(true, |c| c.allow_assist);
                if let Some(cfg) = self.computers.assist_config.as_mut() {
                    cfg.allow_assist = allow;
                }
                shared_remote_engine().set_remote_control_enabled(allow);
                if !allow {
                    self.disconnect_all_remote_control(cx);
                    self.fire_graceful_host_offline();
                } else {
                    self.sync_computers_to_views(cx);
                }
                let Some(fence) = self.computer_fence() else {
                    cx.notify();
                    return;
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        let updated = c
                            .set_remote_assist_allow_with_token(&tok, epoch, allow)
                            .await
                            .map_err(|e| e.to_string())?;
                        if allow {
                            let _ = c
                                .register_current_host_computer_with_token(&tok, epoch)
                                .await;
                        }
                        Ok::<_, String>(updated)
                    })
                    .await
                    .and_then(|x| x);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(cfg) => {
                                shared_remote_engine().set_remote_control_enabled(cfg.allow_assist);
                                shell.computers.assist_config = Some(cfg);
                                shell.sync_computers_to_views(cx);
                            }
                            Err(e) => {
                                if let Some(cfg) = shell.computers.assist_config.as_mut() {
                                    if cfg.allow_assist == allow {
                                        cfg.allow_assist = prev;
                                    }
                                }
                                shared_remote_engine().set_remote_control_enabled(prev);
                                shell.sync_computers_to_views(cx);
                                let pfx = tr_str(
                                    shell.active_lang_id(),
                                    "切换允许远控状态失败",
                                    "Failed to update remote assist setting",
                                );
                                shell.show_non_chat_toast(format!("{pfx}: {e}"), 2400, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            SettingsComputersEvent::SetLocalAiControlEnabled(enabled) => {
                let enabled = *enabled;
                shared_remote_engine().set_local_ai_control_enabled(enabled);
                self.sync_computers_to_views(cx);
                if enabled {
                    self.enqueue_computer_toast(
                        "已开启本机 AI 电脑控制",
                        "Local AI computer control enabled",
                        1800,
                        cx,
                    );
                } else {
                    self.enqueue_computer_toast(
                        "已暂停本机 AI 电脑控制（不影响远程控制）",
                        "Local AI computer control paused",
                        2000,
                        cx,
                    );
                }
                cx.notify();
            }
            SettingsComputersEvent::ResumeRemoteControl => {
                let was_disallowed = !self
                    .computers
                    .assist_config
                    .as_ref()
                    .map_or(true, |c| c.allow_assist);
                shared_remote_engine().set_remote_control_enabled(true);
                if let Some(cfg) = self.computers.assist_config.as_mut() {
                    cfg.allow_assist = true;
                }
                self.sync_computers_to_views(cx);
                self.enqueue_computer_toast(
                    "已恢复本机远程控制接入",
                    "Remote control resumed on this computer",
                    2000,
                    cx,
                );
                if let Some(fence) = self.computer_fence() {
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client().clone();
                        let tok = fence.token().to_string();
                        let epoch = fence.client_epoch();
                        let updated_cfg = run_on_tokio(&c.clone(), async move {
                            let cfg = if was_disallowed {
                                c.set_remote_assist_allow_with_token(&tok, epoch, true)
                                    .await
                                    .ok()
                            } else {
                                None
                            };
                            let _ = c
                                .register_current_host_computer_with_token(&tok, epoch)
                                .await;
                            cfg
                        })
                        .await
                        .ok()
                        .flatten();
                        let _ = weak.update(app, |shell, cx| {
                            if shell.computer_fence_matches(&fence) {
                                if let Some(cfg) = updated_cfg {
                                    shared_remote_engine()
                                        .set_remote_control_enabled(cfg.allow_assist);
                                    shell.computers.assist_config = Some(cfg);
                                }
                                shell.sync_computers_to_views(cx);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                cx.notify();
            }
            SettingsComputersEvent::CopyAssistInvite { invite_text } => {
                cx.write_to_clipboard(ClipboardItem::new_string(invite_text.clone()));
                self.enqueue_computer_toast(
                    "已复制远程协助邀请",
                    "Copied remote assist invite",
                    2000,
                    cx,
                );
            }
            SettingsComputersEvent::StartAssistConnect(req) => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let mut req = req.clone();
                if req.requester_device_id.is_none() {
                    req.requester_device_id = Some(self.client.device_id());
                }
                if req.requester_platform.is_none() {
                    req.requester_platform = Some(std::env::consts::OS.to_string());
                }
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.start_remote_assist_with_token(&tok, epoch, &req)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|x| x);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(started) => {
                                let relay_tok = (!started.temp_relay_token.trim().is_empty())
                                    .then_some(started.temp_relay_token);
                                let sid = (!started.session_id.trim().is_empty())
                                    .then_some(started.session_id);
                                shell.open_remote_workbench_for_node_with_assist(
                                    started.target_node_id,
                                    WorkbenchTab::DesktopScreen,
                                    sid,
                                    relay_tok,
                                    cx,
                                );
                            }
                            Err(e) => {
                                if let Some(sc_ent) =
                                    shell.settings_router.read(cx).settings_computers.clone()
                                {
                                    sc_ent.update(cx, |sc, sc_cx| {
                                        sc.status_message =
                                            Some(format!("Assist connect failed: {e}"));
                                        sc_cx.notify();
                                    });
                                }
                                shell.show_non_chat_toast(format!("Assist failed: {e}"), 2400, cx);
                            }
                        }
                    });
                })
                .detach();
            }
            SettingsComputersEvent::DisconnectAllRemoteControl => {
                self.disconnect_all_remote_control(cx);
            }
            SettingsComputersEvent::RefreshMcpGrants => {
                self.refresh_remote_assist_and_grants(cx);
            }
            SettingsComputersEvent::RevokeMcpGrant(family_id) => {
                let Some(fence) = self.computer_fence() else {
                    return;
                };
                let fid = family_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client().clone();
                    let tok = fence.token().to_string();
                    let epoch = fence.client_epoch();
                    let fid_req = fid.clone();
                    let res = run_on_tokio(&c.clone(), async move {
                        c.revoke_mcp_grant_with_token(&tok, epoch, &fid_req)
                            .await
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .and_then(|x| x);
                    let _ = weak.update(app, |shell, cx| {
                        if !shell.computer_fence_matches(&fence) {
                            return;
                        }
                        match res {
                            Ok(()) => {
                                shell.computers.mcp_grants.retain(|g| g.family_id != fid);
                                shell.enqueue_computer_toast(
                                    "已吊销该 AI MCP 授权",
                                    "MCP OAuth grant revoked",
                                    2000,
                                    cx,
                                );
                                shell.sync_computers_to_views(cx);
                            }
                            Err(e) => {
                                shell.show_non_chat_toast(format!("Revoke failed: {e}"), 2400, cx);
                            }
                        }
                    });
                })
                .detach();
            }
            SettingsComputersEvent::CopyMcpClientConfig {
                client_name,
                config_json,
            } => {
                cx.write_to_clipboard(ClipboardItem::new_string(config_json.clone()));
                self.show_non_chat_toast(
                    format!(
                        "{} {client_name}",
                        tr_str(
                            self.active_lang_id(),
                            "已复制 MCP 配置:",
                            "Copied MCP config for"
                        )
                    ),
                    2200,
                    cx,
                );
            }
            SettingsComputersEvent::RefreshCliStatus => {
                self.computers.cli_status = Some(detect_cli_install_status());
                self.sync_computers_to_views(cx);
            }
            SettingsComputersEvent::InstallFabushiCli => {
                let msg = match install_fabushi_cli_one_click() {
                    Ok(status) => {
                        let m = status.status_message.clone();
                        self.computers.cli_status = Some(status);
                        m
                    }
                    Err(err) => err,
                };
                if let Some(sc_ent) = self.settings_router.read(cx).settings_computers.clone() {
                    sc_ent.update(cx, |sc, sc_cx| {
                        sc.status_message = Some(msg.clone());
                        sc_cx.notify();
                    });
                }
                self.show_non_chat_toast(msg, 2400, cx);
                self.sync_computers_to_views(cx);
            }
        }
    }

    /// Approves or denies a queued pending remote execution request for this device.
    pub fn decide_pending_computer_approval(
        &mut self,
        command_id: String,
        approved: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.computer_fence() else {
            return;
        };
        self.computers
            .pending_approvals
            .retain(|p| p.command_id != command_id);
        cx.notify();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let c = fence.client().clone();
            let tok = fence.token().to_string();
            let epoch = fence.client_epoch();
            let res = run_on_tokio(&c.clone(), async move {
                let is_p2p = command_id.starts_with("p2p:");
                let mut approved_cmd_to_exec: Option<PendingComputerCommandDto> = None;
                let decision = if is_p2p {
                    match c.decide_tailnet_approval_with_token(&tok, epoch, &command_id, approved) {
                        Some(Ok(())) => Ok(()),
                        Some(Err(e)) => Err(e),
                        None => Err("Pending P2P approval expired or not found".to_string()),
                    }
                } else {
                    match c
                        .approve_computer_command_with_token(&tok, epoch, &command_id, approved)
                        .await
                    {
                        Ok(dto) => {
                            if approved {
                                approved_cmd_to_exec = Some(dto);
                            }
                            Ok(())
                        }
                        Err(e) => Err(e.to_string()),
                    }
                };
                let mut exec_failure: Option<String> = None;
                if let Some(cmd_dto) = approved_cmd_to_exec {
                    // Execute immediately via at-most-once dedup guard instead of racing an
                    // HTTP poll against DERP's 15s claim lease.
                    if let Some(exec_res) =
                        gpui_telegram_client::net::api_computers::execute_approved_local_computer_command_once(
                            &cmd_dto,
                        )
                        .await
                    {
                        if !exec_res.ok {
                            let reason = exec_res.stderr.trim();
                            exec_failure = Some(if reason.is_empty() {
                                format!("exit_code={}", exec_res.exit_code)
                            } else {
                                reason.to_string()
                            });
                        }
                        let _ = c
                            .http_client
                            .complete_computer_command(&tok, &cmd_dto.command_id, &exec_res)
                            .await;
                    }
                }
                let list = c
                    .list_computers_with_token(&tok, epoch)
                    .await
                    .map_err(|e| e.to_string());
                let (ts, waiting) = if c.is_same_session_epoch(epoch) {
                    (Some(c.tailnet_status()), c.tailnet_pending_approvals())
                } else {
                    (None, Vec::new())
                };
                (decision, list, ts, waiting, exec_failure)
            })
            .await
            .unwrap_or_else(|e| (Err(e.clone()), Err(e), None, Vec::new(), None));

            let _ = weak.update(app, |shell, cx| {
                if !shell.computer_fence_matches(&fence) {
                    return;
                }
                match res.0 {
                    Ok(_) => {
                        if let Some(ts) = res.2 {
                            shell.computers.tailnet_status = Some(ts);
                        }
                        if let Ok(list) = res.1 {
                            shell.apply_computer_list_response(list);
                        }
                        shell.merge_pending_approvals(res.3);
                        shell.sync_computers_to_views(cx);
                        if approved {
                            if let Some(err) = res.4 {
                                let pfx = tr_str(
                                    shell.active_lang_id(),
                                    "已批准但本机执行失败",
                                    "Approved, but local execution failed",
                                );
                                shell.show_non_chat_toast(format!("{pfx}: {err}"), 3200, cx);
                            } else {
                                shell.enqueue_computer_toast(
                                    "已允许远程指令并立即执行",
                                    "Approved remote command",
                                    2000,
                                    cx,
                                );
                            }
                        } else {
                            shell.enqueue_computer_toast(
                                "已拒绝远程执行请求",
                                "Denied remote command",
                                1800,
                                cx,
                            );
                        }
                        cx.notify();
                    }
                    Err(e) => {
                        let pfx = tr_str(shell.active_lang_id(), "审批操作失败", "Approval failed");
                        shell.show_non_chat_toast(format!("{pfx}: {e}"), 2400, cx);
                        shell.refresh_computers(cx);
                    }
                }
            });
        })
        .detach();
    }
}

/// Resolves the public Official MCP endpoint URL displayed in Settings > Computers > AI MCP Hub.
///
/// Hosted MCP clients (such as ChatGPT and Claude) require a public HTTPS domain rather than a
/// plaintext IP:port (`http://34.46.77.133:8080/mcp`), so connections targeting the default
/// Fabushi Cloud VM map to the canonical Cloudflare HTTPS MCP gateway (`https://mcp.ombhrum.com/mcp`).
pub fn resolve_official_mcp_endpoint_url(server_url: &str) -> String {
    let trimmed = server_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "https://mcp.ombhrum.com/mcp".to_string();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or("");
    let host_only = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| h.trim_start_matches('['))
            .unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    let lower_host = host_only.to_ascii_lowercase();
    if lower_host == "34.46.77.133"
        || lower_host == "133.77.46.34.bc.googleusercontent.com"
        || lower_host == "mcp.ombhrum.com"
    {
        return "https://mcp.ombhrum.com/mcp".to_string();
    }
    if lower_host == "connect.ombhrum.com" {
        return "https://connect.ombhrum.com/mcp".to_string();
    }
    if trimmed.ends_with("/mcp") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/mcp")
    }
}

#[cfg(test)]
mod official_mcp_url_tests {
    use super::resolve_official_mcp_endpoint_url;

    #[test]
    fn maps_default_cloud_ip_to_https_mcp_gateway() {
        assert_eq!(
            resolve_official_mcp_endpoint_url("http://34.46.77.133:8080"),
            "https://mcp.ombhrum.com/mcp"
        );
        assert_eq!(
            resolve_official_mcp_endpoint_url("http://34.46.77.133:8080/"),
            "https://mcp.ombhrum.com/mcp"
        );
        assert_eq!(
            resolve_official_mcp_endpoint_url("http://133.77.46.34.bc.googleusercontent.com:8080"),
            "https://mcp.ombhrum.com/mcp"
        );
        assert_eq!(
            resolve_official_mcp_endpoint_url("https://mcp.ombhrum.com"),
            "https://mcp.ombhrum.com/mcp"
        );
        assert_eq!(
            resolve_official_mcp_endpoint_url("https://connect.ombhrum.com"),
            "https://connect.ombhrum.com/mcp"
        );
    }

    #[test]
    fn preserves_local_and_custom_self_hosted_servers() {
        assert_eq!(
            resolve_official_mcp_endpoint_url("http://127.0.0.1:8080"),
            "http://127.0.0.1:8080/mcp"
        );
        assert_eq!(
            resolve_official_mcp_endpoint_url("https://mcp.company.example"),
            "https://mcp.company.example/mcp"
        );
        assert_eq!(
            resolve_official_mcp_endpoint_url("https://mcp.company.example/mcp"),
            "https://mcp.company.example/mcp"
        );
    }

    #[test]
    fn idle_sync_diff_ignores_volatile_telemetry_but_detects_semantic_changes() {
        use super::computers_sync_state_changed;
        use gpui_telegram_proto::computer_contracts::ComputerNodeDto;
        use gpui_telegram_proto::remote_control_contracts::RemoteSessionDto;
        use gpui_telegram_proto::tailnet_contracts::{
            TailnetNodeStatus, TailnetPeerLiveState, TailnetRelayMode,
        };

        let mut comp_a = ComputerNodeDto::default();
        comp_a.node_id = "local:1:dev-a".into();
        comp_a.display_name = "MacBook".into();
        comp_a.online = true;
        comp_a.last_seen_ms = 1_000;
        comp_a.latency_ms = Some(12);

        let mut comp_b = comp_a.clone();
        comp_b.last_seen_ms = 16_000;
        comp_b.latency_ms = Some(19);

        let ts_a = Some(TailnetNodeStatus {
            running: true,
            device_id: "dev-self".into(),
            derp_connected: true,
            relay_mode: TailnetRelayMode::DerpRelay,
            derp_rtt_ms: Some(15),
            netmap_seq: 1,
            peers: vec![TailnetPeerLiveState {
                node_id: "local:1:dev-a".into(),
                device_id: "dev-a".into(),
                relay_mode: TailnetRelayMode::DirectUdp,
                active_endpoint: Some("10.0.0.2:51820".into()),
                rtt_ms: Some(11),
                online: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mut ts_b = ts_a.clone();
        if let Some(ref mut t) = ts_b {
            t.derp_rtt_ms = Some(28);
            t.netmap_seq = 2;
            t.peers[0].rtt_ms = Some(14);
        }

        let mut sess_a = RemoteSessionDto::default();
        sess_a.session_id = "s-1".into();
        sess_a.last_activity_ms = 1_000;
        sess_a.rtt_ms = Some(11);
        sess_a.fps = Some(30);
        let mut sess_b = sess_a.clone();
        sess_b.last_activity_ms = 16_000;
        sess_b.rtt_ms = Some(15);
        sess_b.fps = Some(28);

        // Idle (include_volatile_telemetry = false): volatile telemetry jitter MUST NOT trigger redraw!
        assert!(!computers_sync_state_changed(
            std::slice::from_ref(&comp_a),
            std::slice::from_ref(&comp_b),
            &Some("local:1:self".into()),
            &Some("local:1:self".into()),
            &[],
            &[],
            &ts_a,
            &ts_b,
            std::slice::from_ref(&sess_a),
            std::slice::from_ref(&sess_b),
            false,
        ));

        // Active remote UI (include_volatile_telemetry = true): telemetry updates DO trigger refresh.
        assert!(computers_sync_state_changed(
            std::slice::from_ref(&comp_a),
            std::slice::from_ref(&comp_b),
            &Some("local:1:self".into()),
            &Some("local:1:self".into()),
            &[],
            &[],
            &ts_a,
            &ts_b,
            std::slice::from_ref(&sess_a),
            std::slice::from_ref(&sess_b),
            true,
        ));

        // Semantic change (peer goes offline) MUST trigger redraw even when idle!
        let mut comp_offline = comp_b.clone();
        comp_offline.online = false;
        assert!(computers_sync_state_changed(
            std::slice::from_ref(&comp_a),
            std::slice::from_ref(&comp_offline),
            &Some("local:1:self".into()),
            &Some("local:1:self".into()),
            &[],
            &[],
            &ts_a,
            &ts_b,
            &[],
            &[],
            false,
        ));
    }
}
