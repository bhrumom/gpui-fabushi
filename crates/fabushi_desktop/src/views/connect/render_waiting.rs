//! GPUI rendering for active authorization waiting steps (Device Code copy box, browser OAuth
//! launcher, auto-expanded Paste Redirect URL drawer, and Command output stream) (`OC-F28`).

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

use super::modal::{ConnectInputField, ConnectModalEvent, ConnectProviderModal};

impl ConnectProviderModal {
    pub(super) fn render_waiting_step(
        &self,
        url: &str,
        user_code: Option<&str>,
        paste_supported: bool,
        pal: TdesktopThemePalette,
        lang: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let ob = pal.openbot_palette();
        let mut col = div()
            .id("connect-waiting-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.0));

        if let Some(code) = user_code {
            let code_copy = code.to_string();
            let verify_url = self
                .waiting_verification_uri
                .clone()
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| url.to_string());
            col = col.child(
                div()
                    .w_full()
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .child(tr_str(
                                lang,
                                "设备验证码（在浏览器页面输入此代码）",
                                "Device Code (enter this code in your browser)",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_size(px(22.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(ob.text_primary())
                                    .child(code.to_string()),
                            )
                            .child(
                                div()
                                    .id("connect-copy-device-code-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.accent))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                code_copy.clone(),
                                            ));
                                            this.status_banner = Some(
                                                tr_str(
                                                    &this.language_id,
                                                    "已复制设备验证码",
                                                    "Device code copied to clipboard",
                                                )
                                                .to_string(),
                                            );
                                            this.pending_event =
                                                Some(ConnectModalEvent::CopyText(code_copy.clone()));
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "复制验证码", "Copy code")),
                            ),
                    )
                    .when(!verify_url.is_empty(), |box_c| {
                        let open_u = verify_url.clone();
                        box_c.child(
                            div()
                                .id("connect-open-device-url-btn")
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.accent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&open_u);
                                        this.pending_event =
                                            Some(ConnectModalEvent::OpenExternalUrl(open_u.clone()));
                                        cx.notify();
                                    }),
                                )
                                .child(format!("↗ {verify_url}")),
                        )
                    }),
            );
        }

        if !url.is_empty() && user_code.is_none() {
            let open_url = url.to_string();
            let copy_url = url.to_string();
            col = col.child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(ob.text_primary())
                            .child(if !self.waiting_instructions.is_empty() {
                                self.waiting_instructions.clone()
                            } else {
                                tr_str(
                                    lang,
                                    "正在等待浏览器 OAuth 授权完成…",
                                    "Waiting for browser OAuth authorization…",
                                )
                                .to_string()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("connect-open-browser-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.accent))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let _ = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&open_url);
                                            this.pending_event =
                                                Some(ConnectModalEvent::OpenExternalUrl(open_url.clone()));
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "在浏览器中打开", "Open in browser")),
                            )
                            .child(
                                div()
                                    .id("connect-copy-oauth-url-btn")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_surface())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .text_size(px(12.0))
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_url.clone(),
                                            ));
                                            this.pending_event =
                                                Some(ConnectModalEvent::CopyText(copy_url.clone()));
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "复制授权链接", "Copy link")),
                            ),
                    ),
            );
        }

        if paste_supported {
            let expanded = self.paste_drawer_expanded || self.machine.should_auto_expand_paste();
            col = col.child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("connect-toggle-paste-drawer")
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.paste_drawer_expanded = !this.paste_drawer_expanded;
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(
                                        lang,
                                        "远程 / SSH 模式：粘贴回调重定向 URL",
                                        "Paste redirect URL (Remote / SSH fallback)",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_muted())
                                    .child(if expanded { "▾" } else { "▸" }),
                            ),
                    )
                    .when(expanded, |drawer| {
                        drawer
                            .child(self.render_text_box(
                                "connect-paste-redirect-input",
                                ConnectInputField::PasteRedirect,
                                &self.paste_redirect_draft,
                                "http://127.0.0.1:1455/auth/callback?code=...&state=...",
                                false,
                                false,
                                pal,
                                cx,
                            ))
                            .when_some(self.machine.paste_error(), |d, err| {
                                d.child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(6.0))
                                        .rounded(px(7.0))
                                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.14))
                                        .text_size(px(11.5))
                                        .text_color(rgb(pal.danger))
                                        .child(err.to_string()),
                                )
                            })
                            .child(
                                div()
                                    .id("connect-submit-paste-redirect-btn")
                                    .cursor_pointer()
                                    .px(px(12.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(pal.accent))
                                    .text_center()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.submit_pasted_redirect(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "提交回调完成登录", "Complete sign-in")),
                            )
                    }),
            );
        }

        if self.waiting_is_command || self.machine.command_status().is_some() {
            let mut stream = div()
                .id("connect-command-output-scroller")
                .w_full()
                .h(px(150.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(3.0));
            if self.command_output_lines.is_empty() {
                if let Some(st) = self.machine.command_status() {
                    stream = stream.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .child(st.to_string()),
                    );
                }
            } else {
                for line in &self.command_output_lines {
                    stream = stream.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .child(line.clone()),
                    );
                }
            }
            col = col
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(tr_str(lang, "命令认证实时输出 (stderr)", "Command output stream (stderr)")),
                )
                .child(stream);
        }

        let col = col.child(
            div()
                .id("connect-waiting-cancel-btn")
                .cursor_pointer()
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .text_center()
                .text_size(px(12.0))
                .text_color(ob.text_secondary())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.navigate_back(cx);
                    }),
                )
                .child(tr_str(lang, "取消授权", "Cancel authorization")),
        );
        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(col)
    }

}
