//! Canonical HTTP routes for Fabushi MiniApp Login, Privacy-Isolated Identity (`openid`/`unionid`),
//! ES256 JWKS / OIDC Discovery, App Credentials, One-Time Auth Code (+ PKCE S256), `code2session`,
//! Scoped `userinfo`, and Explicit User Scope Management.

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use fabushi_subscription::miniapp_auth::{
    CanonicalMiniAppScope, MiniAppIdTokenClaims, derive_miniapp_openid, derive_miniapp_unionid,
    generate_miniapp_secret, hash_one_time_secret, parse_and_validate_scopes,
    sign_miniapp_id_token, verify_secret_hash_ct,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    AppCredentialsCreateRequest, MiniAppAuthCodeRequest, MiniAppAuthCodeResponse,
    MiniAppCode2SessionRequest, MiniAppCode2SessionResponse, MiniAppInitDataMintRequest,
    MiniAppInitDataMintResponse, MiniAppOpenIdConfigurationResponse, MiniAppScopeGrantRequest,
    MiniAppScopesResponse, MiniAppUserInfoResponse,
};
use serde::Deserialize;
use serde_json::json;

use crate::db::miniapp_auth_payments_store::{
    MiniAppAuthCodeRecord, MiniAppAuthTokenRecord, MiniAppCredentialRecord, MiniAppStoreError,
    UpsertAppCredentialsInput, decrypt_webhook_secret, encrypt_webhook_secret,
};
use crate::db::miniapp_store::sign_webapp_init_data;
use crate::routes::err_resp;
use crate::routes::hermes::caller_is_admin;
use crate::server::{AppState, AuthBearer, sync_mem_user_to_db};

const MAX_AUTH_BODY_BYTES: usize = 64 * 1024;
const INIT_DATA_ID_TOKEN_TTL_SECS: i64 = 300;
const AUTH_CODE_TTL_SECS: i64 = 120;
const SESSION_ID_TOKEN_TTL_SECS: i64 = 3600;
const SCOPED_ACCESS_TOKEN_TTL_SECS: i64 = 7200;
const PRIVATE_NO_STORE: &str = "private, no-store";

/// Builds the Axum router for MiniApp Auth & OIDC/JWKS discovery routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/.well-known/jwks.json", get(well_known_jwks))
        .route(
            "/.well-known/fabushi-miniapp-openid",
            get(well_known_miniapp_openid),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/credentials",
            get(apps_credentials_get).post(apps_credentials_upsert),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/auth/init-data",
            post(apps_auth_mint_init_data).layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/auth/code",
            post(apps_auth_issue_code).layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/auth/scopes",
            get(apps_auth_scopes_get)
                .post(apps_auth_scopes_update)
                .delete(apps_auth_scopes_revoke),
        )
        .route(
            "/api/v1/fabushi/apps/auth/code2session",
            post(apps_auth_code2session).layer(DefaultBodyLimit::max(MAX_AUTH_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/auth/userinfo",
            get(apps_auth_userinfo),
        )
}

pub(crate) fn map_miniapp_store_err(err: MiniAppStoreError) -> Response {
    match err {
        MiniAppStoreError::NotFound(m) => err_resp(StatusCode::NOT_FOUND, "not_found", &m),
        MiniAppStoreError::Forbidden(m) => err_resp(StatusCode::FORBIDDEN, "forbidden", &m),
        MiniAppStoreError::Conflict(m) => err_resp(StatusCode::CONFLICT, "conflict", &m),
        MiniAppStoreError::InvalidInput(m) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_input", &m)
        }
        MiniAppStoreError::InsufficientFunds(m) => {
            err_resp(StatusCode::PAYMENT_REQUIRED, "insufficient_funds", &m)
        }
        MiniAppStoreError::Expired(m) => err_resp(StatusCode::GONE, "expired", &m),
        MiniAppStoreError::AlreadyUsed(m) => {
            err_resp(StatusCode::CONFLICT, "already_used", &m)
        }
        MiniAppStoreError::Database(m) => {
            tracing::error!(
                phase = "miniapp_auth_payments_db",
                error = %m,
                "MiniApp auth/payment database failure"
            );
            err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                "Internal MiniApp storage error",
            )
        }
    }
}

pub(crate) fn validate_app_id(raw: &str) -> Result<String, Response> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            "app_id must be 1..=128 ASCII alphanumeric, `.`, `-`, or `_` characters",
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_merchant_callback_url(
    raw: &str,
    allow_private_nets: bool,
) -> Result<String, Response> {
    let trimmed = raw.trim();
    let (url, _, _) =
        crate::security::ssrf::validate_url_syntax(trimmed, allow_private_nets).map_err(|e| {
            err_resp(
                StatusCode::BAD_REQUEST,
                "ssrf_blocked_url",
                &format!("Callback URL blocked by SSRF policy: {e}"),
            )
        })?;
    if !allow_private_nets && url.scheme() != "https" {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "ssrf_blocked_url",
            "Callback URL must use https:// when private networks are disallowed",
        ));
    }
    Ok(url.to_string())
}

pub(crate) fn verify_merchant_app_credentials(
    state: &AppState,
    app_id: &str,
    app_secret: &str,
) -> Result<MiniAppCredentialRecord, Response> {
    let clean_app_id = validate_app_id(app_id)?;
    let secret = app_secret.trim();
    if secret.is_empty() {
        return Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_app_credentials",
            "Missing MiniApp app_secret",
        ));
    }
    let cred = state
        .db
        .miniapp_get_app_credentials(&clean_app_id)
        .map_err(map_miniapp_store_err)?
        .ok_or_else(|| {
            err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_app_credentials",
                "Unknown MiniApp app_id or credentials not provisioned",
            )
        })?;
    if !verify_secret_hash_ct(secret, &cred.app_secret_hash) {
        return Err(err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_app_credentials",
            "Invalid MiniApp app_secret",
        ));
    }
    Ok(cred)
}

/// Resolves the HMAC-SHA256 signing key for a MiniApp's `initData` query string:
/// companion bot token when present, else decrypted app `webhook_secret`, else
/// app-scoped key derived from `state.miniapp_identity_secret`.
pub(crate) fn resolve_init_data_signing_key(
    state: &AppState,
    app_id: &str,
    cred: Option<&MiniAppCredentialRecord>,
) -> String {
    if let Ok(Some(mini_app)) = state.db.get_mini_app_by_id(app_id)
        && let Ok(Some(bot)) = state.db.get_bot_by_user_id(mini_app.bot_user_id)
    {
        bot.bot_token
    } else if let Some(c) = cred
        && let Ok(wh) =
            decrypt_webhook_secret(&state.miniapp_identity_secret, app_id, &c.webhook_secret_enc)
    {
        wh
    } else {
        derive_miniapp_openid(&state.miniapp_identity_secret, &format!("init:{app_id}"), 0)
    }
}

fn with_no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_NO_STORE),
    );
    resp
}

fn verify_app_owner_access(
    state: &AppState,
    app_id: &str,
    caller: UserId,
) -> Result<Option<MiniAppCredentialRecord>, Response> {
    let is_admin = caller_is_admin(state, caller);
    if let Some(cred) = state
        .db
        .miniapp_get_app_credentials(app_id)
        .map_err(map_miniapp_store_err)?
    {
        if cred.owner_user_id != caller.0 as i64 && !is_admin {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Caller does not own credentials for this MiniApp",
            ));
        }
        return Ok(Some(cred));
    }
    let (catalog_owner, _) = state
        .db
        .miniapp_resolve_app_owner_and_title(app_id)
        .map_err(map_miniapp_store_err)?;
    if let Some(owner_uid) = catalog_owner {
        if owner_uid != caller.0 as i64 && !is_admin {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "MiniApp is already owned by another publisher",
            ));
        }
    }
    Ok(None)
}

/// `GET /.well-known/jwks.json` — publishes the server's active P-256 ES256 public JWK Set.
async fn well_known_jwks(State(state): State<Arc<AppState>>) -> Response {
    let jwks = state.billing_actor_signer.jwks();
    let mut resp = (StatusCode::OK, Json(jwks)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    resp
}

/// `GET /.well-known/fabushi-miniapp-openid` — OIDC-style MiniApp discovery metadata.
async fn well_known_miniapp_openid(State(state): State<Arc<AppState>>) -> Response {
    let base = state.config.normalized_public_base_url();
    let doc = MiniAppOpenIdConfigurationResponse {
        issuer: base.to_string(),
        jwks_uri: format!("{base}/.well-known/jwks.json"),
        code2session_endpoint: format!("{base}/api/v1/fabushi/apps/auth/code2session"),
        userinfo_endpoint: format!("{base}/api/v1/fabushi/apps/auth/userinfo"),
        id_token_signing_alg_values_supported: vec!["ES256".to_string()],
        scopes_supported: CanonicalMiniAppScope::ALL
            .iter()
            .map(|s| s.as_str().to_string())
            .collect(),
        code_challenge_methods_supported: vec!["S256".to_string()],
    };
    let mut resp = (StatusCode::OK, Json(doc)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    resp
}

/// `GET /api/v1/fabushi/apps/{app_id}/credentials` — returns non-secret metadata for an app.
async fn apps_credentials_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let cred = match verify_app_owner_access(&state, &app_id, auth.user_id) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "credentials_not_found",
                "MiniApp credentials have not been provisioned yet",
            );
        }
        Err(r) => return r,
    };
    with_no_store((StatusCode::OK, Json(cred.to_response(None, None))).into_response())
}

/// `POST /api/v1/fabushi/apps/{app_id}/credentials` — creates or rotates MiniApp credentials.
async fn apps_credentials_upsert(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
    body: Bytes,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let req: AppCredentialsCreateRequest = if body.is_empty() {
        AppCredentialsCreateRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed credentials request JSON: {e}"),
                );
            }
        }
    };

    let existing = match verify_app_owner_access(&state, &app_id, auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };

    let webhook_url = match req.webhook_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match validate_merchant_callback_url(raw, state.config.ssrf_allow_private_nets)
        {
            Ok(u) => Some(u),
            Err(r) => return r,
        },
        None => None,
    };
    let pre_checkout_url = match req
        .pre_checkout_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match validate_merchant_callback_url(raw, state.config.ssrf_allow_private_nets)
        {
            Ok(u) => Some(u),
            Err(r) => return r,
        },
        None => None,
    };

    for uri in &req.allowed_redirect_uris {
        if url::Url::parse(uri.trim()).is_err() {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                &format!("Invalid allowed_redirect_uri `{}`", uri.trim()),
            );
        }
    }

    let merchant = match state.db.miniapp_get_merchant_by_owner(auth.user_id) {
        Ok(m) => m,
        Err(e) => return map_miniapp_store_err(e),
    };
    let developer_org_id = req
        .developer_org_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| merchant.as_ref().map(|m| m.developer_org_id.clone()))
        .or_else(|| existing.as_ref().map(|c| c.developer_org_id.clone()))
        .unwrap_or_else(|| format!("org_u{}", auth.user_id.0));
    if developer_org_id.len() > 128 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_org_id",
            "developer_org_id exceeds 128 characters",
        );
    }

    let need_app_secret = existing.is_none() || req.rotate_secret;
    let need_webhook_secret = existing.is_none() || req.rotate_webhook_secret;

    let one_time_app_secret = if need_app_secret {
        match generate_miniapp_secret("fb_app_", 32) {
            Ok(s) => Some(s),
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "secret_generation_failed",
                    &e.to_string(),
                );
            }
        }
    } else {
        None
    };
    let one_time_webhook_secret = if need_webhook_secret {
        match generate_miniapp_secret("fb_whsec_", 32) {
            Ok(s) => Some(s),
            Err(e) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "secret_generation_failed",
                    &e.to_string(),
                );
            }
        }
    } else {
        None
    };

    let app_secret_prefix = one_time_app_secret
        .as_deref()
        .map(|s| s.chars().take(14).collect::<String>());
    let app_secret_hash = one_time_app_secret
        .as_deref()
        .map(hash_one_time_secret);
    let webhook_secret_enc = match one_time_webhook_secret.as_deref() {
        Some(raw) => match encrypt_webhook_secret(&state.miniapp_identity_secret, &app_id, raw) {
            Ok(enc) => Some(enc),
            Err(e) => return map_miniapp_store_err(e),
        },
        None => None,
    };

    let redirect_uris: Vec<String> = if req.allowed_redirect_uris.is_empty() {
        existing
            .as_ref()
            .map(|c| c.allowed_redirect_uris.clone())
            .unwrap_or_default()
    } else {
        req.allowed_redirect_uris
            .iter()
            .map(|u| u.trim().to_string())
            .collect()
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let saved = match state
        .db
        .miniapp_upsert_app_credentials(UpsertAppCredentialsInput {
            app_id: &app_id,
            owner_user_id: auth.user_id,
            merchant_id: merchant.as_ref().map(|m| m.merchant_id.as_str()),
            developer_org_id: &developer_org_id,
            app_secret_prefix: app_secret_prefix.as_deref(),
            app_secret_hash: app_secret_hash.as_deref(),
            webhook_secret_enc: webhook_secret_enc.as_deref(),
            allowed_redirect_uris: &redirect_uris,
            webhook_url: webhook_url.as_deref(),
            pre_checkout_url: pre_checkout_url.as_deref(),
            now_ms,
        }) {
        Ok(rec) => rec,
        Err(e) => return map_miniapp_store_err(e),
    };

    let status = if existing.is_none() {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    with_no_store(
        (
            status,
            Json(saved.to_response(one_time_app_secret, one_time_webhook_secret)),
        )
            .into_response(),
    )
}

/// `POST /api/v1/fabushi/apps/{app_id}/auth/init-data` — mints fresh privacy-isolated `initData`
/// + ES256 signed `id_token` for the authenticated host user.
async fn apps_auth_mint_init_data(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
    body: Bytes,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let req: MiniAppInitDataMintRequest = if body.is_empty() {
        MiniAppInitDataMintRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed init-data request JSON: {e}"),
                );
            }
        }
    };

    if state.db.get_user(auth.user_id).ok().flatten().is_none() {
        let _ = sync_mem_user_to_db(&state, auth.user_id);
    }

    let cred = match state.db.miniapp_get_app_credentials(&app_id) {
        Ok(c) => c,
        Err(e) => return map_miniapp_store_err(e),
    };
    let (scopes, _) = match state.db.miniapp_get_user_scopes(auth.user_id, &app_id) {
        Ok(s) => s,
        Err(e) => return map_miniapp_store_err(e),
    };

    let open_id = derive_miniapp_openid(&state.miniapp_identity_secret, &app_id, auth.user_id.0);
    let union_id = cred.as_ref().map(|c| {
        derive_miniapp_unionid(
            &state.miniapp_identity_secret,
            &c.developer_org_id,
            auth.user_id.0,
        )
    });

    let now_secs = chrono::Utc::now().timestamp();
    let expires_at = now_secs + INIT_DATA_ID_TOKEN_TTL_SECS;
    let nonce = req
        .nonce
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let claims = MiniAppIdTokenClaims {
        iss: state.config.normalized_public_base_url().to_string(),
        aud: app_id.clone(),
        sub: open_id.clone(),
        unionid: union_id.clone(),
        auth_date: now_secs,
        nonce: nonce.clone(),
        scopes: scopes.clone(),
        iat: now_secs,
        exp: expires_at,
    };
    let id_token = match sign_miniapp_id_token(&state.billing_actor_signer, &claims) {
        Ok(tok) => tok,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "id_token_sign_failed",
                &e.to_string(),
            );
        }
    };

    let mut user_obj = json!({
        "id": open_id,
        "openid": open_id,
    });
    if let Some(ref uid) = union_id {
        user_obj["unionid"] = json!(uid);
    }
    if scopes.iter().any(|s| s == "profile") {
        if let Ok(Some(contact)) = state.db.miniapp_get_user_contact_row(auth.user_id) {
            user_obj["first_name"] = json!(contact.first_name);
            if let Some(last) = contact.last_name {
                user_obj["last_name"] = json!(last);
            }
            if let Some(un) = contact.username {
                user_obj["username"] = json!(un);
            }
        }
    }
    if scopes.iter().any(|s| s == "write_to_pm") {
        user_obj["allows_write_to_pm"] = json!(true);
    }

    let mut init_params: Vec<(String, String)> = vec![
        ("app_id".to_string(), app_id.clone()),
        ("auth_date".to_string(), now_secs.to_string()),
        ("id_token".to_string(), id_token.clone()),
        ("scopes".to_string(), scopes.join(" ")),
        ("user".to_string(), user_obj.to_string()),
    ];
    if let Some(ref sp) = req
        .start_param
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        init_params.push(("start_param".to_string(), (*sp).to_string()));
    }
    if let Some(ref n) = nonce {
        init_params.push(("nonce".to_string(), n.clone()));
    }

    let signing_key = resolve_init_data_signing_key(&state, &app_id, cred.as_ref());
    let (init_data, _, _) = sign_webapp_init_data(&signing_key, &init_params);

    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppInitDataMintResponse {
                init_data,
                id_token,
                open_id,
                union_id,
                app_id,
                auth_date: now_secs,
                expires_at,
                scopes,
            }),
        )
            .into_response(),
    )
}

/// `POST /api/v1/fabushi/apps/{app_id}/auth/code` — issues a short-lived one-time auth code
/// (120s TTL, hashed at rest) optionally bound to an RFC 7636 PKCE S256 challenge.
async fn apps_auth_issue_code(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
    body: Bytes,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let req: MiniAppAuthCodeRequest = if body.is_empty() {
        MiniAppAuthCodeRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Malformed auth code request JSON: {e}"),
                );
            }
        }
    };

    if state.db.get_user(auth.user_id).ok().flatten().is_none() {
        let _ = sync_mem_user_to_db(&state, auth.user_id);
    }

    let cred = match state.db.miniapp_get_app_credentials(&app_id) {
        Ok(c) => c,
        Err(e) => return map_miniapp_store_err(e),
    };
    let (granted_scopes, _) = match state.db.miniapp_get_user_scopes(auth.user_id, &app_id) {
        Ok(s) => s,
        Err(e) => return map_miniapp_store_err(e),
    };

    let effective_scopes = if req.scopes.is_empty() {
        granted_scopes
    } else {
        let parsed = match parse_and_validate_scopes(&req.scopes) {
            Ok(p) => p,
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_scope", &e.to_string()),
        };
        let mut out = vec!["openid".to_string()];
        for s in parsed {
            let name = s.as_str();
            if name == "openid" {
                continue;
            }
            if !granted_scopes.iter().any(|g| g == name) {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "scope_not_granted",
                    &format!("Scope `{name}` has not been consented by the user"),
                );
            }
            out.push(name.to_string());
        }
        out
    };

    let code_challenge = req
        .code_challenge
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let code_challenge_method = req
        .code_challenge_method
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(ref challenge) = code_challenge {
        if let Some(ref method) = code_challenge_method {
            if !method.eq_ignore_ascii_case("S256") {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_code_challenge_method",
                    "Only PKCE S256 code_challenge_method is supported",
                );
            }
        }
        if challenge.len() != 43
            || !challenge
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_code_challenge",
                "PKCE S256 code_challenge must be a 43-char base64url digest",
            );
        }
    }

    let redirect_uri = req
        .redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(uri), Some(c)) = (&redirect_uri, &cred) {
        if !c.allowed_redirect_uris.is_empty() && !c.allowed_redirect_uris.iter().any(|a| a == uri)
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "redirect_uri is not registered in app allowed_redirect_uris",
            );
        }
    }

    let raw_code = match generate_miniapp_secret("fb_code_", 32) {
        Ok(c) => c,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "code_generation_failed",
                &e.to_string(),
            );
        }
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let rec = MiniAppAuthCodeRecord {
        code_hash: hash_one_time_secret(&raw_code),
        app_id: app_id.clone(),
        user_id: auth.user_id,
        scopes: effective_scopes,
        code_challenge: code_challenge.clone(),
        code_challenge_method: code_challenge.map(|_| "S256".to_string()),
        state: req.state.clone(),
        nonce: req.nonce.clone(),
        redirect_uri,
        expires_at_ms: now_ms + AUTH_CODE_TTL_SECS * 1000,
        created_at_ms: now_ms,
    };
    if let Err(e) = state.db.miniapp_insert_auth_code(&rec) {
        return map_miniapp_store_err(e);
    }

    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppAuthCodeResponse {
                code: raw_code,
                expires_in: AUTH_CODE_TTL_SECS,
                state: req.state,
                app_id,
            }),
        )
            .into_response(),
    )
}

/// `GET /api/v1/fabushi/apps/{app_id}/auth/scopes` — lists user's consented scopes for an app.
async fn apps_auth_scopes_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let (granted_scopes, updated_at_ms) =
        match state.db.miniapp_get_user_scopes(auth.user_id, &app_id) {
            Ok(v) => v,
            Err(e) => return map_miniapp_store_err(e),
        };
    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppScopesResponse {
                app_id,
                granted_scopes,
                updated_at_ms,
            }),
        )
            .into_response(),
    )
}

/// `POST /api/v1/fabushi/apps/{app_id}/auth/scopes` — grants or revokes user scopes for an app.
async fn apps_auth_scopes_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
    Json(req): Json<MiniAppScopeGrantRequest>,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let parsed = match parse_and_validate_scopes(&req.scopes) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_scope", &e.to_string()),
    };
    let scope_names: Vec<String> = parsed.into_iter().map(|s| s.as_str().to_string()).collect();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (granted_scopes, updated_at_ms) = match state.db.miniapp_update_user_scopes(
        auth.user_id,
        &app_id,
        &scope_names,
        !req.revoke,
        req.reason.as_deref(),
        now_ms,
    ) {
        Ok(v) => v,
        Err(e) => return map_miniapp_store_err(e),
    };
    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppScopesResponse {
                app_id,
                granted_scopes,
                updated_at_ms,
            }),
        )
            .into_response(),
    )
}

#[derive(Debug, Default, Deserialize)]
struct RevokeScopesQuery {
    scope: Option<String>,
}

/// `DELETE /api/v1/fabushi/apps/{app_id}/auth/scopes` — revokes specified or all optional scopes.
async fn apps_auth_scopes_revoke(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(raw_app_id): Path<String>,
    Query(query): Query<RevokeScopesQuery>,
    body: Bytes,
) -> Response {
    let app_id = match validate_app_id(&raw_app_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let mut target_scopes: Vec<String> = Vec::new();
    if let Some(q_scope) = query.scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for part in q_scope.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            target_scopes.push(part.to_string());
        }
    }
    if !body.is_empty() {
        if let Ok(req) = serde_json::from_slice::<MiniAppScopeGrantRequest>(&body) {
            target_scopes.extend(req.scopes);
        }
    }
    let scope_names = if target_scopes.is_empty() {
        vec![
            "profile".to_string(),
            "email".to_string(),
            "phone".to_string(),
            "write_to_pm".to_string(),
        ]
    } else {
        match parse_and_validate_scopes(&target_scopes) {
            Ok(p) => p.into_iter().map(|s| s.as_str().to_string()).collect(),
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, "invalid_scope", &e.to_string()),
        }
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let (granted_scopes, updated_at_ms) = match state.db.miniapp_update_user_scopes(
        auth.user_id,
        &app_id,
        &scope_names,
        false,
        Some("user_revoked"),
        now_ms,
    ) {
        Ok(v) => v,
        Err(e) => return map_miniapp_store_err(e),
    };
    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppScopesResponse {
                app_id,
                granted_scopes,
                updated_at_ms,
            }),
        )
            .into_response(),
    )
}

/// `POST /api/v1/fabushi/apps/auth/code2session` — merchant server-to-server one-time code
/// exchange verifying `app_secret` (constant-time) and PKCE S256, returning `openid`, `unionid`,
/// ES256 `id_token`, and scoped `access_token`.
async fn apps_auth_code2session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MiniAppCode2SessionRequest>,
) -> Response {
    let cred = match verify_merchant_app_credentials(&state, &req.app_id, &req.app_secret) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let raw_code = req.code.trim();
    if raw_code.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "Missing authorization code",
        );
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let now_secs = now_ms / 1000;
    let code_hash = hash_one_time_secret(raw_code);
    let consumed = match state.db.miniapp_consume_auth_code_atomic(
        &cred.app_id,
        &code_hash,
        req.code_verifier.as_deref(),
        req.redirect_uri.as_deref(),
        now_ms,
    ) {
        Ok(rec) => rec,
        Err(MiniAppStoreError::AlreadyUsed(m)) => {
            return err_resp(StatusCode::BAD_REQUEST, "code_already_used", &m);
        }
        Err(MiniAppStoreError::Expired(m)) => {
            return err_resp(StatusCode::BAD_REQUEST, "code_expired", &m);
        }
        Err(MiniAppStoreError::NotFound(m)) => {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_grant", &m);
        }
        Err(MiniAppStoreError::Forbidden(m)) => {
            return err_resp(StatusCode::FORBIDDEN, "invalid_grant", &m);
        }
        Err(MiniAppStoreError::InvalidInput(m)) => {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_grant", &m);
        }
        Err(e) => return map_miniapp_store_err(e),
    };

    let (current_granted, _) = match state
        .db
        .miniapp_get_user_scopes(consumed.user_id, &cred.app_id)
    {
        Ok(s) => s,
        Err(e) => return map_miniapp_store_err(e),
    };
    let effective_scopes: Vec<String> = consumed
        .scopes
        .into_iter()
        .filter(|s| s == "openid" || current_granted.iter().any(|g| g == s))
        .collect();
    let effective_scopes = if effective_scopes.is_empty() {
        vec!["openid".to_string()]
    } else {
        effective_scopes
    };

    let openid = derive_miniapp_openid(
        &state.miniapp_identity_secret,
        &cred.app_id,
        consumed.user_id.0,
    );
    let unionid = Some(derive_miniapp_unionid(
        &state.miniapp_identity_secret,
        &cred.developer_org_id,
        consumed.user_id.0,
    ));

    let id_claims = MiniAppIdTokenClaims {
        iss: state.config.normalized_public_base_url().to_string(),
        aud: cred.app_id.clone(),
        sub: openid.clone(),
        unionid: unionid.clone(),
        auth_date: consumed.created_at_ms / 1000,
        nonce: consumed.nonce,
        scopes: effective_scopes.clone(),
        iat: now_secs,
        exp: now_secs + SESSION_ID_TOKEN_TTL_SECS,
    };
    let id_token = match sign_miniapp_id_token(&state.billing_actor_signer, &id_claims) {
        Ok(tok) => tok,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "id_token_sign_failed",
                &e.to_string(),
            );
        }
    };

    let access_token = match generate_miniapp_secret("fb_mat_", 32) {
        Ok(t) => t,
        Err(e) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "token_generation_failed",
                &e.to_string(),
            );
        }
    };
    let token_rec = MiniAppAuthTokenRecord {
        token_hash: hash_one_time_secret(&access_token),
        app_id: cred.app_id.clone(),
        user_id: consumed.user_id,
        scopes: effective_scopes.clone(),
        expires_at_ms: now_ms + SCOPED_ACCESS_TOKEN_TTL_SECS * 1000,
        created_at_ms: now_ms,
    };
    if let Err(e) = state.db.miniapp_insert_auth_token(&token_rec) {
        return map_miniapp_store_err(e);
    }

    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppCode2SessionResponse {
                openid,
                unionid,
                id_token,
                access_token,
                token_type: "Bearer".to_string(),
                expires_in: SCOPED_ACCESS_TOKEN_TTL_SECS,
                scope: effective_scopes.join(" "),
            }),
        )
            .into_response(),
    )
}

/// `GET /api/v1/fabushi/apps/auth/userinfo` — returns scope-filtered user claims for a scoped
/// MiniApp `fb_mat_*` access token (never accepts raw host session bearer tokens).
async fn apps_auth_userinfo(
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let raw_token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some(token) = raw_token else {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "missing_access_token",
            "Authorization: Bearer <miniapp_access_token> is required",
        );
    };
    if !token.starts_with("fb_mat_") {
        return err_resp(
            StatusCode::UNAUTHORIZED,
            "invalid_access_token",
            "Only scoped MiniApp access tokens (fb_mat_*) are accepted by userinfo",
        );
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let token_hash = hash_one_time_secret(token);
    let token_rec = match state.db.miniapp_get_active_auth_token(&token_hash, now_ms) {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            return err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid_access_token",
                "MiniApp access token is invalid, expired, or revoked",
            );
        }
        Err(e) => return map_miniapp_store_err(e),
    };

    let (current_granted, _) = match state
        .db
        .miniapp_get_user_scopes(token_rec.user_id, &token_rec.app_id)
    {
        Ok(s) => s,
        Err(e) => return map_miniapp_store_err(e),
    };
    let effective_scopes: Vec<String> = token_rec
        .scopes
        .into_iter()
        .filter(|s| s == "openid" || current_granted.iter().any(|g| g == s))
        .collect();

    let openid = derive_miniapp_openid(
        &state.miniapp_identity_secret,
        &token_rec.app_id,
        token_rec.user_id.0,
    );
    let cred = state
        .db
        .miniapp_get_app_credentials(&token_rec.app_id)
        .ok()
        .flatten();
    let unionid = cred.as_ref().map(|c| {
        derive_miniapp_unionid(
            &state.miniapp_identity_secret,
            &c.developer_org_id,
            token_rec.user_id.0,
        )
    });

    let mut contact = match state.db.miniapp_get_user_contact_row(token_rec.user_id) {
        Ok(c) => c,
        Err(e) => return map_miniapp_store_err(e),
    };
    if contact.is_none() {
        let _ = sync_mem_user_to_db(&state, token_rec.user_id);
        contact = state
            .db
            .miniapp_get_user_contact_row(token_rec.user_id)
            .ok()
            .flatten();
    }

    let has_profile = effective_scopes.iter().any(|s| s == "profile");
    let has_email = effective_scopes.iter().any(|s| s == "email");
    let has_phone = effective_scopes.iter().any(|s| s == "phone");

    let (display_name, username, avatar_url) = if has_profile {
        if let Some(ref c) = contact {
            let full_name = match c.last_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(last) => format!("{} {last}", c.first_name.trim()),
                None => c.first_name.trim().to_string(),
            };
            let avatar = c
                .profile_photo_file_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|fid| {
                    format!(
                        "{}/api/v1/media/{fid}",
                        state.config.normalized_public_base_url()
                    )
                });
            (
                (!full_name.is_empty()).then_some(full_name),
                c.username.clone(),
                avatar,
            )
        } else {
            (None, None, None)
        }
    } else {
        (None, None, None)
    };

    let (email, email_verified) = if has_email {
        match contact.as_ref().and_then(|c| c.email.clone()) {
            Some(em) => (Some(em), contact.as_ref().map(|c| c.email_verified)),
            None => (None, None),
        }
    } else {
        (None, None)
    };

    let (phone_number, phone_verified) = if has_phone {
        match contact.as_ref().and_then(|c| c.phone.clone()) {
            Some(ph) => (Some(ph), Some(true)),
            None => (None, None),
        }
    } else {
        (None, None)
    };

    with_no_store(
        (
            StatusCode::OK,
            Json(MiniAppUserInfoResponse {
                openid,
                unionid,
                app_id: token_rec.app_id,
                display_name,
                username,
                avatar_url,
                email,
                email_verified,
                phone_number,
                phone_verified,
                scopes: effective_scopes,
            }),
        )
            .into_response(),
    )
}
