//! Online remote device & Cloud PC card renderer with frosted non-colliding badges.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::{ComputerNodeDto, ComputerNodeKind, TailnetRelayMode};

use super::{node_os_short_label, resolve_node_tailnet_ip};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections,
};

impl SettingsComputersSections {
    pub(crate) fn render_online_device_card(
        &self,
        node: &ComputerNodeDto,
        idx: usize,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_local = node.kind == ComputerNodeKind::LocalDevice;
        let peer_opt = self.find_tailnet_peer(node);
        let os_short = node_os_short_label(node, is_local, lang);
        let tailnet_ip = resolve_node_tailnet_ip(node, peer_opt);
        let endpoint_display = tailnet_ip
            .clone()
            .unwrap_or_else(|| Self::node_endpoint(node));
        let ip_to_copy = endpoint_display.clone();

        let (transport_label, is_p2p) = self.resolve_node_transport_badge(node, peer_opt, lang);
        let badge_dot = if is_p2p { pal.success } else { pal.accent };

        let cached_thumb = self
            .thumbnail_cache
            .get(&node.node_id)
            .map(|(_, img)| img.clone());

        let (grad_start, grad_end) = if !is_local {
            (0x0F172A, 0x1E3A5F)
        } else if pal.mode.is_dark() {
            (0x131B2E, 0x1E293B)
        } else {
            (0xE2E8F0, 0xCBD5E1)
        };

        let preview: AnyElement = if let Some(arc_img) = cached_thumb {
            img(arc_img)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        } else {
            div()
                .size_full()
                .bg(linear_gradient(
                    135.0,
                    linear_color_stop(rgb(grad_start), 0.0),
                    linear_color_stop(rgb(grad_end), 1.0),
                ))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(42.0))
                        .h(px(42.0))
                        .rounded(px(12.0))
                        .bg(rgba(0xFFFFFF18))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tg_icon(IconName::ComputerDesktop, 21.0, pal.accent)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(os_short),
                )
                .into_any_element()
        };

        let nid_enter = node.node_id.clone();
        let nid_thumb = node.node_id.clone();
        let nid_term = node.node_id.clone();
        let nid_detail = node.node_id.clone();
        let policy_lbl = Self::policy_label(node.run_policy, lang);

        div()
            .id((if is_local { "sc-local-row" } else { "sc-cloud-row" }, idx))
            .flex_1()
            .min_w(px(0.0))
            .rounded(px(13.0))
            .bg(rgb(pal.card_bg))
            .border_1()
            .border_color(pal.separator_rgba())
            .hover(|s| s.border_color(rgb(pal.accent)))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id((
                        if is_local {
                            "fabushi-local-thumb"
                        } else {
                            "fabushi-cloud-thumb"
                        },
                        idx,
                    ))
                    .relative()
                    .cursor_pointer()
                    .w_full()
                    .h(px(152.0))
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.pending_event = Some(SettingsComputersEvent::OpenRemoteWorkbench(
                                nid_thumb.clone(),
                            ));
                            cx.notify();
                        }),
                    )
                    .child(preview)
                    // Non-colliding frosted top-left OS pill
                    .child(
                        div()
                            .absolute()
                            .top(px(9.0))
                            .left(px(9.0))
                            .px(px(7.5))
                            .py(px(2.5))
                            .rounded(px(6.0))
                            .bg(rgba(0x0B0F19BF))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(os_short),
                    )
                    // Non-colliding frosted top-right compact transport pill (P2P 12ms / DERP 28ms)
                    .child(
                        div()
                            .absolute()
                            .top(px(9.0))
                            .right(px(9.0))
                            .px(px(8.0))
                            .py(px(2.5))
                            .rounded_full()
                            .bg(rgba(0x0B0F19C8))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(rgb(badge_dot)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xF8FAFC))
                                    .child(transport_label),
                            ),
                    )
                    .when(node.active_session_count > 0, |thumb| {
                        thumb.child(
                            div()
                                .absolute()
                                .bottom(px(8.0))
                                .right(px(9.0))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.88))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(if lang.starts_with("zh") {
                                    format!("{} 个活跃会话", node.active_session_count)
                                } else {
                                    format!("{} active", node.active_session_count)
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .p(px(13.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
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
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .truncate()
                                            .child(node.display_name.clone()),
                                    )
                                    .when(!node.resolution.trim().is_empty(), |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.5))
                                                .text_color(rgb(pal.text_secondary))
                                                .child(node.resolution.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id((
                                                if is_local {
                                                    "sc-local-ip-copy"
                                                } else {
                                                    "sc-cloud-ip-copy"
                                                },
                                                idx,
                                            ))
                                            .cursor_pointer()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_size(px(11.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .hover(|s| s.text_color(rgb(pal.text_primary)))
                                            .truncate()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    if !ip_to_copy.trim().is_empty() {
                                                        this.emit_copy_text("IP", &ip_to_copy, cx);
                                                    }
                                                }),
                                            )
                                            .child(endpoint_display),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(rgb(pal.input_bg))
                                            .text_size(px(10.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(policy_lbl),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .id((if is_local { "sc-local-wb" } else { "sc-cloud-wb" }, idx))
                                    .cursor_pointer()
                                    .flex_1()
                                    .h(px(32.0))
                                    .px(px(12.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.accent))
                                    .hover(|s| s.bg(rgb(pal.accent_hover)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_event = Some(
                                                SettingsComputersEvent::OpenRemoteWorkbench(
                                                    nid_enter.clone(),
                                                ),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::Play, 10.5, 0xFFFFFF))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .whitespace_nowrap()
                                            .child(tr_str(lang, "连接桌面", "Connect")),
                                    ),
                            )
                            .child(
                                div()
                                    .id((
                                        if is_local {
                                            "fabushi-local-term"
                                        } else {
                                            "fabushi-cloud-term"
                                        },
                                        idx,
                                    ))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .h(px(32.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.input_bg))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .hover(|s| s.bg(rgb(pal.hover_bg)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.pending_event = Some(
                                                SettingsComputersEvent::OpenRemoteTerminal(
                                                    nid_term.clone(),
                                                ),
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::TerminalMcp, 12.5, pal.icon_fg))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(pal.text_primary))
                                            .whitespace_nowrap()
                                            .child(tr_str(lang, "终端", "Shell")),
                                    ),
                            )
                            .child(
                                div()
                                    .id((
                                        if is_local {
                                            "sc-local-open"
                                        } else {
                                            "sc-cloud-open"
                                        },
                                        idx,
                                    ))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .w(px(32.0))
                                    .h(px(32.0))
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
                                    .child(tg_icon(IconName::SettingsGear, 14.0, pal.icon_fg)),
                            ),
                    ),
            )
            .into_any_element()
    }


    fn resolve_node_transport_badge(
        &self,
        node: &ComputerNodeDto,
        peer_opt: Option<&gpui_telegram_proto::TailnetPeerLiveState>,
        lang: &str,
    ) -> (String, bool) {
        if let Some(peer) = peer_opt {
            let is_p2p = peer.relay_mode == TailnetRelayMode::DirectUdp;
            let short = match peer.relay_mode {
                TailnetRelayMode::DirectUdp => "P2P",
                TailnetRelayMode::DerpRelay => "DERP",
                TailnetRelayMode::HttpFallback => tr_str(lang, "在线", "Online"),
                TailnetRelayMode::Offline => tr_str(lang, "离线", "Offline"),
            };
            let label = match peer.rtt_ms.or(node.latency_ms) {
                Some(ms) => format!("{short} {ms}ms"),
                None => short.to_string(),
            };
            return (label, is_p2p);
        }
        if let Some(mode_str) = node.relay_mode.as_deref() {
            let lower = mode_str.to_ascii_lowercase();
            let is_p2p = lower.contains("p2p") || lower.contains("direct");
            let short = if is_p2p {
                "P2P"
            } else if lower.contains("derp") || node.derp_connected {
                "DERP"
            } else {
                tr_str(lang, "在线", "Online")
            };
            let label = match node.latency_ms {
                Some(ms) => format!("{short} {ms}ms"),
                None => short.to_string(),
            };
            return (label, is_p2p);
        }
        if node.derp_connected {
            let label = match node.latency_ms {
                Some(ms) => format!("DERP {ms}ms"),
                None => "DERP".to_string(),
            };
            return (label, false);
        }
        let label = match node.latency_ms {
            Some(ms) => format!("{} {ms}ms", tr_str(lang, "在线", "Online")),
            None => tr_str(lang, "在线", "Online").to_string(),
        };
        (label, true)
    }
}
