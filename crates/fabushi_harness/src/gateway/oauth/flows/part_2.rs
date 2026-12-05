use super::*;

/// Starts a real cancelable HTTP loopback callback server on `127.0.0.1`.
/// Supports ephemeral port binding (`None` / `0`), fixed port with `/cancel` takeover +
/// fallback port (for Codex `1455 -> 1457`), clean HTML confirmation page, and immediate
/// teardown when cancelled.
pub async fn start_loopback_listener(
    expected_state: String,
    options: LoopbackBindOptions,
) -> Result<LoopbackServerHandle, OAuthFlowError> {
    let primary_port = options.preferred_port.unwrap_or(0);
    let listener = match bind_loopback_with_takeover(
        primary_port,
        options.cancel_existing_on_busy,
        options.max_retries,
        options.retry_delay_ms,
    )
    .await
    {
        Ok(l) => l,
        Err(primary_err) => {
            if let Some(fb) = options.fallback_port {
                bind_loopback_with_takeover(
                    fb,
                    options.cancel_existing_on_busy,
                    options.max_retries,
                    options.retry_delay_ms,
                )
                .await
                .map_err(|fb_err| {
                    OAuthFlowError::LoopbackBind(format!(
                        "ports {primary_port} ({primary_err}) and {fb} ({fb_err}) unavailable; \
                         switch to headless device code or paste-redirect fallback"
                    ))
                })?
            } else {
                return Err(OAuthFlowError::LoopbackBind(format!(
                    "failed binding 127.0.0.1:{primary_port}: {primary_err}"
                )));
            }
        }
    };

    let local_addr = listener
        .local_addr()
        .map_err(|e| OAuthFlowError::LoopbackBind(e.to_string()))?;
    let callback_path = if options.callback_path.starts_with('/') {
        options.callback_path.clone()
    } else {
        format!("/{}", options.callback_path)
    };
    let redirect_uri = format!("http://127.0.0.1:{}{}", local_addr.port(), callback_path);

    let (callback_tx, callback_rx) = oneshot::channel();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (external_cancel_tx, external_cancel_rx) = oneshot::channel::<()>();

    let router_state = Arc::new(LoopbackRouterState {
        expected_state,
        callback_tx: parking_lot::Mutex::new(Some(callback_tx)),
        shutdown_tx: parking_lot::Mutex::new(Some(shutdown_tx)),
        enable_fragment_bootstrap: options.enable_fragment_bootstrap,
        callback_path: callback_path.clone(),
    });

    let app = Router::new()
        .route(&callback_path, get(handle_loopback_callback))
        .route("/cancel", get(handle_loopback_cancel))
        .with_state(router_state);

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                tokio::select! {
                    _ = shutdown_rx => {}
                    _ = external_cancel_rx => {}
                }
            })
            .await;
    });

    Ok(LoopbackServerHandle {
        local_addr,
        redirect_uri,
        cancel_tx: Some(external_cancel_tx),
        callback_rx: Some(callback_rx),
    })
}

pub(super) async fn handle_loopback_cancel(
    State(state): State<Arc<LoopbackRouterState>>,
) -> (StatusCode, Html<&'static str>) {
    if let Some(tx) = state.shutdown_tx.lock().take() {
        let _ = tx.send(());
    }
    (
        StatusCode::OK,
        Html("<!doctype html><html><body><p>OAuth listener cancelled.</p></body></html>"),
    )
}

pub(super) async fn handle_loopback_callback(
    State(state): State<Arc<LoopbackRouterState>>,
    Query(params): Query<BTreeMap<String, String>>,
) -> (StatusCode, Html<String>) {
    if params.is_empty() && state.enable_fragment_bootstrap {
        let html = format!(
            "<!doctype html><html><body><p>Completing sign-in...</p><script>\
             if(window.location.hash){{var q=window.location.hash.slice(1);\
             window.location.replace('{}?'+q);}}\
             </script></body></html>",
            state.callback_path
        );
        return (StatusCode::OK, Html(html));
    }

    let Some(got_state) = params
        .get("state")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Html(
                "<!doctype html><html><body><h3>Missing state parameter.</h3></body></html>"
                    .to_string(),
            ),
        );
    };

    if !constant_time_eq(got_state.as_bytes(), state.expected_state.as_bytes()) {
        return (
            StatusCode::BAD_REQUEST,
            Html(
                "<!doctype html><html><body><h3>OAuth state mismatch.</h3></body></html>"
                    .to_string(),
            ),
        );
    }

    let outcome = if let Some(err) = params
        .get("error")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        PastedRedirectOutcome::ProviderError {
            error: err.to_string(),
            description: params
                .get("error_description")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    } else if let Some(code) = params
        .get("code")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        PastedRedirectOutcome::Code(code.to_string())
    } else if let Some(tok) = params
        .get("access_token")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        PastedRedirectOutcome::ImplicitToken {
            access_token: tok.to_string(),
            expires_in: params.get("expires_in").and_then(|s| s.trim().parse().ok()),
            token_type: params
                .get("token_type")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Html("<!doctype html><html><body><h3>Missing authorization code or error.</h3></body></html>".to_string()),
        );
    };

    let client_id = params
        .get("client_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let is_provider_err = matches!(outcome, PastedRedirectOutcome::ProviderError { .. });

    if let Some(tx) = state.callback_tx.lock().take() {
        let _ = tx.send(LoopbackCallbackPayload {
            outcome,
            client_id,
            raw_params: params,
        });
    }
    if let Some(tx) = state.shutdown_tx.lock().take() {
        let _ = tx.send(());
    }

    if is_provider_err {
        (
            StatusCode::OK,
            Html(
                "<!doctype html><html><body><h2>Authorization declined</h2>\
                 <p>You may close this window and return to the application.</p></body></html>"
                    .to_string(),
            ),
        )
    } else {
        (
            StatusCode::OK,
            Html(
                "<!doctype html><html><body><h2>Sign-in complete</h2>\
                 <p>Authorization received. You may close this window and return to the application.</p>\
                 </body></html>"
                    .to_string(),
            ),
        )
    }
}

#[derive(Debug, Clone)]
pub struct OAuthAttemptRegistration {
    pub attempt_id: Option<String>,
    pub user_id: Option<u64>,
    pub integration_id: String,
    pub method_id: String,
    pub url: String,
    pub instructions: String,
    pub user_code: Option<String>,
    pub mode: OAuthMode,
    pub paste: bool,
    pub expected_state: String,
    pub pkce_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub metadata: BTreeMap<String, Value>,
    pub ttl_ms: Option<i64>,
}

pub(super) struct StoredOAuthAttempt {
    pub(super) public: OAuthAttempt,
    pub(super) user_id: Option<u64>,
    pub(super) status: AttemptState,
    pub(super) message: Option<String>,
    pub(super) credential_id: Option<String>,
    pub(super) expected_state: String,
    pub(super) pkce_verifier: Option<String>,
    pub(super) redirect_uri: Option<String>,
    pub(super) listener_cancel: Option<oneshot::Sender<()>>,
    pub(super) completed_outcome: Option<PastedRedirectOutcome>,
    pub(super) callback_client_id: Option<String>,
    pub(super) terminal_at_ms: Option<i64>,
    pub(super) metadata: BTreeMap<String, Value>,
}

impl StoredOAuthAttempt {
    pub(super) fn to_status(&self) -> AttemptStatus {
        AttemptStatus {
            attempt_id: self.public.attempt_id.clone(),
            integration_id: self.public.integration_id.clone(),
            method_id: self.public.method_id.clone(),
            status: self.status,
            message: self.message.clone(),
            credential_id: self.credential_id.clone(),
            time: self.public.time,
        }
    }

    pub(super) fn teardown_listener(&mut self) {
        if let Some(tx) = self.listener_cancel.take() {
            let _ = tx.send(());
        }
    }
}

pub(super) struct StoredCommandAttempt {
    pub(super) attempt_id: String,
    pub(super) integration_id: String,
    pub(super) method_id: String,
    pub(super) status: AttemptState,
    pub(super) message: Option<String>,
    pub(super) credential_id: Option<String>,
    pub(super) time: AttemptTime,
    pub(super) cancel_tx: Option<oneshot::Sender<()>>,
    pub(super) captured_secret: Option<String>,
    pub(super) terminal_at_ms: Option<i64>,
}

impl StoredCommandAttempt {
    pub(super) fn to_public(&self) -> CommandAttempt {
        CommandAttempt {
            attempt_id: self.attempt_id.clone(),
            integration_id: self.integration_id.clone(),
            method_id: self.method_id.clone(),
            status: self.status,
            message: self.message.clone(),
            time: self.time,
        }
    }

    pub(super) fn to_status(&self) -> AttemptStatus {
        AttemptStatus {
            attempt_id: self.attempt_id.clone(),
            integration_id: self.integration_id.clone(),
            method_id: self.method_id.clone(),
            status: self.status,
            message: self.message.clone(),
            credential_id: self.credential_id.clone(),
            time: self.time,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OAuthAttemptContextSnapshot {
    pub attempt_id: String,
    pub user_id: Option<u64>,
    pub integration_id: String,
    pub method_id: String,
    pub expected_state: String,
    pub pkce_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub completed_outcome: Option<PastedRedirectOutcome>,
    pub callback_client_id: Option<String>,
    pub metadata: BTreeMap<String, Value>,
    pub status: AttemptStatus,
}

#[derive(Debug, Clone)]
pub struct CompleteAttemptResult {
    pub status: AttemptStatus,
    pub outcome: PastedRedirectOutcome,
    pub pkce_verifier: Option<String>,
    pub redirect_uri: Option<String>,
    pub metadata: BTreeMap<String, Value>,
}

/// Manages pending & recently terminated OAuth and Command connect attempts with
/// 10-minute default TTL, cancelable loopback listeners, 30-second scrubbing,
/// and 1-minute terminal retention.
#[derive(Clone, Default)]
pub struct OAuthAttemptManager {
    pub(super) oauth_attempts: Arc<RwLock<HashMap<String, StoredOAuthAttempt>>>,
    pub(super) command_attempts: Arc<RwLock<HashMap<String, StoredCommandAttempt>>>,
}

impl OAuthAttemptManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_oauth_attempt(
        &self,
        reg: OAuthAttemptRegistration,
        now_ms: i64,
        listener_cancel: Option<oneshot::Sender<()>>,
    ) -> OAuthAttempt {
        let attempt_id = reg
            .attempt_id
            .unwrap_or_else(|| format!("att_{}", uuid::Uuid::new_v4().simple()));
        let ttl = reg.ttl_ms.unwrap_or(DEFAULT_ATTEMPT_TTL_MS).max(1_000);
        let time = AttemptTime {
            created: now_ms,
            expires: now_ms.saturating_add(ttl),
        };
        let public = OAuthAttempt {
            attempt_id: attempt_id.clone(),
            integration_id: reg.integration_id,
            method_id: reg.method_id,
            url: reg.url,
            instructions: reg.instructions,
            user_code: reg.user_code,
            mode: reg.mode,
            paste: reg.paste,
            time,
        };
        let stored = StoredOAuthAttempt {
            public: public.clone(),
            user_id: reg.user_id,
            status: AttemptState::Pending,
            message: None,
            credential_id: None,
            expected_state: reg.expected_state,
            pkce_verifier: reg.pkce_verifier,
            redirect_uri: reg.redirect_uri,
            listener_cancel,
            completed_outcome: None,
            callback_client_id: None,
            terminal_at_ms: None,
            metadata: reg.metadata,
        };
        self.oauth_attempts.write().insert(attempt_id, stored);
        public
    }

    /// Registers an OAuth attempt wired to a live [`LoopbackServerHandle`]. When the browser
    /// hits the loopback callback URL, the attempt transitions automatically to `Complete`
    /// (on code/token) or `Failed` (on provider error).
    pub fn register_loopback_oauth_attempt(
        &self,
        mut reg: OAuthAttemptRegistration,
        mut server: LoopbackServerHandle,
        now_ms: i64,
    ) -> OAuthAttempt {
        if reg.redirect_uri.is_none() {
            reg.redirect_uri = Some(server.redirect_uri.clone());
        }
        let cancel_tx = server.take_cancel_sender();
        let callback_rx = server.callback_rx.take();
        let attempt = self.register_oauth_attempt(reg, now_ms, cancel_tx);

        if let Some(rx) = callback_rx {
            let mgr = self.clone();
            let attempt_id = attempt.attempt_id.clone();
            tokio::spawn(async move {
                if let Ok(payload) = rx.await {
                    let settled_at = Utc::now().timestamp_millis();
                    let mut map = mgr.oauth_attempts.write();
                    if let Some(entry) = map.get_mut(&attempt_id)
                        && entry.status == AttemptState::Pending
                    {
                        entry.callback_client_id = payload.client_id;
                        match payload.outcome {
                            PastedRedirectOutcome::ProviderError {
                                ref error,
                                ref description,
                            } => {
                                entry.status = AttemptState::Failed;
                                entry.message = Some(match description {
                                    Some(d) => format!("{error}: {d}"),
                                    None => error.clone(),
                                });
                            }
                            _ => {
                                entry.status = AttemptState::Complete;
                                entry.message = Some("Authorization received".to_string());
                            }
                        }
                        entry.completed_outcome = Some(payload.outcome);
                        entry.terminal_at_ms = Some(settled_at);
                        entry.teardown_listener();
                    }
                }
            });
        }

        attempt
    }

    pub fn oauth_attempt_status(&self, attempt_id: &str) -> Option<AttemptStatus> {
        self.oauth_attempts
            .read()
            .get(attempt_id)
            .map(StoredOAuthAttempt::to_status)
    }

    pub fn oauth_attempt_context(&self, attempt_id: &str) -> Option<OAuthAttemptContextSnapshot> {
        self.oauth_attempts
            .read()
            .get(attempt_id)
            .map(|entry| OAuthAttemptContextSnapshot {
                attempt_id: entry.public.attempt_id.clone(),
                user_id: entry.user_id,
                integration_id: entry.public.integration_id.clone(),
                method_id: entry.public.method_id.clone(),
                expected_state: entry.expected_state.clone(),
                pkce_verifier: entry.pkce_verifier.clone(),
                redirect_uri: entry.redirect_uri.clone(),
                completed_outcome: entry.completed_outcome.clone(),
                callback_client_id: entry.callback_client_id.clone(),
                metadata: entry.metadata.clone(),
                status: entry.to_status(),
            })
    }

    /// Completes a pending OAuth attempt using a pasted redirect URL (`mode: Auto, paste: true`)
    /// or manual authorization code (`mode: Code`).
    ///
    /// Crucial invariant: when `OAuthRedirect::validate_pasted` fails (e.g. wrong `state` or
    /// non-URL text), returns `Err(AttemptError::InvalidPaste(_))` and leaves the attempt
    /// strictly `Pending` with its loopback listener intact!
    pub fn complete_oauth_attempt_with_paste_or_code(
        &self,
        attempt_id: &str,
        input: &str,
        now_ms: i64,
    ) -> Result<CompleteAttemptResult, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;

        if entry.status != AttemptState::Pending {
            return Err(AttemptError::NotPending(
                attempt_id.to_string(),
                entry.status,
            ));
        }
        if now_ms >= entry.public.time.expires {
            entry.status = AttemptState::Expired;
            entry.message = Some("OAuth attempt expired".to_string());
            entry.terminal_at_ms = Some(now_ms);
            entry.teardown_listener();
            return Err(AttemptError::NotPending(
                attempt_id.to_string(),
                AttemptState::Expired,
            ));
        }

        let trimmed = input.trim();
        let outcome = match entry.public.mode {
            OAuthMode::Auto => {
                if !entry.public.paste {
                    return Err(AttemptError::CompletionUnsupported);
                }
                // Validation error returns early WITHOUT mutating attempt state or listener!
                OAuthRedirect::validate_pasted(trimmed, &entry.expected_state)?
            }
            OAuthMode::Code => {
                if trimmed.is_empty() {
                    return Err(AttemptError::EmptyCode);
                }
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    if entry.expected_state.is_empty() {
                        let parsed = Url::parse(trimmed)
                            .map_err(|e| PasteValidationError::InvalidUrl(e.to_string()))?;
                        let code = parsed
                            .query_pairs()
                            .find(|(k, _)| k == "code")
                            .map(|(_, v)| v.into_owned())
                            .filter(|s| !s.trim().is_empty())
                            .ok_or(PasteValidationError::MissingCodeOrError)?;
                        PastedRedirectOutcome::Code(code)
                    } else {
                        OAuthRedirect::validate_pasted(trimmed, &entry.expected_state)?
                    }
                } else {
                    PastedRedirectOutcome::Code(trimmed.to_string())
                }
            }
        };

        // Extract optional client_id from pasted URL (ChatGPT reconnect verification).
        if let Ok(parsed) = Url::parse(trimmed)
            && let Some((_, cid)) = parsed.query_pairs().find(|(k, _)| k == "client_id")
            && !cid.trim().is_empty()
        {
            entry.callback_client_id = Some(cid.into_owned());
        }

        match &outcome {
            PastedRedirectOutcome::ProviderError { error, description } => {
                entry.status = AttemptState::Failed;
                entry.message = Some(match description {
                    Some(d) => format!("{error}: {d}"),
                    None => error.clone(),
                });
            }
            PastedRedirectOutcome::Code(_) | PastedRedirectOutcome::ImplicitToken { .. } => {
                entry.status = AttemptState::Complete;
                entry.message = Some("Authorization completed".to_string());
            }
        }

        entry.completed_outcome = Some(outcome.clone());
        entry.terminal_at_ms = Some(now_ms);
        entry.teardown_listener();

        Ok(CompleteAttemptResult {
            status: entry.to_status(),
            outcome,
            pkce_verifier: entry.pkce_verifier.clone(),
            redirect_uri: entry.redirect_uri.clone(),
            metadata: entry.metadata.clone(),
        })
    }

    pub fn mark_oauth_attempt_complete(
        &self,
        attempt_id: &str,
        credential_id: Option<String>,
        message: Option<String>,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        entry.status = AttemptState::Complete;
        entry.credential_id = credential_id;
        entry.message = message.or_else(|| Some("Connected".to_string()));
        entry.terminal_at_ms = Some(now_ms);
        entry.teardown_listener();
        Ok(entry.to_status())
    }

    pub fn fail_oauth_attempt(
        &self,
        attempt_id: &str,
        message: impl Into<String>,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        entry.status = AttemptState::Failed;
        entry.message = Some(message.into());
        entry.terminal_at_ms = Some(now_ms);
        entry.teardown_listener();
        Ok(entry.to_status())
    }

    pub fn cancel_oauth_attempt(
        &self,
        attempt_id: &str,
        now_ms: i64,
    ) -> Result<AttemptStatus, AttemptError> {
        let mut map = self.oauth_attempts.write();
        let entry = map
            .get_mut(attempt_id)
            .ok_or_else(|| AttemptError::NotFound(attempt_id.to_string()))?;
        entry.teardown_listener();
        if entry.status == AttemptState::Pending {
            entry.status = AttemptState::Failed;
            entry.message = Some("Cancelled".to_string());
            entry.terminal_at_ms = Some(now_ms);
        }
        Ok(entry.to_status())
    }
}
