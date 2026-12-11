use std::sync::Arc;

use gpui::{AsyncApp, ClipboardItem, Context, WeakEntity};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_client::net::RichSendMessageRequest;
use gpui_telegram_client::net::http_client::AddContactHttpRequest;
use gpui_telegram_client::net::proxy::{ClientProxyConfig, ClientProxyType};
use gpui_telegram_proto::contracts::auth::UpdateProfileRequest as ProtoUpdateProfileRequest;
use gpui_telegram_proto::contracts::chats::CreateChatRequest;
use gpui_telegram_proto::contracts::features::StarGiftRequest;
use gpui_telegram_proto::contracts::messages::CreatePollHttpRequest;

use crate::components::ui::layers::standalone_layer_stack::LayerStackOption;
use crate::i18n::tr_str;
use crate::views::app_shell::shell_actions::{
    chat_dialogs_to_forward_targets, contacts_to_modal_rows, resolve_active_target_chat_id,
};
use crate::views::app_shell::shell_theme::toggle_desktop_theme_mode;
use crate::views::app_shell::window_connecting_widget::ConnectionStatus as BannerConnectionStatus;
use crate::views::boxes::modal_types::{ModalActionOutcome, ModalDialogKind};
use crate::views::global_tasks_workspace::TasksWorkspaceTab;
use crate::views::main_menu_drawer::MainMenuCommand;
use crate::views::nav_rail::NavDestination;
use crate::views::settings::sections::settings_advanced::ProxyType;
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

#[derive(Clone)]
struct ModalAuthFence {
    auth_generation: u64,
    user_id: Option<u64>,
    client: Arc<TelegramClient>,
    client_epoch: u64,
    token: Option<String>,
}

fn modal_auth_fence(shell: &AppShell) -> Option<ModalAuthFence> {
    if !shell.is_authenticated {
        return None;
    }
    let session_token = shell
        .session_sync
        .session_token
        .clone()
        .filter(|t| !t.trim().is_empty());
    let token = shell
        .client
        .token()
        .filter(|t| !t.trim().is_empty())
        .or(session_token);
    Some(ModalAuthFence {
        auth_generation: shell.session_sync.auth_generation,
        user_id: shell.session_sync.user_id,
        client: shell.client.clone(),
        client_epoch: shell.client.session_epoch(),
        token,
    })
}

fn modal_auth_fence_matches(fence: &ModalAuthFence, shell: &AppShell) -> bool {
    shell.is_authenticated
        && shell.session_sync.auth_generation == fence.auth_generation
        && shell.session_sync.user_id == fence.user_id
        && Arc::ptr_eq(&shell.client, &fence.client)
        && shell.client.session_epoch() == fence.client_epoch
        && match fence.token.as_deref() {
            Some(tok) => fence
                .client
                .ensure_pinned_session(fence.client_epoch, tok)
                .is_ok(),
            None => fence.client.token().is_none_or(|cur| cur.trim().is_empty()),
        }
}

async fn modal_preflight(
    fence: &ModalAuthFence,
    weak: &WeakEntity<AppShell>,
    app: &mut AsyncApp,
) -> bool {
    weak.update(app, |s, _| modal_auth_fence_matches(fence, s))
        .unwrap_or(false)
}

fn proxy_op_matches(fence: &ModalAuthFence, expected_proxy_gen: u64, shell: &AppShell) -> bool {
    modal_auth_fence_matches(fence, shell) && shell.proxy_op_generation == expected_proxy_gen
}

async fn proxy_op_preflight(
    fence: &ModalAuthFence,
    expected_proxy_gen: u64,
    weak: &WeakEntity<AppShell>,
    app: &mut AsyncApp,
) -> bool {
    weak.update(app, |s, _| proxy_op_matches(fence, expected_proxy_gen, s))
        .unwrap_or(false)
}

fn is_active_chat_visible_for_toast(shell: &AppShell, cid: u64, cx: &gpui::App) -> bool {
    shell.is_chat_visible_for_toast(cid, cx)
}

type SettingsAdvancedProxySnapshot = (ProxyType, String, u16);

fn proxy_type_to_kind_str(proxy_type: ProxyType) -> &'static str {
    match proxy_type {
        ProxyType::Direct => "Direct",
        ProxyType::Http => "HTTP",
        ProxyType::Socks5 => "SOCKS5",
        ProxyType::Mtproto => "MTProto",
    }
}

fn snapshot_settings_advanced_proxy(
    shell: &AppShell,
    cx: &gpui::App,
) -> Option<SettingsAdvancedProxySnapshot> {
    shell
        .settings_router
        .read(cx)
        .settings_advanced
        .as_ref()
        .map(|sa| {
            let r = sa.read(cx);
            (r.proxy_type, r.proxy_host.clone(), r.proxy_port)
        })
}

fn active_client_proxy_snapshot(client: &TelegramClient) -> SettingsAdvancedProxySnapshot {
    match client.http_client.proxy() {
        Some(cfg) if cfg.proxy_type != ClientProxyType::Direct => {
            let pt = match cfg.proxy_type {
                ClientProxyType::Direct => ProxyType::Direct,
                ClientProxyType::Http => ProxyType::Http,
                ClientProxyType::Socks5 => ProxyType::Socks5,
            };
            (pt, cfg.host, cfg.port)
        }
        _ => {
            let state = gpui_telegram_client::SessionPersistenceBridge::load_state_from_disk();
            if let Some(p) = state.proxies.into_iter().find(|p| {
                p.enabled
                    && p.kind.trim().eq_ignore_ascii_case("mtproto")
                    && ClientProxyConfig::validate_record(p).is_ok()
            }) {
                (ProxyType::Mtproto, p.host, p.port)
            } else {
                (ProxyType::Direct, String::new(), 1080)
            }
        }
    }
}

fn restore_settings_advanced_proxy(
    shell: &mut AppShell,
    snapshot: SettingsAdvancedProxySnapshot,
    cx: &mut Context<AppShell>,
) {
    let (pt, host, port) = snapshot;
    let enabled = pt != ProxyType::Direct && !host.trim().is_empty();
    let kind = proxy_type_to_kind_str(pt);
    shell.settings_router.update(cx, |sr, scx| {
        if let Some(ref sa) = sr.settings_advanced {
            sa.update(scx, |sa, sa_cx| {
                sa.sync_proxy(kind, &host, port, enabled);
                sa_cx.notify();
            });
        }
    });
}

fn sync_magpie_app_proxy_override(cfg: Option<&ClientProxyConfig>) {
    let override_cfg = cfg.and_then(|c| {
        let scheme = match c.proxy_type {
            ClientProxyType::Direct => return None,
            ClientProxyType::Http => "http",
            ClientProxyType::Socks5 => "socks5h",
        };
        let host = c.host.trim();
        if host.is_empty() || c.port == 0 {
            return None;
        }
        let formatted_host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let url = match c
            .username
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            Some(user) => {
                let pass = c.password.as_deref().unwrap_or("");
                format!("{scheme}://{user}:{pass}@{formatted_host}:{}", c.port)
            }
            None => format!("{scheme}://{formatted_host}:{}", c.port),
        };
        Some(fabushi_harness::gateway::SystemProxyConfig::from_all_proxy_url(url))
    });
    fabushi_harness::gateway::set_app_proxy_override(override_cfg);
}

impl AppShell {
    pub(crate) fn refresh_local_fabushi_http_clients(&self) {
        if let Some(ref host) = self.bot_browser.local_fabushi {
            let uid_str = self.session_sync.user_id.map(|u| u.to_string());
            host.refresh_http_clients(uid_str.as_deref());
        }
    }

    pub(crate) fn sync_settings_advanced_to_active_proxy(&mut self, cx: &mut Context<Self>) {
        sync_magpie_app_proxy_override(self.client.http_client.proxy().as_ref());
        self.refresh_local_fabushi_http_clients();
        let snapshot = active_client_proxy_snapshot(&self.client);
        restore_settings_advanced_proxy(self, snapshot, cx);
    }

    pub fn open_modal_dialog(
        &mut self,
        title: impl Into<String>,
        kind: ModalDialogKind,
        w: f32,
        h: f32,
        cx: &mut Context<Self>,
    ) {
        self.community_pending_share = None;
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        // When Apple/Grok multi-select compose is available, never fall back to the legacy
        // 0-member `NewGroup` modal; route directly into multi-select compose group mode.
        if matches!(kind, ModalDialogKind::NewGroup) && self.theme_state.palette.is_apple_style() {
            self.leave_browser_panel_if_active(cx);
            self.leave_community_panel_if_active(cx);
            self.cleanup_settings_panel_if_active(cx);
            self.active_panel = ActiveWorkspacePanel::Chats;
            self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
            self.sync_apple_sidebar_to_active_panel(cx);
            self.bot_browser.ime_preedit_input_gen = None;
            self.community_ime_preedit_input_gen = None;
            self.enter_compose_or_modal_isolation(cx);
            self.sidebar.update(cx, |sb, sb_cx| {
                sb.open_compose_group_mode();
                sb_cx.notify();
            });
            self.blur_composer_and_cancel_ime(cx);
            self.sync_compose_state_to_composer(true, cx);
            self.reconcile_chat_scoped_toasts(cx);
            cx.notify();
            return;
        }
        let is_creation_or_contacts = matches!(
            kind,
            ModalDialogKind::NewChannel
                | ModalDialogKind::NewGroup
                | ModalDialogKind::AddContact
                | ModalDialogKind::Contacts
        );
        if is_creation_or_contacts {
            self.enter_compose_or_modal_isolation(cx);
        }
        self.sidebar.update(cx, |sb, sb_cx| {
            let changed = sb.is_plus_menu_open
                || !sb.compose_recipient_query.is_empty()
                || sb.compose_title_focused;
            sb.cancel_compose_mode();
            if changed {
                sb_cx.notify();
            }
        });
        self.stage.update(cx, |st, _| {
            st.more_menu_open = false;
            st.ttl_submenu_open = false;
        });
        self.occlude_browser_for_overlay(cx);
        self.occlude_community_for_overlay(cx);
        let is_connection_modal = matches!(kind, ModalDialogKind::ConnectionProxy);
        let targets = chat_dialogs_to_forward_targets(&self.sidebar.read(cx).dialogs);
        let rows = contacts_to_modal_rows(&self.session_sync.contacts_list);
        self.modal_container.update(cx, |m, mcx| {
            m.dialog.sync_contacts(rows);
            m.show_dialog(title, kind, targets, w, h, LayerStackOption::CloseOther);
            mcx.notify();
        });
        self.blur_composer_and_cancel_ime(cx);
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
            && !is_creation_or_contacts
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        if is_connection_modal {
            if let Some(fence) = modal_auth_fence(self) {
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !modal_preflight(&fence, &weak, app).await {
                        return;
                    }
                    if let Ok(proxies) = fence
                        .client
                        .list_proxies_for_session(fence.token.as_deref(), fence.client_epoch)
                        .await
                    {
                        let _ = weak.update(app, |s, cx| {
                            if !modal_auth_fence_matches(&fence, s) {
                                return;
                            }
                            s.modal_container.update(cx, |m, mcx| {
                                if matches!(m.dialog.kind, Some(ModalDialogKind::ConnectionProxy)) {
                                    m.dialog.proxies = proxies;
                                    mcx.notify();
                                }
                            });
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();
    }

    pub fn handle_main_menu_command(&mut self, cmd: MainMenuCommand, cx: &mut Context<Self>) {
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        let lang = self.active_lang_id();
        self.main_menu_drawer.update(cx, |d, _| d.close());
        self.sidebar.update(cx, |sb, sb_cx| {
            let changed = sb.is_plus_menu_open
                || !sb.compose_recipient_query.is_empty()
                || sb.compose_title_focused;
            sb.cancel_compose_mode();
            if changed {
                sb_cx.notify();
            }
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        } else {
            self.sync_compose_state_to_composer(true, cx);
        }
        self.stage.update(cx, |st, _| {
            st.more_menu_open = false;
            st.ttl_submenu_open = false;
        });
        match cmd {
            MainMenuCommand::OpenLoginModal => {
                self.open_login_modal(None, None, cx);
            }
            MainMenuCommand::SwitchAccount(acc_id) => {
                if Some(acc_id as u64) != self.session_sync.user_id {
                    self.switch_to_saved_account(acc_id as u64, cx);
                }
            }
            MainMenuCommand::AddAccount => self.begin_add_account(cx),
            MainMenuCommand::SetEmojiStatus(emoji) => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可设置个人状态",
                    "Sign in to set your emoji status",
                    cx,
                ) {
                    return;
                }
                let Some(fence) = self.capture_client_fence() else {
                    return;
                };
                let req = ProtoUpdateProfileRequest {
                    first_name: None,
                    last_name: None,
                    username: None,
                    phone: None,
                    bio: None,
                    avatar_media_id: None,
                    emoji_status: Some(emoji),
                };
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let _ = fence
                        .client
                        .update_profile_with_token(&fence.token, fence.client_epoch, &req)
                        .await;
                })
                .detach();
            }
            MainMenuCommand::MyProfile => {
                self.navigate_settings_to(SettingsSectionType::Information, cx);
            }
            MainMenuCommand::NewFabushiBot => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可创建云端 Fabushi Bot",
                    "Sign in to create a Fabushi Bot",
                    cx,
                ) {
                    return;
                }
                self.open_fabushi_creator_modal(cx);
            }
            MainMenuCommand::NewGroup => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可创建群聊",
                    "Sign in to create a group",
                    cx,
                ) {
                    return;
                }
                if self.theme_state.palette.is_apple_style() {
                    self.leave_browser_panel_if_active(cx);
                    self.leave_community_panel_if_active(cx);
                    self.cleanup_settings_panel_if_active(cx);
                    self.active_panel = ActiveWorkspacePanel::Chats;
                    self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
                    self.sync_apple_sidebar_to_active_panel(cx);
                    self.bot_browser.ime_preedit_input_gen = None;
                    self.community_ime_preedit_input_gen = None;
                    self.enter_compose_or_modal_isolation(cx);
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.open_compose_group_mode();
                        sb_cx.notify();
                    });
                    self.blur_composer_and_cancel_ime(cx);
                    self.sync_compose_state_to_composer(true, cx);
                } else {
                    self.open_modal_dialog(
                        tr_str(lang, "新建群组", "New Group"),
                        ModalDialogKind::NewGroup,
                        420.0,
                        380.0,
                        cx,
                    );
                }
            }
            MainMenuCommand::NewChannel => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可创建频道",
                    "Sign in to create a channel",
                    cx,
                ) {
                    return;
                }
                self.open_modal_dialog(
                    tr_str(lang, "新建频道", "New Channel"),
                    ModalDialogKind::NewChannel,
                    420.0,
                    380.0,
                    cx,
                );
            }
            MainMenuCommand::Contacts => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可查看与添加联系人",
                    "Sign in to view and add contacts",
                    cx,
                ) {
                    return;
                }
                self.refresh_contacts(cx);
                self.open_modal_dialog(
                    tr_str(lang, "联系人", "Contacts"),
                    ModalDialogKind::Contacts,
                    420.0,
                    500.0,
                    cx,
                );
            }
            MainMenuCommand::Calls => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可使用语音与视频通话",
                    "Sign in to make voice and video calls",
                    cx,
                ) {
                    return;
                }
                self.cleanup_settings_panel_if_active(cx);
                self.leave_browser_panel_if_active(cx);
                self.leave_community_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::Calls;
                self.sync_nav_rail_destination_silent(NavDestination::Calls, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
                self.sync_calls_history(cx);
            }
            MainMenuCommand::SavedMessages => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可使用云端收藏夹",
                    "Sign in to access Saved Messages",
                    cx,
                ) {
                    return;
                }
                self.cleanup_settings_panel_if_active(cx);
                self.leave_browser_panel_if_active(cx);
                self.leave_community_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.sync_nav_rail_destination_silent(NavDestination::SavedMessages, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
                let target_id = self.sidebar.read(cx).saved_messages_id.or_else(|| {
                    let uid = self.session_sync.user_id?;
                    self.sidebar
                        .read(cx)
                        .dialogs
                        .iter()
                        .find(|d| d.id == uid)
                        .map(|d| d.id)
                });
                if let Some(id) = target_id {
                    self.sidebar.update(cx, |sb, _| sb.select_dialog(id));
                    self.sync_selected_chat_inspector_and_stage(id, cx);
                }
            }
            MainMenuCommand::Downloads => {
                self.downloads_manager.update(cx, |dm, dcx| {
                    dm.is_open = true;
                    dcx.notify();
                });
            }
            MainMenuCommand::TaskCenter => {
                self.cleanup_settings_panel_if_active(cx);
                self.leave_browser_panel_if_active(cx);
                self.leave_community_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::TaskCenter;
                self.sync_nav_rail_destination_silent(NavDestination::TaskCenter, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
                self.tasks_workspace
                    .update(cx, |w, _| w.set_tab(TasksWorkspaceTab::Tasks));
                self.refresh_tasks_and_mcp(cx);
            }
            MainMenuCommand::McpTools => {
                self.cleanup_settings_panel_if_active(cx);
                self.leave_browser_panel_if_active(cx);
                self.leave_community_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::McpTools;
                self.sync_nav_rail_destination_silent(NavDestination::McpTools, cx);
                self.sync_apple_sidebar_to_active_panel(cx);
                self.tasks_workspace
                    .update(cx, |w, _| w.set_tab(TasksWorkspaceTab::McpTools));
                self.refresh_tasks_and_mcp(cx);
            }
            MainMenuCommand::RemoteComputer => self.open_remote_computers_hub(cx),
            MainMenuCommand::Browser => {
                self.open_browser_workspace(cx);
            }
            MainMenuCommand::Community => {
                self.open_community_workspace(cx);
            }
            MainMenuCommand::Settings => {
                self.navigate_settings_to(SettingsSectionType::Main, cx);
            }
            MainMenuCommand::ToggleNightMode => {
                let next = toggle_desktop_theme_mode(self.theme_state.theme_mode);
                self.apply_theme_selection(next, None, None, cx);
            }
            MainMenuCommand::WalletAndStars => {
                if !self.require_auth_or_prompt_login(
                    "登录后即可管理订阅、额度与钱包",
                    "Sign in to manage billing, credits, and wallet",
                    cx,
                ) {
                    return;
                }
                self.open_billing_center(
                    crate::views::settings::sections::BillingCenterTab::CreditsAndInvoices,
                    cx,
                );
            }
            MainMenuCommand::ExportData => {
                let active_chat = resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                );
                if active_chat.is_some_and(|cid| self.is_chat_no_forwards(cid, cx)) {
                    self.show_toast(
                        tr_str(
                            lang,
                            "此会话禁止导出和转发内容",
                            "Chat export is disabled for content-protected chats",
                        ),
                        2600,
                        cx,
                    );
                } else {
                    let title = self.stage.read(cx).chat_title.clone();
                    self.open_modal_dialog(
                        tr_str(lang, "导出聊天数据", "Export Chat Data"),
                        ModalDialogKind::ExportData { chat_title: title },
                        420.0,
                        340.0,
                        cx,
                    );
                }
            }
            MainMenuCommand::ShortcutsLegend => self.open_modal_dialog(
                tr_str(lang, "键盘快捷键", "Keyboard Shortcuts"),
                ModalDialogKind::ShortcutsLegend,
                460.0,
                440.0,
                cx,
            ),
            MainMenuCommand::AboutTelegram => self.open_modal_dialog(
                tr_str(lang, "关于 Fabushi", "About Fabushi"),
                ModalDialogKind::AboutTelegram,
                420.0,
                320.0,
                cx,
            ),
            MainMenuCommand::Logout => self.logout(cx),
        }
        if !self.can_focus_chat_composer(cx) {
            self.blur_composer_and_cancel_ime(cx);
        }
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();
    }

    pub fn handle_modal_outcome(&mut self, outcome: ModalActionOutcome, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        match outcome {
            ModalActionOutcome::CreatePollSubmitted {
                question,
                poll_type,
                options,
            } => {
                if let Some(chat_id) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        chat_id,
                        "端到端加密聊天暂不支持创建未加密投票",
                        "Unencrypted polls are disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let is_anon =
                            matches!(poll_type, crate::views::stage::cards::PollType::Anonymous);
                        let is_quiz =
                            matches!(poll_type, crate::views::stage::cards::PollType::Quiz);
                        let req = CreatePollHttpRequest {
                            question,
                            options: options.into_iter().map(|o| o.text).collect(),
                            is_anonymous: is_anon,
                            multiple_choice: false,
                            is_quiz,
                            correct_option_id: if is_quiz { Some(0) } else { None },
                            solution: None,
                            topic_id: self.active_topic_id_for_chat(chat_id),
                            client_nonce: Some(client.next_client_nonce()),
                        };
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let _ = fence
                                .client
                                .create_poll_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    chat_id as i64,
                                    &req,
                                )
                                .await;
                            let _ = weak.update(app, |s, cx| {
                                if !fence.is_valid(s) {
                                    return;
                                }
                                if s.stage.read(cx).active_chat_id == Some(chat_id) {
                                    s.load_historical_messages(chat_id, cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::ForwardToChat {
                target_chat_id,
                message_ids,
                extra_caption,
                ..
            } => {
                let pending_community_share = self.community_pending_share.take();
                if self.block_if_e2ee_plaintext_unsupported(
                    target_chat_id,
                    "端到端加密聊天暂不支持转发或分享未加密消息",
                    "Unencrypted forwarding and sharing into E2EE chats are disabled",
                    cx,
                ) {
                    return;
                }
                let Some(fence) = self.capture_client_fence() else {
                    return;
                };
                if message_ids.is_empty() {
                    let summary_clean = pending_community_share
                        .as_ref()
                        .map(|(_, s)| s.trim())
                        .filter(|s| !s.is_empty());
                    let cap = extra_caption.trim();
                    let body = match (summary_clean, cap) {
                        (Some(summary), cap) if !cap.is_empty() => {
                            format!("{summary}\n\n{cap}")
                        }
                        (Some(summary), _) => summary.to_string(),
                        (None, cap) if !cap.is_empty() => cap.to_string(),
                        (None, _) => return,
                    };
                    let lang = self.active_lang_id();
                    let skip_server_bot_reply =
                        self.should_skip_server_bot_reply(target_chat_id, cx);
                    self.show_non_chat_toast(
                        tr_str(lang, "已分享帖子到会话", "Shared post to chat"),
                        2200,
                        cx,
                    );
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let send_client = fence.client.clone();
                        let exp_epoch = fence.client_epoch;
                        let exp_tok = fence.token.clone();
                        let _ = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                if send_client
                                    .ensure_pinned_session(exp_epoch, &exp_tok)
                                    .is_err()
                                {
                                    return;
                                }
                                let req = RichSendMessageRequest {
                                    chat_id: target_chat_id as i64,
                                    text: Some(body),
                                    content: None,
                                    entities: Vec::new(),
                                    reply_to: None,
                                    quote_text: None,
                                    topic_id: None,
                                    client_nonce: Some(send_client.next_client_nonce()),
                                    forward_from_chat_id: None,
                                    forward_from_msg_id: None,
                                    silent: false,
                                    scheduled_at_ms: None,
                                    inline_keyboard: None,
                                    send_as_peer_id: None,
                                    skip_server_bot_reply,
                                    ..Default::default()
                                };
                                let _ = send_client
                                    .send_message_durable_with_token(&exp_tok, exp_epoch, req)
                                    .await;
                            })
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.refresh_chats(cx);
                            }
                        });
                    })
                    .detach();
                    return;
                }
                let from_chat_u64 = active_chat.unwrap_or(target_chat_id);
                if self.is_chat_no_forwards(from_chat_u64, cx) {
                    let lang = self.active_lang_id();
                    self.show_chat_toast(
                        from_chat_u64,
                        tr_str(
                            lang,
                            "此会话禁止转发内容",
                            "Forwarding is restricted in this chat",
                        ),
                        2600,
                        cx,
                    );
                    return;
                }
                let from_chat = from_chat_u64 as i64;
                let skip_server_bot_reply = self.should_skip_server_bot_reply(target_chat_id, cx);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    for mid in message_ids {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let send_client = fence.client.clone();
                        let exp_epoch = fence.client_epoch;
                        let exp_tok = fence.token.clone();
                        let caption = extra_caption.clone();
                        let _ = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                if send_client
                                    .ensure_pinned_session(exp_epoch, &exp_tok)
                                    .is_err()
                                {
                                    return;
                                }
                                let text_opt = if caption.trim().is_empty() {
                                    None
                                } else {
                                    Some(caption)
                                };
                                let req = RichSendMessageRequest {
                                    chat_id: target_chat_id as i64,
                                    text: text_opt,
                                    content: None,
                                    entities: Vec::new(),
                                    reply_to: None,
                                    quote_text: None,
                                    topic_id: None,
                                    client_nonce: Some(send_client.next_client_nonce()),
                                    forward_from_chat_id: Some(from_chat),
                                    forward_from_msg_id: Some(mid as i64),
                                    silent: false,
                                    scheduled_at_ms: None,
                                    inline_keyboard: None,
                                    send_as_peer_id: None,
                                    skip_server_bot_reply,
                                    ..Default::default()
                                };
                                let _ = send_client
                                    .send_message_durable_with_token(&exp_tok, exp_epoch, req)
                                    .await;
                            })
                            .await;
                    }
                    let _ = weak.update(app, |s, cx| {
                        if fence.is_valid(s) {
                            s.refresh_chats(cx);
                        }
                    });
                })
                .detach();
            }
            ModalActionOutcome::CreateGroupSubmitted {
                title,
                enable_forum_topics,
                ..
            } => {
                if self.theme_state.palette.is_apple_style() && !enable_forum_topics {
                    // Guard against creating an empty 0-member group when multi-select compose is available.
                    let clean_title = title.trim().chars().take(72).collect::<String>();
                    self.clear_ime_and_blur_content_hub_for_transition(true, cx);
                    self.cleanup_settings_panel_if_active(cx);
                    self.leave_browser_panel_if_active(cx);
                    self.leave_community_panel_if_active(cx);
                    self.active_panel = ActiveWorkspacePanel::Chats;
                    self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
                    self.sync_apple_sidebar_to_active_panel(cx);
                    self.enter_compose_or_modal_isolation(cx);
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.open_compose_group_mode();
                        sb.compose_draft.custom_group_title = clean_title;
                        sb_cx.notify();
                    });
                    self.blur_composer_and_cancel_ime(cx);
                    self.sync_compose_state_to_composer(true, cx);
                    let toast_msg = tr_str(
                        self.active_lang_id(),
                        "请选择至少一位联系人或 AI Bot 以创建群聊",
                        "Select at least one contact or AI Bot to create the group",
                    );
                    self.show_non_chat_toast(toast_msg, 2600, cx);
                } else if let Some(fence) = self.capture_client_fence() {
                    let req = CreateChatRequest {
                        title,
                        chat_type: Some(serde_json::json!(1)),
                        is_forum: enable_forum_topics,
                        ..Default::default()
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        if let Ok(created) = fence
                            .client
                            .create_chat_with_token(&fence.token, fence.client_epoch, &req)
                            .await
                        {
                            let _ = weak.update(app, |s, cx| {
                                if !fence.is_valid(s) {
                                    return;
                                }
                                s.refresh_chats(cx);
                                s.sync_selected_chat_inspector_and_stage(
                                    created.chat_id as u64,
                                    cx,
                                );
                            });
                        }
                    })
                    .detach();
                }
            }
            ModalActionOutcome::CreateChannelSubmitted {
                title,
                username_slug,
                ..
            } => {
                if let Some(fence) = self.capture_client_fence() {
                    let req = CreateChatRequest {
                        title,
                        chat_type: Some(serde_json::json!(3)),
                        username: Some(username_slug).filter(|s| !s.is_empty()),
                        ..Default::default()
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        if let Ok(created) = fence
                            .client
                            .create_chat_with_token(&fence.token, fence.client_epoch, &req)
                            .await
                        {
                            let _ = weak.update(app, |s, cx| {
                                if !fence.is_valid(s) {
                                    return;
                                }
                                s.refresh_chats(cx);
                                s.sync_selected_chat_inspector_and_stage(
                                    created.chat_id as u64,
                                    cx,
                                );
                            });
                        }
                    })
                    .detach();
                }
            }
            ModalActionOutcome::AddContactSubmitted {
                first_name,
                last_name,
                phone,
            } => {
                if let Some(fence) = self.capture_client_fence() {
                    let req = AddContactHttpRequest {
                        first_name,
                        last_name: Some(last_name).filter(|s| !s.is_empty()),
                        username: None,
                        phone: Some(phone).filter(|s| !s.is_empty()),
                        is_bot: false,
                        bot_system_prompt: None,
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .add_contact_with_token(&fence.token, fence.client_epoch, req)
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            s.refresh_contacts(cx);
                            s.refresh_chats(cx);
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::OpenContactChat { name, .. } => {
                let contact_match = self
                    .session_sync
                    .contacts_list
                    .iter()
                    .find(|c| {
                        let full =
                            format!("{} {}", c.first_name, c.last_name.as_deref().unwrap_or(""))
                                .trim()
                                .to_string();
                        full == name || c.first_name == name
                    })
                    .cloned();
                let target_cid = contact_match
                    .as_ref()
                    .and_then(|c| c.chat_id.and_then(|id| u64::try_from(id).ok()))
                    .filter(|&id| id > 0)
                    .or_else(|| {
                        self.sidebar
                            .read(cx)
                            .dialogs
                            .iter()
                            .find(|d| d.peer_name == name)
                            .map(|d| d.id)
                    });
                if let Some(id) = target_cid {
                    self.sidebar.update(cx, |sb, sb_cx| {
                        let was_compose = sb.is_plus_menu_open
                            || !sb.compose_recipient_query.is_empty()
                            || sb.compose_title_focused;
                        sb.select_dialog_from_user(id);
                        if was_compose {
                            sb_cx.notify();
                        }
                    });
                    self.sync_selected_chat_inspector_and_stage(id, cx);
                } else if let Some(contact) = contact_match {
                    let req = CreateChatRequest {
                        title: name.clone(),
                        chat_type: Some(serde_json::json!(if contact.is_bot { 4 } else { 0 })),
                        peer_user_id: Some(contact.user_id),
                        ..Default::default()
                    };
                    let is_bot = contact.is_bot;
                    self.spawn_authed_shell_fut(
                        cx,
                        move |f| async move {
                            f.client
                                .create_chat_with_token(&f.token, f.client_epoch, &req)
                                .await
                        },
                        move |s, res, cx| {
                            if let Ok(created) = res {
                                if let Ok(cid) = u64::try_from(created.chat_id) {
                                    s.open_or_select_chat(cid, Some(name), is_bot, cx);
                                }
                                s.refresh_chats(cx);
                            }
                        },
                    );
                }
            }
            ModalActionOutcome::StartCallWithPeer {
                peer_name,
                is_video,
            } => {
                let pid = self.current_peer_user_id(cx).unwrap_or(0);
                if pid > 0 {
                    self.start_webrtc_call(pid, peer_name, is_video, cx);
                }
            }
            ModalActionOutcome::CopyToClipboard(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            ModalActionOutcome::SelectBackground { preset_id } => {
                self.apply_theme_selection(self.theme_state.theme_mode, None, Some(preset_id), cx)
            }
            ModalActionOutcome::SelectLanguage { language_code } => {
                self.update_preferences(cx, |p| p.localization.language_code = language_code);
            }
            ModalActionOutcome::SavePeerEdit {
                title,
                username,
                bio,
            } => {
                let pending_avatar = self
                    .modal_container
                    .update(cx, |m, _| m.dialog.pending_peer_avatar_path.take());
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    let trimmed_title = title.trim();
                    if !trimmed_title.is_empty() {
                        let next_title = trimmed_title.to_string();
                        let init =
                            crate::views::app_shell::shell_truth::derive_initials(&next_title);
                        if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                            rc.title = next_title.clone();
                            rc.about = Some(bio.clone());
                            self.client.local_store.upsert_cached_rich_chat(rc.clone());
                        }
                        self.client
                            .local_store
                            .update_cached_dialog_title(cid, next_title.clone());
                        self.sidebar.update(cx, |sb, sbcx| {
                            if let Some(d) = sb.dialogs.iter_mut().find(|d| d.id == cid) {
                                d.peer_name = next_title.clone();
                                if !init.is_empty() {
                                    d.avatar_initials = init.clone();
                                }
                                sbcx.notify();
                            }
                        });
                        self.stage.update(cx, |st, stcx| {
                            if st.active_chat_id == Some(cid) {
                                st.chat_title = next_title.clone();
                                if !init.is_empty() {
                                    st.chat_avatar_initials = init.clone();
                                }
                                stcx.notify();
                            }
                        });
                        self.inspector.update(cx, |insp, icx| {
                            insp.profile.name = next_title.clone();
                            if !init.is_empty() {
                                insp.profile.avatar_initials = init.clone();
                            }
                            insp.profile.bio = bio.clone();
                            icx.notify();
                        });
                    }
                    let uname_opt = (!username.trim().is_empty()).then(|| username.clone());
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let mut uploaded_photo_pair: Option<(String, std::path::PathBuf)> = None;
                        if let Some(ref p_str) = pending_avatar {
                            let path_buf = std::path::PathBuf::from(p_str);
                            if let Ok(bytes) = std::fs::read(&path_buf) {
                                let ext = path_buf
                                    .extension()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("png")
                                    .to_ascii_lowercase();
                                let mime = match ext.as_str() {
                                    "jpg" | "jpeg" => "image/jpeg",
                                    "webp" => "image/webp",
                                    _ => "image/png",
                                };
                                let fname = path_buf
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("chat_avatar.png");
                                if let Ok(up) = fence
                                    .client
                                    .upload_media_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        fname,
                                        mime,
                                        bytes,
                                    )
                                    .await
                                {
                                    uploaded_photo_pair = Some((up.file_id, path_buf));
                                }
                            }
                        }
                        let _ = uname_opt;
                        let req =
                            gpui_telegram_client::net::m2_dtos::UpdateChatSettingsExtendedRequest {
                                title: Some(title.clone()),
                                about: Some(bio.clone()),
                                photo_file_id: uploaded_photo_pair
                                    .as_ref()
                                    .map(|(fid, _)| fid.clone()),
                                ..Default::default()
                            };
                        let _ = fence
                            .client
                            .update_chat_settings_extended(cid as i64, &req)
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                if let Some((fid, path_buf)) = uploaded_photo_pair {
                                    crate::views::stage::rich_meta::register_local_media_path(
                                        &fid, path_buf,
                                    );
                                    s.ensure_chat_avatar_cached(cid, fid, cx);
                                }
                                s.refresh_chats(cx);
                                s.sync_selected_chat_inspector_and_stage(cid, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::ConfirmDeleteMessages {
                message_ids,
                revoke_for_everyone,
            } => {
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    self.stage
                        .update(cx, |st, _| st.delete_messages_by_ids(&message_ids));
                    self.client
                        .local_store
                        .delete_local_chat_messages(cid, &message_ids);
                    let remote_ids: Vec<u64> = message_ids
                        .into_iter()
                        .filter(|&mid| mid < crate::views::BOT_ASSIST_LOCAL_MSG_ID_BASE)
                        .collect();
                    if !remote_ids.is_empty() {
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            for mid in remote_ids {
                                if !fence.preflight_ui(&weak, app).await {
                                    break;
                                }
                                let _ = fence
                                    .client
                                    .delete_message_with_token(
                                        &fence.token,
                                        fence.client_epoch,
                                        cid as i64,
                                        mid as i64,
                                        revoke_for_everyone,
                                    )
                                    .await;
                            }
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::ConfirmPinMessage { message_id, .. } => {
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    self.stage
                        .update(cx, |st, _| st.toggle_pin_message(message_id));
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .pin_message_with_token(
                                &fence.token,
                                fence.client_epoch,
                                cid as i64,
                                message_id as i64,
                            )
                            .await;
                    })
                    .detach();
                }
            }
            ModalActionOutcome::RunChatExport { format_json } => {
                if let Some(cid) = active_chat {
                    if self.is_chat_no_forwards(cid, cx) {
                        let lang = self.active_lang_id();
                        self.show_chat_toast(
                            cid,
                            tr_str(
                                lang,
                                "此会话禁止导出和转发内容",
                                "Chat export is disabled for content-protected chats",
                            ),
                            2600,
                            cx,
                        );
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let chat_title = self.stage.read(cx).chat_title.clone();
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let res = fence
                                .client
                                .export_chat_history_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                    Some("json"),
                                )
                                .await;
                            let write_res = res.and_then(|raw_json| {
                                write_chat_export_to_downloads(
                                    cid,
                                    &chat_title,
                                    format_json,
                                    &raw_json,
                                )
                                .map_err(|io_err| {
                                    gpui_telegram_client::HttpClientError::Api {
                                        status: 500,
                                        message: io_err.to_string(),
                                    }
                                })
                            });
                            let _ = weak.update(app, |s, cx| {
                                if !fence.is_valid(s) {
                                    return;
                                }
                                match write_res {
                                    Ok(saved_path) => {
                                        let path_str = saved_path.display().to_string();
                                        s.modal_container.update(cx, |m, mcx| {
                                            m.dialog.export_status_path = Some(path_str.clone());
                                            mcx.notify();
                                        });
                                        let pfx = tr_str(
                                            s.active_lang_id(),
                                            "已导出聊天记录",
                                            "Exported",
                                        );
                                        if is_active_chat_visible_for_toast(s, cid, cx) {
                                            s.show_chat_toast(
                                                cid,
                                                format!("{pfx}: {path_str}"),
                                                3200,
                                                cx,
                                            );
                                        } else {
                                            s.show_non_chat_toast(
                                                format!("{pfx}: {path_str}"),
                                                3200,
                                                cx,
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        let pfx = tr_str(
                                            s.active_lang_id(),
                                            "导出聊天记录失败",
                                            "Chat export failed",
                                        );
                                        s.show_chat_toast(cid, format!("{pfx}: {err}"), 3000, cx);
                                    }
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::SendStarGift { title, stars, .. } => {
                if let (Some(pid), Some(fence)) =
                    (self.current_peer_user_id(cx), self.capture_client_fence())
                {
                    let req = StarGiftRequest {
                        to_user_id: pid,
                        chat_id: active_chat.map(|v| v as i64),
                        amount_stars: stars as i64,
                        gift_id: None,
                        message: Some(title),
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let _ = fence
                            .client
                            .wallet_gift_stars_with_token(&fence.token, fence.client_epoch, &req)
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                s.refresh_wallet(cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::ConfirmClearChatHistory { .. } => {
                if let Some(cid) = active_chat {
                    let fence = self.capture_client_fence();
                    let lang = self.active_lang_id();
                    self.e2ee_state
                        .clear_decrypted_plaintexts_for_chat(cid, &self.client.local_store);
                    self.clear_persisted_local_messages_for_chat(cid);
                    self.sidebar.update(cx, |sb, sb_cx| {
                        sb.clear_history(cid);
                        sb_cx.notify();
                    });
                    self.stage.update(cx, |st, st_cx| {
                        st.clear_side_chats_for_chat(cid);
                        st.messages.clear();
                        st.chat_histories.insert(cid, Vec::new());
                        st.pinned_message = None;
                        st.row_height_cache.rebuild_prefix_sums(&st.messages);
                        st_cx.notify();
                    });
                    if is_active_chat_visible_for_toast(self, cid, cx) {
                        self.show_chat_toast(
                            cid,
                            tr_str(lang, "聊天记录已清空", "Chat history cleared"),
                            2200,
                            cx,
                        );
                    }
                    if let Some(fence) = fence {
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let _ = fence
                                .client
                                .clear_chat_history_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                )
                                .await;
                            let _ = weak.update(app, |s, cx| {
                                if fence.is_valid(s) {
                                    s.refresh_chats(cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::ConfirmLeaveOrDeleteChat => {
                if let Some(cid) = active_chat {
                    let fence = self.capture_client_fence();
                    let lang = self.active_lang_id();
                    self.cleanup_deleted_or_left_chat_state(cid, cx);
                    self.show_non_chat_toast(tr_str(lang, "对话已移除", "Chat removed"), 2200, cx);
                    if let Some(fence) = fence {
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let _ = fence
                                .client
                                .leave_or_delete_chat_with_token(
                                    &fence.token,
                                    fence.client_epoch,
                                    cid as i64,
                                )
                                .await;
                            let _ = weak.update(app, |s, cx| {
                                if fence.is_valid(s) {
                                    s.refresh_chats(cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::SetLocalPasscode(pin_opt) => {
                let enabled = pin_opt.as_ref().is_some_and(|s| !s.trim().is_empty());
                if !enabled {
                    self.overlays.is_passcode_locked = false;
                    self.overlays.passcode_unlock_input.clear();
                    self.overlays.passcode_unlock_error = None;
                }
                let mut next_hash: Option<String> = None;
                let mut next_auto_lock: u64 = 3600;
                self.settings_router.update(cx, |sr, scx| {
                    let lp = sr.ensure_local_passcode(scx);
                    lp.update(scx, |lp, lp_cx| {
                        if let Some(pin) = pin_opt {
                            let _ = lp.set_passcode(&pin);
                        } else {
                            lp.has_passcode = false;
                            lp.passcode_hash = None;
                            lp.is_locked = false;
                        }
                        lp.pending_prefs_sync = false;
                        next_hash = lp.passcode_hash.clone();
                        next_auto_lock = lp.auto_lock.as_seconds();
                        lp_cx.notify();
                    });
                });
                self.update_preferences(cx, |p| {
                    p.local_passcode_hash = next_hash;
                    p.auto_lock_seconds = next_auto_lock;
                });
                self.settings_router.update(cx, |sr, scx| {
                    let sp = sr.ensure_privacy(scx);
                    sp.update(scx, |sp, sp_cx| {
                        sp.set_passcode_enabled(enabled);
                        sp_cx.notify();
                    });
                });
                self.push_user_settings_to_backend(cx);
                let lang = self.active_lang_id();
                self.show_non_chat_toast(
                    if enabled {
                        tr_str(lang, "本地锁定密码已启用", "Local passcode enabled")
                    } else {
                        tr_str(lang, "本地锁定密码已关闭", "Local passcode disabled")
                    },
                    2200,
                    cx,
                );
            }
            ModalActionOutcome::AddProxy(proxy_rec) => {
                let Some(fence) = modal_auth_fence(self) else {
                    return;
                };
                if let Err(err) = ClientProxyConfig::validate_record(&proxy_rec) {
                    self.show_non_chat_toast(format!("Proxy error: {err}"), 2600, cx);
                    cx.notify();
                    return;
                }
                let prev_ui_proxy = snapshot_settings_advanced_proxy(self, cx)
                    .unwrap_or_else(|| active_client_proxy_snapshot(&self.client));
                self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
                let expected_proxy_gen = self.proxy_op_generation;
                let (kind, host, port, enabled) = (
                    proxy_rec.kind.clone(),
                    proxy_rec.host.clone(),
                    proxy_rec.port,
                    proxy_rec.enabled,
                );
                if enabled {
                    self.settings_router.update(cx, |sr, scx| {
                        let sa = sr.ensure_advanced(scx);
                        sa.update(scx, |sa, sa_cx| {
                            sa.sync_proxy(&kind, &host, port, true);
                            sa_cx.notify();
                        });
                    });
                } else {
                    self.sync_settings_advanced_to_active_proxy(cx);
                }
                let proxy_cfg = ClientProxyConfig::from_record(&proxy_rec);
                let c = fence.client.clone();
                let lang_str = self.active_lang_id().to_string();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !proxy_op_preflight(&fence, expected_proxy_gen, &weak, app).await {
                        return;
                    }
                    let mut saved_rec = proxy_rec;
                    if let Some(ref cfg) = proxy_cfg {
                        if let Ok(latency_ms) = c.http_client.probe_proxy(cfg).await {
                            saved_rec.ping_ms = latency_ms;
                        }
                    }
                    if !proxy_op_preflight(&fence, expected_proxy_gen, &weak, app).await {
                        return;
                    }
                    let upsert_res = c
                        .upsert_proxy_for_session(
                            fence.token.as_deref(),
                            fence.client_epoch,
                            saved_rec,
                        )
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if !proxy_op_matches(&fence, expected_proxy_gen, s) {
                            return;
                        }
                        match upsert_res {
                            Ok(()) => {
                                if enabled {
                                    s.settings_router.update(cx, |sr, scx| {
                                        let sa = sr.ensure_advanced(scx);
                                        sa.update(scx, |sa, sa_cx| {
                                            sa.sync_proxy(&kind, &host, port, true);
                                            sa_cx.notify();
                                        });
                                    });
                                    if let Some(ref cfg) = proxy_cfg {
                                        sync_magpie_app_proxy_override(Some(cfg));
                                        s.refresh_local_fabushi_http_clients();
                                        s.window_runtime.set_connection_status(
                                            BannerConnectionStatus::Connecting,
                                            Some(cfg.display_endpoint()),
                                        );
                                        if s.is_authenticated {
                                            s.client.disconnect_ws();
                                            s.client.connect_ws();
                                        }
                                    }
                                } else {
                                    s.sync_settings_advanced_to_active_proxy(cx);
                                }
                                s.show_non_chat_toast(
                                    tr_str(&lang_str, "代理节点已保存", "Proxy saved"),
                                    2200,
                                    cx,
                                );
                            }
                            Err(err) => {
                                if enabled {
                                    restore_settings_advanced_proxy(s, prev_ui_proxy, cx);
                                }
                                s.show_non_chat_toast(format!("Proxy error: {err}"), 2600, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            ModalActionOutcome::SelectProxy { proxy_id } => {
                let Some(fence) = modal_auth_fence(self) else {
                    return;
                };
                let selected_rec = if proxy_id == 0 {
                    None
                } else {
                    self.modal_container
                        .read(cx)
                        .dialog
                        .proxies
                        .iter()
                        .find(|p| p.id == proxy_id)
                        .cloned()
                };
                let (prev_ui_proxy, expected_proxy_gen) = if proxy_id == 0 {
                    let prev = snapshot_settings_advanced_proxy(self, cx)
                        .unwrap_or_else(|| active_client_proxy_snapshot(&self.client));
                    self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
                    let proxy_gen = self.proxy_op_generation;
                    self.settings_router.update(cx, |sr, scx| {
                        let sa = sr.ensure_advanced(scx);
                        sa.update(scx, |sa, sa_cx| {
                            sa.sync_proxy("Direct", "", 1080, false);
                            sa_cx.notify();
                        });
                    });
                    (Some(prev), proxy_gen)
                } else if let Some(mut rec) = selected_rec.clone() {
                    rec.enabled = true;
                    if let Err(err) = ClientProxyConfig::validate_record(&rec) {
                        self.show_non_chat_toast(format!("Proxy error: {err}"), 2600, cx);
                        cx.notify();
                        return;
                    }
                    let prev = snapshot_settings_advanced_proxy(self, cx)
                        .unwrap_or_else(|| active_client_proxy_snapshot(&self.client));
                    self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
                    let proxy_gen = self.proxy_op_generation;
                    self.settings_router.update(cx, |sr, scx| {
                        let sa = sr.ensure_advanced(scx);
                        sa.update(scx, |sa, sa_cx| {
                            sa.sync_proxy(&rec.kind, &rec.host, rec.port, true);
                            sa_cx.notify();
                        });
                    });
                    (Some(prev), proxy_gen)
                } else {
                    let prev = active_client_proxy_snapshot(&self.client);
                    self.proxy_op_generation = self.proxy_op_generation.wrapping_add(1);
                    restore_settings_advanced_proxy(self, prev.clone(), cx);
                    (Some(prev), self.proxy_op_generation)
                };
                let c = fence.client.clone();
                let lang_str = self.active_lang_id().to_string();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    enum SelectProxyOutcome {
                        Ok,
                        Err(String),
                        NotFound,
                    }

                    if !proxy_op_preflight(&fence, expected_proxy_gen, &weak, app).await {
                        return;
                    }
                    let mut activated_cfg: Option<ClientProxyConfig> = None;
                    let mut uncached_applied_rec: Option<
                        gpui_telegram_client::ProxyEndpointRecord,
                    > = None;
                    let mut outcome = SelectProxyOutcome::Ok;

                    if proxy_id == 0 {
                        match c
                            .list_proxies_for_session(fence.token.as_deref(), fence.client_epoch)
                            .await
                        {
                            Ok(existing) => {
                                for mut item in existing {
                                    if item.enabled {
                                        if !proxy_op_preflight(
                                            &fence,
                                            expected_proxy_gen,
                                            &weak,
                                            app,
                                        )
                                        .await
                                        {
                                            return;
                                        }
                                        item.enabled = false;
                                        if let Err(err) = c
                                            .upsert_proxy_for_session(
                                                fence.token.as_deref(),
                                                fence.client_epoch,
                                                item,
                                            )
                                            .await
                                        {
                                            outcome = SelectProxyOutcome::Err(err.to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                outcome = SelectProxyOutcome::Err(err.to_string());
                            }
                        }
                        if matches!(outcome, SelectProxyOutcome::Ok) {
                            if !proxy_op_preflight(&fence, expected_proxy_gen, &weak, app).await {
                                return;
                            }
                            if let Err(err) = c.apply_proxy(None) {
                                outcome = SelectProxyOutcome::Err(err.to_string());
                            }
                        }
                    } else if let Some(mut rec) = selected_rec {
                        rec.enabled = true;
                        let cfg_opt = ClientProxyConfig::from_record(&rec);
                        if let Some(ref cfg) = cfg_opt {
                            if let Ok(latency_ms) = c.http_client.probe_proxy(cfg).await {
                                rec.ping_ms = latency_ms;
                            }
                        }
                        if !proxy_op_preflight(&fence, expected_proxy_gen, &weak, app).await {
                            return;
                        }
                        match c
                            .upsert_proxy_for_session(
                                fence.token.as_deref(),
                                fence.client_epoch,
                                rec,
                            )
                            .await
                        {
                            Ok(()) => {
                                activated_cfg = cfg_opt;
                            }
                            Err(err) => {
                                outcome = SelectProxyOutcome::Err(err.to_string());
                            }
                        }
                    } else {
                        match c
                            .list_proxies_for_session(fence.token.as_deref(), fence.client_epoch)
                            .await
                        {
                            Ok(existing) => {
                                if !proxy_op_preflight(&fence, expected_proxy_gen, &weak, app).await
                                {
                                    return;
                                }
                                if let Some(mut rec) =
                                    existing.into_iter().find(|p| p.id == proxy_id)
                                {
                                    rec.enabled = true;
                                    if let Err(err) = ClientProxyConfig::validate_record(&rec) {
                                        outcome = SelectProxyOutcome::Err(err.to_string());
                                    } else {
                                        let applied_cfg = ClientProxyConfig::from_record(&rec);
                                        if let Some(ref cfg) = applied_cfg {
                                            if let Ok(latency_ms) =
                                                c.http_client.probe_proxy(cfg).await
                                            {
                                                rec.ping_ms = latency_ms;
                                            }
                                        }
                                        if !proxy_op_preflight(
                                            &fence,
                                            expected_proxy_gen,
                                            &weak,
                                            app,
                                        )
                                        .await
                                        {
                                            return;
                                        }
                                        match c
                                            .upsert_proxy_for_session(
                                                fence.token.as_deref(),
                                                fence.client_epoch,
                                                rec.clone(),
                                            )
                                            .await
                                        {
                                            Ok(()) => {
                                                activated_cfg = applied_cfg;
                                                uncached_applied_rec = Some(rec);
                                            }
                                            Err(err) => {
                                                outcome = SelectProxyOutcome::Err(err.to_string());
                                            }
                                        }
                                    }
                                } else {
                                    outcome = SelectProxyOutcome::NotFound;
                                }
                            }
                            Err(err) => {
                                outcome = SelectProxyOutcome::Err(err.to_string());
                            }
                        }
                    }
                    let _ = weak.update(app, |s, cx| {
                        if !proxy_op_matches(&fence, expected_proxy_gen, s) {
                            return;
                        }
                        match outcome {
                            SelectProxyOutcome::Err(err) => {
                                if let Some(prev) = prev_ui_proxy {
                                    restore_settings_advanced_proxy(s, prev, cx);
                                }
                                s.show_non_chat_toast(format!("Proxy error: {err}"), 2600, cx);
                            }
                            SelectProxyOutcome::NotFound => {
                                if let Some(prev) = prev_ui_proxy {
                                    restore_settings_advanced_proxy(s, prev, cx);
                                }
                                s.show_non_chat_toast(
                                    tr_str(
                                        &lang_str,
                                        "未找到所选代理节点",
                                        "Selected proxy not found",
                                    ),
                                    2600,
                                    cx,
                                );
                            }
                            SelectProxyOutcome::Ok => {
                                if proxy_id == 0 {
                                    sync_magpie_app_proxy_override(None);
                                    s.refresh_local_fabushi_http_clients();
                                    s.settings_router.update(cx, |sr, scx| {
                                        let sa = sr.ensure_advanced(scx);
                                        sa.update(scx, |sa, sa_cx| {
                                            sa.sync_proxy("Direct", "", 1080, false);
                                            sa_cx.notify();
                                        });
                                    });
                                    s.window_runtime.set_connection_status(
                                        BannerConnectionStatus::Connecting,
                                        None,
                                    );
                                    if s.is_authenticated {
                                        s.client.disconnect_ws();
                                        s.client.connect_ws();
                                    }
                                } else {
                                    if let Some(ref cfg) = activated_cfg {
                                        sync_magpie_app_proxy_override(Some(cfg));
                                        s.refresh_local_fabushi_http_clients();
                                        s.window_runtime.set_connection_status(
                                            BannerConnectionStatus::Connecting,
                                            Some(cfg.display_endpoint()),
                                        );
                                        if s.is_authenticated {
                                            s.client.disconnect_ws();
                                            s.client.connect_ws();
                                        }
                                    }
                                    if let Some(ref rec) = uncached_applied_rec {
                                        s.settings_router.update(cx, |sr, scx| {
                                            let sa = sr.ensure_advanced(scx);
                                            sa.update(scx, |sa, sa_cx| {
                                                sa.sync_proxy(&rec.kind, &rec.host, rec.port, true);
                                                sa_cx.notify();
                                            });
                                        });
                                    }
                                }
                                let msg = if proxy_id == 0 {
                                    tr_str(
                                        &lang_str,
                                        "已切换为直连模式",
                                        "Switched to Direct connection",
                                    )
                                } else {
                                    tr_str(
                                        &lang_str,
                                        "已启用所选代理服务器",
                                        "Proxy server enabled",
                                    )
                                };
                                s.show_non_chat_toast(msg, 2200, cx);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            ModalActionOutcome::SavePrivacyRule { category, rule } => {
                self.apply_privacy_rule_update(&category, rule, cx);
            }
            ModalActionOutcome::CheckForUpdates => {
                self.modal_container.update(cx, |m, mcx| {
                    m.hide_all();
                    mcx.notify();
                });
                self.trigger_update_check(true, cx);
            }
            ModalActionOutcome::SendEditedMedia {
                is_video,
                aspect_label,
                rotation_deg,
                has_spoiler,
                uncompressed_file,
                caption,
            } => {
                if active_chat.is_some_and(|chat_id| {
                    self.block_if_e2ee_plaintext_unsupported(
                        chat_id,
                        "端到端加密聊天暂不支持编辑并发送未加密媒体",
                        "Unencrypted edited media sending is disabled in E2EE chats",
                        cx,
                    )
                }) {
                    self.overlays.pending_media_editor_source = None;
                    cx.notify();
                    return;
                }
                let source = self
                    .overlays
                    .pending_media_editor_source
                    .take()
                    .or_else(|| {
                        self.composer
                            .read(cx)
                            .editor
                            .attachments
                            .first()
                            .map(|p| (p.display().to_string(), is_video, None))
                    });
                let Some((src_url_or_id, src_is_video, _orig_cap)) = source else {
                    self.show_non_chat_toast(
                        tr_str(
                            self.active_lang_id(),
                            "未找到待编辑的媒体源",
                            "No source media to edit",
                        ),
                        2200,
                        cx,
                    );
                    cx.notify();
                    return;
                };
                let (Some(chat_id), Some(fence)) = (active_chat, self.capture_client_fence())
                else {
                    cx.notify();
                    return;
                };
                let final_is_video = is_video || src_is_video;
                let clean_caption = {
                    let t = caption.trim();
                    (!t.is_empty()).then(|| t.to_string())
                };
                let local_bot_target = if self.can_run_local_fabushi_turn(cx)
                    || self.is_local_fabushi_bootstrap_pending(cx)
                {
                    self.resolve_fabushi_bot_target(chat_id, cx)
                } else {
                    None
                };
                let run_local_group = local_bot_target.is_none()
                    && self.is_group_chat_by_id(chat_id, cx)
                    && self.should_run_local_group_orchestration(chat_id, cx);
                let skip_server_bot_reply = self.should_skip_server_bot_reply(chat_id, cx)
                    || local_bot_target.is_some()
                    || run_local_group;
                let caption_for_bot = clean_caption.clone();
                let target_thread_id = self.resolve_or_materialize_target_side_chat(
                    chat_id,
                    clean_caption.as_deref(),
                    cx,
                );
                let is_local_only_side_chat =
                    target_thread_id.is_some() && local_bot_target.is_some();
                let client_nonce = self.client.next_client_nonce();
                if let Some(ref tid) = target_thread_id {
                    if !is_local_only_side_chat {
                        self.session_sync
                            .pending_side_chat_nonces
                            .insert(client_nonce, (chat_id, tid.clone()));
                    }
                }
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let upload_fence = fence.clone();
                    let prepared = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            let local_candidate =
                                crate::views::stage::rich_meta::lookup_local_media_path(
                                    &src_url_or_id,
                                )
                                .or_else(|| {
                                    let p = std::path::PathBuf::from(&src_url_or_id);
                                    p.is_file().then_some(p)
                                })
                                .or_else(|| upload_fence.client.local_media_path(&src_url_or_id));

                            let raw_bytes = if let Some(ref p) = local_candidate {
                                tokio::fs::read(p).await.ok()?
                            } else {
                                upload_fence
                                    .client
                                    .download_media_range_with_token(
                                        &upload_fence.token,
                                        upload_fence.client_epoch,
                                        &src_url_or_id,
                                        0,
                                        None,
                                    )
                                    .await
                                    .ok()
                                    .map(|(_, b, _)| b)?
                            };

                            let (out_bytes, mime, filename, out_w, out_h) = if !final_is_video {
                                let mut img = image::load_from_memory(&raw_bytes).ok()?;
                                img = match rotation_deg % 360 {
                                    90 => img.rotate90(),
                                    180 => img.rotate180(),
                                    270 => img.rotate270(),
                                    _ => img,
                                };
                                let (w, h) = (img.width(), img.height());
                                if let Some((rw, rh)) = match aspect_label.trim() {
                                    "16:9" => Some((16u32, 9u32)),
                                    "4:3" => Some((4u32, 3u32)),
                                    "1:1" => Some((1u32, 1u32)),
                                    "9:16" => Some((9u32, 16u32)),
                                    _ => None,
                                } {
                                    let target_w =
                                        w.min((h as u64 * rw as u64 / rh as u64) as u32).max(1);
                                    let target_h =
                                        h.min((w as u64 * rh as u64 / rw as u64) as u32).max(1);
                                    let cx0 = (w.saturating_sub(target_w)) / 2;
                                    let cy0 = (h.saturating_sub(target_h)) / 2;
                                    img = img.crop_imm(cx0, cy0, target_w, target_h);
                                }
                                let (fw, fh) = (img.width(), img.height());
                                let mut encoded = Vec::new();
                                if uncompressed_file {
                                    img.write_to(
                                        &mut std::io::Cursor::new(&mut encoded),
                                        image::ImageFormat::Png,
                                    )
                                    .ok()?;
                                    (encoded, "image/png", "edited_media.png".to_string(), fw, fh)
                                } else {
                                    let mut enc =
                                        image::codecs::jpeg::JpegEncoder::new_with_quality(
                                            &mut encoded,
                                            85,
                                        );
                                    enc.encode_image(&img.to_rgb8()).ok()?;
                                    (
                                        encoded,
                                        "image/jpeg",
                                        "edited_media.jpg".to_string(),
                                        fw,
                                        fh,
                                    )
                                }
                            } else {
                                (raw_bytes, "video/mp4", "edited_video.mp4".to_string(), 0, 0)
                            };

                            let out_len = out_bytes.len() as u64;
                            let vision_image = if !final_is_video
                                && !out_bytes.is_empty()
                                && out_bytes.len() <= 6 * 1024 * 1024
                                && skip_server_bot_reply
                            {
                                use base64::Engine as _;
                                Some(gpui_telegram_agent::hermes::HermesImageAttachment {
                                    mime_type: mime.to_string(),
                                    data_base64: base64::engine::general_purpose::STANDARD
                                        .encode(&out_bytes),
                                    filename: Some(filename.clone()),
                                })
                            } else {
                                None
                            };
                            let kind: &'static str = if final_is_video {
                                "video"
                            } else if uncompressed_file {
                                "document"
                            } else {
                                "photo"
                            };

                            if is_local_only_side_chat {
                                let local_file_id =
                                    format!("sidechat-edited-{chat_id}-{client_nonce}");
                                let stored_path = upload_fence
                                    .client
                                    .local_store
                                    .put_media_cas(&local_file_id, &out_bytes, Some(mime))
                                    .ok()
                                    .flatten()
                                    .unwrap_or_else(|| {
                                        let temp_dir =
                                            std::env::temp_dir().join("fabushi_media_cache");
                                        let _ = std::fs::create_dir_all(&temp_dir);
                                        let temp_path = temp_dir.join(format!(
                                            "edited_{}_{}",
                                            uuid::Uuid::new_v4().simple(),
                                            filename
                                        ));
                                        let _ = std::fs::write(&temp_path, &out_bytes);
                                        temp_path
                                    });
                                crate::views::stage::rich_meta::register_local_media_path(
                                    &local_file_id,
                                    stored_path.clone(),
                                );
                                let local_stage_content = if final_is_video {
                                    crate::views::stage::cards::MessageContent::Media {
                                        media_type:
                                            crate::views::stage::cards::models::MediaType::Video,
                                        url: stored_path.display().to_string(),
                                        width: if out_w > 0 { out_w } else { 640 },
                                        height: if out_h > 0 { out_h } else { 480 },
                                        duration_secs: None,
                                        file_size_bytes: out_len,
                                        caption: clean_caption.clone(),
                                        is_streaming: false,
                                    }
                                } else if uncompressed_file {
                                    crate::views::stage::cards::MessageContent::Document {
                                        file_id: local_file_id.clone(),
                                        file_name: filename.clone(),
                                        mime_type: mime.to_string(),
                                        size_bytes: out_len,
                                        caption: clean_caption.clone(),
                                    }
                                } else {
                                    crate::views::stage::cards::MessageContent::Media {
                                        media_type:
                                            crate::views::stage::cards::models::MediaType::Photo,
                                        url: stored_path.display().to_string(),
                                        width: if out_w > 0 { out_w } else { 640 },
                                        height: if out_h > 0 { out_h } else { 480 },
                                        duration_secs: None,
                                        file_size_bytes: out_len,
                                        caption: clean_caption.clone(),
                                        is_streaming: false,
                                    }
                                };
                                let att = super::shell_bot_browser::LocalTurnAttachment {
                                    local_path: stored_path,
                                    file_name: filename,
                                    mime_type: mime.to_string(),
                                    size_bytes: out_len,
                                    kind,
                                    file_id: Some(local_file_id),
                                    duration_secs: None,
                                    transcript: None,
                                };
                                return Some((att, vision_image, 0u64, Some(local_stage_content)));
                            }

                            let temp_dir = std::env::temp_dir().join("fabushi_media_cache");
                            let _ = std::fs::create_dir_all(&temp_dir);
                            let temp_path = temp_dir.join(format!(
                                "edited_{}_{}",
                                uuid::Uuid::new_v4().simple(),
                                filename
                            ));
                            let _ = tokio::fs::write(&temp_path, &out_bytes).await;

                            let up = if out_bytes.len() > 512 * 1024 {
                                let tid = format!("up_{}", uuid::Uuid::new_v4().simple());
                                upload_fence
                                    .client
                                    .upload_file_resumable(
                                        &temp_path,
                                        mime,
                                        Some(chat_id as i64),
                                        Some(&tid),
                                    )
                                    .await
                                    .ok()?
                            } else {
                                upload_fence
                                    .client
                                    .upload_media_with_token(
                                        &upload_fence.token,
                                        upload_fence.client_epoch,
                                        &filename,
                                        mime,
                                        out_bytes,
                                    )
                                    .await
                                    .ok()?
                            };
                            crate::views::stage::rich_meta::register_local_media_path(
                                &up.file_id,
                                temp_path.clone(),
                            );

                            let content = if final_is_video {
                                gpui_telegram_proto::message::MessageContent::Video {
                                    file_id: up.file_id.clone(),
                                    duration: up.duration_seconds.unwrap_or(0),
                                    width: up.width.unwrap_or(out_w),
                                    height: up.height.unwrap_or(out_h),
                                    caption: clean_caption.clone(),
                                }
                            } else if uncompressed_file {
                                gpui_telegram_proto::message::MessageContent::Document {
                                    file_id: up.file_id.clone(),
                                    file_name: filename.clone(),
                                    mime_type: mime.to_string(),
                                    size_bytes: up.size_bytes.max(out_len),
                                    caption: clean_caption.clone(),
                                }
                            } else {
                                gpui_telegram_proto::message::MessageContent::Photo {
                                    file_id: up.file_id.clone(),
                                    caption: clean_caption.clone(),
                                    width: up.width.filter(|&v| v > 0).unwrap_or(out_w),
                                    height: up.height.filter(|&v| v > 0).unwrap_or(out_h),
                                }
                            };
                            let mut req = RichSendMessageRequest {
                                chat_id: chat_id as i64,
                                text: clean_caption,
                                content: Some(content),
                                client_nonce: Some(client_nonce),
                                skip_server_bot_reply,
                                ..Default::default()
                            };
                            req.media_spoiler = has_spoiler;
                            let send_resp = upload_fence
                                .client
                                .send_message_durable_with_token(
                                    &upload_fence.token,
                                    upload_fence.client_epoch,
                                    req,
                                )
                                .await
                                .ok()?;
                            let sent_server_id = u64::try_from(send_resp.message_id).unwrap_or(0);
                            let att = super::shell_bot_browser::LocalTurnAttachment {
                                local_path: temp_path,
                                file_name: filename,
                                mime_type: mime.to_string(),
                                size_bytes: up.size_bytes.max(out_len),
                                kind,
                                file_id: Some(up.file_id),
                                duration_secs: up.duration_seconds,
                                transcript: None,
                            };
                            Some((att, vision_image, sent_server_id, None))
                        })
                        .await
                        .ok()
                        .flatten();

                    let _ = weak.update(app, |s, cx| {
                        if !fence.is_valid(s) {
                            return;
                        }
                        s.session_sync
                            .pending_side_chat_nonces
                            .remove(&client_nonce);
                        let Some((att, vision_image, sent_server_id, local_stage_content)) =
                            prepared
                        else {
                            return;
                        };
                        if let Some(ref tid) = target_thread_id {
                            if let Some(local_content) = local_stage_content {
                                let my_user_id = s.session_sync.user_id.unwrap_or(1);
                                let my_name = s
                                    .session_sync
                                    .username
                                    .clone()
                                    .unwrap_or_else(|| "Me".to_string());
                                let now_ms = chrono::Utc::now().timestamp_millis();
                                let now_ts =
                                    crate::views::app_shell::shell_truth::format_authoritative_timestamp(
                                        Some(now_ms),
                                    );
                                let mut rich_meta =
                                    crate::views::stage::rich_meta::MessageRichMeta::default();
                                rich_meta.timestamp_unix = now_ms / 1000;
                                rich_meta.is_spoiler_media = has_spoiler;
                                let model = crate::views::stage::cards::MessageItemModel {
                                    id: client_nonce,
                                    sender_id: my_user_id,
                                    sender_name: my_name.clone(),
                                    avatar_initials:
                                        crate::views::app_shell::shell_truth::derive_initials(
                                            &my_name,
                                        ),
                                    avatar_color: crate::views::app_shell::peer_avatar_color(
                                        my_user_id,
                                    ),
                                    direction:
                                        crate::views::stage::cards::MessageDirection::Outgoing,
                                    timestamp: now_ts,
                                    delivery_status:
                                        crate::views::stage::cards::DeliveryStatus::Sent,
                                    reply_to: None,
                                    reactions: Vec::new(),
                                    content: local_content,
                                    bot_keyboard: None,
                                    is_pinned: false,
                                };
                                s.append_and_persist_side_chat_message(
                                    chat_id,
                                    tid,
                                    model,
                                    Some(rich_meta),
                                    cx,
                                );
                            } else {
                                if sent_server_id > 0 {
                                    s.stage.update(cx, |st, _| {
                                        st.side_chat_server_msg_owners
                                            .insert((chat_id, sent_server_id), tid.clone());
                                    });
                                }
                                s.persist_side_chat_messages_for_thread(chat_id, tid, cx);
                            }
                        } else if s.stage.read(cx).active_chat_id == Some(chat_id) {
                            s.load_historical_messages(chat_id, cx);
                        }
                        let is_zh = s.active_lang_id().starts_with("zh");
                        let bot_attachments = vec![att];
                        let vision_images = vision_image.into_iter().collect::<Vec<_>>();
                        if let Some(target) = local_bot_target {
                            let prompt = caption_for_bot.unwrap_or_else(|| {
                                super::shell_bot_browser::default_attachment_prompt(
                                    &bot_attachments,
                                    is_zh,
                                )
                            });
                            s.spawn_local_fabushi_turn_or_wait_bootstrap_in_thread(
                                chat_id,
                                target_thread_id,
                                target,
                                None,
                                prompt,
                                vision_images,
                                bot_attachments,
                                cx,
                            );
                        } else if run_local_group {
                            let prompt = caption_for_bot.unwrap_or_else(|| {
                                super::shell_bot_browser::default_attachment_prompt(
                                    &bot_attachments,
                                    is_zh,
                                )
                            });
                            s.dispatch_local_group_turn_with_attachments(
                                chat_id,
                                None,
                                None,
                                prompt,
                                vision_images,
                                bot_attachments,
                                cx,
                            );
                        }
                    });
                })
                .detach();
            }
            ModalActionOutcome::SubmitReport {
                message_ids,
                reason,
                comment,
            } => {
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    let req = gpui_telegram_client::net::SubmitReportRequest {
                        target_type: "message".to_string(),
                        chat_id: Some(cid as i64),
                        message_id: message_ids.first().map(|&id| id as i64),
                        user_id: None,
                        story_id: None,
                        reason: format!("{reason:?}"),
                        comment: (!comment.trim().is_empty()).then_some(comment),
                    };
                    let lang = self.active_lang_id().to_string();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client.clone();
                        let tok = fence.token.clone();
                        let res = fence
                            .client
                            .runtime()
                            .spawn(async move { c.http_client.submit_report(&tok, &req).await })
                            .await
                            .ok()
                            .and_then(Result::ok);
                        let _ = weak.update(app, |s, cx| {
                            if fence.is_valid(s) {
                                let msg = if res.is_some() {
                                    tr_str(&lang, "举报已提交", "Report submitted")
                                } else {
                                    tr_str(&lang, "举报提交失败", "Failed to submit report")
                                };
                                s.show_toast(msg, 2200, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::ConfirmSendCredits {
                invoice_title,
                stars_amount,
            } => {
                if let (Some(pid), Some(fence)) = (
                    self.current_peer_user_id(cx).filter(|&id| id > 0),
                    self.capture_client_fence(),
                ) {
                    let req = StarGiftRequest {
                        to_user_id: pid,
                        chat_id: active_chat.map(|v| v as i64),
                        amount_stars: stars_amount as i64,
                        gift_id: None,
                        message: Some(invoice_title.clone()),
                    };
                    let title_for_toast = invoice_title.clone();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let res = fence
                            .client
                            .wallet_gift_stars_with_token(&fence.token, fence.client_epoch, &req)
                            .await;
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            let lang = s.active_lang_id();
                            match res {
                                Ok(_) => {
                                    s.show_toast(
                                        format!(
                                            "{}: {} ({} ★)",
                                            tr_str(lang, "已确认支付", "Payment confirmed"),
                                            title_for_toast,
                                            stars_amount
                                        ),
                                        2400,
                                        cx,
                                    );
                                    s.refresh_wallet(cx);
                                }
                                Err(err) => {
                                    s.show_toast(
                                        format!(
                                            "{}: {}",
                                            tr_str(lang, "支付失败", "Payment failed"),
                                            err
                                        ),
                                        2800,
                                        cx,
                                    );
                                }
                            }
                        });
                    })
                    .detach();
                } else {
                    let lang = self.active_lang_id();
                    self.show_toast(
                        tr_str(
                            lang,
                            "未找到支付接收方",
                            "Unable to resolve payment recipient",
                        ),
                        2400,
                        cx,
                    );
                }
            }
            ModalActionOutcome::SendStoryReply { peer_name, text } => {
                let trimmed = text.trim().to_string();
                if !trimmed.is_empty() {
                    let active_story_id = self
                        .modal_container
                        .read(cx)
                        .dialog
                        .stories
                        .get(
                            self.modal_container.read(cx).dialog.story_slide_idx.min(
                                self.modal_container
                                    .read(cx)
                                    .dialog
                                    .stories
                                    .len()
                                    .saturating_sub(1),
                            ),
                        )
                        .map(|s| s.story_id.clone());
                    if let Some(story_id) = active_story_id {
                        self.spawn_authed_shell_fut(
                            cx,
                            move |f| async move {
                                f.client
                                    .reply_to_story_with_token(
                                        &f.token,
                                        f.client_epoch,
                                        &story_id,
                                        &trimmed,
                                    )
                                    .await
                            },
                            |s, res, cx| match res {
                                Ok(_) => {
                                    let lang = s.active_lang_id();
                                    s.show_non_chat_toast(
                                        tr_str(lang, "已回复动态", "Story reply sent"),
                                        2000,
                                        cx,
                                    );
                                    s.refresh_chats(cx);
                                }
                                Err(err) => {
                                    s.show_non_chat_toast(
                                        format!("Story reply failed: {}", err),
                                        2600,
                                        cx,
                                    );
                                }
                            },
                        );
                    } else {
                        self.append_non_composer_outgoing_text(
                            format!("[Story · {peer_name}] {trimmed}"),
                            cx,
                        );
                    }
                }
            }
            ModalActionOutcome::CreatePollExtendedSubmitted {
                question,
                options,
                allows_multiple_answers,
                is_anonymous,
                correct_option_id,
                solution,
                close_period,
                hide_results_until_close,
                revoting_disabled,
                shuffle_options,
                poll_type,
            } => {
                if let Some(chat_id) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        chat_id,
                        "端到端加密聊天暂不支持创建未加密投票",
                        "Unencrypted polls are disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let is_quiz =
                            matches!(poll_type, crate::views::stage::cards::PollType::Quiz);
                        let req = gpui_telegram_client::net::CreatePollExtendedRequest {
                            question,
                            options: options.into_iter().map(|o| o.text).collect(),
                            is_anonymous,
                            multiple_choice: allows_multiple_answers && !is_quiz,
                            is_quiz,
                            correct_option_id: if is_quiz {
                                correct_option_id.or(Some(0))
                            } else {
                                None
                            },
                            solution,
                            solution_entities: Vec::new(),
                            close_period,
                            close_date: close_period
                                .map(|s| chrono::Utc::now().timestamp() + i64::from(s)),
                            shuffle_options,
                            revoting_disabled,
                            open_answers: false,
                            allow_adding_options: false,
                            hide_results_until_close,
                            topic_id: self.active_topic_id_for_chat(chat_id),
                            client_nonce: Some(client.next_client_nonce()),
                        };
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let c = fence.client.clone();
                            let tok = fence.token.clone();
                            let res = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    c.http_client
                                        .create_poll_extended(&tok, chat_id as i64, &req)
                                        .await
                                })
                                .await
                                .ok()
                                .and_then(Result::ok);
                            let _ = weak.update(app, |s, cx| {
                                if !fence.is_valid(s) {
                                    return;
                                }
                                if let Some(created) = res {
                                    let msg_u64 = u64::try_from(created.message_id).unwrap_or(0);
                                    if msg_u64 > 0 {
                                        s.stage.update(cx, |st, scx| {
                                            let meta = st.message_meta.entry(msg_u64).or_default();
                                            crate::views::app_shell::shell_truth::apply_poll_card_meta(
                                                meta,
                                                &created.poll,
                                            );
                                            meta.poll_hide_results_until_close =
                                                hide_results_until_close;
                                            meta.poll_revoting_disabled = revoting_disabled;
                                            scx.notify();
                                        });
                                    }
                                }
                                if s.stage.read(cx).active_chat_id == Some(chat_id) {
                                    s.load_historical_messages(chat_id, cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::ForwardMessagesExtended {
                target_chat_id,
                message_ids,
                show_sender,
                drop_media_captions,
                silent,
                extra_caption,
            } => {
                if message_ids.is_empty() {
                    self.handle_modal_outcome(
                        ModalActionOutcome::ForwardToChat {
                            target_chat_id,
                            message_ids,
                            show_sender,
                            extra_caption,
                        },
                        cx,
                    );
                    return;
                }
                let from_chat_u64 = active_chat.unwrap_or(target_chat_id);
                if self.is_chat_no_forwards(from_chat_u64, cx) {
                    let lang = self.active_lang_id();
                    self.show_chat_toast(
                        from_chat_u64,
                        tr_str(
                            lang,
                            "此会话禁止转发内容",
                            "Forwarding is restricted in this chat",
                        ),
                        2600,
                        cx,
                    );
                    return;
                }
                if self.block_if_e2ee_plaintext_unsupported(
                    target_chat_id,
                    "端到端加密聊天暂不支持转发或分享未加密消息",
                    "Unencrypted forwarding and sharing into E2EE chats are disabled",
                    cx,
                ) {
                    return;
                }
                let Some(fence) = self.capture_client_fence() else {
                    return;
                };
                let from_chat = from_chat_u64 as i64;
                let fwd_req = gpui_telegram_client::net::ForwardMessagesRequest {
                    from_chat_id: from_chat,
                    to_chat_id: target_chat_id as i64,
                    message_ids: message_ids.iter().map(|&id| id as i64).collect(),
                    drop_author: !show_sender,
                    drop_captions: drop_media_captions,
                    silent,
                    topic_id: None,
                    scheduled_at_ms: None,
                };
                let comment = extra_caption.trim().to_string();
                let skip_server_bot_reply = self.should_skip_server_bot_reply(target_chat_id, cx);
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                    let c = fence.client.clone();
                    let tok = fence.token.clone();
                    let ep = fence.client_epoch;
                    let _ = fence
                        .client
                        .runtime()
                        .spawn(async move {
                            let _ = c.http_client.forward_messages(&tok, &fwd_req).await;
                            if !comment.is_empty() {
                                let (wire_text, ents) =
                                    crate::views::stage::entities::parse_composer_markup_to_entities(
                                        &comment,
                                    );
                                let req = RichSendMessageRequest {
                                    chat_id: target_chat_id as i64,
                                    text: Some(wire_text.clone()),
                                    content: Some(gpui_telegram_proto::message::MessageContent::Text {
                                        text: wire_text,
                                        entities: ents.clone(),
                                    }),
                                    entities: ents,
                                    silent,
                                    client_nonce: Some(c.next_client_nonce()),
                                    skip_server_bot_reply,
                                    ..Default::default()
                                };
                                let _ = c.send_message_durable_with_token(&tok, ep, req).await;
                            }
                        })
                        .await;
                    let _ = weak.update(app, |s, cx| {
                        if fence.is_valid(s) {
                            s.refresh_chats(cx);
                            if s.stage.read(cx).active_chat_id == Some(target_chat_id) {
                                s.load_historical_messages(target_chat_id, cx);
                            }
                        }
                    });
                })
                .detach();
            }
            ModalActionOutcome::RequestTranslateLanguage {
                original_text,
                target_lang_label: _,
                target_lang_code,
            } => {
                let iso_code =
                    crate::views::boxes::modal_render_media_bg::map_translation_lang_to_iso(
                        &target_lang_code,
                    )
                    .to_string();
                let msg_ctx = self.modal_container.read(cx).dialog.translate_message_ctx;
                let target_cid = msg_ctx
                    .and_then(|(c, _)| u64::try_from(c).ok())
                    .or(active_chat);
                if target_cid.is_some_and(|cid| {
                    self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持云端翻译",
                        "Cloud translation is disabled in E2EE chats",
                        cx,
                    )
                }) {
                    self.modal_container.update(cx, |m, mcx| {
                        m.dialog.translate_loading = false;
                        mcx.notify();
                    });
                    return;
                }
                if let Some(fence) = self.capture_client_fence() {
                    let req = gpui_telegram_client::net::TranslateMessageRequest {
                        text: Some(original_text),
                        chat_id: msg_ctx
                            .map(|(c, _)| c)
                            .or_else(|| active_chat.map(|c| c as i64)),
                        message_id: msg_ctx.map(|(_, m)| m),
                        target_lang: iso_code,
                        source_lang: None,
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client.clone();
                        let tok = fence.token.clone();
                        let res = fence
                            .client
                            .runtime()
                            .spawn(async move { c.http_client.translate_message(&tok, &req).await })
                            .await
                            .unwrap_or_else(|e| {
                                Err(gpui_telegram_client::HttpClientError::Api {
                                    status: 500,
                                    message: e.to_string(),
                                })
                            });
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            let lang_id = s.active_lang_id().to_string();
                            match res {
                                Ok(resp) => {
                                    let t_copy = resp.translated_text.clone();
                                    let prov = (!resp.provider.trim().is_empty())
                                        .then(|| resp.provider.clone());
                                    let resp_lang = resp.target_lang.clone();
                                    s.modal_container.update(cx, |m, mcx| {
                                        m.dialog.translate_loading = false;
                                        m.dialog.translate_error = None;
                                        m.dialog.translate_provider = prov;
                                        m.dialog.translated_text = Some(t_copy);
                                        m.dialog.validation_error = None;
                                        mcx.notify();
                                    });
                                    if let Some((_, mid_i64)) = msg_ctx {
                                        if let Ok(mid) = u64::try_from(mid_i64) {
                                            s.stage.update(cx, |st, scx| {
                                                let meta = st.message_meta.entry(mid).or_default();
                                                meta.translated_text = Some(resp.translated_text);
                                                meta.translated_lang = Some(resp_lang);
                                                meta.show_translation = true;
                                                scx.notify();
                                            });
                                        }
                                    }
                                }
                                Err(err) => {
                                    let err_msg = format!(
                                        "{}: {}",
                                        tr_str(
                                            &lang_id,
                                            "翻译服务暂不可用",
                                            "Translation unavailable"
                                        ),
                                        err
                                    );
                                    s.modal_container.update(cx, |m, mcx| {
                                        m.dialog.translate_loading = false;
                                        m.dialog.translated_text = None;
                                        m.dialog.translate_error = Some(err_msg.clone());
                                        m.dialog.validation_error = Some(err_msg);
                                        mcx.notify();
                                    });
                                }
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::ScheduleMessageSubmitted {
                text,
                scheduled_at_ms,
                send_when_online,
                repeat_period_seconds,
                silent,
                editing_scheduled_id,
            } => {
                if let Some(cid) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持未加密定时消息",
                        "Unencrypted scheduled messages are disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let (wire_text, ents) =
                            crate::views::stage::entities::parse_composer_markup_to_entities(&text);
                        let lang = self.active_lang_id().to_string();
                        let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let c = fence.client.clone();
                            let tok = fence.token.clone();
                            let updated_list = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    if let Some(sid) = editing_scheduled_id {
                                        let edit_req =
                                            gpui_telegram_client::net::EditScheduledMessageRequest {
                                                text: Some(wire_text.clone()),
                                                content: Some(
                                                    gpui_telegram_proto::message::MessageContent::Text {
                                                        text: wire_text,
                                                        entities: ents.clone(),
                                                    },
                                                ),
                                                entities: ents,
                                                scheduled_at_ms: Some(scheduled_at_ms),
                                                send_when_online: Some(send_when_online),
                                                schedule_repeat_period: repeat_period_seconds,
                                                silent: Some(silent),
                                            };
                                        let _ = c
                                            .http_client
                                            .edit_scheduled_message(&tok, cid as i64, sid, &edit_req)
                                            .await;
                                    } else {
                                        let send_req =
                                            gpui_telegram_client::net::ExtendedSendMessageRequest {
                                                chat_id: cid as i64,
                                                text: Some(wire_text.clone()),
                                                content: Some(
                                                    gpui_telegram_proto::message::MessageContent::Text {
                                                        text: wire_text,
                                                        entities: ents.clone(),
                                                    },
                                                ),
                                                entities: ents,
                                                silent,
                                                scheduled_at_ms: Some(scheduled_at_ms),
                                                send_when_online,
                                                schedule_repeat_period: repeat_period_seconds,
                                                client_nonce: Some(c.next_client_nonce()),
                                                skip_server_bot_reply,
                                                ..Default::default()
                                            };
                                        let _ = c
                                            .http_client
                                            .send_message_extended(&tok, &send_req)
                                            .await;
                                    }
                                    c.http_client
                                        .list_scheduled_messages(&tok, cid as i64)
                                        .await
                                        .ok()
                                })
                                .await
                                .ok()
                                .flatten();
                            let _ = weak.update(app, |s, cx| {
                                if !fence.is_valid(s) {
                                    return;
                                }
                                if let Some(items) = updated_list {
                                    s.stage.update(cx, |st, scx| {
                                        if st.active_chat_id == Some(cid) {
                                            st.scheduled_messages = items;
                                            scx.notify();
                                        }
                                    });
                                }
                                s.show_chat_toast(
                                    cid,
                                    tr_str(&lang, "已加入定时发送队列", "Message scheduled"),
                                    2200,
                                    cx,
                                );
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::SendLocationSubmitted {
                latitude,
                longitude,
                live_period_seconds,
                venue_title,
                venue_address,
            } => {
                if let Some(cid) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持发送未加密位置",
                        "Unencrypted location sharing is disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                        let (content, preview) = if let Some(period) = live_period_seconds {
                            let exp =
                                chrono::Utc::now().timestamp_millis() + i64::from(period) * 1000;
                            (
                                gpui_telegram_proto::message::MessageContent::LiveLocation(
                                    gpui_telegram_proto::message::LiveLocationItem {
                                        latitude,
                                        longitude,
                                        horizontal_accuracy: None,
                                        live_period_seconds: period,
                                        heading: None,
                                        proximity_alert_radius: None,
                                        expires_at_ms: Some(exp),
                                    },
                                ),
                                "📍 Live Location".to_string(),
                            )
                        } else if let Some(title) = venue_title {
                            let addr = venue_address.unwrap_or_default();
                            let p = format!("📍 {title}");
                            (
                                gpui_telegram_proto::message::MessageContent::Venue(
                                    gpui_telegram_proto::message::VenueItem {
                                        latitude,
                                        longitude,
                                        title,
                                        address: addr,
                                        foursquare_id: None,
                                        foursquare_type: None,
                                    },
                                ),
                                p,
                            )
                        } else {
                            (
                                gpui_telegram_proto::message::MessageContent::Location(
                                    gpui_telegram_proto::message::LocationItem {
                                        latitude,
                                        longitude,
                                        horizontal_accuracy: None,
                                    },
                                ),
                                format!("📍 {:.4}, {:.4}", latitude, longitude),
                            )
                        };
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let c = fence.client.clone();
                            let tok = fence.token.clone();
                            let ep = fence.client_epoch;
                            let _ = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    let req = RichSendMessageRequest {
                                        chat_id: cid as i64,
                                        text: Some(preview),
                                        content: Some(content),
                                        client_nonce: Some(c.next_client_nonce()),
                                        skip_server_bot_reply,
                                        ..Default::default()
                                    };
                                    let _ = c.send_message_durable_with_token(&tok, ep, req).await;
                                })
                                .await;
                            let _ = weak.update(app, |s, cx| {
                                if fence.is_valid(s)
                                    && s.stage.read(cx).active_chat_id == Some(cid)
                                {
                                    s.load_historical_messages(cid, cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::ShareContactSubmitted {
                phone_number,
                first_name,
                last_name,
                user_id,
            } => {
                if let Some(cid) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持分享未加密联系人",
                        "Unencrypted contact sharing is disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                        let preview = format!("👤 {first_name}");
                        let content = gpui_telegram_proto::message::MessageContent::Contact(
                            gpui_telegram_proto::message::ContactItem {
                                phone_number,
                                first_name,
                                last_name,
                                user_id,
                                vcard: None,
                            },
                        );
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let c = fence.client.clone();
                            let tok = fence.token.clone();
                            let ep = fence.client_epoch;
                            let _ = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    let req = RichSendMessageRequest {
                                        chat_id: cid as i64,
                                        text: Some(preview),
                                        content: Some(content),
                                        client_nonce: Some(c.next_client_nonce()),
                                        skip_server_bot_reply,
                                        ..Default::default()
                                    };
                                    let _ = c.send_message_durable_with_token(&tok, ep, req).await;
                                })
                                .await;
                            let _ = weak.update(app, |s, cx| {
                                if fence.is_valid(s)
                                    && s.stage.read(cx).active_chat_id == Some(cid)
                                {
                                    s.load_historical_messages(cid, cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::CreateTodoSubmitted { title, items } => {
                if let Some(cid) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持创建未加密任务清单",
                        "Unencrypted checklists are disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                        let todo_items: Vec<gpui_telegram_proto::cards::TodoItem> = items
                            .into_iter()
                            .enumerate()
                            .map(|(i, t)| {
                                gpui_telegram_proto::cards::TodoItem::new(
                                    format!("item_{}", i + 1),
                                    t,
                                )
                            })
                            .collect();
                        let todo = gpui_telegram_proto::cards::TodoCard::new(
                            format!("todo_{}", self.client.next_client_nonce()),
                            title.clone(),
                            todo_items,
                        );
                        let preview = format!("☑️ {title}");
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let c = fence.client.clone();
                            let tok = fence.token.clone();
                            let ep = fence.client_epoch;
                            let _ = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    let req = RichSendMessageRequest {
                                        chat_id: cid as i64,
                                        text: Some(preview),
                                        content: Some(
                                            gpui_telegram_proto::message::MessageContent::Todo(
                                                todo,
                                            ),
                                        ),
                                        client_nonce: Some(c.next_client_nonce()),
                                        skip_server_bot_reply,
                                        ..Default::default()
                                    };
                                    let _ = c.send_message_durable_with_token(&tok, ep, req).await;
                                })
                                .await;
                            let _ = weak.update(app, |s, cx| {
                                if fence.is_valid(s)
                                    && s.stage.read(cx).active_chat_id == Some(cid)
                                {
                                    s.load_historical_messages(cid, cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::AppendTodoItemSubmitted {
                msg_id,
                title,
                assignee,
            } => {
                if let Some(cid) = active_chat {
                    if self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持未加密任务清单操作",
                        "Unencrypted checklist actions are disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let input = gpui_telegram_client::net::NewTodoItemInput {
                            id: None,
                            title,
                            assignee,
                        };
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let c = fence.client.clone();
                            let tok = fence.token.clone();
                            let res = fence
                                .client
                                .runtime()
                                .spawn(async move {
                                    c.http_client
                                        .append_todo_items(&tok, cid as i64, msg_id as i64, &[input])
                                        .await
                                })
                                .await
                                .ok()
                                .and_then(Result::ok);
                            if let Some(updated) = res {
                                let _ = weak.update(app, |s, cx| {
                                    if fence.is_valid(s) {
                                        s.stage.update(cx, |st, scx| {
                                            if let Some(m) =
                                                st.messages.iter_mut().find(|m| m.id == msg_id)
                                            {
                                                m.content =
                                                    crate::views::stage::cards::MessageContent::Todo(
                                                        updated.todo.clone(),
                                                    );
                                                st.row_height_cache.mark_dirty();
                                            }
                                            scx.notify();
                                        });
                                    }
                                });
                            }
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::AddSavedTagSubmitted {
                msg_id,
                emoji,
                title,
            } => {
                if let (Some(cid), Some(fence)) = (active_chat, self.capture_client_fence()) {
                    let req = gpui_telegram_client::net::AddSavedTagRequest {
                        emoji,
                        custom_emoji_id: None,
                        title,
                        chat_id: Some(cid as i64),
                        message_id: Some(msg_id as i64),
                    };
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client.clone();
                        let tok = fence.token.clone();
                        let tags = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let _ = c.http_client.add_saved_tag(&tok, &req).await;
                                c.http_client.list_saved_tags(&tok).await.ok()
                            })
                            .await
                            .ok()
                            .flatten();
                        if let Some(tag_list) = tags {
                            let _ = weak.update(app, |s, cx| {
                                if fence.is_valid(s) {
                                    s.stage.update(cx, |st, scx| {
                                        st.saved_tags = tag_list;
                                        scx.notify();
                                    });
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
            ModalActionOutcome::CreateStickerSetSubmitted {
                short_name,
                title,
                emoji,
                file_id_or_path,
            } => {
                if let Some(fence) = self.capture_client_fence() {
                    let lang = self.active_lang_id().to_string();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client.clone();
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let refreshed = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let resolved_file_id = if !file_id_or_path.is_empty()
                                    && std::path::Path::new(&file_id_or_path).exists()
                                {
                                    if let Ok(bytes) = tokio::fs::read(&file_id_or_path).await {
                                        let fname = std::path::Path::new(&file_id_or_path)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("sticker.webp")
                                            .to_string();
                                        c.upload_media_with_token(
                                            &tok,
                                            ep,
                                            &fname,
                                            "image/webp",
                                            bytes,
                                        )
                                        .await
                                        .map(|u| u.file_id)
                                        .unwrap_or(file_id_or_path)
                                    } else {
                                        file_id_or_path
                                    }
                                } else if file_id_or_path.is_empty() {
                                    format!("sticker_{short_name}_1")
                                } else {
                                    file_id_or_path
                                };
                                let req = gpui_telegram_client::net::CreateStickerSetRequest {
                                    short_name,
                                    title,
                                    is_animated: false,
                                    is_video: false,
                                    stickers: vec![gpui_telegram_client::net::CreateStickerInput {
                                        emoji,
                                        file_id: resolved_file_id,
                                        mime_type: Some("image/webp".to_string()),
                                        width: Some(512),
                                        height: Some(512),
                                        is_animated: false,
                                        is_video: false,
                                    }],
                                };
                                let ok = c.http_client.create_sticker_set(&tok, &req).await.is_ok();
                                let sets = c.http_client.list_sticker_sets(&tok, None).await.ok();
                                (ok, sets)
                            })
                            .await
                            .ok();
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            if let Some((ok, sets_opt)) = refreshed {
                                if let Some(dtos) = sets_opt {
                                    s.composer.update(cx, |comp, ccx| {
                                        comp.stickers_list.hydrate_from_dtos(&dtos);
                                        ccx.notify();
                                    });
                                }
                                s.show_toast(
                                    if ok {
                                        tr_str(&lang, "贴纸包已创建", "Sticker pack created")
                                    } else {
                                        tr_str(
                                            &lang,
                                            "贴纸包创建失败",
                                            "Failed to create sticker pack",
                                        )
                                    },
                                    2200,
                                    cx,
                                );
                            }
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::UploadGifSubmitted {
                title,
                tags,
                file_id_or_path,
            } => {
                if let Some(fence) = self.capture_client_fence() {
                    let lang = self.active_lang_id().to_string();
                    cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                        if !fence.preflight_ui(&weak, app).await {
                            return;
                        }
                        let c = fence.client.clone();
                        let tok = fence.token.clone();
                        let ep = fence.client_epoch;
                        let refreshed = fence
                            .client
                            .runtime()
                            .spawn(async move {
                                let resolved_file_id =
                                    if std::path::Path::new(&file_id_or_path).exists() {
                                        if let Ok(bytes) = tokio::fs::read(&file_id_or_path).await {
                                            let fname = std::path::Path::new(&file_id_or_path)
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("anim.gif")
                                                .to_string();
                                            c.upload_media_with_token(
                                                &tok,
                                                ep,
                                                &fname,
                                                "image/gif",
                                                bytes,
                                            )
                                            .await
                                            .map(|u| u.file_id)
                                            .unwrap_or(file_id_or_path)
                                        } else {
                                            file_id_or_path
                                        }
                                    } else {
                                        file_id_or_path
                                    };
                                let req = gpui_telegram_client::net::UploadGifRequest {
                                    file_id: resolved_file_id,
                                    title: Some(title),
                                    tags,
                                    width: Some(320),
                                    height: Some(240),
                                    mime_type: Some("image/gif".to_string()),
                                    preview_file_id: None,
                                };
                                let ok = c.http_client.upload_gif(&tok, &req).await.is_ok();
                                let gifs = c.http_client.search_gifs(&tok, "", 32).await.ok();
                                (ok, gifs)
                            })
                            .await
                            .ok();
                        let _ = weak.update(app, |s, cx| {
                            if !fence.is_valid(s) {
                                return;
                            }
                            if let Some((ok, gifs_opt)) = refreshed {
                                if let Some(dtos) = gifs_opt {
                                    s.composer.update(cx, |comp, ccx| {
                                        comp.gifs_list.hydrate_from_dtos(&dtos, false);
                                        ccx.notify();
                                    });
                                }
                                s.show_toast(
                                    if ok {
                                        tr_str(&lang, "GIF 已上传", "GIF uploaded")
                                    } else {
                                        tr_str(&lang, "GIF 上传失败", "Failed to upload GIF")
                                    },
                                    2200,
                                    cx,
                                );
                            }
                        });
                    })
                    .detach();
                }
            }
            ModalActionOutcome::SaveMemberAdminRights {
                chat_id,
                user_id,
                role,
                admin_rights,
                admin_title,
                is_anonymous,
            } => {
                let req = gpui_telegram_client::net::m2_dtos::UpdateChatMemberRightsRequest {
                    role,
                    admin_rights,
                    admin_title: Some(admin_title),
                    is_anonymous: Some(is_anonymous),
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .update_chat_member_rights(chat_id as i64, user_id, &req)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            s.show_chat_toast(
                                chat_id,
                                tr_str(
                                    s.active_lang_id(),
                                    "管理员权限已更新",
                                    "Admin rights updated",
                                ),
                                2200,
                                cx,
                            );
                            s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                        }
                        Err(e) => s.show_chat_toast(
                            chat_id,
                            format!("Update rights failed: {e}"),
                            2800,
                            cx,
                        ),
                    },
                );
            }
            ModalActionOutcome::SaveMemberRestriction {
                chat_id,
                user_id,
                banned_rights,
                until_date_ms,
            } => {
                let req = gpui_telegram_client::net::m2_dtos::RestrictChatMemberRequest {
                    role: None,
                    banned_rights,
                    until_date_ms,
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .restrict_chat_member(chat_id as i64, user_id, &req)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            s.show_chat_toast(
                                chat_id,
                                tr_str(
                                    s.active_lang_id(),
                                    "成员限制已应用",
                                    "Member restriction updated",
                                ),
                                2200,
                                cx,
                            );
                            s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                        }
                        Err(e) => {
                            s.show_chat_toast(chat_id, format!("Restrict failed: {e}"), 2800, cx)
                        }
                    },
                );
            }
            ModalActionOutcome::KickChatMember { chat_id, user_id } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move { f.client.remove_chat_member(chat_id as i64, user_id).await },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            s.show_chat_toast(
                                chat_id,
                                tr_str(s.active_lang_id(), "已移出成员", "Member removed"),
                                2200,
                                cx,
                            );
                            s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                        }
                        Err(e) => s.show_chat_toast(chat_id, format!("Remove member failed: {e}"), 2800, cx),
                    },
                );
            }
            ModalActionOutcome::SaveChatPermissionsAndSettings {
                chat_id,
                default_banned_rights,
                slowmode_seconds,
                no_forwards,
                is_forum,
            } => {
                let req = gpui_telegram_client::net::m2_dtos::UpdateChatSettingsExtendedRequest {
                    default_banned_rights: Some(default_banned_rights),
                    slowmode_seconds: Some(slowmode_seconds),
                    no_forwards: Some(no_forwards),
                    is_forum,
                    ..Default::default()
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .update_chat_settings_extended(chat_id as i64, &req)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            s.stage.update(cx, |st, scx| {
                                st.set_chat_no_forwards(chat_id, no_forwards);
                                if let Some(forum_flag) = is_forum {
                                    if st.active_chat_id == Some(chat_id) {
                                        st.is_forum_chat = forum_flag;
                                    }
                                }
                                scx.notify();
                            });
                            s.downloads_manager.update(cx, |dm, dcx| {
                                dm.set_chat_no_forwards(chat_id, no_forwards);
                                dcx.notify();
                            });
                            if let Some(forum_flag) = is_forum {
                                s.sidebar.update(cx, |sb, sbcx| {
                                    if forum_flag {
                                        sb.forum_chat_ids.insert(chat_id);
                                        sb.forum_topics.entry(chat_id).or_insert_with(|| {
                                            crate::views::sidebar::ui::dialogs_topics_view::DialogsTopicsViewUi::new(chat_id)
                                        });
                                    } else {
                                        sb.forum_chat_ids.remove(&chat_id);
                                        sb.forum_topics.remove(&chat_id);
                                    }
                                    sbcx.notify();
                                });
                            }
                            s.show_chat_toast(
                                chat_id,
                                tr_str(s.active_lang_id(), "群组权限与设置已保存", "Permissions saved"),
                                2200,
                                cx,
                            );
                            s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                        }
                        Err(e) => s.show_chat_toast(chat_id, format!("Save permissions failed: {e}"), 2800, cx),
                    },
                );
            }
            ModalActionOutcome::CreateInviteLinkSubmitted {
                chat_id,
                title,
                usage_limit,
                expire_date_ms,
                request_needed,
            } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        let _ = f
                            .client
                            .create_invite(
                                chat_id as i64,
                                title.as_deref(),
                                usage_limit,
                                expire_date_ms,
                                request_needed,
                            )
                            .await?;
                        f.client
                            .list_invites_with_token(&f.token, f.client_epoch, chat_id as i64)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(invites) => {
                            let active_cnt = invites.iter().filter(|i| !i.is_revoked).count();
                            s.inspector.update(cx, |insp, icx| {
                                insp.active_invites_count = active_cnt;
                                if let Some(first) = invites.iter().find(|i| !i.is_revoked) {
                                    insp.members.invite_link = first.link.clone();
                                }
                                icx.notify();
                            });
                            s.modal_container.update(cx, |m, mcx| {
                                if matches!(m.dialog.kind, Some(ModalDialogKind::ManageInviteLinks { chat_id: c, .. }) if c == chat_id) {
                                    m.dialog.kind = Some(ModalDialogKind::ManageInviteLinks { chat_id, invites });
                                    mcx.notify();
                                }
                            });
                            s.show_chat_toast(
                                chat_id,
                                tr_str(s.active_lang_id(), "已创建邀请链接", "Invite link created"),
                                2000,
                                cx,
                            );
                        }
                        Err(e) => s.show_chat_toast(chat_id, format!("Create invite failed: {e}"), 2600, cx),
                    },
                );
            }
            ModalActionOutcome::RevokeInviteById { chat_id, invite_id } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        let _ = f.client.revoke_invite(chat_id as i64, &invite_id).await?;
                        f.client
                            .list_invites_with_token(&f.token, f.client_epoch, chat_id as i64)
                            .await
                    },
                    move |s, res, cx| {
                        if let Ok(invites) = res {
                            let active_cnt = invites.iter().filter(|i| !i.is_revoked).count();
                            s.inspector.update(cx, |insp, icx| {
                                insp.active_invites_count = active_cnt;
                                icx.notify();
                            });
                            s.modal_container.update(cx, |m, mcx| {
                                if matches!(m.dialog.kind, Some(ModalDialogKind::ManageInviteLinks { chat_id: c, .. }) if c == chat_id) {
                                    m.dialog.kind = Some(ModalDialogKind::ManageInviteLinks { chat_id, invites });
                                    mcx.notify();
                                }
                            });
                        }
                    },
                );
            }
            ModalActionOutcome::JoinInviteSubmitted { code_or_link } => {
                let code = extract_invite_code_from_input(&code_or_link);
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move { f.client.join_invite_outcome(&code).await },
                    |s, res, cx| match res {
                        Ok(gpui_telegram_client::net::m2_dtos::JoinInviteOutcomeDto::Joined(joined)) => {
                            s.show_non_chat_toast(
                                tr_str(s.active_lang_id(), "已成功加入群组/频道", "Joined via invite link"),
                                2200,
                                cx,
                            );
                            s.refresh_chats(cx);
                            if joined.chat_id > 0 {
                                let title_opt = (!joined.title.trim().is_empty()).then_some(joined.title);
                                s.open_or_select_chat(joined.chat_id as u64, title_opt, false, cx);
                            }
                        }
                        Ok(gpui_telegram_client::net::m2_dtos::JoinInviteOutcomeDto::PendingApproval {
                            chat_id: _,
                            ..
                        }) => {
                            let msg = tr_str(
                                s.active_lang_id(),
                                "入群申请已提交，等待管理员审批",
                                "Join request sent — waiting for admin approval",
                            );
                            s.show_non_chat_toast(msg, 3200, cx);
                        }
                        Err(e) => {
                            s.show_non_chat_toast(format!("Join invite failed: {e}"), 2800, cx);
                        }
                    },
                );
            }
            ModalActionOutcome::DecideJoinRequest {
                chat_id,
                user_id,
                approve,
            } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        if approve {
                            let _ = f.client.approve_join_request(chat_id as i64, user_id).await?;
                        } else {
                            let _ = f.client.decline_join_request(chat_id as i64, user_id).await?;
                        }
                        f.client.list_join_requests(chat_id as i64, Some("pending")).await
                    },
                    move |s, res, cx| {
                        if let Ok(requests) = res {
                            let cnt = requests.len();
                            s.inspector.update(cx, |insp, icx| {
                                insp.pending_join_requests_count = cnt;
                                icx.notify();
                            });
                            s.modal_container.update(cx, |m, mcx| {
                                if matches!(m.dialog.kind, Some(ModalDialogKind::ManageJoinRequests { chat_id: c, .. }) if c == chat_id) {
                                    m.dialog.kind = Some(ModalDialogKind::ManageJoinRequests { chat_id, requests });
                                    mcx.notify();
                                }
                            });
                            if approve {
                                s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                            }
                        }
                    },
                );
            }
            ModalActionOutcome::ApproveAllJoinRequests { chat_id, user_ids } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        for uid in user_ids {
                            let _ = f.client.approve_join_request(chat_id as i64, uid).await;
                        }
                        f.client.list_join_requests(chat_id as i64, Some("pending")).await
                    },
                    move |s, res, cx| {
                        if let Ok(requests) = res {
                            let cnt = requests.len();
                            s.inspector.update(cx, |insp, icx| {
                                insp.pending_join_requests_count = cnt;
                                icx.notify();
                            });
                            s.modal_container.update(cx, |m, mcx| {
                                if matches!(m.dialog.kind, Some(ModalDialogKind::ManageJoinRequests { chat_id: c, .. }) if c == chat_id) {
                                    m.dialog.kind = Some(ModalDialogKind::ManageJoinRequests { chat_id, requests });
                                    mcx.notify();
                                }
                            });
                            s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                        }
                    },
                );
            }
            ModalActionOutcome::ReloadAdminLog {
                chat_id,
                filter,
                query,
                before_id,
            } => {
                let append = before_id.is_some();
                let filter_c = filter.clone();
                let query_c = query.clone();
                let req = gpui_telegram_client::net::m2_dtos::AdminLogQuery {
                    q: (!query.trim().is_empty()).then_some(query),
                    action: (!filter.trim().is_empty()).then_some(filter),
                    before_id,
                    limit: Some(40),
                    ..Default::default()
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move { f.client.get_chat_admin_log(chat_id as i64, &req).await },
                    move |s, res, cx| {
                        if let Ok(page) = res {
                            s.modal_container.update(cx, |m, mcx| {
                                if let Some(ModalDialogKind::AdminLogViewer {
                                    chat_id: c,
                                    ref mut entries,
                                    ref mut has_more,
                                    ref mut active_filter,
                                    ref mut search_query,
                                }) = m.dialog.kind
                                {
                                    if c == chat_id {
                                        if append {
                                            entries.extend(page.entries);
                                        } else {
                                            *entries = page.entries;
                                        }
                                        *has_more = page.has_more;
                                        *active_filter = filter_c;
                                        *search_query = query_c;
                                        mcx.notify();
                                    }
                                }
                            });
                        }
                    },
                );
            }
            ModalActionOutcome::SaveDiscussionLink {
                channel_id,
                linked_chat_id,
            } => {
                let req = if linked_chat_id <= 0 {
                    crate::views::boxes::modal_render_admin::build_unlink_discussion_request()
                } else {
                    gpui_telegram_client::net::m2_dtos::UpdateChatSettingsExtendedRequest {
                        linked_chat_id: Some(linked_chat_id),
                        ..Default::default()
                    }
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .update_chat_settings_extended(channel_id as i64, &req)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            let msg = if linked_chat_id <= 0 {
                                tr_str(
                                    s.active_lang_id(),
                                    "已解除讨论组关联",
                                    "Discussion group unlinked",
                                )
                            } else {
                                tr_str(
                                    s.active_lang_id(),
                                    "已关联讨论组",
                                    "Discussion group linked",
                                )
                            };
                            s.show_chat_toast(channel_id, msg, 2200, cx);
                            s.sync_selected_chat_inspector_and_stage(channel_id, cx);
                        }
                        Err(e) => s.show_chat_toast(
                            channel_id,
                            format!("Discussion link failed: {e}"),
                            2800,
                            cx,
                        ),
                    },
                );
            }
            ModalActionOutcome::TransferOwnershipSubmitted {
                chat_id,
                new_owner_user_id,
                mut password,
            } => {
                let req = gpui_telegram_client::net::m2_dtos::TransferChatOwnershipRequest {
                    new_owner_user_id,
                    password: Some(password.clone()),
                };
                zeroize::Zeroize::zeroize(&mut password);
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .transfer_chat_ownership(chat_id as i64, &req)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            s.show_chat_toast(
                                chat_id,
                                tr_str(s.active_lang_id(), "所有权转让成功", "Ownership transferred"),
                                2400,
                                cx,
                            );
                            s.sync_selected_chat_inspector_and_stage(chat_id, cx);
                        }
                        Err(e) => s.show_chat_toast(chat_id, format!("Transfer failed: {e}"), 3000, cx),
                    },
                );
            }
            ModalActionOutcome::SaveForumTopicSubmitted {
                chat_id,
                topic_id,
                title,
                icon_color,
                is_pinned,
                is_closed,
            } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        if let Some(tid) = topic_id {
                            let _ = f
                                .client
                                .update_forum_topic(
                                    chat_id as i64,
                                    tid,
                                    Some(&title),
                                    Some(is_pinned),
                                    Some(is_closed),
                                )
                                .await?;
                            Ok::<_, gpui_telegram_client::HttpClientError>(tid)
                        } else {
                            let created = f
                                .client
                                .create_forum_topic(chat_id as i64, &title, icon_color, None)
                                .await?;
                            Ok(created.topic_id)
                        }
                    },
                    move |s, res, cx| match res {
                        Ok(saved_tid) => {
                            s.refresh_forum_topics(chat_id, cx);
                            if saved_tid > 0 {
                                s.apply_active_topic_state(chat_id, Some(saved_tid), cx);
                            }
                            s.show_chat_toast(
                                chat_id,
                                tr_str(s.active_lang_id(), "话题已保存", "Forum topic saved"),
                                2000,
                                cx,
                            );
                        }
                        Err(e) => {
                            s.show_chat_toast(chat_id, format!("Forum topic failed: {e}"), 2800, cx)
                        }
                    },
                );
            }
            ModalActionOutcome::DeleteForumTopicSubmitted { chat_id, topic_id } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move { f.client.delete_forum_topic(chat_id as i64, topic_id).await },
                    move |s, res, cx| match res {
                        Ok(_) => {
                            if s.active_topic_id_for_chat(chat_id) == Some(topic_id) {
                                s.apply_active_topic_state(chat_id, None, cx);
                            }
                            s.refresh_forum_topics(chat_id, cx);
                            s.show_chat_toast(
                                chat_id,
                                tr_str(s.active_lang_id(), "话题已删除", "Forum topic deleted"),
                                2000,
                                cx,
                            );
                        }
                        Err(e) => s.show_chat_toast(chat_id, format!("Delete topic failed: {e}"), 2600, cx),
                    },
                );
            }
            ModalActionOutcome::EditContactSubmitted {
                user_id: _,
                first_name,
                last_name,
                username,
                phone,
            } => {
                let req = AddContactHttpRequest {
                    first_name,
                    last_name: (!last_name.trim().is_empty()).then_some(last_name),
                    username,
                    phone: (!phone.trim().is_empty()).then_some(phone),
                    is_bot: false,
                    bot_system_prompt: None,
                };
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .add_contact_with_token(&f.token, f.client_epoch, req)
                            .await
                    },
                    |s, res, cx| match res {
                        Ok(_) => {
                            s.refresh_contacts(cx);
                            s.refresh_chats(cx);
                            s.show_non_chat_toast(
                                tr_str(s.active_lang_id(), "联系人已更新", "Contact updated"),
                                2000,
                                cx,
                            );
                        }
                        Err(e) => {
                            s.show_non_chat_toast(format!("Update contact failed: {e}"), 2600, cx)
                        }
                    },
                );
            }
            ModalActionOutcome::DeleteContact { user_id } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move { f.client.delete_contact(user_id).await },
                    |s, res, cx| match res {
                        Ok(_) => {
                            s.refresh_contacts(cx);
                            s.show_non_chat_toast(
                                tr_str(s.active_lang_id(), "联系人已删除", "Contact removed"),
                                2000,
                                cx,
                            );
                        }
                        Err(e) => {
                            s.show_non_chat_toast(format!("Delete contact failed: {e}"), 2600, cx)
                        }
                    },
                );
            }
            ModalActionOutcome::PickPeerAvatar => {
                let prompt_title = tr_str(
                    self.active_lang_id(),
                    "选择群组/频道头像照片",
                    "Choose Photo",
                );
                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(gpui::SharedString::from(prompt_title)),
                });
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if let Ok(Ok(Some(paths))) = rx.await {
                        if let Some(path) = paths.into_iter().next() {
                            let p_str = path.display().to_string();
                            let _ = weak.update(app, |s, cx| {
                                s.modal_container.update(cx, |m, mcx| {
                                    m.dialog.pending_peer_avatar_path = Some(p_str);
                                    mcx.notify();
                                });
                                cx.notify();
                            });
                        }
                    }
                })
                .detach();
            }
            ModalActionOutcome::PickStoryMedia => {
                let prompt_title = tr_str(
                    self.active_lang_id(),
                    "选择动态图片或视频",
                    "Choose Story Photo or Video",
                );
                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(gpui::SharedString::from(prompt_title)),
                });
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                    if let Ok(Ok(Some(paths))) = rx.await {
                        if let Some(path) = paths.into_iter().next() {
                            let ext = path
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let media_type =
                                if matches!(ext.as_str(), "mp4" | "mov" | "webm" | "mkv") {
                                    "video".to_string()
                                } else {
                                    "photo".to_string()
                                };
                            let p_str = path.display().to_string();
                            let _ = weak.update(app, |s, cx| {
                                s.modal_container.update(cx, |m, mcx| {
                                    m.dialog.story_media_path = Some(p_str);
                                    m.dialog.story_media_type = media_type;
                                    mcx.notify();
                                });
                                cx.notify();
                            });
                        }
                    }
                })
                .detach();
            }
            ModalActionOutcome::OpenCreateStoryModal => {
                let title = tr_str(self.active_lang_id(), "发布新动态", "Create Story").to_string();
                self.open_modal_dialog(title, ModalDialogKind::CreateStory, 480.0, 560.0, cx);
            }
            ModalActionOutcome::CreateStorySubmitted {
                media_path,
                media_type,
                caption,
                privacy,
                ttl_hours,
                allow_user_ids,
            } => {
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        let (uploaded_media_id, media_url, eff_type) =
                            if let Some(ref p_str) = media_path {
                                let bytes = std::fs::read(p_str).map_err(|e| {
                                    gpui_telegram_client::HttpClientError::Api {
                                        status: 400,
                                        message: format!("Failed to read story media: {e}"),
                                    }
                                })?;
                                let p = std::path::Path::new(p_str);
                                let fname = p
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("story.jpg")
                                    .to_string();
                                let mime = match p
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase()
                                    .as_str()
                                {
                                    "png" => "image/png",
                                    "webp" => "image/webp",
                                    "gif" => "image/gif",
                                    "mp4" => "video/mp4",
                                    "webm" => "video/webm",
                                    "mov" => "video/quicktime",
                                    _ => "image/jpeg",
                                };
                                let up = f
                                    .client
                                    .upload_media_with_token(
                                        &f.token,
                                        f.client_epoch,
                                        &fname,
                                        mime,
                                        bytes,
                                    )
                                    .await?;
                                crate::views::stage::rich_meta::register_local_media_path(
                                    &up.file_id,
                                    p.to_path_buf(),
                                );
                                (Some(up.file_id), None, media_type)
                            } else {
                                (
                                    None,
                                    Some("story://text-card".to_string()),
                                    "text".to_string(),
                                )
                            };
                        let cap_opt = (!caption.trim().is_empty()).then_some(caption.as_str());
                        f.client
                            .create_story_with_token(
                                &f.token,
                                f.client_epoch,
                                uploaded_media_id.as_deref(),
                                media_url.as_deref(),
                                &eff_type,
                                cap_opt,
                                &privacy,
                                &allow_user_ids,
                                ttl_hours,
                            )
                            .await
                    },
                    |s, res, cx| match res {
                        Ok(_story) => {
                            let lang = s.active_lang_id();
                            s.show_non_chat_toast(
                                tr_str(lang, "动态已发布", "Story published"),
                                2200,
                                cx,
                            );
                            s.refresh_stories(cx);
                        }
                        Err(err) => {
                            s.show_non_chat_toast(
                                format!("Publish story failed: {}", err),
                                2800,
                                cx,
                            );
                        }
                    },
                );
            }
            ModalActionOutcome::ViewStory { story_id } => {
                self.mark_story_viewed_or_reacted(story_id, None, cx);
            }
            ModalActionOutcome::ReactStory { story_id, emoji } => {
                self.mark_story_viewed_or_reacted(story_id, Some(emoji), cx);
            }
            ModalActionOutcome::DeleteStory { story_id } => {
                let sid_clone = story_id.clone();
                self.spawn_authed_shell_fut(
                    cx,
                    move |f| async move {
                        f.client
                            .delete_story_with_token(&f.token, f.client_epoch, &sid_clone)
                            .await
                    },
                    move |s, res, cx| match res {
                        Ok(()) => {
                            s.session_sync
                                .active_stories
                                .retain(|st| st.story_id != story_id);
                            let should_close = s.modal_container.update(cx, |m, mcx| {
                                m.dialog.stories.retain(|sl| sl.story_id != story_id);
                                if m.dialog.stories.is_empty() {
                                    m.hide_all();
                                    mcx.notify();
                                    true
                                } else {
                                    m.dialog.story_slide_idx =
                                        m.dialog.story_slide_idx % m.dialog.stories.len();
                                    mcx.notify();
                                    false
                                }
                            });
                            let _ = should_close;
                            s.rebuild_stories_sidebar_tray(cx);
                            s.refresh_stories(cx);
                            let lang = s.active_lang_id();
                            s.show_non_chat_toast(
                                tr_str(lang, "已删除动态", "Story deleted"),
                                2000,
                                cx,
                            );
                        }
                        Err(err) => {
                            s.show_non_chat_toast(
                                format!("Delete story failed: {}", err),
                                2600,
                                cx,
                            );
                        }
                    },
                );
            }
            ModalActionOutcome::SavePrivacyRuleExtended {
                category,
                rule,
                allow_user_ids,
                deny_user_ids,
            } => {
                self.apply_privacy_rule_extended_update(
                    &category,
                    rule,
                    allow_user_ids,
                    deny_user_ids,
                    cx,
                );
            }
            ModalActionOutcome::ChooseChatForInlineSelected {
                target_chat_id,
                bot_username,
                query,
            } => {
                self.open_or_select_chat(target_chat_id, None, true, cx);
                let focus_composer = self.can_focus_chat_composer(cx);
                self.composer.update(cx, |c, ccx| {
                    c.prefill_inline_bot_query(&bot_username, &query);
                    c.is_input_focused = focus_composer;
                    ccx.notify();
                });
            }
            ModalActionOutcome::ConfirmBotLoginUrl {
                url,
                bot_username: _,
                request_write_access: _,
            } => {
                self.open_external_url_with_toast(&url, cx);
            }
            ModalActionOutcome::ChooseRequestedPeerSelected {
                request_id,
                peer_type,
                peer_id,
                peer_name,
            } => {
                if let Some(cid) = resolve_active_target_chat_id(
                    self.stage.read(cx).active_chat_id,
                    self.sidebar.read(cx).active_chat_id,
                ) {
                    if self.block_if_e2ee_plaintext_unsupported(
                        cid,
                        "端到端加密聊天暂不支持共享未加密会话对象",
                        "Unencrypted peer sharing is disabled in E2EE chats",
                        cx,
                    ) {
                        return;
                    }
                    if let Some(fence) = self.capture_client_fence() {
                        let skip_server_bot_reply = self.should_skip_server_bot_reply(cid, cx);
                        let summary = format!(
                            "Shared {} {} (#{}, req #{})",
                            if peer_type.is_empty() {
                                "peer"
                            } else {
                                peer_type.as_str()
                            },
                            peer_name,
                            peer_id,
                            request_id
                        );
                        let payload_json = serde_json::json!({
                            "request_id": request_id,
                            "peer_type": peer_type,
                            "peer_id": peer_id,
                            "peer_name": peer_name,
                        })
                        .to_string();
                        let req = gpui_telegram_client::net::m2_dtos::ExtendedSendMessageRequest {
                            chat_id: cid as i64,
                            text: Some(summary.clone()),
                            content: Some(
                                gpui_telegram_proto::message::MessageContent::ServiceAction(
                                    gpui_telegram_proto::message::ServiceActionItem {
                                        action: "peer_shared".to_string(),
                                        text: summary.clone(),
                                        actor_user_id: self.session_sync.user_id,
                                        target_user_ids: vec![peer_id],
                                        payload_json: Some(payload_json),
                                    },
                                ),
                            ),
                            skip_server_bot_reply,
                            ..Default::default()
                        };
                        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                            if !fence.preflight_ui(&weak, app).await {
                                return;
                            }
                            let _ = fence.client.send_message_extended(&req).await;
                            let _ = weak.update(app, |shell, cx| {
                                if fence.is_valid(shell) {
                                    shell.show_chat_toast(cid, summary, 2200, cx);
                                }
                            });
                        })
                        .detach();
                    }
                }
            }
            ModalActionOutcome::BotDevRotateToken { bot_id } => {
                self.bot_dev_rotate_token(bot_id, cx);
            }
            ModalActionOutcome::BotDevUpdatePrivacyMode {
                bot_id,
                can_read_all_group_messages,
            } => {
                self.bot_dev_update_privacy_mode(bot_id, can_read_all_group_messages, cx);
            }
            ModalActionOutcome::BotDevLoadLocalizedInfo {
                bot_id,
                language_code,
            } => {
                self.load_bot_dev_localized_info(bot_id, language_code, cx);
            }
            ModalActionOutcome::BotDevSaveLocalizedInfo {
                bot_id,
                language_code,
                name,
                description,
                short_description,
            } => {
                self.bot_dev_save_localized_info(
                    bot_id,
                    language_code,
                    name,
                    description,
                    short_description,
                    cx,
                );
            }
            ModalActionOutcome::BotDevRefreshMediaPreviews {
                bot_id,
                language_code,
            } => {
                self.refresh_bot_dev_media_previews(bot_id, language_code, cx);
            }
            ModalActionOutcome::BotDevAddMediaPreview {
                bot_id,
                language_code,
                media_type,
                file_id,
                caption,
            } => {
                self.bot_dev_add_media_preview(
                    bot_id,
                    language_code,
                    media_type,
                    file_id,
                    caption,
                    cx,
                );
            }
            ModalActionOutcome::BotDevDeleteMediaPreview { bot_id, preview_id } => {
                self.bot_dev_delete_media_preview(bot_id, preview_id, cx);
            }
            ModalActionOutcome::BotDevTransferOwnership {
                bot_id,
                new_owner_user_id,
                password,
            } => {
                self.bot_dev_transfer_ownership(bot_id, new_owner_user_id, password, cx);
            }
        }
        cx.notify();
    }
}

/// Extracts a raw invite code from a full self-hosted URL (`/join/<code>`, `/joinchat/<code>`, `/+<code>`, `?invite=<code>`) or bare code.
pub fn extract_invite_code_from_input(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, query)) = trimmed.split_once('?') {
        for part in query.split('&') {
            if let Some(("invite", val)) = part.split_once('=') {
                if !val.trim().is_empty() {
                    return val.trim().to_string();
                }
            }
        }
    }
    let clean = trimmed
        .split('?')
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    if let Some((_, tail)) = clean.rsplit_once('/') {
        let stripped = tail.trim_start_matches('+');
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }
    clean.trim_start_matches('+').to_string()
}

fn html_escape_export(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Renders an escaped standalone HTML chat export document from raw server export JSON.
pub fn render_chat_export_html(chat_title: &str, raw_json: &str) -> String {
    let safe_title = html_escape_export(chat_title);
    let mut rows = String::new();
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) {
        let msgs = val
            .get("messages")
            .and_then(|v| v.as_array())
            .or_else(|| val.as_array());
        if let Some(arr) = msgs {
            for m in arr {
                let sender = m
                    .get("sender_name")
                    .or_else(|| m.get("from"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("Member");
                let text = m.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let mid = m
                    .get("message_id")
                    .or_else(|| m.get("id"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                rows.push_str(&format!(
                    "<article class=\"msg\"><header><strong>{}</strong> <span>#{}</span></header><p>{}</p></article>\n",
                    html_escape_export(sender),
                    mid,
                    html_escape_export(text),
                ));
            }
        }
    }
    if rows.is_empty() {
        rows.push_str(&format!("<pre>{}</pre>\n", html_escape_export(raw_json)));
    }
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"/><title>{safe_title} — Chat Export</title>\
<style>body{{font-family:system-ui,sans-serif;max-width:760px;margin:2rem auto;padding:0 1rem;background:#11141a;color:#e6ebf2}}\
.msg{{background:#1b212c;border-radius:10px;padding:.75rem 1rem;margin:.6rem 0}}\
header{{font-size:.85rem;color:#7fb8ff;margin-bottom:.25rem}}p{{margin:0;white-space:pre-wrap}}</style></head>\
<body><h1>{safe_title}</h1>\n{rows}</body></html>\n"
    )
}

/// Writes exported chat JSON or standalone HTML to the user's Downloads directory using a collision-safe filename.
pub fn write_chat_export_to_downloads(
    chat_id: u64,
    chat_title: &str,
    format_json: bool,
    raw_json: &str,
) -> std::io::Result<std::path::PathBuf> {
    let dir = crate::views::drawer::downloads_manager::resolve_default_downloads_dir(
        &std::env::temp_dir(),
    );
    std::fs::create_dir_all(&dir)?;
    let slug: String = chat_title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(36)
        .collect();
    let slug = slug.trim_matches('_');
    let ext = if format_json { "json" } else { "html" };
    let fname = if slug.is_empty() {
        format!("chat_{chat_id}_export.{ext}")
    } else {
        format!("chat_{chat_id}_{slug}.{ext}")
    };
    let dest = crate::views::drawer::downloads_manager::allocate_unique_download_path(&dir, &fname);
    let body = if format_json {
        raw_json.to_string()
    } else {
        render_chat_export_html(chat_title, raw_json)
    };
    std::fs::write(&dest, body.as_bytes())?;
    Ok(dest)
}
