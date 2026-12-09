//! Authentic Telegram Desktop Mini App sheet chrome, WKWebView bounds sync, overflow menu,
//! Main/Secondary buttons, and `@bot_username` footer rendering for [`BotAttachWebView`].

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_contracts::{MiniAppActionRequest, MiniAppControlMode};

#[cfg(target_os = "macos")]
use super::macos_wkwebview::MacOsWkWebView;
use super::bot_attach_web_view::{
    BotAttachWebView, BotWebViewPendingAction, MiniAppPresentationMode,
    format_miniapp_tool_display_label,
};
use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};

fn overflow_menu_btn(
    id: &'static str,
    label: impl Into<String>,
    fg: u32,
    pal: TdesktopThemePalette,
    on_click: impl Fn(&mut BotAttachWebView, &mut Context<BotAttachWebView>) + 'static,
    cx: &mut Context<BotAttachWebView>,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(rgb(pal.card_bg))
        .hover(|s| s.bg(rgb(pal.menu_hover_bg)))
        .text_size(px(11.5))
        .text_color(rgb(fg))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this, cx);
                cx.notify();
            }),
        )
        .child(label.into())
}

impl Render for BotAttachWebView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            if self.is_floating_pip && self.disclaimer_accepted {
                #[cfg(target_os = "macos")]
                let use_headless = MacOsWkWebView::is_headless_or_offline_test_env();
                #[cfg(not(target_os = "macos"))]
                let use_headless = true;

                let live_visible = self.pip_live_preview
                    && !self.external_modal_occluding
                    && !self.is_loading
                    && self.last_load_error.is_none();

                if !use_headless {
                    let entity = cx.entity().clone();
                    let pip_sync_canvas = canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, window, cx| {
                            let _ = entity.update(cx, |this, entity_cx| {
                                let had_events = this.sync_native_webview(
                                    window,
                                    bounds,
                                    live_visible,
                                    entity_cx,
                                );
                                if had_events {
                                    entity_cx
                                        .spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                                            let _ = weak.update(app, |_, cx| cx.notify());
                                        })
                                        .detach();
                                }
                            });
                        },
                    );
                    if self.pip_live_preview {
                        let pal = self.palette;
                        let lang = self.language_id.as_str();
                        let load_err = self.last_load_error.clone();
                        let pip_snap = (!live_visible
                            && !self.is_loading
                            && load_err.is_none())
                        .then(|| self.cached_occlusion_snapshot.clone())
                        .flatten();
                        return div()
                            .id("miniapp-pip-live-canvas-wrap")
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .w_full()
                            .h_full()
                            .bg(rgb(0x0B0E14))
                            .when_some(pip_snap, |el, snap_img| {
                                el.child(
                                    img(snap_img)
                                        .absolute()
                                        .inset_0()
                                        .w_full()
                                        .h_full()
                                        .object_fit(ObjectFit::Cover),
                                )
                            })
                            .child(pip_sync_canvas.absolute().inset_0())
                            .when(self.is_loading && load_err.is_none(), |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(tr_str(
                                            lang,
                                            "正在连接小程序实时画面...",
                                            "Connecting Mini App live view...",
                                        )),
                                )
                            })
                            .when_some(load_err, |el, err_msg| {
                                let pip_offline_aid = (!self.fapp_offline_mode
                                    && self.paired_fapp_installed)
                                    .then(|| self.paired_fapp_app_id.clone())
                                    .flatten();
                                el.child(
                                    div()
                                        .id("miniapp-pip-load-error")
                                        .absolute()
                                        .inset_0()
                                        .p(px(14.0))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0xF87171))
                                                .child(tr_str(
                                                    lang,
                                                    "小程序画面加载失败",
                                                    "Mini App failed to load",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(0xCBD5E1))
                                                .child(err_msg),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .id("miniapp-pip-reload-btn")
                                                        .cursor_pointer()
                                                        .px(px(12.0))
                                                        .py(px(5.0))
                                                        .rounded(px(8.0))
                                                        .bg(rgb(pal.accent))
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(|this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.reload_webview();
                                                                cx.notify();
                                                            }),
                                                        )
                                                        .child(tr_str(lang, "重新加载", "Reload")),
                                                )
                                                .when_some(pip_offline_aid, |row, offline_aid| {
                                                    row.child(
                                                        div()
                                                            .id("miniapp-pip-switch-offline-btn")
                                                            .cursor_pointer()
                                                            .px(px(12.0))
                                                            .py(px(5.0))
                                                            .rounded(px(8.0))
                                                            .bg(rgb(0x16A34A))
                                                            .text_size(px(11.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(0xFFFFFF))
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.pending_actions.push_back(
                                                                        BotWebViewPendingAction::SwitchToOfflineFapp {
                                                                            app_id: offline_aid.clone(),
                                                                        },
                                                                    );
                                                                    cx.notify();
                                                                }),
                                                            )
                                                            .child(tr_str(
                                                                lang,
                                                                "打开插件 (.fapp)",
                                                                "Open Plugin (.fapp)",
                                                            )),
                                                    )
                                                }),
                                        ),
                                )
                            })
                            .into_any_element();
                    }
                    return pip_sync_canvas.w(px(1.0)).h(px(1.0)).into_any_element();
                }

                if self.pip_live_preview {
                    let pal = self.palette;
                    let lang = self.language_id.as_str();
                    let title = if !self.ui_schema.title.trim().is_empty() {
                        self.ui_schema.title.clone()
                    } else {
                        self.bot_username.clone()
                    };
                    let tool_line = self
                        .active_webmcp_tool
                        .as_deref()
                        .map(|t| {
                            format!(
                                "WebMCP: {}",
                                format_miniapp_tool_display_label(
                                    t,
                                    (!title.trim().is_empty()).then_some(title.as_str())
                                )
                            )
                        })
                        .unwrap_or_else(|| self.control_status_text.clone());
                    let summary_line = self
                        .last_webmcp_state_summary
                        .as_ref()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| tr_str(lang, "实时画中画运行中", "Live PiP running").to_string());
                    return div()
                        .id("miniapp-pip-headless-preview")
                        .size_full()
                        .p(px(12.0))
                        .bg(rgb(0x0B0E14))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(title),
                        )
                        .when(!tool_line.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.accent))
                                    .child(tool_line),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(0xCBD5E1))
                                .child(summary_line),
                        )
                        .into_any_element();
                }
                return div().w(px(1.0)).h(px(1.0)).into_any_element();
            }
            self.hide_native_webview();
            return div().into_any_element();
        }
        let pal = self.palette;
        let lang = self.language_id.as_str();
        let app_title = if !self.ui_schema.title.trim().is_empty() {
            self.ui_schema.title.clone()
        } else {
            self.active_bot
                .as_ref()
                .map(|b| b.name.clone())
                .unwrap_or_else(|| "Mini App".to_string())
        };
        let short_name = self.current_short_name();
        let chat_id_opt = self.target_chat_i64();
        let resolved_url = self.resolved_webview_url();
        let bot_sub = if let Some(clean_un) =
            crate::views::content_hub::app_store_view::sanitize_miniapp_bot_username(
                &self.bot_username,
            ) {
            format!("@{clean_un}")
        } else if let Some(host) =
            crate::views::content_hub::app_store_view::extract_web_url_host(&resolved_url)
        {
            host
        } else {
            tr_str(lang, "网站应用", "Web App").to_string()
        };
        let browser_target = if resolved_url.starts_with("http://")
            || resolved_url.starts_with("https://")
        {
            resolved_url
        } else {
            format!(
                "/miniapps/{}/{}",
                self.bot_username.trim().trim_start_matches('@'),
                short_name
            )
        };

        let header_bg =
            Self::parse_hex_color(self.header_color_override.as_deref(), pal.top_bar_bg);
        let body_bg =
            Self::parse_hex_color(self.background_color_override.as_deref(), pal.modal_bg);
        let show_back = self.ui_schema.back_button_visible;
        let show_settings = self.ui_schema.settings_button_visible;
        let is_full = self.is_fullscreen;

        let overlay_covering_webview = !self.disclaimer_accepted
            || self.is_loading
            || self.last_load_error.is_some()
            || self.external_modal_occluding
            || self.write_access_prompt_open
            || self.menu_open
            || self.confirm_close_open
            || self.custom_popup.is_some();
        let native_visible = self.is_open && !overlay_covering_webview;

        #[cfg(target_os = "macos")]
        let use_headless_fallback = MacOsWkWebView::is_headless_or_offline_test_env();
        #[cfg(not(target_os = "macos"))]
        let use_headless_fallback = true;

        let main_viewport: AnyElement = if !self.disclaimer_accepted {
            self.render_disclaimer_panel(&app_title, &bot_sub, &short_name, cx)
        } else {
            let entity = cx.entity().clone();
            let bounds_canvas = canvas(
                |bounds, _, _| bounds,
                move |bounds, _, window, cx| {
                    let _ = entity.update(cx, |this, entity_cx| {
                        let had_events = this.sync_native_webview(
                            window,
                            bounds,
                            native_visible,
                            entity_cx,
                        );
                        if had_events {
                            entity_cx
                                .spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                                    let _ = weak.update(app, |_, cx| cx.notify());
                                })
                                .detach();
                        }
                    });
                },
            )
            .absolute()
            .inset_0();

            let fallback_content = if use_headless_fallback {
                Some(self.render_widgets_panel(&app_title, cx))
            } else {
                None
            };
            let sheet_load_err = if !use_headless_fallback {
                self.last_load_error.clone()
            } else {
                None
            };
            let initial_native_loading = !self.fapp_offline_mode
                && self.native_nav_in_flight
                && !self.native_initial_load_settled
                && !self.webmcp_page_ready;
            let show_native_loading = !use_headless_fallback
                && (self.is_loading || initial_native_loading)
                && sheet_load_err.is_none();
            let loading_target_hint = (!self.fapp_offline_mode)
                .then(|| {
                    self.url
                        .trim()
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string()
                })
                .filter(|s| !s.is_empty() && !s.starts_with("gpui-miniapp://"));
            let error_switch_offline_id = (!self.fapp_offline_mode && self.paired_fapp_installed)
                .then(|| self.paired_fapp_app_id.clone())
                .flatten();
            let show_occlusion_freeze_frame =
                !use_headless_fallback && !native_visible && !show_native_loading && sheet_load_err.is_none();
            let freeze_frame_img = if show_occlusion_freeze_frame {
                self.cached_occlusion_snapshot.clone()
            } else {
                None
            };
            let freeze_frame_fit = if crate::views::app_shell::webview_occlusion::snapshot_matches_bounds_aspect(
                self.cached_occlusion_snapshot_size,
                self.last_canvas_bounds,
            ) {
                ObjectFit::Fill
            } else {
                ObjectFit::Cover
            };
            let show_freeze_placeholder = show_occlusion_freeze_frame && freeze_frame_img.is_none();
            let placeholder_title = app_title.clone();
            let placeholder_bot = bot_sub.clone();

            div()
                .id("miniapp-webview-viewport")
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .overflow_hidden()
                .bg(rgb(body_bg))
                .when_some(fallback_content, |el, panel| el.child(panel))
                .when_some(freeze_frame_img, |el, snap_img| {
                    el.child(
                        img(snap_img)
                            .id("miniapp-occlusion-freeze-frame")
                            .absolute()
                            .inset_0()
                            .w_full()
                            .h_full()
                            .object_fit(freeze_frame_fit),
                    )
                })
                .when(show_freeze_placeholder, |el| {
                    el.child(
                        div()
                            .id("miniapp-occlusion-placeholder")
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0))
                            .child(tg_icon(IconName::HubAppStore, 24.0, pal.text_secondary))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(placeholder_title),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(placeholder_bot),
                            ),
                    )
                })
                .child(bounds_canvas)
                .when(show_native_loading, |el| {
                    el.child(
                        div()
                            .id("miniapp-sheet-loading")
                            .absolute()
                            .inset_0()
                            .px(px(20.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(
                                        lang,
                                        "正在加载小程序...",
                                        "Loading Mini App...",
                                    )),
                            )
                            .when_some(loading_target_hint, |col, target_url| {
                                col.child(
                                    div()
                                        .max_w(px(340.0))
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .opacity(0.75)
                                        .child(target_url),
                                )
                            }),
                    )
                })
                .when_some(sheet_load_err, |el, err_msg| {
                    el.child(
                        div()
                            .id("miniapp-sheet-load-error")
                            .absolute()
                            .inset_0()
                            .p(px(24.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xEF4444))
                                    .child(tr_str(
                                        lang,
                                        "小程序页面加载失败",
                                        "Failed to load Mini App",
                                    )),
                            )
                            .child(
                                div()
                                    .max_w(px(360.0))
                                    .text_size(px(12.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(err_msg),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("miniapp-sheet-reload-btn")
                                            .cursor_pointer()
                                            .px(px(16.0))
                                            .py(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(rgb(pal.accent))
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.reload_webview();
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "重新加载", "Reload")),
                                    )
                                    .when_some(error_switch_offline_id, |row, offline_aid| {
                                        row.child(
                                            div()
                                                .id("miniapp-sheet-error-switch-offline-btn")
                                                .cursor_pointer()
                                                .px(px(16.0))
                                                .py(px(7.0))
                                                .rounded(px(10.0))
                                                .bg(rgb(0x16A34A))
                                                .hover(|s| s.opacity(0.92))
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.pending_actions.push_back(
                                                            BotWebViewPendingAction::SwitchToOfflineFapp {
                                                                app_id: offline_aid.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(
                                                    lang,
                                                    "打开插件 (.fapp)",
                                                    "Open Plugin (.fapp)",
                                                )),
                                        )
                                    }),
                            ),
                    )
                })
                .when(self.write_access_prompt_open, |el| {
                    el.child(self.render_write_access_modal(&app_title, cx))
                })
                .when(!self.write_access_prompt_open, |el| {
                    el.when_some(self.custom_popup.clone(), |el, popup| {
                        el.child(self.render_custom_popup_modal(&popup, cx))
                    })
                })
                .into_any_element()
        };

        let footer_bot_username = self.bot_username.clone();
        let has_bottom_buttons = self.disclaimer_accepted
            && (self
                .ui_schema
                .main_button
                .as_ref()
                .is_some_and(|b| b.is_visible)
                || self
                    .ui_schema
                    .secondary_button
                    .as_ref()
                    .is_some_and(|b| b.is_visible));

        let is_embedded_side = self.presentation_mode == MiniAppPresentationMode::SidePanel;
        let is_embedded_float = self.presentation_mode == MiniAppPresentationMode::FloatingWindow;
        let is_embedded = is_embedded_side || is_embedded_float;
        let header_h = if is_embedded_float {
            28.0
        } else if is_embedded_side {
            36.0
        } else {
            50.0
        };
        let bot_sub_header = bot_sub.clone();
        let header_bot_username = self.bot_username.clone();

        let sheet = div()
            .id("bot-attach-webview-sheet")
            .when(is_full || is_embedded, |el| {
                el.flex_1().min_h(px(0.0)).w_full().h_full()
            })
            .when(!is_full && !is_embedded, |el| {
                el.w(px(500.0))
                    .h(px(680.0))
                    .rounded(px(16.0))
                    .shadow_lg()
                    .border_1()
                    .border_color(rgb(pal.border_fg))
            })
            .bg(rgb(pal.modal_bg))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.menu_open {
                        this.menu_open = false;
                        cx.notify();
                    }
                    if !is_embedded_float {
                        cx.stop_propagation();
                    }
                }),
            )
            // 1. Mini App Header (adapts cleanly for ModalSheet, SidePanel, and FloatingWindow)
            .child(
                div()
                    .w_full()
                    .h(px(header_h))
                    .px(px(if is_embedded { 10.0 } else { 12.0 }))
                    .bg(rgb(header_bg))
                    .border_b_1()
                    .border_color(rgb(pal.border_fg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(show_back, |row| {
                                let b_user = self.bot_username.clone();
                                let s_name = short_name.clone();
                                row.child(
                                    div()
                                        .id("miniapp-back-btn")
                                        .cursor_pointer()
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .rounded_full()
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if this.has_native_webview() {
                                                    this.dispatch_js_event(
                                                        "back_button_pressed",
                                                        "{}",
                                                    );
                                                } else {
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::SendAppAction {
                                                            bot_username: b_user.clone(),
                                                            short_name: s_name.clone(),
                                                            req: MiniAppActionRequest {
                                                                action_type: "back_button_click"
                                                                    .to_string(),
                                                                chat_id: chat_id_opt,
                                                                ..Default::default()
                                                            },
                                                        },
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon(IconName::BackArrow, 15.0, pal.icon_fg)),
                                )
                            })
                            .when(!is_embedded, |row| {
                                row.child(
                                    div()
                                        .id("miniapp-close-btn")
                                        .cursor_pointer()
                                        .w(px(30.0))
                                        .h(px(30.0))
                                        .rounded_full()
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                if (this.is_dirty || this.closing_confirmation)
                                                    && !this.confirm_close_open
                                                {
                                                    this.confirm_close_open = true;
                                                } else {
                                                    this.close();
                                                    this.pending_actions
                                                        .push_back(BotWebViewPendingAction::Close);
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon(IconName::Close, 16.0, pal.icon_fg)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .when(!is_embedded_float, |row| {
                                let is_hosted = self.hosted_url_mode;
                                row.child(
                                    div()
                                        .truncate()
                                        .text_size(px(if is_embedded_side { 13.0 } else { 14.5 }))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .child(app_title.clone()),
                                )
                                .when(!is_hosted, |r| {
                                    r.child(tg_icon(IconName::Verified, 12.5, pal.accent))
                                })
                                .when(is_hosted, |r| {
                                    r.child(tg_icon(
                                        IconName::CommunityGlobe,
                                        12.5,
                                        pal.text_secondary,
                                    ))
                                })
                            })
                            .when(self.fapp_offline_mode, |row| {
                                row.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(999.0))
                                        .bg(rgb(pal.composer_bg))
                                        .border_1()
                                        .border_color(rgb(0x22C55E))
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0x22C55E))
                                        .child(tr_str(lang, "插件 · .fapp", "Plugin · .fapp")),
                                )
                            })
                            .when(
                                !self.fapp_offline_mode
                                    && !(self.last_load_error.is_none()
                                        && (self.is_loading
                                            || (self.native_nav_in_flight
                                                && !self.native_initial_load_settled
                                                && !self.webmcp_page_ready))),
                                |row| {
                                    row.child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(999.0))
                                            .bg(rgb(pal.composer_bg))
                                            .border_1()
                                            .border_color(rgb(pal.border_fg))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(pal.text_secondary))
                                            .child(tr_str(lang, "小程序 · 在线", "Mini App · Online")),
                                    )
                                },
                            )
                            .when(
                                !self.fapp_offline_mode
                                    && self.last_load_error.is_none()
                                    && (self.is_loading
                                        || (self.native_nav_in_flight
                                            && !self.native_initial_load_settled
                                            && !self.webmcp_page_ready)),
                                |row| {
                                    row.child(
                                        div()
                                            .id("miniapp-header-loading-pill")
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(999.0))
                                            .bg(rgb(pal.composer_bg))
                                            .border_1()
                                            .border_color(rgb(pal.border_fg))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(pal.text_secondary))
                                            .child(tr_str(lang, "加载中…", "Loading…")),
                                    )
                                },
                            )
                            .when(is_embedded && !self.hosted_url_mode, |row| {
                                row.child(
                                    div()
                                        .id("miniapp-inline-bot-link")
                                        .cursor_pointer()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .hover(|s| s.text_color(rgb(pal.accent)))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.pending_actions.push_back(
                                                    BotWebViewPendingAction::OpenBotProfile(
                                                        header_bot_username.clone(),
                                                    ),
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(bot_sub_header),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .when(is_embedded, |row| {
                                row.child(
                                    div()
                                        .id("miniapp-reload-inline-btn")
                                        .cursor_pointer()
                                        .h(px(22.0))
                                        .px(px(6.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.icon_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.reload_webview();
                                                cx.notify();
                                            }),
                                        )
                                        .child("↻"),
                                )
                            })
                            .when(is_embedded_side, |row| {
                                row.child(
                                    div()
                                        .id("miniapp-float-in-chat-btn")
                                        .cursor_pointer()
                                        .h(px(22.0))
                                        .px(px(7.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.card_bg))
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .border_1()
                                        .border_color(rgb(pal.border_fg))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.pending_actions.push_back(
                                                    BotWebViewPendingAction::FloatInActiveChat,
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "悬浮窗", "Float")),
                                )
                            })
                            .when(show_settings, |row| {
                                let b_user = self.bot_username.clone();
                                let s_name = short_name.clone();
                                row.child(
                                    div()
                                        .id("miniapp-settings-btn")
                                        .cursor_pointer()
                                        .w(px(24.0))
                                        .h(px(24.0))
                                        .rounded_full()
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if this.has_native_webview() {
                                                    this.dispatch_js_event(
                                                        "settings_button_pressed",
                                                        "{}",
                                                    );
                                                } else {
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::SendAppAction {
                                                            bot_username: b_user.clone(),
                                                            short_name: s_name.clone(),
                                                            req: MiniAppActionRequest {
                                                                action_type:
                                                                    "settings_button_click"
                                                                        .to_string(),
                                                                chat_id: chat_id_opt,
                                                                ..Default::default()
                                                            },
                                                        },
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon(IconName::SettingsGear, 14.0, pal.icon_fg)),
                                )
                            })
                            .when(!is_embedded, |row| {
                                row.child(
                                    div()
                                        .id("miniapp-minimize-btn")
                                        .cursor_pointer()
                                        .w(px(28.0))
                                        .h(px(28.0))
                                        .rounded_full()
                                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(pal.icon_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.minimize();
                                                this.pending_actions
                                                    .push_back(BotWebViewPendingAction::Minimize);
                                                cx.notify();
                                            }),
                                        )
                                        .child("—"),
                                )
                            })
                            .child(
                                div()
                                    .id("miniapp-more-btn")
                                    .cursor_pointer()
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded_full()
                                    .hover(|s| s.bg(rgb(pal.hover_bg)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.menu_open = !this.menu_open;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::MoreVertical, 14.0, pal.icon_fg)),
                            ),
                    ),
            )
            // 1b. Non-spoofable Host Origin Chrome Bar for standalone `hostedUrl` third-party websites
            // (bound exclusively to native host navigation state / `BrowserHostFacts`).
            .when(self.hosted_url_mode, |el| {
                let auth_origin = self
                    .authoritative_hosted_origin()
                    .unwrap_or_else(|| self.url.clone());
                let is_https = auth_origin.starts_with("https://");
                let lock_color = if is_https { 0x22C55E } else { 0xF59E0B };
                let ext_url = self.authoritative_hosted_url();
                let attribution_text = self
                    .hosted_attribution
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        format!(
                            "{} ({})",
                            tr_str(
                                lang,
                                "第三方网站，与 Fabushi 无关联",
                                "Third-party website — not affiliated with Fabushi",
                            ),
                            auth_origin
                        )
                    });
                let attr_expanded = self.hosted_attribution_expanded;
                el.child(
                    div()
                        .id("miniapp-hosted-origin-bar")
                        .w_full()
                        .bg(rgb(pal.card_bg))
                        .border_b_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .h(px(28.0))
                                .px(px(8.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .overflow_hidden()
                                        .child(tg_icon(IconName::Lock, 11.5, lock_color))
                                        .child(
                                            div()
                                                .id("miniapp-hosted-origin-label")
                                                .truncate()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(pal.text_primary))
                                                .child(auth_origin),
                                        )
                                        .child(
                                            div()
                                                .id("miniapp-hosted-attribution-badge")
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .px(px(5.5))
                                                .py(px(1.0))
                                                .rounded(px(999.0))
                                                .bg(rgb(pal.composer_bg))
                                                .border_1()
                                                .border_color(rgb(pal.border_fg))
                                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(pal.text_secondary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.hosted_attribution_expanded =
                                                            !this.hosted_attribution_expanded;
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(
                                                    lang,
                                                    "第三方网站",
                                                    "Third-Party Web",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .id("miniapp-hosted-reload-btn")
                                                .cursor_pointer()
                                                .h(px(20.0))
                                                .px(px(5.0))
                                                .rounded(px(5.0))
                                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(11.0))
                                                .text_color(rgb(pal.icon_fg))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.reload_webview();
                                                        cx.notify();
                                                    }),
                                                )
                                                .child("↻"),
                                        )
                                        .child(
                                            div()
                                                .id("miniapp-hosted-open-external-btn")
                                                .cursor_pointer()
                                                .h(px(20.0))
                                                .px(px(5.5))
                                                .rounded(px(5.0))
                                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.5))
                                                .text_color(rgb(pal.text_secondary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if browser_policy::is_public_http_url(
                                                            &ext_url,
                                                        ) {
                                                            this.pending_actions.push_back(
                                                                BotWebViewPendingAction::OpenInBrowser {
                                                                    path: ext_url.clone(),
                                                                },
                                                            );
                                                            cx.notify();
                                                        }
                                                    }),
                                                )
                                                .child(tr_str(lang, "↗ 外部打开", "↗ Open")),
                                        )
                                        .child(
                                            div()
                                                .id("miniapp-hosted-report-btn")
                                                .cursor_pointer()
                                                .h(px(20.0))
                                                .px(px(5.5))
                                                .rounded(px(5.0))
                                                .hover(|s| s.bg(rgb(pal.hover_bg)))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.5))
                                                .text_color(rgb(pal.text_secondary))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.trigger_report_hosted_app();
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(tr_str(lang, "举报", "Report")),
                                        ),
                                ),
                        )
                        .when(attr_expanded, |bar| {
                            bar.child(
                                div()
                                    .id("miniapp-hosted-attribution-tooltip")
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .bg(rgb(pal.menu_bg))
                                    .border_t_1()
                                    .border_color(rgb(pal.border_fg))
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(attribution_text),
                            )
                        }),
                )
            })
            .when(self.control_mode != MiniAppControlMode::Idle, |el| {
                let is_user_takeover = self.control_mode == MiniAppControlMode::UserTakeover;
                let badge = match self.control_mode {
                    MiniAppControlMode::Idle => "就绪",
                    MiniAppControlMode::AiControlling => "🤖 AI 正在操控",
                    MiniAppControlMode::WaitingForTakeover => "⏳ AI 请求您接管",
                    MiniAppControlMode::UserTakeover => "✋ 您正在手动接管",
                };
                let detail = self
                    .active_webmcp_tool
                    .as_deref()
                    .map(|t| {
                        format!(
                            "工具: {}",
                            format_miniapp_tool_display_label(
                                t,
                                (!app_title.trim().is_empty()).then_some(app_title.as_str())
                            )
                        )
                    })
                    .unwrap_or_else(|| self.control_status_text.clone());
                let accent_color = if is_user_takeover {
                    0xF59E0B
                } else {
                    pal.accent
                };
                el.child(
                    div()
                        .id("miniapp-ai-control-banner")
                        .w_full()
                        .px(px(12.0))
                        .py(px(6.0))
                        .bg(rgb(pal.card_bg))
                        .border_b_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .min_w(px(0.0))
                                .flex_1()
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(rgb(accent_color))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(badge),
                                )
                                .when(!detail.trim().is_empty(), |row| {
                                    row.child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .overflow_hidden()
                                            .child(detail),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .when(!is_user_takeover, |row| {
                                    row.child(
                                        div()
                                            .id("miniapp-banner-pip-btn")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(pal.menu_bg))
                                            .hover(|s| s.bg(rgb(pal.hover_bg)))
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_primary))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.is_floating_pip = true;
                                                    this.pip_live_preview = true;
                                                    this.is_open = false;
                                                    this.focused_input = None;
                                                    this.set_native_webview_allow_focus(false);
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::SwitchToFloatingPip,
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "悬浮小窗", "Float PiP")),
                                    )
                                    .child(
                                        div()
                                            .id("miniapp-banner-takeover-btn")
                                            .cursor_pointer()
                                            .px(px(9.0))
                                            .py(px(3.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(pal.accent))
                                            .hover(|s| s.bg(rgb(pal.accent_hover)))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.control_mode =
                                                        MiniAppControlMode::UserTakeover;
                                                    this.control_status_text =
                                                        "手动接管中".to_string();
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::TakeoverMiniApp,
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(lang, "✋ 接管控制", "Take Over")),
                                    )
                                })
                                .when(is_user_takeover, |row| {
                                    row.child(
                                        div()
                                            .id("miniapp-banner-finish-takeover-btn")
                                            .cursor_pointer()
                                            .px(px(9.0))
                                            .py(px(3.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(0x16A34A))
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.control_mode =
                                                        MiniAppControlMode::AiControlling;
                                                    this.control_status_text =
                                                        "已交还控制权，等待 AI 继续".to_string();
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::FinishTakeoverAndResumeAi {
                                                            user_note: None,
                                                            state_snapshot: this
                                                                .last_webmcp_state_summary
                                                                .clone(),
                                                        },
                                                    );
                                                    cx.notify();
                                                }),
                                            )
                                            .child(tr_str(
                                                lang,
                                                "✅ 结束接管，AI 继续",
                                                "Done, Resume AI",
                                            )),
                                    )
                                }),
                        ),
                )
            })
            // 2. Overflow Menu (⋮)
            .when(self.menu_open, |el| {
                let b_user_profile = self.bot_username.clone();
                let b_user_rm = self.bot_username.clone();
                let s_name_rm = short_name.clone();
                let web_path = browser_target.clone();
                let switch_online_target = (self.fapp_offline_mode
                    && (!self.bot_username.trim().is_empty()
                        || self.online_fallback_url.is_some()))
                .then(|| {
                    let clean_bot = self.bot_username.trim().trim_start_matches('@');
                    let clean_short = short_name.trim();
                    let fallback_url = if !clean_bot.is_empty() && !clean_short.is_empty() {
                        None
                    } else {
                        self.online_fallback_url.clone()
                    };
                    (
                        self.bot_username.clone(),
                        short_name.clone(),
                        fallback_url,
                    )
                });
                let switch_offline_target = (!self.fapp_offline_mode)
                    .then(|| {
                        self.paired_fapp_app_id.as_ref().map(|aid| {
                            (
                                aid.clone(),
                                self.paired_fapp_version
                                    .clone()
                                    .unwrap_or_else(|| "1.0.0".to_string()),
                                self.paired_fapp_installed,
                            )
                        })
                    })
                    .flatten();
                el.child(
                    div()
                        .id("miniapp-overflow-menu")
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .bg(rgb(pal.menu_bg))
                        .border_b_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(overflow_menu_btn(
                            "miniapp-menu-reload",
                            tr_str(lang, "刷新页面", "Reload Page"),
                            pal.text_primary,
                            pal,
                            |this, _| {
                                this.menu_open = false;
                                this.reload_webview();
                            },
                            cx,
                        ))
                        .when_some(switch_online_target, |row, (b_un, s_nm, fallback)| {
                            row.child(overflow_menu_btn(
                                "miniapp-menu-switch-online",
                                tr_str(
                                    lang,
                                    "新标签打开在线小程序",
                                    "Open Online Mini App (New Tab)",
                                ),
                                pal.accent,
                                pal,
                                move |this, _| {
                                    this.menu_open = false;
                                    this.pending_actions.push_back(
                                        BotWebViewPendingAction::SwitchToOnlineMode {
                                            bot_username: b_un.clone(),
                                            short_name: s_nm.clone(),
                                            web_url: fallback.clone(),
                                        },
                                    );
                                },
                                cx,
                            ))
                        })
                        .when_some(switch_offline_target, |row, (aid, ver, is_inst)| {
                            let label = if is_inst {
                                tr_str(
                                    lang,
                                    "新标签打开插件 (.fapp)",
                                    "Open Plugin (.fapp) in New Tab",
                                )
                            } else {
                                tr_str(lang, "安装离线插件 (.fapp)", "Install Plugin (.fapp)")
                            };
                            row.child(overflow_menu_btn(
                                "miniapp-menu-switch-offline",
                                label,
                                0x22C55E,
                                pal,
                                move |this, _| {
                                    this.menu_open = false;
                                    if is_inst {
                                        this.pending_actions.push_back(
                                            BotWebViewPendingAction::SwitchToOfflineFapp {
                                                app_id: aid.clone(),
                                            },
                                        );
                                    } else {
                                        this.pending_actions.push_back(
                                            BotWebViewPendingAction::InstallAndSwitchOfflineFapp {
                                                app_id: aid.clone(),
                                                version: ver.clone(),
                                            },
                                        );
                                    }
                                },
                                cx,
                            ))
                        })
                        .when(!self.hosted_url_mode, |menu| {
                            menu.child(overflow_menu_btn(
                                "miniapp-menu-open-bot",
                                tr_str(lang, "查看机器人", "View Bot"),
                                pal.accent,
                                pal,
                                move |this, _| {
                                    this.menu_open = false;
                                    this.minimize();
                                    this.pending_actions.push_back(
                                        BotWebViewPendingAction::OpenBotProfile(
                                            b_user_profile.clone(),
                                        ),
                                    );
                                },
                                cx,
                            ))
                        })
                        .when(self.hosted_url_mode, |menu| {
                            menu.child(overflow_menu_btn(
                                "miniapp-menu-report-hosted",
                                tr_str(lang, "举报网站", "Report Website"),
                                pal.danger,
                                pal,
                                |this, _| {
                                    this.menu_open = false;
                                    this.trigger_report_hosted_app();
                                },
                                cx,
                            ))
                        })
                        .child(overflow_menu_btn(
                            "miniapp-menu-fullscreen",
                            if is_full {
                                tr_str(lang, "窗口模式", "Compact Sheet")
                            } else {
                                tr_str(lang, "全屏模式", "Fullscreen")
                            },
                            pal.text_primary,
                            pal,
                            |this, _| {
                                this.menu_open = false;
                                this.is_fullscreen = !this.is_fullscreen;
                            },
                            cx,
                        ))
                        .child(overflow_menu_btn(
                            "miniapp-menu-browser",
                            tr_str(lang, "浏览器打开", "Open in Browser"),
                            pal.text_primary,
                            pal,
                            move |this, _| {
                                this.menu_open = false;
                                this.pending_actions.push_back(
                                    BotWebViewPendingAction::OpenInBrowser {
                                        path: web_path.clone(),
                                    },
                                );
                            },
                            cx,
                        ))
                        .child(overflow_menu_btn(
                            "miniapp-menu-tos",
                            tr_str(lang, "服务条款", "Terms of Service"),
                            pal.text_primary,
                            pal,
                            |this, _| {
                                this.menu_open = false;
                                this.minimize();
                                this.pending_actions
                                    .push_back(BotWebViewPendingAction::OpenMiniAppTos);
                            },
                            cx,
                        ))
                        .when(!self.hosted_url_mode, |menu| {
                            let (rm_label, rm_color) = if self.fapp_offline_mode {
                                (
                                    tr_str(lang, "卸载离线应用", "Uninstall Offline App"),
                                    pal.danger,
                                )
                            } else {
                                (
                                    tr_str(lang, "移出常用", "Remove from My Apps"),
                                    pal.text_secondary,
                                )
                            };
                            menu.child(overflow_menu_btn(
                                "miniapp-menu-remove",
                                rm_label,
                                rm_color,
                                pal,
                                move |this, _| {
                                    this.menu_open = false;
                                    this.close();
                                    this.pending_actions.push_back(
                                        BotWebViewPendingAction::UninstallApp {
                                            bot_username: b_user_rm.clone(),
                                            short_name: s_name_rm.clone(),
                                        },
                                    );
                                },
                                cx,
                            ))
                        }),
                )
            })
            // 3. Closing Confirmation Banner
            .when(self.confirm_close_open, |el| {
                el.child(
                    div()
                        .id("miniapp-confirm-close-bar")
                        .w_full()
                        .px(px(14.0))
                        .py(px(8.0))
                        .bg(rgb(pal.card_bg))
                        .border_b_1()
                        .border_color(rgb(pal.danger))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(
                                    lang,
                                    "您确定要关闭此小程序吗？未保存的更改可能会丢失。",
                                    "Changes you made may not be saved. Close anyway?",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.input_bg))
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.confirm_close_open = false;
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "取消", "Stay")),
                                )
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.danger))
                                        .text_size(px(11.5))
                                        .text_color(rgb(0xFFFFFF))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.close();
                                                this.pending_actions
                                                    .push_back(BotWebViewPendingAction::Close);
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "关闭", "Close")),
                                ),
                        ),
                )
            })
            // 4. WebView Viewport (live WKWebView on macOS, GPUI fallback in offline tests) + overlays
            .child(main_viewport)
            // 5. Native Telegram MainButton & SecondaryButton Bar
            .when(has_bottom_buttons, |el| {
                let sec = self
                    .ui_schema
                    .secondary_button
                    .clone()
                    .filter(|b| b.is_visible);
                let main_b = self.ui_schema.main_button.clone().filter(|b| b.is_visible);
                let b_user_sec = self.bot_username.clone();
                let s_name_sec = short_name.clone();
                let b_user_main = self.bot_username.clone();
                let s_name_main = short_name.clone();
                el.child(
                    div()
                        .id("miniapp-bottom-bar")
                        .w_full()
                        .px(px(12.0))
                        .py(px(10.0))
                        .bg(rgb(pal.top_bar_bg))
                        .border_t_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when_some(sec, |row, sb| {
                            let bg_col = Self::parse_hex_color(sb.color.as_deref(), pal.card_bg);
                            let fg_col =
                                Self::parse_hex_color(sb.text_color.as_deref(), pal.text_primary);
                            let active = sb.is_active;
                            let label = if sb.is_progress_visible {
                                format!("⏳ {}", sb.text)
                            } else {
                                sb.text.clone()
                            };
                            row.child(
                                div()
                                    .id("miniapp-secondary-btn")
                                    .when(active, |d| d.cursor_pointer())
                                    .flex_1()
                                    .h(px(38.0))
                                    .rounded(px(9.0))
                                    .bg(rgb(bg_col))
                                    .border_1()
                                    .border_color(rgb(pal.border_fg))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(fg_col))
                                    .when(active, |d| {
                                        d.on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if this.has_native_webview() {
                                                    this.dispatch_js_event(
                                                        "secondary_button_pressed",
                                                        "{}",
                                                    );
                                                } else {
                                                    this.is_loading = true;
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::SendAppAction {
                                                            bot_username: b_user_sec.clone(),
                                                            short_name: s_name_sec.clone(),
                                                            req: MiniAppActionRequest::secondary_button_click(
                                                                chat_id_opt,
                                                            ),
                                                        },
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .child(label),
                            )
                        })
                        .when_some(main_b, |row, mb| {
                            let bg_col = Self::parse_hex_color(mb.color.as_deref(), pal.accent);
                            let fg_col =
                                Self::parse_hex_color(mb.text_color.as_deref(), 0xFFFFFF);
                            let sends_data = mb.sends_data;
                            let active = mb.is_active;
                            let label = if self.is_loading || mb.is_progress_visible {
                                format!("⏳ {}", mb.text)
                            } else {
                                mb.text.clone()
                            };
                            row.child(
                                div()
                                    .id("miniapp-main-btn")
                                    .when(active, |d| d.cursor_pointer())
                                    .flex_1()
                                    .h(px(38.0))
                                    .rounded(px(9.0))
                                    .bg(rgb(bg_col))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(fg_col))
                                    .when(active, |d| {
                                        d.on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if this.has_native_webview() {
                                                    this.dispatch_js_event(
                                                        "main_button_pressed",
                                                        "{}",
                                                    );
                                                } else {
                                                    this.is_loading = true;
                                                    let req = if sends_data {
                                                        let payload = serde_json::to_string(
                                                            &this.ui_schema.widgets,
                                                        )
                                                        .unwrap_or_else(|_| "{}".to_string());
                                                        MiniAppActionRequest::send_data(
                                                            payload,
                                                            chat_id_opt,
                                                        )
                                                    } else {
                                                        MiniAppActionRequest::main_button_click(
                                                            chat_id_opt,
                                                        )
                                                    };
                                                    this.pending_actions.push_back(
                                                        BotWebViewPendingAction::SendAppAction {
                                                            bot_username: b_user_main.clone(),
                                                            short_name: s_name_main.clone(),
                                                            req,
                                                        },
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .child(label),
                            )
                        }),
                )
            })
            .when_some(self.status_toast.clone(), |el, msg| {
                el.child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(6.0))
                        .bg(rgb(pal.tooltip_bg))
                        .text_size(px(11.5))
                        .text_color(rgb(pal.tooltip_fg))
                        .child(msg),
                )
            })
            // 6. Clean @bot_username Footer Bar (ModalSheet only; embedded modes show it in header)
            .when(!is_embedded && !self.hosted_url_mode, |el| {
                el.child(
                    div()
                        .id("miniapp-bot-footer")
                        .cursor_pointer()
                        .w_full()
                        .h(px(30.0))
                        .px(px(12.0))
                        .bg(rgb(pal.top_bar_bg))
                        .border_t_1()
                        .border_color(rgb(pal.border_fg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(rgb(pal.hover_bg)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.minimize();
                                this.pending_actions.push_back(
                                    BotWebViewPendingAction::OpenBotProfile(
                                        footer_bot_username.clone(),
                                    ),
                                );
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pal.text_secondary))
                                .child(bot_sub),
                        ),
                )
            });

        if is_embedded {
            return sheet.into_any_element();
        }

        div()
            .id("bot-attach-webview-backdrop")
            .w_full()
            .h_full()
            .bg(rgba(0x00000088))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if !this.is_dirty && !this.closing_confirmation {
                        this.minimize();
                        this.pending_actions
                            .push_back(BotWebViewPendingAction::Minimize);
                        cx.notify();
                    }
                }),
            )
            .child(sheet)
            .into_any_element()
    }
}
