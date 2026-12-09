//! Pinned slim "This Device" host control strip (never mixed into remote target cards).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::ComputerNodeDto;

use super::{node_os_short_label, render_toggle_pill, resolve_node_tailnet_ip};
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::{
    cached_permissions_snapshot, request_permissions_refresh,
};
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections, format_assist_id_display,
};

impl SettingsComputersSections {
    /// Renders the pinned slim "This Device" host control strip at the top of My Devices.
    /// Intentionally contains ZERO "Enter Desktop" self-connect button and ZERO hall-of-mirrors screenshot.
    pub(crate) fn render_this_device_strip(
        &self,
        local: &ComputerNodeDto,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let peer_opt = self.find_tailnet_peer(local);
        let tailnet_ip = resolve_node_tailnet_ip(local, peer_opt).or_else(|| {
            self.tailnet_status
                .as_ref()
                .map(|ts| ts.tailnet_ip.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        let lan_ip = self
            .tailnet_status
            .as_ref()
            .map(|ts| ts.lan_ip.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let ip = local.ip_address.trim();
                (!ip.is_empty()).then_some(ip)
            })
            .map(str::to_string);
        let allow_remote = self.assist_config.as_ref().map_or(true, |c| c.allow_assist);
        let assist_id_fmt = format_assist_id_display(
            self.assist_config
                .as_ref()
                .map(|c| c.assist_id.as_str())
                .unwrap_or(""),
        );
        let os_short = node_os_short_label(local, true, lang);
        let nid_detail = local.node_id.clone();
        let ts_ip_copy = tailnet_ip.clone().unwrap_or_default();
        let lan_ip_copy = lan_ip.clone().unwrap_or_default();

        let mac_perm = cfg!(target_os = "macos").then(cached_permissions_snapshot);

        div()
            .id("fabushi-this-device-host-strip")
            .w_full()
            .rounded(px(12.0))
            .bg(rgb(pal.card_bg))
            .border_1()
            .border_color(pal.separator_rgba())
            .px(px(16.0))
            .py(px(12.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .min_w(px(220.0))
                    .child(
                        div()
                            .w(px(38.0))
                            .h(px(38.0))
                            .flex_shrink_0()
                            .rounded(px(10.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(IconName::ComputerDesktop, 19.0, pal.accent)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .px(px(6.5))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                pal.accent,
                                                0.16,
                                            ))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.accent))
                                            .child(tr_str(lang, "本机", "This PC")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(local.display_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(if local.resolution.trim().is_empty() {
                                                os_short.to_string()
                                            } else {
                                                format!("{os_short} · {}", local.resolution)
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when_some(tailnet_ip, |row, tip| {
                                        let tip_c = ts_ip_copy.clone();
                                        row.child(
                                            div()
                                                .id("this-device-copy-tailnet-ip")
                                                .cursor_pointer()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(pal.input_bg))
                                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.text_secondary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.emit_copy_text(
                                                            "Tailnet IP",
                                                            &tip_c,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child(format!("Tailnet {tip}"))
                                                .child(tg_icon(
                                                    IconName::Copy,
                                                    10.0,
                                                    pal.text_secondary,
                                                )),
                                        )
                                    })
                                    .when_some(lan_ip, |row, lip| {
                                        let lip_c = lan_ip_copy.clone();
                                        row.child(
                                            div()
                                                .id("this-device-copy-lan-ip")
                                                .cursor_pointer()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(pal.input_bg))
                                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.text_secondary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.emit_copy_text("LAN IP", &lip_c, cx);
                                                    }),
                                                )
                                                .child(format!("LAN {lip}")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(pal.input_bg))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(pal.text_primary))
                                            .child(format!(
                                                "{}: {assist_id_fmt}",
                                                tr_str(lang, "协助码", "Assist ID")
                                            )),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(mac_perm, |row, snap| {
                        let ready = snap.all_ready();
                        let col = if ready { pal.success } else { 0xF59E0B };
                        row.child(
                            div()
                                .id("this-device-perm-chip")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(8.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(col, 0.13))
                                .flex()
                                .items_center()
                                .gap(px(4.5))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(col))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.permission_modal_open = true;
                                        request_permissions_refresh(true);
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon(
                                    if ready {
                                        IconName::SelectCheck
                                    } else {
                                        IconName::Lock
                                    },
                                    11.5,
                                    col,
                                ))
                                .child(if ready {
                                    tr_str(lang, "权限就绪", "Perms OK")
                                } else {
                                    tr_str(lang, "待授权", "Grant Perms")
                                }),
                        )
                    })
                    .child(
                        div()
                            .id("this-device-copy-invite-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.5))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    let invite = this.formatted_assist_invite_text();
                                    this.status_message = Some(format!(
                                        "{} {invite}",
                                        tr_str(
                                            &this.language_id,
                                            "已复制本机协助邀请：",
                                            "Copied invite:",
                                        )
                                    ));
                                    this.pending_event = Some(
                                        SettingsComputersEvent::CopyAssistInvite {
                                            invite_text: invite,
                                        },
                                    );
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::Copy, 12.0, pal.icon_fg))
                            .child(tr_str(lang, "复制邀请", "Copy Invite")),
                    )
                    .child({
                        let local_ai_on = self.local_ai_control_enabled;
                        div()
                            .id("this-device-allow-local-ai-toggle")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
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
                                    .child(tr_str(lang, "本机 AI", "Local AI")),
                            )
                            .child(render_toggle_pill(local_ai_on, pal))
                    })
                    .child(
                        div()
                            .id("this-device-allow-remote-toggle")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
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
                                    .child(tr_str(lang, "允许远控", "Allow Remote")),
                            )
                            .child(render_toggle_pill(allow_remote, pal)),
                    )
                    .when(self.remote_kill_switch_engaged && allow_remote, |row| {
                        row.child(
                            div()
                                .id("this-device-resume-remote-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .hover(|s| s.bg(rgb(pal.accent_hover)))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.remote_kill_switch_engaged = false;
                                        this.pending_event =
                                            Some(SettingsComputersEvent::ResumeRemoteControl);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "恢复远控", "Resume Remote")),
                        )
                    })
                    .child(
                        div()
                            .id("this-device-host-settings-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.5))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.open_detail(&nid_detail);
                                    this.pending_event = Some(SettingsComputersEvent::SelectNode(
                                        nid_detail.clone(),
                                    ));
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::SettingsGear, 12.5, pal.icon_fg))
                            .child(tr_str(lang, "主机设置", "Host Settings")),
                    ),
            )
            .into_any_element()
    }

}
