//! Standalone `AuthWizardView`: floating two-column Apple-refined Fabushi login modal
//! supporting Alipay QR, Device QR pairing, Password login/register, Phone SMS OTP,
//! Email OTP registration, WebAuthn Passkey, Two-Step Verification, and CJK/IME input.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::TelegramClient;

use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemeMode, TdesktopThemePalette};

use super::auth_wizard_state::{
    has_network_error, AuthWizardEvent, AuthWizardTab, LoginInputField, LoginQrMode,
    LoginWizardStep, PasskeyCeremonyPhase, PendingAuthVaultBootstrap,
};
use zeroize::Zeroize as _;

pub(super) struct WizardInputFieldSpec<'a> {
    pub field: LoginInputField,
    pub value: &'a str,
    pub is_active: bool,
    pub is_password: bool,
    pub active_placeholder: &'a str,
    pub idle_placeholder: &'a str,
    pub allow_clear: bool,
    pub allow_password_toggle: bool,
    pub flex_grow: bool,
    pub height_px: f32,
}

/// Self-contained floating login/registration modal view.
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
    // TD-F04: Interactive Passkey sign-in ceremony state (never auto-signs without verification)
    pub passkey_selected_credential_id: Option<String>,
    pub passkey_pin_input: String,
    pub show_passkey_pin_plaintext: bool,
    pub passkey_ceremony_phase: PasskeyCeremonyPhase,
    pub passkey_stale_credential_id: Option<String>,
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
    // Floating modal presentation & two-column state
    pub modal_title: Option<String>,
    pub modal_subtitle: Option<String>,
    pub modal_is_open: bool,
    pub qr_mode: LoginQrMode,
    pub right_form_tab: AuthWizardTab,
    pub show_password_plaintext: bool,
    pub show_two_factor_plaintext: bool,
    pub country_picker_open: bool,
    pub server_settings_expanded: bool,
    pub server_settings_dismissed: bool,
    pub active_field_selected_all: bool,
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
            passkey_selected_credential_id: None,
            passkey_pin_input: String::new(),
            show_passkey_pin_plaintext: false,
            passkey_ceremony_phase: PasskeyCeremonyPhase::Ready,
            passkey_stale_credential_id: None,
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
            modal_title: None,
            modal_subtitle: None,
            modal_is_open: false,
            qr_mode: LoginQrMode::AlipayQr,
            right_form_tab: AuthWizardTab::PasswordLogin,
            show_password_plaintext: false,
            show_two_factor_plaintext: false,
            country_picker_open: false,
            server_settings_expanded: false,
            server_settings_dismissed: false,
            active_field_selected_all: false,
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

    fn normalize_optional_copy(raw: Option<String>) -> Option<String> {
        raw.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
    }

    /// Updates the floating modal's contextual header title and optional subtitle.
    pub fn set_modal_context(
        &mut self,
        title: Option<String>,
        subtitle: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.modal_title = Self::normalize_optional_copy(title);
        self.modal_subtitle = Self::normalize_optional_copy(subtitle);
        cx.notify();
    }

    /// Prepares the floating login modal for presentation: sets contextual header copy,
    /// clears stale transient banners, and cleanly auto-starts the active left-column QR flow
    /// without duplicate background spawns.
    pub fn prepare_for_modal_open(
        &mut self,
        title: Option<String>,
        subtitle: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.modal_is_open = true;
        self.modal_title = Self::normalize_optional_copy(title);
        self.modal_subtitle = Self::normalize_optional_copy(subtitle);
        self.login_error = None;
        self.country_picker_open = false;
        self.editing_server_url = false;
        self.server_settings_expanded = false;
        self.server_settings_dismissed = false;
        self.show_password_plaintext = false;
        self.show_two_factor_plaintext = false;
        self.show_passkey_pin_plaintext = false;
        self.passkey_pin_input.zeroize();
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.active_field_selected_all = false;
        self.ime.clear_ime_state();

        if self.login_step != LoginWizardStep::TwoFactorPassword {
            self.login_step = LoginWizardStep::Start;
        }
        if self.auth_wizard_tab == AuthWizardTab::QrPairing {
            self.qr_mode = LoginQrMode::DeviceQr;
        }

        if self.login_step != LoginWizardStep::TwoFactorPassword
            && self.login_step != LoginWizardStep::Passkey
        {
            match self.qr_mode {
                LoginQrMode::AlipayQr => {
                    if !self.alipay_is_loading && self.alipay_attempt_id.is_none() {
                        self.start_alipay_flow(cx);
                    }
                }
                LoginQrMode::DeviceQr => {
                    if !self.qr_pair_is_loading && self.qr_pair_token.is_none() {
                        self.start_device_qr_pair_flow(cx);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Cancels all active QR polling and in-flight auth tasks, resets loading & IME state,
    /// and clears transient banners when the floating login modal is dismissed.
    pub fn on_modal_closed(&mut self, cx: &mut Context<Self>) {
        self.modal_is_open = false;
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);

        self.is_authenticating = false;
        self.alipay_is_loading = false;
        self.qr_pair_is_loading = false;
        self.is_sending_email_code = false;
        self.is_sending_phone_code = false;

        self.alipay_attempt_id = None;
        self.alipay_auth_url = None;
        self.alipay_qr_payload = None;
        self.alipay_status_text.clear();
        self.qr_pair_token = None;
        self.qr_pair_url = None;
        self.qr_pair_expires_at_ms = 0;
        self.qr_pair_status_text.clear();

        self.ime.clear_ime_state();
        self.login_error = None;
        self.country_picker_open = false;
        self.editing_server_url = false;
        self.server_settings_expanded = false;
        self.server_settings_dismissed = false;
        self.show_password_plaintext = false;
        self.show_two_factor_plaintext = false;
        self.show_passkey_pin_plaintext = false;
        self.passkey_pin_input.zeroize();
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.active_field_selected_all = false;
        if self.login_step == LoginWizardStep::TwoFactorPassword {
            self.clear_two_factor_state();
            self.login_step = LoginWizardStep::Start;
        } else if self.login_step == LoginWizardStep::Passkey {
            self.login_step = LoginWizardStep::Start;
            self.auth_wizard_tab = self.right_form_tab;
        }
        cx.notify();
    }

    /// Cleans up modal polling/IME state and notifies `AppShell` to dismiss the floating modal.
    pub fn request_close(&mut self, cx: &mut Context<Self>) {
        self.on_modal_closed(cx);
        cx.emit(AuthWizardEvent::CloseRequested);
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
        self.server_settings_expanded = false;
        self.server_settings_dismissed = false;
        self.country_picker_open = false;
        self.active_field_selected_all = false;
        self.is_authenticating = false;
        self.pending_vault_bootstrap = None;
        self.clear_two_factor_state();
        self.passkey_selected_credential_id = None;
        self.passkey_pin_input.zeroize();
        self.show_passkey_pin_plaintext = false;
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.login_error = None;
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        self.email_cooldown_generation = self.email_cooldown_generation.wrapping_add(1);
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);
        self.phone_cooldown_generation = self.phone_cooldown_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.alipay_is_loading = false;
        self.alipay_attempt_id = None;
        self.alipay_auth_url = None;
        self.alipay_qr_payload = None;
        self.alipay_status_text.clear();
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
        self.modal_is_open = false;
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
        self.passkey_selected_credential_id = None;
        self.passkey_pin_input.zeroize();
        self.show_passkey_pin_plaintext = false;
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.login_step = LoginWizardStep::Start;
        self.verification_code.clear();
        self.login_error = None;
        self.ime.clear_ime_state();
        self.editing_server_url = false;
        self.server_settings_expanded = false;
        self.server_settings_dismissed = false;
        self.country_picker_open = false;
        self.show_password_plaintext = false;
        self.show_two_factor_plaintext = false;
        self.active_field_selected_all = false;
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
        self.server_settings_dismissed = false;
        self.login_error = err;
    }

    pub(super) fn effective_right_form_tab(&self) -> AuthWizardTab {
        match self.login_step {
            LoginWizardStep::Phone | LoginWizardStep::Code => AuthWizardTab::PhoneOtp,
            _ => match self.right_form_tab {
                AuthWizardTab::PasswordLogin
                | AuthWizardTab::PhoneOtp
                | AuthWizardTab::EmailRegister => self.right_form_tab,
                _ => AuthWizardTab::PasswordLogin,
            },
        }
    }

    pub(super) fn effective_qr_mode(&self) -> LoginQrMode {
        if self.login_step == LoginWizardStep::QrCode {
            LoginQrMode::DeviceQr
        } else {
            self.qr_mode
        }
    }

    pub(super) fn modal_card_bg(&self) -> u32 {
        if !self.palette.mode.is_dark() {
            0xFFFFFF
        } else if self.palette.mode == TdesktopThemeMode::Tinted {
            0x1B2028
        } else {
            0x18191D
        }
    }

    pub(super) fn modal_input_bg(&self, focused: bool) -> Rgba {
        if !self.palette.mode.is_dark() {
            if focused {
                rgb(0xFFFFFF)
            } else {
                rgb(0xF4F5F7)
            }
        } else if self.palette.mode == TdesktopThemeMode::Tinted {
            if focused {
                rgb(0x282F3B)
            } else {
                rgb(0x232934)
            }
        } else if focused {
            rgb(0x262830)
        } else {
            rgb(0x212329)
        }
    }

    pub(super) fn modal_input_border(&self, focused: bool) -> Rgba {
        if focused {
            TdesktopThemePalette::rgba_with_alpha(self.palette.accent, 0.90)
        } else if self.palette.mode.is_dark() {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08)
        } else {
            TdesktopThemePalette::rgba_with_alpha(0x1C1C1C, 0.06)
        }
    }

    pub(super) fn modal_pill_bg(&self) -> Rgba {
        if self.palette.mode.is_dark() {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.06)
        } else {
            rgb(0xF3F4F6)
        }
    }

    pub(super) fn modal_pill_hover_bg(&self) -> Rgba {
        if self.palette.mode.is_dark() {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.11)
        } else {
            rgb(0xE8EAEE)
        }
    }

    fn modal_footer_bg(&self) -> Rgba {
        if self.palette.mode.is_dark() {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.025)
        } else {
            rgb(0xFAFAFB)
        }
    }

    pub(super) fn modal_cta_bg(&self, ready: bool, loading: bool) -> Rgba {
        if loading {
            TdesktopThemePalette::rgba_with_alpha(self.palette.accent_hover, 0.86)
        } else if ready {
            rgb(self.palette.accent)
        } else {
            let alpha = if self.palette.mode.is_dark() {
                0.48
            } else {
                0.44
            };
            TdesktopThemePalette::rgba_with_alpha(self.palette.accent, alpha)
        }
    }

    fn modal_shadows(&self) -> Vec<BoxShadow> {
        if self.palette.mode.is_dark() {
            vec![
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.56),
                    offset: point(px(0.0), px(22.0)),
                    blur_radius: px(54.0),
                    spread_radius: px(0.0),
                },
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.28),
                    offset: point(px(0.0), px(4.0)),
                    blur_radius: px(14.0),
                    spread_radius: px(0.0),
                },
            ]
        } else {
            vec![
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.15),
                    offset: point(px(0.0), px(20.0)),
                    blur_radius: px(50.0),
                    spread_radius: px(0.0),
                },
                BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.06),
                    offset: point(px(0.0), px(4.0)),
                    blur_radius: px(12.0),
                    spread_radius: px(0.0),
                },
            ]
        }
    }

    pub(super) fn render_wizard_input_field(
        &self,
        spec: WizardInputFieldSpec<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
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
            .h(px(spec.height_px))
            .rounded(px(10.0))
            .bg(self.modal_input_bg(spec.is_active))
            .border_1()
            .border_color(self.modal_input_border(spec.is_active))
            .px(px(13.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.ime.clear_ime_state();
                    this.active_field_selected_all = false;
                    this.editing_server_url = false;
                    this.country_picker_open = false;
                    this.active_login_field = field;
                    this.auth_wizard_tab = this.effective_right_form_tab();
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
                        spec.value,
                        preedit,
                        placeholder,
                        spec.is_active,
                        spec.is_password,
                        spec.is_active && self.active_field_selected_all,
                        13.5,
                        crate::components::ui::ImeAnchorKey::AuthWizard,
                        &pal,
                    )),
            )
            .when(
                (spec.allow_clear && !spec.value.is_empty()) || spec.allow_password_toggle,
                |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .when(spec.allow_clear && !spec.value.is_empty(), |c_el| {
                                c_el.child(
                                    div()
                                        .cursor_pointer()
                                        .p(px(3.0))
                                        .rounded(px(5.0))
                                        .hover(move |s| s.bg(pal.row_hover_rgba()))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                this.clear_specific_login_field(field);
                                                this.active_field_selected_all = false;
                                                this.ime.clear_ime_state();
                                                this.active_login_field = field;
                                                this.auth_wizard_tab =
                                                    this.effective_right_form_tab();
                                                this.focus_handle.focus(window);
                                                cx.stop_propagation();
                                                cx.notify();
                                            }),
                                        )
                                        .child(tg_icon(IconName::Close, 10.5, pal.icon_fg)),
                                )
                            })
                            .when(spec.allow_password_toggle, |p_el| {
                                p_el.child(
                                    div()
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
                                                this.show_password_plaintext =
                                                    !this.show_password_plaintext;
                                                cx.stop_propagation();
                                                cx.notify();
                                            }),
                                        )
                                        .child(if self.show_password_plaintext {
                                            tr_str(lang, "隐藏", "Hide")
                                        } else {
                                            tr_str(lang, "显示", "Show")
                                        }),
                                )
                            }),
                    )
                },
            )
    }

    fn render_form_tab_bar(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let active_form = self.effective_right_form_tab();

        let tab_item = |id_str: &'static str,
                        tab: AuthWizardTab,
                        label: &'static str,
                        cx: &mut Context<Self>| {
            let is_active = active_form == tab;
            div()
                .id(id_str)
                .cursor_pointer()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.switch_auth_tab(tab, cx);
                        this.focus_handle.focus(window);
                    }),
                )
                .child(
                    div()
                        .text_size(px(14.5))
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
                        .when(!is_active, |el| {
                            el.hover(move |s| s.text_color(rgb(pal.text_primary)))
                        })
                        .child(label),
                )
                .child(
                    div()
                        .w(px(24.0))
                        .h(px(2.5))
                        .rounded_full()
                        .bg(if is_active {
                            rgb(pal.accent)
                        } else {
                            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.0)
                        }),
                )
        };

        div()
            .w_full()
            .pb(px(14.0))
            .flex()
            .items_center()
            .gap(px(22.0))
            .child(tab_item(
                "auth-tab-password",
                AuthWizardTab::PasswordLogin,
                tr_str(lang, "密码登录", "Password"),
                cx,
            ))
            .child(tab_item(
                "auth-tab-phone",
                AuthWizardTab::PhoneOtp,
                tr_str(lang, "短信登录", "SMS Code"),
                cx,
            ))
            .child(tab_item(
                "auth-tab-email",
                AuthWizardTab::EmailRegister,
                tr_str(lang, "邮箱注册", "Email"),
                cx,
            ))
    }

    fn render_password_login_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let is_reg = self.is_register_mode;
        let is_loading = self.is_authenticating;
        let form_ready =
            !self.username_input.trim().is_empty() && !self.password_input.is_empty();
        let cta_bg = self.modal_cta_bg(form_ready, is_loading);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .when(is_reg, |el| {
                el.child(self.render_wizard_input_field(
                    WizardInputFieldSpec {
                        field: LoginInputField::FirstName,
                        value: &self.first_name_input,
                        is_active: !self.editing_server_url
                            && self.active_login_field == LoginInputField::FirstName,
                        is_password: false,
                        active_placeholder: tr_str(lang, "请输入显示昵称", "Display name"),
                        idle_placeholder: tr_str(lang, "显示昵称", "Display name"),
                        allow_clear: true,
                        allow_password_toggle: false,
                        flex_grow: false,
                        height_px: 44.0,
                    },
                    cx,
                ))
            })
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::Username,
                    value: &self.username_input,
                    is_active: !self.editing_server_url
                        && self.active_login_field == LoginInputField::Username,
                    is_password: false,
                    active_placeholder: tr_str(lang, "请输入用户名或邮箱", "Username or email"),
                    idle_placeholder: tr_str(lang, "用户名 / 邮箱", "Username or email"),
                    allow_clear: true,
                    allow_password_toggle: false,
                    flex_grow: false,
                    height_px: 44.0,
                },
                cx,
            ))
            .child(self.render_wizard_input_field(
                WizardInputFieldSpec {
                    field: LoginInputField::Password,
                    value: &self.password_input,
                    is_active: !self.editing_server_url
                        && self.active_login_field == LoginInputField::Password,
                    is_password: !self.show_password_plaintext,
                    active_placeholder: tr_str(lang, "请输入密码", "Password"),
                    idle_placeholder: tr_str(lang, "密码", "Password"),
                    allow_clear: true,
                    allow_password_toggle: true,
                    flex_grow: false,
                    height_px: 44.0,
                },
                cx,
            ))
            .when_some(self.render_login_error_banner(), |el, banner| el.child(banner))
            .child(
                div()
                    .id("auth-password-submit-btn")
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
                            if this.is_register_mode {
                                this.submit_register(cx);
                            } else {
                                this.submit_login(cx);
                            }
                        }),
                    )
                    .child(if is_loading {
                        if is_reg {
                            tr_str(lang, "正在创建账号...", "Creating account...")
                        } else {
                            tr_str(lang, "正在登录...", "Signing in...")
                        }
                    } else if is_reg {
                        tr_str(lang, "注册并登录", "Create Account")
                    } else {
                        tr_str(lang, "登录", "Sign In")
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("auth-toggle-register-mode")
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.accent))
                            .hover(|s| s.underline())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.ime.clear_ime_state();
                                    this.active_field_selected_all = false;
                                    this.is_register_mode = !this.is_register_mode;
                                    this.auth_wizard_tab = AuthWizardTab::PasswordLogin;
                                    this.right_form_tab = AuthWizardTab::PasswordLogin;
                                    if !this.is_register_mode
                                        && this.active_login_field == LoginInputField::FirstName
                                    {
                                        this.active_login_field = LoginInputField::Username;
                                    } else if this.is_register_mode {
                                        this.active_login_field = LoginInputField::FirstName;
                                    }
                                    this.login_error = None;
                                    cx.notify();
                                }),
                            )
                            .child(if is_reg {
                                tr_str(
                                    lang,
                                    "← 已有账号？直接登录",
                                    "← Already have an account? Sign In",
                                )
                            } else {
                                tr_str(
                                    lang,
                                    "没有账号？创建新账号",
                                    "New to Fabushi? Create account",
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_login_error_banner(&self) -> Option<Div> {
        let pal = self.palette;
        self.login_error.clone().map(|err| {
            div()
                .w_full()
                .px(px(11.0))
                .py(px(7.5))
                .rounded(px(9.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.10))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.28))
                .flex()
                .items_center()
                .gap(px(7.0))
                .text_size(px(11.5))
                .text_color(rgb(pal.danger))
                .child(tg_icon(IconName::Close, 11.0, pal.danger))
                .child(div().flex_1().min_w(px(0.0)).child(err))
        })
    }

    fn render_modal_footer(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let has_net_err = has_network_error(self.login_error.as_deref());
        let show_server_bar = self.server_settings_expanded
            || self.editing_server_url
            || (has_net_err && !self.server_settings_dismissed);
        let dot_color = if has_net_err {
            rgb(pal.danger)
        } else {
            rgb(pal.success)
        };
        let pill_bg = self.modal_pill_bg();
        let pill_hover = self.modal_pill_hover_bg();
        let url_preedit = if self.editing_server_url {
            self.ime.ime_preedit.as_deref()
        } else {
            None
        };

        div()
            .w_full()
            .border_t_1()
            .border_color(pal.separator_rgba())
            .bg(self.modal_footer_bg())
            .px(px(28.0))
            .py(px(11.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("auth-quick-passkey")
                            .cursor_pointer()
                            .h(px(28.0))
                            .px(px(11.0))
                            .rounded(px(999.0))
                            .bg(pill_bg)
                            .border_1()
                            .border_color(pal.separator_rgba())
                            .hover(move |s| s.bg(pill_hover))
                            .flex()
                            .items_center()
                            .gap(px(5.5))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_primary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.open_passkey_step(cx);
                                }),
                            )
                            .child(tg_icon(IconName::Lock, 11.5, pal.accent))
                            .child(tr_str(lang, "通行密钥登录", "Sign in with Passkey")),
                    )
                    .child(
                        div()
                            .id("auth-server-settings-toggle")
                            .cursor_pointer()
                            .h(px(28.0))
                            .px(px(11.0))
                            .rounded(px(999.0))
                            .bg(pill_bg)
                            .border_1()
                            .border_color(if has_net_err {
                                TdesktopThemePalette::rgba_with_alpha(pal.danger, 0.55)
                            } else {
                                pal.separator_rgba()
                            })
                            .hover(move |s| s.bg(pill_hover))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_secondary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.ime.clear_ime_state();
                                    this.active_field_selected_all = false;
                                    if show_server_bar {
                                        this.server_settings_expanded = false;
                                        this.server_settings_dismissed = true;
                                        this.editing_server_url = false;
                                        this.server_url_draft =
                                            this.client.config.server_url.clone();
                                    } else {
                                        this.server_settings_expanded = true;
                                        this.server_settings_dismissed = false;
                                        this.server_url_draft =
                                            this.client.config.server_url.clone();
                                        this.editing_server_url = true;
                                        this.focus_handle.focus(window);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                            .child(tg_icon(IconName::SettingsGear, 11.5, pal.icon_fg))
                            .child(tr_str(lang, "服务器设置", "Server URL")),
                    ),
            )
            .when(show_server_bar, |el| {
                el.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .h(px(34.0))
                                .px(px(12.0))
                                .rounded(px(9.0))
                                .bg(self.modal_input_bg(self.editing_server_url))
                                .border_1()
                                .border_color(self.modal_input_border(self.editing_server_url))
                                .cursor_text()
                                .flex()
                                .items_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.ime.clear_ime_state();
                                        this.active_field_selected_all = false;
                                        this.editing_server_url = true;
                                        this.focus_handle.focus(window);
                                        crate::components::ui::notify_caret_activity();
                                        cx.notify();
                                    }),
                                )
                                .child(crate::components::ui::render_unified_single_line_input(
                                    &self.server_url_draft,
                                    url_preedit,
                                    "https://connect.ombhrum.com",
                                    self.editing_server_url,
                                    false,
                                    self.editing_server_url && self.active_field_selected_all,
                                    12.0,
                                    crate::components::ui::ImeAnchorKey::AuthWizard,
                                    &pal,
                                )),
                        )
                        .child(
                            div()
                                .id("auth-server-save-btn")
                                .cursor_pointer()
                                .h(px(34.0))
                                .px(px(14.0))
                                .rounded(px(9.0))
                                .bg(rgb(pal.accent))
                                .hover(move |s| s.bg(rgb(pal.accent_hover)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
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
                                .id("auth-server-cancel-btn")
                                .cursor_pointer()
                                .h(px(34.0))
                                .px(px(11.0))
                                .rounded(px(9.0))
                                .bg(pill_bg)
                                .border_1()
                                .border_color(pal.separator_rgba())
                                .hover(move |s| s.bg(pill_hover))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.ime.clear_ime_state();
                                        this.active_field_selected_all = false;
                                        this.editing_server_url = false;
                                        this.server_settings_expanded = false;
                                        this.server_settings_dismissed = true;
                                        this.server_url_draft =
                                            this.client.config.server_url.clone();
                                        cx.notify();
                                    }),
                                )
                                .child(tr_str(lang, "取消", "Cancel")),
                        ),
                )
            })
    }

    fn render_agreement_copy(&self) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let muted = TdesktopThemePalette::rgba_with_alpha(pal.text_secondary, 0.78);
        let link = TdesktopThemePalette::rgba_with_alpha(pal.text_primary, 0.72);

        if self.is_chinese_locale {
            div()
                .mt(px(12.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .text_color(muted)
                .child("登录即代表同意")
                .child(div().text_color(link).child("用户协议"))
                .child("和")
                .child(div().text_color(link).child("隐私政策"))
        } else {
            div()
                .mt(px(12.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.0))
                .text_color(muted)
                .child(tr_str(
                    lang,
                    "登录即代表同意 用户协议 和 隐私政策",
                    "By signing in you agree to the Terms & Privacy Policy",
                ))
        }
    }

    fn render_two_column_body(&self, cx: &mut Context<Self>) -> Div {
        let pal = self.palette;
        let lang = self.active_lang_id();
        let heading = self.modal_title.clone().unwrap_or_else(|| {
            tr_str(
                lang,
                "登录 Fabushi，畅享完整云端体验",
                "Sign in to Fabushi",
            )
            .to_string()
        });
        let subtitle = self.modal_subtitle.clone();
        let active_form = self.effective_right_form_tab();

        div()
            .w_full()
            .flex()
            .flex_col()
            .child(
                // Centered contextual header
                div()
                    .w_full()
                    .pt(px(28.0))
                    .pb(px(22.0))
                    .px(px(58.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(pal.text_primary))
                            .text_center()
                            .child(heading),
                    )
                    .when_some(subtitle, |el, sub| {
                        el.child(
                            div()
                                .mt(px(5.0))
                                .text_size(px(12.5))
                                .text_color(rgb(pal.text_secondary))
                                .text_center()
                                .child(sub),
                        )
                    }),
            )
            .child(
                // Two-column body: QR Scan (Left) | Divider | Tabbed Credential Form (Right)
                div()
                    .w_full()
                    .px(px(34.0))
                    .pb(px(24.0))
                    .flex()
                    .child(self.render_qr_left_column(cx))
                    .child(
                        div()
                            .w(px(1.0))
                            .mx(px(24.0))
                            .my(px(8.0))
                            .bg(pal.separator_rgba())
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(330.0))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .child(self.render_form_tab_bar(cx))
                                    .child(match active_form {
                                        AuthWizardTab::PhoneOtp => self.render_phone_otp_tab(cx),
                                        AuthWizardTab::EmailRegister => {
                                            self.render_email_register_tab(cx)
                                        }
                                        _ => self.render_password_login_tab(cx),
                                    }),
                            )
                            .child(self.render_agreement_copy()),
                    ),
            )
            .child(self.render_modal_footer(cx))
    }

    pub fn render_login_wizard(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let is_dark = pal.mode.is_dark();

        let left_wash = if is_dark {
            linear_gradient(
                150.0,
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0x38BDF8, 0.15), 0.0),
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0x38BDF8, 0.0), 0.48),
            )
        } else {
            linear_gradient(
                150.0,
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0x6EE7F0, 0.25), 0.0),
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0x6EE7F0, 0.0), 0.48),
            )
        };
        let right_wash = if is_dark {
            linear_gradient(
                210.0,
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0xA78BFA, 0.14), 0.0),
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0xA78BFA, 0.0), 0.48),
            )
        } else {
            linear_gradient(
                210.0,
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0xF8B4D9, 0.22), 0.0),
                linear_color_stop(TdesktopThemePalette::rgba_with_alpha(0xF8B4D9, 0.0), 0.48),
            )
        };

        let close_hover_bg = if is_dark {
            TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.10)
        } else {
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.06)
        };

        div()
            .id("auth-floating-modal-card")
            .relative()
            .w(px(696.0))
            .rounded(px(20.0))
            .overflow_hidden()
            .bg(rgb(self.modal_card_bg()))
            .border_1()
            .border_color(if is_dark {
                TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.12)
            } else {
                TdesktopThemePalette::rgba_with_alpha(0x1C1C1C, 0.09)
            })
            .shadow(self.modal_shadows())
            .flex()
            .flex_col()
            // Signature soft top ambient gradient wash (cyan-left + lavender/rose-right;
            // 450x260 with 150/210 deg and 0.48 transparent stop reaches alpha=0 strictly
            // before both bottom and inner edges for a completely seamless fade)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(450.0))
                    .h(px(260.0))
                    .bg(left_wash),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .w(px(450.0))
                    .h(px(260.0))
                    .bg(right_wash),
            )
            // Subtle top specular hairline
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(1.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(
                        0xFFFFFF,
                        if is_dark { 0.10 } else { 0.85 },
                    )),
            )
            // Modal foreground body
            .child(match self.login_step {
                LoginWizardStep::TwoFactorPassword => self.render_two_factor_step(cx),
                LoginWizardStep::Passkey => self.render_passkey_step(cx),
                LoginWizardStep::Start
                | LoginWizardStep::Phone
                | LoginWizardStep::QrCode
                | LoginWizardStep::Code => self.render_two_column_body(cx).into_any_element(),
            })
            // Top-right 32x32 circular ghost close button (highest local Z-order)
            .child(
                div()
                    .id("auth-modal-close-btn")
                    .absolute()
                    .top(px(16.0))
                    .right(px(16.0))
                    .size(px(32.0))
                    .rounded_full()
                    .cursor_pointer()
                    .hover(move |s| s.bg(close_hover_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.request_close(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(tg_icon(IconName::Close, 13.0, pal.icon_fg)),
            )
    }
}

impl Render for AuthWizardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focus_handle.is_focused(window) {
            self.focus_handle.focus(window);
        }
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

        // Rendering boundary: AppShell owns the full-window dimmed backdrop and centering.
        // AuthWizardView renders ONLY the floating modal card itself.
        div()
            .id("auth-wizard-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_window_key_down(event, window, cx);
            }))
            .child(ime_canvas)
            .child(self.render_login_wizard(cx))
    }
}
