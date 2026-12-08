//! OAuth 2.0 authorization-code exchange, RFC 9449 DPoP retry + immediate refresh
//! verification, and ChatGPT RS256 JWKS ID-token verification.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Response;
use chrono::Utc;
use fabushi_harness::gateway::oauth::{
    ChatGptExpiredClientTracker, CredentialValue, DPOP_HEADER_NAME, DPOP_NONCE_HEADER_NAME,
    DpopError, DpopHttpResponse, DpopKeyPair, DriverError, JwksDocument,
    OAuthAttemptContextSnapshot, PastedRedirectOutcome, enforce_google_refresh_token_presence,
    execute_dpop_request_with_retry, extract_dpop_error_code, resolve_xai_expiry_ms,
    snowflake_basic_auth_header, verify_google_dpop_refresh_at_signin, verify_rs256_jwt_with_jwks,
};
use gpui_telegram_core::types::UserId;
use serde_json::{Value, json};

use crate::routes::err_resp;
use crate::server::AppState;

use super::store::{
    CredentialSummary, InsertCredentialInput, derive_credential_key, get_credential_summary,
    insert_credential,
};
use super::{OAuthAttemptExtra, validate_and_build_ssrf_http_client};

pub(crate) async fn finalize_oauth_outcome(
    state: &Arc<AppState>,
    user_id: UserId,
    ctx: &OAuthAttemptContextSnapshot,
    extra: &OAuthAttemptExtra,
    outcome: &PastedRedirectOutcome,
    label_override: Option<String>,
    activate_override: Option<bool>,
) -> Result<CredentialSummary, Response> {
    let _guard = extra.finalization_lock.lock().await;
    let key = derive_credential_key(state).map_err(|e| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "key_error",
            &e.to_string(),
        )
    })?;

    // Idempotent check: if already finalized, return existing saved credential summary.
    if let Some(existing_id) = extra.saved_credential_id.read().clone()
        && let Ok(Some(summary)) = get_credential_summary(&state.db, &key, user_id, &existing_id)
    {
        return Ok(summary);
    }

    let now_ms = Utc::now().timestamp_millis();
    let mut metadata = ctx.metadata.clone();

    let (cred_value, inferred_label) = match outcome {
        PastedRedirectOutcome::ProviderError { error, description } => {
            let msg = match description {
                Some(d) => format!("{error}: {d}"),
                None => error.clone(),
            };
            let _ = state
                .oauth_attempts
                .fail_oauth_attempt(&ctx.attempt_id, msg.clone(), now_ms);
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "oauth_provider_error",
                &msg,
            ));
        }
        PastedRedirectOutcome::ImplicitToken {
            access_token,
            expires_in,
            ..
        } => {
            let expires_at_ms = expires_in
                .filter(|&s| s > 0)
                .map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
            (
                CredentialValue::OAuth {
                    access_token: access_token.clone(),
                    refresh_token: None,
                    expires_at_ms,
                    client_id: extra.client_id.clone(),
                    scopes: Vec::new(),
                    account_id: None,
                    email: None,
                    dpop_key_pkcs8_b64: None,
                },
                None,
            )
        }
        PastedRedirectOutcome::Code(code) => {
            match exchange_authorization_code(
                state,
                user_id,
                ctx,
                extra,
                code,
                &mut metadata,
                now_ms,
            )
            .await
            {
                Ok(pair) => pair,
                Err((status, err_code, detail)) => {
                    let _ = state.oauth_attempts.fail_oauth_attempt(
                        &ctx.attempt_id,
                        detail.clone(),
                        now_ms,
                    );
                    return Err(err_resp(status, err_code, &detail));
                }
            }
        }
    };

    let label = label_override
        .or_else(|| extra.label.clone())
        .or(inferred_label)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("{} ({})", extra.integration_id, extra.method_id));
    let activate = activate_override.or(extra.activate);

    if crate::routes::magpie_api::is_server_multi_tenant_cloud_host(&state.config.host)
        && crate::routes::magpie_api::is_personal_chatgpt_oauth_integration(
            &extra.integration_id,
            &extra.method_id,
        )
        && !crate::routes::magpie_api::metadata_has_cloud_oauth_opt_in(&metadata)
    {
        let _ = state.oauth_attempts.fail_oauth_attempt(
            &ctx.attempt_id,
            "cloud_oauth_sync_disabled".to_string(),
            now_ms,
        );
        return Err(crate::routes::magpie_api::cloud_oauth_sync_disabled_response());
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
            value: cred_value,
            metadata,
            activate,
        },
    )
    .map_err(|e| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store_error",
            &e.to_string(),
        )
    })?;

    super::sync_active_integration_to_magpie(state, user_id, &summary.integration_id).await;
    *extra.saved_credential_id.write() = Some(summary.credential_id.clone());
    let _ = state.oauth_attempts.mark_oauth_attempt_complete(
        &ctx.attempt_id,
        Some(summary.credential_id.clone()),
        Some("Connected".to_string()),
        now_ms,
    );
    Ok(summary)
}

async fn exchange_authorization_code(
    state: &Arc<AppState>,
    user_id: UserId,
    ctx: &OAuthAttemptContextSnapshot,
    extra: &OAuthAttemptExtra,
    code: &str,
    metadata: &mut BTreeMap<String, Value>,
    now_ms: i64,
) -> Result<(CredentialValue, Option<String>), (StatusCode, &'static str, String)> {
    // ChatGPT reconnect check: verify callback client_id matches saved expired client_id.
    if let Some(ref plan) = extra.chatgpt_plan {
        ChatGptExpiredClientTracker::verify_reconnect_callback(
            plan,
            ctx.callback_client_id.as_deref(),
        )
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                "chatgpt_reconnect_mismatch",
                e.to_string(),
            )
        })?;
    }

    let Some(ref token_url) = extra.token_url else {
        return Err((
            StatusCode::BAD_GATEWAY,
            "missing_token_endpoint",
            format!(
                "No token endpoint configured for '{}'",
                extra.integration_id
            ),
        ));
    };

    let (_, http) = validate_and_build_ssrf_http_client(
        token_url,
        state.config.ssrf_allow_private_nets,
        Duration::from_secs(5),
        Duration::from_secs(15),
    )
    .await
    .map_err(|reason| (StatusCode::BAD_REQUEST, "unsafe_upstream_url", reason))?;
    let client_id = extra.client_id.as_deref().unwrap_or("");
    let redirect_uri = ctx.redirect_uri.as_deref().unwrap_or("");
    let verifier = ctx.pkce_verifier.as_deref().unwrap_or("");

    let mut form: BTreeMap<String, String> = BTreeMap::new();
    form.insert("grant_type".to_string(), "authorization_code".to_string());
    form.insert("code".to_string(), code.to_string());
    if !redirect_uri.is_empty() {
        form.insert("redirect_uri".to_string(), redirect_uri.to_string());
    }
    if !client_id.is_empty() {
        form.insert("client_id".to_string(), client_id.to_string());
    }
    if !verifier.is_empty() {
        form.insert("code_verifier".to_string(), verifier.to_string());
    }
    if let Some(ref secret) = extra.client_secret
        && extra.integration_id != "snowflake-cortex"
    {
        form.insert("client_secret".to_string(), secret.clone());
    }

    // Google AI Ultra Plan: exchange with genuine RFC 9449 DPoP proof + bounded 2x retry.
    let token_val: Value = if extra.integration_id == "google-ai-plan" {
        let Some(ref pkcs8_b64) = extra.dpop_key_pkcs8_b64 else {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "missing_dpop_key",
                "Missing DPoP keypair for Google AI Ultra attempt".to_string(),
            ));
        };
        let dpop_key = DpopKeyPair::from_pkcs8_b64(pkcs8_b64).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_dpop_key",
                e.to_string(),
            )
        })?;
        exchange_with_dpop_retry(&http, token_url, &form, &dpop_key).await?
    } else {
        let mut req_builder = http
            .post(token_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form);
        if extra.integration_id == "snowflake-cortex"
            && let Some(ref secret) = extra.client_secret
        {
            req_builder = req_builder.header(
                reqwest::header::AUTHORIZATION,
                snowflake_basic_auth_header(client_id, secret),
            );
        }
        let resp = tokio::time::timeout(Duration::from_secs(15), req_builder.send())
            .await
            .map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "token_exchange_timeout",
                    "OAuth token exchange timed out".to_string(),
                )
            })?
            .map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    "token_exchange_failed",
                    e.to_string(),
                )
            })?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, "token_read_failed", e.to_string()))?;
        if !status.is_success() {
            let mapped = if status.is_client_error() {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            return Err((
                mapped,
                "oauth_token_exchange_rejected",
                format!(
                    "Token endpoint returned HTTP {}: {}",
                    status.as_u16(),
                    fabushi_harness::gateway::redact_oauth_error_body(&text)
                ),
            ));
        }
        serde_json::from_str::<Value>(&text).map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                "invalid_token_json",
                format!("Invalid token JSON from upstream: {e}"),
            )
        })?
    };

    finalize_parsed_token_response(
        TokenFinalizeParams {
            state,
            user_id,
            extra,
            http: &http,
            token_url,
            client_id,
            token_val,
            now_ms,
        },
        metadata,
    )
    .await
}

async fn exchange_with_dpop_retry(
    http: &reqwest::Client,
    token_url: &str,
    form: &BTreeMap<String, String>,
    dpop_key: &DpopKeyPair,
) -> Result<Value, (StatusCode, &'static str, String)> {
    let url_owned = token_url.to_string();
    let form_owned = form.clone();
    let retry_res = execute_dpop_request_with_retry(
        dpop_key,
        "POST",
        token_url,
        None,
        None,
        None,
        move |proof| {
            let client = http.clone();
            let url = url_owned.clone();
            let form_params = form_owned.clone();
            async move {
                let resp = tokio::time::timeout(
                    Duration::from_secs(15),
                    client
                        .post(&url)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .header(DPOP_HEADER_NAME, proof)
                        .form(&form_params)
                        .send(),
                )
                .await
                .map_err(|_| DpopError::Transport("DPoP token exchange timed out".to_string()))?
                .map_err(|e| DpopError::Transport(e.to_string()))?;

                let status = resp.status().as_u16();
                let dpop_nonce = resp
                    .headers()
                    .get(DPOP_NONCE_HEADER_NAME)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let date_header = resp
                    .headers()
                    .get(reqwest::header::DATE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let www_auth = resp
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let body = resp
                    .text()
                    .await
                    .map_err(|e| DpopError::Transport(e.to_string()))?;
                let error_code = extract_dpop_error_code(&body, www_auth.as_deref());
                let payload = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
                Ok(DpopHttpResponse {
                    status,
                    dpop_nonce,
                    date_header,
                    error_code,
                    payload,
                })
            }
        },
    )
    .await
    .map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            "dpop_exchange_failed",
            e.to_string(),
        )
    })?;

    if !(200..300).contains(&retry_res.response.status) {
        let mapped = if (400..500).contains(&retry_res.response.status) {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::BAD_GATEWAY
        };
        return Err((
            mapped,
            "dpop_token_exchange_rejected",
            retry_res.response.error_code.unwrap_or_else(|| {
                format!("DPoP token exchange HTTP {}", retry_res.response.status)
            }),
        ));
    }
    Ok(retry_res.response.payload)
}

struct TokenFinalizeParams<'a> {
    state: &'a Arc<AppState>,
    user_id: UserId,
    extra: &'a OAuthAttemptExtra,
    http: &'a reqwest::Client,
    token_url: &'a str,
    client_id: &'a str,
    token_val: Value,
    now_ms: i64,
}

async fn finalize_parsed_token_response(
    params: TokenFinalizeParams<'_>,
    metadata: &mut BTreeMap<String, Value>,
) -> Result<(CredentialValue, Option<String>), (StatusCode, &'static str, String)> {
    let TokenFinalizeParams {
        state,
        user_id,
        extra,
        http,
        token_url,
        client_id,
        token_val,
        now_ms,
    } = params;
    let access_token = token_val
        .get("access_token")
        .or_else(|| token_val.get("key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_GATEWAY,
                "missing_access_token",
                "Token response did not contain a non-empty access_token".to_string(),
            )
        })?
        .to_string();

    let mut refresh_token = token_val
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let expires_in = token_val.get("expires_in").and_then(Value::as_i64);
    let mut email = token_val
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut account_id = token_val
        .get("account_id")
        .or_else(|| token_val.get("org_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let scopes: Vec<String> = token_val
        .get("scope")
        .and_then(Value::as_str)
        .map(|s| s.split_whitespace().map(ToOwned::to_owned).collect())
        .unwrap_or_default();

    // Google AI Ultra Plan: enforce refresh_token presence & verify DPoP refresh immediately!
    let mut final_access_token = access_token;
    if extra.integration_id == "google-ai-plan" {
        let store_key = format!("u:{}", user_id.0);
        let rt = enforce_google_refresh_token_presence(
            refresh_token.as_deref(),
            &store_key,
            &state.integrations_runtime.google_reconsent_store,
        )
        .map_err(|e| match e {
            DriverError::GoogleReconsentRequired => (
                StatusCode::BAD_REQUEST,
                "google_reconsent_required",
                e.to_string(),
            ),
            other => (
                StatusCode::BAD_REQUEST,
                "google_auth_error",
                other.to_string(),
            ),
        })?;
        if let Some(ref pkcs8_b64) = extra.dpop_key_pkcs8_b64 {
            let dpop_key = DpopKeyPair::from_pkcs8_b64(pkcs8_b64).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_dpop_key",
                    e.to_string(),
                )
            })?;
            let refresh_check =
                verify_google_dpop_refresh_at_signin(http, token_url, client_id, rt, &dpop_key)
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::BAD_GATEWAY,
                            "dpop_refresh_verify_failed",
                            e.to_string(),
                        )
                    })?;
            if let Some(new_at) = refresh_check
                .response
                .payload
                .get("access_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                final_access_token = new_at.to_string();
            }
            if let Some(new_rt) = refresh_check
                .response
                .payload
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                refresh_token = Some(new_rt.to_string());
            }
            if let Some(ref thumb) = extra.dpop_thumbprint {
                metadata.insert("dpop_thumbprint".to_string(), json!(thumb));
            }
            metadata.insert("dpop_refresh_verified".to_string(), json!(true));
        }
    }

    // ChatGPT: verify RS256 ID token against configured JWKS when id_token is present.
    if extra.integration_id == "chatgpt"
        || extra
            .method_id
            .eq_ignore_ascii_case("chatgpt-token-sharing")
    {
        if let Some(id_token) = token_val
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(ref jwks_url) = extra.jwks_url
        {
            let (_, jwks_http) = validate_and_build_ssrf_http_client(
                jwks_url,
                state.config.ssrf_allow_private_nets,
                Duration::from_secs(5),
                Duration::from_secs(15),
            )
            .await
            .map_err(|reason| (StatusCode::BAD_REQUEST, "unsafe_upstream_url", reason))?;
            let jwks_resp =
                tokio::time::timeout(Duration::from_secs(10), jwks_http.get(jwks_url).send())
                    .await
                    .map_err(|_| {
                        (
                            StatusCode::BAD_GATEWAY,
                            "jwks_fetch_timeout",
                            "JWKS fetch timed out".to_string(),
                        )
                    })?
                    .map_err(|e| (StatusCode::BAD_GATEWAY, "jwks_fetch_failed", e.to_string()))?;
            let jwks: JwksDocument = jwks_resp.json().await.map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    "jwks_parse_failed",
                    format!("Invalid JWKS JSON: {e}"),
                )
            })?;
            let claims =
                verify_rs256_jwt_with_jwks(id_token, &jwks, Utc::now().timestamp(), None, None)
                    .map_err(|e| (StatusCode::BAD_REQUEST, "id_token_invalid", e.to_string()))?;
            if email.is_none() {
                email = claims.email;
            }
            if account_id.is_none() {
                account_id = claims.account_id.or(claims.sub);
            }
            metadata.insert("id_token_verified".to_string(), json!(true));
        }
        if !client_id.is_empty() {
            state
                .integrations_runtime
                .chatgpt_expired_clients
                .clear(client_id);
        }
    }

    let expires_at_ms = if extra.integration_id == "xai" {
        resolve_xai_expiry_ms(expires_in, &final_access_token, now_ms)
    } else {
        expires_in
            .filter(|&s| s > 0)
            .map(|s| now_ms.saturating_add(s.saturating_mul(1_000)))
    };

    let inferred_label = email.clone().or_else(|| account_id.clone());
    let value = CredentialValue::OAuth {
        access_token: final_access_token,
        refresh_token,
        expires_at_ms,
        client_id: extra.client_id.clone(),
        scopes,
        account_id,
        email,
        dpop_key_pkcs8_b64: extra.dpop_key_pkcs8_b64.clone(),
    };
    Ok((value, inferred_label))
}
