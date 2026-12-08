//! RFC 8628 Device Authorization Grant (`fabushi`, `opencode`, `opencode-go`,
//! `github-copilot` + Enterprise, `xai` SuperGrok) and Codex headless device flow
//! (`openai` `chatgpt-headless`) start, cancelable background polling, and persistence.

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
    FABUSHI_CLI_CLIENT_ID, GITHUB_ACCESS_TOKEN_URL, GITHUB_API_BASE_URL, GITHUB_COPILOT_CLIENT_ID,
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

use crate::routes::err_resp;
use crate::server::AppState;

use super::oauth_connect::StartOAuthResponse;
use super::store::{InsertCredentialInput, derive_credential_key, insert_credential};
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

    let is_codex_device = method_id.eq_ignore_ascii_case("chatgpt-headless");
    let client_id = override_cfg
        .and_then(|o| o.client_id.clone())
        .or(req_client_id)
        .or_else(|| driver.and_then(|d| d.default_client_id.clone()))
        .unwrap_or_else(|| match integration_id {
            "fabushi" => FABUSHI_CLI_CLIENT_ID.to_string(),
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
    } else if matches!(integration_id, "fabushi" | "opencode" | "opencode-go") {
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
        } else if integration_id == "fabushi" {
            "https://connect.ombhrum.com".to_string()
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
            let supports_org_scope =
                matches!(integration_id, "fabushi" | "opencode" | "opencode-go");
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
