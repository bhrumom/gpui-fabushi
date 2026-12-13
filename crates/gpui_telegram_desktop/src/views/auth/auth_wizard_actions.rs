//! Action handlers, network auth workflows, keyboard dispatch, and IME `EntityInputHandler`
//! implementation for `AuthWizardView`.

use std::ops::Range;
use std::sync::Arc;

use bot_browser::e2ee_sync::{
    derive_split_key, generate_split_key_salt_b64, Argon2KdfParams,
};
use gpui::*;
use gpui_telegram_client::{
    client_auth::auth_from_proto,
    config::ClientConfig,
    net::{
        Argon2KdfParamsDto, SplitKeyEmailRegisterRequest, SplitKeyLoginRequest,
        SplitKeyRegisterRequest,
    },
    AuthResponse, AuthStepOutcome, HttpClientError, LoginRequest, TelegramClient,
};
use zeroize::{Zeroize as _, Zeroizing};

use crate::components::ui::{sanitize_paste_text, utf16_len, utf16_offset_to_utf8};

use super::auth_wizard_state::{
    next_login_field, prev_login_field, validate_email_address, AuthWizardEvent, AuthWizardTab,
    LoginInputField, LoginQrMode, LoginWizardStep, PendingAuthVaultBootstrap,
};
use super::auth_wizard_view::AuthWizardView;

fn preferred_split_key_kdf_params() -> Argon2KdfParams {
    if std::env::var("GPUI_OFFLINE_TEST").as_deref() == Ok("1") {
        Argon2KdfParams::fast_for_tests()
    } else {
        Argon2KdfParams::default()
    }
}

fn proto_kdf_to_bot(p: Argon2KdfParamsDto) -> Argon2KdfParams {
    Argon2KdfParams {
        m_cost_kib: p.m_cost_kib,
        t_cost: p.t_cost,
        p_cost: p.p_cost,
    }
}

fn bot_kdf_to_proto(p: Argon2KdfParams) -> Argon2KdfParamsDto {
    Argon2KdfParamsDto {
        m_cost_kib: p.m_cost_kib,
        t_cost: p.t_cost,
        p_cost: p.p_cost,
    }
}

impl AuthWizardView {
    pub(super) fn loc(&self, zh: &str, en: &str) -> String {
        if self.is_chinese_locale { zh } else { en }.to_string()
    }

    fn login_field_mut(&mut self, field: LoginInputField) -> &mut String {
        match field {
            LoginInputField::Username => &mut self.username_input,
            LoginInputField::Password => &mut self.password_input,
            LoginInputField::FirstName => &mut self.first_name_input,
            LoginInputField::Email => &mut self.email_input,
            LoginInputField::EmailCode => &mut self.email_code_input,
            LoginInputField::PhoneNumber => &mut self.phone_number,
            LoginInputField::PhoneCode => &mut self.verification_code,
        }
    }

    pub(super) fn is_auth_request_current(
        &self,
        req_gen: u64,
        expected_client: &std::sync::Arc<gpui_telegram_client::TelegramClient>,
        expected_server_url: &str,
        expected_client_epoch: u64,
    ) -> bool {
        !self.is_authenticated
            && self.auth_request_generation == req_gen
            && std::sync::Arc::ptr_eq(&self.client, expected_client)
            && self.client.config.server_url == expected_server_url
            && self.client.is_same_session_epoch(expected_client_epoch)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_auth_result_fenced(
        &mut self,
        req_gen: u64,
        expected_client: &std::sync::Arc<gpui_telegram_client::TelegramClient>,
        expected_server_url: &str,
        expected_client_epoch: u64,
        res: Result<AuthResponse, HttpClientError>,
        pending_bootstrap: Option<PendingAuthVaultBootstrap>,
        err_msg: impl FnOnce(HttpClientError) -> String,
        cx: &mut Context<Self>,
    ) {
        if !self.is_auth_request_current(
            req_gen,
            expected_client,
            expected_server_url,
            expected_client_epoch,
        ) {
            drop(pending_bootstrap);
            return;
        }
        self.is_authenticating = false;
        match res {
            Ok(auth) => {
                self.pending_vault_bootstrap = pending_bootstrap;
                self.emit_authenticated(auth, cx);
            }
            Err(err) => {
                drop(pending_bootstrap);
                self.pending_vault_bootstrap = None;
                self.server_settings_dismissed = false;
                self.login_error = Some(err_msg(err));
                cx.notify();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_auth_step_outcome_fenced(
        &mut self,
        req_gen: u64,
        expected_client: &std::sync::Arc<gpui_telegram_client::TelegramClient>,
        expected_server_url: &str,
        expected_client_epoch: u64,
        res: Result<AuthStepOutcome, HttpClientError>,
        pending_bootstrap: Option<PendingAuthVaultBootstrap>,
        err_msg: impl FnOnce(HttpClientError) -> String,
        cx: &mut Context<Self>,
    ) {
        if !self.is_auth_request_current(
            req_gen,
            expected_client,
            expected_server_url,
            expected_client_epoch,
        ) {
            drop(pending_bootstrap);
            return;
        }
        self.is_authenticating = false;
        match res {
            Ok(AuthStepOutcome::Authenticated(auth)) => {
                self.pending_vault_bootstrap = pending_bootstrap;
                self.emit_authenticated(auth, cx);
            }
            Ok(AuthStepOutcome::TwoFactorRequired(info)) => {
                self.clear_two_factor_state();
                self.two_factor_challenge_token = Some(info.challenge_token);
                self.two_factor_hint = info.hint;
                self.pending_2fa_vault_bootstrap = pending_bootstrap;
                self.verification_code.clear();
                self.login_error = None;
                self.ime.clear_ime_state();
                self.login_step = LoginWizardStep::TwoFactorPassword;
                cx.notify();
            }
            Err(err) => {
                drop(pending_bootstrap);
                self.pending_vault_bootstrap = None;
                self.server_settings_dismissed = false;
                self.login_error = Some(err_msg(err));
                cx.notify();
            }
        }
    }

    pub(super) fn emit_authenticated(&mut self, auth: AuthResponse, cx: &mut Context<Self>) {
        if self.is_authenticated {
            return;
        }
        self.is_authenticated = true;
        self.is_authenticating = false;
        self.modal_is_open = false;
        self.login_error = None;
        self.password_input.zeroize();
        self.clear_two_factor_state();
        self.passkey_pin_input.zeroize();
        self.show_passkey_pin_plaintext = false;
        self.passkey_ceremony_phase = super::auth_wizard_state::PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.ime.clear_ime_state();
        self.active_field_selected_all = false;
        self.country_picker_open = false;
        self.show_password_plaintext = false;
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.alipay_is_loading = false;
        self.qr_pair_is_loading = false;
        cx.emit(AuthWizardEvent::Authenticated(auth));
        cx.notify();
    }

    pub(super) fn clear_specific_login_field(&mut self, field: LoginInputField) {
        self.login_field_mut(field).clear();
    }

    pub fn submit_login(&mut self, cx: &mut Context<Self>) {
        let username = self.username_input.trim().to_string();
        let password = Zeroizing::new(self.password_input.clone());
        if username.is_empty() || password.is_empty() {
            self.login_error = Some("Username and password cannot be empty".to_string());
            cx.notify();
            return;
        }
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        let req_gen = self.auth_request_generation;
        self.is_authenticating = true;
        self.login_error = None;
        self.pending_vault_bootstrap = None;
        cx.notify();

        let client = self.client.clone();
        let expected_server_url = client.config.server_url.clone();
        let expected_client_epoch = client.session_epoch();
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_current = weak_wizard
                .update(app, |w, _| {
                    w.is_auth_request_current(
                        req_gen,
                        &client,
                        &expected_server_url,
                        expected_client_epoch,
                    )
                })
                .unwrap_or(false);
            if !still_current {
                drop(password);
                return;
            }
            let (res, pending_bootstrap) = match client.http_client.get_auth_kdf_params(&username).await {
                Ok(kdf_resp) if kdf_resp.auth_version == 2 => {
                    let kdf_params = proto_kdf_to_bot(kdf_resp.kdf_params);
                    let salt_b64 = kdf_resp.auth_salt_b64.clone();
                    let still_current = weak_wizard
                        .update(app, |w, _| {
                            w.is_auth_request_current(
                                req_gen,
                                &client,
                                &expected_server_url,
                                expected_client_epoch,
                            )
                        })
                        .unwrap_or(false);
                    if !still_current {
                        drop(password);
                        return;
                    }
                    let pw_for_kdf = password.clone();
                    drop(password);
                    let derive_res = client
                        .runtime()
                        .spawn_blocking(move || {
                            derive_split_key(pw_for_kdf.as_str(), &salt_b64, &kdf_params)
                        })
                        .await;
                    match derive_res {
                        Ok(Ok(bundle)) => {
                            let still_current = weak_wizard
                                .update(app, |w, _| {
                                    w.is_auth_request_current(
                                        req_gen,
                                        &client,
                                        &expected_server_url,
                                        expected_client_epoch,
                                    )
                                })
                                .unwrap_or(false);
                            if !still_current {
                                return;
                            }
                            let req = SplitKeyLoginRequest {
                                username,
                                password: String::new(),
                                device_name: "GPUI Desktop Client".to_string(),
                                auth_verifier_b64: Some(bundle.auth_verifier_b64.as_str().to_string()),
                            };
                            let login_res = client
                                .http_client
                                .login_split_key_with_2fa(&req)
                                .await;
                            let boot = PendingAuthVaultBootstrap::SplitKeyV2 {
                                split_kek: bundle.vault_kek.clone(),
                                auth_salt_b64: bundle.auth_salt_b64.clone(),
                                kdf_params: bundle.kdf_params,
                                legacy_upgrade_password: None,
                                is_new_registration: false,
                            };
                            (login_res, Some(boot))
                        }
                        Ok(Err(e)) => (
                            Err(HttpClientError::Api {
                                status: 400,
                                message: format!("Split-Key derivation failed: {e}"),
                            }),
                            None,
                        ),
                        Err(e) => (
                            Err(HttpClientError::Api {
                                status: 500,
                                message: format!("Split-Key derivation task failed: {e}"),
                            }),
                            None,
                        ),
                    }
                }
                Ok(_) => {
                    let still_current = weak_wizard
                        .update(app, |w, _| {
                            w.is_auth_request_current(
                                req_gen,
                                &client,
                                &expected_server_url,
                                expected_client_epoch,
                            )
                        })
                        .unwrap_or(false);
                    if !still_current {
                        drop(password);
                        return;
                    }
                    let req = LoginRequest {
                        username,
                        password: password.as_str().to_string(),
                        device_name: "GPUI Desktop Client".to_string(),
                    };
                    let login_res = client.http_client.login_with_2fa(&req).await;
                    if login_res.is_ok() {
                        let still_current = weak_wizard
                            .update(app, |w, _| {
                                w.is_auth_request_current(
                                    req_gen,
                                    &client,
                                    &expected_server_url,
                                    expected_client_epoch,
                                )
                            })
                            .unwrap_or(false);
                        if !still_current {
                            drop(password);
                            return;
                        }
                        let fresh_salt = generate_split_key_salt_b64();
                        let upgrade_params = preferred_split_key_kdf_params();
                        let pw_for_kdf = password.clone();
                        let derive_res = client
                            .runtime()
                            .spawn_blocking(move || {
                                derive_split_key(pw_for_kdf.as_str(), &fresh_salt, &upgrade_params)
                            })
                            .await;
                        let boot = match derive_res {
                            Ok(Ok(bundle)) => Some(PendingAuthVaultBootstrap::SplitKeyV2 {
                                split_kek: bundle.vault_kek.clone(),
                                auth_salt_b64: bundle.auth_salt_b64.clone(),
                                kdf_params: bundle.kdf_params,
                                legacy_upgrade_password: Some(password),
                                is_new_registration: false,
                            }),
                            _ => {
                                drop(password);
                                None
                            }
                        };
                        (login_res, boot)
                    } else {
                        drop(password);
                        (login_res, None)
                    }
                }
                Err(HttpClientError::Api { status: 404 | 405, .. }) => {
                    let still_current = weak_wizard
                        .update(app, |w, _| {
                            w.is_auth_request_current(
                                req_gen,
                                &client,
                                &expected_server_url,
                                expected_client_epoch,
                            )
                        })
                        .unwrap_or(false);
                    if !still_current {
                        drop(password);
                        return;
                    }
                    let req = LoginRequest {
                        username,
                        password: password.as_str().to_string(),
                        device_name: "GPUI Desktop Client".to_string(),
                    };
                    drop(password);
                    (client.http_client.login_with_2fa(&req).await, None)
                }
                Err(err) => {
                    drop(password);
                    (Err(err), None)
                }
            };
            let _ = weak_wizard.update(app, |wizard, cx| {
                wizard.apply_auth_step_outcome_fenced(
                    req_gen,
                    &client,
                    &expected_server_url,
                    expected_client_epoch,
                    res,
                    pending_bootstrap,
                    |err| match err {
                        HttpClientError::Unauthorized(_) => {
                            "Invalid username or password (401)".to_string()
                        }
                        other => other.to_string(),
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    pub fn submit_register(&mut self, cx: &mut Context<Self>) {
        let username = self.username_input.trim().to_string();
        let password = Zeroizing::new(self.password_input.clone());
        let first_name = if self.first_name_input.trim().is_empty() {
            username.clone()
        } else {
            self.first_name_input.trim().to_string()
        };
        if username.is_empty() || password.is_empty() {
            self.login_error = Some("Username and password cannot be empty".to_string());
            cx.notify();
            return;
        }
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        let req_gen = self.auth_request_generation;
        self.is_authenticating = true;
        self.login_error = None;
        self.pending_vault_bootstrap = None;
        cx.notify();

        let client = self.client.clone();
        let expected_server_url = client.config.server_url.clone();
        let expected_client_epoch = client.session_epoch();
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_current = weak_wizard
                .update(app, |w, _| {
                    w.is_auth_request_current(
                        req_gen,
                        &client,
                        &expected_server_url,
                        expected_client_epoch,
                    )
                })
                .unwrap_or(false);
            if !still_current {
                drop(password);
                return;
            }
            let salt_b64 = generate_split_key_salt_b64();
            let kdf_params = preferred_split_key_kdf_params();
            let derive_res = client
                .runtime()
                .spawn_blocking(move || {
                    let out = derive_split_key(password.as_str(), &salt_b64, &kdf_params);
                    drop(password);
                    out
                })
                .await;
            let (res, pending_bootstrap) = match derive_res {
                Ok(Ok(bundle)) => {
                    let still_current = weak_wizard
                        .update(app, |w, _| {
                            w.is_auth_request_current(
                                req_gen,
                                &client,
                                &expected_server_url,
                                expected_client_epoch,
                            )
                        })
                        .unwrap_or(false);
                    if !still_current {
                        return;
                    }
                    let req = SplitKeyRegisterRequest {
                        username: username.clone(),
                        password: None,
                        first_name,
                        last_name: None,
                        device_name: "GPUI Desktop Client".to_string(),
                        auto_welcome: false,
                        auth_version: Some(2),
                        auth_salt_b64: Some(bundle.auth_salt_b64.clone()),
                        auth_verifier_b64: Some(bundle.auth_verifier_b64.as_str().to_string()),
                        kdf_params: Some(bot_kdf_to_proto(bundle.kdf_params)),
                    };
                    let reg_res = client
                        .http_client
                        .register_split_key(&req)
                        .await
                        .map(auth_from_proto);
                    let boot = PendingAuthVaultBootstrap::SplitKeyV2 {
                        split_kek: bundle.vault_kek.clone(),
                        auth_salt_b64: bundle.auth_salt_b64.clone(),
                        kdf_params: bundle.kdf_params,
                        legacy_upgrade_password: None,
                        is_new_registration: true,
                    };
                    (reg_res, Some(boot))
                }
                Ok(Err(e)) => (
                    Err(HttpClientError::Api {
                        status: 400,
                        message: format!("Split-Key derivation failed: {e}"),
                    }),
                    None,
                ),
                Err(e) => (
                    Err(HttpClientError::Api {
                        status: 500,
                        message: format!("Split-Key derivation task failed: {e}"),
                    }),
                    None,
                ),
            };
            let _ = weak_wizard.update(app, |wizard, cx| {
                wizard.apply_auth_result_fenced(
                    req_gen,
                    &client,
                    &expected_server_url,
                    expected_client_epoch,
                    res,
                    pending_bootstrap,
                    |err| match err {
                        HttpClientError::Conflict(_) => {
                            format!("Username '{}' is already registered (409)", username)
                        }
                        other => other.to_string(),
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    pub fn switch_auth_tab(&mut self, tab: AuthWizardTab, cx: &mut Context<Self>) {
        if self.auth_wizard_tab == tab
            && !(tab == AuthWizardTab::AlipayQr && self.qr_mode != LoginQrMode::AlipayQr)
            && !(tab == AuthWizardTab::QrPairing && self.qr_mode != LoginQrMode::DeviceQr)
        {
            return;
        }
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);
        self.is_authenticating = false;
        self.is_sending_email_code = false;
        self.is_sending_phone_code = false;
        self.pending_vault_bootstrap = None;
        self.country_picker_open = false;
        self.active_field_selected_all = false;
        self.auth_wizard_tab = tab;
        self.login_error = None;
        self.ime.clear_ime_state();
        match tab {
            AuthWizardTab::PasswordLogin => {
                self.login_step = LoginWizardStep::Start;
                self.right_form_tab = AuthWizardTab::PasswordLogin;
                self.active_login_field = if self.is_register_mode {
                    LoginInputField::FirstName
                } else {
                    LoginInputField::Username
                };
            }
            AuthWizardTab::PhoneOtp => {
                self.login_step = LoginWizardStep::Start;
                self.right_form_tab = AuthWizardTab::PhoneOtp;
                self.active_login_field = LoginInputField::PhoneNumber;
            }
            AuthWizardTab::EmailRegister => {
                self.login_step = LoginWizardStep::Start;
                self.right_form_tab = AuthWizardTab::EmailRegister;
                self.active_login_field = LoginInputField::Email;
            }
            AuthWizardTab::AlipayQr => {
                self.login_step = LoginWizardStep::Start;
                self.qr_mode = LoginQrMode::AlipayQr;
                self.start_alipay_flow(cx);
            }
            AuthWizardTab::QrPairing => {
                self.login_step = LoginWizardStep::Start;
                self.qr_mode = LoginQrMode::DeviceQr;
                self.start_device_qr_pair_flow(cx);
            }
            AuthWizardTab::Passkey => {
                self.open_passkey_step(cx);
                return;
            }
            AuthWizardTab::TwoFactorPassword => {
                self.login_step = LoginWizardStep::TwoFactorPassword;
            }
        }
        cx.notify();
    }

    pub fn apply_custom_server_url(&mut self, cx: &mut Context<Self>) {
        let raw = self.server_url_draft.trim().to_string();
        if raw.is_empty() {
            self.ime.clear_ime_state();
            self.editing_server_url = false;
            self.active_field_selected_all = false;
            cx.notify();
            return;
        }
        let normalized = ClientConfig::save_server_url(&raw)
            .unwrap_or_else(|_| ClientConfig::normalize_url(&raw));
        let cache_dir = self.client.local_store.cache_dir().map(|p| p.to_path_buf());
        self.client.local_store.clear_all();
        self.client.clear_session();
        let mut new_cfg = self.client.config.clone();
        new_cfg.server_url = normalized.clone();
        let next_client = Arc::new(match cache_dir {
            Some(dir) => TelegramClient::open_with_dir(new_cfg.clone(), dir)
                .unwrap_or_else(|_| TelegramClient::new(new_cfg)),
            None => TelegramClient::new(new_cfg),
        });
        next_client
            .ws_transport
            .set_max_reconnect_attempts(next_client.config.max_reconnect_attempts);
        self.client = next_client;
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        self.email_cooldown_generation = self.email_cooldown_generation.wrapping_add(1);
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);
        self.phone_cooldown_generation = self.phone_cooldown_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.is_authenticating = false;
        self.pending_vault_bootstrap = None;
        self.clear_two_factor_state();
        self.alipay_is_loading = false;
        self.alipay_attempt_id = None;
        self.alipay_auth_url = None;
        self.alipay_qr_payload = None;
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
        self.server_url_draft = normalized.clone();
        self.ime.clear_ime_state();
        self.editing_server_url = false;
        self.server_settings_expanded = false;
        self.server_settings_dismissed = false;
        self.active_field_selected_all = false;
        self.login_error = None;
        cx.emit(AuthWizardEvent::ServerUrlApplied(normalized.clone()));
        cx.emit(AuthWizardEvent::Toast {
            message: self.loc(
                &format!("已切换服务器: {}", normalized),
                &format!("Server URL updated: {}", normalized),
            ),
            duration_ms: 2000,
        });
        if self.modal_is_open || self.auth_wizard_tab == AuthWizardTab::AlipayQr {
            match self.qr_mode {
                LoginQrMode::AlipayQr => self.start_alipay_flow(cx),
                LoginQrMode::DeviceQr => self.start_device_qr_pair_flow(cx),
            }
        } else {
            cx.notify();
        }
    }

    pub fn open_alipay_browser_url(url: &str) -> bool {
        crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(url).is_ok()
    }

    pub fn open_alipay_web_auth(&mut self, cx: &mut Context<Self>) {
        if self.alipay_is_loading {
            return;
        }
        if let Some(url) = self.alipay_auth_url.clone() {
            if !Self::open_alipay_browser_url(&url) {
                cx.emit(AuthWizardEvent::Toast {
                    message: self.loc(
                        "无法打开系统浏览器，请使用支付宝 App 扫码",
                        "Unable to open browser, please scan QR with Alipay",
                    ),
                    duration_ms: 2200,
                });
            }
            cx.notify();
        } else {
            self.start_alipay_flow(cx);
        }
    }

    pub fn start_alipay_flow(&mut self, cx: &mut Context<Self>) {
        self.qr_mode = LoginQrMode::AlipayQr;
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.qr_pair_is_loading = false;
        self.alipay_is_loading = true;
        self.alipay_status_text = self.loc(
            "正在获取支付宝登录二维码...",
            "Fetching Alipay login QR code...",
        );
        self.alipay_attempt_id = None;
        self.alipay_auth_url = None;
        self.alipay_qr_payload = None;
        self.alipay_poll_generation += 1;
        let poll_gen = self.alipay_poll_generation;

        let client = self.client.clone();
        let expected_epoch = client.session_epoch();
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let start_ok = weak_wizard
                .update(app, |wizard, _| {
                    !wizard.is_authenticated
                        && wizard.alipay_poll_generation == poll_gen
                        && wizard.qr_mode == LoginQrMode::AlipayQr
                        && wizard.login_step != LoginWizardStep::TwoFactorPassword
                        && wizard.login_step != LoginWizardStep::Passkey
                        && std::sync::Arc::ptr_eq(&wizard.client, &client)
                        && wizard.client.is_same_session_epoch(expected_epoch)
                })
                .unwrap_or(false);
            if !start_ok {
                return;
            }
            let start_res = client.http_client.alipay_start().await;
            let mut launched_attempt_id: Option<String> = None;
            let ok = weak_wizard
                .update(app, |wizard, cx| {
                    if wizard.is_authenticated
                        || wizard.alipay_poll_generation != poll_gen
                        || wizard.qr_mode != LoginQrMode::AlipayQr
                        || wizard.login_step == LoginWizardStep::TwoFactorPassword
                        || wizard.login_step == LoginWizardStep::Passkey
                        || !std::sync::Arc::ptr_eq(&wizard.client, &client)
                        || !wizard.client.is_same_session_epoch(expected_epoch)
                    {
                        return false;
                    }
                    wizard.alipay_is_loading = false;
                    match start_res {
                        Ok(resp) => {
                            let att_id = resp.attempt_id.clone();
                            launched_attempt_id = Some(att_id.clone());
                            wizard.alipay_attempt_id = Some(att_id);
                            wizard.alipay_auth_url = Some(resp.login_url.clone());
                            wizard.alipay_qr_payload = Some(resp.login_url.clone());
                            wizard.alipay_status_text = wizard.loc(
                                "打开「支付宝」扫一扫快速登录",
                                "Scan with Alipay app to sign in",
                            );
                            cx.notify();
                            true
                        }
                        Err(_) => {
                            wizard.alipay_status_text = wizard.loc(
                                "二维码加载失败，点击刷新",
                                "Failed to load QR — click to refresh",
                            );
                            cx.notify();
                            false
                        }
                    }
                })
                .unwrap_or(false);

            if ok {
                if let Some(att_id) = launched_attempt_id {
                    loop {
                        let _ = client.runtime().spawn(async {
                            tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
                        }).await;

                        let should_continue = weak_wizard
                            .update(app, |w, _| {
                                w.alipay_poll_generation == poll_gen
                                    && w.qr_mode == LoginQrMode::AlipayQr
                                    && w.login_step != LoginWizardStep::TwoFactorPassword
                                    && w.login_step != LoginWizardStep::Passkey
                                    && !w.is_authenticated
                                    && std::sync::Arc::ptr_eq(&w.client, &client)
                                    && w.client.is_same_session_epoch(expected_epoch)
                                    && w.alipay_attempt_id.as_deref() == Some(&att_id)
                            })
                            .unwrap_or(false);
                        if !should_continue {
                            break;
                        }

                        let poll_res = client.http_client.alipay_poll(&att_id).await;
                        let done = weak_wizard
                            .update(app, |wizard, cx| {
                                if wizard.is_authenticated
                                    || wizard.alipay_poll_generation != poll_gen
                                    || wizard.qr_mode != LoginQrMode::AlipayQr
                                    || wizard.login_step == LoginWizardStep::TwoFactorPassword
                                    || wizard.login_step == LoginWizardStep::Passkey
                                    || !std::sync::Arc::ptr_eq(&wizard.client, &client)
                                    || !wizard.client.is_same_session_epoch(expected_epoch)
                                {
                                    return true;
                                }
                                let Ok(poll) = poll_res else {
                                    return false;
                                };
                                if poll.is_completed() {
                                    if let Some(session) = poll.session {
                                        wizard.pending_vault_bootstrap =
                                            Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly);
                                        wizard.emit_authenticated(session, cx);
                                        return true;
                                    } else if let Some(token) = poll.token {
                                        let u_ref = poll.user.as_ref();
                                        let auth = AuthResponse {
                                            user_id: poll.user_id.or_else(|| u_ref.map(|u| u.user_id)).unwrap_or(100003),
                                            username: poll.username.or_else(|| u_ref.and_then(|u| u.username.clone())).unwrap_or_else(|| "alipay_user".to_string()),
                                            session_id: format!("sess_alipay_{}", att_id),
                                            token,
                                            first_name: u_ref.map(|u| u.first_name.clone()).or_else(|| Some("支付宝用户".to_string())),
                                            created_at: None,
                                            expires_at: None,
                                        };
                                        wizard.pending_vault_bootstrap =
                                            Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly);
                                        wizard.emit_authenticated(auth, cx);
                                        return true;
                                    }
                                } else if poll.is_cancelled() {
                                    wizard.alipay_status_text = wizard.loc(
                                        "已取消支付宝授权，点击刷新重试",
                                        "Alipay sign-in cancelled — click to refresh",
                                    );
                                    cx.notify();
                                    return true;
                                } else if poll.is_failed() {
                                    wizard.alipay_status_text = poll
                                        .message
                                        .filter(|m| !m.trim().is_empty())
                                        .unwrap_or_else(|| {
                                            wizard.loc(
                                                "支付宝授权未完成，点击刷新重试",
                                                "Alipay sign-in failed — click to refresh",
                                            )
                                        });
                                    cx.notify();
                                    return true;
                                } else if poll.is_expired() {
                                    wizard.alipay_status_text = wizard.loc(
                                        "二维码已失效，点击刷新",
                                        "QR Code expired — click to refresh",
                                    );
                                    cx.notify();
                                    return true;
                                }
                                false
                            })
                            .unwrap_or(true);
                        if done {
                            break;
                        }
                    }
                }
            }
        })
        .detach();
    }

    pub fn simulate_alipay_scan(&mut self, cx: &mut Context<Self>) {
        if !Self::is_dev_alipay_simulate_enabled() {
            self.login_error = Some(self.loc(
                "模拟扫码仅在显式开启调试开关时可用",
                "Simulated scan is disabled outside explicit debug mode",
            ));
            cx.notify();
            return;
        }
        let Some(attempt_id) = self.alipay_attempt_id.clone() else {
            return;
        };
        self.alipay_status_text =
            self.loc("正在模拟扫码授权...", "Simulating scan authorization...");
        cx.notify();

        let client = self.client.clone();
        let expected_epoch = client.session_epoch();
        let poll_gen = self.alipay_poll_generation;
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_valid = weak_wizard
                .update(app, |wizard, _| {
                    !wizard.is_authenticated
                        && wizard.alipay_poll_generation == poll_gen
                        && std::sync::Arc::ptr_eq(&wizard.client, &client)
                        && wizard.client.is_same_session_epoch(expected_epoch)
                        && wizard.alipay_attempt_id.as_deref() == Some(&attempt_id)
                })
                .unwrap_or(false);
            if !still_valid {
                return;
            }
            let sim_res = client.http_client.alipay_simulate_scan(&attempt_id).await;
            let _ = weak_wizard.update(app, |wizard, cx| {
                if wizard.is_authenticated
                    || wizard.alipay_poll_generation != poll_gen
                    || !std::sync::Arc::ptr_eq(&wizard.client, &client)
                    || !wizard.client.is_same_session_epoch(expected_epoch)
                    || wizard.alipay_attempt_id.as_deref() != Some(&attempt_id)
                {
                    return;
                }
                match sim_res {
                    Ok(_) => {
                        wizard.alipay_status_text = wizard.loc(
                            "模拟授权成功，正在同步会话...",
                            "Authorization approved, completing login...",
                        );
                        cx.notify();
                    }
                    Err(err) => {
                        wizard.login_error = Some(format!("模拟授权失败: {}", err));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn send_email_code(&mut self, cx: &mut Context<Self>) {
        let email = self.email_input.trim().to_string();
        if !validate_email_address(&email) {
            self.login_error =
                Some(self.loc("请输入有效的邮箱地址", "Please enter a valid email address"));
            cx.notify();
            return;
        }
        if self.email_code_cooldown > 0 || self.is_sending_email_code {
            return;
        }

        self.is_sending_email_code = true;
        self.login_error = None;
        self.email_send_generation = self.email_send_generation.wrapping_add(1);
        let send_gen = self.email_send_generation;
        cx.notify();

        let client = self.client.clone();
        let expected_epoch = client.session_epoch();
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_valid = weak_wizard
                .update(app, |wizard, _| {
                    !wizard.is_authenticated
                        && wizard.email_send_generation == send_gen
                        && (wizard.auth_wizard_tab == AuthWizardTab::EmailRegister
                            || wizard.right_form_tab == AuthWizardTab::EmailRegister)
                        && std::sync::Arc::ptr_eq(&wizard.client, &client)
                        && wizard.client.is_same_session_epoch(expected_epoch)
                })
                .unwrap_or(false);
            if !still_valid {
                return;
            }
            let res = client.http_client.email_send_code(&email).await;
            let _ = weak_wizard.update(app, |wizard, cx| {
                if wizard.is_authenticated
                    || wizard.email_send_generation != send_gen
                    || (wizard.auth_wizard_tab != AuthWizardTab::EmailRegister
                        && wizard.right_form_tab != AuthWizardTab::EmailRegister)
                    || !std::sync::Arc::ptr_eq(&wizard.client, &client)
                    || !wizard.client.is_same_session_epoch(expected_epoch)
                {
                    return;
                }
                wizard.is_sending_email_code = false;
                match res {
                    Ok(resp) => {
                        wizard.email_code_cooldown =
                            if resp.cooldown_seconds > 0 { resp.cooldown_seconds } else { 60 };
                        wizard.ime.clear_ime_state();
                        wizard.email_cooldown_generation =
                            wizard.email_cooldown_generation.wrapping_add(1);
                        let cd_gen = wizard.email_cooldown_generation;
                        wizard.active_login_field = LoginInputField::EmailCode;
                        wizard.login_error = None;
                        cx.emit(AuthWizardEvent::Toast {
                            message: wizard.loc(
                                "验证码已发送至您的邮箱",
                                "Verification code sent to your email",
                            ),
                            duration_ms: 2200,
                        });
                        cx.notify();

                        let cooldown = wizard.email_code_cooldown;
                        let timer_client = client.clone();
                        cx.spawn(async move |weak_timer: WeakEntity<Self>, timer_app: &mut AsyncApp| {
                            for _ in 0..cooldown {
                                let _ = timer_client
                                    .runtime()
                                    .spawn(async {
                                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                    })
                                    .await;
                                let should_continue = weak_timer
                                    .update(timer_app, |s, s_cx| {
                                        if s.is_authenticated
                                            || s.email_cooldown_generation != cd_gen
                                            || !std::sync::Arc::ptr_eq(&s.client, &timer_client)
                                            || !s.client.is_same_session_epoch(expected_epoch)
                                        {
                                            return false;
                                        }
                                        if s.email_code_cooldown > 0 {
                                            s.email_code_cooldown -= 1;
                                            s_cx.notify();
                                            s.email_code_cooldown > 0
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if !should_continue {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    Err(err) => {
                        wizard.login_error = Some(match err {
                            HttpClientError::Api { message, .. } => message,
                            other => other.to_string(),
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn submit_email_register(&mut self, cx: &mut Context<Self>) {
        let email = self.email_input.trim().to_string();
        let code = self.email_code_input.trim().to_string();
        let username = self.username_input.trim().to_string();
        let password = Zeroizing::new(self.password_input.clone());
        let first_name = if self.first_name_input.trim().is_empty() {
            username.clone()
        } else {
            self.first_name_input.trim().to_string()
        };

        if email.is_empty() || !email.contains('@') {
            self.login_error =
                Some(self.loc("请输入有效的邮箱地址", "Please enter a valid email address"));
        } else if code.len() < 4 {
            self.login_error =
                Some(self.loc("请输入收到的验证码", "Please enter the verification code"));
        } else if username.is_empty() || password.is_empty() {
            self.login_error =
                Some(self.loc("用户名和密码不能为空", "Username and password cannot be empty"));
        } else {
            self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
            let req_gen = self.auth_request_generation;
            self.is_authenticating = true;
            self.login_error = None;
            self.pending_vault_bootstrap = None;
            cx.notify();

            let client = self.client.clone();
            let expected_server_url = client.config.server_url.clone();
            let expected_client_epoch = client.session_epoch();
            cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
                let still_current = weak_wizard
                    .update(app, |w, _| {
                        w.is_auth_request_current(
                            req_gen,
                            &client,
                            &expected_server_url,
                            expected_client_epoch,
                        )
                    })
                    .unwrap_or(false);
                if !still_current {
                    drop(password);
                    return;
                }
                let salt_b64 = generate_split_key_salt_b64();
                let kdf_params = preferred_split_key_kdf_params();
                let derive_res = client
                    .runtime()
                    .spawn_blocking(move || {
                        let out = derive_split_key(password.as_str(), &salt_b64, &kdf_params);
                        drop(password);
                        out
                    })
                    .await;
                let (res, pending_bootstrap) = match derive_res {
                    Ok(Ok(bundle)) => {
                        let still_current = weak_wizard
                            .update(app, |w, _| {
                                w.is_auth_request_current(
                                    req_gen,
                                    &client,
                                    &expected_server_url,
                                    expected_client_epoch,
                                )
                            })
                            .unwrap_or(false);
                        if !still_current {
                            return;
                        }
                        let req = SplitKeyEmailRegisterRequest {
                            email,
                            code,
                            username,
                            password: None,
                            first_name,
                            last_name: None,
                            device_name: "GPUI Desktop Client".to_string(),
                            auth_version: Some(2),
                            auth_salt_b64: Some(bundle.auth_salt_b64.clone()),
                            auth_verifier_b64: Some(bundle.auth_verifier_b64.as_str().to_string()),
                            kdf_params: Some(bot_kdf_to_proto(bundle.kdf_params)),
                        };
                        let reg_res = client
                            .http_client
                            .email_register_split_key(&req)
                            .await
                            .map(auth_from_proto);
                        let boot = PendingAuthVaultBootstrap::SplitKeyV2 {
                            split_kek: bundle.vault_kek.clone(),
                            auth_salt_b64: bundle.auth_salt_b64.clone(),
                            kdf_params: bundle.kdf_params,
                            legacy_upgrade_password: None,
                            is_new_registration: true,
                        };
                        (reg_res, Some(boot))
                    }
                    Ok(Err(e)) => (
                        Err(HttpClientError::Api {
                            status: 400,
                            message: format!("Split-Key derivation failed: {e}"),
                        }),
                        None,
                    ),
                    Err(e) => (
                        Err(HttpClientError::Api {
                            status: 500,
                            message: format!("Split-Key derivation task failed: {e}"),
                        }),
                        None,
                    ),
                };
                let _ = weak_wizard.update(app, |wizard, cx| {
                    wizard.apply_auth_result_fenced(
                        req_gen,
                        &client,
                        &expected_server_url,
                        expected_client_epoch,
                        res,
                        pending_bootstrap,
                        |err| match err {
                            HttpClientError::Api { message, .. } => message,
                            other => other.to_string(),
                        },
                        cx,
                    );
                });
            })
            .detach();
            return;
        }
        cx.notify();
    }

    pub fn active_text_and_preedit(&self) -> (String, Option<String>) {
        if self.editing_server_url {
            return self.ime.text_and_preedit(self.server_url_draft.clone());
        }
        match self.login_step {
            LoginWizardStep::Start => {
                let committed = match self.active_login_field {
                    LoginInputField::Username => &self.username_input,
                    LoginInputField::Password => &self.password_input,
                    LoginInputField::FirstName => &self.first_name_input,
                    LoginInputField::Email => &self.email_input,
                    LoginInputField::EmailCode => &self.email_code_input,
                    LoginInputField::PhoneNumber => &self.phone_number,
                    LoginInputField::PhoneCode => &self.verification_code,
                };
                self.ime.text_and_preedit(committed.clone())
            }
            LoginWizardStep::Phone => (self.phone_number.clone(), None),
            LoginWizardStep::Code => (self.verification_code.clone(), None),
            LoginWizardStep::QrCode => (String::new(), None),
            LoginWizardStep::TwoFactorPassword => {
                self.ime.text_and_preedit(self.two_factor_password_input.clone())
            }
            LoginWizardStep::Passkey => self.ime.text_and_preedit(self.passkey_pin_input.clone()),
        }
    }

    fn is_active_field_masked(&self) -> bool {
        if self.editing_server_url {
            return false;
        }
        match self.login_step {
            LoginWizardStep::Start => {
                self.active_login_field == LoginInputField::Password
                    && !self.show_password_plaintext
            }
            LoginWizardStep::TwoFactorPassword => !self.show_two_factor_plaintext,
            LoginWizardStep::Passkey => !self.show_passkey_pin_plaintext,
            _ => false,
        }
    }

    fn active_field_filter_text(&self, next: String) -> String {
        if self.editing_server_url {
            return next;
        }
        match self.login_step {
            LoginWizardStep::Start => match self.active_login_field {
                LoginInputField::EmailCode | LoginInputField::PhoneCode => {
                    next.chars().filter(|c| c.is_ascii_digit()).take(6).collect()
                }
                LoginInputField::PhoneNumber => next
                    .chars()
                    .filter(|c| c.is_ascii_digit() || *c == ' ' || *c == '-')
                    .collect(),
                _ => next,
            },
            LoginWizardStep::Phone => next
                .chars()
                .filter(|c| c.is_ascii_digit() || *c == ' ' || *c == '-')
                .collect(),
            LoginWizardStep::Code => next.chars().filter(|c| c.is_ascii_digit()).take(6).collect(),
            LoginWizardStep::QrCode => String::new(),
            LoginWizardStep::TwoFactorPassword | LoginWizardStep::Passkey => next,
        }
    }

    fn set_active_field_text(&mut self, next: String, cx: &mut Context<Self>) -> bool {
        if !self.editing_server_url && self.login_step == LoginWizardStep::QrCode {
            return false;
        }
        let filtered = self.active_field_filter_text(next);
        if self.editing_server_url {
            self.server_url_draft = filtered;
            return true;
        }
        match self.login_step {
            LoginWizardStep::Start => {
                self.auth_wizard_tab = self.effective_right_form_tab();
                let field = self.active_login_field;
                match field {
                    LoginInputField::Password => {
                        self.password_input.zeroize();
                        self.password_input = filtered;
                    }
                    _ => {
                        *self.login_field_mut(field) = filtered;
                    }
                }
            }
            LoginWizardStep::Phone => {
                self.phone_number = filtered;
            }
            LoginWizardStep::Code => {
                self.verification_code = filtered;
                if self.verification_code.len() >= 6 {
                    self.submit_phone_verify(cx);
                }
            }
            LoginWizardStep::QrCode => return false,
            LoginWizardStep::TwoFactorPassword => {
                self.two_factor_password_input.zeroize();
                self.two_factor_password_input = filtered;
            }
            LoginWizardStep::Passkey => {
                self.passkey_pin_input.zeroize();
                self.passkey_pin_input = filtered;
            }
        }
        true
    }

    pub fn clear_active_field(&mut self, cx: &mut Context<Self>) {
        self.ime.clear_ime_state();
        self.active_field_selected_all = false;
        crate::components::ui::unified_input_force_reset(
            cx,
            crate::components::ui::ImeAnchorKey::AuthWizard,
        );
        if self.editing_server_url {
            self.server_url_draft.clear();
            cx.notify();
            return;
        }
        match self.login_step {
            LoginWizardStep::Start => self.clear_specific_login_field(self.active_login_field),
            LoginWizardStep::Phone => self.phone_number.clear(),
            LoginWizardStep::Code => self.verification_code.clear(),
            LoginWizardStep::QrCode => {}
            LoginWizardStep::TwoFactorPassword => self.two_factor_password_input.zeroize(),
            LoginWizardStep::Passkey => self.passkey_pin_input.zeroize(),
        }
        cx.notify();
    }

    pub fn insert_committed_text(&mut self, raw_text: &str, cx: &mut Context<Self>) {
        self.ime.clear_ime_state();
        let clean = sanitize_paste_text(raw_text, false);
        if clean.is_empty() {
            cx.notify();
            return;
        }
        if !self.editing_server_url && self.login_step == LoginWizardStep::QrCode {
            return;
        }
        let filtered_insert = self.active_field_filter_text(clean);
        if filtered_insert.is_empty() {
            cx.notify();
            return;
        }
        let mut buf = self.active_text_and_preedit().0;
        if self.active_field_selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                crate::components::ui::ImeAnchorKey::AuthWizard,
                &buf,
            );
            self.active_field_selected_all = false;
        }
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::AuthWizard,
            &mut buf,
            |st, text| st.insert_text(text, &filtered_insert),
        );
        if mutated {
            let final_buf = self.active_field_filter_text(buf);
            let _ = self.set_active_field_text(final_buf.clone(), cx);
            crate::components::ui::unified_input_with_mut(
                cx,
                crate::components::ui::ImeAnchorKey::AuthWizard,
                &final_buf,
                |st| st.reconcile(&final_buf),
            );
            crate::components::ui::notify_caret_activity();
        }
        cx.notify();
    }

    pub fn commit_replace_text_in_utf16_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        was_composing: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let pre_before = self.ime.ime_preedit.clone();
        self.ime.clear_ime_state();
        let clean = sanitize_paste_text(text, false);
        let filtered_insert = self.active_field_filter_text(clean);
        let mut buf = self.active_text_and_preedit().0;
        if self.active_field_selected_all {
            crate::components::ui::unified_input_select_all(
                cx,
                crate::components::ui::ImeAnchorKey::AuthWizard,
                &buf,
            );
            self.active_field_selected_all = false;
        }
        let mutated = crate::components::ui::unified_input_edit(
            cx,
            crate::components::ui::ImeAnchorKey::AuthWizard,
            &mut buf,
            |st, dst| {
                st.apply_ime_replace(
                    dst,
                    range_utf16,
                    &filtered_insert,
                    pre_before.as_deref(),
                    false,
                )
            },
        );
        if mutated {
            let final_buf = self.active_field_filter_text(buf);
            let _ = self.set_active_field_text(final_buf.clone(), cx);
            crate::components::ui::unified_input_with_mut(
                cx,
                crate::components::ui::ImeAnchorKey::AuthWizard,
                &final_buf,
                |st| st.reconcile(&final_buf),
            );
            crate::components::ui::notify_caret_activity();
            if was_composing && !filtered_insert.is_empty() {
                self.ime.mark_ime_committed();
            }
            cx.notify();
        }
        mutated
    }

    pub fn handle_non_char_key(
        &mut self,
        key: &str,
        is_shift: bool,
        is_alt: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if key == "escape" {
            if self.ime.ime_preedit.take().is_some() {
                self.ime.clear_commit_fence();
                cx.notify();
                return true;
            }
            if self.active_field_selected_all {
                self.active_field_selected_all = false;
                let buf = self.active_text_and_preedit().0;
                crate::components::ui::unified_input_with_mut(
                    cx,
                    crate::components::ui::ImeAnchorKey::AuthWizard,
                    &buf,
                    |st| st.clear_selection(),
                );
                cx.notify();
                return true;
            }
            if self.country_picker_open {
                self.country_picker_open = false;
                cx.notify();
                return true;
            }
            if self.editing_server_url || self.server_settings_expanded {
                self.ime.clear_ime_state();
                self.editing_server_url = false;
                self.server_settings_expanded = false;
                self.server_settings_dismissed = true;
                self.server_url_draft = self.client.config.server_url.clone();
                crate::components::ui::unified_input_force_reset(
                    cx,
                    crate::components::ui::ImeAnchorKey::AuthWizard,
                );
                cx.notify();
                return true;
            }
            if self.login_step == LoginWizardStep::TwoFactorPassword {
                self.cancel_two_factor_step(cx);
                return true;
            }
            if self.login_step == LoginWizardStep::Passkey {
                self.cancel_passkey_step(cx);
                return true;
            }
            self.request_close(cx);
            return true;
        }

        if self.editing_server_url || !self.is_authenticated {
            let can_unified_edit = self.editing_server_url || self.login_step != LoginWizardStep::QrCode;
            if can_unified_edit
                && matches!(
                    key,
                    "backspace" | "delete" | "left" | "right" | "home" | "end" | "space"
                )
            {
                if key == "backspace" && self.ime.ime_preedit.take().is_some() {
                    self.ime.clear_commit_fence();
                    cx.notify();
                    return true;
                }
                let mut buf = self.active_text_and_preedit().0;
                if self.active_field_selected_all {
                    crate::components::ui::unified_input_select_all(
                        cx,
                        crate::components::ui::ImeAnchorKey::AuthWizard,
                        &buf,
                    );
                    self.active_field_selected_all = false;
                }
                let out = crate::components::ui::unified_input_edit(
                    cx,
                    crate::components::ui::ImeAnchorKey::AuthWizard,
                    &mut buf,
                    |st, text| st.apply_non_char_key(text, key, is_shift, is_alt, false),
                );
                if out.handled {
                    self.ime.clear_commit_fence();
                    if out.mutated {
                        let final_buf = self.active_field_filter_text(buf);
                        let _ = self.set_active_field_text(final_buf.clone(), cx);
                        crate::components::ui::unified_input_with_mut(
                            cx,
                            crate::components::ui::ImeAnchorKey::AuthWizard,
                            &final_buf,
                            |st| st.reconcile(&final_buf),
                        );
                    }
                    crate::components::ui::notify_caret_activity();
                    cx.notify();
                    return true;
                }
            }
        }

        if self.editing_server_url {
            match key {
                "enter" => {
                    if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                        self.ime.clear_commit_fence();
                        self.insert_committed_text(&p, cx);
                    } else if self.ime.take_just_committed() {
                        cx.notify();
                    } else {
                        self.apply_custom_server_url(cx);
                    }
                    return true;
                }
                _ => return false,
            }
        }

        if self.is_authenticated {
            return false;
        }
        match self.login_step {
            LoginWizardStep::Start => match key {
                "enter" => {
                    self.active_field_selected_all = false;
                    if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                        self.insert_committed_text(&p, cx);
                    } else if self.ime.take_just_committed() {
                        cx.notify();
                    } else if self.auth_wizard_tab == AuthWizardTab::AlipayQr {
                        self.open_alipay_web_auth(cx);
                    } else if self.auth_wizard_tab == AuthWizardTab::QrPairing {
                        self.start_device_qr_pair_flow(cx);
                    } else if self.auth_wizard_tab == AuthWizardTab::EmailRegister {
                        self.submit_email_register(cx);
                    } else if self.auth_wizard_tab == AuthWizardTab::PhoneOtp {
                        if self.active_login_field == LoginInputField::PhoneNumber
                            && self.verification_code.trim().is_empty()
                            && self.phone_code_hash.is_none()
                        {
                            self.send_phone_code(cx);
                        } else {
                            self.submit_phone_verify(cx);
                        }
                    } else if self.auth_wizard_tab == AuthWizardTab::Passkey {
                        self.open_passkey_step(cx);
                    } else if self.is_register_mode {
                        self.submit_register(cx);
                    } else {
                        self.submit_login(cx);
                    }
                    true
                }
                "tab" => {
                    self.ime.clear_ime_state();
                    self.active_field_selected_all = false;
                    self.country_picker_open = false;
                    crate::components::ui::unified_input_force_reset(
                        cx,
                        crate::components::ui::ImeAnchorKey::AuthWizard,
                    );
                    let form_tab = self.effective_right_form_tab();
                    self.auth_wizard_tab = form_tab;
                    self.active_login_field = if is_shift {
                        prev_login_field(form_tab, self.active_login_field, self.is_register_mode)
                    } else {
                        next_login_field(form_tab, self.active_login_field, self.is_register_mode)
                    };
                    cx.notify();
                    true
                }
                _ => false,
            },
            LoginWizardStep::Phone => match key {
                "enter" => {
                    self.ime.clear_ime_state();
                    self.send_phone_code(cx);
                    true
                }
                _ => false,
            },
            LoginWizardStep::QrCode if key == "enter" => {
                self.start_device_qr_pair_flow(cx);
                true
            }
            LoginWizardStep::Code if key == "enter" => {
                self.submit_phone_verify(cx);
                true
            }
            LoginWizardStep::TwoFactorPassword => match key {
                "enter" => {
                    self.active_field_selected_all = false;
                    if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                        self.insert_committed_text(&p, cx);
                    } else if self.ime.take_just_committed() {
                        cx.notify();
                    } else {
                        self.submit_two_factor_password(cx);
                    }
                    true
                }
                _ => false,
            },
            LoginWizardStep::Passkey => match key {
                "enter" => {
                    self.active_field_selected_all = false;
                    if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
                        self.insert_committed_text(&p, cx);
                    } else if self.ime.take_just_committed() {
                        cx.notify();
                    } else {
                        self.submit_passkey_login(cx);
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub fn handle_shortcut_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        self.handle_shortcut_key_with_shift(key, false, cx)
    }

    pub fn handle_shortcut_key_with_shift(
        &mut self,
        key: &str,
        is_shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "d" => {
                cx.emit(AuthWizardEvent::ToggleTheme);
                return true;
            }
            "l" => {
                cx.emit(AuthWizardEvent::ToggleLanguage);
                return true;
            }
            "u" => {
                self.clear_active_field(cx);
                return true;
            }
            _ => {}
        }
        if matches!(
            key_lower.as_str(),
            "a" | "c" | "x" | "v" | "z" | "y" | "left" | "right" | "up" | "down" | "backspace" | "delete"
        ) {
            let masked = self.is_active_field_masked();
            let clip_text = if key_lower == "v" {
                cx.read_from_clipboard().and_then(|item| item.text())
            } else {
                None
            };
            let mut buf = self.active_text_and_preedit().0;
            if self.active_field_selected_all && key_lower != "a" {
                crate::components::ui::unified_input_select_all(
                    cx,
                    crate::components::ui::ImeAnchorKey::AuthWizard,
                    &buf,
                );
            }
            let outcome = crate::components::ui::unified_input_edit(
                cx,
                crate::components::ui::ImeAnchorKey::AuthWizard,
                &mut buf,
                |st, text| {
                    st.apply_shortcut(
                        text,
                        &key_lower,
                        is_shift,
                        masked,
                        false,
                        clip_text.as_deref(),
                    )
                },
            );
            if key_lower == "a" {
                self.active_field_selected_all = !buf.is_empty();
            } else if outcome.handled {
                self.active_field_selected_all = false;
            }
            if let Some(clip) = outcome.write_clipboard {
                cx.write_to_clipboard(ClipboardItem::new_string(clip));
            }
            if outcome.mutated {
                self.ime.clear_ime_state();
                let final_buf = self.active_field_filter_text(buf);
                let _ = self.set_active_field_text(final_buf.clone(), cx);
                crate::components::ui::unified_input_with_mut(
                    cx,
                    crate::components::ui::ImeAnchorKey::AuthWizard,
                    &final_buf,
                    |st| st.reconcile(&final_buf),
                );
            }
            if outcome.handled || matches!(key_lower.as_str(), "a" | "c" | "x" | "v") {
                crate::components::ui::notify_caret_activity();
                cx.notify();
                return true;
            }
        }
        false
    }

    pub fn handle_window_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            if self.handle_shortcut_key_with_shift(key, event.keystroke.modifiers.shift, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if self.handle_non_char_key(key, event.keystroke.modifiers.shift, event.keystroke.modifiers.alt, cx) {
            cx.stop_propagation();
        }
    }

    pub fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            self.handle_shortcut_key_with_shift(key, event.keystroke.modifiers.shift, cx);
            return;
        }
        if self.handle_non_char_key(key, event.keystroke.modifiers.shift, event.keystroke.modifiers.alt, cx) {
            return;
        }
        if key == "space" {
            self.insert_committed_text(" ", cx);
        } else if let Some(ref ch) = event.keystroke.key_char {
            self.insert_committed_text(ch, cx);
        }
    }
}

impl EntityInputHandler for AuthWizardView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (committed, preedit) = self.active_text_and_preedit();
        let full = crate::components::ui::unified_input_combined_text(
            cx,
            crate::components::ui::ImeAnchorKey::AuthWizard,
            &committed,
            preedit.as_deref(),
        );
        let start = utf16_offset_to_utf8(&full, range_utf16.start);
        let end = utf16_offset_to_utf8(&full, range_utf16.end).max(start);
        Some(full.get(start..end).unwrap_or("").to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (committed, preedit) = self.active_text_and_preedit();
        Some(crate::components::ui::unified_input_utf16_selection(
            cx,
            crate::components::ui::ImeAnchorKey::AuthWizard,
            &committed,
            preedit.as_deref(),
        ))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let (committed, preedit) = self.active_text_and_preedit();
        crate::components::ui::unified_input_marked_utf16_range(
            cx,
            crate::components::ui::ImeAnchorKey::AuthWizard,
            &committed,
            preedit.as_deref(),
        )
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.ime.ime_preedit.take().filter(|s| !s.is_empty()) {
            self.insert_committed_text(&p, cx);
            self.ime.mark_ime_committed();
            return;
        }
        self.ime.clear_ime_state();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_composing = self.ime.has_preedit();
        if range_utf16.is_some() || text.is_empty() {
            let _ = self.commit_replace_text_in_utf16_range(range_utf16, text, was_composing, cx);
            return;
        }
        self.insert_committed_text(text, cx);
        crate::components::ui::notify_caret_activity();
        if was_composing {
            self.ime.mark_ime_committed();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::components::ui::notify_caret_activity();
        if new_text.is_empty() {
            self.ime.clear_ime_state();
            cx.notify();
            return;
        }
        self.ime.ime_preedit = Some(new_text.to_string());
        self.ime.clear_commit_fence();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let container = crate::components::ui::effective_ime_container_bounds(element_bounds, window);
        let center_x = container.origin.x + container.size.width / 2.0;
        let center_y = container.origin.y + container.size.height / 2.0;
        let (committed, preedit) = self.active_text_and_preedit();
        let char_count = committed.chars().count() + preedit.as_deref().map_or(0, |p| p.chars().count());
        let caret_x = center_x - px(140.0) + px((char_count as f32 * 8.0).min(280.0));
        let fallback = Bounds::new(point(caret_x, center_y + px(10.0)), size(px(2.0), px(20.0)));
        Some(crate::components::ui::resolve_ime_bounds_for_window(
            window,
            crate::components::ui::ImeAnchorKey::AuthWizard,
            self.ime.has_preedit(),
            fallback,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let (committed, preedit) = self.active_text_and_preedit();
        Some(utf16_len(&committed) + preedit.as_deref().map_or(0, utf16_len))
    }
}
