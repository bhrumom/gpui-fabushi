//! OAuth 2.0 PKCE S256, Paste-Redirect Fallback, Loopback Listener, RFC 8628 Device
//! Flow, Codex Headless Device Flow, and Google AI Ultra RFC 9449 DPoP connect handlers.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use fabushi_harness::gateway::oauth::{
    AttemptTime, CHATGPT_AUTHORIZE_URL, CHATGPT_JWKS_URL, ChatGptSignInPlan, ConnectMethodKind,
    CredentialValue, DpopKeyPair, GITLAB_CALLBACK_PATH, GITLAB_DEFAULT_INSTANCE_URL,
    LoopbackBindOptions, OAuthAttemptRegistration, OAuthMode, PkceChallenge,
    build_anthropic_oauth_authorize_url, build_chatgpt_authorize_url,
    build_digitalocean_authorize_url, build_gitlab_authorize_url,
    build_google_ai_plan_authorize_url, build_openrouter_authorize_url, build_poe_authorize_url,
    build_snowflake_authorize_url, driver_for_integration, generate_oauth_state,
    start_loopback_listener, validate_form_answers,
};
use gpui_telegram_core::types::UserId;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::routes::err_resp;
use crate::routes::magpie_api::{
    CLOUD_OAUTH_SYNC_METADATA_KEY, cloud_oauth_sync_disabled_response,
    header_allows_cloud_oauth_sync, is_personal_chatgpt_oauth_integration,
    is_server_multi_tenant_cloud_host,
};
use crate::server::{AppState, AuthBearer};

use super::connect::{select_connect_method, strip_secret_fields_for_metadata};
use super::oauth_device::{StartDeviceFlowParams, start_device_flow_attempt};
pub use super::oauth_lifecycle::{cancel_oauth_attempt, complete_oauth_attempt, get_oauth_attempt};
use super::store::{derive_credential_key, get_credential_decrypted, list_credentials};
use super::{
    OAuthAttemptExtra, resolve_integration, validate_metadata_urls, validate_safe_upstream_url,
};

#[derive(Debug, Default, Deserialize)]
struct StartOAuthRequest {
    #[serde(default, alias = "methodID")]
    method_id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default, alias = "answers", alias = "form")]
    fields: BTreeMap<String, Value>,
    #[serde(default)]
    metadata: BTreeMap<String, Value>,
    #[serde(default)]
    activate: Option<bool>,
    #[serde(default, alias = "clientId", alias = "clientID")]
    client_id: Option<String>,
    #[serde(default)]
    start_loopback: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartOAuthResponse {
    pub attempt_id: String,
    #[serde(rename = "attemptID")]
    pub attempt_id_camel: String,
    pub integration_id: String,
    pub method_id: String,
    pub mode: OAuthMode,
    pub authorize_url: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    pub instructions: String,
    pub paste_supported: bool,
    pub paste: bool,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpop_thumbprint: Option<String>,
    pub time: AttemptTime,
}

fn rewrite_url_base_preserving_query(built_url: &str, base_override: &str) -> String {
    let Ok(orig) = Url::parse(built_url) else {
        return built_url.to_string();
    };
    let Ok(mut target) = Url::parse(base_override) else {
        return built_url.to_string();
    };
    target.set_query(orig.query());
    target.to_string()
}

fn build_codex_browser_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkceChallenge,
    state: &str,
) -> Result<String, String> {
    let mut url = Url::parse(CHATGPT_AUTHORIZE_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid profile email offline_access")
        .append_pair("state", state)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", pkce.method);
    Ok(url.to_string())
}

pub async fn start_oauth(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.oauth_attempts.scrub_at(now_ms);
    state
        .integrations_runtime
        .prune_evicted(&state.oauth_attempts);

    let req: StartOAuthRequest = if body.is_empty() {
        StartOAuthRequest::default()
    } else {
        let raw_val: Value = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed JSON: {e}"),
                );
            }
        };
        // Anti-SSRF: never accept arbitrary upstream OAuth URLs from untrusted client payloads.
        for forbidden in [
            "token_url",
            "tokenUrl",
            "device_code_url",
            "deviceCodeUrl",
            "authorize_url",
            "authorizeUrl",
            "revoke_url",
            "revokeUrl",
            "jwks_url",
            "jwksUrl",
        ] {
            if raw_val.get(forbidden).is_some() {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "disallowed_endpoint_override",
                    &format!("Client-supplied '{forbidden}' is forbidden"),
                );
            }
        }
        match serde_json::from_value(raw_val) {
            Ok(parsed) => parsed,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    &format!("Invalid connect/oauth request: {e}"),
                );
            }
        }
    };

    let Some(resolved) = resolve_integration(&state, auth.user_id, &id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "integration_not_found",
            &format!("Unknown integration '{id}'"),
        );
    };

    // First-party Fabushi Cloud uses the caller's already-authenticated Fabushi session directly,
    // supporting both `"session"` and legacy `"device"` client requests without calling any
    // nonexistent `/auth/device/code` endpoint.
    if resolved.info.id.eq_ignore_ascii_case("fabushi") {
        let req_method = req
            .method_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let supported = req_method.is_none_or(|m| {
            m.eq_ignore_ascii_case("session") || m.eq_ignore_ascii_case("device")
        });
        if !supported {
            return err_resp(
                StatusCode::NOT_FOUND,
                "integration_method_not_found",
                &format!(
                    "Method '{}' not supported for first-party Fabushi Cloud",
                    req_method.unwrap_or_default()
                ),
            );
        }
        if let Err(msg) = validate_metadata_urls(&req.metadata, state.config.ssrf_allow_private_nets)
        {
            return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg);
        }
        if let Some(server_raw) = req
            .fields
            .get("server")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(msg) =
                validate_safe_upstream_url(server_raw, state.config.ssrf_allow_private_nets)
            {
                return err_resp(StatusCode::BAD_REQUEST, "invalid_server_url", &msg);
            }
        }
        let state_param = match generate_oauth_state() {
            Ok(s) => s,
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "oauth_entropy_failed",
                    &e.to_string(),
                );
            }
        };
        return super::oauth_device::complete_fabushi_first_party_oauth_attempt(
            &state,
            auth.user_id,
            req_method.unwrap_or("session"),
            req.label,
            req.activate,
            req.metadata,
            state_param,
            now_ms,
        )
        .await;
    }

    let method = match select_connect_method(
        &resolved.info.methods,
        ConnectMethodKind::OAuth,
        req.method_id.as_deref(),
    ) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    let explicit_cloud_oauth_opt_in = header_allows_cloud_oauth_sync(&headers);
    if is_server_multi_tenant_cloud_host(&state.config.host)
        && is_personal_chatgpt_oauth_integration(&resolved.info.id, &method.id)
        && !explicit_cloud_oauth_opt_in
    {
        return cloud_oauth_sync_disabled_response();
    }

    let validated_fields = match validate_form_answers(&method.fields, &req.fields) {
        Ok(v) => v,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_form_fields",
                &e.to_string(),
            );
        }
    };

    if let Err(msg) = validate_metadata_urls(&req.metadata, state.config.ssrf_allow_private_nets) {
        return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg);
    }
    let mut metadata = req.metadata;
    metadata.remove(CLOUD_OAUTH_SYNC_METADATA_KEY);
    for (k, v) in strip_secret_fields_for_metadata(method, &validated_fields) {
        metadata.insert(k, v);
    }
    if explicit_cloud_oauth_opt_in {
        metadata.insert(CLOUD_OAUTH_SYNC_METADATA_KEY.to_string(), json!(true));
    }

    let integration_id = resolved.info.id.clone();
    let driver = driver_for_integration(&integration_id);
    let override_cfg = state.integrations_runtime.driver_override(&integration_id);

    let state_param = match generate_oauth_state() {
        Ok(s) => s,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "oauth_entropy_failed",
                &e.to_string(),
            );
        }
    };

    let is_device = method.id.eq_ignore_ascii_case("device")
        || method.id.eq_ignore_ascii_case("chatgpt-headless");
    if is_device {
        return start_device_flow_attempt(
            &state,
            StartDeviceFlowParams {
                user_id: auth.user_id,
                integration_id: &integration_id,
                integration_name: &resolved.info.name,
                method_id: &method.id,
                label: req.label,
                activate: req.activate,
                req_client_id: req.client_id,
                validated_fields: &validated_fields,
                metadata,
                driver: driver.as_ref(),
                override_cfg: override_cfg.as_ref(),
                state_param,
                now_ms,
            },
        )
        .await;
    }

    start_browser_pkce_attempt(
        &state,
        StartBrowserFlowParams {
            user_id: auth.user_id,
            integration_id: &integration_id,
            integration_name: &resolved.info.name,
            method,
            label: req.label,
            activate: req.activate,
            req_client_id: req.client_id,
            start_loopback: req.start_loopback,
            validated_fields: &validated_fields,
            metadata,
            driver: driver.as_ref(),
            override_cfg: override_cfg.as_ref(),
            state_param,
            now_ms,
        },
    )
    .await
}

struct StartBrowserFlowParams<'a> {
    user_id: UserId,
    integration_id: &'a str,
    integration_name: &'a str,
    method: &'a fabushi_harness::gateway::ConnectMethod,
    label: Option<String>,
    activate: Option<bool>,
    req_client_id: Option<String>,
    start_loopback: Option<bool>,
    validated_fields: &'a BTreeMap<String, Value>,
    metadata: BTreeMap<String, Value>,
    driver: Option<&'a fabushi_harness::gateway::ProviderDriverDescriptor>,
    override_cfg: Option<&'a super::DriverEndpointOverride>,
    state_param: String,
    now_ms: i64,
}

async fn start_browser_pkce_attempt(
    state: &Arc<AppState>,
    params: StartBrowserFlowParams<'_>,
) -> Response {
    let StartBrowserFlowParams {
        user_id,
        integration_id,
        integration_name,
        method,
        label,
        activate,
        req_client_id,
        start_loopback,
        validated_fields,
        metadata,
        driver,
        override_cfg,
        state_param,
        now_ms,
    } = params;
    let pkce = match PkceChallenge::generate() {
        Ok(p) => p,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "pkce_generation_failed",
                &e.to_string(),
            );
        }
    };

    let mode = method.mode.unwrap_or(OAuthMode::Auto);
    let wants_loopback = mode == OAuthMode::Auto && start_loopback.unwrap_or(true);
    let callback_path = match integration_id {
        "google-ai-plan" => "/oauth2callback",
        "gitlab" => GITLAB_CALLBACK_PATH,
        "chatgpt" | "openai" => "/auth/callback",
        _ => "/callback",
    };

    let loopback_handle = if wants_loopback {
        match start_loopback_listener(
            state_param.clone(),
            LoopbackBindOptions {
                preferred_port: None,
                fallback_port: None,
                callback_path: callback_path.to_string(),
                cancel_existing_on_busy: false,
                max_retries: 1,
                retry_delay_ms: 50,
                enable_fragment_bootstrap: integration_id == "digitalocean",
            },
        )
        .await
        {
            Ok(h) => Some(h),
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "loopback_bind_failed",
                    &e.to_string(),
                );
            }
        }
    } else {
        None
    };

    let redirect_uri = loopback_handle
        .as_ref()
        .map(|h| h.redirect_uri.clone())
        .unwrap_or_else(|| {
            if integration_id == "anthropic" {
                "https://console.anthropic.com/oauth/code/callback".to_string()
            } else {
                format!("http://127.0.0.1:1455{callback_path}")
            }
        });

    let client_id = override_cfg
        .and_then(|o| o.client_id.clone())
        .or(req_client_id)
        .or_else(|| driver.and_then(|d| d.default_client_id.clone()))
        .unwrap_or_else(|| format!("fabushi-{integration_id}-client"));

    // Resolve ChatGPT expired-client reconnect vs fresh dynamic account plan.
    let is_chatgpt_token_sharing =
        integration_id == "chatgpt" || method.id.eq_ignore_ascii_case("chatgpt-token-sharing");
    let chatgpt_plan = if is_chatgpt_token_sharing {
        let active_hint = derive_credential_key(state).ok().and_then(|k| {
            list_credentials(&state.db, &k, user_id, Some(integration_id))
                .ok()?
                .into_iter()
                .find(|c| c.active)
                .and_then(|c| {
                    get_credential_decrypted(&state.db, &k, user_id, &c.credential_id).ok()?
                })
        });
        let (active_cid, active_email) = match active_hint.as_ref().map(|d| &d.value) {
            Some(CredentialValue::OAuth {
                client_id: cid,
                email,
                ..
            }) => (cid.as_deref(), email.as_deref()),
            _ => (None, None),
        };
        Some(
            state
                .integrations_runtime
                .chatgpt_expired_clients
                .resolve_signin_plan(active_cid, active_email),
        )
    } else {
        None
    };

    // Generate P-256 RFC 9449 DPoP keypair for Google AI Ultra Plan.
    let (dpop_key_pkcs8_b64, dpop_thumbprint) = if integration_id == "google-ai-plan" {
        let kp = match DpopKeyPair::generate() {
            Ok(k) => k,
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "dpop_key_failed",
                    &e.to_string(),
                );
            }
        };
        let pkcs8 = match kp.to_pkcs8_b64() {
            Ok(p) => p.to_string(),
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "dpop_encode_failed",
                    &e.to_string(),
                );
            }
        };
        let thumb = match kp.jwk_thumbprint() {
            Ok(t) => t,
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "dpop_thumbprint_failed",
                    &e.to_string(),
                );
            }
        };
        (Some(pkcs8), Some(thumb))
    } else {
        (None, None)
    };

    let mut token_url = override_cfg
        .and_then(|o| o.token_url.clone())
        .or_else(|| driver.and_then(|d| d.default_token_url.clone()));

    let built_authorize_res: Result<String, String> = match integration_id {
        "chatgpt" => {
            let plan = chatgpt_plan
                .as_ref()
                .unwrap_or(&ChatGptSignInPlan::NewDynamicAccount);
            let host_uuid = uuid::Uuid::new_v4().to_string();
            build_chatgpt_authorize_url(&redirect_uri, &pkce, &state_param, &host_uuid, plan)
                .map_err(|e| e.to_string())
        }
        "openai" if is_chatgpt_token_sharing => {
            let plan = chatgpt_plan
                .as_ref()
                .unwrap_or(&ChatGptSignInPlan::NewDynamicAccount);
            let host_uuid = uuid::Uuid::new_v4().to_string();
            build_chatgpt_authorize_url(&redirect_uri, &pkce, &state_param, &host_uuid, plan)
                .map_err(|e| e.to_string())
        }
        "openai" => {
            build_codex_browser_authorize_url(&client_id, &redirect_uri, &pkce, &state_param)
        }
        "google-ai-plan" => {
            let reconsent = state
                .integrations_runtime
                .google_reconsent_store
                .is_reconsent_required(&format!("u:{}", user_id.0));
            build_google_ai_plan_authorize_url(
                &client_id,
                &redirect_uri,
                &pkce,
                &state_param,
                reconsent,
            )
            .map_err(|e| e.to_string())
        }
        "anthropic" => {
            build_anthropic_oauth_authorize_url(&client_id, &redirect_uri, &pkce, &state_param)
                .map_err(|e| e.to_string())
        }
        "gitlab" => {
            let inst_raw = validated_fields
                .get("instanceUrl")
                .and_then(Value::as_str)
                .unwrap_or(GITLAB_DEFAULT_INSTANCE_URL);
            match validate_safe_upstream_url(inst_raw, state.config.ssrf_allow_private_nets) {
                Ok(u) => {
                    let base = u.as_str().trim_end_matches('/').to_string();
                    match crate::security::ssrf::validate_outbound_url(
                        &base,
                        state.config.ssrf_allow_private_nets,
                    )
                    .await
                    {
                        Ok(_) => {
                            if override_cfg.and_then(|o| o.token_url.as_ref()).is_none() {
                                token_url = Some(format!("{base}/oauth/token"));
                            }
                            build_gitlab_authorize_url(
                                &base,
                                &client_id,
                                &redirect_uri,
                                &pkce,
                                &state_param,
                            )
                        }
                        Err(msg) => Err(msg),
                    }
                }
                Err(msg) => Err(msg),
            }
        }
        "openrouter" => build_openrouter_authorize_url(&redirect_uri, &pkce),
        "poe" => build_poe_authorize_url(&client_id, &redirect_uri, &pkce, &state_param),
        "digitalocean" => build_digitalocean_authorize_url(&client_id, &redirect_uri, &state_param),
        "snowflake-cortex" => {
            let acct = validated_fields
                .get("account")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let clean_acct = acct.trim().trim_end_matches(".snowflakecomputing.com");
            let valid_acct = !clean_acct.is_empty()
                && !clean_acct.starts_with('.')
                && !clean_acct.ends_with('.')
                && !clean_acct.contains("..")
                && clean_acct
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
            if !valid_acct {
                Err("invalid Snowflake account identifier".to_string())
            } else {
                let role = validated_fields.get("role").and_then(Value::as_str);
                if override_cfg.and_then(|o| o.token_url.as_ref()).is_none() {
                    token_url = Some(format!(
                        "https://{clean_acct}.snowflakecomputing.com/oauth/token-request"
                    ));
                }
                build_snowflake_authorize_url(
                    clean_acct,
                    &client_id,
                    &redirect_uri,
                    &pkce,
                    &state_param,
                    role,
                )
            }
        }
        _ => Err(format!(
            "No browser OAuth flow implemented for '{integration_id}'"
        )),
    };

    let raw_authorize_url = match built_authorize_res {
        Ok(u) => u,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_oauth_params", &msg),
    };
    let authorize_url = match override_cfg.and_then(|o| o.authorize_url.as_deref()) {
        Some(base_override) => rewrite_url_base_preserving_query(&raw_authorize_url, base_override),
        None => raw_authorize_url,
    };

    let instructions = if mode == OAuthMode::Code {
        format!(
            "Open the authorization link for {integration_name}, complete sign-in, and paste the authorization code."
        )
    } else {
        format!(
            "Complete sign-in with {integration_name} in your browser, or paste the final redirect URL if running remotely."
        )
    };

    let reg = OAuthAttemptRegistration {
        attempt_id: None,
        user_id: Some(user_id.0),
        integration_id: integration_id.to_string(),
        method_id: method.id.clone(),
        url: authorize_url.clone(),
        instructions: instructions.clone(),
        user_code: None,
        mode,
        paste: method.paste,
        expected_state: state_param.clone(),
        pkce_verifier: Some(pkce.verifier),
        redirect_uri: Some(redirect_uri.clone()),
        metadata,
        ttl_ms: None,
    };

    let attempt = match loopback_handle {
        Some(server) => state
            .oauth_attempts
            .register_loopback_oauth_attempt(reg, server, now_ms),
        None => state
            .oauth_attempts
            .register_oauth_attempt(reg, now_ms, None),
    };

    let jwks_url = override_cfg.and_then(|o| o.jwks_url.clone()).or_else(|| {
        if is_chatgpt_token_sharing {
            Some(CHATGPT_JWKS_URL.to_string())
        } else {
            None
        }
    });

    state.integrations_runtime.insert_oauth_extra(
        attempt.attempt_id.clone(),
        OAuthAttemptExtra {
            user_id: user_id.0,
            integration_id: integration_id.to_string(),
            method_id: method.id.clone(),
            label,
            activate,
            authorize_url: authorize_url.clone(),
            verification_uri: None,
            client_id: Some(client_id),
            client_secret: override_cfg.and_then(|o| o.client_secret.clone()),
            token_url,
            jwks_url,
            copilot_api_base_url: None,
            dpop_key_pkcs8_b64,
            dpop_thumbprint: dpop_thumbprint.clone(),
            is_device_flow: false,
            is_codex_device: false,
            device_code: None,
            user_code: None,
            chatgpt_plan,
            saved_credential_id: Arc::new(RwLock::new(None)),
            finalization_lock: Arc::new(tokio::sync::Mutex::new(())),
        },
    );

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
            verification_uri: None,
            user_code: None,
            instructions,
            paste_supported: attempt.paste,
            paste: attempt.paste,
            state: state_param,
            redirect_uri: Some(redirect_uri),
            dpop_thumbprint,
            time: attempt.time,
        }),
    )
        .into_response()
}
