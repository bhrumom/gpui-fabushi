//! Async `IntegrationsClient` OAuth, Device Code, Key, External, Command, and Env connect flows
//! for [`ConnectProviderModal`] (`OC-F28`).

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::{Context, WeakEntity};
use gpui_telegram_client::{
    AttemptStateDto, CompleteOAuthRequest, ConnectExternalRequest, ConnectKeyRequest,
    CredentialSummaryDto, IntegrationConnectMethodKind, StartCommandRequest, StartOAuthRequest,
};
use opencode_core::{Attempt, ConnectEffect, ConnectEvent};

use crate::i18n::tr_str;

use super::forms::form_values_from_string_map;
use super::modal::{ConnectInputField, ConnectModalEvent, ConnectProviderModal};

const OAUTH_POLL_INTERVAL_MS: u64 = 1_500;
const COMMAND_POLL_INTERVAL_MS: u64 = 900;
const MAX_COMMAND_OUTPUT_LINES: usize = 200;

impl ConnectProviderModal {
    pub(super) fn dispatch_begin_connect(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        method_id: String,
        form_values: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(method) = self.current_method(&provider_id, &method_id).cloned() else {
            return;
        };
        let typed_fields = form_values_from_string_map(&method.fields, &form_values);
        let label = (!self.account_label_draft.trim().is_empty())
            .then(|| self.account_label_draft.trim().to_string());

        match method.kind {
            IntegrationConnectMethodKind::Key => {
                let prompt_label = method.label.clone();
                self.active_input = ConnectInputField::ManualEntry;
                let effects = self.machine.step(ConnectEvent::PromptInputRequired {
                    attempt,
                    prompt_label,
                });
                self.execute_effects(effects, cx);
            }
            IntegrationConnectMethodKind::OAuth => {
                let Some(client) = self.client.clone() else {
                    self.fail_attempt(
                        attempt,
                        provider_id,
                        "Integrations client is not connected to server".to_string(),
                        true,
                        cx,
                    );
                    return;
                };
                let is_remote = self.is_remote_server;
                let req = StartOAuthRequest {
                    method_id: Some(method_id.clone()),
                    label,
                    fields: typed_fields,
                    metadata: BTreeMap::new(),
                    activate: Some(true),
                    client_id: None,
                    start_loopback: Some(!is_remote),
                };
                let pid = provider_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                    let res = client.start_oauth(&pid, &req).await;
                    let _ = weak.update(app, |this, cx| match res {
                        Ok(started) => {
                            let url = if !started.authorize_url.is_empty() {
                                started.authorize_url.clone()
                            } else {
                                started.url.clone()
                            };
                            this.waiting_instructions = started.instructions.clone();
                            this.waiting_verification_uri = started.verification_uri.clone();
                            this.waiting_is_command = false;
                            let paste_supported = started.paste_supported || started.paste;
                            let attempt_id = started.attempt_id.clone();
                            let effects = this.machine.step(ConnectEvent::OauthStarted {
                                attempt,
                                provider_id: pid.clone(),
                                attempt_id: attempt_id.clone(),
                                url,
                                user_code: started.user_code.clone(),
                                paste_supported,
                                is_remote: this.is_remote_server,
                            });
                            this.paste_drawer_expanded = this.machine.should_auto_expand_paste();
                            let orphaned = effects.iter().any(|e| {
                                matches!(e, ConnectEffect::CancelOrphanAttempt { .. })
                            });
                            this.execute_effects(effects, cx);
                            if !orphaned {
                                this.start_oauth_poll_loop(attempt, pid, attempt_id, cx);
                            }
                            cx.notify();
                        }
                        Err(err) => {
                            this.fail_attempt(attempt, pid, err.to_string(), true, cx);
                        }
                    });
                })
                .detach();
            }
            IntegrationConnectMethodKind::External => {
                let Some(client) = self.client.clone() else {
                    self.fail_attempt(
                        attempt,
                        provider_id,
                        "Integrations client is not connected to server".to_string(),
                        true,
                        cx,
                    );
                    return;
                };
                let req = ConnectExternalRequest {
                    method_id: Some(method_id),
                    label,
                    fields: typed_fields,
                    metadata: BTreeMap::new(),
                    activate: Some(true),
                    base_url: None,
                    discover: Some(true),
                };
                let pid = provider_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                    let res = client.connect_external(&pid, &req).await;
                    let _ = weak.update(app, |this, cx| match res {
                        Ok(cred) => this.complete_attempt(attempt, pid, cred, cx),
                        Err(err) => this.fail_attempt(attempt, pid, err.to_string(), true, cx),
                    });
                })
                .detach();
            }
            IntegrationConnectMethodKind::Command => {
                let Some(client) = self.client.clone() else {
                    self.fail_attempt(
                        attempt,
                        provider_id,
                        "Integrations client is not connected to server".to_string(),
                        true,
                        cx,
                    );
                    return;
                };
                let req = StartCommandRequest {
                    method_id: Some(method_id),
                    label,
                    activate: Some(true),
                    metadata: BTreeMap::new(),
                };
                let pid = provider_id.clone();
                cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
                    let res = client.start_command(&pid, &req).await;
                    let _ = weak.update(app, |this, cx| match res {
                        Ok(started) => {
                            let status_msg = started
                                .message
                                .clone()
                                .unwrap_or_else(|| "Running authentication command…".to_string());
                            this.waiting_is_command = true;
                            this.push_command_output_line(status_msg.clone());
                            let attempt_id = started.attempt_id.clone();
                            let effects = this.machine.step(ConnectEvent::CommandStarted {
                                attempt,
                                provider_id: pid.clone(),
                                attempt_id: attempt_id.clone(),
                                status_message: status_msg,
                            });
                            let orphaned = effects.iter().any(|e| {
                                matches!(e, ConnectEffect::CancelOrphanAttempt { .. })
                            });
                            this.execute_effects(effects, cx);
                            if !orphaned {
                                match started.status {
                                    AttemptStateDto::Complete => {
                                        let cid = started
                                            .credential_id
                                            .unwrap_or_else(|| attempt_id.clone());
                                        this.finish_attempt_id(attempt, pid, cid, cx);
                                    }
                                    AttemptStateDto::Failed | AttemptStateDto::Expired => {
                                        this.fail_attempt(
                                            attempt,
                                            pid,
                                            started.message.unwrap_or_else(|| {
                                                "Command authentication failed".to_string()
                                            }),
                                            true,
                                            cx,
                                        );
                                    }
                                    AttemptStateDto::Pending => {
                                        this.start_command_poll_loop(attempt, pid, attempt_id, cx);
                                    }
                                }
                            }
                            cx.notify();
                        }
                        Err(err) => this.fail_attempt(attempt, pid, err.to_string(), true, cx),
                    });
                })
                .detach();
            }
            IntegrationConnectMethodKind::Env => {
                self.dispatch_env_refresh(attempt, provider_id, cx);
            }
        }
    }

    pub(super) fn dispatch_connect_key(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        method_id: String,
        api_key: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.fail_attempt(
                attempt,
                provider_id,
                "Integrations client is not connected to server".to_string(),
                true,
                cx,
            );
            return;
        };
        let label = (!self.account_label_draft.trim().is_empty())
            .then(|| self.account_label_draft.trim().to_string());
        let req = ConnectKeyRequest {
            key: api_key,
            method_id: Some(method_id),
            label,
            fields: self.form_answers.clone(),
            metadata: BTreeMap::new(),
            activate: Some(true),
        };
        let pid = provider_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.connect_key(&pid, &req).await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(cred) => {
                    this.manual_input_draft.clear();
                    this.complete_attempt(attempt, pid, cred, cx);
                }
                Err(err) => this.fail_attempt(attempt, pid, err.to_string(), true, cx),
            });
        })
        .detach();
    }

    /// Calls `POST /api/v1/integrations/{id}/connect/oauth/{attempt_id}/complete` with the user's
    /// pasted redirect URL or authorization code.
    pub fn complete_oauth_paste(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        attempt_id: String,
        redirect_url: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            let effects = self.machine.step(ConnectEvent::PasteRedirectRejected {
                attempt,
                message: "Integrations client is not connected to server".to_string(),
            });
            self.execute_effects(effects, cx);
            cx.notify();
            return;
        };
        let is_url = redirect_url.starts_with("http://") || redirect_url.starts_with("https://");
        let label = (!self.account_label_draft.trim().is_empty())
            .then(|| self.account_label_draft.trim().to_string());
        let req = CompleteOAuthRequest {
            redirect_url: is_url.then(|| redirect_url.clone()),
            code: (!is_url).then(|| redirect_url.clone()),
            input: Some(redirect_url),
            label,
            activate: Some(true),
        };
        let pid = provider_id.clone();
        let aid = attempt_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.complete_oauth(&pid, &aid, &req).await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(status) => match status.status {
                    AttemptStateDto::Complete => {
                        this.paste_redirect_draft.clear();
                        if let Some(cred) = status.credential {
                            this.complete_attempt(attempt, pid, cred, cx);
                        } else {
                            let cid = status.credential_id.unwrap_or_else(|| aid.clone());
                            this.finish_attempt_id(attempt, pid, cid, cx);
                        }
                    }
                    AttemptStateDto::Pending => {
                        let msg = status.message.unwrap_or_else(|| {
                            "Authorization still pending — check the pasted URL".to_string()
                        });
                        let effects = this.machine.step(ConnectEvent::PasteRedirectRejected {
                            attempt,
                            message: msg,
                        });
                        this.execute_effects(effects, cx);
                    }
                    AttemptStateDto::Failed | AttemptStateDto::Expired => {
                        let msg = status.message.unwrap_or_else(|| {
                            "OAuth authorization failed or expired".to_string()
                        });
                        this.fail_attempt(attempt, pid, msg, true, cx);
                    }
                },
                Err(err) => {
                    // Preserve ConnectState::Waiting and display inline paste validation error
                    // without dropping the modal (wrong state / malformed redirect resilience).
                    let effects = this.machine.step(ConnectEvent::PasteRedirectRejected {
                        attempt,
                        message: err.to_string(),
                    });
                    this.execute_effects(effects, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn dispatch_cancel_attempt(
        &mut self,
        provider_id: String,
        attempt_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let is_cmd = self.waiting_is_command;
        cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut gpui::AsyncApp| {
            if is_cmd {
                let _ = client.cancel_command(&provider_id, &attempt_id).await;
            } else {
                let _ = client.cancel_oauth(&provider_id, &attempt_id).await;
            }
        })
        .detach();
    }

    pub(super) fn dispatch_env_refresh(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.fail_attempt(
                attempt,
                provider_id,
                "Integrations client is not connected".to_string(),
                true,
                cx,
            );
            return;
        };
        let pid = provider_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| {
            let res = client.get_integration(&pid).await;
            let _ = weak.update(app, |this, cx| match res {
                Ok(view) => {
                    let has_env = view
                        .connections
                        .iter()
                        .any(|c| c.env_var.is_some() && !c.needs_auth);
                    if has_env {
                        let cred_id = view
                            .active_credential_id
                            .clone()
                            .unwrap_or_else(|| format!("env:{pid}"));
                        let effects = this.machine.step(ConnectEvent::RefreshCompleted {
                            attempt,
                            provider_id: pid.clone(),
                            credential_id: cred_id.clone(),
                        });
                        this.execute_effects(effects, cx);
                        this.pending_event = Some(ConnectModalEvent::Connected {
                            provider_id: pid,
                            credential_id: cred_id,
                        });
                        this.refresh_catalog(cx);
                    } else {
                        this.fail_attempt(
                            attempt,
                            pid,
                            tr_str(
                                &this.language_id,
                                "未检测到对应的环境变量，请在启动环境中设置后重试",
                                "Required environment variable not detected in server environment",
                            )
                            .to_string(),
                            true,
                            cx,
                        );
                    }
                    cx.notify();
                }
                Err(err) => this.fail_attempt(attempt, pid, err.to_string(), true, cx),
            });
        })
        .detach();
    }

    fn start_oauth_poll_loop(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        attempt_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.poll_generation = self.poll_generation.wrapping_add(1);
        let poll_gen = self.poll_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| loop {
            app.background_executor()
                .timer(Duration::from_millis(OAUTH_POLL_INTERVAL_MS))
                .await;
            let should_continue = weak
                .update(app, |this, _| {
                    this.poll_generation == poll_gen && this.machine.current_attempt() == attempt
                })
                .unwrap_or(false);
            if !should_continue {
                break;
            }
            let poll_res = client.poll_oauth(&provider_id, &attempt_id).await;
            let keep_polling = weak
                .update(app, |this, cx| {
                    if this.poll_generation != poll_gen || this.machine.current_attempt() != attempt {
                        return false;
                    }
                    match poll_res {
                        Ok(status) => match status.status {
                            AttemptStateDto::Pending => {
                                if let Some(msg) = status.message {
                                    this.waiting_instructions = msg;
                                    cx.notify();
                                }
                                true
                            }
                            AttemptStateDto::Complete => {
                                if let Some(cred) = status.credential {
                                    this.complete_attempt(attempt, provider_id.clone(), cred, cx);
                                } else {
                                    let cid = status
                                        .credential_id
                                        .unwrap_or_else(|| attempt_id.clone());
                                    this.finish_attempt_id(attempt, provider_id.clone(), cid, cx);
                                }
                                false
                            }
                            AttemptStateDto::Failed | AttemptStateDto::Expired => {
                                let msg = status.message.unwrap_or_else(|| {
                                    "OAuth authorization expired or failed".to_string()
                                });
                                this.fail_attempt(attempt, provider_id.clone(), msg, true, cx);
                                false
                            }
                        },
                        Err(err) => {
                            if err.wire.transient() {
                                true
                            } else {
                                this.fail_attempt(
                                    attempt,
                                    provider_id.clone(),
                                    err.to_string(),
                                    true,
                                    cx,
                                );
                                false
                            }
                        }
                    }
                })
                .unwrap_or(false);
            if !keep_polling {
                break;
            }
        })
        .detach();
    }

    fn start_command_poll_loop(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        attempt_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.poll_generation = self.poll_generation.wrapping_add(1);
        let poll_gen = self.poll_generation;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut gpui::AsyncApp| loop {
            app.background_executor()
                .timer(Duration::from_millis(COMMAND_POLL_INTERVAL_MS))
                .await;
            let should_continue = weak
                .update(app, |this, _| {
                    this.poll_generation == poll_gen && this.machine.current_attempt() == attempt
                })
                .unwrap_or(false);
            if !should_continue {
                break;
            }
            let poll_res = client.poll_command(&provider_id, &attempt_id).await;
            let keep_polling = weak
                .update(app, |this, cx| {
                    if this.poll_generation != poll_gen || this.machine.current_attempt() != attempt {
                        return false;
                    }
                    match poll_res {
                        Ok(status) => {
                            if let Some(ref line) = status.message {
                                this.push_command_output_line(line.clone());
                            }
                            match status.status {
                                AttemptStateDto::Pending => {
                                    cx.notify();
                                    true
                                }
                                AttemptStateDto::Complete => {
                                    let cid = status
                                        .credential_id
                                        .unwrap_or_else(|| attempt_id.clone());
                                    this.finish_attempt_id(attempt, provider_id.clone(), cid, cx);
                                    false
                                }
                                AttemptStateDto::Failed | AttemptStateDto::Expired => {
                                    let msg = status.message.unwrap_or_else(|| {
                                        "Command authentication failed".to_string()
                                    });
                                    this.fail_attempt(attempt, provider_id.clone(), msg, true, cx);
                                    false
                                }
                            }
                        }
                        Err(err) => {
                            if err.wire.transient() {
                                true
                            } else {
                                this.fail_attempt(
                                    attempt,
                                    provider_id.clone(),
                                    err.to_string(),
                                    true,
                                    cx,
                                );
                                false
                            }
                        }
                    }
                })
                .unwrap_or(false);
            if !keep_polling {
                break;
            }
        })
        .detach();
    }

    pub fn push_command_output_line(&mut self, line: String) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.command_output_lines.last().map(String::as_str) == Some(trimmed) {
            return;
        }
        self.command_output_lines.push(trimmed.to_string());
        if self.command_output_lines.len() > MAX_COMMAND_OUTPUT_LINES {
            let overflow = self.command_output_lines.len() - MAX_COMMAND_OUTPUT_LINES;
            self.command_output_lines.drain(0..overflow);
        }
    }

    fn complete_attempt(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        cred: CredentialSummaryDto,
        cx: &mut Context<Self>,
    ) {
        let cid = cred.credential_id.clone();
        self.accounts.apply_activated(cred);
        self.finish_attempt_id(attempt, provider_id, cid, cx);
    }

    fn finish_attempt_id(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        credential_id: String,
        cx: &mut Context<Self>,
    ) {
        self.poll_generation = self.poll_generation.wrapping_add(1);
        let effects = self.machine.step(ConnectEvent::AttemptCompleted {
            attempt,
            provider_id: provider_id.clone(),
            credential_id: credential_id.clone(),
        });
        let stale = effects
            .iter()
            .any(|e| matches!(e, ConnectEffect::StaleAttemptIgnored { .. }));
        self.execute_effects(effects, cx);
        if !stale {
            self.waiting_is_command = false;
            self.paste_drawer_expanded = false;
            self.pending_event = Some(ConnectModalEvent::Connected {
                provider_id,
                credential_id,
            });
            self.refresh_catalog(cx);
        }
        cx.notify();
    }

    fn fail_attempt(
        &mut self,
        attempt: Attempt,
        provider_id: String,
        message: String,
        retryable: bool,
        cx: &mut Context<Self>,
    ) {
        self.poll_generation = self.poll_generation.wrapping_add(1);
        let effects = self.machine.step(ConnectEvent::AttemptFailed {
            attempt,
            provider_id,
            message,
            retryable,
        });
        self.execute_effects(effects, cx);
        cx.notify();
    }

}
