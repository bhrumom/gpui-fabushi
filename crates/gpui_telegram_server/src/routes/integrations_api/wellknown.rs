//! Well-Known organizational discovery endpoint:
//! `POST /api/v1/integrations/wellknown` and `POST /api/experimental/integration/wellknown`.

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use fabushi_harness::gateway::oauth::{
    WellKnownError, WellKnownRegistry, normalize_wellknown_origin,
};
use serde::Deserialize;
use serde_json::json;

use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

use super::store::{derive_credential_key, list_credentials};
use super::{attach_user_connections, validate_safe_upstream_url};

#[derive(Debug, Deserialize)]
pub struct RegisterWellKnownRequest {
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub offline_fallback: Option<bool>,
}

pub async fn register_wellknown(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<RegisterWellKnownRequest>,
) -> Response {
    let raw_origin = req
        .origin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| req.url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("");
    let normalized = match normalize_wellknown_origin(raw_origin) {
        Ok(o) => o,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_wellknown_origin",
                &e.to_string(),
            );
        }
    };
    if let Err(msg) = validate_safe_upstream_url(&normalized, state.config.ssrf_allow_private_nets)
    {
        return err_resp(StatusCode::BAD_REQUEST, "unsafe_wellknown_origin", &msg);
    }
    let validated = match crate::security::ssrf::validate_outbound_url(
        &normalized,
        state.config.ssrf_allow_private_nets,
    )
    .await
    {
        Ok(v) => v,
        Err(msg) => {
            return err_resp(StatusCode::BAD_REQUEST, "unsafe_wellknown_origin", &msg);
        }
    };
    let client = match crate::security::ssrf::ssrf_http_client_for(
        &validated,
        false,
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(15),
    ) {
        Ok(c) => c,
        Err(err) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "http_client_error",
                &err.to_string(),
            );
        }
    };
    // Security: NEVER expose server process environment variables to untrusted remote manifests.
    let env_lookup = |_var: &str| -> Option<String> { None };
    let user_wk = state
        .integrations_runtime
        .wellknown_registry_for_user(auth.user_id.0, state.wellknown_registry.cache_dir());

    let entry_res = if req.offline_fallback == Some(true) {
        user_wk
            .load_origin_with_offline_fallback_with_policy(
                &client,
                &normalized,
                &env_lookup,
                state.config.ssrf_allow_private_nets,
            )
            .await
    } else {
        user_wk
            .register_origin_with_policy(
                &client,
                &normalized,
                &env_lookup,
                state.config.ssrf_allow_private_nets,
            )
            .await
    };

    let entry = match entry_res {
        Ok(e) => e,
        Err(WellKnownError::InvalidOrigin(_, detail)) => {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_wellknown_origin", &detail);
        }
        Err(WellKnownError::UnsafeUrl { detail, .. }) => {
            return err_resp(StatusCode::BAD_REQUEST, "unsafe_remote_config_url", &detail);
        }
        Err(WellKnownError::InvalidManifest(detail)) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_wellknown_manifest",
                &detail,
            );
        }
        Err(WellKnownError::FetchFailed { detail, .. })
        | Err(WellKnownError::RemoteConfigFailed { detail, .. }) => {
            return err_resp(StatusCode::BAD_GATEWAY, "wellknown_fetch_failed", &detail);
        }
    };

    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let creds = match list_credentials(&state.db, &key, auth.user_id, Some(&entry.origin)) {
        Ok(c) => c,
        Err(e) => return map_telegram_err(e),
    };
    let info = WellKnownRegistry::to_integration_info(&entry);
    let view = attach_user_connections(info, entry.resolved_config.clone(), &creds);
    let mut payload = serde_json::to_value(&view).unwrap_or_else(|_| json!({}));
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("origin".to_string(), json!(entry.origin));
        obj.insert("fetched_at_ms".to_string(), json!(entry.fetched_at_ms));
    }
    (StatusCode::OK, Json(payload)).into_response()
}
