//! Rendering helpers for the Alipay QR login tab and Email OTP registration tab inside `AuthWizardView`.

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};

use super::auth_wizard_state::{AuthWizardEvent, AuthWizardTab, LoginInputField, LoginWizardStep};
use super::auth_wizard_view::{AuthWizardView, WizardInputFieldSpec};

impl AuthWizardView {
    /// Shared authentic scannable QR matrix renderer using `qrcode::QrCode` (`EcLevel::Q`).
    pub fn render_qr_matrix_card(
        payload: Option<&str>,
        is_loading: bool,
        badge_bg: u32,
        badge_glyph: &str,
        loading_label: &str,
        idle_label: &str,
    ) -> AnyElement {
        if let Some(url) = payload.filter(|s| !s.trim().is_empty()) {
            if let Ok(code) =
                qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::Q)
            {
                let n = code.width();
                let colors = code.into_colors();
                let module_px: f32 = if n <= 45 {
                    4.0
                } else if n <= 65 {
                    3.0
                } else {
                    2.5
                };
                let grid_px = (n as f32) * module_px;
                let quiet_px = 12.0_f32;
                let card_px = grid_px + quiet_px * 2.0;

                let mut matrix_layer = div()
                    .relative()
                    .w(px(grid_px))
                    .h(px(grid_px))
                    .bg(rgb(0xFFFFFF));

                for y in 0..n {
                    let mut x = 0;
                    while x < n {
                        if matches!(colors[y * n + x], qrcode::Color::Dark) {
                            let start_x = x;
                            while x < n && matches!(colors[y * n + x], qrcode::Color::Dark) {
                                x += 1;
                            }
                            let span_w = ((x - start_x) as f32) * module_px;
                            matrix_layer = matrix_layer.child(
                                div()
                                    .absolute()
                                    .left(px((start_x as f32) * module_px))
                                    .top(px((y as f32) * module_px))
                                    .w(px(span_w))
                                    .h(px(module_px))
                                    .bg(rgb(0x000000)),
                            );
                        } else {
                            x += 1;
                        }
                    }
                }

                // Compact center badge (~2.5% area, safely covered by EcLevel::Q 25% ECC)
                let badge_outer = 28.0_f32;
                let badge_offset = (grid_px - badge_outer) * 0.5;
                matrix_layer = matrix_layer.child(
                    div()
                        .absolute()
                        .left(px(badge_offset))
                        .top(px(badge_offset))
                        .w(px(badge_outer))
                        .h(px(badge_outer))
                        .rounded(px(6.0))
                        .bg(rgb(0xFFFFFF))
                        .p(px(2.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .h_full()
                                .rounded(px(4.0))
                                .bg(rgb(badge_bg))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(badge_glyph.to_string()),
                        ),
                );

                return div()
                    .w(px(card_px))
                    .h(px(card_px))
                    .rounded(px(14.0))
                    .bg(rgb(0xFFFFFF))
                    .border_1()
                    .border_color(hsla(0.0, 0.0, 0.0, 0.08))
                    .shadow(vec![BoxShadow {
                        color: hsla(0.0, 0.0, 0.0, 0.08),
                        offset: point(px(0.0), px(4.0)),
                        blur_radius: px(12.0),
                        spread_radius: px(0.0),
                    }])
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(matrix_layer)
                    .into_any_element();
            }
        }

        div()
            .w(px(200.0))
            .h(px(200.0))
            .rounded(px(14.0))
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(hsla(0.0, 0.0, 0.0, 0.08))
            .shadow(vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.08),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(12.0),
                spread_radius: px(0.0),
            }])
            .p(px(16.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .size(px(48.0))
                    .rounded(px(10.0))
                    .bg(rgb(badge_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(20.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(badge_glyph.to_string()),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(0x475569))
                    .child(if is_loading {
                        loading_label.to_string()
                    } else {
                        idle_label.to_string()
                    }),
            )
            .into_any_element()
    }

    /// Renders an authentic scannable Alipay QR matrix using `qrcode` crate (`EcLevel::Q`),
    /// or a loading/refresh placeholder card while awaiting backend QR payload generation.
    pub fn render_real_alipay_qr_matrix(
        payload: Option<&str>,
        is_loading: bool,
        zh: bool,
    ) -> AnyElement {
        Self::render_qr_matrix_card(
            payload,
            is_loading,
            0x1677FF,
            "支",
            if zh {
                "正在生成支付宝二维码..."
            } else {
                "Generating Alipay QR..."
            },
            if zh {
                "请点击下方刷新获取二维码"
            } else {
                "Click Refresh below to load QR"
            },
        )
    }

    pub(super) fn render_alipay_qr_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let status_text = if self.alipay_status_text.is_empty() {
            if zh {
                "请使用手机支付宝 App 扫码登录".to_string()
            } else {
                "Please scan with Alipay mobile app".to_string()
            }
        } else {
            self.alipay_status_text.clone()
        };
        let is_loading = self.alipay_is_loading;
        let qr_card = Self::render_real_alipay_qr_matrix(
            self.alipay_qr_payload.as_deref(),
            is_loading,
            zh,
        );

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "使用支付宝扫码登录", "Log in with Alipay QR")),
            )
            .child(qr_card)
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(if is_loading {
                        rgb(pal.accent)
                    } else {
                        rgb(pal.text_secondary)
                    })
                    .child(status_text),
            )
            .child(
                div()
                    .cursor_pointer()
                    .w_full()
                    .h(px(42.0))
                    .rounded(px(10.0))
                    .bg(rgb(0x1677FF))
                    .hover(|s| s.bg(rgb(0x0E5CD6)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open_alipay_web_auth(cx);
                        }),
                    )
                    .child(tg_icon(IconName::SendPlane, 13.0, 0xFFFFFF))
                    .child(tr_str(
                        lang,
                        "在浏览器打开支付宝授权",
                        "Open Alipay Authorization in Browser",
                    )),
            )
            .child(
                div()
                    .cursor_pointer()
                    .w_full()
                    .h(px(38.0))
                    .rounded(px(10.0))
                    .bg(pal.card_surface_rgba())
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(pal.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.start_alipay_flow(cx);
                        }),
                    )
                    .child(tg_icon(IconName::ClockSending, 13.0, pal.icon_fg))
                    .child(tr_str(lang, "刷新二维码", "Refresh QR Code")),
            )
            .into_any_element()
    }

    pub(super) fn render_email_register_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let is_loading = self.is_authenticating;
        let cooldown = self.email_code_cooldown;
        let is_sending = self.is_sending_email_code;

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "邮箱注册账号", "Register with Email")),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(self.render_wizard_input_field(
                        WizardInputFieldSpec {
                            field: LoginInputField::Email,
                            value: &self.email_input,
                            is_active: self.active_login_field == LoginInputField::Email,
                            is_password: false,
                            active_placeholder: tr_str(lang, "请输入邮箱地址", "Email"),
                            idle_placeholder: tr_str(lang, "邮箱地址", "Email"),
                            trailing_icon: None,
                            allow_clear: false,
                            flex_grow: true,
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .cursor_pointer()
                            .px(px(14.0))
                            .h(px(42.0))
                            .rounded(px(10.0))
                            .bg(if cooldown > 0 || is_sending {
                                rgb(pal.input_bg)
                            } else {
                                rgb(pal.accent)
                            })
                            .border_1()
                            .border_color(if cooldown > 0 || is_sending {
                                pal.separator_rgba()
                            } else {
                                rgb(pal.accent).into()
                            })
                            .hover(move |s| {
                                if cooldown == 0 && !is_sending {
                                    s.bg(rgb(pal.accent_hover))
                                } else {
                                    s
                                }
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if cooldown > 0 || is_sending {
                                rgb(pal.text_secondary)
                            } else {
                                rgb(pal.active_button_fg)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.send_email_code(cx);
                                }),
                            )
                            .child(if is_sending {
                                tr_str(lang, "发送中...", "Sending...").to_string()
                            } else if cooldown > 0 {
                                if zh {
                                    format!("重新获取 ({}s)", cooldown)
                                } else {
                                    format!("Resend ({}s)", cooldown)
                                }
                            } else {
                                tr_str(lang, "获取验证码", "Send Code").to_string()
                            }),
                    ),
            )
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::EmailCode,
                    value: &self.email_code_input,
                    is_active: self.active_login_field == LoginInputField::EmailCode,
                    is_password: false,
                    active_placeholder: tr_str(lang, "请输入6位验证码", "6-digit Code"),
                    idle_placeholder: tr_str(lang, "验证码", "Verification Code"),
                    trailing_icon: None,
                    allow_clear: false,
                    flex_grow: false,
                },
                cx,
            ))
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::Username,
                    value: &self.username_input,
                    is_active: self.active_login_field == LoginInputField::Username,
                    is_password: false,
                    active_placeholder: tr_str(lang, "请输入用户名", "Username"),
                    idle_placeholder: tr_str(lang, "用户名", "Username"),
                    trailing_icon: None,
                    allow_clear: false,
                    flex_grow: false,
                },
                cx,
            ))
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::Password,
                    value: &self.password_input,
                    is_active: self.active_login_field == LoginInputField::Password,
                    is_password: true,
                    active_placeholder: tr_str(lang, "请输入密码", "Password"),
                    idle_placeholder: tr_str(lang, "密码", "Password"),
                    trailing_icon: None,
                    allow_clear: false,
                    flex_grow: false,
                },
                cx,
            ))
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::FirstName,
                    value: &self.first_name_input,
                    is_active: self.active_login_field == LoginInputField::FirstName,
                    is_password: false,
                    active_placeholder: tr_str(
                        lang,
                        "请输入显示昵称（可选）",
                        "Display Name (optional)",
                    ),
                    idle_placeholder: tr_str(
                        lang,
                        "显示昵称（可选）",
                        "Display Name (optional)",
                    ),
                    trailing_icon: None,
                    allow_clear: false,
                    flex_grow: false,
                },
                cx,
            ))
            .child(
                div()
                    .cursor_pointer()
                    .w_full()
                    .h(px(42.0))
                    .rounded(px(10.0))
                    .bg(if is_loading {
                        rgb(pal.accent_hover)
                    } else {
                        rgb(pal.accent)
                    })
                    .hover(move |s| s.bg(rgb(pal.accent_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.active_button_fg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_email_register(cx);
                        }),
                    )
                    .child(if is_loading {
                        tr_str(lang, "正在注册并登录...", "Authenticating...")
                    } else {
                        tr_str(lang, "立即注册并登录", "Register & Sign In")
                    }),
            )
            .into_any_element()
    }

    pub(super) fn render_phone_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let country = self.country_code.clone();
        let phone = self.phone_number.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "输入您的手机号码", "Your Phone Number")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .children(["+86", "+1", "+44", "+81"].into_iter().map(|cc| {
                        let is_sel = country == cc;
                        let cc_str = cc.to_string();
                        div()
                            .cursor_pointer()
                            .px(px(11.0))
                            .py(px(5.0))
                            .rounded(px(999.0))
                            .bg(rgb(if is_sel { pal.accent } else { pal.input_bg }))
                            .border_1()
                            .border_color(if is_sel {
                                rgb(pal.accent).into()
                            } else {
                                pal.separator_rgba()
                            })
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if is_sel {
                                pal.active_button_fg
                            } else {
                                pal.text_primary
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.country_code = cc_str.clone();
                                    cx.notify();
                                }),
                            )
                            .child(cc)
                    })),
            )
            .child(
                div()
                    .w_full()
                    .h(px(42.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(rgb(pal.accent))
                    .px(px(14.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(format!(
                                "{} {}",
                                country,
                                if phone.is_empty() { "___ ____ ____" } else { &phone }
                            )),
                    )
                    .child(
                        div()
                            .cursor_pointer()
                            .p(px(2.0))
                            .rounded(px(4.0))
                            .hover(move |s| s.bg(rgb(pal.hover_bg)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.phone_number.clear();
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::Close, 11.0, pal.icon_fg)),
                    ),
            )
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(self.render_numeric_keypad(false, cx))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .cursor_pointer()
                            .px(px(14.0))
                            .h(px(42.0))
                            .rounded(px(10.0))
                            .bg(pal.card_surface_rgba())
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ime.clear_ime_state();
                                    this.login_error = None;
                                    this.login_step = LoginWizardStep::Start;
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::BackArrow, 13.0, pal.icon_fg))
                            .child(tr_str(lang, "返回", "Back")),
                    )
                    .child(
                        div()
                            .cursor_pointer()
                            .flex_1()
                            .h(px(42.0))
                            .rounded(px(10.0))
                            .bg(if self.is_sending_phone_code {
                                rgb(pal.accent_hover)
                            } else {
                                rgb(pal.accent)
                            })
                            .hover(move |s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ime.clear_ime_state();
                                    this.send_phone_code(cx);
                                }),
                            )
                            .child(if self.is_sending_phone_code {
                                tr_str(lang, "正在发送验证码...", "Sending code...")
                            } else {
                                tr_str(lang, "下一步 (获取验证码) →", "NEXT (Send Code) →")
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_qr_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let status_text = if self.qr_pair_status_text.is_empty() {
            tr_str(
                lang,
                "请在已登录设备的「设置 → 活跃设备」中扫码或粘贴配对码",
                "Approve in Settings → Active Sessions on a signed-in device",
            )
            .to_string()
        } else {
            self.qr_pair_status_text.clone()
        };
        let copy_payload = self
            .qr_pair_url
            .clone()
            .or_else(|| self.qr_pair_token.clone());

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "扫描二维码配对登录", "Log in by Device QR Code")),
            )
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(Self::render_qr_matrix_card(
                self.qr_pair_url.as_deref(),
                self.qr_pair_is_loading,
                pal.accent,
                "TG",
                if zh {
                    "正在生成设备配对二维码..."
                } else {
                    "Generating Device QR..."
                },
                if zh {
                    "点击下方刷新配对二维码"
                } else {
                    "Click Refresh to load QR"
                },
            ))
            .child(
                div()
                    .w_full()
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .flex()
                    .justify_center()
                    .child(status_text),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(copy_payload, |el, payload| {
                        el.child(
                            div()
                                .id("qr-pair-copy-token-btn")
                                .cursor_pointer()
                                .flex_1()
                                .h(px(36.0))
                                .rounded(px(9.0))
                                .bg(pal.card_surface_rgba())
                                .border_1()
                                .border_color(pal.separator_rgba())
                                .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(5.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            payload.clone(),
                                        ));
                                        cx.emit(AuthWizardEvent::Toast {
                                            message: this.loc(
                                                "已复制设备配对链接，可在已登录设备的活跃设备中粘贴授权",
                                                "Copied pairing URI — paste in Settings → Active Sessions to approve",
                                            ),
                                            duration_ms: 2400,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon(IconName::Copy, 12.0, pal.accent))
                                .child(tr_str(lang, "复制配对码", "Copy Pairing Code")),
                        )
                    })
                    .child(
                        div()
                            .id("qr-pair-refresh-btn")
                            .cursor_pointer()
                            .px(px(12.0))
                            .h(px(36.0))
                            .rounded(px(9.0))
                            .bg(rgb(pal.accent))
                            .hover(move |s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.start_device_qr_pair_flow(cx);
                                }),
                            )
                            .child(tr_str(lang, "刷新", "Refresh")),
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
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(rgb(pal.text_secondary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.qr_pair_poll_generation =
                                        this.qr_pair_poll_generation.wrapping_add(1);
                                    this.ime.clear_ime_state();
                                    this.login_error = None;
                                    this.login_step = LoginWizardStep::Start;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "← 返回登录", "← Back")),
                    )
                    .child(
                        div()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(rgb(pal.accent))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.qr_pair_poll_generation =
                                        this.qr_pair_poll_generation.wrapping_add(1);
                                    this.ime.clear_ime_state();
                                    this.login_error = None;
                                    this.login_step = LoginWizardStep::Phone;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "改用手机号登录", "Log in by phone")),
                    ),
            )
            .child(
                div()
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(rgb(0x1677FF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.qr_pair_poll_generation =
                                this.qr_pair_poll_generation.wrapping_add(1);
                            this.ime.clear_ime_state();
                            this.login_step = LoginWizardStep::Start;
                            this.switch_auth_tab(AuthWizardTab::AlipayQr, cx);
                        }),
                    )
                    .child(tr_str(lang, "切换至支付宝扫码登录", "Switch to Alipay QR Login")),
            )
            .into_any_element()
    }

    pub(super) fn render_code_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let country = self.country_code.clone();
        let phone = self.phone_number.clone();
        let code = self.verification_code.clone();
        let cooldown = self.phone_code_cooldown;

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(if zh {
                        format!("验证码已发送至 {} {}", country, phone)
                    } else {
                        format!("Code sent to {} {}", country, phone)
                    }),
            )
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(
                div()
                    .cursor_pointer()
                    .w_full()
                    .h(px(44.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(rgb(pal.accent))
                    .px(px(14.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if !this.verification_code.trim().is_empty() {
                                this.submit_phone_verify(cx);
                            } else {
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(if code.is_empty() { "• • • • •".to_string() } else { code }),
                    )
                    .child(
                        div()
                            .cursor_pointer()
                            .p(px(2.0))
                            .rounded(px(4.0))
                            .hover(move |s| s.bg(rgb(pal.hover_bg)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.verification_code.clear();
                                    cx.notify();
                                }),
                            )
                            .child(tg_icon(IconName::Close, 11.0, pal.icon_fg)),
                    ),
            )
            .child(self.render_numeric_keypad(true, cx))
            .child(
                div()
                    .cursor_pointer()
                    .w_full()
                    .h(px(44.0))
                    .rounded(px(10.0))
                    .bg(if self.is_authenticating {
                        rgb(pal.accent_hover)
                    } else {
                        rgb(pal.accent)
                    })
                    .hover(move |s| s.bg(rgb(pal.accent_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.active_button_fg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_phone_verify(cx);
                        }),
                    )
                    .child(if self.is_authenticating {
                        tr_str(lang, "正在验证...", "Verifying...")
                    } else {
                        tr_str(lang, "验证并登录", "Verify & Sign In")
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(rgb(pal.text_secondary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ime.clear_ime_state();
                                    this.login_error = None;
                                    this.login_step = LoginWizardStep::Phone;
                                    cx.notify();
                                }),
                            )
                            .child(tr_str(lang, "← 修改手机号", "← Change Phone Number")),
                    )
                    .child(
                        div()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(if cooldown > 0 {
                                rgb(pal.text_secondary)
                            } else {
                                rgb(pal.accent)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if this.phone_code_cooldown == 0 && !this.is_sending_phone_code {
                                        this.send_phone_code(cx);
                                    }
                                }),
                            )
                            .child(if cooldown > 0 {
                                if zh {
                                    format!("{}秒后可重发", cooldown)
                                } else {
                                    format!("Resend in {}s", cooldown)
                                }
                            } else {
                                tr_str(lang, "重新发送验证码", "Resend Code").to_string()
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_two_factor_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let hint_opt = self
            .two_factor_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "两步验证云密码", "Two-Step Verification")),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(
                        lang,
                        "您的账号已开启两步验证，请输入云密码继续登录",
                        "Your account is protected with an additional cloud password.",
                    )),
            )
            .when_some(hint_opt, |el, hint| {
                el.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.10))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.24))
                        .text_size(px(12.0))
                        .text_color(rgb(pal.accent))
                        .child(if zh {
                            format!("密码提示：{}", hint)
                        } else {
                            format!("Password hint: {}", hint)
                        }),
                )
            })
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(
                div()
                    .cursor_text()
                    .w_full()
                    .h(px(42.0))
                    .rounded(px(10.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(rgb(pal.accent))
                    .px(px(14.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.focus_handle.focus(window);
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                        }),
                    )
                    .child(crate::components::ui::render_unified_single_line_input(
                        &self.two_factor_password_input,
                        self.ime.ime_preedit.as_deref(),
                        tr_str(lang, "请输入两步验证密码", "Cloud Password"),
                        true,
                        true,
                        false,
                        14.0,
                        crate::components::ui::ImeAnchorKey::AuthWizard,
                        &pal,
                    ))
                    .child(tg_icon(IconName::Lock, 13.0, pal.icon_fg)),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .cursor_pointer()
                            .px(px(14.0))
                            .h(px(42.0))
                            .rounded(px(10.0))
                            .bg(pal.card_surface_rgba())
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.cancel_two_factor_step(cx);
                                }),
                            )
                            .child(tg_icon(IconName::BackArrow, 13.0, pal.icon_fg))
                            .child(tr_str(lang, "返回", "Back")),
                    )
                    .child(
                        div()
                            .id("auth-2fa-submit-btn")
                            .cursor_pointer()
                            .flex_1()
                            .h(px(42.0))
                            .rounded(px(10.0))
                            .bg(if self.is_authenticating {
                                rgb(pal.accent_hover)
                            } else {
                                rgb(pal.accent)
                            })
                            .hover(move |s| s.bg(rgb(pal.accent_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.submit_two_factor_password(cx);
                                }),
                            )
                            .child(if self.is_authenticating {
                                tr_str(lang, "正在验证密码...", "Verifying...")
                            } else {
                                tr_str(lang, "验证并登录", "Unlock & Sign In")
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_numeric_keypad(&self, for_code: bool, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(6.0))
            .children(["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "⌫"].into_iter().map(
                |digit| {
                    let d_str = digit.to_string();
                    div()
                        .cursor_pointer()
                        .w(px(58.0))
                        .h(px(34.0))
                        .rounded(px(9.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(pal.separator_rgba())
                        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if for_code {
                                    if d_str == "⌫" {
                                        this.verification_code.pop();
                                    } else if this.verification_code.len() < 6 {
                                        this.verification_code.push_str(&d_str);
                                        if this.verification_code.len() >= 6 {
                                            this.submit_phone_verify(cx);
                                        }
                                    }
                                } else if d_str == "⌫" {
                                    this.phone_number.pop();
                                } else {
                                    this.phone_number.push_str(&d_str);
                                }
                                cx.notify();
                            }),
                        )
                        .child(digit)
                },
            ))
    }
}
