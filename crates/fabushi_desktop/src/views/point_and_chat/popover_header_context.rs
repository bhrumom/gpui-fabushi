//! Header bar, inline Bot switcher dropdown, and captured screen context strip (with thumbnail
//! chips and expandable inline zoom preview) for [`PointPopoverView`].

use std::sync::Arc;

use fabushi_ui_specs::point_and_chat::PointAndChatMode;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::theme::{tg_icon_rgba, IconName};

use super::popover_window::PointPopoverView;
use super::shared_state::{
    truncate_chars_with_ellipsis, PointAndChatAction, PointAndChatSharedState,
};

impl PointPopoverView {
    pub(super) fn render_header(
        &mut self,
        snap: &PointAndChatSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = &snap.palette;
        let text_pri = rgb(pal.text_primary);
        let text_sec = rgb(pal.text_secondary);
        let border_col = pal.hairline_border_rgba();

        let (bot_name, bot_initial, bot_accent) = match snap.selected_bot() {
            Some(b) => (b.display_name.clone(), b.avatar_initial(), b.accent_hex),
            None => ("Fabushi".to_string(), "F".to_string(), pal.accent),
        };
        let is_streaming = snap.is_streaming();
        let is_pinned = snap.pinned;

        div()
            .id("pt-popover-header")
            .w_full().h(px(40.0)).flex_shrink_0().px(px(10.0))
            .border_b_1().border_color(pal.separator_rgba())
            .flex().items_center().justify_between().gap(px(6.0))
            .child(
                div()
                    .flex_1().min_w(px(0.0)).h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .flex().items_center().gap(px(6.0))
                    .child(
                        div()
                            .id("pt-bot-selector-pill")
                            .cursor_pointer().max_w(px(195.0)).px(px(7.0)).py(px(3.5))
                            .rounded_full()
                            .bg(if self.bot_dropdown_open { pal.row_active_rgba() } else { pal.row_hover_rgba() })
                            .border_1().border_color(border_col)
                            .hover(|s| s.bg(pal.row_active_rgba()))
                            .flex().items_center().gap(px(6.0))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.bot_dropdown_open = !this.bot_dropdown_open;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .relative().w(px(18.0)).h(px(18.0)).flex_shrink_0()
                                    .rounded_full().bg(rgb(bot_accent))
                                    .flex().items_center().justify_center()
                                    .text_size(px(10.0)).font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF)).child(bot_initial)
                                    .when(is_streaming, |avatar| {
                                        avatar.child(
                                            div()
                                                .absolute().right(px(-1.0)).bottom(px(-1.0))
                                                .w(px(6.0)).h(px(6.0)).rounded_full()
                                                .bg(rgb(pal.success))
                                                .border_1().border_color(rgb(pal.card_bg)),
                                        )
                                    }),
                            )
                            .child(
                                div().truncate().text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD).text_color(text_pri)
                                    .child(bot_name),
                            )
                            .child(
                                div().flex_shrink_0().text_size(px(10.0)).text_color(text_sec)
                                    .child(if self.bot_dropdown_open { "▴" } else { "▾" }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0().flex().items_center().gap(px(4.0))
                    .child(
                        div()
                            .id("pt-header-add-point-btn")
                            .cursor_pointer().px(px(7.5)).py(px(3.5)).rounded(px(7.0))
                            .bg(pal.row_hover_rgba()).hover(|s| s.bg(pal.row_active_rgba()))
                            .text_size(px(11.0)).font_weight(FontWeight::MEDIUM).text_color(text_pri)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::AddOrRepointRegion {
                                    replace_all: ev.modifiers.shift,
                                });
                            }))
                            .child(tr_str(lang, "+ 指向", "+ Point")),
                    )
                    .child(
                        div()
                            .id("pt-header-pin-btn")
                            .cursor_pointer().w(px(24.0)).h(px(24.0)).rounded(px(7.0))
                            .bg(if is_pinned {
                                TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.20)
                            } else {
                                pal.row_hover_rgba()
                            })
                            .hover(|s| s.bg(pal.row_active_rgba()))
                            .flex().items_center().justify_center()
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::TogglePin);
                                cx.notify();
                            }))
                            .child(tg_icon_rgba(IconName::Pin, 12.5, if is_pinned { rgb(pal.accent) } else { text_sec })),
                    )
                    .child(
                        div()
                            .id("pt-header-open-main-btn")
                            .cursor_pointer().w(px(24.0)).h(px(24.0)).rounded(px(7.0))
                            .bg(pal.row_hover_rgba()).hover(|s| s.bg(pal.row_active_rgba()))
                            .flex().items_center().justify_center()
                            .text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text_sec)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::OpenInFabushi);
                            }))
                            .child("↗"),
                    )
                    .child(
                        div()
                            .id("pt-header-close-btn")
                            .cursor_pointer().w(px(24.0)).h(px(24.0)).rounded(px(7.0))
                            .bg(pal.row_hover_rgba())
                            .hover(|s| s.bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.24)))
                            .flex().items_center().justify_center()
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.dismiss(window, cx);
                            }))
                            .child(tg_icon_rgba(IconName::Close, 11.0, text_sec)),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_bot_dropdown(
        &mut self,
        snap: &PointAndChatSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = &snap.palette;
        let text_pri = rgb(pal.text_primary);
        let text_sec = rgb(pal.text_secondary);
        let selected_id = snap.selected_bot().map(|b| b.user_id);

        let mut list = div()
            .id("pt-bot-dropdown-panel")
            .w_full().max_h(px(208.0)).overflow_y_scroll().px(px(8.0)).py(px(6.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(
                pal.menu_bg,
                if pal.mode.is_dark() { 0.96 } else { 0.98 },
            ))
            .border_b_1().border_color(pal.separator_rgba())
            .flex().flex_col().gap(px(2.0));

        if snap.available_bots.is_empty() {
            return list
                .child(
                    div().px(px(8.0)).py(px(6.0)).text_size(px(11.5)).text_color(text_sec)
                        .child(tr_str(lang, "当前使用默认 Fabushi 助手", "Using default Fabushi assistant")),
                )
                .into_any_element();
        }

        for bot in &snap.available_bots {
            let is_active = selected_id == Some(bot.user_id);
            let bot_id = bot.user_id;
            let subtitle = if !bot.subtitle.trim().is_empty() {
                bot.subtitle.clone()
            } else if !bot.username.trim().is_empty() {
                format!("@{}", bot.username.trim_start_matches('@'))
            } else {
                String::new()
            };
            list = list.child(
                div()
                    .id(SharedString::from(format!("pt-bot-choice-{bot_id}")))
                    .cursor_pointer().w_full().px(px(8.0)).py(px(5.5)).rounded(px(8.0))
                    .bg(if is_active {
                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14)
                    } else {
                        rgba(0x00000000)
                    })
                    .hover(|s| s.bg(pal.row_hover_rgba()))
                    .flex().items_center().justify_between().gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.shared.write().selected_bot_user_id = Some(bot_id);
                        this.bot_dropdown_open = false;
                        let _ = this.action_tx.send(PointAndChatAction::SelectBot { bot_user_id: bot_id });
                        cx.notify();
                    }))
                    .child(
                        div().flex_1().min_w(px(0.0)).flex().items_center().gap(px(8.0))
                            .child(
                                div().w(px(22.0)).h(px(22.0)).flex_shrink_0().rounded_full()
                                    .bg(rgb(bot.accent_hex)).flex().items_center().justify_center()
                                    .text_size(px(11.0)).font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF)).child(bot.avatar_initial()),
                            )
                            .child(
                                div().flex_1().min_w(px(0.0)).flex().flex_col()
                                    .child(div().truncate().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_pri).child(bot.display_name.clone()))
                                    .when(!subtitle.is_empty(), |col| {
                                        col.child(div().truncate().text_size(px(10.0)).text_color(text_sec).child(subtitle))
                                    }),
                            ),
                    )
                    .when(is_active, |row| {
                        row.child(div().flex_shrink_0().text_size(px(12.0)).font_weight(FontWeight::BOLD).text_color(rgb(pal.accent)).child("✓"))
                    }),
            );
        }
        list.into_any_element()
    }

    pub(super) fn render_context_strip(
        &mut self,
        snap: &PointAndChatSharedState,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pal = &snap.palette;
        if snap.attachments.is_empty() && snap.mode != PointAndChatMode::Capturing {
            return None;
        }
        let text_pri = rgb(pal.text_primary);
        let text_sec = rgb(pal.text_secondary);
        let border_col = pal.hairline_border_rgba();

        let mut chips = div().w_full().flex().flex_wrap().items_center().gap(px(6.0));
        if snap.mode == PointAndChatMode::Capturing && snap.attachments.is_empty() {
            chips = chips.child(
                div()
                    .px(px(9.0)).py(px(5.0)).rounded(px(8.0))
                    .bg(pal.row_hover_rgba()).border_1().border_color(border_col)
                    .flex().items_center().gap(px(6.0))
                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgb(pal.accent)))
                    .child(div().text_size(px(11.0)).text_color(text_sec).child(tr_str(lang, "正在捕获屏幕区域…", "Capturing screen region…"))),
            );
        }

        for att in &snap.attachments {
            let region = &att.region;
            let region_id = region.id.clone();
            let region_id_rm = region.id.clone();
            let is_expanded = self.expanded_attachment_id.as_deref() == Some(region.id.as_str());
            let app_badge = if !region.app_name.trim().is_empty() {
                region.app_name.trim().to_string()
            } else {
                tr_str(lang, "屏幕区域", "Screen").to_string()
            };
            let detail = if !region.snippet.trim().is_empty() {
                truncate_chars_with_ellipsis(&region.snippet, 24)
            } else if !region.window_title.trim().is_empty() {
                truncate_chars_with_ellipsis(&region.window_title, 24)
            } else {
                format!("{}×{}", region.width_px, region.height_px)
            };

            let thumb_el: AnyElement = if let Some(ref thumb) = att.thumbnail {
                img(ImageSource::Render(Arc::clone(thumb)))
                    .w(px(44.0)).h(px(30.0)).rounded(px(4.0)).object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                div()
                    .w(px(44.0)).h(px(30.0)).rounded(px(4.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14))
                    .flex().items_center().justify_center()
                    .text_size(px(9.0)).text_color(rgb(pal.accent))
                    .child(format!("{}×{}", region.width_px, region.height_px))
                    .into_any_element()
            };

            chips = chips.child(
                div()
                    .id(SharedString::from(format!("pt-att-chip-{}", region.id)))
                    .max_w(px(268.0)).p(px(4.0)).rounded(px(9.0))
                    .bg(if is_expanded { TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.14) } else { pal.row_hover_rgba() })
                    .border_1().border_color(if is_expanded { rgb(pal.accent) } else { border_col })
                    .flex().items_center().gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("pt-att-zoom-{}", region.id)))
                            .cursor_pointer().flex_1().min_w(px(0.0)).flex().items_center().gap(px(6.0))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if this.expanded_attachment_id.as_deref() == Some(region_id.as_str()) {
                                    this.expanded_attachment_id = None;
                                } else {
                                    this.expanded_attachment_id = Some(region_id.clone());
                                }
                                cx.notify();
                            }))
                            .child(thumb_el)
                            .child(
                                div().flex_1().min_w(px(0.0)).flex().flex_col()
                                    .child(div().truncate().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(text_pri).child(app_badge))
                                    .child(div().truncate().text_size(px(10.0)).text_color(text_sec).child(detail)),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pt-att-repoint-{}", region.id)))
                            .cursor_pointer().w(px(19.0)).h(px(19.0)).flex_shrink_0().rounded(px(5.0))
                            .hover(|s| s.bg(pal.row_active_rgba()))
                            .flex().items_center().justify_center()
                            .text_size(px(11.0)).text_color(text_sec)
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.action_tx.send(PointAndChatAction::AddOrRepointRegion { replace_all: true });
                            }))
                            .child("↻"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pt-att-remove-{}", region.id)))
                            .cursor_pointer().w(px(19.0)).h(px(19.0)).flex_shrink_0().rounded(px(5.0))
                            .hover(|s| s.bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.22)))
                            .flex().items_center().justify_center()
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if this.expanded_attachment_id.as_deref() == Some(region_id_rm.as_str()) {
                                    this.expanded_attachment_id = None;
                                }
                                let _ = this.action_tx.send(PointAndChatAction::RemoveRegion { region_id: region_id_rm.clone() });
                                cx.notify();
                            }))
                            .child(tg_icon_rgba(IconName::Close, 9.0, text_sec)),
                    ),
            );
        }

        let zoomed_preview = self.expanded_attachment_id.as_ref().and_then(|exp_id| {
            let att = snap.attachments.iter().find(|a| &a.region.id == exp_id)?;
            let preview_img = att.full_preview.as_ref().or(att.thumbnail.as_ref())?;
            let meta = if !att.region.window_title.is_empty() {
                format!(
                    "{} · {} ({}×{})",
                    att.region.app_name,
                    truncate_chars_with_ellipsis(&att.region.window_title, 36),
                    att.region.width_px,
                    att.region.height_px
                )
            } else {
                format!("{} ({}×{})", att.region.app_name, att.region.width_px, att.region.height_px)
            };
            Some(
                div()
                    .w_full().mt(px(6.0)).p(px(6.0)).rounded(px(9.0))
                    .bg(if pal.mode.is_dark() { rgba(0x090C12CC) } else { rgba(0xECEFF5DD) })
                    .border_1().border_color(border_col)
                    .flex().flex_col().gap(px(5.0))
                    .child(
                        img(ImageSource::Render(Arc::clone(preview_img)))
                            .w_full().h(px(136.0)).rounded(px(6.0)).object_fit(ObjectFit::Contain),
                    )
                    .child(
                        div().w_full().flex().items_center().justify_between().gap(px(6.0))
                            .child(div().truncate().text_size(px(10.0)).text_color(text_sec).child(meta))
                            .child(
                                div()
                                    .id("pt-zoom-collapse-btn")
                                    .cursor_pointer().text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM).text_color(rgb(pal.accent))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.expanded_attachment_id = None;
                                        cx.notify();
                                    }))
                                    .child(tr_str(lang, "收起", "Collapse")),
                            ),
                    ),
            )
        });

        Some(
            div()
                .w_full().flex_shrink_0().px(px(12.0)).py(px(8.0))
                .border_b_1().border_color(pal.separator_rgba())
                .flex().flex_col().child(chips)
                .when_some(zoomed_preview, |col, prev| col.child(prev))
                .into_any_element(),
        )
    }
}
