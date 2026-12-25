//! GPUI `Render` implementation for [`ConnectProviderModal`] (`OC-F28`):
//! - Backdrop scrim guarded by `ConnectMachine::authorizing()`
//! - Standardized `opencode_core::DialogSize` dimensions
//! - Popular / All search catalog + 5-method picker (`oauth|key|external|command|env`)
//! - Dynamic conditional `FormFields` (`when` predicates)
//! - Device Code copy box + browser OAuth launcher + auto-expanded Paste Redirect URL drawer
//! - Command output stream scroller
//! - Multi-Account Manager (switch/activate, rename, confirm-revoke with fallback, `+ Add`)
//! - Well-Known URL (`/.well-known/opencode`) & `magpie://import` / `auth.json` import

use gpui::prelude::FluentBuilder;
use gpui::*;
use opencode_core::ConnectState;

use crate::components::ui::notify_caret_activity;
use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;
use crate::views::app_shell::modal_container::{macos_modal_backdrop_rgba, macos_modal_card};

use super::catalog::ConnectModalTab;
use super::modal::{ConnectInputField, ConnectProviderModal};

impl ConnectProviderModal {
    pub(super) fn render_text_box(
        &self,
        id: impl Into<ElementId>,
        field: ConnectInputField,
        value: &str,
        placeholder: &str,
        is_secret: bool,
        multiline: bool,
        pal: TdesktopThemePalette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ob = pal.openbot_palette();
        let focused = self.active_input == field;
        let display_val = if is_secret && !value.is_empty() {
            "•".repeat(value.chars().count().min(32))
        } else {
            value.to_string()
        };
        let is_empty = display_val.is_empty();
        let field_click = field.clone();
        let mut box_div = div()
            .id(id)
            .cursor_text()
            .w_full()
            .px(px(10.0))
            .py(px(if multiline { 8.0 } else { 7.0 }))
            .rounded(px(8.0))
            .bg(ob.bg_control())
            .border_1()
            .border_color(if focused {
                ob.accent()
            } else {
                ob.border_strong_hairline()
            })
            .text_size(px(12.5))
            .text_color(if is_empty {
                ob.text_muted()
            } else {
                ob.text_primary()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    notify_caret_activity();
                    this.ensure_ime_controller(cx);
                    this.active_input = field_click.clone();
                    cx.notify();
                }),
            );
        if multiline {
            box_div = box_div.min_h(px(76.0)).max_h(px(136.0)).overflow_y_scroll();
        } else {
            box_div = box_div.min_h(px(34.0)).flex().items_center();
        }
        box_div.child(if is_empty {
            placeholder.to_string()
        } else if focused {
            format!("{display_val}|")
        } else {
            display_val
        })
    }

    fn render_header(&self, pal: TdesktopThemePalette, lang: &str, cx: &mut Context<Self>) -> Div {
        let ob = pal.openbot_palette();
        let show_back = self.active_tab == ConnectModalTab::Providers
            && !matches!(
                self.machine.state(),
                ConnectState::Choosing | ConnectState::Loading
            );
        let acct_count = self.accounts.credentials.len();
        let tab_btn = |id: &'static str, tab: ConnectModalTab, label: String, active: bool| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .bg(if active { ob.bg_control_active() } else { rgba(0x00000000) })
                .text_size(px(12.0))
                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(if active { ob.text_primary() } else { ob.text_secondary() })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.active_tab = tab;
                        this.error_banner = None;
                        cx.notify();
                    }),
                )
                .child(label)
        };

        div()
            .w_full()
            .px(px(18.0))
            .py(px(14.0))
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when(show_back, |row| {
                                row.child(
                                    div()
                                        .id("connect-modal-back-btn")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(ob.bg_control())
                                        .text_size(px(12.0))
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.navigate_back(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "← 返回", "← Back")),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(
                                        lang,
                                        "连接 Fabushi 与 AI 服务商",
                                        "Connect Fabushi & AI Providers",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("connect-modal-close-btn")
                            .cursor_pointer()
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.0))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.request_close(cx);
                                }),
                            )
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(tab_btn(
                                "connect-tab-providers",
                                ConnectModalTab::Providers,
                                tr_str(lang, "服务商目录", "Providers").to_string(),
                                self.active_tab == ConnectModalTab::Providers,
                            ))
                            .child(tab_btn(
                                "connect-tab-accounts",
                                ConnectModalTab::Accounts,
                                if lang.starts_with("zh") {
                                    format!("多账号管理 ({acct_count})")
                                } else {
                                    format!("Accounts ({acct_count})")
                                },
                                self.active_tab == ConnectModalTab::Accounts,
                            ))
                            .child(tab_btn(
                                "connect-tab-import",
                                ConnectModalTab::Import,
                                tr_str(lang, "组织发现 & 导入", "Well-Known & Import").to_string(),
                                self.active_tab == ConnectModalTab::Import,
                            )),
                    )
                    .when(self.machine.authorizing(), |row| {
                        row.child(
                            div()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.16))
                                .text_size(px(11.0))
                                .text_color(rgb(pal.accent))
                                .child(tr_str(lang, "授权进行中", "Authorizing…")),
                        )
                    }),
            )
    }


    fn render_providers_body(&self, pal: TdesktopThemePalette, lang: &str, cx: &mut Context<Self>) -> Div {
        let ob = pal.openbot_palette();
        match self.machine.state().clone() {
            ConnectState::Loading => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(ob.text_muted())
                .child(tr_str(lang, "正在加载服务商目录…", "Loading providers…")),
            ConnectState::Choosing => self.render_catalog_choosing(pal, lang, cx),
            ConnectState::Form {
                provider_id,
                method_id,
            } => self.render_dynamic_form(&provider_id, &method_id, pal, lang, cx),
            ConnectState::Starting { .. } | ConnectState::Refreshing { .. } => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "正在发起认证请求…", "Starting authentication…")),
                ),
            ConnectState::Entering { prompt_label, .. } => div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(prompt_label),
                )
                .child(self.render_text_box(
                    "connect-manual-entry-input",
                    ConnectInputField::ManualEntry,
                    &self.manual_input_draft,
                    "sk-... / fb_sk_... / public",
                    true,
                    false,
                    pal,
                    cx,
                ))
                .child(
                    div()
                        .id("connect-manual-entry-submit")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.submit_manual_input(cx);
                            }),
                        )
                        .child(tr_str(lang, "保存并连接", "Save & Connect")),
                ),
            ConnectState::Waiting {
                url,
                user_code,
                paste_supported,
                ..
            } => self.render_waiting_step(&url, user_code.as_deref(), paste_supported, pal, lang, cx),
            ConnectState::Connected {
                provider_id,
                credential_id,
            } => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0x10B981))
                        .child(tr_str(lang, "✓ 连接成功", "✓ Connected")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .child(format!("{provider_id} · {credential_id}")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("connect-done-add-another-btn")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .text_size(px(12.5))
                                .text_color(ob.text_primary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.navigate_back(cx);
                                    }),
                                )
                                .child(tr_str(lang, "+ 添加更多账号", "+ Add another")),
                        )
                        .child(
                            div()
                                .id("connect-done-close-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.request_close(cx);
                                    }),
                                )
                                .child(tr_str(lang, "完成", "Done")),
                        ),
                ),
            ConnectState::Failed {
                message, retryable, ..
            } => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.danger))
                        .child(tr_str(lang, "连接失败", "Connection failed")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .child(message),
                )
                .when(retryable, |c| {
                    c.child(
                        div()
                            .id("connect-failed-retry-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.navigate_back(cx);
                                }),
                            )
                            .child(tr_str(lang, "返回重试", "Try again")),
                    )
                }),
        }
    }
}

impl Render for ConnectProviderModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_ime_controller(cx);
        let pal = self.palette;
        let lang = self.language_id.clone();
        let (width_px, height_px) = self.dialog_dimensions();

        let body = match self.active_tab {
            ConnectModalTab::Providers => self.render_providers_body(pal, &lang, cx),
            ConnectModalTab::Accounts => self.render_accounts_tab(pal, &lang, cx),
            ConnectModalTab::Import => self.render_import_tab(pal, &lang, cx),
        };

        div()
            .id("connect-provider-modal-backdrop")
            .size_full()
            .absolute()
            .top_0()
            .left_0()
            .bg(macos_modal_backdrop_rgba(pal))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.handle_backdrop_click(cx);
                }),
            )
            .child(
                macos_modal_card("connect-provider-modal-card", pal)
                    .w(px(width_px))
                    .h(px(height_px))
                    .max_w_full()
                    .max_h_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(self.render_header(pal, &lang, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .p(px(16.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .when_some(self.error_banner.clone(), |c, err| {
                                c.child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(8.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.danger))
                                        .child(err),
                                )
                            })
                            .when_some(self.status_banner.clone(), |c, msg| {
                                c.child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(8.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(0x10B981, 0.14))
                                        .text_size(px(12.0))
                                        .text_color(rgb(0x10B981))
                                        .child(msg),
                                )
                            })
                            .child(body),
                    ),
            )
    }
}
