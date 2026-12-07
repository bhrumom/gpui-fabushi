//! RFC 8628 Device Authorization Grant (`opencode`, `opencode-go`, `github-copilot` + Enterprise,
//! `xai` SuperGrok), Codex headless device flow (`openai` `chatgpt-headless`), and instant
//! zero-config first-party Fabushi Cloud session binding (`fabushi`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use fabushi_harness::gateway::oauth::{
    AttemptState, CredentialValue, DeviceAuthRequest, DeviceTokenPollOutcome, DeviceTokenResponse,
    GITHUB_ACCESS_TOKEN_URL, GITHUB_API_BASE_URL, GITHUB_COPILOT_CLIENT_ID,
    GITHUB_DEVICE_CODE_URL, OAuthAttemptContextSnapshot, OAuthAttemptRegistration, OAuthMode,
    OPENCODE_CLI_CLIENT_ID, OPENCODE_CONSOLE_DEFAULT_URL, ProviderDriverDescriptor,
    XAI_DEVICE_SCOPE, codex_device_poll_delay_ms, poll_codex_device_token_once,
    poll_device_token_once, resolve_xai_expiry_ms, start_codex_device_code,
    start_device_authorization, verify_copilot_entitlement,
};
use gpui_telegram_core::types::UserId;
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::routes::{err_resp, map_telegram_err};
use crate::server::AppState;

use super::oauth_connect::StartOAuthResponse;
use super::store::{
    CredentialSummary, InsertCredentialInput, activate_credential, derive_credential_key,
    insert_credential, list_credentials,
};
use super::{
    DriverEndpointOverride, OAuthAttemptExtra, validate_and_build_ssrf_http_client,
    validate_safe_upstream_url,
};

pub(crate) struct StartDeviceFlowParams<'a> {
    pub user_id: UserId,
    pub integration_id: &'a str,
    pub integration_name: &'a str,
    pub method_id: &'a str,
    pub label: Option<String>,
    pub activate: Option<bool>,
    pub req_client_id: Option<String>,
    pub validated_fields: &'a BTreeMap<String, Value>,
    pub metadata: BTreeMap<String, Value>,
    pub driver: Option<&'a ProviderDriverDescriptor>,
    pub override_cfg: Option<&'a DriverEndpointOverride>,
    pub state_param: String,
    pub now_ms: i64,
}

pub(crate) enum DevicePollStep {
    StillPending { extra_delay_ms: u64 },
    Terminal,
}

/// Immediately binds the authenticated user's personal Fabushi Cloud billing workspace as a
/// zero-config first-party session integration (idempotently reusing an existing `"session"`
/// credential when present and syncing into the user's Magpie router).
pub(crate) async fn bind_first_party_fabushi_session(
    state: &Arc<AppState>,
    user_id: UserId,
    label: Option<String>,
    activate: Option<bool>,
    mut metadata: BTreeMap<String, Value>,
) -> Result<CredentialSummary, Response> {
    let username = state
        .db
        .get_user(user_id)
        .ok()
        .flatten()
        .and_then(|u| u.username)
        .unwrap_or_else(|| format!("user_{}", user_id.0));
    let ws = state
        .db
        .billing_ensure_personal_workspace(user_id, &username)
        .map_err(map_telegram_err)?;

    let inference_base_url =
        crate::routes::magpie_api::first_party_fabushi_inference_base_url(state);
    let default_model = if ws.plan_tier.is_go_plan() || ws.credit_balance_micros > 0 {
        "deepseek-v3.2"
    } else {
        "fabushi-free-coder"
    };

    let key = derive_credential_key(state).map_err(map_telegram_err)?;
    let existing =
        list_credentials(&state.db, &key, user_id, Some("fabushi")).map_err(map_telegram_err)?;
    if let Some(found) = existing
        .into_iter()
        .find(|c| c.method_id.eq_ignore_ascii_case("session"))
    {
        let summary = if !found.active && activate.unwrap_or(true) {
            activate_credential(&state.db, &key, user_id, &found.credential_id)
                .map_err(map_telegram_err)?
                .unwrap_or(found)
        } else {
            found
        };
        super::sync_active_integration_to_magpie(state, user_id, "fabushi").await;
        return Ok(summary);
    }

    metadata.insert("first_party".to_string(), json!(true));
    metadata.insert("workspace_id".to_string(), json!(ws.workspace_id));
    metadata.insert("plan_tier".to_string(), json!(ws.plan_tier.as_str()));
    metadata.insert("inference_base_url".to_string(), json!(inference_base_url));
    metadata
        .entry("default_model".to_string())
        .or_insert_with(|| json!(default_model));

    let mut settings = BTreeMap::new();
    settings.insert("first_party".to_string(), json!(true));
    settings.insert("workspace_id".to_string(), json!(ws.workspace_id));
    settings.insert("plan_tier".to_string(), json!(ws.plan_tier.as_str()));
    settings.insert("default_model".to_string(), json!(default_model));

    let resolved_label = label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "Fabushi Cloud (Signed-in Account)".to_string());

    let summary = insert_credential(
        &state.db,
        &key,
        InsertCredentialInput {
            credential_id: None,
            user_id,
            integration_id: "fabushi".to_string(),
            label: resolved_label,
            method_id: "session".to_string(),
            value: CredentialValue::External {
                method_id: "session".to_string(),
                settings,
            },
            metadata,
            activate: Some(activate.unwrap_or(true)),
        },
    )
    .map_err(map_telegram_err)?;

    super::sync_active_integration_to_magpie(state, user_id, "fabushi").await;
    Ok(summary)
}

/// Completes a first-party `"fabushi"` OAuth/device connect call instantaneously using the
/// caller's existing authenticated Fabushi session without calling nonexistent `/auth/device/code`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn complete_fabushi_first_party_oauth_attempt(
    state: &Arc<AppState>,
    user_id: UserId,
    method_id: &str,
    label: Option<String>,
    activate: Option<bool>,
    metadata: BTreeMap<String, Value>,
    state_param: String,
    now_ms: i64,
) -> Response {
    let summary =
        match bind_first_party_fabushi_session(state, user_id, label.clone(), activate, metadata.clone())
            .await
        {
            Ok(s) => s,
            Err(resp) => return resp,
        };

    let inference_url = crate::routes::magpie_api::first_party_fabushi_inference_base_url(state);
    let instructions =
        "Connected directly using your signed-in Fabushi account (zero-setup).".to_string();
    let reg = OAuthAttemptRegistration {
        attempt_id: None,
        user_id: Some(user_id.0),
        integration_id: "fabushi".to_string(),
        method_id: method_id.to_string(),
        url: inference_url.clone(),
        instructions: instructions.clone(),
        user_code: None,
        mode: OAuthMode::Auto,
        paste: false,
        expected_state: state_param.clone(),
        pkce_verifier: None,
        redirect_uri: None,
        metadata,
        ttl_ms: Some(60_000),
    };
    let attempt = state.oauth_attempts.register_oauth_attempt(reg, now_ms, None);
    let _ = state.oauth_attempts.mark_oauth_attempt_complete(
        &attempt.attempt_id,
        Some(summary.credential_id.clone()),
        Some("Connected to Fabushi Cloud".to_string()),
        now_ms,
    );

    let extra = OAuthAttemptExtra {
        user_id: user_id.0,
        integration_id: "fabushi".to_string(),
        method_id: method_id.to_string(),
        label,
        activate,
        authorize_url: inference_url.clone(),
        verification_uri: None,
        client_id: None,
        client_secret: None,
        token_url: None,
        jwks_url: None,
        copilot_api_base_url: None,
        dpop_key_pkcs8_b64: None,
        dpop_thumbprint: None,
        is_device_flow: false,
        is_codex_device: false,
        device_code: None,
        user_code: None,
        chatgpt_plan: None,
        saved_credential_id: Arc::new(RwLock::new(Some(summary.credential_id))),
        finalization_lock: Arc::new(tokio::sync::Mutex::new(())),
    };
    state
        .integrations_runtime
        .insert_oauth_extra(attempt.attempt_id.clone(), extra);

    (
        StatusCode::OK,
        Json(StartOAuthResponse {
            attempt_id: attempt.attempt_id.clone(),
            attempt_id_camel: attempt.attempt_id,
            integration_id: attempt.integration_id,
            method_id: attempt.method_id,
            mode: attempt.mode,
            authorize_url: inference_url.clone(),
            url: inference_url,
            verification_uri: None,
            user_code: None,
            instructions,
            paste_supported: false,
            paste: false,
            state: state_param,
            redirect_uri: None,
            dpop_thumbprint: None,
            time: attempt.time,
        }),
    )
        .into_response()
}

pub(crate) async fn start_device_flow_attempt(
    state: &Arc<AppState>,
    params: StartDeviceFlowParams<'_>,
) -> Response {
    let StartDeviceFlowParams {
        user_id,
        integration_id,
        integration_name,
        method_id,
        label,
        activate,
        req_client_id,
        validated_fields,
        metadata,
        driver,
        override_cfg,
        state_param,
        now_ms,
    } = params;

    // First-party Fabushi Cloud never performs a broken self-call to `/auth/device/code`.
    if integration_id.eq_ignore_ascii_case("fabushi") {
        return complete_fabushi_first_party_oauth_attempt(
            state,
            user_id,
            method_id,
            label,
            activate,
            metadata,
            state_param,
            now_ms,
        )
        .await;
    }

    let is_codex_device = method_id.eq_ignore_ascii_case("chatgpt-headless");
    let client_id = override_cfg
        .and_then(|o| o.client_id.clone())
        .or(req_client_id)
        .or_else(|| driver.and_then(|d| d.default_client_id.clone()))
        .unwrap_or_else(|| match integration_id {
            "opencode" | "opencode-go" => OPENCODE_CLI_CLIENT_ID.to_string(),
            "github-copilot" => GITHUB_COPILOT_CLIENT_ID.to_string(),
            _ => format!("{integration_id}-cli"),
        });

    let mut copilot_api_base_url = override_cfg.and_then(|o| o.copilot_api_base_url.clone());

    let (device_code_url, token_url) = if integration_id == "github-copilot" {
        let deploy = validated_fields
            .get("deploymentType")
            .and_then(Value::as_str)
            .unwrap_or("github.com");
        if deploy == "enterprise" {
            let ent_raw = validated_fields
                .get("enterpriseUrl")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let parsed = match validate_safe_upstream_url(
                ent_raw,
                state.config.ssrf_allow_private_nets,
            ) {
                Ok(u) => u,
                Err(msg) => {
                    return err_resp(StatusCode::BAD_REQUEST, "invalid_enterprise_url", &msg);
                }
            };
            let base = parsed.as_str().trim_end_matches('/').to_string();
            if copilot_api_base_url.is_none() {
                copilot_api_base_url = Some(format!("{base}/api/v3"));
            }
            (
                override_cfg
                    .and_then(|o| o.device_code_url.clone())
                    .unwrap_or_else(|| format!("{base}/login/device/code")),
                override_cfg
                    .and_then(|o| o.token_url.clone())
                    .unwrap_or_else(|| format!("{base}/login/oauth/access_token")),
            )
        } else {
            if copilot_api_base_url.is_none() {
                copilot_api_base_url = Some(GITHUB_API_BASE_URL.to_string());
            }
            (
                override_cfg
                    .and_then(|o| o.device_code_url.clone())
                    .unwrap_or_else(|| GITHUB_DEVICE_CODE_URL.to_string()),
                override_cfg
                    .and_then(|o| o.token_url.clone())
                    .unwrap_or_else(|| GITHUB_ACCESS_TOKEN_URL.to_string()),
            )
        }
    } else if matches!(integration_id, "opencode" | "opencode-go") {
        let server_raw = validated_fields
            .get("server")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base = if let Some(s) = server_raw {
            match validate_safe_upstream_url(s, state.config.ssrf_allow_private_nets) {
                Ok(u) => u.as_str().trim_end_matches('/').to_string(),
                Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_server_url", &msg),
            }
        } else {
            OPENCODE_CONSOLE_DEFAULT_URL.to_string()
        };
        (
            override_cfg
                .and_then(|o| o.device_code_url.clone())
                .unwrap_or_else(|| format!("{base}/auth/device/code")),
            override_cfg
                .and_then(|o| o.token_url.clone())
                .unwrap_or_else(|| format!("{base}/auth/device/token")),
        )
    } else {
        let dc = override_cfg
            .and_then(|o| o.device_code_url.clone())
            .or_else(|| driver.and_then(|d| d.default_device_code_url.clone()))
            .unwrap_or_default();
        let tu = override_cfg
            .and_then(|o| o.token_url.clone())
            .or_else(|| driver.and_then(|d| d.default_token_url.clone()))
            .unwrap_or_default();
        (dc, tu)
    };

    let (_, http) = match validate_and_build_ssrf_http_client(
        &device_code_url,
        state.config.ssrf_allow_private_nets,
        Duration::from_secs(5),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(pair) => pair,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg),
    };

    let (device_code, user_code, verification_uri, authorize_url, poll_interval_secs, ttl_ms) =
        if is_codex_device {
            match start_codex_device_code(&http, Some(&device_code_url), &client_id).await {
                Ok(resp) => {
                    let uri = resp.verification_uri.clone();
                    (
                        resp.device_auth_id,
                        resp.user_code,
                        uri.clone(),
                        uri,
                        resp.interval.max(1),
                        None,
                    )
                }
                Err(e) => {
                    return err_resp(
                        StatusCode::BAD_GATEWAY,
                        "device_auth_failed",
                        &e.to_string(),
                    );
                }
            }
        } else {
            let supports_org_scope = matches!(integration_id, "opencode" | "opencode-go");
            let scope = match integration_id {
                "xai" => Some(XAI_DEVICE_SCOPE.to_string()),
                "github-copilot" => Some("read:user".to_string()),
                _ => None,
            };
            let auth_req = DeviceAuthRequest {
                device_code_url: device_code_url.clone(),
                client_id: client_id.clone(),
                scope,
                supports_org_scope,
                extra_params: BTreeMap::new(),
            };
            match start_device_authorization(&http, &auth_req).await {
                Ok(resp) => {
                    let auth_url = resp
                        .verification_uri_complete
                        .clone()
                        .unwrap_or_else(|| resp.verification_uri.clone());
                    let ttl = (resp.expires_in.clamp(30, 600) as i64).saturating_mul(1_000);
                    (
                        resp.device_code,
                        resp.user_code,
                        resp.verification_uri,
                        auth_url,
                        resp.interval.max(1),
                        Some(ttl),
                    )
                }
                Err(e) => {
                    return err_resp(
                        StatusCode::BAD_GATEWAY,
                        "device_auth_failed",
                        &e.to_string(),
                    );
                }
            }
        };

    let instructions =
        format!("Visit {verification_uri} and enter code {user_code} to link {integration_name}.");
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    let reg = OAuthAttemptRegistration {
        attempt_id: None,
        user_id: Some(user_id.0),
        integration_id: integration_id.to_string(),
        method_id: method_id.to_string(),
        url: authorize_url.clone(),
        instructions: instructions.clone(),
        user_code: Some(user_code.clone()),
        mode: OAuthMode::Auto,
        paste: false,
        expected_state: state_param.clone(),
        pkce_verifier: None,
        redirect_uri: None,
        metadata,
        ttl_ms,
    };
    let attempt = state
        .oauth_attempts
        .register_oauth_attempt(reg, now_ms, Some(cancel_tx));

    let extra = OAuthAttemptExtra {
        user_id: user_id.0,
        integration_id: integration_id.to_string(),
        method_id: method_id.to_string(),
        label,
        activate,
        authorize_url: authorize_url.clone(),
        verification_uri: Some(verification_uri.clone()),
        client_id: Some(client_id),
        client_secret: override_cfg.and_then(|o| o.client_secret.clone()),
        token_url: Some(token_url),
        jwks_url: None,
        copilot_api_base_url,
        dpop_key_pkcs8_b64: None,
        dpop_thumbprint: None,
        is_device_flow: true,
        is_codex_device,
        device_code: Some(device_code),
        user_code: Some(user_code.clone()),
        chatgpt_plan: None,
        saved_credential_id: Arc::new(RwLock::new(None)),
        finalization_lock: Arc::new(tokio::sync::Mutex::new(())),
    };
    state
        .integrations_runtime
        .insert_oauth_extra(attempt.attempt_id.clone(), extra.clone());

    let poll_ms = override_cfg
        .and_then(|o| o.device_poll_interval_ms)
        .unwrap_or_else(|| {
            if is_codex_device {
                codex_device_poll_delay_ms(poll_interval_secs)
            } else {
                poll_interval_secs.saturating_mul(1_000)
            }
        });
    let state_bg = Arc::clone(state);
    let aid_bg = attempt.attempt_id.clone();
    tokio::spawn(async move {
        let mut delay_ms = poll_ms.max(25);
        loop {
            tokio::select! {
                _ = &mut cancel_rx => { break; }
                _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
            }
            let Some(cur) = state_bg.oauth_attempts.oauth_attempt_status(&aid_bg) else {
                break;
            };
            if cur.status != AttemptState::Pending {
                break;
            }
            match poll_and_maybe_finalize_device(&state_bg, user_id, &aid_bg, &extra).await {
                DevicePollStep::StillPending { extra_delay_ms } => {
                    delay_ms = delay_ms.saturating_add(extra_delay_ms);
                }
                DevicePollStep::Terminal => break,
            }
        }
    });

    (
        StatusCode::OK,
        Json(StartOAuthResponse {
            attempt_id: attempt.attempt_id.clone(),
            attempt_id_camel: attempt.attempt_id,
            integration_id: attempt.integration_id,
            method_id: attempt.method_id,
            mode: attempt.mode,
            authorize_url: authorize_url.clone(),
            url: authorize_url,
            verification_uri: Some(verification_uri),
            user_code: Some(user_code),
            instructions,
            paste_supported: false,
            paste: false,
            state: state_param,
            redirect_uri: None,
            dpop_thumbprint: None,
            time: attempt.time,
        }),
    )
        .into_response()
}

pub(crate) async fn poll_and_maybe_finalize_device(
    state: &Arc<AppState>,
    user_id: UserId,
    attempt_id: &str,
    extra: &OAuthAttemptExtra,
) -> DevicePollStep {
    let _guard = extra.finalization_lock.lock().await;
    if extra.saved_credential_id.read().is_some() {
        return DevicePollStep::Terminal;
    }
    let Some(cur) = state.oauth_attempts.oauth_attempt_context(attempt_id) else {
        return DevicePollStep::Terminal;
    };
    if cur.status.status != AttemptState::Pending {
        return DevicePollStep::Terminal;
    }

    let now_ms = Utc::now().timestamp_millis();
    let Some(ref token_url) = extra.token_url else {
        let _ = state.oauth_attempts.fail_oauth_attempt(
            attempt_id,
            "Device token endpoint is not configured",
            now_ms,
        );
        return DevicePollStep::Terminal;
    };
    let Some(ref device_code) = extra.device_code else {
        let _ = state
            .oauth_attempts
            .fail_oauth_attempt(attempt_id, "Missing device_code", now_ms);
        return DevicePollStep::Terminal;
    };
    let (_, http) = match validate_and_build_ssrf_http_client(
        token_url,
        state.config.ssrf_allow_private_nets,
        Duration::from_secs(5),
        Duration::from_secs(15),
    )
    .await
    {
        Ok(pair) => pair,
        Err(msg) => {
            let _ = state.oauth_attempts.fail_oauth_attempt(
                attempt_id,
                format!("Device token endpoint blocked by SSRF policy: {msg}"),
                now_ms,
            );
            return DevicePollStep::Terminal;
        }
    };

    let poll_res = if extra.is_codex_device {
        let uc = extra.user_code.as_deref().unwrap_or("");
        poll_codex_device_token_once(&http, Some(token_url), device_code, uc).await
    } else {
        let cid = extra.client_id.as_deref().unwrap_or("");
        poll_device_token_once(&http, token_url, cid, device_code).await
    };

    match poll_res {
        Ok(DeviceTokenPollOutcome::Pending) => DevicePollStep::StillPending { extra_delay_ms: 0 },
        Ok(DeviceTokenPollOutcome::SlowDown { extra_secs }) => DevicePollStep::StillPending {
            extra_delay_ms: extra_secs.saturating_mul(1_000),
        },
        Ok(DeviceTokenPollOutcome::AccessDenied) => {
            let _ = state.oauth_attempts.fail_oauth_attempt(
                attempt_id,
                "Authorization denied by user",
                now_ms,
            );
            DevicePollStep::Terminal
        }
        Ok(DeviceTokenPollOutcome::ExpiredToken) => {
            let _ = state.oauth_attempts.fail_oauth_attempt(
                attempt_id,
                "Device code expired; restart sign-in",
                now_ms,
            );
            DevicePollStep::Terminal
        }
        Ok(DeviceTokenPollOutcome::SsoRequired { sso_url }) => {
            let msg = match sso_url {
                Some(u) => format!("Organization SSO authorization required: {u}"),
                None => "Organization SSO authorization required".to_string(),
            };
            let _ = state
                .oauth_attempts
                .fail_oauth_attempt(attempt_id, msg, now_ms);
            DevicePollStep::Terminal
        }
        Ok(DeviceTokenPollOutcome::SignedOut(msg)) => {
            let _ = state
                .oauth_attempts
                .fail_oauth_attempt(attempt_id, msg, now_ms);
            DevicePollStep::Terminal
        }
        Ok(DeviceTokenPollOutcome::Authorized(tok)) => {
            match persist_device_token(state, user_id, &cur, extra, tok, now_ms).await {
                Ok(cred_id) => {
                    *extra.saved_credential_id.write() = Some(cred_id.clone());
                    let _ = state.oauth_attempts.mark_oauth_attempt_complete(
                        attempt_id,
                        Some(cred_id),
                        Some("Connected".to_string()),
                        now_ms,
                    );
                }
                Err(msg) => {
                    let _ = state
                        .oauth_attempts
                        .fail_oauth_attempt(attempt_id, msg, now_ms);
                }
            }
            DevicePollStep::Terminal
        }
        Err(e) => {
            let _ = state
                .oauth_attempts
                .fail_oauth_attempt(attempt_id, e.to_string(), now_ms);
            DevicePollStep::Terminal
        }
    }
}

async fn persist_device_token(
    state: &Arc<AppState>,
    user_id: UserId,
    ctx: &OAuthAttemptContextSnapshot,
    extra: &OAuthAttemptExtra,
    tok: DeviceTokenResponse,
    now_ms: i64,
) -> Result<String, String> {
    let mut metadata = ctx.metadata.clone();
    if let Some(ref org_id) = tok.org_id {
        metadata.insert("org_id".to_string(), json!(org_id));
    }
    if let Some(ref org_name) = tok.org_name {
        metadata.insert("org_name".to_string(), json!(org_name));
    }

    if extra.integration_id == "github-copilot" {
        let api_base = extra
            .copilot_api_base_url
            .as_deref()
            .unwrap_or(GITHUB_API_BASE_URL);
        let (_, copilot_http) = validate_and_build_ssrf_http_client(
            api_base,
            state.config.ssrf_allow_private_nets,
            Duration::from_secs(5),
            Duration::from_secs(15),
        )
        .await?;
        let entitlement = verify_copilot_entitlement(&copilot_http, api_base, &tok.access_token)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(ref ep) = entitlement.api_endpoint {
            metadata.insert("copilot_api_endpoint".to_string(), json!(ep));
        }
        if let Some(ref sku) = entitlement.sku {
            metadata.insert("copilot_sku".to_string(), json!(sku));
        }
    }

    let expires_at_ms = if extra.integration_id == "xai" {
        resolve_xai_expiry_ms(tok.expires_in, &tok.access_token, now_ms)
    } else {
        tok.expires_in
            .filter(|&s| s > 0)
            .map(|s| now_ms.saturating_add(s.saturating_mul(1_000)))
    };

    let scopes: Vec<String> = tok
        .scope
        .as_deref()
        .map(|s| s.split_whitespace().map(ToOwned::to_owned).collect())
        .unwrap_or_default();

    let key = derive_credential_key(state).map_err(|e| e.to_string())?;
    let label = extra
        .label
        .clone()
        .or_else(|| tok.org_name.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{} ({})", extra.integration_id, extra.method_id));

    if crate::routes::magpie_api::is_server_multi_tenant_cloud_host(&state.config.host)
        && crate::routes::magpie_api::is_personal_chatgpt_oauth_integration(
            &extra.integration_id,
            &extra.method_id,
        )
        && !crate::routes::magpie_api::metadata_has_cloud_oauth_opt_in(&metadata)
    {
        return Err(
            "cloud_oauth_sync_disabled: Personal ChatGPT / Codex OAuth stays local-only unless explicitly opted in".to_string(),
        );
    }

    let summary = insert_credential(
        &state.db,
        &key,
        InsertCredentialInput {
            credential_id: None,
            user_id,
            integration_id: extra.integration_id.clone(),
            label,
            method_id: extra.method_id.clone(),
            value: CredentialValue::OAuth {
                access_token: tok.access_token,
                refresh_token: tok.refresh_token,
                expires_at_ms,
                client_id: extra.client_id.clone(),
                scopes,
                account_id: tok.org_id,
                email: None,
                dpop_key_pkcs8_b64: None,
            },
            metadata,
            activate: extra.activate,
        },
    )
    .map_err(|e| e.to_string())?;
    super::sync_active_integration_to_magpie(state, user_id, &summary.integration_id).await;
    Ok(summary.credential_id)
}
