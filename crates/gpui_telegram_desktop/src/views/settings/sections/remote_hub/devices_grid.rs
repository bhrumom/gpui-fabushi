//! Responsive multi-column fluid device grid and smart sorting/grouping for My Devices & Cloud PCs.

use gpui::*;
use gpui_telegram_proto::{ComputerNodeDto, ComputerNodeKind};

use super::{RemoteDeviceFilter, compute_grid_columns};
use crate::i18n::tr_str;
use crate::platform::mac::macos_permissions_drag::cached_permissions_snapshot;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::settings::sections::settings_computers::{
    SettingsComputersEvent, SettingsComputersSections, SettingsComputersTab,
};
use crate::views::settings::settings_theme_ui::settings_card;

impl SettingsComputersSections {
    /// Renders a responsive multi-column fluid device grid for My Devices:
    /// 1. Pinned slim "This Device" host control strip
    /// 2. Online remote devices & Cloud PCs (favorites first, lowest RTT first)
    /// 3. Muted Offline devices section below (disabled Connect or WOL Wake + inline-confirmed Remove)
    pub(crate) fn render_my_devices_tab(
        &self,
        avail_w: f32,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let perm_needs_attention =
            cfg!(target_os = "macos") && !cached_permissions_snapshot().all_ready();
        let this_device = self
            .computers
            .iter()
            .find(|c| c.kind == ComputerNodeKind::LocalDevice && c.is_current_device);

        let query = self.hub_search_query.trim().to_ascii_lowercase();
        let matches_filter = |node: &&ComputerNodeDto| -> bool {
            let is_online = self.is_node_online(node);
            match self.device_filter {
                RemoteDeviceFilter::All => {}
                RemoteDeviceFilter::Online => {
                    if !is_online {
                        return false;
                    }
                }
                RemoteDeviceFilter::Cloud => {
                    if node.kind != ComputerNodeKind::CloudServer {
                        return false;
                    }
                }
            }
            if query.is_empty() {
                return true;
            }
            node.display_name.to_ascii_lowercase().contains(&query)
                || node.os_name.to_ascii_lowercase().contains(&query)
                || node.ip_address.to_ascii_lowercase().contains(&query)
                || node
                    .tailnet_ip
                    .as_deref()
                    .is_some_and(|ip| ip.to_ascii_lowercase().contains(&query))
                || node
                    .host
                    .as_deref()
                    .is_some_and(|h| h.to_ascii_lowercase().contains(&query))
        };

        let mut online_nodes: Vec<&ComputerNodeDto> = self
            .computers
            .iter()
            .filter(|c| !(c.kind == ComputerNodeKind::LocalDevice && c.is_current_device))
            .filter(|c| self.is_node_online(c))
            .filter(matches_filter)
            .collect();
        online_nodes.sort_by(|a, b| {
            let fav_a = a.is_favorite;
            let fav_b = b.is_favorite;
            let rtt_a = self.node_latency_ms(a).unwrap_or(u32::MAX);
            let rtt_b = self.node_latency_ms(b).unwrap_or(u32::MAX);
            fav_b
                .cmp(&fav_a)
                .then_with(|| rtt_a.cmp(&rtt_b))
                .then_with(|| b.last_seen_ms.cmp(&a.last_seen_ms))
                .then_with(|| a.display_name.cmp(&b.display_name))
        });

        let mut offline_nodes: Vec<&ComputerNodeDto> = self
            .computers
            .iter()
            .filter(|c| !(c.kind == ComputerNodeKind::LocalDevice && c.is_current_device))
            .filter(|c| !self.is_node_online(c))
            .filter(matches_filter)
            .collect();
        offline_nodes.sort_by(|a, b| {
            b.last_seen_ms
                .cmp(&a.last_seen_ms)
                .then_with(|| a.display_name.cmp(&b.display_name))
        });

        let cols = compute_grid_columns(avail_w);
        let now_ms = chrono::Utc::now().timestamp_millis();

        let mut col = div().w_full().flex().flex_col().gap(px(16.0));

        if perm_needs_attention {
            col = col.child(self.render_macos_permissions_card(pal, lang, cx));
        }

        if let Some(local) = this_device {
            col = col.child(self.render_this_device_strip(local, pal, lang, cx));
        }

        if online_nodes.is_empty() && offline_nodes.is_empty() {
            let empty_title = if !query.is_empty() {
                tr_str(lang, "没有匹配的设备", "No matching devices")
            } else {
                tr_str(lang, "暂无其他远程设备", "No remote devices yet")
            };
            let empty_desc = if !query.is_empty() {
                tr_str(
                    lang,
                    "尝试调整搜索关键词或筛选条件。",
                    "Try clearing the search query or filter.",
                )
            } else {
                tr_str(
                    lang,
                    "在其他 Mac / Windows / Linux 电脑登录同一 Fabushi 账号即可自动发现，或添加一台常驻云电脑。",
                    "Sign in on another Mac, Windows, or Linux machine to see it here automatically, or add a Cloud PC.",
                )
            };
            col = col.child(
                settings_card(pal).child(
                    div()
                        .p(px(30.0))
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(46.0))
                                .h(px(46.0))
                                .rounded(px(13.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(IconName::ComputerDesktop, 22.0, pal.accent)),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(empty_title),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .text_center()
                                .child(empty_desc),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .mt(px(4.0))
                                .child(
                                    div()
                                        .id("fabushi-empty-sync-btn")
                                        .cursor_pointer()
                                        .px(px(14.0))
                                        .py(px(7.0))
                                        .rounded(px(8.0))
                                        .bg(rgb(pal.accent))
                                        .hover(|s| s.bg(rgb(pal.accent_hover)))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.pending_event = Some(
                                                    SettingsComputersEvent::RefreshComputers,
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "刷新设备列表", "Sync Devices")),
                                )
                                .child(
                                    div()
                                        .id("fabushi-empty-assist-btn")
                                        .cursor_pointer()
                                        .px(px(14.0))
                                        .py(px(7.0))
                                        .rounded(px(8.0))
                                        .bg(rgb(pal.input_bg))
                                        .border_1()
                                        .border_color(rgb(pal.border_fg))
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.set_overview_tab(
                                                    SettingsComputersTab::RemoteAssist,
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "远程协助他人 →", "Remote Assist →")),
                                ),
                        ),
                ),
            );
        } else {
            if !online_nodes.is_empty() {
                let heading = if lang.starts_with("zh") {
                    format!("在线设备（{}）", online_nodes.len())
                } else {
                    format!("Online Devices ({})", online_nodes.len())
                };
                col = col
                    .child(self.render_group_section_label(heading, pal.success, pal))
                    .child(self.render_fluid_card_grid(
                        online_nodes
                            .iter()
                            .enumerate()
                            .map(|(idx, node)| {
                                self.render_online_device_card(node, idx, pal, lang, cx)
                            })
                            .collect(),
                        cols,
                    ));
            }

            if !offline_nodes.is_empty() {
                let heading = if lang.starts_with("zh") {
                    format!("离线设备（{}）", offline_nodes.len())
                } else {
                    format!("Offline Devices ({})", offline_nodes.len())
                };
                col = col
                    .child(self.render_group_section_label(heading, pal.text_secondary, pal))
                    .child(self.render_fluid_card_grid(
                        offline_nodes
                            .iter()
                            .enumerate()
                            .map(|(idx, node)| {
                                self.render_offline_device_card(node, idx, now_ms, pal, lang, cx)
                            })
                            .collect(),
                        cols,
                    ));
            }
        }

        col.child(self.render_tailnet_mesh_card(pal, lang, cx))
            .into_any_element()
    }

    /// Renders the Cloud PCs tab using the exact same responsive multi-column fluid grid.
    pub(crate) fn render_cloud_computers_tab(
        &self,
        avail_w: f32,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut clouds: Vec<&ComputerNodeDto> = self
            .computers
            .iter()
            .filter(|c| c.kind == ComputerNodeKind::CloudServer)
            .collect();
        clouds.sort_by(|a, b| {
            let on_a = self.is_node_online(a);
            let on_b = self.is_node_online(b);
            on_b.cmp(&on_a)
                .then_with(|| b.is_favorite.cmp(&a.is_favorite))
                .then_with(|| a.display_name.cmp(&b.display_name))
        });

        if clouds.is_empty() {
            return settings_card(pal)
                .child(
                    div()
                        .p(px(36.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(50.0))
                                .h(px(50.0))
                                .rounded(px(14.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(IconName::ComputerDesktop, 24.0, pal.accent)),
                        )
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(lang, "添加常驻云电脑", "Add an Always-On Cloud PC")),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(rgb(pal.text_secondary))
                                .text_center()
                                .child(tr_str(
                                    lang,
                                    "绑定 Linux / macOS / Windows 云服务器，随时随地一键进入远程桌面与终端。",
                                    "Connect Linux, macOS, or Windows cloud servers for instant desktop and shell access.",
                                )),
                        )
                        .child(
                            div()
                                .id("sc-empty-create-cloud")
                                .cursor_pointer()
                                .mt(px(6.0))
                                .px(px(16.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .hover(|s| s.bg(rgb(pal.accent_hover)))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_cloud_form(this.current_bot_id, None);
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "+ 添加云电脑", "+ Add Cloud PC")),
                        ),
                )
                .into_any_element();
        }

        let cols = compute_grid_columns(avail_w);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut cards: Vec<AnyElement> = clouds
            .iter()
            .enumerate()
            .map(|(idx, node)| {
                if self.is_node_online(node) {
                    self.render_online_device_card(node, idx, pal, lang, cx)
                } else {
                    self.render_offline_device_card(node, idx, now_ms, pal, lang, cx)
                }
            })
            .collect();
        cards.push(self.render_add_cloud_ghost_card(pal, lang, cx));
        self.render_fluid_card_grid(cards, cols)
    }

    fn render_group_section_label(
        &self,
        title: String,
        dot_color: u32,
        pal: TdesktopThemePalette,
    ) -> Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .px(px(2.0))
            .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(dot_color)))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_secondary))
                    .child(title),
            )
    }

    /// Arranges cards into equal-width `flex_1` rows of `cols` slots so cards always fill 100%
    /// of viewport width with zero right-side black void.
    fn render_fluid_card_grid(&self, cards: Vec<AnyElement>, cols: usize) -> AnyElement {
        let cols = cols.max(1);
        let mut rows_col = div().w_full().flex().flex_col().gap(px(14.0));
        let mut iter = cards.into_iter();
        loop {
            let mut row_items: Vec<AnyElement> = Vec::with_capacity(cols);
            for _ in 0..cols {
                if let Some(c) = iter.next() {
                    row_items.push(c);
                } else {
                    break;
                }
            }
            if row_items.is_empty() {
                break;
            }
            let missing = cols.saturating_sub(row_items.len());
            let mut row = div().w_full().flex().flex_row().gap(px(14.0));
            for item in row_items {
                row = row.child(div().flex_1().min_w(px(0.0)).flex().child(item));
            }
            for _ in 0..missing {
                row = row.child(div().flex_1().min_w(px(0.0)));
            }
            rows_col = rows_col.child(row);
        }
        rows_col.into_any_element()
    }

}
