//! Safe Device Detail view (accurate RunPolicy subtitle, offline/self disabled connect, 2-step delete confirm).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::{
    ComputerNodeKind, ComputerRunPolicy, TailnetRelayMode, UpdateComputerPolicyRequest,
};

use super::{policy_description, resolve_node_tailnet_ip};
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections,
};
use crate::views::settings::settings_theme_ui::{settings_card, settings_container};

impl SettingsComputersSections {
    /// Renders the device detail, ACL, execution policy, and danger-zone management view.
    pub(crate) fn render_detail(
        &self,
        node_id: &str,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(node) = self.computers.iter().find(|c| c.node_id == node_id) else {
            return settings_container(pal)
                .child(self.detail_back_bar(None, pal, lang, cx))
                .child(
                    settings_card(pal).child(
                        div()
                            .p(px(20.0))
                            .text_size(px(13.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(tr_str(
                                lang,
                                "未找到此计算机节点，可能已被删除或尚未同步。",
                                "Computer node not found or removed.",
                            )),
                    ),
                )
                .into_any_element();
        };

        let peer_opt = self.find_tailnet_peer(node);
        let is_local = node.kind == ComputerNodeKind::LocalDevice;
        let is_cloud = node.kind == ComputerNodeKind::CloudServer;
        let is_online = self.is_node_online(node);
        // Fixed: check computed `is_online` instead of raw `!node.online`.
        let can_remove_offline_local = is_local && !node.is_current_device && !is_online;
        let can_remote_control = is_online && !node.is_current_device;
        let confirming_delete = self.confirm_delete_node_id.as_deref() == Some(node.node_id.as_str());

        let endpoint = if let Some(peer) = peer_opt {
            let ts_ip = peer.tailnet_ip.trim();
            let lan = if !peer.lan_ip.trim().is_empty() {
                peer.lan_ip.trim()
            } else {
                node.ip_address.trim()
            };
            if !ts_ip.is_empty() && !lan.is_empty() && ts_ip != lan {
                format!("{ts_ip} · {lan}")
            } else if !ts_ip.is_empty() {
                ts_ip.to_string()
            } else {
                Self::node_endpoint(node)
            }
        } else {
            Self::node_endpoint(node)
        };
        let local_tailnet_ip = if is_local {
            resolve_node_tailnet_ip(node, peer_opt).or_else(|| {
                node.is_current_device
                    .then(|| {
                        self.tailnet_status
                            .as_ref()
                            .map(|ts| ts.tailnet_ip.trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .flatten()
            })
        } else {
            None
        };
        let local_transport_badge = if is_local {
            if let Some(peer) = peer_opt {
                Some((
                    Self::format_peer_transport(peer, lang),
                    peer.relay_mode == TailnetRelayMode::DirectUdp,
                ))
            } else if node.is_current_device {
                self.tailnet_status.as_ref().filter(|ts| ts.running).map(|ts| {
                    (
                        Self::relay_mode_label(ts.relay_mode, lang).to_string(),
                        ts.relay_mode == TailnetRelayMode::DirectUdp,
                    )
                })
            } else {
                None
            }
        } else {
            None
        };
        let badge = match node.kind {
            ComputerNodeKind::LocalDevice if node.is_current_device => {
                tr_str(lang, "当前设备", "Current Device")
            }
            ComputerNodeKind::LocalDevice => tr_str(lang, "同账号设备", "Account Device"),
            ComputerNodeKind::LocalVm => tr_str(lang, "本地虚拟机", "Local VM"),
            ComputerNodeKind::CloudServer => tr_str(lang, "云服务器", "Cloud Server"),
            ComputerNodeKind::CloudSandbox => tr_str(lang, "云沙箱", "Cloud Sandbox"),
        };

        let nid_wb = node.node_id.clone();
        let nid_policy = node.node_id.clone();
        let nid_test = node.node_id.clone();
        let nid_del = node.node_id.clone();
        let nid_del_confirm = node.node_id.clone();
        let nid_del_local = node.node_id.clone();
        let nid_del_local_confirm = node.node_id.clone();
        let node_clone_for_edit = node.clone();

        let acl_card = self.render_detail_acl_card(node, pal, lang, cx);

        let policies = [
            ComputerRunPolicy::AskEveryTime,
            ComputerRunPolicy::AllowReadOnly,
            ComputerRunPolicy::AlwaysAllowAuthorized,
            ComputerRunPolicy::Disabled,
        ];
        let mut policy_card = settings_card(pal).child(
            div()
                .p(px(16.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(lang, "在此计算机上运行", "Run on this computer")),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                // Fixed: accurately describes the currently active RunPolicy.
                                .child(policy_description(node.run_policy, lang)),
                        ),
                )
                .child(
                    div()
                        .id("sc-policy-dropdown-btn")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(rgb(pal.border_fg))
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.policy_menu_open = !this.policy_menu_open;
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(Self::policy_label(node.run_policy, lang)),
                        )
                        .child(tg_icon(IconName::ChevronDown, 12.0, pal.icon_fg)),
                ),
        );

        if self.policy_menu_open {
            let mut menu = div()
                .p(px(10.0))
                .border_t_1()
                .border_color(rgb(pal.border_fg))
                .bg(rgb(pal.input_bg))
                .flex()
                .flex_col()
                .gap(px(4.0));
            for (idx, pol) in policies.into_iter().enumerate() {
                let selected = node.run_policy == pol;
                let nid = nid_policy.clone();
                menu = menu.child(
                    div()
                        .id(("sc-policy-choice", idx))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(7.0))
                        .bg(if selected {
                            TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16)
                        } else {
                            rgb(pal.card_bg).into()
                        })
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.policy_menu_open = false;
                                this.pending_event = Some(SettingsComputersEvent::UpdatePolicy {
                                    node_id: nid.clone(),
                                    req: UpdateComputerPolicyRequest {
                                        run_policy: Some(pol),
                                        ..Default::default()
                                    },
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(if selected {
                                            FontWeight::BOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(rgb(if selected {
                                            pal.accent
                                        } else {
                                            pal.text_primary
                                        }))
                                        .child(Self::policy_label(pol, lang)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(policy_description(pol, lang)),
                                ),
                        )
                        .when(selected, |row| {
                            row.child(tg_icon(IconName::SelectCheck, 13.0, pal.accent))
                        }),
                );
            }
            policy_card = policy_card.child(menu);
        }

        let top_more_menu = if self.detail_more_open {
            Some(
                div()
                    .p(px(10.0))
                    .border_t_1()
                    .border_color(rgb(pal.border_fg))
                    .bg(rgb(pal.input_bg))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("sc-detail-test-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.card_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .text_size(px(12.0))
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.detail_more_open = false;
                                    this.pending_event =
                                        Some(SettingsComputersEvent::TestNode(nid_test.clone()));
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "测试连接", "Test Connection")),
                    )
                    .when(is_cloud, |row| {
                        let edit_snapshot = node_clone_for_edit.clone();
                        row.child(
                            div()
                                .id("sc-detail-edit-cloud")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(rgb(pal.card_bg))
                                .border_1()
                                .border_color(rgb(pal.border_fg))
                                .text_size(px(12.0))
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_cloud_form(
                                            this.current_bot_id,
                                            Some(&edit_snapshot),
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "编辑配置", "Edit Cloud Config")),
                        )
                        .child(if confirming_delete {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("sc-detail-del-cloud-confirm")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(rgb(pal.danger))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.detail_more_open = false;
                                                this.confirm_delete_node_id = None;
                                                this.pending_event = Some(
                                                    SettingsComputersEvent::DeleteNode(
                                                        nid_del_confirm.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "确认删除?", "Confirm Delete?")),
                                )
                                .child(
                                    div()
                                        .id("sc-detail-del-cloud-cancel")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(7.0))
                                        .bg(rgb(pal.card_bg))
                                        .border_1()
                                        .border_color(rgb(pal.border_fg))
                                        .text_size(px(12.0))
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
                                .id("sc-detail-del-cloud")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(rgb(pal.card_bg))
                                .border_1()
                                .border_color(rgb(pal.danger))
                                .text_size(px(12.0))
                                .text_color(rgb(pal.danger))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.confirm_delete_node_id = Some(nid_del.clone());
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "删除云服务器", "Delete Cloud Server"))
                                .into_any_element()
                        })
                    }),
            )
        } else {
            None
        };

        settings_container(pal)
            .child(self.detail_back_bar(
                Some(tr_str(lang, "计算机详情", "Computer Details")),
                pal,
                lang,
                cx,
            ))
            .when_some(self.status_message.as_ref(), |col, msg| {
                col.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_primary))
                        .child(msg.clone()),
                )
            })
            .child(
                settings_card(pal)
                    .child(
                        div()
                            .p(px(16.0))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .w(px(44.0))
                                            .h(px(44.0))
                                            .rounded(px(12.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                pal.accent,
                                                0.14,
                                            ))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(tg_icon(
                                                IconName::ComputerDesktop,
                                                22.0,
                                                pal.accent,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(15.0))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(rgb(pal.text_primary))
                                                            .child(node.display_name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .px(px(8.0))
                                                            .py(px(2.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(pal.input_bg))
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(pal.text_secondary))
                                                            .child(badge.to_string()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .w(px(7.0))
                                                            .h(px(7.0))
                                                            .rounded_full()
                                                            .bg(rgb(if is_online {
                                                                pal.success
                                                            } else {
                                                                pal.text_secondary
                                                            })),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .text_color(rgb(pal.text_secondary))
                                                            .child(format!(
                                                                "{} · {} · {}",
                                                                if is_online {
                                                                    tr_str(lang, "在线", "Online")
                                                                } else {
                                                                    tr_str(lang, "离线", "Offline")
                                                                },
                                                                endpoint,
                                                                node.os_name,
                                                            )),
                                                    ),
                                            )
                                            .when(
                                                local_tailnet_ip.is_some()
                                                    || local_transport_badge.is_some(),
                                                |col| {
                                                    col.child(
                                                        div()
                                                            .flex()
                                                            .flex_wrap()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .when_some(
                                                                local_tailnet_ip.clone(),
                                                                |row, ts_ip| {
                                                                    row.child(
                                                                        div()
                                                                            .px(px(7.0))
                                                                            .py(px(1.5))
                                                                            .rounded(px(999.0))
                                                                            .bg(rgb(pal.input_bg))
                                                                            .text_size(px(10.5))
                                                                            .text_color(rgb(
                                                                                pal.text_primary,
                                                                            ))
                                                                            .child(format!(
                                                                                "Tailnet: {ts_ip}"
                                                                            )),
                                                                    )
                                                                },
                                                            )
                                                            .when_some(
                                                                local_transport_badge.clone(),
                                                                |row, (t_label, is_direct)| {
                                                                    let t_color = if is_direct {
                                                                        pal.success
                                                                    } else {
                                                                        pal.accent
                                                                    };
                                                                    row.child(
                                                                        div()
                                                                            .px(px(7.0))
                                                                            .py(px(1.5))
                                                                            .rounded(px(999.0))
                                                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                                                t_color,
                                                                                0.14,
                                                                            ))
                                                                            .flex()
                                                                            .items_center()
                                                                            .gap(px(4.0))
                                                                            .child(tg_icon(
                                                                                IconName::Lock,
                                                                                10.0,
                                                                                t_color,
                                                                            ))
                                                                            .child(
                                                                                div()
                                                                                    .text_size(px(10.5))
                                                                                    .font_weight(
                                                                                        FontWeight::SEMIBOLD,
                                                                                    )
                                                                                    .text_color(rgb(
                                                                                        t_color,
                                                                                    ))
                                                                                    .child(format!(
                                                                                        "{t_label} · E2E"
                                                                                    )),
                                                                            ),
                                                                    )
                                                                },
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(can_remove_offline_local, |row| {
                                        if confirming_delete {
                                            let nid_c = nid_del_local_confirm.clone();
                                            row.child(
                                                div()
                                                    .id("sc-detail-remove-offline-confirm")
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(7.0))
                                                    .rounded(px(8.0))
                                                    .bg(rgb(pal.danger))
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.confirm_delete_node_id = None;
                                                            this.pending_event = Some(
                                                                SettingsComputersEvent::DeleteNode(
                                                                    nid_c.clone(),
                                                                ),
                                                            );
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "确认移除?", "Confirm?")),
                                            )
                                            .child(
                                                div()
                                                    .id("sc-detail-remove-offline-cancel")
                                                    .cursor_pointer()
                                                    .px(px(9.0))
                                                    .py(px(7.0))
                                                    .rounded(px(8.0))
                                                    .bg(rgb(pal.input_bg))
                                                    .text_size(px(12.0))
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
                                        } else {
                                            let nid_rm = nid_del_local.clone();
                                            row.child(
                                                div()
                                                    .id("sc-detail-remove-offline-device")
                                                    .cursor_pointer()
                                                    .px(px(10.0))
                                                    .py(px(7.0))
                                                    .rounded(px(8.0))
                                                    .bg(rgb(pal.input_bg))
                                                    .border_1()
                                                    .border_color(rgb(pal.danger))
                                                    .hover(|s| {
                                                        s.bg(TdesktopThemePalette::rgba_with_alpha(
                                                            pal.danger,
                                                            0.12,
                                                        ))
                                                    })
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(pal.danger))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.confirm_delete_node_id =
                                                                Some(nid_rm.clone());
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(tr_str(
                                                        lang,
                                                        "移除离线设备",
                                                        "Remove Offline",
                                                    )),
                                            )
                                        }
                                    })
                                    .child(if can_remote_control {
                                        div()
                                            .id("sc-detail-remote-control")
                                            .cursor_pointer()
                                            .px(px(12.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(pal.accent))
                                            .hover(|s| s.bg(rgb(pal.accent_hover)))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.active_button_fg))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.pending_event = Some(
                                                        SettingsComputersEvent::OpenRemoteWorkbench(
                                                            nid_wb.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "远程操控", "Remote Control"))
                                            .into_any_element()
                                    } else {
                                        div()
                                            .id("sc-detail-remote-control-disabled")
                                            .px(px(12.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(pal.input_bg))
                                            .border_1()
                                            .border_color(pal.separator_rgba())
                                            .text_size(px(12.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(if node.is_current_device {
                                                tr_str(lang, "当前本机", "This Device")
                                            } else {
                                                tr_str(lang, "离线不可控", "Offline")
                                            })
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .id("sc-detail-more-btn")
                                            .cursor_pointer()
                                            .w(px(30.0))
                                            .h(px(30.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(pal.input_bg))
                                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.detail_more_open = !this.detail_more_open;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tg_icon(
                                                IconName::MoreVertical,
                                                15.0,
                                                pal.icon_fg,
                                            )),
                                    ),
                            ),
                    )
                    .when_some(top_more_menu, |card, menu| card.child(menu)),
            )
            .child(acl_card)
            .child(policy_card)
            .into_any_element()
    }

}
