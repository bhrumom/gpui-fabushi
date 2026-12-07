//! Fabushi Remote Hub 56px top action bar with Quick-Connect 9-digit ID, Search, and Filter pills.

use gpui::prelude::FluentBuilder;
use gpui::*;

use super::RemoteDeviceFilter;
use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::computer_workbench::render_ime_text_preview;
use crate::views::settings::sections::settings_computers::{
    AssistInputField, SettingsComputersEvent, SettingsComputersPage, SettingsComputersSections,
    SettingsComputersTab,
};

impl SettingsComputersSections {

    /// Renders the 56px top action bar (ZERO redundant `×` close button in full-bleed mode!)
    /// featuring Quick-Connect 9-digit Assist ID, Search box, Filter pills, Refresh, and + Add Cloud PC.
    pub(crate) fn render_hub_header(
        &self,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_my_devices = self.page == SettingsComputersPage::Overview
            && self.overview_tab == SettingsComputersTab::MyDevices;
        let show_quick_bar = self.page == SettingsComputersPage::Overview;

        let (qc_text, qc_pre) = self
            .input_quick_connect
            .as_ref()
            .map(|c| c.read(cx).text_and_preedit(self.quick_connect_draft.clone()))
            .unwrap_or_else(|| (self.quick_connect_draft.clone(), None));
        let (search_text, search_pre) = self
            .input_hub_search
            .as_ref()
            .map(|c| c.read(cx).text_and_preedit(self.hub_search_query.clone()))
            .unwrap_or_else(|| (self.hub_search_query.clone(), None));

        let page_title = match &self.page {
            SettingsComputersPage::Overview => match self.overview_tab {
                SettingsComputersTab::MyDevices => tr_str(lang, "我的设备", "My Devices").to_string(),
                SettingsComputersTab::RemoteAssist => {
                    tr_str(lang, "远程协助", "Remote Assist").to_string()
                }
                SettingsComputersTab::CloudComputers => {
                    tr_str(lang, "云电脑", "Cloud PCs").to_string()
                }
                SettingsComputersTab::AiMcpHub => {
                    tr_str(lang, "AI & MCP 授权中心", "AI & MCP Hub").to_string()
                }
            },
            SettingsComputersPage::Detail(nid) => self
                .computers
                .iter()
                .find(|c| c.node_id == *nid)
                .map(|c| c.display_name.clone())
                .unwrap_or_else(|| tr_str(lang, "设备管理", "Device Settings").to_string()),
            SettingsComputersPage::CloudForm => {
                if self.editing_node_id.is_some() {
                    tr_str(lang, "编辑云电脑", "Edit Cloud PC").to_string()
                } else {
                    tr_str(lang, "添加云电脑", "Add Cloud PC").to_string()
                }
            }
        };

        let filter_pills = [
            (RemoteDeviceFilter::All, "sc-filter-all", tr_str(lang, "全部", "All")),
            (
                RemoteDeviceFilter::Online,
                "sc-filter-online",
                tr_str(lang, "在线", "Online"),
            ),
            (
                RemoteDeviceFilter::Cloud,
                "sc-filter-cloud",
                tr_str(lang, "云电脑", "Cloud"),
            ),
        ];

        div()
            .id("fabushi-remote-header")
            .h(px(56.0))
            .flex_shrink_0()
            .w_full()
            .px(px(20.0))
            .bg(rgb(pal.topbar_bg))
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
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(15.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(page_title),
                    )
                    .when(is_my_devices, |row| {
                        row.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .p(px(2.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(pal.separator_rgba())
                                .gap(px(2.0))
                                .children(filter_pills.into_iter().map(|(flt, id, lbl)| {
                                    let active = self.device_filter == flt;
                                    div()
                                        .id(id)
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(3.5))
                                        .rounded(px(6.0))
                                        .when(active, |el| el.bg(rgb(pal.card_bg)))
                                        .text_size(px(11.5))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(rgb(if active {
                                            pal.text_primary
                                        } else {
                                            pal.text_secondary
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.device_filter = flt;
                                                cx.notify();
                                            }),
                                        )
                                        .child(lbl)
                                })),
                        )
                        .child(
                            div()
                                .id("sc-hub-search-input")
                                .cursor_text()
                                .w(px(172.0))
                                .h(px(30.0))
                                .px(px(9.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.input_bg))
                                .border_1()
                                .border_color(rgb(
                                    if self.assist_focus == AssistInputField::HubSearch {
                                        pal.accent
                                    } else {
                                        pal.border_fg
                                    },
                                ))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.ensure_form_inputs(cx);
                                        this.assist_focus = AssistInputField::HubSearch;
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon(IconName::Search, 12.5, pal.text_secondary))
                                .child(
                                    div().flex_1().min_w(px(0.0)).overflow_hidden().child(
                                        render_ime_text_preview(
                                            &search_text,
                                            search_pre.as_deref(),
                                            tr_str(lang, "搜索设备...", "Search devices..."),
                                            self.assist_focus == AssistInputField::HubSearch,
                                            false,
                                            pal.text_primary,
                                            pal,
                                        ),
                                    ),
                                ),
                        )
                    })
                    .when(show_quick_bar, |row| {
                        row.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("sc-quick-connect-input")
                                        .cursor_text()
                                        .w(px(188.0))
                                        .h(px(30.0))
                                        .px(px(9.0))
                                        .rounded(px(8.0))
                                        .bg(rgb(pal.input_bg))
                                        .border_1()
                                        .border_color(rgb(
                                            if self.assist_focus == AssistInputField::QuickConnectId
                                            {
                                                pal.accent
                                            } else {
                                                pal.border_fg
                                            },
                                        ))
                                        .flex()
                                        .items_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.ensure_form_inputs(cx);
                                                this.assist_focus =
                                                    AssistInputField::QuickConnectId;
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            div().flex_1().min_w(px(0.0)).overflow_hidden().child(
                                                render_ime_text_preview(
                                                    &qc_text,
                                                    qc_pre.as_deref(),
                                                    tr_str(
                                                        lang,
                                                        "输入 9 位协助码快速连接",
                                                        "Quick connect 9-digit ID",
                                                    ),
                                                    self.assist_focus
                                                        == AssistInputField::QuickConnectId,
                                                    false,
                                                    pal.text_primary,
                                                    pal,
                                                ),
                                            ),
                                        ),
                                )
                                .when(!self.quick_connect_draft.trim().is_empty(), |box_row| {
                                    box_row.child(
                                        div()
                                            .id("sc-quick-connect-go-btn")
                                            .cursor_pointer()
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .rounded(px(8.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                pal.accent,
                                                0.16,
                                            ))
                                            .hover(|s| {
                                                s.bg(TdesktopThemePalette::rgba_with_alpha(
                                                    pal.accent,
                                                    0.26,
                                                ))
                                            })
                                            .flex()
                                            .items_center()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.accent))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.submit_quick_connect();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "连接", "Go")),
                                    )
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("sc-refresh-btn")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .h(px(30.0))
                            .px(px(11.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(rgb(pal.border_fg))
                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .whitespace_nowrap()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.pending_event =
                                        Some(SettingsComputersEvent::RefreshComputers);
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "刷新", "Refresh")),
                    )
                    .child(
                        div()
                            .id("sc-create-cloud-btn")
                            .cursor_pointer()
                            .flex_shrink_0()
                            .h(px(30.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.accent))
                            .hover(|s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .whitespace_nowrap()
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
            .into_any_element()
    }
}
