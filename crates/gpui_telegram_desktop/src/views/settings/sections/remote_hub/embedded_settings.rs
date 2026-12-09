//! Clean native Settings -> This Computer -> Computers page (embedded inside Settings modal).
//! Zero nested sidebar, zero duplicate close button, zero trapped inner scroll.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::{
    ComputerNodeKind, ComputerRunPolicy, TailnetRelayMode, UpdateComputerPolicyRequest,
};

use super::{policy_description, render_toggle_pill};
use crate::components::macos_permission_modal::render_permission_rows_card;
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    cached_permissions_snapshot, hide_drag_hud, request_permissions_refresh,
};
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections,
};
use crate::views::settings::settings_theme_ui::{settings_card, settings_subsection_title};

impl SettingsComputersSections {
    /// Renders the clean native Settings page when `!self.standalone_mode`:
    /// 1. Hero launch card ("Open Fabushi Remote Hub ->")
    /// 2. Local Host Security card (Allow Remote toggle, RunPolicy selector, macOS permissions)
    /// 3. Tailnet Mesh quick status card
    pub(crate) fn render_embedded_settings_page(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let allow_remote = self.assist_config.as_ref().map_or(true, |c| c.allow_assist);
        let current_local = self
            .computers
            .iter()
            .find(|c| c.kind == ComputerNodeKind::LocalDevice && c.is_current_device);
        let remote_online = self
            .computers
            .iter()
            .filter(|c| !(c.kind == ComputerNodeKind::LocalDevice && c.is_current_device))
            .filter(|c| self.is_node_online(c))
            .count();
        let remote_total = self
            .computers
            .iter()
            .filter(|c| !(c.kind == ComputerNodeKind::LocalDevice && c.is_current_device))
            .count();

        let current_policy = current_local
            .map(|c| c.run_policy)
            .unwrap_or(ComputerRunPolicy::AskEveryTime);
        let current_node_id = current_local.map(|c| c.node_id.clone());
        let host_name = current_local
            .map(|c| c.display_name.clone())
            .unwrap_or_else(|| tr_str(lang, "本机", "This Computer").to_string());

        let hero_sub = if lang.starts_with("zh") {
            format!(
                "集中管理全部同账号设备、云电脑、远程协助与 AI MCP 授权（当前 {remote_online}/{remote_total} 台远程设备在线）"
            )
        } else {
            format!(
                "Manage account devices, Cloud PCs, Remote Assist, and AI MCP grants ({remote_online}/{remote_total} remote online)"
            )
        };

        let policies = [
            ComputerRunPolicy::AskEveryTime,
            ComputerRunPolicy::AllowReadOnly,
            ComputerRunPolicy::AlwaysAllowAuthorized,
            ComputerRunPolicy::Disabled,
        ];

        div()
            .id("fabushi-settings-computers-embedded")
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
            })
            // 1. Hero Launch Card -> promotes full-bleed ActiveWorkspacePanel::RemoteComputers
            .child(
                settings_card(pal).child(
                    div()
                        .p(px(18.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(14.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(13.0))
                                .flex_1()
                                .min_w(px(240.0))
                                .child(
                                    div()
                                        .w(px(42.0))
                                        .h(px(42.0))
                                        .flex_shrink_0()
                                        .rounded(px(12.0))
                                        .bg(linear_gradient(
                                            135.0,
                                            linear_color_stop(rgb(pal.accent), 0.0),
                                            linear_color_stop(rgb(pal.accent_hover), 1.0),
                                        ))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(tg_icon(IconName::ComputerDesktop, 21.0, 0xFFFFFF)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .text_size(px(14.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(pal.text_primary))
                                                .child(tr_str(
                                                    lang,
                                                    "Fabushi 远程控制中心",
                                                    "Fabushi Remote Hub",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(rgb(pal.text_secondary))
                                                .child(hero_sub),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-open-remote-hub-btn")
                                .cursor_pointer()
                                .flex_shrink_0()
                                .px(px(15.0))
                                .py(px(9.0))
                                .rounded(px(9.0))
                                .bg(rgb(pal.accent))
                                .hover(|s| s.bg(rgb(pal.accent_hover)))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_event =
                                            Some(SettingsComputersEvent::OpenRemoteComputersHub);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(
                                    lang,
                                    "打开 Fabushi 远程控制中心 →",
                                    "Open Fabushi Remote Hub →",
                                )),
                        ),
                ),
            )
            // 2. Local AI vs Remote Host Security Card
            .child(settings_subsection_title(
                tr_str(lang, "本机 AI 控制与远程控制策略", "Local AI & Remote Host Security"),
                pal,
            ))
            .child(
                settings_card(pal)
                    .child({
                        let local_ai_on = self.local_ai_control_enabled;
                        div()
                            .px(px(16.0))
                            .py(px(13.0))
                            .border_b_1()
                            .border_color(pal.separator_rgba())
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(tr_str(
                                                lang,
                                                "允许本机 AI 控制本机",
                                                "Allow Local AI Control",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(tr_str(
                                                lang,
                                                "允许本机 Fabushi 助手操作当前电脑的应用、窗口与屏幕（与远程控制完全独立）。",
                                                "Allows local Fabushi assistants on this computer to inspect windows, screen, and apps (independent of remote control).",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-host-allow-local-ai-toggle")
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let next = !local_ai_on;
                                            this.local_ai_control_enabled = next;
                                            this.pending_event = Some(
                                                SettingsComputersEvent::SetLocalAiControlEnabled(
                                                    next,
                                                ),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(render_toggle_pill(local_ai_on, pal)),
                            )
                    })
                    .child(
                        div()
                            .px(px(16.0))
                            .py(px(13.0))
                            .border_b_1()
                            .border_color(pal.separator_rgba())
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(tr_str(
                                                lang,
                                                "允许远程控制本机",
                                                "Allow Remote Control of This Computer",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(if lang.starts_with("zh") {
                                                format!(
                                                    "关闭后仅暂停外部设备与远程协助连接「{host_name}」，不影响本机 AI。"
                                                )
                                            } else {
                                                format!(
                                                    "Pauses external remote desktop and assist connections to \"{host_name}\" without affecting local AI."
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-host-allow-remote-toggle")
                                    .cursor_pointer()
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
                                    .child(render_toggle_pill(allow_remote, pal)),
                            ),
                    )
                    .when(self.remote_kill_switch_engaged && allow_remote, |card| {
                        card.child(
                            div()
                                .id("settings-remote-kill-switch-recovery-row")
                                .px(px(16.0))
                                .py(px(11.0))
                                .border_b_1()
                                .border_color(pal.separator_rgba())
                                .bg(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.12))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(pal.text_primary))
                                        .child(tr_str(
                                            lang,
                                            "远程控制已通过“立即断开”紧急暂停（本机 AI 仍可正常使用）。",
                                            "Remote control was halted by emergency disconnect (local AI remains unaffected).",
                                        )),
                                )
                                .child(
                                    div()
                                        .id("settings-resume-remote-control-btn")
                                        .cursor_pointer()
                                        .flex_shrink_0()
                                        .px(px(11.0))
                                        .py(px(5.5))
                                        .rounded(px(7.0))
                                        .bg(rgb(pal.accent))
                                        .hover(|s| s.bg(rgb(pal.accent_hover)))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.remote_kill_switch_engaged = false;
                                                this.pending_event = Some(
                                                    SettingsComputersEvent::ResumeRemoteControl,
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "恢复远程控制", "Resume Remote")),
                                ),
                        )
                    })
                    .child(
                        div()
                            .px(px(16.0))
                            .py(px(13.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(tr_str(
                                                lang,
                                                "默认安全执行策略",
                                                "Default Execution Policy",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(policy_description(current_policy, lang)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(7.0))
                                    .children(policies.into_iter().enumerate().map(
                                        |(idx, pol)| {
                                            let selected = current_policy == pol;
                                            let nid_opt = current_node_id.clone();
                                            div()
                                                .id(("settings-host-policy-chip", idx))
                                                .cursor_pointer()
                                                .px(px(11.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(if selected {
                                                    TdesktopThemePalette::rgba_with_alpha(
                                                        pal.accent,
                                                        0.16,
                                                    )
                                                } else {
                                                    rgb(pal.input_bg).into()
                                                })
                                                .border_1()
                                                .border_color(rgb(if selected {
                                                    pal.accent
                                                } else {
                                                    pal.border_fg
                                                }))
                                                .text_size(px(12.0))
                                                .font_weight(if selected {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(rgb(if selected {
                                                    pal.accent
                                                } else {
                                                    pal.text_primary
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        if let Some(nid) = nid_opt.clone() {
                                                            this.pending_event = Some(
                                                                SettingsComputersEvent::UpdatePolicy {
                                                                    node_id: nid,
                                                                    req: UpdateComputerPolicyRequest {
                                                                        run_policy: Some(pol),
                                                                        ..Default::default()
                                                                    },
                                                                },
                                                            );
                                                            cx.notify();
                                                        }
                                                    }),
                                                )
                                                .child(Self::policy_label(pol, lang))
                                        },
                                    )),
                            ),
                    ),
            )
            // macOS System Permissions section when on macOS
            .when(cfg!(target_os = "macos"), |col| {
                col.child(settings_subsection_title(
                    tr_str(lang, "macOS 远程控制权限", "macOS Remote Permissions"),
                    pal,
                ))
                .child(self.render_macos_permissions_card(pal, lang, cx))
            })
            // 3. Tailnet Mesh Quick Status Card
            .child(settings_subsection_title(
                tr_str(lang, "Tailnet 私有组网状态", "Tailnet Mesh Status"),
                pal,
            ))
            .child(self.render_tailnet_mesh_card(pal, lang, cx))
            .into_any_element()
    }

    /// Renders the Tailnet Mesh status card with click-to-copy Tailnet IP.
    pub(crate) fn render_tailnet_mesh_card(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ts = self.tailnet_status.as_ref();
        let running = ts.is_some_and(|s| s.running);
        let current_local = self
            .computers
            .iter()
            .find(|c| c.kind == ComputerNodeKind::LocalDevice && c.is_current_device);

        let tailnet_ip_raw = ts
            .map(|s| s.tailnet_ip.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                current_local
                    .and_then(|c| c.tailnet_ip.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                current_local
                    .and_then(|c| c.host.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");
        let tailnet_ip_display = if tailnet_ip_raw.is_empty() {
            tr_str(lang, "分配中...", "Assigning...").to_string()
        } else {
            tailnet_ip_raw.to_string()
        };
        let tailnet_ip_copy = tailnet_ip_raw.to_string();

        let lan_ip = ts
            .map(|s| s.lan_ip.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                current_local
                    .map(|c| c.ip_address.trim())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("--");

        let active_mode = ts
            .map(|s| {
                if s.peers
                    .iter()
                    .any(|p| p.online && p.relay_mode == TailnetRelayMode::DirectUdp)
                {
                    TailnetRelayMode::DirectUdp
                } else {
                    s.relay_mode
                }
            })
            .unwrap_or(TailnetRelayMode::HttpFallback);
        let mode_label = Self::relay_mode_label(active_mode, lang);
        let transport_text = match ts.and_then(|s| s.derp_rtt_ms) {
            Some(rtt) if running => format!("{mode_label} · {rtt}ms"),
            _ => mode_label.to_string(),
        };

        let status_badge = if running {
            tr_str(lang, "已组网 · 零配置直连", "Mesh Active · Zero-Config")
        } else {
            tr_str(lang, "正在连接 Tailnet...", "Connecting Tailnet...")
        };
        let status_color = if running { pal.success } else { pal.accent };
        let peer_count = ts
            .map(|s| s.peers.iter().filter(|p| p.online).count())
            .unwrap_or(0);
        let udp_port = ts.map(|s| s.local_udp_port).unwrap_or(0);
        let udp_text = if udp_port > 0 {
            format!("UDP :{udp_port}")
        } else {
            tr_str(lang, "内置 Mesh", "Embedded Mesh").to_string()
        };

        settings_card(pal)
            .child(
                div()
                    .p(px(15.0))
                    .flex()
                    .flex_col()
                    .gap(px(9.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .w(px(8.0))
                                            .h(px(8.0))
                                            .rounded_full()
                                            .bg(rgb(status_color)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child("Fabushi Tailnet Mesh"),
                                    )
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                status_color,
                                                0.14,
                                            ))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(status_color))
                                            .child(status_badge.to_string()),
                                    ),
                            )
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.success, 0.12))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(tg_icon(IconName::Lock, 11.0, pal.success))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.success))
                                            .child("X25519 + ChaCha20-Poly1305"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(10.0))
                            .text_size(px(11.5))
                            .text_color(rgb(pal.text_secondary))
                            .child(
                                div()
                                    .id("tailnet-card-copy-ip")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.input_bg))
                                    .hover(|s| s.bg(rgb(pal.hover_bg)))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if !tailnet_ip_copy.is_empty() {
                                                this.emit_copy_text(
                                                    "Tailnet IP",
                                                    &tailnet_ip_copy,
                                                    cx,
                                                );
                                            }
                                        }),
                                    )
                                    .child(format!("Tailnet IP: {tailnet_ip_display}"))
                                    .when(!tailnet_ip_raw.is_empty(), |row| {
                                        row.child(tg_icon(IconName::Copy, 10.5, pal.text_secondary))
                                    }),
                            )
                            .child(format!("LAN: {lan_ip}"))
                            .child(format!(
                                "{}: {transport_text}",
                                tr_str(lang, "传输", "Transport")
                            ))
                            .child(udp_text)
                            .when(peer_count > 0, |row| {
                                row.child(format!(
                                    "{}: {peer_count}",
                                    tr_str(lang, "在线节点", "Online Peers")
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Renders the macOS Screen Recording & Accessibility permissions card with direct buttons.
    pub(crate) fn render_macos_permissions_card(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let snap = cached_permissions_snapshot();
        let all_ready = snap.all_ready();
        let bundle_path = snap.signing.drag_target_path().to_string();

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .px(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(if all_ready {
                                pal.success
                            } else {
                                pal.text_secondary
                            }))
                            .child(if all_ready {
                                tr_str(
                                    lang,
                                    "远程控制所需系统权限已全部生效",
                                    "All remote control system permissions are active",
                                )
                            } else if snap.screen_state.needs_restart() {
                                tr_str(
                                    lang,
                                    "录屏权限已在系统设置中开启，重启 Fabushi 即可生效",
                                    "Screen Recording enabled — restart Fabushi to apply",
                                )
                            } else {
                                tr_str(
                                    lang,
                                    "开启辅助功能与屏幕录制后，其他设备即可控制本机",
                                    "Grant Accessibility & Screen Recording to allow remote control",
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("settings-perm-recheck-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(
                                        pal.text_primary,
                                        0.07,
                                    ))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .hover(move |s| s.bg(rgb(pal.hover_bg)))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_, _, _, cx| {
                                            cx.stop_propagation();
                                            request_permissions_refresh(true);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "重新检测", "Re-check")),
                            )
                            .child(
                                div()
                                    .id("settings-perm-wizard-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(4.0))
                                    .rounded(px(999.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16))
                                    .border_1()
                                    .border_color(rgb(pal.accent))
                                    .hover(move |s| s.bg(rgb(pal.hover_bg)))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.permission_modal_open = true;
                                            request_permissions_refresh(true);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "打开授权向导", "Open Setup Guide")),
                            ),
                    ),
            )
            .child(render_permission_rows_card("settings", &snap, pal, lang))
            .when(snap.hud_visible, |col| {
                col.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(10.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.3))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(11.5))
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(
                                    lang,
                                    "悬浮拖拽卡片已就绪：切换至系统设置后按住 Fabushi 拖入授权列表即可。",
                                    "Floating drag card active — drag Fabushi into System Settings.",
                                )),
                        )
                        .child(
                            div()
                                .id("settings-perm-hide-hud-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(rgb(pal.border_fg))
                                .text_size(px(11.5))
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _, _, cx| {
                                        cx.stop_propagation();
                                        hide_drag_hud();
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "隐藏卡片", "Hide")),
                        ),
                )
            })
            .when(snap.any_missing() && !bundle_path.is_empty(), |col| {
                col.child(
                    div()
                        .px(px(4.0))
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .truncate()
                        .child(if lang.starts_with("zh") {
                            format!("当前运行应用路径：{bundle_path}")
                        } else {
                            format!("Running app path: {bundle_path}")
                        }),
                )
            })
            .into_any_element()
    }
}
