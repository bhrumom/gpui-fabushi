//! Standalone `AuthWizardView`: handles unauthenticated onboarding, password login/register,
//! server URL editing, Alipay QR login, email OTP registration, focus, and IME integration.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::TelegramClient;

use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::drawer::inspector_panels::{segmented_active_bg, segmented_pill_shadow};

use super::auth_wizard_state::{
    has_network_error, AuthWizardEvent, AuthWizardTab, LoginInputField, LoginWizardStep,
    PendingAuthVaultBootstrap,
};
use zeroize::Zeroize as _;

pub(super) struct WizardInputFieldSpec<'a> {
    pub field: LoginInputField,
    pub value: &'a str,
    pub is_active: bool,
    pub is_password: bool,
    pub active_placeholder: &'a str,
    pub idle_placeholder: &'a str,
    pub trailing_icon: Option<IconName>,
    pub allow_clear: bool,
    pub flex_grow: bool,
}

/// Self-contained unauthenticated login/registration wizard view.
pub struct AuthWizardView {
    pub client: Arc<TelegramClient>,
    pub focus_handle: FocusHandle,
    pub palette: TdesktopThemePalette,
    pub is_chinese_locale: bool,
    pub login_step: LoginWizardStep,
    pub auth_wizard_tab: AuthWizardTab,
    pub active_login_field: LoginInputField,
    pub is_register_mode: bool,
    pub is_authenticating: bool,
    pub editing_server_url: bool,
    pub server_url_draft: String,
    pub username_input: String,
    pub password_input: String,
    pub first_name_input: String,
    pub email_input: String,
    pub email_code_input: String,
    pub email_code_cooldown: u32,
    pub email_cooldown_generation: u64,
    pub email_send_generation: u64,
    pub is_sending_email_code: bool,
    pub alipay_attempt_id: Option<String>,
    pub alipay_auth_url: Option<String>,
    pub alipay_qr_payload: Option<String>,
    pub alipay_status_text: String,
    pub alipay_is_loading: bool,
    pub alipay_poll_generation: u64,
    pub login_error: Option<String>,
    pub ime: TextInputController,
    pub country_code: String,
    pub phone_number: String,
    pub verification_code: String,
    pub is_authenticated: bool,
    pub auth_request_generation: u64,
    pub pending_vault_bootstrap: Option<PendingAuthVaultBootstrap>,
    pub app_root_dir: PathBuf,
    // TD-F03: Two-Step Verification cloud password challenge state
    pub two_factor_challenge_token: Option<String>,
    pub two_factor_hint: Option<String>,
    pub two_factor_password_input: String,
    pub two_factor_qr_pair_token: Option<String>,
    pub pending_2fa_vault_bootstrap: Option<PendingAuthVaultBootstrap>,
    // TD-F01: Phone OTP send/resend state
    pub phone_code_hash: Option<String>,
    pub phone_code_cooldown: u32,
    pub phone_send_generation: u64,
    pub phone_cooldown_generation: u64,
    pub is_sending_phone_code: bool,
    // TD-F02: Device QR Pairing state
    pub qr_pair_token: Option<String>,
    pub qr_pair_url: Option<String>,
    pub qr_pair_expires_at_ms: i64,
    pub qr_pair_status_text: String,
    pub qr_pair_is_loading: bool,
    pub qr_pair_poll_generation: u64,
}

impl EventEmitter<AuthWizardEvent> for AuthWizardView {}

impl AuthWizardView {
    pub fn new(
        client: Arc<TelegramClient>,
        palette: TdesktopThemePalette,
        is_chinese_locale: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let server_url_draft = client.config.server_url.clone();
        let app_root_dir = client
            .local_store
            .cache_dir()
            .map(|p| p.to_path_buf())
            .or_else(|| {
                fabushi_harness::brand::BrandEnvResolver::resolve("CONFIG_DIR")
                    .map(|v| PathBuf::from(v.value))
            })
            .unwrap_or_else(std::env::temp_dir);
        Self {
            client,
            focus_handle: cx.focus_handle(),
            palette,
            is_chinese_locale,
            login_step: LoginWizardStep::Start,
            auth_wizard_tab: AuthWizardTab::PasswordLogin,
            active_login_field: LoginInputField::Username,
            is_register_mode: false,
            is_authenticating: false,
            editing_server_url: false,
            server_url_draft,
            username_input: String::new(),
            password_input: String::new(),
            first_name_input: String::new(),
            email_input: String::new(),
            email_code_input: String::new(),
            email_code_cooldown: 0,
            email_cooldown_generation: 0,
            email_send_generation: 0,
            is_sending_email_code: false,
            alipay_attempt_id: None,
            alipay_auth_url: None,
            alipay_qr_payload: None,
            alipay_status_text: String::new(),
            alipay_is_loading: false,
            alipay_poll_generation: 0,
            login_error: None,
            ime: TextInputController::new(),
            country_code: "+86".to_string(),
            phone_number: String::new(),
            verification_code: String::new(),
            is_authenticated: false,
            auth_request_generation: 0,
            pending_vault_bootstrap: None,
            app_root_dir,
            two_factor_challenge_token: None,
            two_factor_hint: None,
            two_factor_password_input: String::new(),
            two_factor_qr_pair_token: None,
            pending_2fa_vault_bootstrap: None,
            phone_code_hash: None,
            phone_code_cooldown: 0,
            phone_send_generation: 0,
            phone_cooldown_generation: 0,
            is_sending_phone_code: false,
            qr_pair_token: None,
            qr_pair_url: None,
            qr_pair_expires_at_ms: 0,
            qr_pair_status_text: String::new(),
            qr_pair_is_loading: false,
            qr_pair_poll_generation: 0,
        }
    }

    pub fn with_app_root_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.app_root_dir = dir.into();
        self
    }

    pub fn set_app_root_dir(&mut self, dir: impl Into<PathBuf>) {
        self.app_root_dir = dir.into();
    }

    /// Takes and clears the strictly in-memory post-auth vault bootstrap payload.
    pub fn take_pending_vault_bootstrap(&mut self) -> Option<PendingAuthVaultBootstrap> {
        self.pending_vault_bootstrap.take()
    }

    pub fn active_lang_id(&self) -> &'static str {
        if self.is_chinese_locale {
            "zh-CN"
        } else {
            "en"
        }
    }

    pub fn apply_theme_and_locale(
        &mut self,
        palette: TdesktopThemePalette,
        is_chinese_locale: bool,
    ) {
        self.palette = palette;
        self.is_chinese_locale = is_chinese_locale;
    }

    pub fn sync_client_for_server_url(&mut self, client: Arc<TelegramClient>, server_url: String) {
        if Arc::ptr_eq(&self.client, &client) && self.client.config.server_url == server_url {
            self.editing_server_url = false;
            self.server_url_draft = server_url;
            return;
        }
        self.client = client;
        self.server_url_draft = server_url;
        self.editing_server_url = false;
        self.is_authenticating = false;
        self.pending_vault_bootstrap = None;
        self.clear_two_factor_state();
        self.login_error = None;
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        self.email_cooldown_generation = self.email_cooldown_generation.wrapping_add(1);
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);
        self.phone_cooldown_generation = self.phone_cooldown_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.alipay_is_loading = false;
        self.is_sending_email_code = false;
        self.email_code_cooldown = 0;
        self.is_sending_phone_code = false;
        self.phone_code_cooldown = 0;
        self.phone_code_hash = None;
        self.qr_pair_is_loading = false;
        self.qr_pair_token = None;
        self.qr_pair_url = None;
        self.qr_pair_expires_at_ms = 0;
        self.qr_pair_status_text.clear();
    }

    pub fn reset_after_logout(&mut self, client: Arc<TelegramClient>) {
        let server_url = client.config.server_url.clone();
        self.client = client;
        self.is_authenticated = false;
        self.is_authenticating = false;
        self.username_input.clear();
        self.password_input.zeroize();
        self.first_name_input.clear();
        self.email_input.clear();
        self.email_code_input.clear();
        self.phone_number.clear();
        self.alipay_attempt_id = None;
        self.alipay_auth_url = None;
        self.alipay_qr_payload = None;
        self.alipay_status_text.clear();
        self.pending_vault_bootstrap = None;
        self.clear_two_factor_state();
        self.login_step = LoginWizardStep::Start;
        self.verification_code.clear();
        self.login_error = None;
        self.ime.clear_ime_state();
        self.editing_server_url = false;
        self.server_url_draft = server_url;
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        self.email_cooldown_generation = self.email_cooldown_generation.wrapping_add(1);
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);
        self.phone_cooldown_generation = self.phone_cooldown_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.alipay_is_loading = false;
        self.is_sending_email_code = false;
        self.email_code_cooldown = 0;
        self.is_sending_phone_code = false;
        self.phone_code_cooldown = 0;
        self.phone_code_hash = None;
        self.qr_pair_is_loading = false;
        self.qr_pair_token = None;
        self.qr_pair_url = None;
        self.qr_pair_expires_at_ms = 0;
        self.qr_pair_status_text.clear();
    }

    pub fn set_login_error(&mut self, err: Option<String>) {
        self.login_error = err;
    }

    pub(super) fn render_wizard_input_field(
        &self,
        spec: WizardInputFieldSpec<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        let pal = self.palette;
        let field = spec.field;
        let preedit = if spec.is_active {
            self.ime.ime_preedit.as_deref()
        } else {
            None
        };
        let placeholder = if spec.is_active {
            spec.active_placeholder
        } else {
            spec.idle_placeholder
        };

        let base = if spec.flex_grow {
            div().flex_1().min_w(px(0.0))
        } else {
            div().w_full()
        };

        base.cursor_text()
            .h(px(42.0))
            .rounded(px(10.0))
            .bg(rgb(pal.input_bg))
            .border_1()
            .border_color(if spec.is_active {
                rgb(pal.accent).into()
            } else {
                pal.separator_rgba()
            })
            .px(px(14.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.ime.clear_ime_state();
                    this.active_login_field = field;
                    this.focus_handle.focus(window);
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                }),
            )
            .child(crate::components::ui::render_unified_single_line_input(
                spec.value,
                preedit,
                placeholder,
                spec.is_active,
                spec.is_password,
                false,
                13.0,
                crate::components::ui::ImeAnchorKey::AuthWizard,
                &pal,
            ))
            .when(spec.allow_clear || spec.trailing_icon.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when(spec.allow_clear && !spec.value.is_empty(), |c_el| {
                            c_el.child(
                                div()
                                    .cursor_pointer()
                                    .p(px(2.0))
                                    .rounded(px(4.0))
                                    .hover(move |s| s.bg(rgb(pal.hover_bg)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            this.clear_specific_login_field(field);
                                            this.ime.clear_ime_state();
                                            this.active_login_field = field;
                                            this.focus_handle.focus(window);
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon(IconName::Close, 11.0, pal.icon_fg)),
                            )
                        })
                        .when_some(spec.trailing_icon, |t_el, icon| {
                            t_el.child(tg_icon(icon, 13.0, pal.text_secondary))
                        }),
                )
            })
    }

    fn render_top_controls(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let is_dark = pal.mode.is_dark();

        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .child("Fabushi • MTProto 2.0"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(999.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _event, _window, cx| {
                                    cx.emit(AuthWizardEvent::ToggleTheme);
                                }),
                            )
                            .child(tg_icon(
                                if is_dark {
                                    IconName::SunDay
                                } else {
                                    IconName::NightMoon
                                },
                                13.0,
                                pal.icon_fg,
                            ))
                            .child(if is_dark {
                                tr_str(lang, "日间", "Day")
                            } else {
                                tr_str(lang, "夜间", "Night")
                            }),
                    )
                    .child(
                        div()
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(999.0))
                            .bg(rgb(pal.input_bg))
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _event, _window, cx| {
                                    cx.emit(AuthWizardEvent::ToggleLanguage);
                                }),
                            )
                            .child(tg_icon(IconName::Translate, 13.0, pal.icon_fg))
                            .child(tr_str(lang, "中文 / EN", "EN / 中文")),
                    ),
            )
    }

    fn render_server_url_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let server_url = self.client.config.server_url.clone();
        let has_net_err = has_network_error(self.login_error.as_deref());
        let dot_color = if has_net_err {
            rgb(pal.danger)
        } else {
            rgb(pal.success)
        };

        if self.editing_server_url {
            let url_preedit = self.ime.ime_preedit.as_deref();
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(34.0))
                        .px(px(12.0))
                        .rounded(px(9.0))
                        .bg(rgb(pal.input_bg))
                        .border_1()
                        .border_color(rgb(pal.accent))
                        .cursor_text()
                        .flex()
                        .items_center()
                        .child(crate::components::ui::render_unified_single_line_input(
                            &self.server_url_draft,
                            url_preedit,
                            "http://<Google-Cloud-IP>:8080",
                            true,
                            false,
                            false,
                            11.5,
                            crate::components::ui::ImeAnchorKey::AuthWizard,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .cursor_pointer()
                        .h(px(34.0))
                        .px(px(12.0))
                        .rounded(px(9.0))
                        .bg(rgb(pal.accent))
                        .hover(move |s| s.bg(rgb(pal.accent_hover)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.apply_custom_server_url(cx);
                            }),
                        )
                        .child(tr_str(lang, "保存", "Save")),
                )
                .child(
                    div()
                        .cursor_pointer()
                        .h(px(34.0))
                        .px(px(10.0))
                        .rounded(px(9.0))
                        .bg(pal.card_surface_rgba())
                        .border_1()
                        .border_color(pal.separator_rgba())
                        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_secondary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.ime.clear_ime_state();
                                this.editing_server_url = false;
                                this.server_url_draft = this.client.config.server_url.clone();
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel")),
                )
                .into_any_element()
        } else {
            div()
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(7.0))
                .px(px(12.0))
                .py(px(5.0))
                .rounded(px(999.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(if has_net_err {
                    rgb(pal.danger).into()
                } else {
                    pal.separator_rgba()
                })
                .hover(move |s| s.border_color(rgb(pal.accent)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.ime.clear_ime_state();
                        this.server_url_draft = this.client.config.server_url.clone();
                        this.editing_server_url = true;
                        cx.notify();
                    }),
                )
                .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(format!("Cloud VM: {}", server_url)),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.accent))
                        .child(tr_str(lang, "修改", "Edit")),
                )
                .into_any_element()
        }
    }

    fn render_tab_switcher(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let tab_btn = |tab: AuthWizardTab,
                       active_accent: u32,
                       icon: IconName,
                       label: &'static str,
                       cx: &mut Context<Self>| {
            let is_active = self.auth_wizard_tab == tab;
            div()
                .cursor_pointer()
                .flex_1()
                .h(px(30.0))
                .rounded(px(7.5))
                .when(is_active, |el| {
                    el.bg(segmented_active_bg(pal))
                        .shadow(segmented_pill_shadow(pal))
                })
                .when(!is_active, |el| {
                    el.hover(move |s| {
                        s.bg(TdesktopThemePalette::rgba_with_alpha(
                            if pal.mode.is_dark() { 0xFFFFFF } else { 0x000000 },
                            0.04,
                        ))
                    })
                })
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .text_size(px(12.0))
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_active {
                    rgb(pal.text_primary)
                } else {
                    rgb(pal.text_secondary)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.switch_auth_tab(tab, cx);
                    }),
                )
                .child(tg_icon(
                    icon,
                    12.5,
                    if is_active {
                        active_accent
                    } else {
                        pal.icon_fg
                    },
                ))
                .child(label)
        };

        div()
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(pal.input_bg))
            .border_1()
            .border_color(pal.separator_rgba())
            .rounded(px(10.0))
            .p(px(3.0))
            .gap(px(2.0))
            .child(tab_btn(
                AuthWizardTab::PasswordLogin,
                pal.accent,
                IconName::Lock,
                tr_str(lang, "密码登录", "Password"),
                cx,
            ))
            .child(tab_btn(
                AuthWizardTab::AlipayQr,
                0x1677FF,
                IconName::WalletStars,
                tr_str(lang, "支付宝扫码", "Alipay QR"),
                cx,
            ))
            .child(tab_btn(
                AuthWizardTab::EmailRegister,
                pal.accent,
                IconName::SendPlane,
                tr_str(lang, "邮箱注册", "Email Register"),
                cx,
            ))
    }

    fn render_password_login_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let is_reg = self.is_register_mode;
        let is_loading = self.is_authenticating;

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
                    .child(if is_reg {
                        tr_str(lang, "注册云端账号", "Create Cloud Account")
                    } else {
                        tr_str(lang, "登录云端服务", "Sign In to Cloud Server")
                    }),
            )
            .when(is_reg, |el| {
                el.child(self.render_wizard_input_field(
                    WizardInputFieldSpec {
                        field: LoginInputField::FirstName,
                        value: &self.first_name_input,
                        is_active: self.active_login_field == LoginInputField::FirstName,
                        is_password: false,
                        active_placeholder: tr_str(lang, "请输入显示昵称", "Your Display Name"),
                        idle_placeholder: tr_str(lang, "显示昵称", "Your Display Name"),
                        trailing_icon: Some(IconName::Verified),
                        allow_clear: true,
                        flex_grow: false,
                    },
                    cx,
                ))
            })
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::Username,
                    value: &self.username_input,
                    is_active: self.active_login_field == LoginInputField::Username,
                    is_password: false,
                    active_placeholder: tr_str(lang, "请输入用户名", "Username"),
                    idle_placeholder: tr_str(lang, "用户名", "Username"),
                    trailing_icon: Some(IconName::ContactsUsers),
                    allow_clear: true,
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
                    trailing_icon: Some(IconName::Lock),
                    allow_clear: true,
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
                            if this.is_register_mode {
                                this.submit_register(cx);
                            } else {
                                this.submit_login(cx);
                            }
                        }),
                    )
                    .child(if is_loading {
                        tr_str(
                            lang,
                            "正在连接云服务器登录...",
                            "Authenticating with Cloud Server...",
                        )
                    } else if is_reg {
                        tr_str(lang, "注册并登录", "Create Account & Sign In")
                    } else {
                        tr_str(lang, "登录到云服务器", "Sign In")
                    }),
            )
            .child(
                div()
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(pal.accent))
                    .hover(|s| s.underline())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.ime.clear_ime_state();
                            this.is_register_mode = !this.is_register_mode;
                            if !this.is_register_mode
                                && this.active_login_field == LoginInputField::FirstName
                            {
                                this.active_login_field = LoginInputField::Username;
                            }
                            this.login_error = None;
                            cx.notify();
                        }),
                    )
                    .child(if is_reg {
                        tr_str(lang, "← 已有账号？直接登录", "← Already have an account? Sign In")
                    } else {
                        tr_str(lang, "没有账号？点击注册", "Don't have an account? Register")
                    }),
            )
            .into_any_element()
    }

    pub(super) fn render_login_error_banner(&self) -> Option<Div> {
        let pal = self.palette;
        self.login_error.clone().map(|err| {
            div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.12))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.36))
                .flex()
                .items_center()
                .gap(px(7.0))
                .text_size(px(12.0))
                .text_color(rgb(pal.danger))
                .child(tg_icon(IconName::Close, 12.0, pal.danger))
                .child(err)
        })
    }

    fn render_quick_auth_methods(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let pill = |id_str: &'static str, icon: IconName, label: &'static str| {
            div()
                .id(id_str)
                .cursor_pointer()
                .flex_1()
                .h(px(34.0))
                .px(px(8.0))
                .rounded(px(9.0))
                .bg(pal.card_surface_rgba())
                .border_1()
                .border_color(pal.separator_rgba())
                .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(pal.text_primary))
                .child(tg_icon(icon, 12.0, pal.accent))
                .child(label)
        };
        div()
            .w_full()
            .pt(px(4.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .text_size(px(11.0))
                    .text_color(rgb(pal.text_secondary))
                    .flex()
                    .justify_center()
                    .child(tr_str(lang, "更多登录方式", "More sign-in methods")),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        pill(
                            "auth-quick-phone-otp",
                            IconName::PhoneCall,
                            tr_str(lang, "短信验证码", "Phone OTP"),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.ime.clear_ime_state();
                                this.login_error = None;
                                this.login_step = LoginWizardStep::Phone;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        pill(
                            "auth-quick-device-qr",
                            IconName::ComputerDesktop,
                            tr_str(lang, "设备扫码", "Device QR"),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.start_device_qr_pair_flow(cx);
                            }),
                        ),
                    )
                    .child(
                        pill(
                            "auth-quick-passkey",
                            IconName::Lock,
                            tr_str(lang, "通行密钥", "Passkey"),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.submit_passkey_login(cx);
                            }),
                        ),
                    ),
            )
    }

    pub fn render_login_wizard(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;

        div()
            .w(px(436.0))
            .rounded(px(16.0))
            .bg(rgb(pal.modal_bg))
            .border_1()
            .border_color(pal.separator_rgba())
            .shadow(pal.popover_shadows())
            .p(px(34.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(18.0))
            .child(self.render_top_controls(cx))
            .child(
                div()
                    .w(px(74.0))
                    .h(px(74.0))
                    .rounded(px(20.0))
                    .bg(rgb(pal.accent))
                    .shadow(vec![BoxShadow {
                        color: TdesktopThemePalette::rgba_with_alpha(pal.accent, 0.30).into(),
                        offset: point(px(0.0), px(8.0)),
                        blur_radius: px(20.0),
                        spread_radius: px(0.0),
                    }])
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tg_icon(IconName::BotRobot, 38.0, pal.active_button_fg)),
            )
            .child(match self.login_step {
                LoginWizardStep::Start => div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.0))
                    .child(self.render_server_url_bar(cx))
                    .child(self.render_tab_switcher(cx))
                    .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
                    .child(match self.auth_wizard_tab {
                        AuthWizardTab::PasswordLogin => self.render_password_login_tab(cx),
                        AuthWizardTab::AlipayQr => self.render_alipay_qr_tab(cx),
                        AuthWizardTab::EmailRegister => self.render_email_register_tab(cx),
                    })
                    .child(self.render_quick_auth_methods(cx))
                    .into_any_element(),
                LoginWizardStep::Phone => self.render_phone_step(cx),
                LoginWizardStep::QrCode => self.render_qr_step(cx),
                LoginWizardStep::Code => self.render_code_step(cx),
                LoginWizardStep::TwoFactorPassword => self.render_two_factor_step(cx),
            })
    }
}

impl Render for AuthWizardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focus_handle.is_focused(window) {
            self.focus_handle.focus(window);
        }
        let pal = self.palette;
        let focus_handle = self.focus_handle.clone();
        let view = cx.entity().clone();
        let ime_canvas = canvas(
            |bounds, _window, _cx| bounds,
            move |bounds, _, window, cx| {
                window.handle_input(
                    &focus_handle,
                    ElementInputHandler::new(bounds, view.clone()),
                    cx,
                );
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let root_bg = if pal.is_apple_style() && !pal.mode.is_dark() {
            pal.dialogs_bg
        } else {
            pal.window_bg
        };

        div()
            .id("auth-wizard-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_window_key_down(event, window, cx);
            }))
            .size_full()
            .bg(rgb(root_bg))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(40.0))
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(ime_canvas)
            .child(self.render_login_wizard(cx))
    }
}
