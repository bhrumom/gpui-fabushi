//! Device Detail ACL controller list and Device / AI Bot authorization pickers.

use gpui::*;
use gpui_telegram_proto::{
    AuthorizedControllerEntry, AuthorizedControllerKind, ComputerNodeDto, ComputerNodeKind,
    UpdateComputerPolicyRequest,
};

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections,
};
use crate::views::settings::settings_theme_ui::settings_card;

impl SettingsComputersSections {
    pub(crate) fn render_detail_acl_card(
        &self,
        node: &ComputerNodeDto,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let nid_add_dev = node.node_id.clone();
        let nid_add_bot = node.node_id.clone();
        let nid_remove = node.node_id.clone();
        let ctrl_heading = if lang.starts_with("zh") {
            format!("谁可以控制 {}", node.display_name)
        } else {
            format!("Who can control {}", node.display_name)
        };

        let mut acl_card = settings_card(pal).child(
            div()
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(ctrl_heading),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("sc-acl-add-device-btn")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                .hover(|s| {
                                    s.bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.24))
                                })
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.device_picker_open = !this.device_picker_open;
                                        this.bot_picker_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 添加设备", "+ Add Device")),
                        )
                        .child(
                            div()
                                .id("sc-acl-add-bot-btn")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(rgb(pal.border_fg))
                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.bot_picker_open = !this.bot_picker_open;
                                        this.device_picker_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 授权 AI Bot", "+ Authorize Bot")),
                        ),
                ),
        );

        if node.authorized_controllers.is_empty() {
            acl_card = acl_card.child(
                div()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(tr_str(lang, "暂无额外授权控制器", "No authorized controllers")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "添加同账号设备或 AI Bot 以授权访问此计算机。",
                                "Authorize a same-account device or AI Bot to control this computer.",
                            )),
                    ),
            );
        } else {
            for (idx, entry) in node.authorized_controllers.iter().enumerate() {
                let cid = entry.controller_id.clone();
                let nid = nid_remove.clone();
                let kind_label = match entry.kind {
                    AuthorizedControllerKind::Device => tr_str(lang, "设备", "Device"),
                    AuthorizedControllerKind::Bot => "AI Bot",
                    AuthorizedControllerKind::AccountAllBots => tr_str(lang, "全部 Bot", "All Bots"),
                };
                acl_card = acl_card.child(
                    div()
                        .px(px(16.0))
                        .py(px(10.0))
                        .border_b_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(tg_icon(
                                    match entry.kind {
                                        AuthorizedControllerKind::Device => {
                                            IconName::ComputerDesktop
                                        }
                                        _ => IconName::BotRobot,
                                    },
                                    15.0,
                                    pal.accent,
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(pal.text_primary))
                                                .child(entry.display_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.text_secondary))
                                                .child(format!("{kind_label} · {cid}")),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id(("sc-acl-remove", idx))
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(rgb(pal.input_bg))
                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                .text_size(px(11.5))
                                .text_color(rgb(pal.danger))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_event =
                                            Some(SettingsComputersEvent::UpdatePolicy {
                                                node_id: nid.clone(),
                                                req: UpdateComputerPolicyRequest {
                                                    remove_controller_id: Some(cid.clone()),
                                                    ..Default::default()
                                                },
                                            });
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "移除", "Remove")),
                        ),
                );
            }
        }

        if self.device_picker_open {
            let other_locals: Vec<&ComputerNodeDto> = self
                .computers
                .iter()
                .filter(|c| c.kind == ComputerNodeKind::LocalDevice && c.node_id != node.node_id)
                .collect();
            let nid_all_dev = nid_add_dev.clone();
            let mut picker = div()
                .p(px(12.0))
                .bg(rgb(pal.input_bg))
                .border_t_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .id("sc-pick-all-devices")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(rgb(pal.card_bg))
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.device_picker_open = false;
                                this.pending_event = Some(SettingsComputersEvent::UpdatePolicy {
                                    node_id: nid_all_dev.clone(),
                                    req: UpdateComputerPolicyRequest {
                                        add_controller: Some(AuthorizedControllerEntry {
                                            controller_id: "account_all_devices".to_string(),
                                            kind: AuthorizedControllerKind::Device,
                                            display_name: tr_str(
                                                &this.language_id,
                                                "允许所有同账号设备",
                                                "All Same-Account Devices",
                                            )
                                            .to_string(),
                                            added_at_ms: 0,
                                        }),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "✓ 允许所有同账号设备", "✓ Allow All Account Devices")),
                );
            for (i, dev) in other_locals.into_iter().enumerate() {
                let target_id = dev.device_id.clone().unwrap_or_else(|| dev.node_id.clone());
                let label = format!("{} ({})", dev.display_name, Self::node_endpoint(dev));
                let nid = nid_add_dev.clone();
                picker = picker.child(
                    div()
                        .id(("sc-pick-dev", i))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(rgb(pal.card_bg))
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.device_picker_open = false;
                                this.pending_event = Some(SettingsComputersEvent::UpdatePolicy {
                                    node_id: nid.clone(),
                                    req: UpdateComputerPolicyRequest {
                                        add_controller: Some(AuthorizedControllerEntry {
                                            controller_id: target_id.clone(),
                                            kind: AuthorizedControllerKind::Device,
                                            display_name: label.clone(),
                                            added_at_ms: 0,
                                        }),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(format!("{} ({})", dev.display_name, Self::node_endpoint(dev))),
                );
            }
            acl_card = acl_card.child(picker);
        }

        if self.bot_picker_open {
            let nid_all_bots = nid_add_bot.clone();
            let mut picker = div()
                .p(px(12.0))
                .bg(rgb(pal.input_bg))
                .border_t_1()
                .border_color(rgb(pal.border_fg))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .id("sc-pick-all-bots")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(rgb(pal.card_bg))
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.bot_picker_open = false;
                                this.pending_event = Some(SettingsComputersEvent::UpdatePolicy {
                                    node_id: nid_all_bots.clone(),
                                    req: UpdateComputerPolicyRequest {
                                        add_controller: Some(AuthorizedControllerEntry {
                                            controller_id: "account_all_bots".to_string(),
                                            kind: AuthorizedControllerKind::AccountAllBots,
                                            display_name: tr_str(
                                                &this.language_id,
                                                "允许账号下所有 AI Bot",
                                                "All Account AI Bots",
                                            )
                                            .to_string(),
                                            added_at_ms: 0,
                                        }),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "✓ 允许账号下所有 AI Bot", "✓ Allow All Account AI Bots")),
                );
            for (i, (bid, bname)) in self.known_bots.iter().enumerate() {
                let bid_str = format!("bot:{bid}");
                let label = bname.clone();
                let nid = nid_add_bot.clone();
                picker = picker.child(
                    div()
                        .id(("sc-pick-bot", i))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(rgb(pal.card_bg))
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.bot_picker_open = false;
                                this.pending_event = Some(SettingsComputersEvent::UpdatePolicy {
                                    node_id: nid.clone(),
                                    req: UpdateComputerPolicyRequest {
                                        add_controller: Some(AuthorizedControllerEntry {
                                            controller_id: bid_str.clone(),
                                            kind: AuthorizedControllerKind::Bot,
                                            display_name: label.clone(),
                                            added_at_ms: 0,
                                        }),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(format!("{bname} (#{bid})")),
                );
            }
            acl_card = acl_card.child(picker);
        }

        acl_card
    }

}
