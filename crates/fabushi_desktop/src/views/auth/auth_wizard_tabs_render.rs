//! Rendering helpers for the two-column floating login modal:
//! - Left column QR scan panel (`AlipayQr` & `DeviceQr` pairing via real `qrcode::QrCode` matrix)
//! - Right column `PhoneOtp` (SMS code) and `EmailRegister` tabs
//! - Focused `TwoFactorPassword` cloud password step

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::drawer::inspector_panels::{segmented_active_bg, segmented_pill_shadow};

use crate::platform::mac::webauthn_mac::probe_os_local_auth_capability;
use super::auth_wizard_state::{
    AuthWizardEvent, AuthWizardTab, LoginInputField, LoginQrMode, PasskeyCeremonyPhase,
};
use super::auth_wizard_view::{AuthWizardView, WizardInputFieldSpec};
use super::local_passkey_store::{list_local_credentials_for_server, PasskeyProtectionMode};

const PHONE_COUNTRY_CODES: [(&str, &str, &str); 7] = [
    ("+86", "中国", "CN"),
    ("+1", "美国", "US"),
    ("+44", "英国", "UK"),
    ("+81", "日本", "JP"),
    ("+852", "香港", "HK"),
    ("+886", "台湾", "TW"),
    ("+65", "新加坡", "SG"),
];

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
                    3.6
                } else if n <= 57 {
                    3.0
                } else if n <= 69 {
                    2.4
                } else {
                    (168.0 / (n.max(1) as f32)).clamp(1.8, 2.2)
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
                        .rounded(px(7.0))
                        .bg(rgb(0xFFFFFF))
                        .p(px(2.5))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .h_full()
                                .rounded(px(4.5))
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
                        color: hsla(0.0, 0.0, 0.0, 0.07),
                        offset: point(px(0.0), px(4.0)),
                        blur_radius: px(14.0),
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
            .w(px(184.0))
            .h(px(184.0))
            .rounded(px(14.0))
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(hsla(0.0, 0.0, 0.0, 0.08))
            .shadow(vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.07),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(14.0),
                spread_radius: px(0.0),
            }])
            .p(px(16.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(42.0))
                    .rounded(px(11.0))
                    .bg(rgb(badge_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(badge_glyph.to_string()),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(0x64748B))
                    .text_center()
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
                "正在生成二维码..."
            } else {
                "Generating QR..."
            },
            if zh {
                "点击刷新获取二维码"
            } else {
                "Click to load QR"
            },
        )
    }

    fn is_qr_status_expired_or_failed(status: &str) -> bool {
        status.contains("失效")
            || status.contains("过期")
            || status.contains("失败")
            || status.contains("未完成")
            || status.contains("取消")
            || status.contains("无法")
            || status.contains("expired")
            || status.contains("Failed")
            || status.contains("failed")
            || status.contains("cancelled")
            || status.contains("canceled")
    }

    pub(super) fn render_qr_left_column(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let qr_mode = self.effective_qr_mode();
        let is_alipay = qr_mode == LoginQrMode::AlipayQr;
        let is_dark = pal.mode.is_dark();

        let pill_bg = self.modal_pill_bg();
        let pill_hover = self.modal_pill_hover_bg();

        let is_loading = if is_alipay {
            self.alipay_is_loading
        } else {
            self.qr_pair_is_loading
        };
        let has_payload = if is_alipay {
            self.alipay_qr_payload
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        } else {
            self.qr_pair_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        };
        let raw_status = if is_alipay {
            self.alipay_status_text.as_str()
        } else {
            self.qr_pair_status_text.as_str()
        };
        let is_expired_or_failed = !is_loading && Self::is_qr_status_expired_or_failed(raw_status);

        let helper_text = if !raw_status.is_empty() {
            raw_status.to_string()
        } else if is_alipay {
            tr_str(
                lang,
                "打开「支付宝」扫一扫快速登录",
                "Scan with Alipay app to sign in",
            )
            .to_string()
        } else {
            tr_str(
                lang,
                "打开已登录的 Fabushi 扫一扫",
                "Scan in signed-in Fabushi app",
            )
            .to_string()
        };

        let qr_card = if is_alipay {
            Self::render_real_alipay_qr_matrix(
                self.alipay_qr_payload.as_deref(),
                self.alipay_is_loading,
                zh,
            )
        } else {
            Self::render_qr_matrix_card(
                self.qr_pair_url.as_deref(),
                self.qr_pair_is_loading,
                pal.accent,
                "F",
                tr_str(lang, "正在生成配对码...", "Generating QR..."),
                tr_str(lang, "点击刷新配对码", "Click to load QR"),
            )
        };

        let copy_payload = if !is_alipay {
            self.qr_pair_url
                .clone()
                .or_else(|| self.qr_pair_token.clone())
        } else {
            None
        };

        let mode_btn = |id_str: &'static str,
                        active: bool,
                        target_tab: AuthWizardTab,
                        label: &'static str,
                        cx: &mut Context<Self>| {
            div()
                .id(id_str)
                .cursor_pointer()
                .flex_1()
                .h_full()
                .rounded(px(999.0))
                .when(active, |el| {
                    el.bg(segmented_active_bg(pal))
                        .shadow(segmented_pill_shadow(pal))
                })
                .when(!active, |el| {
                    el.hover(move |s| {
                        s.bg(TdesktopThemePalette::rgba_with_alpha(
                            if is_dark { 0xFFFFFF } else { 0x000000 },
                            0.04,
                        ))
                    })
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if active {
                    rgb(pal.text_primary)
                } else {
                    rgb(pal.text_secondary)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.switch_auth_tab(target_tab, cx);
                    }),
                )
                .child(label)
        };

        let pill_btn = |id_str: &'static str, icon: IconName, label: &'static str| {
            div()
                .id(id_str)
                .cursor_pointer()
                .h(px(28.0))
                .px(px(12.0))
                .rounded(px(999.0))
                .bg(pill_bg)
                .border_1()
                .border_color(pal.separator_rgba())
                .hover(move |s| s.bg(pill_hover))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(4.5))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(pal.text_secondary))
                .child(tg_icon(icon, 11.5, pal.icon_fg))
                .child(label)
        };

        div()
            .w(px(244.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(tr_str(lang, "扫码登录", "Scan to Sign In")),
            )
            .child(
                div()
                    .mt(px(10.0))
                    .w(px(184.0))
                    .h(px(28.0))
                    .rounded(px(999.0))
                    .bg(pill_bg)
                    .border_1()
                    .border_color(pal.separator_rgba())
                    .p(px(2.5))
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(mode_btn(
                        "auth-qr-mode-alipay",
                        is_alipay,
                        AuthWizardTab::AlipayQr,
                        tr_str(lang, "支付宝扫码", "Alipay QR"),
                        cx,
                    ))
                    .child(mode_btn(
                        "auth-qr-mode-device",
                        !is_alipay,
                        AuthWizardTab::QrPairing,
                        tr_str(lang, "设备扫码", "Device QR"),
                        cx,
                    )),
            )
            .child(
                div()
                    .id("auth-qr-card-wrap")
                    .relative()
                    .mt(px(14.0))
                    .when(!has_payload || is_expired_or_failed, |el| {
                        el.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if is_alipay {
                                    this.start_alipay_flow(cx);
                                } else {
                                    this.start_device_qr_pair_flow(cx);
                                }
                            }),
                        )
                    })
                    .child(qr_card)
                    .when(is_expired_or_failed && has_payload, |el| {
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(14.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.90))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .size(px(36.0))
                                        .rounded_full()
                                        .bg(rgb(pal.accent))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(tg_icon(
                                            IconName::ClockSending,
                                            16.0,
                                            pal.active_button_fg,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0x1C1C1C))
                                        .child(tr_str(lang, "点击刷新二维码", "Click to Refresh")),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .mt(px(12.0))
                    .px(px(6.0))
                    .text_size(px(11.5))
                    .text_center()
                    .text_color(if is_expired_or_failed {
                        rgb(pal.danger)
                    } else if is_loading {
                        rgb(pal.accent)
                    } else {
                        rgb(pal.text_secondary)
                    })
                    .child(helper_text),
            )
            .child(
                div()
                    .mt(px(10.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .when(is_alipay, |el| {
                        el.child(
                            pill_btn(
                                "auth-alipay-web-btn",
                                IconName::SendPlane,
                                tr_str(lang, "网页授权登录", "Browser Auth"),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.open_alipay_web_auth(cx);
                                }),
                            ),
                        )
                        .child(
                            pill_btn(
                                "auth-alipay-refresh-btn",
                                IconName::ClockSending,
                                tr_str(lang, "刷新", "Refresh"),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.start_alipay_flow(cx);
                                }),
                            ),
                        )
                    })
                    .when(!is_alipay, |el| {
                        el.when_some(copy_payload, |inner, payload| {
                            inner.child(
                                pill_btn(
                                    "qr-pair-copy-token-btn",
                                    IconName::Copy,
                                    tr_str(lang, "复制配对码", "Copy Code"),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            payload.clone(),
                                        ));
                                        cx.emit(AuthWizardEvent::Toast {
                                            message: this.loc(
                                                "已复制配对码，请在已登录的 Fabushi 设置中粘贴授权",
                                                "Copied pairing code — paste in Fabushi Settings to approve",
                                            ),
                                            duration_ms: 2400,
                                        });
                                        cx.notify();
                                    }),
                                ),
                            )
                        })
                        .child(
                            pill_btn(
                                "qr-pair-refresh-btn",
                                IconName::ClockSending,
                                tr_str(lang, "刷新二维码", "Refresh"),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.start_device_qr_pair_flow(cx);
                                }),
                            ),
                        )
                    }),
            )
    }

    pub(super) fn render_phone_otp_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let is_loading = self.is_authenticating;
        let is_sending = self.is_sending_phone_code;
        let cooldown = self.phone_code_cooldown;
        let phone_active =
            !self.editing_server_url && self.active_login_field == LoginInputField::PhoneNumber;
        let code_active =
            !self.editing_server_url && self.active_login_field == LoginInputField::PhoneCode;
        let phone_preedit = if phone_active {
            self.ime.ime_preedit.as_deref()
        } else {
            None
        };
        let code_preedit = if code_active {
            self.ime.ime_preedit.as_deref()
        } else {
            None
        };
        let form_ready =
            !self.phone_number.trim().is_empty() && self.verification_code.trim().len() >= 4;
        let cta_bg = self.modal_cta_bg(form_ready, is_loading);
        let country_picker_open = self.country_picker_open;
        let current_cc = self.country_code.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                // Country selector + Phone input pill (matches reference screenshot)
                div()
                    .w_full()
                    .h(px(44.0))
                    .rounded(px(10.0))
                    .bg(self.modal_input_bg(phone_active))
                    .border_1()
                    .border_color(self.modal_input_border(phone_active))
                    .px(px(12.0))
                    .cursor_text()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.ime.clear_ime_state();
                            this.active_field_selected_all = false;
                            this.editing_server_url = false;
                            this.country_picker_open = false;
                            this.active_login_field = LoginInputField::PhoneNumber;
                            this.auth_wizard_tab = AuthWizardTab::PhoneOtp;
                            this.right_form_tab = AuthWizardTab::PhoneOtp;
                            this.focus_handle.focus(window);
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("auth-country-code-btn")
                            .cursor_pointer()
                            .h(px(28.0))
                            .px(px(6.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(pal.row_hover_rgba()))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.country_picker_open = !this.country_picker_open;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(current_cc.clone())
                            .child(tg_icon(IconName::ChevronDown, 10.0, pal.icon_fg)),
                    )
                    .child(
                        div()
                            .w(px(1.0))
                            .h(px(18.0))
                            .bg(pal.separator_rgba())
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(crate::components::ui::render_unified_single_line_input(
                                &self.phone_number,
                                phone_preedit,
                                tr_str(lang, "请输入手机号", "Phone number"),
                                phone_active,
                                false,
                                phone_active && self.active_field_selected_all,
                                13.5,
                                crate::components::ui::ImeAnchorKey::AuthWizard,
                                &pal,
                            )),
                    )
                    .when(!self.phone_number.is_empty(), |el| {
                        el.child(
                            div()
                                .cursor_pointer()
                                .p(px(3.0))
                                .rounded(px(5.0))
                                .hover(move |s| s.bg(pal.row_hover_rgba()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.phone_number.clear();
                                        this.active_field_selected_all = false;
                                        this.ime.clear_ime_state();
                                        this.active_login_field = LoginInputField::PhoneNumber;
                                        this.focus_handle.focus(window);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon(IconName::Close, 10.5, pal.icon_fg)),
                        )
                    }),
            )
            .when(country_picker_open, |el| {
                let pill_bg = self.modal_pill_bg();
                let pill_hover = self.modal_pill_hover_bg();
                let card_bg = self.modal_card_bg();
                el.child(
                    div()
                        .w_full()
                        .p(px(6.0))
                        .rounded(px(10.0))
                        .bg(pill_bg)
                        .border_1()
                        .border_color(pal.separator_rgba())
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(PHONE_COUNTRY_CODES.into_iter().map(|(cc, zh_name, en_name)| {
                            let is_sel = current_cc == cc;
                            let cc_owned = cc.to_string();
                            let label = if zh {
                                format!("{} {}", cc, zh_name)
                            } else {
                                format!("{} {}", cc, en_name)
                            };
                            div()
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .bg(if is_sel {
                                    rgb(pal.accent)
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(card_bg, 0.92)
                                })
                                .when(!is_sel, |d| d.hover(move |s| s.bg(pill_hover)))
                                .text_size(px(11.5))
                                .font_weight(if is_sel {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if is_sel {
                                    pal.active_button_fg
                                } else {
                                    pal.text_primary
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.country_code = cc_owned.clone();
                                        this.country_picker_open = false;
                                        this.active_login_field = LoginInputField::PhoneNumber;
                                        this.focus_handle.focus(window);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                )
                                .child(label)
                        })),
                )
            })
            .child(
                // Verification code + inline "获取验证码" pill (matches reference screenshot)
                div()
                    .w_full()
                    .h(px(44.0))
                    .rounded(px(10.0))
                    .bg(self.modal_input_bg(code_active))
                    .border_1()
                    .border_color(self.modal_input_border(code_active))
                    .px(px(14.0))
                    .cursor_text()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.ime.clear_ime_state();
                            this.active_field_selected_all = false;
                            this.editing_server_url = false;
                            this.country_picker_open = false;
                            this.active_login_field = LoginInputField::PhoneCode;
                            this.auth_wizard_tab = AuthWizardTab::PhoneOtp;
                            this.right_form_tab = AuthWizardTab::PhoneOtp;
                            this.focus_handle.focus(window);
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(crate::components::ui::render_unified_single_line_input(
                                &self.verification_code,
                                code_preedit,
                                tr_str(lang, "请输入验证码", "Verification code"),
                                code_active,
                                false,
                                code_active && self.active_field_selected_all,
                                13.5,
                                crate::components::ui::ImeAnchorKey::AuthWizard,
                                &pal,
                            )),
                    )
                    .child(
                        div()
                            .id("auth-phone-send-code-btn")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .when(cooldown == 0 && !is_sending, |el| {
                                el.hover(move |s| s.bg(pal.row_hover_rgba()))
                            })
                            .flex_shrink_0()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if cooldown > 0 || is_sending {
                                rgb(pal.text_secondary)
                            } else {
                                rgb(pal.accent)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.send_phone_code(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_sending {
                                tr_str(lang, "发送中...", "Sending...").to_string()
                            } else if cooldown > 0 {
                                if zh {
                                    format!("{}s 后重发", cooldown)
                                } else {
                                    format!("Resend ({}s)", cooldown)
                                }
                            } else {
                                tr_str(lang, "获取验证码", "Get Code").to_string()
                            }),
                    ),
            )
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(
                div()
                    .id("auth-phone-submit-btn")
                    .mt(px(4.0))
                    .cursor_pointer()
                    .w_full()
                    .h(px(44.0))
                    .rounded(px(10.0))
                    .bg(cta_bg)
                    .hover(move |s| s.bg(rgb(pal.accent_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.active_button_fg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_phone_verify(cx);
                        }),
                    )
                    .child(if is_loading {
                        tr_str(lang, "正在验证登录...", "Signing in...")
                    } else {
                        tr_str(lang, "登录 / 注册", "Sign In")
                    }),
            )
            .into_any_element()
    }

    pub(super) fn render_email_register_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let is_loading = self.is_authenticating;
        let cooldown = self.email_code_cooldown;
        let is_sending = self.is_sending_email_code;
        let email_active =
            !self.editing_server_url && self.active_login_field == LoginInputField::Email;
        let email_preedit = if email_active {
            self.ime.ime_preedit.as_deref()
        } else {
            None
        };
        let form_ready = !self.email_input.trim().is_empty()
            && self.email_code_input.trim().len() >= 4
            && !self.username_input.trim().is_empty()
            && !self.password_input.is_empty();
        let cta_bg = self.modal_cta_bg(form_ready, is_loading);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(9.0))
            .child(
                // Email input pill with inline "获取验证码" action
                div()
                    .w_full()
                    .h(px(40.0))
                    .rounded(px(10.0))
                    .bg(self.modal_input_bg(email_active))
                    .border_1()
                    .border_color(self.modal_input_border(email_active))
                    .px(px(13.0))
                    .cursor_text()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.ime.clear_ime_state();
                            this.active_field_selected_all = false;
                            this.editing_server_url = false;
                            this.country_picker_open = false;
                            this.active_login_field = LoginInputField::Email;
                            this.auth_wizard_tab = AuthWizardTab::EmailRegister;
                            this.right_form_tab = AuthWizardTab::EmailRegister;
                            this.focus_handle.focus(window);
                            crate::components::ui::notify_caret_activity();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(crate::components::ui::render_unified_single_line_input(
                                &self.email_input,
                                email_preedit,
                                tr_str(lang, "请输入邮箱地址", "Email address"),
                                email_active,
                                false,
                                email_active && self.active_field_selected_all,
                                13.0,
                                crate::components::ui::ImeAnchorKey::AuthWizard,
                                &pal,
                            )),
                    )
                    .child(
                        div()
                            .id("auth-email-send-code-btn")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(3.5))
                            .rounded(px(6.0))
                            .when(cooldown == 0 && !is_sending, |el| {
                                el.hover(move |s| s.bg(pal.row_hover_rgba()))
                            })
                            .flex_shrink_0()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if cooldown > 0 || is_sending {
                                rgb(pal.text_secondary)
                            } else {
                                rgb(pal.accent)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.send_email_code(cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(if is_sending {
                                tr_str(lang, "发送中...", "Sending...").to_string()
                            } else if cooldown > 0 {
                                format!("{}s", cooldown)
                            } else {
                                tr_str(lang, "获取验证码", "Send Code").to_string()
                            }),
                    ),
            )
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::EmailCode,
                    value: &self.email_code_input,
                    is_active: !self.editing_server_url
                        && self.active_login_field == LoginInputField::EmailCode,
                    is_password: false,
                    active_placeholder: tr_str(lang, "请输入 6 位邮箱验证码", "6-digit code"),
                    idle_placeholder: tr_str(lang, "邮箱验证码", "Verification code"),
                    allow_clear: true,
                    allow_password_toggle: false,
                    flex_grow: false,
                    height_px: 40.0,
                },
                cx,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(self.render_wizard_input_field(
                        WizardInputFieldSpec {
                            field: LoginInputField::Username,
                            value: &self.username_input,
                            is_active: !self.editing_server_url
                                && self.active_login_field == LoginInputField::Username,
                            is_password: false,
                            active_placeholder: tr_str(lang, "用户名", "Username"),
                            idle_placeholder: tr_str(lang, "用户名", "Username"),
                            allow_clear: false,
                            allow_password_toggle: false,
                            flex_grow: true,
                            height_px: 40.0,
                        },
                        cx,
                    ))
                    .child(self.render_wizard_input_field(
                        WizardInputFieldSpec {
                            field: LoginInputField::FirstName,
                            value: &self.first_name_input,
                            is_active: !self.editing_server_url
                                && self.active_login_field == LoginInputField::FirstName,
                            is_password: false,
                            active_placeholder: tr_str(lang, "昵称（可选）", "Name (optional)"),
                            idle_placeholder: tr_str(lang, "昵称（可选）", "Name (optional)"),
                            allow_clear: false,
                            allow_password_toggle: false,
                            flex_grow: true,
                            height_px: 40.0,
                        },
                        cx,
                    )),
            )
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::Password,
                    value: &self.password_input,
                    is_active: !self.editing_server_url
                        && self.active_login_field == LoginInputField::Password,
                    is_password: !self.show_password_plaintext,
                    active_placeholder: tr_str(lang, "设置登录密码", "Create password"),
                    idle_placeholder: tr_str(lang, "登录密码", "Password"),
                    allow_clear: false,
                    allow_password_toggle: true,
                    flex_grow: false,
                    height_px: 40.0,
                },
                cx,
            ))
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(
                div()
                    .id("auth-email-register-submit-btn")
                    .mt(px(2.0))
                    .cursor_pointer()
                    .w_full()
                    .h(px(44.0))
                    .rounded(px(10.0))
                    .bg(cta_bg)
                    .hover(move |s| s.bg(rgb(pal.accent_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.active_button_fg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.submit_email_register(cx);
                        }),
                    )
                    .child(if is_loading {
                        tr_str(lang, "正在注册并登录...", "Creating account...")
                    } else {
                        tr_str(lang, "注册并登录", "Register & Sign In")
                    }),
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
        let is_focused = !self.editing_server_url;
        let is_ready = !self.two_factor_password_input.is_empty();
        let cta_bg = self.modal_cta_bg(is_ready, self.is_authenticating);
        let pill_bg = self.modal_pill_bg();
        let pill_hover = self.modal_pill_hover_bg();

        div()
            .w_full()
            .px(px(44.0))
            .pt(px(34.0))
            .pb(px(36.0))
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w(px(396.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        div()
                            .size(px(54.0))
                            .rounded(px(16.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.24))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(IconName::Lock, 24.0, pal.accent)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(lang, "两步验证云密码", "Two-Step Verification")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_center()
                                    .text_color(rgb(pal.text_secondary))
                                    .child(tr_str(
                                        lang,
                                        "您的 Fabushi 账号已开启两步验证，请输入云密码继续",
                                        "Your Fabushi account is protected with a cloud password.",
                                    )),
                            ),
                    )
                    .when_some(hint_opt, |el, hint| {
                        el.child(
                            div()
                                .w_full()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(9.0))
                                .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.10))
                                .border_1()
                                .border_color(TdesktopThemePalette::rgba_with_alpha(
                                    pal.accent, 0.22,
                                ))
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
                            .h(px(44.0))
                            .rounded(px(10.0))
                            .bg(self.modal_input_bg(is_focused))
                            .border_1()
                            .border_color(self.modal_input_border(is_focused))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.editing_server_url = false;
                                    this.active_field_selected_all = false;
                                    this.focus_handle.focus(window);
                                    crate::components::ui::notify_caret_activity();
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(crate::components::ui::render_unified_single_line_input(
                                        &self.two_factor_password_input,
                                        self.ime.ime_preedit.as_deref(),
                                        tr_str(lang, "请输入两步验证密码", "Cloud Password"),
                                        is_focused,
                                        !self.show_two_factor_plaintext,
                                        is_focused && self.active_field_selected_all,
                                        13.5,
                                        crate::components::ui::ImeAnchorKey::AuthWizard,
                                        &pal,
                                    )),
                            )
                            .child(
                                div()
                                    .id("auth-2fa-visibility-toggle")
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .hover(move |s| s.bg(pal.row_hover_rgba()))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.show_two_factor_plaintext =
                                                !this.show_two_factor_plaintext;
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    )
                                    .child(if self.show_two_factor_plaintext {
                                        tr_str(lang, "隐藏", "Hide")
                                    } else {
                                        tr_str(lang, "显示", "Show")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(4.0))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .id("auth-2fa-back-btn")
                                    .cursor_pointer()
                                    .px(px(16.0))
                                    .h(px(44.0))
                                    .rounded(px(10.0))
                                    .bg(pill_bg)
                                    .border_1()
                                    .border_color(pal.separator_rgba())
                                    .hover(move |s| s.bg(pill_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(5.0))
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.cancel_two_factor_step(cx);
                                        }),
                                    )
                                    .child(tg_icon(IconName::BackArrow, 13.0, pal.icon_fg))
                                    .child(tr_str(lang, "返回登录", "Back")),
                            )
                            .child(
                                div()
                                    .id("auth-2fa-submit-btn")
                                    .cursor_pointer()
                                    .flex_1()
                                    .h(px(44.0))
                                    .rounded(px(10.0))
                                    .bg(cta_bg)
                                    .hover(move |s| s.bg(rgb(pal.accent_hover)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(14.5))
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
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_passkey_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let zh = self.is_chinese_locale;
        let pill_bg = self.modal_pill_bg();
        let pill_hover = self.modal_pill_hover_bg();
        let server_url = self.client.config.server_url.clone();
        let server_host = server_url
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_string();
        let os_cap = probe_os_local_auth_capability();
        let creds = list_local_credentials_for_server(&self.app_root_dir, &server_url);
        let selected_cred = self
            .passkey_selected_credential_id
            .as_deref()
            .and_then(|cid| creds.iter().find(|c| c.credential_id == cid))
            .or_else(|| creds.first())
            .cloned();

        let is_focused = !self.editing_server_url;
        let stale_cid = self.passkey_stale_credential_id.clone();

        let body: AnyElement = if creds.is_empty() {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .w_full()
                        .p(px(16.0))
                        .rounded(px(12.0))
                        .bg(pill_bg)
                        .border_1()
                        .border_color(pal.separator_rgba())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(
                                    lang,
                                    "本机尚未为此服务器创建通行密钥",
                                    "No passkey found on this device for this server",
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(tr_str(
                                    lang,
                                    "通行密钥由本机生成的 P-256 密钥对组成（私钥仅存本机，受触控 ID / 系统密码或 PIN 保护），按以下步骤设置：",
                                    "Passkeys use a device-bound P-256 keypair protected by Touch ID / OS password or a Passkey PIN. How to set up:",
                                )),
                        )
                        .child(
                            div()
                                .pt(px(2.0))
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_primary))
                                .child(tr_str(
                                    lang,
                                    "1. 先使用账号密码、手机验证码或扫码登录 Fabushi",
                                    "1. Sign in with password, SMS OTP, or QR code first",
                                ))
                                .child(tr_str(
                                    lang,
                                    "2. 打开「设置 → 隐私与安全 → 通行密钥」",
                                    "2. Open Settings → Privacy & Security → Passkeys",
                                ))
                                .child(tr_str(
                                    lang,
                                    "3. 点击「创建新通行密钥」，设置名称并完成一次本机验证即可",
                                    "3. Click Create Passkey, name it, and complete one local verification",
                                )),
                        ),
                )
                .child(
                    div()
                        .id("auth-passkey-empty-back-btn")
                        .cursor_pointer()
                        .w_full()
                        .h(px(42.0))
                        .rounded(px(10.0))
                        .bg(rgb(pal.accent))
                        .hover(move |s| s.bg(rgb(pal.accent_hover)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.cancel_passkey_step(cx);
                            }),
                        )
                        .child(tg_icon(IconName::BackArrow, 13.0, pal.active_button_fg))
                        .child(tr_str(lang, "返回其他登录方式", "Back to Sign-In Options")),
                )
                .into_any_element()
        } else {
            let sel_id = selected_cred
                .as_ref()
                .map(|c| c.credential_id.clone())
                .unwrap_or_default();
            let sel_mode = selected_cred
                .as_ref()
                .map(|c| c.protection_mode())
                .unwrap_or(PasskeyProtectionMode::LegacyUnprotected);
            let sel_account = selected_cred
                .as_ref()
                .map(|c| {
                    if !c.username.trim().is_empty() {
                        format!("@{}", c.username.trim())
                    } else if c.user_id > 0 {
                        format!("UID #{}", c.user_id)
                    } else {
                        "Fabushi".to_string()
                    }
                })
                .unwrap_or_else(|| "Fabushi".to_string());

            let needs_os_auth = match sel_mode {
                PasskeyProtectionMode::OsDeviceAuth | PasskeyProtectionMode::OsAndPin => true,
                PasskeyProtectionMode::LegacyUnprotected => os_cap.is_available(),
                PasskeyProtectionMode::PasskeyPin => false,
            };
            let needs_pin = match sel_mode {
                PasskeyProtectionMode::PasskeyPin | PasskeyProtectionMode::OsAndPin => true,
                PasskeyProtectionMode::LegacyUnprotected => !os_cap.is_available(),
                PasskeyProtectionMode::OsDeviceAuth => false,
            };

            let pin_ready = !needs_pin || !self.passkey_pin_input.is_empty();
            let os_ready = !needs_os_auth || os_cap.is_available();
            let can_submit = !self.is_authenticating && pin_ready && os_ready;
            let cta_bg = self.modal_cta_bg(can_submit, self.is_authenticating);

            let cta_label = match self.passkey_ceremony_phase {
                PasskeyCeremonyPhase::AwaitingOsVerification => tr_str(
                    lang,
                    "等待系统身份验证...",
                    "Waiting for OS verification...",
                ),
                PasskeyCeremonyPhase::SigningAndVerifying => {
                    tr_str(lang, "正在验证通行密钥...", "Verifying passkey...")
                }
                PasskeyCeremonyPhase::Ready => {
                    if needs_os_auth && needs_pin {
                        tr_str(lang, "验证系统身份与 PIN 登录", "Verify OS + PIN & Sign In")
                    } else if needs_os_auth {
                        tr_str(lang, "验证身份并登录", "Verify Identity & Sign In")
                    } else if sel_mode.is_legacy() {
                        tr_str(lang, "设置 PIN 升级并登录", "Set PIN, Upgrade & Sign In")
                    } else {
                        tr_str(lang, "验证 PIN 并登录", "Verify PIN & Sign In")
                    }
                }
            };

            let verify_hint = if self.passkey_ceremony_phase
                == PasskeyCeremonyPhase::AwaitingOsVerification
            {
                if zh {
                    format!(
                        "请在弹出的系统窗口中完成 {}，通过后才会登录 {}。",
                        os_cap.label_localized(true),
                        sel_account
                    )
                } else {
                    format!(
                        "Complete {} in the system prompt to sign in to {}.",
                        os_cap.label_localized(false),
                        sel_account
                    )
                }
            } else if needs_os_auth && !os_cap.is_available() {
                tr_str(
                    lang,
                    "当前系统无法调用生物识别/系统密码，无法解锁该系统保护密钥。",
                    "Native OS verification is unavailable on this platform for this key.",
                )
                .to_string()
            } else if needs_os_auth && needs_pin {
                if zh {
                    format!(
                        "输入通行密钥 PIN 后点击登录，系统还会弹出 {} 进行双重身份确认。",
                        os_cap.label_localized(true)
                    )
                } else {
                    format!(
                        "Enter your Passkey PIN, then confirm with {} to sign in.",
                        os_cap.label_localized(false)
                    )
                }
            } else if needs_os_auth {
                if sel_mode.is_legacy() {
                    if zh {
                        format!(
                            "点击下方按钮后将弹出 {}，验证通过后登录 {} 并自动升级为钥匙串加密保护。",
                            os_cap.label_localized(true),
                            sel_account
                        )
                    } else {
                        format!(
                            "Clicking below triggers {} to verify and sign in to {}, upgrading this key to Keychain encryption.",
                            os_cap.label_localized(false),
                            sel_account
                        )
                    }
                } else if zh {
                    format!(
                        "点击下方按钮后将弹出 {}，验证通过后才会登录 {}。",
                        os_cap.label_localized(true),
                        sel_account
                    )
                } else {
                    format!(
                        "Clicking below prompts {} before signing into {}.",
                        os_cap.label_localized(false),
                        sel_account
                    )
                }
            } else if sel_mode.is_legacy() {
                tr_str(
                    lang,
                    "此旧版通行密钥尚未加密保护。请输入 4 位以上 PIN 完成本机加密升级后登录。",
                    "This legacy passkey is unencrypted. Enter a 4+ character PIN to encrypt it and sign in.",
                )
                .to_string()
            } else {
                tr_str(
                    lang,
                    "请输入创建该通行密钥时设置的验证 PIN，通过后才会完成登录。",
                    "Enter the Passkey PIN set for this key to verify and sign in.",
                )
                .to_string()
            };

            let cards = creds.iter().enumerate().map(|(idx, c)| {
                let is_sel = c.credential_id == sel_id;
                let cid_click = c.credential_id.clone();
                let acct = if !c.username.trim().is_empty() {
                    format!("@{}", c.username.trim())
                } else if c.user_id > 0 {
                    format!("UID #{}", c.user_id)
                } else {
                    tr_str(lang, "已绑定账号", "Bound Account").to_string()
                };
                let mode = c.protection_mode();
                let badge = mode.badge_localized(zh);
                let badge_color = if mode.is_legacy() {
                    0xD97706
                } else {
                    pal.accent
                };
                div()
                    .id(("auth-passkey-card", idx))
                    .cursor_pointer()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(if is_sel {
                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.11)
                    } else {
                        pill_bg
                    })
                    .border_1()
                    .border_color(if is_sel {
                        TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.65)
                    } else {
                        pal.separator_rgba()
                    })
                    .hover(move |s| {
                        if is_sel {
                            s
                        } else {
                            s.bg(pill_hover)
                        }
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.select_passkey_credential(cid_click.clone(), cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(tg_icon(
                                        IconName::Verified,
                                        13.0,
                                        if is_sel { pal.accent } else { pal.icon_fg },
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(pal.text_primary))
                                            .child(c.device_name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(acct),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                badge_color,
                                                0.14,
                                            ))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(badge_color))
                                            .child(badge),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .size(px(18.0))
                            .rounded_full()
                            .border_1()
                            .border_color(if is_sel {
                                rgb(pal.accent)
                            } else {
                                pal.separator_rgba()
                            })
                            .bg(if is_sel {
                                rgb(pal.accent)
                            } else {
                                rgba(0x0000_0000)
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(is_sel, |el| {
                                el.child(tg_icon(
                                    IconName::SelectCheck,
                                    11.0,
                                    pal.active_button_fg,
                                ))
                            }),
                    )
            });

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(cards),
                )
                .child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(9.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.08))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.20))
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(verify_hint),
                )
                .when(needs_pin, |el| {
                    let placeholder = if sel_mode.is_legacy() {
                        tr_str(lang, "设置 4 位以上通行密钥 PIN", "Set 4+ char Passkey PIN")
                    } else {
                        tr_str(lang, "请输入通行密钥 PIN", "Enter Passkey PIN")
                    };
                    el.child(
                        div()
                            .cursor_text()
                            .w_full()
                            .h(px(42.0))
                            .rounded(px(10.0))
                            .bg(self.modal_input_bg(is_focused))
                            .border_1()
                            .border_color(self.modal_input_border(is_focused))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.editing_server_url = false;
                                    this.active_field_selected_all = false;
                                    this.focus_handle.focus(window);
                                    crate::components::ui::notify_caret_activity();
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(crate::components::ui::render_unified_single_line_input(
                                        &self.passkey_pin_input,
                                        self.ime.ime_preedit.as_deref(),
                                        placeholder,
                                        is_focused,
                                        !self.show_passkey_pin_plaintext,
                                        is_focused && self.active_field_selected_all,
                                        13.0,
                                        crate::components::ui::ImeAnchorKey::AuthWizard,
                                        &pal,
                                    )),
                            )
                            .child(
                                div()
                                    .id("auth-passkey-pin-visibility")
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .hover(move |s| s.bg(pal.row_hover_rgba()))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(pal.text_secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.show_passkey_pin_plaintext =
                                                !this.show_passkey_pin_plaintext;
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    )
                                    .child(if self.show_passkey_pin_plaintext {
                                        tr_str(lang, "隐藏", "Hide")
                                    } else {
                                        tr_str(lang, "显示", "Show")
                                    }),
                            ),
                    )
                })
                .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
                .when_some(stale_cid, |el, cid_rm| {
                    el.child(
                        div()
                            .id("auth-passkey-remove-stale")
                            .cursor_pointer()
                            .w_full()
                            .h(px(34.0))
                            .rounded(px(8.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.30))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.remove_stale_local_passkey(cid_rm.clone(), cx);
                                }),
                            )
                            .child(tr_str(
                                lang,
                                "移除本机失效的通行密钥",
                                "Remove Stale Local Passkey",
                            )),
                    )
                })
                .child(
                    div()
                        .mt(px(4.0))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .id("auth-passkey-back-btn")
                                .cursor_pointer()
                                .px(px(16.0))
                                .h(px(44.0))
                                .rounded(px(10.0))
                                .bg(pill_bg)
                                .border_1()
                                .border_color(pal.separator_rgba())
                                .hover(move |s| s.bg(pill_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(5.0))
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(pal.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.cancel_passkey_step(cx);
                                    }),
                                )
                                .child(tg_icon(IconName::BackArrow, 13.0, pal.icon_fg))
                                .child(tr_str(lang, "返回登录", "Back")),
                        )
                        .child(
                            div()
                                .id("auth-passkey-submit-btn")
                                .cursor_pointer()
                                .flex_1()
                                .h(px(44.0))
                                .rounded(px(10.0))
                                .bg(cta_bg)
                                .hover(move |s| s.bg(rgb(pal.accent_hover)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.0))
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.submit_passkey_login(cx);
                                    }),
                                )
                                .child(tg_icon(IconName::Lock, 13.5, pal.active_button_fg))
                                .child(cta_label),
                        ),
                )
                .into_any_element()
        };

        div()
            .w_full()
            .px(px(44.0))
            .pt(px(30.0))
            .pb(px(32.0))
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .w(px(440.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        div()
                            .size(px(52.0))
                            .rounded(px(15.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.12))
                            .border_1()
                            .border_color(TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.24))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tg_icon(IconName::Verified, 24.0, pal.accent)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(tr_str(lang, "通行密钥登录", "Sign in with Passkey")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_center()
                                    .text_color(rgb(pal.text_secondary))
                                    .child(if zh {
                                        format!(
                                            "服务器：{} · 本机验证：{}",
                                            server_host,
                                            os_cap.label_localized(true)
                                        )
                                    } else {
                                        format!(
                                            "Server: {} · Local Auth: {}",
                                            server_host,
                                            os_cap.label_localized(false)
                                        )
                                    }),
                            ),
                    )
                    .child(body),
            )
            .into_any_element()
    }
}
