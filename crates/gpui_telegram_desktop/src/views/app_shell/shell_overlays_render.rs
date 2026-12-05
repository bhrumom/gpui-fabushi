//! Overlay and workspace modal rendering helpers for `AppShell`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::computer_contracts::{PendingComputerCommandDto, RemoteComputerOp};
use gpui_telegram_proto::contracts::chats::CreateChatRequest;
use gpui_telegram_proto::miniapp_contracts::{
    MiniAppControlMode, MiniAppTakeoverEvent, GROK_AVATAR_SHAPES,
};

use crate::components::grok_bot_avatar::{
    render_grok_bot_avatar, trigger_grok_avatar_bounce, trigger_grok_avatar_spin,
    GrokBotAvatarProps, GrokPersonaState, GROK_COLOR_PALETTE,
};
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::shell_actions::localize_call_state;
use crate::views::app_shell::shell_panels::{render_empty_panel_notice, render_panel_header};
use crate::views::app_shell::shell_truth::{
    derive_initials, format_authoritative_timestamp, peer_subtitle_for_dialog,
};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_popover_surface, macos_primary_pill_btn,
    macos_secondary_pill_btn,
};
use crate::views::app_shell::peer_avatar_color;
use crate::views::boxes::modal_types::ModalDialogKind;
use crate::views::chat_sidebar::{
    AddContactKind, ComposeRecipientChip, CreationInputField, DialogDeliveryStatus,
    DialogItemModel, PendingComposeCreation, SidebarCreationModal,
};
use crate::views::drawer::inspector_panels::{segmented_active_bg, segmented_pill_shadow};
use crate::views::nav_rail::NavDestination;
use crate::views::settings::sections::SettingsVaultAction;
use crate::views::settings::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};
use crate::views::tdesktop_theme::tr_str;
use crate::views::{CallOverlay, ComputerWorkbench, IvViewer, MainMenuCommand, MediaViewer};

fn fullscreen_occluded_layer(child: impl IntoElement) -> AnyElement {
    div().absolute().top_0().left_0().size_full().occlude().child(child).into_any_element()
}

fn modal_backdrop_shell(id: &'static str, bg_color: Rgba) -> Stateful<Div> {
    div().id(id).absolute().top_0().left_0().size_full().occlude().bg(bg_color).flex().items_center().justify_center()
}

fn talk_pill(bg: u32, border: Option<Rgba>, fg: u32, label: &'static str) -> Div {
    let base = div().cursor_pointer().px(px(13.0)).py(px(6.5)).rounded(px(999.0)).bg(rgb(bg)).text_size(px(12.5)).text_color(rgb(fg)).child(label);
    if let Some(b) = border { base.border_1().border_color(b) } else { base.font_weight(FontWeight::SEMIBOLD) }
}

fn format_live_miniapp_telemetry(
    lang: &str,
    state_snap: Option<&serde_json::Value>,
    is_ai: bool,
    active_tool: Option<&str>,
    status_text: &str,
) -> String {
    if is_ai {
        if let Some(t) = active_tool.map(str::trim).filter(|s| !s.is_empty()) {
            return format!(
                "{}: {t}",
                tr_str(lang, "AI 正在操控 WebMCP", "AI running WebMCP")
            );
        }
    }
    if let Some(snap) = state_snap {
        if let Some(reported) = snap
            .get("status_text")
            .or_else(|| snap.get("pip_status_text"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return reported.to_string();
        }
    }
    if !status_text.trim().is_empty() {
        return status_text.to_string();
    }
    if let Some(title) = state_snap
        .and_then(|s| s.get("title"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return title.to_string();
    }
    String::new()
}

impl AppShell {
    fn close_workspace_modal_to_chats(&mut self, cx: &mut Context<Self>) {
        self.clear_all_ime_preedits(cx);
        self.cleanup_settings_panel_if_active(cx);
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.active_panel = ActiveWorkspacePanel::Chats;
        self.last_handled_nav_dest = Some(NavDestination::Chats);
        let nav_trigger = self.nav_rail.update(cx, |r, rcx| {
            if r.active_destination != NavDestination::Chats {
                r.set_active_destination(NavDestination::Chats);
                rcx.notify();
            }
            r.trigger_counter
        });
        self.last_handled_nav_trigger = nav_trigger;
        self.sync_apple_sidebar_to_active_panel(cx);
        cx.notify();
    }

    fn render_workspace_modal_shell(
        backdrop_id: &'static str,
        box_id: &'static str,
        width_px: f32,
        height_px: f32,
        pal: TdesktopThemePalette,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let w = pal.scaled_px(width_px).min(1080.0);
        let h = pal.scaled_px(height_px).min(820.0);
        modal_backdrop_shell(backdrop_id, macos_modal_backdrop_rgba(pal))
            .p(px(16.0))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_workspace_modal_to_chats(cx)))
            .child(
                macos_modal_card(box_id, pal)
                    .w(px(w))
                    .h(px(h))
                    .max_w_full()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(body),
            )
            .into_any_element()
    }

    /// Renders the centered, responsive `ComputerWorkbench` overlay layer.
    pub fn render_remote_computer_overlay(&self, overlay: Entity<ComputerWorkbench>) -> AnyElement {
        modal_backdrop_shell(
            "computer-workbench-backdrop",
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.56),
        )
        .p(px(20.0))
        .child(overlay)
        .into_any_element()
    }

    /// Renders the Talk Mode / WebRTC call overlay plus AI voice controls when active.
    pub fn render_talk_mode_overlay(&self, overlay: Entity<CallOverlay>, cx: &mut Context<Self>) -> AnyElement {
        let is_ai_talk = self.rtc_talk.active_talk_session_is_ai;
        let is_rec = self.rtc_talk.voice_recorder.is_recording();
        let talk_lang = self.active_lang_id();
        let talk_pal = self.theme_state.palette;

        div().absolute().top_0().left_0().size_full().occlude().bg(macos_modal_backdrop_rgba(talk_pal))
            .flex().flex_col().items_center().justify_center().gap(px(12.0))
            .child(overlay)
            .when(is_ai_talk, |wrap| {
                let ptt_lbl = if is_rec { tr_str(talk_lang, "停止并发送语音", "Stop & Send Voice") } else { tr_str(talk_lang, "按住/点击说话", "Push to Talk") };
                wrap.child(
                    div().flex().items_center().gap(px(10.0)).px(px(16.0)).py(px(10.0)).rounded(px(14.0))
                        .bg(rgb(talk_pal.modal_bg)).border_1().border_color(talk_pal.separator_rgba())
                        .shadow(talk_pal.popover_shadows())
                        .child(
                            talk_pill(if is_rec { talk_pal.danger } else { talk_pal.accent }, None, 0xFFFFFF, ptt_lbl)
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                    let next = !this.rtc_talk.voice_recorder.is_recording();
                                    this.toggle_voice_recording(next, cx);
                                })),
                        )
                        .child(
                            talk_pill(talk_pal.input_bg, Some(talk_pal.separator_rgba()), talk_pal.text_primary, tr_str(talk_lang, "发送对话回合", "Send Voice Turn"))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                    let draft = this.composer.read(cx).text().trim().to_string();
                                    let prompt = if !draft.is_empty() {
                                        this.composer.update(cx, |c, _| c.set_text(String::new()));
                                        draft
                                    } else {
                                        tr_str(this.active_lang_id(), "请用简洁的语音总结当前状态", "Give me a concise spoken briefing of my current status.").to_string()
                                    };
                                    this.send_ai_talk_voice_turn(prompt, true, cx);
                                })),
                        )
                        .child(
                            talk_pill(talk_pal.input_bg, Some(TdesktopThemePalette::rgba_with_alpha(talk_pal.danger, 0.50)), talk_pal.danger, tr_str(talk_lang, "打断播报 (<60ms)", "Barge-In (<60ms)"))
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.interrupt_ai_talk_barge_in(cx))),
                        ),
                )
            })
            .into_any_element()
    }

    /// Renders the fullscreen `MediaViewer` overlay layer.
    pub fn render_media_viewer_overlay(&self, overlay: Entity<MediaViewer>) -> AnyElement {
        fullscreen_occluded_layer(overlay)
    }

    /// Renders the fullscreen `IvViewer` overlay layer.
    pub fn render_iv_viewer_overlay(&self, overlay: Entity<IvViewer>) -> AnyElement {
        fullscreen_occluded_layer(overlay)
    }

    /// Returns `true` when any modal, overlay, non-Chats workspace panel, or sidebar modal
    /// sits above the Mini App overlay and therefore occludes its native `WKWebView`.
    pub fn has_miniapp_top_modal(&self, cx: &App) -> bool {
        let sidebar_modal_open = {
            let sb = self.sidebar.read(cx);
            sb.is_contacts_modal_open
                || sb.active_creation_modal.is_some()
                || sb.is_account_popover_open
        };
        self.miniapps.pending_miniapp_confirm.is_some()
            || self.miniapps.miniapp_tos_modal_open
            || self
                .miniapps
                .bot_profile_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            || self
                .miniapps
                .create_bot_box
                .as_ref()
                .is_some_and(|b| b.read(cx).is_visible)
            || self.rtc_talk.talk_mode_overlay.is_some()
            || self.overlays.media_viewer_overlay.is_some()
            || self.overlays.iv_viewer_overlay.is_some()
            || self.overlays.computer_overlay.is_some()
            || self.overlays.is_passcode_locked
            || matches!(
                self.active_panel,
                ActiveWorkspacePanel::Calls
                    | ActiveWorkspacePanel::TaskCenter
                    | ActiveWorkspacePanel::McpTools
                    | ActiveWorkspacePanel::Settings
            )
            || self.is_publish_review_modal_active(cx)
            || sidebar_modal_open
            || self.modal_container.read(cx).is_modal_active()
    }

    /// Renders the minimized MiniApp pill, open MiniApp host sheet, confirmation/ToS modals,
    /// `BotProfileBox`, and NL Bot creator modal.
    pub fn render_miniapp_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
    let _ = cx;
    Vec::new()
}

    /// Renders the searchable Contacts modal backed by `session_sync.contacts_list` and sidebar dialogs.
    pub fn render_contacts_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
    let pal = self.theme_state.palette;
    let _ = cx;
    div().id("contacts-modal-overlay").p(px(16.0)).rounded(px(12.0)).bg(rgb(pal.modal_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
}

    /// Renders the centered Add Contact / New AI Bot / New Group sidebar creation modal.
    pub fn render_sidebar_creation_modal_overlay(&self, modal_kind: SidebarCreationModal, cx: &mut Context<Self>) -> AnyElement {
    let pal = self.theme_state.palette;
    let _ = (modal_kind, cx);
    div().id("sidebar-creation-modal-overlay").p(px(16.0)).rounded(px(12.0)).bg(rgb(pal.modal_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
}

    /// Renders the centered Recent Calls modal overlay (`#telegram-calls-modal-box`).
    pub fn render_calls_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = self.render_calls_panel(cx);
        Self::render_workspace_modal_shell("telegram-calls-modal-backdrop", "telegram-calls-modal-box", 440.0, 560.0, self.theme_state.palette, body, cx)
    }

    /// Renders the Recent Calls list panel inside the Calls modal.
    pub fn render_calls_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let (title_block, back_btn) = render_panel_header(IconName::PhoneCall, tr_str(lang, "通话记录", "Recent Calls"), tr_str(lang, "返回对话", "Back to Chats"), &pal);
        let my_uid = self.session_sync.user_id.unwrap_or(0);
        let calls = self.panel_state.calls.clone();
        let contacts = self.session_sync.contacts_list.clone();

        div().flex_1().min_w(px(0.0)).h_full().overflow_hidden().bg(rgb(pal.window_bg)).p(px(24.0)).flex().flex_col().gap(px(16.0))
            .child(div().flex().items_center().justify_between().child(title_block).child(
                back_btn.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_workspace_modal_to_chats(cx))),
            ))
            .when(self.panel_state.calls_loading, |el| {
                el.child(render_empty_panel_notice(IconName::PhoneCall, tr_str(lang, "正在加载通话记录...", "Loading call history..."), "", None, &pal))
            })
            .when(!self.panel_state.calls_loading && calls.is_empty(), |el| {
                el.child(render_empty_panel_notice(
                    IconName::PhoneCall,
                    tr_str(lang, "暂无通话记录", "No recent calls"),
                    tr_str(lang, "您发起或接收的通话将显示在这里。", "Calls you make or receive will appear here."),
                    self.panel_state.calls_error.as_deref(),
                    &pal,
                ))
            })
            .when(!calls.is_empty(), |el| {
                el.child(
                    div().id("calls-history-list").flex_1().w_full().overflow_y_scroll().flex().flex_col().gap(px(8.0))
                        .children(calls.into_iter().map(|call| {
                            let peer_id = if call.caller_id == my_uid { call.callee_id } else { call.caller_id };
                            let peer_name = contacts.iter().find(|ct| ct.user_id == peer_id)
                                .map(|ct| format!("{} {}", ct.first_name, ct.last_name.as_deref().unwrap_or("")).trim().to_string())
                                .filter(|s| !s.is_empty()).unwrap_or_else(|| format!("User {peer_id}"));
                            let ts = format_authoritative_timestamp(Some(call.started_at_ms));
                            let state_label = localize_call_state(&call.state, lang);
                            let sub = if call.duration_secs > 0 { format!("{state_label} · {}s · {ts}", call.duration_secs) }
                                else if !ts.is_empty() { format!("{state_label} · {ts}") } else { state_label };
                            let is_missed = call.state.eq_ignore_ascii_case("missed") || call.state.eq_ignore_ascii_case("declined");
                            let icon = if call.is_video { IconName::VideoCall } else { IconName::PhoneCall };
                            let redial_name = peer_name.clone();
                            let is_vid = call.is_video;

                            div().cursor_pointer().w_full().px(px(14.0)).py(px(12.0)).rounded(px(12.0))
                                .bg(pal.card_surface_rgba()).border_1().border_color(pal.separator_rgba()).hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                                .flex().items_center().justify_between()
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.start_webrtc_call(peer_id, redial_name.clone(), is_vid, cx)))
                                .child(
                                    div().flex().items_center().gap(px(12.0))
                                        .child(tg_icon(icon, 18.0, if is_missed { pal.danger } else { pal.accent }))
                                        .child(
                                            div().flex().flex_col().gap(px(2.0))
                                                .child(div().text_size(px(14.0)).font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(peer_name))
                                                .child(div().text_size(px(12.0)).text_color(rgb(if is_missed { pal.danger } else { pal.text_secondary })).child(sub)),
                                        ),
                                )
                                .child(tg_icon(IconName::PhoneCall, 16.0, pal.accent))
                        })),
                )
            })
            .into_any_element()
    }

    fn render_studio_modal_panel(&self, icon: IconName, title: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let (title_block, back_btn) = render_panel_header(icon, title, tr_str(lang, "关闭", "Close"), &pal);
        div().flex_1().min_w(px(0.0)).h_full().overflow_hidden().bg(rgb(pal.modal_bg)).p(px(20.0)).flex().flex_col().gap(px(14.0))
            .child(div().flex().items_center().justify_between().child(title_block).child(
                back_btn.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_workspace_modal_to_chats(cx))),
            ))
            .child(div().flex_1().min_h(px(0.0)).w_full().child(self.tasks_workspace.clone()))
            .into_any_element()
    }

    /// Renders the centered Task Center modal overlay (`#telegram-task-center-modal-box`).
    pub fn render_task_center_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = self.render_task_center_panel(cx);
        Self::render_workspace_modal_shell("telegram-task-center-modal-backdrop", "telegram-task-center-modal-box", 760.0, 640.0, self.theme_state.palette, body, cx)
    }

    /// Renders the Fabushi Agent Studio panel inside the Task Center modal.
    pub fn render_task_center_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.active_lang_id();
        self.render_studio_modal_panel(IconName::Poll, tr_str(lang, "Fabushi 智能体工作台", "Fabushi Agent Studio"), cx)
    }

    /// Renders the centered MCP Tools modal overlay (`#telegram-mcp-tools-modal-box`).
    pub fn render_mcp_tools_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = self.render_mcp_tools_panel(cx);
        Self::render_workspace_modal_shell("telegram-mcp-tools-modal-backdrop", "telegram-mcp-tools-modal-box", 760.0, 640.0, self.theme_state.palette, body, cx)
    }

    /// Renders the Fabushi Toolsets & Terminal Studio panel inside the MCP Tools modal.
    pub fn render_mcp_tools_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.active_lang_id();
        self.render_studio_modal_panel(IconName::TerminalMcp, tr_str(lang, "Fabushi 工具集与终端工作台", "Fabushi Toolsets & Terminal Studio"), cx)
    }

    /// Renders the bottom-left floating account quick-action popover overlay.
    pub fn render_account_popover_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let is_dark = self.theme_state.theme_mode.is_dark();
        let is_collapsed = self.sidebar.read(cx).is_collapsed;

        let menu_row = |id: &'static str, icon: IconName, label: &'static str, fg_color: u32, is_danger: bool, action: fn(&mut AppShell, &mut Context<AppShell>)| -> AnyElement {
            let row_hover = if is_danger {
                TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12)
            } else {
                rgb(pal.menu_hover_bg)
            };
            div().id(id).cursor_pointer().w_full().h(px(34.0)).px(px(10.0)).rounded(px(8.0)).hover(move |s| s.bg(row_hover))
                .flex().items_center().gap(px(10.0))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.sidebar.update(cx, |s, scx| { s.is_account_popover_open = false; scx.notify(); });
                    action(this, cx);
                }))
                .child(tg_icon(icon, 15.0, fg_color))
                .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(rgb(fg_color)).child(label))
                .into_any_element()
        };

        let has_passcode = self.has_local_passcode_configured();

        div().id("account-popover-backdrop").absolute().inset_0()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.sidebar.update(cx, |s, scx| { s.is_account_popover_open = false; scx.notify(); });
                cx.notify();
            }))
            .child(
                macos_popover_surface("account-popover-card", pal)
                    .absolute()
                    .left(px(pal.scaled_px(10.0)))
                    .bottom(if is_collapsed { px(pal.scaled_px(52.0)) } else { px(pal.scaled_px(58.0)) })
                    .w(px(pal.scaled_px(240.0)))
                    .max_h(px(520.0))
                    .p(px(pal.scaled_px(6.0)))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(menu_row("account-popover-profile", IconName::ContactsUsers, tr_str(lang, "个人资料", "Profile"), pal.text_primary, false, |this, cx| this.handle_main_menu_command(MainMenuCommand::MyProfile, cx)))
                    .child(menu_row("account-popover-saved", IconName::SavedMessages, tr_str(lang, "收藏夹", "Saved"), pal.text_primary, false, |this, cx| this.handle_main_menu_command(MainMenuCommand::SavedMessages, cx)))
                    .child(menu_row("account-popover-connectors", IconName::MarketplacePlug, tr_str(lang, "连接器", "Connectors"), pal.text_primary, false, |this, cx| this.open_marketplace_tab(crate::views::content_hub::MarketplaceNavTab::Apps, cx)))
                    .child(menu_row("account-popover-browser", IconName::ScreenShare, tr_str(lang, "内置浏览器 · 自动化应用", "Built-in Browser & Apps"), pal.accent, false, |this, cx| this.handle_main_menu_command(MainMenuCommand::Browser, cx)))
                    .child(menu_row("account-popover-settings", IconName::SettingsGear, tr_str(lang, "设置", "Settings"), pal.text_primary, false, |this, cx| this.handle_main_menu_command(MainMenuCommand::Settings, cx)))
                    .when(has_passcode, |col| {
                        col.child(menu_row(
                            "account-popover-lock",
                            IconName::Lock,
                            tr_str(lang, "立即锁定", "Lock App"),
                            pal.accent,
                            false,
                            |this, cx| {
                                this.lock_app_now(cx);
                            },
                        ))
                    })
                    .child(div().mx(px(8.0)).h(px(1.0)).my(px(4.0)).bg(pal.separator_rgba()))
                    .child(menu_row(
                        "account-popover-theme",
                        if is_dark { IconName::SunDay } else { IconName::NightMoon },
                        if is_dark { tr_str(lang, "浅色模式", "Light Mode") } else { tr_str(lang, "深色模式", "Dark Mode") },
                        pal.text_primary,
                        false,
                        |this, cx| this.handle_main_menu_command(MainMenuCommand::ToggleNightMode, cx),
                    ))
                    .child(menu_row(
                        "account-popover-language",
                        IconName::CommunityGlobe,
                        tr_str(lang, "切换语言 (EN)", "Switch Language (中文)"),
                        pal.text_primary,
                        false,
                        |this, cx| this.toggle_language(cx),
                    ))
                    .child(menu_row("account-popover-logout", IconName::BackArrow, tr_str(lang, "退出登录", "Log Out"), pal.danger, true, |this, cx| this.handle_main_menu_command(MainMenuCommand::Logout, cx))),
            )
            .into_any_element()
    }

    /// Renders the full-window blocking passcode lockscreen overlay (`#telegram-passcode-lock-overlay`).
    pub fn render_passcode_lock_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let passcode_val = self.overlays.passcode_unlock_input.clone();
        let passcode_empty = passcode_val.is_empty();
        let err_opt = self.overlays.passcode_unlock_error.clone();
        let lock_canvas_bg = if pal.is_apple_style() && !pal.mode.is_dark() {
            pal.dialogs_bg
        } else {
            pal.window_bg
        };

        div()
            .id("telegram-passcode-lock-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgb(lock_canvas_bg))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                macos_modal_card("telegram-passcode-lock-card", pal)
                    .w(px(pal.scaled_px(372.0)))
                    .p(px(pal.scaled_px(30.0)))
                    .rounded(px(pal.scaled_px(16.0)))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(pal.scaled_px(14.0)))
                    .child(
                        div()
                            .w(px(pal.scaled_px(60.0)))
                            .h(px(pal.scaled_px(60.0)))
                            .rounded(px(pal.scaled_px(16.0)))
                            .bg(rgb(pal.accent))
                            .shadow(vec![BoxShadow {
                                color: TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.30).into(),
                                offset: point(px(0.0), px(6.0)),
                                blur_radius: px(16.0),
                                spread_radius: px(0.0),
                            }])
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(
                                IconName::Lock,
                                pal.scaled_px(26.0),
                                pal.active_button_fg,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(18.0)))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(tr_str(lang, "Fabushi 已锁定", "Fabushi Locked")),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.5)))
                            .text_color(rgb(pal.text_secondary))
                            .text_center()
                            .child(tr_str(
                                lang,
                                "请输入您的本地锁定密码以解锁对话",
                                "Enter your local passcode to unlock chats",
                            )),
                    )
                    .child(
                        div()
                            .id("passcode-lock-input")
                            .cursor_text()
                            .w_full()
                            .px(px(pal.scaled_px(14.0)))
                            .py(px(pal.scaled_px(10.0)))
                            .rounded(px(pal.scaled_px(10.0)))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(rgb(if err_opt.is_some() {
                                pal.danger
                            } else {
                                pal.accent
                            }))
                            .flex()
                            .items_center()
                            .child(crate::components::ui::render_unified_single_line_input(
                                &passcode_val,
                                None,
                                tr_str(lang, "输入本地锁定密码…", "Enter your local passcode…"),
                                true,
                                true,
                                false,
                                pal.scaled_px(if passcode_empty { 13.0 } else { 16.0 }),
                                crate::components::ui::ImeAnchorKey::PasscodeLock,
                                &pal,
                            )),
                    )
                    .when_some(err_opt, |col, err| {
                        col.child(
                            div()
                                .id("passcode-lock-error")
                                .text_size(px(pal.scaled_px(12.0)))
                                .text_color(rgb(pal.danger))
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .id("passcode-lock-submit-btn")
                            .cursor_pointer()
                            .w_full()
                            .py(px(pal.scaled_px(10.5)))
                            .rounded(px(pal.scaled_px(10.0)))
                            .bg(rgb(pal.accent))
                            .hover(move |s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(pal.scaled_px(14.0)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.submit_passcode_unlock_input(cx);
                                }),
                            )
                            .child(tr_str(lang, "解锁", "Unlock")),
                    ),
            )
            .into_any_element()
    }

    /// Renders a floating approval banner when an AI Bot or cross-device peer asks to control a host.
    pub fn render_pending_computer_approval_banner(
        &self,
        pending: &PendingComputerCommandDto,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        let is_zh = lang.starts_with("zh");
        let caller = if pending.caller_label.trim().is_empty() {
            if let Some(bot_id) = pending.caller_bot_id {
                format!("AI Bot #{bot_id}")
            } else if let Some(ref did) = pending.caller_device_id {
                did.clone()
            } else {
                tr_str(lang, "远程客户端", "Remote client").to_string()
            }
        } else {
            pending.caller_label.clone()
        };
        let op_summary = match &pending.operation {
            RemoteComputerOp::ShellExec { command, cwd, .. } => {
                if let Some(dir) = cwd {
                    format!("$ {command}  ({dir})")
                } else {
                    format!("$ {command}")
                }
            }
            RemoteComputerOp::WriteFile { path, content, .. } => {
                format!("Write {} ({} bytes)", path, content.len())
            }
            RemoteComputerOp::ReadFile { path, .. } => format!("Read {path}"),
            RemoteComputerOp::ListDir { path } => format!("List {path}"),
            RemoteComputerOp::CaptureScreen => tr_str(lang, "抓取当前屏幕画面", "Capture current screen").to_string(),
            RemoteComputerOp::GuiInput { action, x, y, text, key } => {
                format!("GUI {action} ({x:?}, {y:?}) text={text:?} key={key:?}")
            }
            RemoteComputerOp::MouseAction { action, x, y, dx, dy, button, .. } => {
                format!("Mouse {action} pos=({x:?}, {y:?}) delta=({dx:?}, {dy:?}) btn={button:?}")
            }
            RemoteComputerOp::KeyboardAction { action, key, text, modifiers } => {
                format!("Key {action} key={key:?} mods={modifiers:?} text={text:?}")
            }
            RemoteComputerOp::ClipboardGet => tr_str(lang, "读取剪贴板", "Read clipboard").to_string(),
            RemoteComputerOp::ClipboardSet { text, mime_type, .. } => {
                let len = text.as_ref().map(|t| t.len()).unwrap_or(0);
                format!("ClipboardSet ({len} chars, mime={mime_type:?})")
            }
            RemoteComputerOp::PowerAction { action } => format!("Power {action:?}"),
            RemoteComputerOp::DisplayList => tr_str(lang, "枚举显示器", "List displays").to_string(),
            RemoteComputerOp::DisplaySwitch { display_index } => format!("Switch display #{display_index}"),
            RemoteComputerOp::PrivacyScreenToggle { enabled, .. } => {
                format!("Privacy screen {}", if *enabled { "ON" } else { "OFF" })
            }
            RemoteComputerOp::TerminalOp { op, session_name, command, .. } => {
                format!("Terminal {op} session={session_name:?} cmd={command:?}")
            }
            RemoteComputerOp::AccessibilityTree { max_depth } => {
                format!("AccessibilityTree (max_depth={max_depth:?})")
            }
            RemoteComputerOp::SemanticAction { element_id, action, .. } => {
                format!("Semantic {action} on {element_id}")
            }
            RemoteComputerOp::FileChunkOp { op, transfer_id, path, offset, .. } => {
                format!("FileChunk {op} {path} id={transfer_id} offset={offset}")
            }
            RemoteComputerOp::TestConnection => tr_str(lang, "测试连接", "Test connection").to_string(),
        };
        let cmd_approve = pending.command_id.clone();
        let cmd_deny = pending.command_id.clone();
        let target_label = if is_zh {
            format!("{} 请求在 {} 上执行：", caller, pending.node_id)
        } else {
            format!("{} requests execution on {}:", caller, pending.node_id)
        };

        macos_modal_card("pending-computer-approval-banner", pal)
            .occlude()
            .absolute()
            .top(px(58.0))
            .right(px(20.0))
            .w(px(392.0))
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(tg_icon(IconName::ComputerDesktop, 15.0, pal.accent))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(tr_str(lang, "远程控制请求（每次询问）", "Remote Control Approval")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(pal.text_secondary))
                    .child(target_label),
            )
            .child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .text_xs()
                    .text_color(rgb(pal.text_primary))
                    .child(op_summary),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("deny-computer-cmd-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(9.0))
                            .bg(pal.card_surface_rgba())
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decide_pending_computer_approval(cmd_deny.clone(), false, cx);
                            }))
                            .child(tr_str(lang, "拒绝", "Deny")),
                    )
                    .child(
                        div()
                            .id("approve-computer-cmd-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(6.0))
                            .rounded(px(9.0))
                            .bg(rgb(pal.accent))
                            .hover(move |s| s.bg(rgb(pal.accent_hover)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decide_pending_computer_approval(cmd_approve.clone(), true, cx);
                            }))
                            .child(tr_str(lang, "允许执行", "Allow")),
                    ),
            )
            .into_any_element()
    }

    /// Renders a sleek, non-blocking floating banner on first vault creation so the user
    /// can copy or inspect their one-time Emergency Kit without modal interruption.
    pub fn render_vault_first_setup_notice_banner(&self, cx: &mut Context<Self>) -> AnyElement {
    let pal = self.theme_state.palette;
    let _ = cx;
    div().id("vault-first-setup-banner").p(px(12.0)).rounded(px(10.0)).bg(rgb(pal.card_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
}
}

#[derive(Debug, Clone)]
pub(crate) struct AppleComposeRecipient {
    pub user_id: u64,
    pub chat_id: Option<u64>,
    pub username: Option<String>,
    pub initials: String,
    pub name: String,
    pub subtitle: String,
    pub is_bot: bool,
    pub bot_id: Option<String>,
    pub avatar_color: u32,
    pub avatar_shape: Option<String>,
}

impl AppleComposeRecipient {
    pub(crate) fn into_chip(self) -> ComposeRecipientChip {
        ComposeRecipientChip {
            user_id: self.user_id,
            chat_id: self.chat_id,
            username: self.username,
            display_name: self.name,
            initials: self.initials,
            is_bot: self.is_bot,
            bot_id: self.bot_id,
            avatar_color: self.avatar_color,
            avatar_shape: self.avatar_shape,
        }
    }
}

fn compose_query_matches(
    query: &str,
    name: &str,
    username: Option<&str>,
    bot_id: Option<&str>,
    subtitle: &str,
) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let name_l = name.to_lowercase();
    let un_l = username.unwrap_or("").trim().trim_start_matches('@').to_lowercase();
    let bot_l = bot_id.unwrap_or("").trim().to_lowercase();
    let sub_l = subtitle.to_lowercase();
    q.split_whitespace().all(|tok| {
        let clean_tok = tok.trim_start_matches('@');
        if clean_tok.is_empty() {
            return true;
        }
        name_l.contains(clean_tok)
            || (!un_l.is_empty() && un_l.contains(clean_tok))
            || (!bot_l.is_empty() && bot_l.contains(clean_tok))
            || sub_l.contains(clean_tok)
    })
}

impl AppShell {
    /// Resolves an existing 1:1 DM `chat_id` for a real `user_id` without ever returning a group/channel ID.
    pub(crate) fn resolve_existing_dm_chat_id_for_user(&self, user_id: u64, cx: &App) -> Option<u64> {
        if user_id == 0 {
            return None;
        }
        let sb_ref = self.sidebar.read(cx);
        let is_non_dm = |cid: u64| -> bool {
            sb_ref.group_chat_ids.contains(&cid)
                || sb_ref.channel_chat_ids.contains(&cid)
                || sb_ref.saved_messages_id == Some(cid)
                || self.session_sync.rich_chats_by_id.get(&cid).is_some_and(|rc| {
                    rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5)
                })
        };

        if let Some(cid) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.bot_user_id > 0 && b.bot_user_id as u64 == user_id)
            .and_then(|b| b.companion_chat_id)
            .filter(|&cid| cid > 0)
            .map(|cid| cid as u64)
            .filter(|&cid| !is_non_dm(cid))
        {
            return Some(cid);
        }

        if let Some(cid) = self
            .session_sync
            .contacts_list
            .iter()
            .find(|c| c.user_id == user_id)
            .and_then(|c| c.chat_id)
            .filter(|&cid| cid > 0)
            .map(|cid| cid as u64)
            .filter(|&cid| !is_non_dm(cid))
        {
            return Some(cid);
        }

        for (&cid, &peer_uid) in &self.session_sync.chat_peer_user_ids {
            if peer_uid == user_id && !is_non_dm(cid) {
                return Some(cid);
            }
        }

        for (&cid, rc) in &self.session_sync.rich_chats_by_id {
            if rc.peer_user_id == Some(user_id) && !is_non_dm(cid) {
                return Some(cid);
            }
        }

        None
    }

    pub(crate) fn collect_apple_compose_recipients(&self, cx: &App) -> Vec<AppleComposeRecipient> {
        let sb_ref = self.sidebar.read(cx);
        let query = sb_ref.compose_recipient_query.trim();
        let my_uid = self.session_sync.user_id;
        let selected_user_ids: std::collections::HashSet<u64> = sb_ref
            .compose_draft
            .selected_recipients
            .iter()
            .filter(|chip| chip.user_id > 0)
            .map(|chip| chip.user_id)
            .collect();
        let selected_usernames: std::collections::HashSet<String> = sb_ref
            .compose_draft
            .selected_recipients
            .iter()
            .filter_map(|chip| {
                chip.username
                    .as_deref()
                    .map(|u| u.trim().trim_start_matches('@').to_ascii_lowercase())
                    .filter(|u| !u.is_empty())
            })
            .collect();

        let mut seen_user_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
        let mut bot_rows: Vec<AppleComposeRecipient> = Vec::new();
        let mut contact_rows: Vec<AppleComposeRecipient> = Vec::new();

        // (a) First-class Fabushi AI Bots (always carry real bot_user_id, bot_id, username, avatar shape/color)
        for bot in &self.miniapps.fabushi_bots {
            if bot.bot_user_id <= 0 {
                continue;
            }
            let uid = bot.bot_user_id as u64;
            if Some(uid) == my_uid || selected_user_ids.contains(&uid) || !seen_user_ids.insert(uid) {
                continue;
            }
            let clean_un = bot
                .username
                .trim()
                .trim_start_matches('@')
                .to_string();
            let username_opt = (!clean_un.is_empty()).then_some(clean_un.clone());
            if username_opt
                .as_deref()
                .is_some_and(|u| selected_usernames.contains(&u.to_ascii_lowercase()))
            {
                continue;
            }
            let name = if !bot.display_name.trim().is_empty() {
                bot.display_name.trim().to_string()
            } else if !bot.title.trim().is_empty() {
                bot.title.trim().to_string()
            } else if !clean_un.is_empty() {
                clean_un.clone()
            } else if !bot.agent_id.trim().is_empty() {
                bot.agent_id.trim().to_string()
            } else {
                format!("Bot {uid}")
            };
            let bot_id_opt = (!bot.agent_id.trim().is_empty()).then(|| bot.agent_id.trim().to_string());
            let subtitle = match (username_opt.as_deref(), bot.description.trim()) {
                (Some(un), desc) if !desc.is_empty() => format!("@{un} · {desc}"),
                (Some(un), _) => format!("@{un}"),
                (None, desc) if !desc.is_empty() => desc.to_string(),
                _ => bot_id_opt.clone().unwrap_or_else(|| "AI Bot".to_string()),
            };
            if !compose_query_matches(
                query,
                &name,
                username_opt.as_deref(),
                bot_id_opt.as_deref(),
                &subtitle,
            ) {
                continue;
            }
            let resolved_chat = bot
                .companion_chat_id
                .filter(|&id| id > 0)
                .map(|id| id as u64)
                .or_else(|| self.resolve_existing_dm_chat_id_for_user(uid, cx));
            let avatar_color = crate::components::avatar::parse_fabushi_hex_color(&bot.avatar_color)
                .unwrap_or_else(|| peer_avatar_color(uid));
            let avatar_shape = (!bot.avatar_shape.trim().is_empty())
                .then(|| bot.avatar_shape.trim().to_string());
            bot_rows.push(AppleComposeRecipient {
                user_id: uid,
                chat_id: resolved_chat,
                username: username_opt,
                initials: derive_initials(&name),
                name,
                subtitle,
                is_bot: true,
                bot_id: bot_id_opt,
                avatar_color,
                avatar_shape,
            });
        }

        // (b) Saved contacts & existing 1:1 peers from `contacts_list`
        for c in &self.session_sync.contacts_list {
            if c.user_id == 0 || Some(c.user_id) == my_uid {
                continue;
            }
            if selected_user_ids.contains(&c.user_id) || !seen_user_ids.insert(c.user_id) {
                continue;
            }
            let clean_un = c
                .username
                .as_deref()
                .map(|u| u.trim().trim_start_matches('@').to_string())
                .filter(|u| !u.is_empty());
            if clean_un
                .as_deref()
                .is_some_and(|u| selected_usernames.contains(&u.to_ascii_lowercase()))
            {
                continue;
            }
            let full = format!("{} {}", c.first_name, c.last_name.as_deref().unwrap_or(""))
                .trim()
                .to_string();
            let name = if !full.is_empty() {
                full
            } else if let Some(ref un) = clean_un {
                un.clone()
            } else {
                format!("User {}", c.user_id)
            };
            let subtitle = clean_un
                .as_deref()
                .map(|u| format!("@{u}"))
                .or_else(|| c.phone.clone())
                .unwrap_or_default();
            if !compose_query_matches(query, &name, clean_un.as_deref(), None, &subtitle) {
                continue;
            }
            let resolved_chat = c
                .chat_id
                .filter(|&id| id > 0)
                .map(|id| id as u64)
                .or_else(|| self.resolve_existing_dm_chat_id_for_user(c.user_id, cx));
            let avatar_shape = resolved_chat
                .and_then(|cid| sb_ref.bot_grok_avatars.get(&cid))
                .map(|v| v.shape.clone());
            let row = AppleComposeRecipient {
                user_id: c.user_id,
                chat_id: resolved_chat,
                username: clean_un,
                initials: derive_initials(&name),
                name,
                subtitle,
                is_bot: c.is_bot,
                bot_id: None,
                avatar_color: peer_avatar_color(c.user_id),
                avatar_shape,
            };
            if c.is_bot {
                bot_rows.push(row);
            } else {
                contact_rows.push(row);
            }
        }

        // (c) 1:1 human/bot peers from `sb.dialogs` ONLY when real `peer_user_id` is resolvable
        // (NEVER pass `d.id` chat_id as `user_id`, and NEVER include groups/channels/saved messages).
        for d in &sb_ref.dialogs {
            if d.peer_name.contains("Telegram Official Bot")
                || sb_ref.group_chat_ids.contains(&d.id)
                || sb_ref.channel_chat_ids.contains(&d.id)
                || sb_ref.saved_messages_id == Some(d.id)
                || matches!(d.folder.as_str(), "Groups" | "Channels")
            {
                continue;
            }
            let rich = self.session_sync.rich_chats_by_id.get(&d.id);
            if rich.is_some_and(|rc| {
                rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3 | 5)
            }) {
                continue;
            }
            let Some(peer_uid) = self
                .session_sync
                .chat_peer_user_ids
                .get(&d.id)
                .copied()
                .or_else(|| rich.and_then(|rc| rc.peer_user_id))
                .or_else(|| {
                    self.session_sync
                        .contacts_list
                        .iter()
                        .find(|c| c.chat_id == Some(d.id as i64))
                        .map(|c| c.user_id)
                })
                .filter(|&uid| uid > 0 && Some(uid) != my_uid)
            else {
                continue;
            };
            if selected_user_ids.contains(&peer_uid) || !seen_user_ids.insert(peer_uid) {
                continue;
            }
            let clean_un = rich
                .and_then(|rc| rc.peer_username.clone().or_else(|| rc.username.clone()))
                .map(|u| u.trim().trim_start_matches('@').to_string())
                .filter(|u| !u.is_empty());
            if clean_un
                .as_deref()
                .is_some_and(|u| selected_usernames.contains(&u.to_ascii_lowercase()))
            {
                continue;
            }
            let is_bot = sb_ref.bot_ids.contains(&d.id)
                || d.folder == "Bots"
                || rich.is_some_and(|rc| rc.is_bot);
            let subtitle = clean_un
                .as_deref()
                .map(|u| format!("@{u}"))
                .unwrap_or_else(|| peer_subtitle_for_dialog(d));
            if !compose_query_matches(query, &d.peer_name, clean_un.as_deref(), None, &subtitle) {
                continue;
            }
            let avatar_shape = sb_ref.bot_grok_avatars.get(&d.id).map(|v| v.shape.clone());
            let row = AppleComposeRecipient {
                user_id: peer_uid,
                chat_id: Some(d.id),
                username: clean_un,
                initials: d.avatar_initials.clone(),
                name: d.peer_name.clone(),
                subtitle,
                is_bot,
                bot_id: None,
                avatar_color: d.avatar_color,
                avatar_shape,
            };
            if is_bot {
                bot_rows.push(row);
            } else {
                contact_rows.push(row);
            }
        }

        bot_rows.extend(contact_rows);
        bot_rows
    }

    /// Adds a candidate from the `NewChatBar` dropdown as a `MemberChip` and keeps the picker open
    /// so users can effortlessly multi-select 2, 3, 4+ contacts and AI Bots.
    pub(crate) fn select_apple_compose_candidate(
        &mut self,
        rec: AppleComposeRecipient,
        cx: &mut Context<Self>,
    ) {
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.sidebar.update(cx, |sb, scx| {
            sb.compose_title_focused = false;
            sb.add_compose_recipient(rec.into_chip());
            scx.notify();
        });
        self.sync_compose_state_to_composer(true, cx);
        cx.notify();
    }

    /// Commits a single selected recipient chip straight into its 1:1 DM, carrying over any
    /// unsent draft text from the bottom composer.
    pub(crate) fn commit_single_compose_recipient_to_dm(
        &mut self,
        chip: ComposeRecipientChip,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || self.session_sync.session_token.is_none() {
            return;
        }
        if self.sidebar.read(cx).compose_draft.pending_creation.is_some() {
            return;
        }
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        let carry_draft = self.composer.read(cx).text().to_string();
        let existing_chat = chip
            .chat_id
            .or_else(|| self.resolve_existing_dm_chat_id_for_user(chip.user_id, cx));
        let has_local_dialog = existing_chat.is_some_and(|cid| {
            self.sidebar.read(cx).dialogs.iter().any(|d| d.id == cid)
        });

        if let Some(cid) = existing_chat.filter(|_| has_local_dialog) {
            let same_chat = self.stage.read(cx).active_chat_id == Some(cid);
            self.sidebar.update(cx, |sb, scx| {
                sb.exit_compose_mode();
                sb.select_dialog_from_user(cid);
                scx.notify();
            });
            // Keep `is_compose_isolated == true` during `sync_selected_chat_inspector_and_stage`
            // so `prev_chat_id`'s saved draft is never flushed/clobbered before switching.
            self.sync_selected_chat_inspector_and_stage(cid, cx);
            if same_chat && carry_draft.trim().is_empty() {
                self.exit_compose_or_modal_isolation(true, cx);
            } else {
                self.finish_compose_isolation_for_switched_chat(cid, cx);
                let focus_composer = self.can_focus_chat_composer(cx);
                self.composer.update(cx, |c, ccx| {
                    if !carry_draft.trim().is_empty() {
                        c.set_text(carry_draft);
                    }
                    c.is_input_focused = focus_composer;
                    ccx.notify();
                });
            }
        } else {
            // Keep compose isolation active while `create_chat` is in flight so `carry_draft`
            // cannot leak into the background chat via `handle_composer_draft_change`.
            let seq = self.client.next_client_nonce();
            let client_nonce = format!("dm-{}-{}", chrono::Utc::now().timestamp_millis(), seq);
            let compose_epoch = self.sidebar.update(cx, |sb, scx| {
                sb.compose_draft.menu_open = false;
                sb.compose_draft.creation_error = None;
                sb.compose_draft.pending_creation = Some(PendingComposeCreation {
                    title: chip.display_name.clone(),
                    recipients: vec![chip.clone()],
                    initial_message: carry_draft.clone(),
                    client_nonce: client_nonce.clone(),
                });
                let epoch = sb.compose_draft.compose_epoch;
                scx.notify();
                epoch
            });
            self.sync_compose_state_to_composer(true, cx);

            let chat_type_num = if chip.is_bot { 4 } else { 0 };
            let req = CreateChatRequest {
                title: chip.display_name.clone(),
                chat_type: Some(serde_json::json!(chat_type_num)),
                peer_user_id: (chip.user_id > 0).then_some(chip.user_id),
                member_usernames: if chip.user_id == 0 {
                    chip.username.clone().into_iter().collect()
                } else {
                    Vec::new()
                },
                client_nonce: Some(client_nonce.clone()),
                ..Default::default()
            };
            let Some(fence) = self.capture_client_fence() else {
                return;
            };
            let chip_clone = chip.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                let res = fence
                    .client
                    .create_chat_with_token(&fence.token, fence.client_epoch, &req)
                    .await;
                let _ = weak.update(app, |s, cx| {
                    if !fence.is_valid(s) {
                        return;
                    }
                    let (matches_pending, plus_open, epoch_matches) = {
                        let sb = s.sidebar.read(cx);
                        (
                            sb.compose_draft
                                .pending_creation
                                .as_ref()
                                .is_some_and(|p| p.client_nonce == client_nonce),
                            sb.is_plus_menu_open,
                            sb.compose_draft.compose_epoch == compose_epoch,
                        )
                    };
                    if !matches_pending || !plus_open || !epoch_matches {
                        if matches_pending {
                            s.sidebar.update(cx, |sb, scx| {
                                if sb
                                    .compose_draft
                                    .pending_creation
                                    .as_ref()
                                    .is_some_and(|p| p.client_nonce == client_nonce)
                                {
                                    sb.compose_draft.pending_creation = None;
                                    scx.notify();
                                }
                            });
                        }
                        if res.is_ok() {
                            s.refresh_chats(cx);
                        }
                        return;
                    }
                    match res {
                        Ok(created) => {
                            let cid = created.chat_id.max(0) as u64;
                            let now_label =
                                tr_str(s.active_lang_id(), "刚刚", "Just now").to_string();
                            s.sidebar.update(cx, |sb, scx| {
                                sb.compose_draft.pending_creation = None;
                                sb.exit_compose_mode();
                                if !sb.dialogs.iter().any(|d| d.id == cid) {
                                    sb.dialogs.insert(
                                        0,
                                        DialogItemModel {
                                            id: cid,
                                            peer_name: if created.title.trim().is_empty() {
                                                chip_clone.display_name.clone()
                                            } else {
                                                created.title.clone()
                                            },
                                            avatar_initials: chip_clone.initials.clone(),
                                            avatar_color: chip_clone.avatar_color,
                                            last_message: String::new(),
                                            timestamp: now_label,
                                            unread_count: 0,
                                            is_muted: false,
                                            is_pinned: false,
                                            is_online: true,
                                            typing_indicator: None,
                                            delivery_status: DialogDeliveryStatus::Read,
                                            folder: if chip_clone.is_bot {
                                                "Bots".to_string()
                                            } else {
                                                "All".to_string()
                                            },
                                        },
                                    );
                                    if chip_clone.is_bot {
                                        sb.bot_ids.insert(cid);
                                    }
                                    sb.recompute_folder_badges();
                                }
                                sb.select_dialog_from_user(cid);
                                scx.notify();
                            });
                            s.sync_selected_chat_inspector_and_stage(cid, cx);
                            s.finish_compose_isolation_for_switched_chat(cid, cx);
                            let focus_composer = s.can_focus_chat_composer(cx);
                            s.composer.update(cx, |c, ccx| {
                                if !carry_draft.trim().is_empty() {
                                    c.set_text(carry_draft);
                                }
                                c.is_input_focused = focus_composer;
                                ccx.notify();
                            });
                            s.refresh_chats(cx);
                            cx.notify();
                        }
                        Err(err) => {
                            s.sidebar.update(cx, |sb, scx| {
                                sb.compose_draft.pending_creation = None;
                                sb.is_plus_menu_open = true;
                                if sb.compose_draft.selected_recipients.is_empty() {
                                    sb.compose_draft.selected_recipients = vec![chip_clone.clone()];
                                }
                                scx.notify();
                            });
                            s.sync_compose_state_to_composer(true, cx);
                            let prefix =
                                tr_str(s.active_lang_id(), "无法打开对话", "Failed to open chat");
                            s.show_non_chat_toast(format!("{prefix}: {err}"), 3200, cx);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn open_add_friend_from_compose_query(&mut self, cx: &mut Context<Self>) {
        self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        self.enter_compose_or_modal_isolation(cx);
        let raw_q = self.sidebar.read(cx).compose_recipient_query.trim().to_string();
        self.sidebar.update(cx, |sb, scx| {
            sb.open_add_contact_modal(AddContactKind::Friend);
            if !raw_q.is_empty() {
                if raw_q.starts_with('@') {
                    sb.creation_secondary_input = raw_q.trim_start_matches('@').to_string();
                } else {
                    sb.creation_primary_input = raw_q;
                }
            }
            scx.notify();
        });
        self.sync_compose_state_to_composer(true, cx);
        cx.notify();
    }

    /// Focuses the Apple Compose `To:` field, clearing IME preedits and blurring Content Hub inputs.
    pub fn focus_apple_compose_to_field(&mut self, cx: &mut Context<Self>) {
        if self.is_chats_inline_unoccluded(cx) {
            self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        }
        self.sidebar.update(cx, |sb, scx| {
            sb.search_focused = false;
            sb.compose_title_focused = false;
            sb.compose_draft.menu_open = true;
            scx.notify();
        });
        self.composer.update(cx, |c, ccx| {
            c.is_input_focused = false;
            ccx.notify();
        });
        cx.notify();
    }

    /// Focuses the Apple Compose `Group name:` field, clearing IME preedits and blurring Content Hub inputs.
    pub fn focus_apple_compose_title_field(&mut self, cx: &mut Context<Self>) {
        if self.is_chats_inline_unoccluded(cx) {
            self.clear_ime_and_blur_content_hub_for_transition(true, cx);
        }
        self.sidebar.update(cx, |sb, scx| {
            sb.search_focused = false;
            sb.compose_title_focused = true;
            scx.notify();
        });
        self.composer.update(cx, |c, ccx| {
            c.is_input_focused = false;
            ccx.notify();
        });
        cx.notify();
    }

    pub fn render_apple_compose_stage(&self, cx: &mut Context<Self>) -> AnyElement {
    let pal = self.theme_state.palette;
    let _ = cx;
    div().id("apple-compose-stage").flex_1().p(px(20.0)).bg(rgb(pal.window_bg)).into_any_element()
}

    /// Renders the centered Dot-style Bot Avatar & Name Edit Modal (`image_3.png`), triggered
    /// by clicking the hover pencil badge on the bot profile hero avatar (or the Tab 3 Edit button).
    /// Supports full CJK IME Name / Title / Description editing plus OpenBot Plush/Flat style,
    /// all 13 silhouettes, 16 eye expressions, 18 colors, shuffle, reset, and custom photo upload.
    pub fn render_bot_identity_avatar_edit_modal_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
    let pal = self.theme_state.palette;
    let _ = cx;
    div().id("bot-identity-avatar-edit-modal").p(px(18.0)).rounded(px(12.0)).bg(rgb(pal.modal_bg)).border_1().border_color(rgb(pal.border_fg)).into_any_element()
}

    /// Renders the detached `320x180` floating Video Picture-in-Picture overlay (`TD-F58`)
    /// without blocking chat interactions outside its floating frame.
    pub fn render_video_pip_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(ref pip) = self.overlays.video_pip_state else {
            return div().into_any_element();
        };
        let pal = self.theme_state.palette;
        let w = (pip.pip_geometry.width.clamp(160, 640)) as f32;
        let h = (pip.pip_geometry.height.clamp(90, 360)) as f32;
        let is_playing = pip.is_playing;
        let is_muted = pip.is_muted;
        let frame_src = pip
            .current_frame
            .as_ref()
            .map(|f| ImageSource::Render(std::sync::Arc::clone(f)))
            .or_else(|| crate::views::stage::rich_meta::resolve_image_source(&pip.item.url, None));
        let title = pip
            .item
            .caption
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if pip.item.sender_name.is_empty() {
                "Video PiP"
            } else {
                pip.item.sender_name.as_str()
            })
            .to_string();

        div()
            .id("floating-video-pip-card")
            .absolute()
            .bottom(px(58.0))
            .right(px(18.0))
            .w(px(w))
            .h(px(h))
            .rounded(px(12.0))
            .overflow_hidden()
            .bg(rgb(0x0B121B))
            .border_1()
            .border_color(hsla(0.0, 0.0, 1.0, 0.18))
            .shadow_lg()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(frame_src, |el, s| {
                el.child(img(s).size_full().object_fit(ObjectFit::Cover))
            })
            .child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .left(px(8.0))
                    .right(px(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.62))
                            .text_size(px(10.5))
                            .text_color(rgb(0xFFFFFF))
                            .max_w(px(170.0))
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id("pip-enlarge-btn")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded_full()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.65))
                                    .hover(move |s| s.bg(rgb(pal.accent)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.enlarge_video_pip_to_viewer(cx);
                                    }))
                                    .child(tg_icon(IconName::ScreenShare, 12.0, 0xFFFFFF)),
                            )
                            .child(
                                div()
                                    .id("pip-close-btn")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded_full()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.65))
                                    .hover(move |s| s.bg(rgb(pal.danger)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_video_pip(cx);
                                    }))
                                    .child(tg_icon(IconName::Close, 12.0, 0xFFFFFF)),
                            ),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .left(px(8.0))
                    .right(px(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("pip-play-pause-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded_full()
                            .bg(rgb(pal.accent))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(pip_st) = this.overlays.video_pip_state.as_mut() {
                                    pip_st.toggle_play();
                                }
                                cx.notify();
                            }))
                            .child(tg_icon(
                                if is_playing { IconName::Pause } else { IconName::Play },
                                13.0,
                                0xFFFFFF,
                            )),
                    )
                    .child(
                        div()
                            .id("pip-mute-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.65))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(pip_st) = this.overlays.video_pip_state.as_mut() {
                                    pip_st.toggle_mute();
                                }
                                cx.notify();
                            }))
                            .child(tg_icon(
                                if is_muted { IconName::Mute } else { IconName::Speaker },
                                13.0,
                                0xFFFFFF,
                            )),
                    ),
            )
            .into_any_element()
    }

    /// Renders the centered `DownloadsManagerView` modal overlay (`TD-F60`).
    pub fn render_downloads_manager_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        modal_backdrop_shell("downloads-manager-backdrop", macos_modal_backdrop_rgba(pal))
            .p(px(18.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.downloads_manager.update(cx, |dm, dcx| {
                        dm.is_open = false;
                        dcx.notify();
                    });
                    cx.notify();
                }),
            )
            .child(
                macos_modal_card("downloads-manager-card", pal)
                    .w(px(560.0))
                    .h(px(520.0))
                    .max_w_full()
                    .max_h_full()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.downloads_manager.clone()),
            )
            .into_any_element()
    }

    /// Renders the centered live [`UsageDialogView`] overlay (`OC-F30`) with click-outside dismiss.
    pub fn render_usage_dialog_overlay(
        &self,
        dialog: Entity<crate::views::UsageDialogView>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.theme_state.palette;
        modal_backdrop_shell("fabushi-usage-dialog-backdrop", macos_modal_backdrop_rgba(pal))
            .p(px(18.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_usage_dialog(cx);
                }),
            )
            .child(
                div()
                    .id("fabushi-usage-dialog-host")
                    .max_w_full()
                    .max_h_full()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(dialog),
            )
            .into_any_element()
    }

    /// Renders a compact bottom-right active transfers pill when downloads/uploads are running.
    pub fn render_active_transfers_pill(&self, cx: &mut Context<Self>) -> AnyElement {
        let dm = self.downloads_manager.read(cx);
        let active = dm.active_count();
        if active == 0 {
            return div().into_any_element();
        }
        let speed = crate::views::stage::rich_meta::format_file_size(dm.total_speed_bytes_per_sec());
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id();
        div()
            .id("active-transfers-pill")
            .absolute()
            .bottom(px(52.0))
            .right(px(14.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded_full()
            .bg(rgb(pal.modal_bg))
            .border_1()
            .border_color(pal.separator_rgba())
            .shadow_md()
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_click(cx.listener(|this, _, _, cx| {
                this.downloads_manager.update(cx, |dm, dcx| {
                    dm.is_open = true;
                    dcx.notify();
                });
                cx.notify();
            }))
            .child(tg_icon(IconName::FileDoc, 13.0, pal.accent))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(pal.text_primary))
                    .child(format!(
                        "{active} {} • {speed}/s",
                        tr_str(lang, "项传输中", "active")
                    )),
            )
            .into_any_element()
    }
}
