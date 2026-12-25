//! OAuth attempt lifecycle endpoints: status polling (`GET`), cancel (`DELETE`),
//! and paste-redirect / manual code completion (`POST .../complete`).

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use fabushi_harness::gateway::{
    AttemptError, AttemptState, PasteValidationError, PastedRedirectOutcome,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer};

use super::oauth_device::poll_and_maybe_finalize_device;
use super::oauth_exchange::finalize_oauth_outcome;
use super::{OAuthAttemptExtra, integration_id_matches};

#[derive(Debug, Default, Deserialize)]
pub struct CompleteOAuthRequest {
    #[serde(
        default,
        alias = "redirectUrl",
        alias = "url",
        alias = "pasted_url",
        alias = "pastedUrl"
    )]
    pub redirect_url: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub activate: Option<bool>,
}

fn format_attempt_status_json(
    status: &fabushi_harness::gateway::AttemptStatus,
    extra: Option<&OAuthAttemptExtra>,
) -> Value {
    let mut obj = json!({
        "attempt_id": status.attempt_id,
        "attemptID": status.attempt_id,
        "integration_id": status.integration_id,
        "method_id": status.method_id,
        "status": status.status,
        "message": status.message,
        "credential_id": status.credential_id,
        "time": status.time,
    });
    if let Some(ex) = extra
        && let Some(map) = obj.as_object_mut()
    {
        if let Some(ref uc) = ex.user_code {
            map.insert("user_code".to_string(), json!(uc));
        }
        if let Some(ref uri) = ex.verification_uri {
            map.insert("verification_uri".to_string(), json!(uri));
        }
        if let Some(ref thumb) = ex.dpop_thumbprint {
            map.insert("dpop_thumbprint".to_string(), json!(thumb));
        }
    }
    obj
}

pub async fn get_oauth_attempt(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((id, attempt_id)): Path<(String, String)>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.oauth_attempts.scrub_at(now_ms);
    state
        .integrations_runtime
        .prune_evicted(&state.oauth_attempts);

    let Some(ctx) = state.oauth_attempts.oauth_attempt_context(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    };
    if ctx.user_id != Some(auth.user_id.0) || !integration_id_matches(&ctx.integration_id, &id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    }

    let extra = state.integrations_runtime.get_oauth_extra(&attempt_id);

    // On-demand single poll step for pending device-flow attempts (race-free via finalization_lock).
    if ctx.status.status == AttemptState::Pending
        && let Some(ref ex) = extra
        && ex.is_device_flow
    {
        let _ = poll_and_maybe_finalize_device(&state, auth.user_id, &attempt_id, ex).await;
    }

    // Idempotent finalization when browser loopback callback completed with a code/token.
    let refreshed_ctx = state.oauth_attempts.oauth_attempt_context(&attempt_id);
    if let Some(ref cur) = refreshed_ctx
        && cur.status.status == AttemptState::Complete
        && cur.status.credential_id.is_none()
        && let Some(ref outcome) = cur.completed_outcome
        && let Some(ref ex) = extra
    {
        let _ = finalize_oauth_outcome(&state, auth.user_id, cur, ex, outcome, None, None).await;
    }

    let Some(final_status) = state.oauth_attempts.oauth_attempt_status(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    };
    (
        StatusCode::OK,
        Json(format_attempt_status_json(&final_status, extra.as_ref())),
    )
        .into_response()
}

pub async fn cancel_oauth_attempt(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((id, attempt_id)): Path<(String, String)>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.oauth_attempts.scrub_at(now_ms);

    let Some(ctx) = state.oauth_attempts.oauth_attempt_context(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    };
    if ctx.user_id != Some(auth.user_id.0) || !integration_id_matches(&ctx.integration_id, &id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    }

    let extra = state.integrations_runtime.get_oauth_extra(&attempt_id);
    match state
        .oauth_attempts
        .cancel_oauth_attempt(&attempt_id, now_ms)
    {
        Ok(status) => (
            StatusCode::OK,
            Json(format_attempt_status_json(&status, extra.as_ref())),
        )
            .into_response(),
        Err(AttemptError::NotFound(_)) => err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        ),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, "cancel_failed", &e.to_string()),
    }
}

pub async fn complete_oauth_attempt(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((id, attempt_id)): Path<(String, String)>,
    Json(req): Json<CompleteOAuthRequest>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.oauth_attempts.scrub_at(now_ms);
    state
        .integrations_runtime
        .prune_evicted(&state.oauth_attempts);

    let Some(ctx) = state.oauth_attempts.oauth_attempt_context(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    };
    if ctx.user_id != Some(auth.user_id.0) || !integration_id_matches(&ctx.integration_id, &id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "OAuth attempt not found",
        );
    }

    let raw_input = req
        .redirect_url
        .as_deref()
        .or(req.code.as_deref())
        .or(req.input.as_deref())
        .unwrap_or_default();

    // Critical OpenCode contract: invalid URL or wrong `state` returns 400 WITHOUT
    // aborting the pending attempt or tearing down its loopback listener!
    let completed = match state
        .oauth_attempts
        .complete_oauth_attempt_with_paste_or_code(&attempt_id, raw_input, now_ms)
    {
        Ok(res) => res,
        Err(AttemptError::InvalidPaste(PasteValidationError::StateMismatch)) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "oauth_state_mismatch",
                "Redirect URL 'state' does not match pending OAuth attempt; attempt remains pending",
            );
        }
        Err(AttemptError::InvalidPaste(PasteValidationError::MissingState)) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "oauth_missing_state",
                "Redirect URL is missing required 'state' parameter; attempt remains pending",
            );
        }
        Err(AttemptError::InvalidPaste(e)) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_paste_url",
                &format!("{e}; attempt remains pending"),
            );
        }
        Err(AttemptError::EmptyCode) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "empty_code",
                "Authorization code or redirect URL cannot be empty",
            );
        }
        Err(AttemptError::CompletionUnsupported) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "completion_unsupported",
                "This OAuth attempt does not support manual paste/code completion",
            );
        }
        Err(AttemptError::NotPending(_, st)) => {
            return err_resp(
                StatusCode::CONFLICT,
                "attempt_not_pending",
                &format!("OAuth attempt is no longer pending (status: {st:?})"),
            );
        }
        Err(AttemptError::NotFound(_)) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "attempt_not_found",
                "OAuth attempt not found",
            );
        }
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "oauth_complete_error",
                &e.to_string(),
            );
        }
    };

    let extra = state.integrations_runtime.get_oauth_extra(&attempt_id);
    if let PastedRedirectOutcome::ProviderError {
        ref error,
        ref description,
    } = completed.outcome
    {
        let msg = match description {
            Some(d) => format!("{error}: {d}"),
            None => error.clone(),
        };
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "oauth_provider_error",
                "message": msg,
                "attempt_id": completed.status.attempt_id,
                "attemptID": completed.status.attempt_id,
                "status": completed.status.status,
            })),
        )
            .into_response();
    }

    let Some(ref ex) = extra else {
        return err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing_attempt_context",
            "Missing OAuth attempt exchange context",
        );
    };
    let latest_ctx = state
        .oauth_attempts
        .oauth_attempt_context(&attempt_id)
        .unwrap_or(ctx);

    match finalize_oauth_outcome(
        &state,
        auth.user_id,
        &latest_ctx,
        ex,
        &completed.outcome,
        req.label,
        req.activate,
    )
    .await
    {
        Ok(cred_summary) => {
            let status = state
                .oauth_attempts
                .oauth_attempt_status(&attempt_id)
                .unwrap_or(completed.status);
            let mut body = format_attempt_status_json(&status, Some(ex));
            if let Some(map) = body.as_object_mut() {
                map.insert("credential".to_string(), json!(cred_summary));
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(err_response) => err_response,
    }
}
