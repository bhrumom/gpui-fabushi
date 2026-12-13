//! Advanced authentication workflows for `AuthWizardView`:
//! - `TD-F01`: Phone OTP send/resend cooldown & verification (with 2FA handoff, zero `debug_code` reliance)
//! - `TD-F02`: Device QR Pairing (`qr_pair_init`, 2s `qr_pair_poll`, `qr_pair_verify`, 2FA handoff)
//! - `TD-F03`: 2FA Cloud Password challenge (`verify_2fa` & `qr_pair_verify` with `SplitKeyV2` bootstrap preservation)
//! - `TD-F04`: Real P-256 WebAuthn Passkey login (`passkey_challenge` -> `sign_webauthn_assertion` -> `passkey_verify`)

use gpui::*;
use gpui_telegram_client::{
    client_auth::auth_from_proto, HttpClientError, PhoneSendCodeRequest,
    PhoneVerifyRequest, TwoFactorVerifyRequest,
};
use zeroize::{Zeroize as _, Zeroizing};

use crate::platform::mac::webauthn_mac::{
    probe_os_local_auth_capability, verify_os_device_owner, OsLocalAuthOutcome,
};

use super::auth_wizard_state::{
    AuthWizardEvent, AuthWizardTab, LoginInputField, LoginQrMode, LoginWizardStep,
    PasskeyCeremonyPhase, PendingAuthVaultBootstrap,
};
use super::auth_wizard_view::AuthWizardView;
use super::local_passkey_store::{
    find_local_credential_by_id, find_local_credential_for_login,
    list_local_credentials_for_server, remove_local_credential, sign_webauthn_assertion_verified,
    validate_passkey_pin, PasskeyProtectionMode, PasskeyVerificationInput,
};

impl AuthWizardView {
    /// Returns `true` ONLY in debug builds when `GPUI_ALLOW_ALIPAY_SIMULATE=1` is explicitly set.
    pub fn is_dev_alipay_simulate_enabled() -> bool {
        cfg!(debug_assertions) && std::env::var("GPUI_ALLOW_ALIPAY_SIMULATE").as_deref() == Ok("1")
    }

    pub fn clear_two_factor_state(&mut self) {
        self.two_factor_challenge_token = None;
        self.two_factor_hint = None;
        self.two_factor_qr_pair_token = None;
        self.two_factor_password_input.zeroize();
        self.pending_2fa_vault_bootstrap = None;
        self.show_two_factor_plaintext = false;
    }

    pub fn cancel_two_factor_step(&mut self, cx: &mut Context<Self>) {
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.is_authenticating = false;
        self.clear_two_factor_state();
        self.login_error = None;
        self.active_field_selected_all = false;
        self.ime.clear_ime_state();
        self.login_step = LoginWizardStep::Start;
        self.auth_wizard_tab = self.right_form_tab;
        if self.modal_is_open {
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

    pub fn submit_two_factor_password(&mut self, cx: &mut Context<Self>) {
        let password = Zeroizing::new(self.two_factor_password_input.clone());
        if password.is_empty() {
            self.login_error = Some(self.loc(
                "请输入两步验证云密码",
                "Please enter your Two-Step Verification cloud password",
            ));
            cx.notify();
            return;
        }
        let challenge_token = self.two_factor_challenge_token.clone();
        let qr_pair_token = self.two_factor_qr_pair_token.clone();
        if challenge_token.is_none() && qr_pair_token.is_none() {
            self.login_error = Some(self.loc(
                "两步验证会话已失效，请重新登录",
                "Two-Step Verification challenge expired. Please sign in again.",
            ));
            cx.notify();
            return;
        }

        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        let req_gen = self.auth_request_generation;
        self.is_authenticating = true;
        self.login_error = None;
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
            let res = if let Some(ct) = challenge_token {
                let req = TwoFactorVerifyRequest {
                    challenge_token: ct,
                    cloud_password: password.as_str().to_string(),
                    device_name: Some("GPUI Desktop Client".to_string()),
                };
                drop(password);
                client.http_client.verify_2fa(&req).await.map(auth_from_proto)
            } else if let Some(pt) = qr_pair_token {
                let verify_res = client
                    .http_client
                    .qr_pair_verify(&pt, Some(password.as_str()))
                    .await;
                drop(password);
                match verify_res {
                    Ok(resp) => match resp.session {
                        Some(sess) => Ok(auth_from_proto(sess)),
                        None => Err(HttpClientError::Unauthorized(
                            "QR pairing session missing auth payload".to_string(),
                        )),
                    },
                    Err(e) => Err(e),
                }
            } else {
                drop(password);
                Err(HttpClientError::Unauthorized(
                    "Missing 2FA challenge".to_string(),
                ))
            };

            let _ = weak_wizard.update(app, |wizard, cx| {
                if !wizard.is_auth_request_current(
                    req_gen,
                    &client,
                    &expected_server_url,
                    expected_client_epoch,
                ) {
                    return;
                }
                wizard.is_authenticating = false;
                match res {
                    Ok(auth) => {
                        let preserved = wizard
                            .pending_2fa_vault_bootstrap
                            .take()
                            .unwrap_or(PendingAuthVaultBootstrap::PasswordlessDeviceOnly);
                        wizard.clear_two_factor_state();
                        wizard.pending_vault_bootstrap = Some(preserved);
                        wizard.emit_authenticated(auth, cx);
                    }
                    Err(err) => {
                        wizard.two_factor_password_input.zeroize();
                        wizard.login_error = Some(match err {
                            HttpClientError::Unauthorized(_) => wizard.loc(
                                "两步验证云密码错误，请重试",
                                "Incorrect Two-Step Verification password",
                            ),
                            other => other.to_string(),
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub fn send_phone_code(&mut self, cx: &mut Context<Self>) {
        let digits: String = self
            .phone_number
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let cc = self.country_code.trim();
        let cc_prefix = if cc.starts_with('+') {
            cc.to_string()
        } else if cc.is_empty() {
            "+".to_string()
        } else {
            format!("+{}", cc)
        };
        let full_phone = format!("{}{}", cc_prefix, digits);
        let total_digits = full_phone.chars().filter(|c| c.is_ascii_digit()).count();
        if total_digits < 7 || total_digits > 20 {
            self.login_error = Some(self.loc(
                "请输入有效的手机号码（7-20位数字）",
                "Please enter a valid phone number (7-20 digits)",
            ));
            cx.notify();
            return;
        }
        if self.phone_code_cooldown > 0 || self.is_sending_phone_code {
            return;
        }

        self.is_sending_phone_code = true;
        self.login_error = None;
        self.phone_send_generation = self.phone_send_generation.wrapping_add(1);
        let send_gen = self.phone_send_generation;
        cx.notify();

        let client = self.client.clone();
        let expected_epoch = client.session_epoch();
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let still_valid = weak_wizard
                .update(app, |wizard, _| {
                    !wizard.is_authenticated
                        && wizard.phone_send_generation == send_gen
                        && std::sync::Arc::ptr_eq(&wizard.client, &client)
                        && wizard.client.is_same_session_epoch(expected_epoch)
                })
                .unwrap_or(false);
            if !still_valid {
                return;
            }
            let req = PhoneSendCodeRequest {
                phone: full_phone.clone(),
            };
            let res = client.http_client.phone_send_code(&req).await;
            let _ = weak_wizard.update(app, |wizard, cx| {
                if wizard.is_authenticated
                    || wizard.phone_send_generation != send_gen
                    || !std::sync::Arc::ptr_eq(&wizard.client, &client)
                    || !wizard.client.is_same_session_epoch(expected_epoch)
                {
                    return;
                }
                wizard.is_sending_phone_code = false;
                match res {
                    Ok(resp) => {
                        // Production rule: NEVER auto-fill or display resp.debug_code.
                        wizard.phone_code_hash = Some(resp.phone_code_hash);
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let cd = ((resp.resend_after_ms - now_ms).max(0) / 1000).clamp(1, 120) as u32;
                        wizard.phone_code_cooldown = if cd == 0 { 60 } else { cd };
                        wizard.phone_cooldown_generation =
                            wizard.phone_cooldown_generation.wrapping_add(1);
                        let cd_gen = wizard.phone_cooldown_generation;
                        wizard.verification_code.clear();
                        wizard.ime.clear_ime_state();
                        wizard.login_error = None;
                        wizard.active_field_selected_all = false;
                        wizard.country_picker_open = false;
                        if wizard.login_step == LoginWizardStep::Phone {
                            wizard.login_step = LoginWizardStep::Code;
                        } else {
                            wizard.login_step = LoginWizardStep::Start;
                            wizard.auth_wizard_tab = AuthWizardTab::PhoneOtp;
                            wizard.right_form_tab = AuthWizardTab::PhoneOtp;
                            wizard.active_login_field = LoginInputField::PhoneCode;
                        }
                        cx.emit(AuthWizardEvent::Toast {
                            message: wizard.loc(
                                "短信验证码已发送，请查收",
                                "Verification code sent via SMS",
                            ),
                            duration_ms: 2200,
                        });
                        cx.notify();

                        let cooldown = wizard.phone_code_cooldown;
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
                                            || s.phone_cooldown_generation != cd_gen
                                            || !std::sync::Arc::ptr_eq(&s.client, &timer_client)
                                            || !s.client.is_same_session_epoch(expected_epoch)
                                        {
                                            return false;
                                        }
                                        if s.phone_code_cooldown > 0 {
                                            s.phone_code_cooldown -= 1;
                                            s_cx.notify();
                                            s.phone_code_cooldown > 0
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
}

impl AuthWizardView {
    pub fn submit_phone_verify(&mut self, cx: &mut Context<Self>) {
        let code = self.verification_code.trim().to_string();
        if code.len() < 4 {
            self.login_error = Some(self.loc(
                "请输入您收到的短信验证码",
                "Please enter the SMS verification code",
            ));
            cx.notify();
            return;
        }
        let digits: String = self
            .phone_number
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let cc = self.country_code.trim();
        let cc_prefix = if cc.starts_with('+') {
            cc.to_string()
        } else {
            format!("+{}", cc)
        };
        let full_phone = format!("{}{}", cc_prefix, digits);
        let phone_code_hash = self.phone_code_hash.clone();

        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        let req_gen = self.auth_request_generation;
        self.is_authenticating = true;
        self.login_error = None;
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
                return;
            }
            let req = PhoneVerifyRequest {
                phone: full_phone,
                phone_code_hash,
                code,
                username: None,
                password: None,
                first_name: None,
                last_name: None,
                device_name: Some("GPUI Desktop Client".to_string()),
            };
            let res = client.http_client.phone_verify_with_2fa(&req).await;
            let _ = weak_wizard.update(app, |wizard, cx| {
                wizard.apply_auth_step_outcome_fenced(
                    req_gen,
                    &client,
                    &expected_server_url,
                    expected_client_epoch,
                    res,
                    Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly),
                    |err| match err {
                        HttpClientError::Unauthorized(_) => {
                            "Invalid verification code (401)".to_string()
                        }
                        other => other.to_string(),
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    pub fn start_device_qr_pair_flow(&mut self, cx: &mut Context<Self>) {
        self.ime.clear_ime_state();
        self.qr_mode = LoginQrMode::DeviceQr;
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.alipay_is_loading = false;
        if self.login_step == LoginWizardStep::TwoFactorPassword
            || self.login_step == LoginWizardStep::Passkey
        {
            self.login_step = LoginWizardStep::Start;
        }
        self.qr_pair_is_loading = true;
        self.qr_pair_token = None;
        self.qr_pair_url = None;
        self.qr_pair_expires_at_ms = 0;
        self.qr_pair_status_text = self.loc(
            "正在生成设备配对二维码...",
            "Generating device pairing QR...",
        );
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        let poll_gen = self.qr_pair_poll_generation;
        cx.notify();

        let client = self.client.clone();
        let expected_server_url = client.config.server_url.clone();
        let expected_epoch = client.session_epoch();
        cx.spawn(async move |weak_wizard: WeakEntity<Self>, app: &mut AsyncApp| {
            let init_res = client.http_client.qr_pair_init().await;
            let mut launched_token: Option<String> = None;
            let mut expires_at_ms: i64 = 0;
            let ok = weak_wizard
                .update(app, |wizard, cx| {
                    if wizard.is_authenticated
                        || wizard.qr_pair_poll_generation != poll_gen
                        || wizard.qr_mode != LoginQrMode::DeviceQr
                        || wizard.login_step == LoginWizardStep::TwoFactorPassword
                        || wizard.login_step == LoginWizardStep::Passkey
                        || !std::sync::Arc::ptr_eq(&wizard.client, &client)
                        || !wizard.client.is_same_session_epoch(expected_epoch)
                    {
                        return false;
                    }
                    wizard.qr_pair_is_loading = false;
                    match init_res {
                        Ok(resp) => {
                            launched_token = Some(resp.pair_token.clone());
                            expires_at_ms = resp.expires_at_ms;
                            wizard.qr_pair_token = Some(resp.pair_token);
                            wizard.qr_pair_url = Some(resp.qr_url);
                            wizard.qr_pair_expires_at_ms = resp.expires_at_ms;
                            wizard.qr_pair_status_text = wizard.loc(
                                "打开已登录的 Fabushi 扫一扫或粘贴配对码",
                                "Scan or paste code in Fabushi Settings → Devices",
                            );
                            cx.notify();
                            true
                        }
                        Err(_) => {
                            wizard.qr_pair_status_text =
                                wizard.loc("二维码加载失败，点击刷新", "Failed to load QR — click to refresh");
                            cx.notify();
                            false
                        }
                    }
                })
                .unwrap_or(false);

            if !ok {
                return;
            }
            let Some(pair_token) = launched_token else {
                return;
            };

            for _ in 0..150 {
                let _ = client
                    .runtime()
                    .spawn(async {
                        tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
                    })
                    .await;
                let still_active = weak_wizard
                    .update(app, |w, _| {
                        !w.is_authenticated
                            && w.qr_pair_poll_generation == poll_gen
                            && w.qr_mode == LoginQrMode::DeviceQr
                            && w.login_step != LoginWizardStep::TwoFactorPassword
                            && w.login_step != LoginWizardStep::Passkey
                            && std::sync::Arc::ptr_eq(&w.client, &client)
                            && w.client.is_same_session_epoch(expected_epoch)
                            && w.qr_pair_token.as_deref() == Some(pair_token.as_str())
                    })
                    .unwrap_or(false);
                if !still_active {
                    break;
                }
                if expires_at_ms > 0 && chrono::Utc::now().timestamp_millis() >= expires_at_ms {
                    let _ = weak_wizard.update(app, |w, cx| {
                        if w.qr_pair_poll_generation == poll_gen {
                            w.qr_pair_status_text = w.loc(
                                "二维码已过期，点击刷新",
                                "QR code expired — click to refresh",
                            );
                            cx.notify();
                        }
                    });
                    break;
                }
                let Ok(poll_resp) = client.http_client.qr_pair_poll(&pair_token).await else {
                    continue;
                };
                if poll_resp.status == "expired" {
                    let _ = weak_wizard.update(app, |w, cx| {
                        if w.qr_pair_poll_generation == poll_gen {
                            w.qr_pair_status_text = w.loc(
                                "二维码已过期，点击刷新",
                                "QR code expired — click to refresh",
                            );
                            cx.notify();
                        }
                    });
                    break;
                }
                if poll_resp.status == "confirmed" {
                    let verify_res = client.http_client.qr_pair_verify(&pair_token, None).await;
                    let _ = weak_wizard.update(app, |w, cx| {
                        if w.is_authenticated
                            || w.qr_pair_poll_generation != poll_gen
                            || !std::sync::Arc::ptr_eq(&w.client, &client)
                            || w.client.config.server_url != expected_server_url
                            || !w.client.is_same_session_epoch(expected_epoch)
                        {
                            return;
                        }
                        match verify_res {
                            Ok(v) => {
                                if let Some(sess) = v.session {
                                    w.pending_vault_bootstrap =
                                        Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly);
                                    w.emit_authenticated(auth_from_proto(sess), cx);
                                } else {
                                    w.login_error = Some(w.loc(
                                        "配对确认成功但未返回会话",
                                        "QR pairing confirmed without session payload",
                                    ));
                                    cx.notify();
                                }
                            }
                            Err(HttpClientError::Unauthorized(_)) => {
                                w.clear_two_factor_state();
                                w.two_factor_qr_pair_token = Some(pair_token.clone());
                                w.pending_2fa_vault_bootstrap =
                                    Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly);
                                w.login_error = None;
                                w.ime.clear_ime_state();
                                w.login_step = LoginWizardStep::TwoFactorPassword;
                                cx.notify();
                            }
                            Err(err) => {
                                w.login_error = Some(err.to_string());
                                cx.notify();
                            }
                        }
                    });
                    break;
                }
            }
        })
        .detach();
    }

    /// Opens the dedicated Passkey Sign-In Ceremony step (`LoginWizardStep::Passkey`) where the
    /// user explicitly sees available passkeys on this device, selects an account, and completes
    /// real User Verification (macOS Touch ID / System Password and/or Passkey PIN) before signing in.
    pub fn open_passkey_step(&mut self, cx: &mut Context<Self>) {
        self.country_picker_open = false;
        self.active_field_selected_all = false;
        self.editing_server_url = false;
        self.ime.clear_ime_state();
        self.login_error = None;
        self.passkey_pin_input.zeroize();
        self.show_passkey_pin_plaintext = false;
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.is_authenticating = false;

        // Pause background QR polling while on the focused Passkey ceremony step.
        self.alipay_poll_generation = self.alipay_poll_generation.wrapping_add(1);
        self.qr_pair_poll_generation = self.qr_pair_poll_generation.wrapping_add(1);
        self.alipay_is_loading = false;
        self.qr_pair_is_loading = false;

        let server_url = self.client.config.server_url.clone();
        let username_hint = self.username_input.trim().to_string();
        let creds = list_local_credentials_for_server(&self.app_root_dir, &server_url);
        let preferred = if let Some(ref cur_id) = self.passkey_selected_credential_id {
            creds
                .iter()
                .find(|c| &c.credential_id == cur_id)
                .map(|c| c.credential_id.clone())
        } else {
            None
        }
        .or_else(|| {
            find_local_credential_for_login(
                &self.app_root_dir,
                &server_url,
                (!username_hint.is_empty()).then_some(username_hint.as_str()),
            )
            .map(|c| c.credential_id.clone())
        });
        self.passkey_selected_credential_id = preferred;
        self.auth_wizard_tab = AuthWizardTab::Passkey;
        self.login_step = LoginWizardStep::Passkey;
        cx.notify();
    }

    pub fn cancel_passkey_step(&mut self, cx: &mut Context<Self>) {
        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        self.is_authenticating = false;
        self.passkey_pin_input.zeroize();
        self.show_passkey_pin_plaintext = false;
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.passkey_stale_credential_id = None;
        self.login_error = None;
        self.active_field_selected_all = false;
        self.ime.clear_ime_state();
        self.login_step = LoginWizardStep::Start;
        self.auth_wizard_tab = self.right_form_tab;
        if self.modal_is_open {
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

    pub fn select_passkey_credential(&mut self, credential_id: String, cx: &mut Context<Self>) {
        if self.is_authenticating {
            return;
        }
        self.passkey_selected_credential_id = Some(credential_id);
        self.passkey_pin_input.zeroize();
        self.login_error = None;
        self.passkey_stale_credential_id = None;
        self.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
        self.ime.clear_ime_state();
        cx.notify();
    }

    pub fn remove_stale_local_passkey(&mut self, credential_id: String, cx: &mut Context<Self>) {
        if self.is_authenticating {
            return;
        }
        let _ = remove_local_credential(&self.app_root_dir, &credential_id);
        self.passkey_stale_credential_id = None;
        self.login_error = None;
        self.passkey_pin_input.zeroize();
        let remaining =
            list_local_credentials_for_server(&self.app_root_dir, &self.client.config.server_url);
        self.passkey_selected_credential_id = remaining.first().map(|c| c.credential_id.clone());
        cx.emit(AuthWizardEvent::Toast {
            message: self.loc(
                "已移除本机失效的通行密钥",
                "Removed stale passkey from this device",
            ),
            duration_ms: 2200,
        });
        cx.notify();
    }

    /// Executes verified WebAuthn Passkey authentication ONLY from `LoginWizardStep::Passkey`.
    /// Never signs silently: enforces live OS User Verification (macOS Touch ID / System Password)
    /// and/or Passkey PIN verification according to the selected credential's protection mode.
    pub fn submit_passkey_login(&mut self, cx: &mut Context<Self>) {
        if self.login_step != LoginWizardStep::Passkey {
            self.open_passkey_step(cx);
            return;
        }
        if self.is_authenticating {
            return;
        }
        self.country_picker_open = false;
        self.active_field_selected_all = false;
        self.passkey_stale_credential_id = None;

        let server_url = self.client.config.server_url.clone();
        let app_root = self.app_root_dir.clone();
        let username_hint = self.username_input.trim().to_string();
        let cred = self
            .passkey_selected_credential_id
            .as_deref()
            .and_then(|cid| find_local_credential_by_id(&app_root, &server_url, cid))
            .or_else(|| {
                find_local_credential_for_login(
                    &app_root,
                    &server_url,
                    (!username_hint.is_empty()).then_some(username_hint.as_str()),
                )
            });

        let Some(cred) = cred else {
            self.login_error = Some(self.loc(
                "本机尚未为当前服务器绑定通行密钥，请先登录后在「设置 → 隐私与安全 → 通行密钥」中创建",
                "No passkey registered on this device for this server. Sign in and create one in Settings → Privacy & Security → Passkeys.",
            ));
            cx.notify();
            return;
        };
        self.passkey_selected_credential_id = Some(cred.credential_id.clone());

        let mode = cred.protection_mode();
        let os_cap = probe_os_local_auth_capability();
        let needs_os_auth = match mode {
            PasskeyProtectionMode::OsDeviceAuth | PasskeyProtectionMode::OsAndPin => true,
            PasskeyProtectionMode::LegacyUnprotected => os_cap.is_available(),
            PasskeyProtectionMode::PasskeyPin => false,
        };
        let needs_pin = match mode {
            PasskeyProtectionMode::PasskeyPin | PasskeyProtectionMode::OsAndPin => true,
            PasskeyProtectionMode::LegacyUnprotected => !os_cap.is_available(),
            PasskeyProtectionMode::OsDeviceAuth => false,
        };

        if needs_os_auth && !os_cap.is_available() {
            self.login_error = Some(self.loc(
                "该通行密钥绑定了系统身份验证保护，但当前系统无法调用生物识别/系统密码。请先用密码登录，再在「设置 → 通行密钥」中创建 PIN 保护密钥。",
                "This passkey requires native OS authentication, which is unavailable on this platform. Sign in with password and create a PIN-protected passkey in Settings → Passkeys.",
            ));
            cx.notify();
            return;
        }

        let pin_opt: Option<Zeroizing<String>> = if needs_pin {
            let entered = Zeroizing::new(self.passkey_pin_input.clone());
            if entered.is_empty() {
                self.login_error = Some(if mode.is_legacy() {
                    self.loc(
                        "此通行密钥为旧版未加密格式，请设置 4 位以上验证 PIN 完成安全升级后登录",
                        "This legacy passkey is unencrypted. Enter a 4+ character PIN to protect it before signing in.",
                    )
                } else {
                    self.loc(
                        "请输入通行密钥 PIN 以验证身份",
                        "Please enter your Passkey PIN to verify your identity",
                    )
                });
                cx.notify();
                return;
            }
            if mode.is_legacy() {
                if let Err(msg) = validate_passkey_pin(entered.as_str(), self.is_chinese_locale) {
                    self.login_error = Some(msg);
                    cx.notify();
                    return;
                }
            }
            Some(entered)
        } else {
            None
        };

        self.auth_request_generation = self.auth_request_generation.wrapping_add(1);
        let req_gen = self.auth_request_generation;
        self.is_authenticating = true;
        self.login_error = None;
        self.passkey_ceremony_phase = if needs_os_auth {
            PasskeyCeremonyPhase::AwaitingOsVerification
        } else {
            PasskeyCeremonyPhase::SigningAndVerifying
        };
        cx.notify();

        let client = self.client.clone();
        let expected_server_url = server_url;
        let expected_client_epoch = client.session_epoch();
        let is_zh = self.is_chinese_locale;
        let account_label = if !cred.username.trim().is_empty() {
            format!("@{}", cred.username.trim())
        } else if cred.user_id > 0 {
            format!("UID #{}", cred.user_id)
        } else {
            "Fabushi".to_string()
        };
        let prompt_reason = if is_zh {
            format!(
                "验证身份以使用通行密钥「{}」登录 Fabushi 账号 {}",
                cred.device_name, account_label
            )
        } else {
            format!(
                "Verify your identity to sign in to Fabushi ({}) with passkey \"{}\"",
                account_label, cred.device_name
            )
        };
        let cred_id = cred.credential_id.clone();
        let cred_username = cred.username.clone();
        let cred_device_name = cred.device_name.clone();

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
                drop(pin_opt);
                return;
            }

            let mut os_verified = false;
            if needs_os_auth {
                match verify_os_device_owner(&prompt_reason, false).await {
                    OsLocalAuthOutcome::Verified => {
                        os_verified = true;
                    }
                    OsLocalAuthOutcome::Cancelled => {
                        drop(pin_opt);
                        let _ = weak_wizard.update(app, |wizard, cx| {
                            if !wizard.is_auth_request_current(
                                req_gen,
                                &client,
                                &expected_server_url,
                                expected_client_epoch,
                            ) {
                                return;
                            }
                            wizard.is_authenticating = false;
                            wizard.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
                            wizard.login_error = Some(wizard.loc(
                                "已取消系统身份验证，未登录",
                                "System identity verification cancelled — not signed in",
                            ));
                            cx.notify();
                        });
                        return;
                    }
                    OsLocalAuthOutcome::Unavailable(msg) | OsLocalAuthOutcome::Failed(msg) => {
                        drop(pin_opt);
                        let _ = weak_wizard.update(app, |wizard, cx| {
                            if !wizard.is_auth_request_current(
                                req_gen,
                                &client,
                                &expected_server_url,
                                expected_client_epoch,
                            ) {
                                return;
                            }
                            wizard.is_authenticating = false;
                            wizard.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
                            wizard.login_error = Some(if wizard.is_chinese_locale {
                                format!("系统身份验证未通过：{msg}")
                            } else {
                                format!("System identity verification failed: {msg}")
                            });
                            cx.notify();
                        });
                        return;
                    }
                }
            }

            let still_current = weak_wizard
                .update(app, |w, cx| {
                    if !w.is_auth_request_current(
                        req_gen,
                        &client,
                        &expected_server_url,
                        expected_client_epoch,
                    ) {
                        return false;
                    }
                    w.passkey_ceremony_phase = PasskeyCeremonyPhase::SigningAndVerifying;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !still_current {
                drop(pin_opt);
                return;
            }

            let challenge_res = client
                .http_client
                .passkey_challenge(if cred_username.is_empty() {
                    None
                } else {
                    Some(cred_username.as_str())
                })
                .await;

            let auth_res = match challenge_res {
                Ok(ch_val) => {
                    let challenge = ch_val
                        .get("challenge")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let rp_id = ch_val
                        .get("rp_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("connect.ombhrum.com")
                        .to_string();
                    let app_root_bg = app_root.clone();
                    let cid_bg = cred_id.clone();
                    let pin_bg = pin_opt;
                    let sign_res = client
                        .runtime()
                        .spawn_blocking(move || {
                            let res = sign_webauthn_assertion_verified(
                                &app_root_bg,
                                &cid_bg,
                                &challenge,
                                &rp_id,
                                PasskeyVerificationInput {
                                    os_verified,
                                    pin: pin_bg.as_deref().map(String::as_str),
                                },
                            );
                            drop(pin_bg);
                            res
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("Passkey signing task error: {e}")));

                    match sign_res {
                        Ok(assertion) => client
                            .http_client
                            .passkey_verify(&assertion)
                            .await
                            .map(auth_from_proto),
                        Err(e) => Err(HttpClientError::Api {
                            status: 400,
                            message: e,
                        }),
                    }
                }
                Err(e) => {
                    drop(pin_opt);
                    Err(e)
                }
            };

            let _ = weak_wizard.update(app, |wizard, cx| {
                if !wizard.is_auth_request_current(
                    req_gen,
                    &client,
                    &expected_server_url,
                    expected_client_epoch,
                ) {
                    return;
                }
                wizard.is_authenticating = false;
                wizard.passkey_ceremony_phase = PasskeyCeremonyPhase::Ready;
                match auth_res {
                    Ok(auth) => {
                        wizard.passkey_pin_input.zeroize();
                        wizard.passkey_stale_credential_id = None;
                        wizard.pending_vault_bootstrap =
                            Some(PendingAuthVaultBootstrap::PasswordlessDeviceOnly);
                        cx.emit(AuthWizardEvent::Toast {
                            message: if wizard.is_chinese_locale {
                                format!("已通过通行密钥「{}」验证登录 {}", cred_device_name, account_label)
                            } else {
                                format!(
                                    "Verified and signed in as {} via \"{}\"",
                                    account_label, cred_device_name
                                )
                            },
                            duration_ms: 2600,
                        });
                        wizard.emit_authenticated(auth, cx);
                    }
                    Err(err) => {
                        wizard.passkey_pin_input.zeroize();
                        let raw = err.to_string();
                        let is_unknown_cred = raw.contains("unknown_credential")
                            || raw.contains("not registered");
                        if is_unknown_cred {
                            wizard.passkey_stale_credential_id = Some(cred_id.clone());
                            wizard.login_error = Some(wizard.loc(
                                "该通行密钥已在云端被移除或失效，无法用于登录。您可以点击下方移除本机残留密钥，或返回使用其他方式登录。",
                                "This passkey is no longer registered on the server. Remove the stale local key below or sign in another way.",
                            ));
                        } else {
                            wizard.login_error = Some(match err {
                                HttpClientError::Api { message, .. } => message,
                                HttpClientError::Unauthorized(m) => {
                                    if wizard.is_chinese_locale {
                                        format!("通行密钥验证未通过：{m}")
                                    } else {
                                        format!("Passkey verification failed: {m}")
                                    }
                                }
                                other => other.to_string(),
                            });
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}
