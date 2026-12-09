//! Fabushi Remote Hub fixed 200px left navigation sidebar with honest host status and pinned footer.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::{ComputerNodeKind, TailnetRelayMode};

use super::render_toggle_pill;
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    cached_permissions_snapshot, request_permissions_refresh,
};
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersPage, SettingsComputersSections, SettingsComputersTab,
};

impl SettingsComputersSections {
    /// Renders the 200px full-height Fabushi Remote Hub left navigation rail with honest host
    /// status subtitle, accurate device counts, and always-visible pinned safety footer.
    pub(crate) fn render_hub_sidebar(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_dark = pal.mode.is_dark();
        let sidebar_bg = if is_dark { 0x12151B } else { 0xF5F7FA };
        let nav_hover = if is_dark { 0x1C212B } else { 0xEAEFF6 };
        let nav_active_bg =
            TdesktopThemePalette::rgba_with_alpha(pal.accent, if is_dark { 0.16 } else { 0.11 });

        let remote_nodes: Vec<_> = self
            .computers
            .iter()
            .filter(|c| !(c.kind == ComputerNodeKind::LocalDevice && c.is_current_device))
            .collect();
        let remote_online = remote_nodes
            .iter()
            .filter(|c| self.is_node_online(c))
            .count();
        let remote_total = remote_nodes.len();
        let cloud_total = self
            .computers
            .iter()
            .filter(|c| c.kind == ComputerNodeKind::CloudServer)
            .count();
        let mcp_count = self.mcp_grants.len();
        let allow_remote = self.assist_config.as_ref().map_or(true, |c| c.allow_assist);
        let active_controlled_count = self
            .active_sessions
            .iter()
            .filter(|s| s.consent_status.as_deref() != Some("pending_host_consent"))
            .count();

        let ts = self.tailnet_status.as_ref();
        let ts_running = ts.is_some_and(|s| s.running);
        let has_direct_p2p = ts.is_some_and(|s| {
            s.peers
                .iter()
                .any(|p| p.online && p.relay_mode == TailnetRelayMode::DirectUdp)
        });
        let ts_ip_raw = ts
            .map(|s| s.tailnet_ip.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.computers
                    .iter()
                    .find(|c| c.is_current_device)
                    .and_then(|c| c.tailnet_ip.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");
        let ts_ip_display = if ts_ip_raw.is_empty() { "--" } else { ts_ip_raw };
        let ts_ip_copy = ts_ip_raw.to_string();

        // Honest host status subtitle (NEVER raw account display name like "121 · 在线").
        let (host_dot_color, host_status_sub): (u32, String) = if active_controlled_count > 0 {
            (
                pal.danger,
                if lang.starts_with("zh") {
                    format!("被控中 · {active_controlled_count} 个会话")
                } else {
                    format!("Controlled · {active_controlled_count} active")
                },
            )
        } else if !allow_remote {
            (
                0xF59E0B,
                tr_str(lang, "远控已暂停", "Remote Paused").to_string(),
            )
        } else if self.remote_kill_switch_engaged {
            (
                0xF59E0B,
                tr_str(lang, "远控已紧急断开", "Remote Halted").to_string(),
            )
        } else if has_direct_p2p {
            (
                pal.success,
                tr_str(lang, "本机就绪 · Tailnet P2P", "Host Ready · Tailnet P2P").to_string(),
            )
        } else if ts_running {
            let sub = match ts.and_then(|s| s.derp_rtt_ms) {
                Some(ms) => {
                    if lang.starts_with("zh") {
                        format!("本机就绪 · DERP {ms}ms")
                    } else {
                        format!("Host Ready · DERP {ms}ms")
                    }
                }
                None => tr_str(lang, "本机就绪 · DERP 中继", "Host Ready · DERP Relay").to_string(),
            };
            (pal.success, sub)
        } else {
            (
                pal.accent,
                tr_str(lang, "本机就绪 · 组网中", "Host Ready · Syncing").to_string(),
            )
        };

        let ts_mode_short = if has_direct_p2p {
            "P2P"
        } else if ts_running {
            match ts.and_then(|s| s.derp_rtt_ms) {
                Some(_) => "DERP",
                None => "Mesh",
            }
        } else {
            tr_str(lang, "连接中", "Syncing")
        };

        let devices_badge = if remote_total > 0 {
            Some(format!("{remote_online}/{remote_total}"))
        } else {
            None
        };
        let cloud_badge = (cloud_total > 0).then(|| cloud_total.to_string());
        let mcp_badge = (mcp_count > 0).then(|| mcp_count.to_string());

        let mac_perm_snap = if cfg!(target_os = "macos") {
            Some(cached_permissions_snapshot())
        } else {
            None
        };

        let nav_items: [(SettingsComputersTab, &'static str, IconName, &str, Option<String>); 4] = [
            (
                SettingsComputersTab::MyDevices,
                "sc-tab-my-devices",
                IconName::ComputerDesktop,
                tr_str(lang, "我的设备", "My Devices"),
                devices_badge,
            ),
            (
                SettingsComputersTab::RemoteAssist,
                "sc-tab-remote-assist",
                IconName::ScreenShare,
                tr_str(lang, "远程协助", "Remote Assist"),
                None,
            ),
            (
                SettingsComputersTab::CloudComputers,
                "sc-tab-cloud",
                IconName::FolderWork,
                tr_str(lang, "云电脑", "Cloud PCs"),
                cloud_badge,
            ),
            (
                SettingsComputersTab::AiMcpHub,
                "sc-tab-ai-mcp",
                IconName::BotRobot,
                tr_str(lang, "AI & MCP", "AI & MCP"),
                mcp_badge,
            ),
        ];

        div()
            .id("fabushi-remote-sidebar")
            .w(px(200.0))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(sidebar_bg))
            .border_r_1()
            .border_color(pal.separator_rgba())
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .px(px(14.0))
                            .pt(px(16.0))
                            .pb(px(12.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w(px(34.0))
                                    .h(px(34.0))
                                    .flex_shrink_0()
                                    .rounded(px(10.0))
                                    .bg(linear_gradient(
                                        135.0,
                                        linear_color_stop(rgb(pal.accent), 0.0),
                                        linear_color_stop(rgb(pal.accent_hover), 1.0),
                                    ))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(tg_icon(IconName::ComputerDesktop, 17.5, 0xFFFFFF)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .truncate()
                                            .child(tr_str(
                                                lang,
                                                "Fabushi 远程控制",
                                                "Fabushi Remote",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .child(
                                                div()
                                                    .w(px(6.5))
                                                    .h(px(6.5))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(rgb(host_dot_color)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(pal.text_secondary))
                                                    .truncate()
                                                    .child(host_status_sub),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .children(nav_items.into_iter().map(
                                |(tab, id, icon, label, badge)| {
                                    let active = self.page == SettingsComputersPage::Overview
                                        && self.overview_tab == tab;
                                    let fg = if active { pal.accent } else { pal.text_primary };
                                    let icon_fg = if active { pal.accent } else { pal.icon_fg };
                                    div()
                                        .id(id)
                                        .relative()
                                        .cursor_pointer()
                                        .h(px(38.0))
                                        .px(px(11.0))
                                        .rounded(px(9.0))
                                        .when(active, |el| el.bg(nav_active_bg))
                                        .hover(move |s| {
                                            if active { s } else { s.bg(rgb(nav_hover)) }
                                        })
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.page = SettingsComputersPage::Overview;
                                                this.set_overview_tab(tab);
                                                cx.notify();
                                            }),
                                        )
                                        .when(active, |el| {
                                            el.child(
                                                div()
                                                    .absolute()
                                                    .left(px(0.0))
                                                    .top(px(9.0))
                                                    .bottom(px(9.0))
                                                    .w(px(3.0))
                                                    .rounded_r(px(3.0))
                                                    .bg(rgb(pal.accent)),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(9.0))
                                                .child(tg_icon(icon, 15.0, icon_fg))
                                                .child(
                                                    div()
                                                        .text_size(px(12.5))
                                                        .font_weight(if active {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(rgb(fg))
                                                        .child(label),
                                                ),
                                        )
                                        .when_some(badge, |row, cnt| {
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(if active {
                                                        TdesktopThemePalette::rgba_with_alpha(
                                                            pal.accent,
                                                            0.18,
                                                        )
                                                    } else {
                                                        TdesktopThemePalette::rgba_with_alpha(
                                                            pal.text_secondary,
                                                            0.14,
                                                        )
                                                    })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(if active {
                                                        pal.accent
                                                    } else {
                                                        pal.text_secondary
                                                    }))
                                                    .child(cnt),
                                            )
                                        })
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .p(px(10.0))
                    .border_t_1()
                    .border_color(pal.separator_rgba())
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .when(active_controlled_count > 0, |col| {
                        col.child(
                            div()
                                .id("sc-disconnect-all-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(7.5))
                                .rounded(px(9.0))
                                .bg(rgb(pal.danger))
                                .hover(|s| s.opacity(0.9))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_event = Some(
                                            SettingsComputersEvent::DisconnectAllRemoteControl,
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .w(px(6.5))
                                        .h(px(6.5))
                                        .rounded_full()
                                        .bg(rgb(0xFFFFFF)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(if lang.starts_with("zh") {
                                            format!("断开所有远控 ({active_controlled_count})")
                                        } else {
                                            format!("Disconnect All ({active_controlled_count})")
                                        }),
                                ),
                        )
                    })
                    .when(self.remote_kill_switch_engaged && allow_remote, |col| {
                        col.child(
                            div()
                                .id("sc-resume-remote-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(7.5))
                                .rounded(px(9.0))
                                .bg(rgb(pal.accent))
                                .hover(|s| s.bg(rgb(pal.accent_hover)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.remote_kill_switch_engaged = false;
                                        this.pending_event =
                                            Some(SettingsComputersEvent::ResumeRemoteControl);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .child(tr_str(lang, "恢复远程控制", "Resume Remote Control")),
                                ),
                        )
                    })
                    .child({
                        let local_ai_on = self.local_ai_control_enabled;
                        div()
                            .id("fabushi-sidebar-allow-local-ai-toggle")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(7.5))
                            .rounded(px(9.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(nav_hover)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let next = !local_ai_on;
                                    this.local_ai_control_enabled = next;
                                    this.pending_event = Some(
                                        SettingsComputersEvent::SetLocalAiControlEnabled(next),
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(lang, "本机 AI 控制", "Local AI Control")),
                            )
                            .child(render_toggle_pill(local_ai_on, pal))
                    })
                    .child(
                        div()
                            .id("fabushi-sidebar-allow-remote-toggle")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(7.5))
                            .rounded(px(9.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(nav_hover)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let next = !allow_remote;
                                    if let Some(c) = this.assist_config.as_mut() {
                                        c.allow_assist = next;
                                    }
                                    if next {
                                        this.remote_kill_switch_engaged = false;
                                    }
                                    this.pending_event =
                                        Some(SettingsComputersEvent::SetAssistAllow(next));
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(lang, "允许远控本机", "Allow Remote")),
                            )
                            .child(render_toggle_pill(allow_remote, pal)),
                    )
                    .child(
                        div()
                            .id("fabushi-sidebar-tailnet-pill")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(7.5))
                            .rounded(px(9.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(nav_hover)))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if !ts_ip_copy.is_empty() {
                                        this.emit_copy_text("Tailnet IP", &ts_ip_copy, cx);
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.5))
                                            .child(
                                                div()
                                                    .w(px(6.5))
                                                    .h(px(6.5))
                                                    .rounded_full()
                                                    .bg(rgb(if ts_running {
                                                        pal.success
                                                    } else {
                                                        pal.accent
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(pal.text_primary))
                                                    .child(format!("Tailnet · {ts_mode_short}")),
                                            ),
                                    )
                                    .when(!ts_ip_raw.is_empty(), |row| {
                                        row.child(tg_icon(IconName::Copy, 11.0, pal.text_secondary))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .truncate()
                                    .child(ts_ip_display.to_string()),
                            ),
                    )
                    .when_some(mac_perm_snap, |col, snap| {
                        let ready = snap.all_ready();
                        let pill_color = if ready { pal.success } else { 0xF59E0B };
                        col.child(
                            div()
                                .id("fabushi-sidebar-perm-pill")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(9.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(
                                    pill_color,
                                    if ready { 0.10 } else { 0.15 },
                                ))
                                .border_1()
                                .border_color(TdesktopThemePalette::rgba_with_alpha(
                                    pill_color,
                                    0.32,
                                ))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.permission_modal_open = true;
                                        request_permissions_refresh(true);
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.5))
                                        .child(tg_icon(
                                            if ready {
                                                IconName::SelectCheck
                                            } else {
                                                IconName::Lock
                                            },
                                            11.5,
                                            pill_color,
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(pill_color))
                                                .child(if ready {
                                                    tr_str(lang, "系统权限已就绪", "Permissions OK")
                                                } else if snap.screen_state.needs_restart() {
                                                    tr_str(lang, "需重启以生效", "Restart Needed")
                                                } else {
                                                    tr_str(lang, "开启系统权限", "Grant Permissions")
                                                }),
                                        ),
                                )
                                .child(tg_icon(IconName::ChevronRight, 11.0, pill_color)),
                        )
                    }),
            )
            .into_any_element()
    }
}
