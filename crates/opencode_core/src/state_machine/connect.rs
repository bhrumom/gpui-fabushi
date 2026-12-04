//! Pure provider-connection state machine (`ConnectMachine`) with monotonic
//! [`Attempt`] fencing, backdrop-dismissal protection, orphan-attempt cancellation,
//! and paste-redirect error preservation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::attempt::{Attempt, AttemptCounter};

/// Explicit state of the unified Connect Provider modal workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectState {
    #[default]
    Loading,
    Choosing,
    Form {
        provider_id: String,
        method_id: String,
    },
    Starting {
        provider_id: String,
        method_id: String,
        attempt: Attempt,
    },
    Entering {
        provider_id: String,
        method_id: String,
        attempt: Attempt,
        prompt_label: String,
    },
    Waiting {
        provider_id: String,
        method_id: String,
        attempt: Attempt,
        attempt_id: String,
        url: String,
        user_code: Option<String>,
        paste_supported: bool,
        is_remote: bool,
    },
    Refreshing {
        provider_id: String,
        attempt: Attempt,
    },
    Connected {
        provider_id: String,
        credential_id: String,
    },
    Failed {
        provider_id: String,
        message: String,
        retryable: bool,
    },
}

/// Inputs driving [`ConnectMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectEvent {
    CatalogLoaded,
    SelectMethod {
        provider_id: String,
        method_id: String,
        requires_form: bool,
    },
    SubmitForm {
        values: BTreeMap<String, String>,
    },
    PromptInputRequired {
        attempt: Attempt,
        prompt_label: String,
    },
    SubmitEnteredInput {
        value: String,
    },
    OauthStarted {
        attempt: Attempt,
        provider_id: String,
        attempt_id: String,
        url: String,
        user_code: Option<String>,
        paste_supported: bool,
        is_remote: bool,
    },
    CommandStarted {
        attempt: Attempt,
        provider_id: String,
        attempt_id: String,
        status_message: String,
    },
    SubmitPastedRedirect {
        redirect_url: String,
    },
    PasteRedirectRejected {
        attempt: Attempt,
        message: String,
    },
    AttemptCompleted {
        attempt: Attempt,
        provider_id: String,
        credential_id: String,
    },
    StartRefresh {
        provider_id: String,
    },
    RefreshCompleted {
        attempt: Attempt,
        provider_id: String,
        credential_id: String,
    },
    AttemptFailed {
        attempt: Attempt,
        provider_id: String,
        message: String,
        retryable: bool,
    },
    NavigateBack,
    BackdropClicked,
    RequestClose,
}

/// Side-effects emitted by [`ConnectMachine::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectEffect {
    BeginConnect {
        attempt: Attempt,
        provider_id: String,
        method_id: String,
        form_values: BTreeMap<String, String>,
    },
    SubmitManualInput {
        attempt: Attempt,
        provider_id: String,
        method_id: String,
        value: String,
    },
    SubmitPastedRedirect {
        attempt: Attempt,
        provider_id: String,
        attempt_id: String,
        redirect_url: String,
    },
    OpenBrowserUrl(String),
    CancelOrphanAttempt {
        provider_id: String,
        attempt_id: String,
    },
    BeginRefresh {
        attempt: Attempt,
        provider_id: String,
    },
    ShowPasteError(String),
    CloseModal,
    StaleAttemptIgnored {
        attempt: Attempt,
    },
}

/// Pure provider connect workflow state machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectMachine {
    state: ConnectState,
    attempts: AttemptCounter,
    paste_error: Option<String>,
    command_status: Option<String>,
}

impl ConnectMachine {
    /// Creates a new machine initially in [`ConnectState::Loading`].
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: ConnectState::Loading,
            attempts: AttemptCounter::new(),
            paste_error: None,
            command_status: None,
        }
    }

    /// Returns the current [`ConnectState`].
    #[inline]
    pub const fn state(&self) -> &ConnectState {
        &self.state
    }

    /// Returns the active monotonic [`Attempt`] counter.
    #[inline]
    pub const fn current_attempt(&self) -> Attempt {
        self.attempts.current()
    }

    /// Returns the current inline paste-redirect validation error (if any).
    #[inline]
    pub fn paste_error(&self) -> Option<&str> {
        self.paste_error.as_deref()
    }

    /// Returns the latest streamed stderr status for an active command auth attempt.
    #[inline]
    pub fn command_status(&self) -> Option<&str> {
        self.command_status.as_deref()
    }

    /// Returns `true` during active authorization steps (`Starting | Entering | Waiting | Refreshing`),
    /// blocking accidental backdrop-click dismissal.
    #[inline]
    pub const fn authorizing(&self) -> bool {
        matches!(
            self.state,
            ConnectState::Starting { .. }
                | ConnectState::Entering { .. }
                | ConnectState::Waiting { .. }
                | ConnectState::Refreshing { .. }
        )
    }

    /// Returns `true` when the "Paste redirect URL" drawer should auto-expand
    /// (remote/SSH server with paste fallback enabled).
    #[inline]
    pub const fn should_auto_expand_paste(&self) -> bool {
        matches!(
            self.state,
            ConnectState::Waiting {
                paste_supported: true,
                is_remote: true,
                ..
            }
        )
    }

    /// Pure state transition returning side-effects to execute.
    pub fn step(&mut self, event: ConnectEvent) -> Vec<ConnectEffect> {
        match event {
            ConnectEvent::CatalogLoaded => {
                if matches!(self.state, ConnectState::Loading) {
                    self.state = ConnectState::Choosing;
                }
                Vec::new()
            }
            ConnectEvent::SelectMethod {
                provider_id,
                method_id,
                requires_form,
            } => {
                self.paste_error = None;
                self.command_status = None;
                if requires_form {
                    self.state = ConnectState::Form {
                        provider_id,
                        method_id,
                    };
                    Vec::new()
                } else {
                    let attempt = self.attempts.next();
                    self.state = ConnectState::Starting {
                        provider_id: provider_id.clone(),
                        method_id: method_id.clone(),
                        attempt,
                    };
                    vec![ConnectEffect::BeginConnect {
                        attempt,
                        provider_id,
                        method_id,
                        form_values: BTreeMap::new(),
                    }]
                }
            }
            ConnectEvent::SubmitForm { values } => {
                let ConnectState::Form {
                    provider_id,
                    method_id,
                } = &self.state
                else {
                    return Vec::new();
                };
                let provider_id = provider_id.clone();
                let method_id = method_id.clone();
                let attempt = self.attempts.next();
                self.paste_error = None;
                self.state = ConnectState::Starting {
                    provider_id: provider_id.clone(),
                    method_id: method_id.clone(),
                    attempt,
                };
                vec![ConnectEffect::BeginConnect {
                    attempt,
                    provider_id,
                    method_id,
                    form_values: values,
                }]
            }
            ConnectEvent::PromptInputRequired {
                attempt,
                prompt_label,
            } => {
                if self.attempts.is_stale(attempt) {
                    return vec![ConnectEffect::StaleAttemptIgnored { attempt }];
                }
                let ConnectState::Starting {
                    provider_id,
                    method_id,
                    ..
                } = &self.state
                else {
                    return vec![ConnectEffect::StaleAttemptIgnored { attempt }];
                };
                self.state = ConnectState::Entering {
                    provider_id: provider_id.clone(),
                    method_id: method_id.clone(),
                    attempt,
                    prompt_label,
                };
                Vec::new()
            }
            ConnectEvent::SubmitEnteredInput { value } => {
                let ConnectState::Entering {
                    provider_id,
                    method_id,
                    attempt,
                    ..
                } = &self.state
                else {
                    return Vec::new();
                };
                vec![ConnectEffect::SubmitManualInput {
                    attempt: *attempt,
                    provider_id: provider_id.clone(),
                    method_id: method_id.clone(),
                    value,
                }]
            }
            ConnectEvent::OauthStarted {
                attempt,
                provider_id,
                attempt_id,
                url,
                user_code,
                paste_supported,
                is_remote,
            } => {
                let matches_starting = matches!(
                    &self.state,
                    ConnectState::Starting { attempt: cur, .. } if *cur == attempt
                );
                if self.attempts.is_stale(attempt) || !matches_starting {
                    return vec![ConnectEffect::CancelOrphanAttempt {
                        provider_id,
                        attempt_id,
                    }];
                }
                let method_id = match &self.state {
                    ConnectState::Starting { method_id, .. } => method_id.clone(),
                    _ => String::new(),
                };
                self.paste_error = None;
                self.state = ConnectState::Waiting {
                    provider_id,
                    method_id,
                    attempt,
                    attempt_id,
                    url: url.clone(),
                    user_code,
                    paste_supported,
                    is_remote,
                };
                if !url.is_empty() {
                    vec![ConnectEffect::OpenBrowserUrl(url)]
                } else {
                    Vec::new()
                }
            }
            ConnectEvent::CommandStarted {
                attempt,
                provider_id,
                attempt_id,
                status_message,
            } => {
                let matches_starting = matches!(
                    &self.state,
                    ConnectState::Starting { attempt: cur, .. } if *cur == attempt
                );
                if self.attempts.is_stale(attempt) || !matches_starting {
                    return vec![ConnectEffect::CancelOrphanAttempt {
                        provider_id,
                        attempt_id,
                    }];
                }
                let method_id = match &self.state {
                    ConnectState::Starting { method_id, .. } => method_id.clone(),
                    _ => String::new(),
                };
                self.command_status = Some(status_message);
                self.paste_error = None;
                self.state = ConnectState::Waiting {
                    provider_id,
                    method_id,
                    attempt,
                    attempt_id,
                    url: String::new(),
                    user_code: None,
                    paste_supported: false,
                    is_remote: false,
                };
                Vec::new()
            }
            ConnectEvent::SubmitPastedRedirect { redirect_url } => {
                let ConnectState::Waiting {
                    provider_id,
                    attempt,
                    attempt_id,
                    paste_supported,
                    ..
                } = &self.state
                else {
                    return Vec::new();
                };
                if !*paste_supported {
                    let msg = "Paste redirect is not supported for this auth method".to_string();
                    self.paste_error = Some(msg.clone());
                    return vec![ConnectEffect::ShowPasteError(msg)];
                }
                self.paste_error = None;
                vec![ConnectEffect::SubmitPastedRedirect {
                    attempt: *attempt,
                    provider_id: provider_id.clone(),
                    attempt_id: attempt_id.clone(),
                    redirect_url,
                }]
            }
            ConnectEvent::PasteRedirectRejected { attempt, message } => {
                if self.attempts.is_stale(attempt) {
                    return vec![ConnectEffect::StaleAttemptIgnored { attempt }];
                }
                if matches!(self.state, ConnectState::Waiting { .. }) {
                    // Keep Waiting state intact and surface inline paste error only.
                    self.paste_error = Some(message.clone());
                    vec![ConnectEffect::ShowPasteError(message)]
                } else {
                    vec![ConnectEffect::StaleAttemptIgnored { attempt }]
                }
            }
            ConnectEvent::AttemptCompleted {
                attempt,
                provider_id,
                credential_id,
            } => {
                if self.attempts.is_stale(attempt) {
                    return vec![ConnectEffect::StaleAttemptIgnored { attempt }];
                }
                self.paste_error = None;
                self.command_status = None;
                self.state = ConnectState::Connected {
                    provider_id,
                    credential_id,
                };
                Vec::new()
            }
            ConnectEvent::StartRefresh { provider_id } => {
                let attempt = self.attempts.next();
                self.paste_error = None;
                self.state = ConnectState::Refreshing {
                    provider_id: provider_id.clone(),
                    attempt,
                };
                vec![ConnectEffect::BeginRefresh {
                    attempt,
                    provider_id,
                }]
            }
            ConnectEvent::RefreshCompleted {
                attempt,
                provider_id,
                credential_id,
            } => {
                if self.attempts.is_stale(attempt) {
                    return vec![ConnectEffect::StaleAttemptIgnored { attempt }];
                }
                self.state = ConnectState::Connected {
                    provider_id,
                    credential_id,
                };
                Vec::new()
            }
            ConnectEvent::AttemptFailed {
                attempt,
                provider_id,
                message,
                retryable,
            } => {
                if self.attempts.is_stale(attempt) {
                    return vec![ConnectEffect::StaleAttemptIgnored { attempt }];
                }
                self.paste_error = None;
                self.command_status = None;
                self.state = ConnectState::Failed {
                    provider_id,
                    message,
                    retryable,
                };
                Vec::new()
            }
            ConnectEvent::NavigateBack => self.cancel_to_choosing(),
            ConnectEvent::BackdropClicked => {
                if self.authorizing() {
                    Vec::new()
                } else {
                    vec![ConnectEffect::CloseModal]
                }
            }
            ConnectEvent::RequestClose => {
                let mut effects = self.cancel_to_choosing();
                effects.push(ConnectEffect::CloseModal);
                effects
            }
        }
    }

    fn cancel_to_choosing(&mut self) -> Vec<ConnectEffect> {
        let mut effects = Vec::new();
        match &self.state {
            ConnectState::Waiting {
                provider_id,
                attempt_id,
                ..
            } => {
                effects.push(ConnectEffect::CancelOrphanAttempt {
                    provider_id: provider_id.clone(),
                    attempt_id: attempt_id.clone(),
                });
                self.attempts.invalidate();
            }
            ConnectState::Starting { .. }
            | ConnectState::Entering { .. }
            | ConnectState::Refreshing { .. } => {
                // Invalidating ensures any late OauthStarted/CommandStarted triggers CancelOrphanAttempt.
                self.attempts.invalidate();
            }
            _ => {}
        }
        self.paste_error = None;
        self.command_status = None;
        if !matches!(self.state, ConnectState::Loading) {
            self.state = ConnectState::Choosing;
        }
        effects
    }
}
