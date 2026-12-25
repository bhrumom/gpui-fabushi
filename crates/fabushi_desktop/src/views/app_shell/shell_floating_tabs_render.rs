//! Floating chat-bound window rendering for [`AppShell`].
//!
//! Renders every [`ChatFloatingWindow`] whose `bound_chat_id == active_chat_id` inside
//! `app-shell-chat-column` with:
//! - Draggable title bar supporting in-chat repositioning, drag-to-left-contact/bot rebinding,
//!   and drag-to-right-sidebar docking.
//! - Live interactive body for Mini Apps (`BotAttachWebView`), Browser tabs (`WKWebView` /
//!   preview), Custom tabs (`Page`, live PTY `Terminal`, `Presentation`), and Standard side panes.
//! - Collapse/Expand, Dock-to-SidePanel, Close, and bottom-right resize handle.

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::app_shell::shell_bot_fusion::browser_compact_host_label;
use crate::views::app_shell::shell_floating_cua::{
    FloatingCuaConnectionStatus, should_render_in_app_cua_card,
};
use crate::views::app_shell::shell_floating_tabs::{
    FLOATING_WINDOW_COLLAPSED_H, FloatingTabContent, FloatingWindowResizeState, TabDragGhostView,
    TabDragPayload, TabDragSource,
};
use crate::views::shell::AppShell;
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

impl AppShell {
    /// Renders all floating windows strictly bound to `active_chat_id` inside `app-shell-chat-column`.
    pub fn render_chat_floating_windows(
        &mut self,
        active_chat_id: u64,
        occ_ctx: &crate::views::app_shell::webview_occlusion::ShellNativeOcclusionContext,
        chat_col_rect: Option<crate::views::app_shell::webview_occlusion::WindowRectPx>,
        pal: &TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let windows: Vec<_> = self
            .floating_tabs
            .windows_for_chat(active_chat_id)
            .into_iter()
            .cloned()
            .collect();
        if windows.is_empty() {
            return Vec::new();
        }
        let ob = pal.openbot_palette();
        let lang = self.active_lang_id().to_string();
        let is_zh = lang.starts_with("zh");
        let is_bot_chat = self.is_chat_bot(active_chat_id, cx);
        let top_z = windows.iter().map(|w| w.z_order).max().unwrap_or(0);
        let is_dragging_or_resizing =
            cx.has_active_drag() || self.floating_tabs.resizing_window.is_some();

        let mut elements = Vec::with_capacity(windows.len());
        for (idx, fw) in windows.into_iter().enumerate() {
            // Single Active Surface invariant: when a CUA window is popped out into the OS System
            // PiP window (`pip_open == true`), NEVER render a duplicate overlapping in-app card!
            if let FloatingTabContent::ComputerWindowStream(ref cua_state) = fw.content {
                if !should_render_in_app_cua_card(cua_state) {
                    continue;
                }
            }

            let win_id = fw.id.clone();
            let win_id_focus = win_id.clone();
            let win_id_collapse = win_id.clone();
            let win_id_dock = win_id.clone();
            let win_id_close = win_id.clone();
            let win_id_resize = win_id.clone();
            let is_topmost = fw.z_order == top_z;
            let title = fw.content.display_title(is_zh);
            let badge = fw.content.kind_badge(is_zh).to_string();
            let subtitle = match &fw.content {
                FloatingTabContent::MiniApp(tab) => {
                    crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                        &tab.bot_username,
                    )
                    .map(|h| format!("@{h}"))
                    .unwrap_or_default()
                }
                FloatingTabContent::BrowserTab { url, .. } => browser_compact_host_label(url),
                FloatingTabContent::CustomTab(tab) => tab.terminal_cwd.clone(),
                FloatingTabContent::SidePane(_) => String::new(),
                FloatingTabContent::ComputerWindowStream(state) => state.source.subtitle(),
            };
            let drag_payload = TabDragPayload {
                source: TabDragSource::FloatingWindow {
                    window_id: win_id.clone(),
                    from_chat_id: active_chat_id,
                },
                title: title.clone(),
                subtitle: subtitle.clone(),
                badge: badge.clone(),
            };

            let (header, header_h, card_border_col): (AnyElement, f32, Rgba) = match &fw.content {
                FloatingTabContent::ComputerWindowStream(state) => {
                    let border_col = if matches!(
                        state.status,
                        FloatingCuaConnectionStatus::HumanCheckpoint { .. }
                    ) {
                        rgb(0xF59E0B)
                    } else if state.is_interactive() {
                        rgb(0x22C55E)
                    } else if is_topmost {
                        ob.accent()
                    } else {
                        ob.border_hairline()
                    };
                    let unified = self.render_floating_cua_unified_header(
                        idx,
                        &win_id,
                        state,
                        fw.collapsed,
                        drag_payload,
                        pal,
                        &lang,
                        cx,
                    );
                    (unified, 32.0, border_col)
                }
                _ => {
                    let kind_icon: AnyElement = match &fw.content {
                        FloatingTabContent::MiniApp(_) => {
                            tg_icon_rgba(IconName::HubAppStore, 13.0, ob.accent())
                                .into_any_element()
                        }
                        FloatingTabContent::BrowserTab { .. } => {
                            openbot_stage_icon(OpenBotStageIcon::Globe, 13.0, ob.text_primary())
                                .into_any_element()
                        }
                        FloatingTabContent::CustomTab(tab) => {
                            openbot_stage_icon(tab.kind.stage_icon(), 13.0, ob.text_primary())
                                .into_any_element()
                        }
                        FloatingTabContent::SidePane(pane) => {
                            tg_icon_rgba(pane.icon(), 13.0, ob.text_primary()).into_any_element()
                        }
                        FloatingTabContent::ComputerWindowStream(_) => unreachable!(),
                    };

                    let generic_header = div()
                        .id(("chat-floating-win-hdr", idx))
                        .h(px(FLOATING_WINDOW_COLLAPSED_H))
                        .w_full()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .bg(ob.bg_surface())
                        .border_b_1()
                        .border_color(ob.border_hairline())
                        .cursor_grab()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .on_drag(drag_payload, |payload: &TabDragPayload, _offset, _, cx| {
                            cx.new(|_| TabDragGhostView::from_payload(payload))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(kind_icon)
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(title),
                                )
                                .when(is_bot_chat, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(5.0))
                                            .bg(rgba(0x22C55E22))
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0x4ADE80))
                                            .child(tr_str(&lang, "Bot 可见", "Bot Aware")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .id(("chat-floating-win-collapse", idx))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(ob.bg_control_hover()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.floating_tabs
                                                    .toggle_collapsed(&win_id_collapse);
                                                if this
                                                    .floating_tabs
                                                    .windows
                                                    .iter()
                                                    .any(|w| w.id == win_id_collapse && w.collapsed)
                                                {
                                                    this.hide_floating_window_native_view(
                                                        &win_id_collapse,
                                                        cx,
                                                    );
                                                }
                                                this.persist_workspace_tab_session_now(cx);
                                                cx.notify();
                                            }),
                                        )
                                        .child(if fw.collapsed { "▢" } else { "—" }),
                                )
                                .child(
                                    div()
                                        .id(("chat-floating-win-dock", idx))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(ob.bg_control_hover()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.dock_floating_window_to_side_panel(
                                                    &win_id_dock,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(openbot_stage_icon(
                                            OpenBotStageIcon::PanelRight,
                                            12.0,
                                            ob.text_muted(),
                                        )),
                                )
                                .child(
                                    div()
                                        .id(("chat-floating-win-close", idx))
                                        .cursor_pointer()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(rgba(0xEF444433)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.close_floating_window(&win_id_close, cx);
                                            }),
                                        )
                                        .child(openbot_stage_icon(
                                            OpenBotStageIcon::Close,
                                            11.0,
                                            ob.text_muted(),
                                        )),
                                ),
                        )
                        .into_any_element();
                    let border_col = if is_topmost {
                        ob.accent()
                    } else {
                        ob.border_hairline()
                    };
                    (generic_header, FLOATING_WINDOW_COLLAPSED_H, border_col)
                }
            };

            let card_h = if fw.collapsed { header_h } else { fw.height };
            let body_h = (fw.height - header_h).max(120.0);

            let win_rect = chat_col_rect.map(|c| {
                crate::views::app_shell::webview_occlusion::WindowRectPx::from_xywh(
                    c.x + fw.pos_x,
                    c.y + fw.pos_y,
                    fw.width,
                    fw.height,
                )
            });
            let win_occluded = occ_ctx
                .evaluate_for_surface(win_rect, false, true)
                .visually_occluded;
            let body_el: Option<AnyElement> = if fw.collapsed {
                None
            } else {
                Some(self.render_floating_window_body(
                    idx,
                    &fw.id,
                    &fw.content,
                    fw.width,
                    body_h,
                    win_occluded || is_dragging_or_resizing,
                    pal,
                    &lang,
                    cx,
                ))
            };

            let start_w = fw.width;
            let start_h = fw.height;
            let card = div()
                .id(("chat-floating-window", idx))
                .absolute()
                .left(px(fw.pos_x))
                .top(px(fw.pos_y))
                .w(px(fw.width))
                .h(px(card_h))
                .rounded(px(12.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(card_border_col)
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.floating_tabs.bring_to_front(&win_id_focus);
                        this.bring_floating_window_native_front(&win_id_focus, cx);
                        this.schedule_workspace_tab_session_save(cx);
                        cx.notify();
                    }),
                )
                .child(header)
                .when_some(body_el, |el, body| {
                    el.child(
                        div()
                            .relative()
                            .flex_1()
                            .w_full()
                            .min_h(px(0.0))
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(body)
                            .child(
                                div()
                                    .id(("chat-floating-win-resize", idx))
                                    .absolute()
                                    .right(px(2.0))
                                    .bottom(px(2.0))
                                    .w(px(14.0))
                                    .h(px(14.0))
                                    .cursor_nwse_resize()
                                    .flex()
                                    .items_end()
                                    .justify_end()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.floating_tabs.bring_to_front(&win_id_resize);
                                            this.floating_tabs.resizing_window =
                                                Some(FloatingWindowResizeState {
                                                    window_id: win_id_resize.clone(),
                                                    start_mouse_x: f32::from(ev.position.x),
                                                    start_mouse_y: f32::from(ev.position.y),
                                                    start_width: start_w,
                                                    start_height: start_h,
                                                });
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .border_r_2()
                                            .border_b_2()
                                            .border_color(ob.text_muted())
                                            .opacity(0.65),
                                    ),
                            ),
                    )
                })
                .into_any_element();

            elements.push(card);
        }
        elements
    }

    #[allow(clippy::too_many_arguments)]
    fn render_floating_window_body(
        &mut self,
        idx: usize,
        window_id: &str,
        content: &FloatingTabContent,
        width: f32,
        height: f32,
        occluded: bool,
        pal: &TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ob = pal.openbot_palette();
        let is_zh = lang.starts_with("zh");
        match content {
            FloatingTabContent::MiniApp(tab) => tab.webview.clone().into_any_element(),
            FloatingTabContent::BrowserTab { tab_id, title, url } => {
                let (live_title, live_url, loading, cached_text, cached_preview, use_native_wk) =
                    self.browser_workspace
                        .as_ref()
                        .map(|bw| {
                            let r = bw.read(cx);
                            let entry = r.session.tab_by_id(tab_id);
                            let lt = entry
                                .map(|t| t.display_title(is_zh))
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| title.clone());
                            let lu = entry
                                .map(|t| t.url.clone())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| url.clone());
                            let ld = entry.is_some_and(|t| t.loading);
                            let txt = r.tab_text_snapshots.get(tab_id).cloned();
                            let preview = entry.and_then(|t| t.preview.image.clone());
                            let wk_allowed = cfg!(target_os = "macos")
                                && !r.has_cef_tab(tab_id)
                                && !r.is_tab_isolated_fingerprint(tab_id);
                            (lt, lu, ld, txt, preview, wk_allowed)
                        })
                        .unwrap_or_else(|| {
                            (
                                title.clone(),
                                url.clone(),
                                false,
                                None,
                                None,
                                cfg!(target_os = "macos"),
                            )
                        });

                let host_label = browser_compact_host_label(&live_url);
                let host_display = if host_label.is_empty() {
                    live_url.clone()
                } else {
                    host_label
                };
                let tid_reload = tab_id.clone();
                let tid_canvas = tab_id.clone();
                let bw_opt = self.browser_workspace.clone();
                let show_native = !occluded && use_native_wk;

                let viewport: AnyElement = if let Some(bw) = bw_opt {
                    let bw_for_canvas = bw.clone();
                    let sync_canvas = canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, window, cx| {
                            if use_native_wk {
                                bw_for_canvas.update(cx, |w, wcx| {
                                    w.sync_native_wkwebview_for_floating_tab(
                                        &tid_canvas,
                                        window,
                                        bounds,
                                        show_native,
                                        wcx,
                                    );
                                });
                            }
                        },
                    )
                    .absolute()
                    .inset_0();

                    div()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_h(px(0.0))
                        .bg(ob.bg_canvas())
                        .overflow_hidden()
                        .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                            this.blur_all_chats_inline_text_inputs(cx);
                            cx.notify();
                        }))
                        .when(!use_native_wk || occluded, |el| {
                            if let Some(preview_img) = cached_preview.clone() {
                                el.child(
                                    img(preview_img)
                                        .size_full()
                                        .object_fit(ObjectFit::Cover),
                                )
                            } else {
                                let excerpt = cached_text
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(|s| s.chars().take(1200).collect::<String>())
                                    .unwrap_or_else(|| {
                                        if is_zh {
                                            format!("实时网页标签：{live_title}\n地址：{live_url}")
                                        } else {
                                            format!("Live browser tab: {live_title}\nURL: {live_url}")
                                        }
                                    });
                                el.child(
                                    div()
                                        .id(("chat-floating-browser-fallback", idx))
                                        .size_full()
                                        .p(px(12.0))
                                        .overflow_y_scroll()
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ob.text_primary())
                                                .child(live_title.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .child(live_url.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_secondary())
                                                .child(excerpt),
                                        ),
                                )
                            }
                        })
                        .child(sync_canvas)
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .w_full()
                        .p(px(12.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .child(live_url.clone())
                        .into_any_element()
                };

                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(28.0))
                            .w_full()
                            .flex_shrink_0()
                            .px(px(8.0))
                            .bg(ob.bg_surface())
                            .border_b_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .child(if loading {
                                        format!("{} · {host_display}", tr_str(lang, "加载中", "Loading"))
                                    } else {
                                        host_display
                                    }),
                            )
                            .child(
                                div()
                                    .id(("floating-browser-reload", idx))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.0))
                                    .text_color(ob.text_muted())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.refresh_floating_browser_tab_text_snapshot_async(
                                                tid_reload.clone(),
                                                cx,
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child("↻"),
                            ),
                    )
                    .child(viewport)
                    .into_any_element()
            }
            FloatingTabContent::CustomTab(tab) => {
                let win_id_edit = window_id.to_string();
                let inner = self
                    .render_side_panel_custom_tab_body(tab, width, height, pal, lang, cx);
                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.floating_tabs.focused_custom_tab_window_id =
                                Some(win_id_edit.clone());
                            cx.notify();
                        }),
                    )
                    .child(inner)
                    .into_any_element()
            }
            FloatingTabContent::SidePane(pane) => {
                self.render_unified_side_pane_body(*pane, false, pal, lang, cx)
            }
            FloatingTabContent::ComputerWindowStream(state) => {
                self.render_floating_cua_window_body(idx, window_id, state, width, height, pal, lang, cx)
            }
        }
    }
}
