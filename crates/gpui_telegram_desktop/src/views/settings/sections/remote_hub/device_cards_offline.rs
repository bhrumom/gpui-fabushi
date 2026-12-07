//! Muted offline device card (disabled connect / WOL wake / inline 2-step removal) & Add Cloud PC ghost card.

use gpui::*;
use gpui_telegram_proto::{ComputerNodeDto, ComputerNodeKind};

use super::{format_last_seen_relative, node_os_short_label, resolve_node_tailnet_ip};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections,
};

impl SettingsComputersSections {
    pub(crate) fn render_offline_device_card(
        &self,
        node: &ComputerNodeDto,
        idx: usize,
        now_ms: i64,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_local = node.kind == ComputerNodeKind::LocalDevice;
        let os_short = node_os_short_label(node, is_local, lang);
        let last_seen_label = format_last_seen_relative(node.last_seen_ms, now_ms, lang);
        let endpoint = resolve_node_tailnet_ip(node, self.find_tailnet_peer(node))
            .unwrap_or_else(|| Self::node_endpoint(node));
        let wol_mac = node
            .wol_mac_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let confirming_remove = self.confirm_delete_node_id.as_deref() == Some(node.node_id.as_str());
        let nid_wake = node.node_id.clone();
        let nid_rm_ask = node.node_id.clone();
        let nid_rm_confirm = node.node_id.clone();
        let nid_detail = node.node_id.clone();

        let canvas_bg = if pal.mode.is_dark() { 0x161922 } else { 0xEEF2F6 };

        div()
            .id(("sc-offline-row", idx))
            .flex_1()
            .min_w(px(0.0))
            .opacity(0.80)
            .rounded(px(13.0))
            .bg(rgb(pal.card_bg))
            .border_1()
            .border_color(pal.separator_rgba())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                // Minimalist monochrome offline OS icon canvas — ZERO fake dock illustration
                div()
                    .relative()
                    .w_full()
                    .h(px(112.0))
                    .bg(rgb(canvas_bg))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w(px(36.0))
                            .h(px(36.0))
                            .rounded(px(10.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                pal.text_secondary,
                                0.12,
                            ))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(IconName::ComputerDesktop, 18.0, pal.text_secondary)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(8.0))
                            .left(px(8.0))
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                pal.text_secondary,
                                0.16,
                            ))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_secondary))
                            .child(os_short),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(8.0))
                            .right(px(8.0))
                            .px(px(7.5))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                pal.text_secondary,
                                0.16,
                            ))
                            .flex()
                            .items_center()
                            .gap(px(4.5))
                            .child(
                                div()
                                    .w(px(5.5))
                                    .h(px(5.5))
                                    .rounded_full()
                                    .bg(rgb(pal.text_secondary)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(last_seen_label),
                            ),
                    ),
            )
            .child(
                div()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(9.0))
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
                                    .truncate()
                                    .child(node.display_name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .truncate()
                                    .child(endpoint),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(if let Some(mac) = wol_mac {
                                div()
                                    .id(("sc-offline-wake-btn", idx))
                                    .cursor_pointer()
                                    .flex_1()
                                    .h(px(30.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                    .hover(|s| {
                                        s.bg(TdesktopThemePalette::rgba_with_alpha(
                                            pal.accent,
                                            0.22,
                                        ))
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.accent))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_event = Some(
                                                SettingsComputersEvent::WakeDevice {
                                                    node_id: nid_wake.clone(),
                                                    mac_address: mac.clone(),
                                                },
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "唤醒设备", "Wake (WOL)"))
                                    .into_any_element()
                            } else {
                                // Disabled button for offline devices without WOL
                                div()
                                    .flex_1()
                                    .h(px(30.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(pal.separator_rgba())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(lang, "离线不可连", "Offline"))
                                    .into_any_element()
                            })
                            .child(if confirming_remove {
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(("sc-offline-rm-confirm", idx))
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(8.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(pal.danger))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.confirm_delete_node_id = None;
                                                    this.pending_event = Some(
                                                        SettingsComputersEvent::DeleteNode(
                                                            nid_rm_confirm.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "确认移除", "Confirm")),
                                    )
                                    .child(
                                        div()
                                            .id(("sc-offline-rm-cancel", idx))
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(7.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(pal.input_bg))
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.confirm_delete_node_id = None;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "取消", "Cancel")),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .id(("sc-offline-rm-btn", idx))
                                    .cursor_pointer()
                                    .h(px(30.0))
                                    .px(px(9.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .hover(|s| s.border_color(rgb(pal.danger)))
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.confirm_delete_node_id = Some(nid_rm_ask.clone());
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "移除", "Remove"))
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .id(("sc-offline-open", idx))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .w(px(30.0))
                                    .h(px(30.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .hover(|s| s.bg(rgb(pal.hover_bg)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_detail(&nid_detail);
                                            this.pending_event = Some(
                                                SettingsComputersEvent::SelectNode(
                                                    nid_detail.clone(),
                                                ),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::SettingsGear, 13.5, pal.icon_fg)),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_add_cloud_ghost_card(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("fabushi-add-cloud-ghost-card")
            .cursor_pointer()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(230.0))
            .rounded(px(13.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(
                pal.card_bg,
                if pal.mode.is_dark() { 0.55 } else { 0.72 },
            ))
            .border_1()
            .border_color(rgb(pal.border_fg))
            .hover(|s| {
                s.border_color(rgb(pal.accent))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.05))
            })
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(9.0))
            .p(px(20.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.open_cloud_form(this.current_bot_id, None);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(42.0))
                    .h(px(42.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(22.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.accent))
                    .child("+"),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "添加云电脑 / 远端主机", "Add Cloud PC / Host")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(pal.text_secondary))
                    .text_center()
                    .child(tr_str(
                        lang,
                        "支持 24/7 常驻云服务器，一键直连桌面与终端",
                        "Connect 24/7 cloud hosts with instant desktop & shell",
                    )),
            )
            .into_any_element()
    }
}
