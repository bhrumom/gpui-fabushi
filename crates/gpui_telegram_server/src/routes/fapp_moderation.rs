//! Canonical HTTP routes for Fabushi MiniApp Cryptographic Domain Ownership Verification,
//! Human Moderator Review Queue & Decisions, Domain Ownership Disputes, Immutable Audit Logs,
//! and Per-User Private Personal Web Shortcuts:
//! - `POST   /api/v1/fabushi/apps/domain-challenges` (AuthBearer)
//! - `POST   /api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify` (AuthBearer)
//! - `GET    /api/v1/fabushi/apps/domains/mine` (AuthBearer)
//! - `POST   /api/v1/fabushi/apps/disputes/domain-ownership` (AuthBearer)
//! - `POST   /api/v1/fabushi/apps/{app_id}/ownership-dispute` (AuthBearer alias)
//! - `GET    /api/v1/fabushi/apps/admin/review-queue` (Admin)
//! - `POST   /api/v1/fabushi/apps/admin/{app_id}/decision` (Admin)
//! - `GET    /api/v1/fabushi/apps/admin/{app_id}/audit-log` (Admin or Publisher)
//! - `GET    /api/v1/fabushi/apps/{app_id}/audit-log` (Admin or Publisher alias)
//! - `GET    /api/v1/fabushi/apps/shortcuts` (AuthBearer)
//! - `PUT    /api/v1/fabushi/apps/shortcuts/{shortcut_id}` (AuthBearer)
//! - `DELETE /api/v1/fabushi/apps/shortcuts/{shortcut_id}` (AuthBearer)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as AxumPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post, put},
};
use chrono::Utc;
use fabushi_harness::apps::{
    DomainVerificationHmacKey, DomainVerificationMethod, DomainVerificationProof,
    DomainVerifyError, ModeratorDecisionAction, canonicalize_verifiable_domain, is_valid_app_id,
    issue_domain_challenge, verify_challenge_token_binding, verify_domain_ownership_live,
};
use fabushi_harness::browser_policy::{destination_origin, is_public_http_url};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_package_contracts::{
    PersonalWebShortcutsResponse, UpsertPersonalWebShortcutRequest,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    AdminReviewDecisionRequest, AdminReviewQueueResponse, AppAuditLogResponse,
    CreateDomainChallengeRequest, DomainChallengeDto, DomainOwnershipDisputeRequest,
    MyVerifiedDomainsResponse, VerifyDomainChallengeRequest, VerifyDomainChallengeResponse,
};
use serde::Deserialize;
use serde_json::json;

use crate::config::ServerConfig;
use crate::db::ServerDatabase;
use crate::db::fapp_domain_verify_store::{
    MAX_DOMAIN_CHALLENGES_PER_HOUR, MAX_DOMAIN_VERIFY_ATTEMPTS_PER_HOUR,
};
use crate::db::fapp_store::ms_to_rfc3339;
use crate::routes::err_resp;
use crate::routes::fapp_apps::map_store_err;
use crate::routes::hermes::caller_is_admin;
use crate::server::{AppState, AuthBearer};

const MAX_MODERATION_BODY_BYTES: usize = 64 * 1024;
const ONE_HOUR_MS: i64 = 3600 * 1000;

#[cfg(test)]
pub(crate) type DomainVerifyProbeFn = Arc<
    dyn Fn(String, String, String, DomainVerificationMethod) -> Result<DomainVerificationProof, DomainVerifyError>
        + Send
        + Sync,
>;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_DOMAIN_VERIFY_PROBE: DomainVerifyProbeFn;
}

async fn probe_domain_ownership(
    host: &str,
    challenge_id: &str,
    token: &str,
    method: DomainVerificationMethod,
) -> Result<DomainVerificationProof, DomainVerifyError> {
    #[cfg(test)]
    {
        if let Ok(hook) = TEST_DOMAIN_VERIFY_PROBE.try_with(Arc::clone) {
            return hook(
                host.to_string(),
                challenge_id.to_string(),
                token.to_string(),
                method,
            );
        }
    }
    verify_domain_ownership_live(host, challenge_id, token, method).await
}

/// Resolves the persistent `0600` HMAC keyfile path adjacent to the server SQLite database when
/// running with a file-backed DB (`None` for in-memory DBs, which fall back to `~/.fabushi/secrets/domain_verify.key`).
pub(crate) fn resolve_server_domain_verify_key_path(config: &ServerConfig) -> Option<PathBuf> {
    if config.is_in_memory() {
        return None;
    }
    let db_path = PathBuf::from(config.resolve_db_path());
    let dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Some(dir.join("secrets").join("domain_verify.key"))
}

/// Fail-closed HMAC verification key loader (env `FABUSHI_VERIFICATION_HMAC_KEY` or persistent `0600` keyfile).
pub(crate) fn load_domain_verify_hmac_key(
    key_path_override: Option<&Path>,
) -> Result<DomainVerificationHmacKey, DomainVerifyError> {
    match key_path_override {
        Some(path) => DomainVerificationHmacKey::load_or_create_at_path(path),
        None => DomainVerificationHmacKey::load_or_create_default(),
    }
}

/// Query parameters for `GET /api/v1/fabushi/apps/admin/review-queue`.
#[derive(Debug, Default, Deserialize)]
pub struct AdminReviewQueueQuery {
    pub status: Option<String>,
}

/// Builds the Axum router mounting domain verification, moderation queue, disputes, audit log,
/// and personal web shortcuts routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/fabushi/apps/domain-challenges",
            post(apps_domain_challenge_create)
                .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify",
            post(apps_domain_challenge_verify)
                .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES)),
        )
        .route("/api/v1/fabushi/apps/domains/mine", get(apps_domains_mine))
        .route(
            "/api/v1/fabushi/apps/disputes/domain-ownership",
            post(apps_domain_ownership_dispute)
                .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/ownership-dispute",
            post(apps_domain_ownership_dispute_for_app)
                .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/admin/review-queue",
            get(apps_admin_review_queue),
        )
        .route(
            "/api/v1/fabushi/apps/admin/{app_id}/decision",
            post(apps_admin_review_decision)
                .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/admin/{app_id}/audit-log",
            get(apps_admin_audit_log),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/audit-log",
            get(apps_admin_audit_log),
        )
        .route("/api/v1/fabushi/apps/shortcuts", get(apps_shortcuts_list))
        .route(
            "/api/v1/fabushi/apps/shortcuts/{shortcut_id}",
            put(apps_shortcuts_upsert)
                .delete(apps_shortcuts_delete)
                .layer(DefaultBodyLimit::max(MAX_MODERATION_BODY_BYTES)),
        )
}

fn map_domain_verify_err(err: DomainVerifyError) -> Response {
    match err {
        DomainVerifyError::EmptyInput
        | DomainVerifyError::ForbiddenCharacters
        | DomainVerifyError::UnsupportedScheme { .. }
        | DomainVerifyError::NonStandardPort { .. }
        | DomainVerifyError::CredentialsForbidden
        | DomainVerifyError::IpLiteralForbidden { .. }
        | DomainVerifyError::ReservedOrNonPublicHost { .. }
        | DomainVerifyError::InvalidDomain { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_domain", &err.to_string())
        }
        DomainVerifyError::KeyUnavailable(msg) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "verification_key_unavailable",
            &msg,
        ),
        DomainVerifyError::RedirectRejected { .. }
        | DomainVerifyError::ContentTypeRejected { .. }
        | DomainVerifyError::ResponseTooLarge { .. }
        | DomainVerifyError::TokenNotFound { .. }
        | DomainVerifyError::ProbeFailed(_) => err_resp(
            StatusCode::UNPROCESSABLE_ENTITY,
            "domain_verification_failed",
            &err.to_string(),
        ),
    }
}

/// Core shared handler used by both HTTP `POST /domain-challenges` and `CloudMiniAppStudioBridge`.
pub(crate) fn execute_create_domain_challenge(
    db: &ServerDatabase,
    key: &DomainVerificationHmacKey,
    user_id: UserId,
    is_admin: bool,
    host_or_url: &str,
) -> Result<DomainChallengeDto, Response> {
    let normalized_host =
        canonicalize_verifiable_domain(host_or_url).map_err(map_domain_verify_err)?;
    let now_ms = Utc::now().timestamp_millis();
    let uid = user_id.0 as i64;

    if !is_admin {
        let recent = db
            .count_recent_domain_challenges(uid, now_ms.saturating_sub(ONE_HOUR_MS))
            .map_err(map_store_err)?;
        if recent >= MAX_DOMAIN_CHALLENGES_PER_HOUR {
            return Err(err_resp(
                StatusCode::TOO_MANY_REQUESTS,
                "domain_challenge_rate_limited",
                &format!(
                    "Domain challenge limit reached ({MAX_DOMAIN_CHALLENGES_PER_HOUR}/hour). Please retry later."
                ),
            ));
        }
    }

    let material = issue_domain_challenge(key, uid, &normalized_host, now_ms)
        .map_err(map_domain_verify_err)?;
    let row = db.insert_domain_challenge(&material).map_err(map_store_err)?;
    Ok(row.to_dto())
}

/// Core shared handler used by both HTTP `POST /domain-challenges/{id}/verify` and `CloudMiniAppStudioBridge`.
pub(crate) async fn execute_verify_domain_challenge(
    db: &ServerDatabase,
    key: &DomainVerificationHmacKey,
    user_id: UserId,
    challenge_id: &str,
    requested_method: Option<&str>,
) -> Result<VerifyDomainChallengeResponse, Response> {
    let cid = challenge_id.trim();
    let Some(row) = db.get_domain_challenge(cid).map_err(map_store_err)? else {
        return Err(err_resp(
            StatusCode::NOT_FOUND,
            "challenge_not_found",
            &format!("Domain challenge `{cid}` was not found"),
        ));
    };
    let uid = user_id.0 as i64;
    if row.user_id != uid {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the account that issued this domain challenge may verify it",
        ));
    }

    // Idempotent return if this challenge was already verified.
    if row.status == "verified" {
        let proof_opt = row
            .proof_snapshot_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<DomainVerificationProof>(s).ok());
        return Ok(VerifyDomainChallengeResponse {
            verified: true,
            challenge_id: row.challenge_id,
            normalized_host: row.normalized_host.clone(),
            method: row
                .verified_method
                .unwrap_or_else(|| "well_known_file".to_string()),
            verified_at: row.verified_at_ms.map(ms_to_rfc3339).unwrap_or_default(),
            reverify_due_at: row
                .reverify_due_at_ms
                .map(ms_to_rfc3339)
                .unwrap_or_default(),
            resolved_ips: proof_opt
                .as_ref()
                .map(|p| p.resolved_ips.clone())
                .unwrap_or_default(),
            probe_target: proof_opt
                .map(|p| p.probe_target)
                .unwrap_or_else(|| format!("https://{}/", row.normalized_host)),
            message: format!("Domain `{}` is already verified", row.normalized_host),
        });
    }

    let now_ms = Utc::now().timestamp_millis();
    if now_ms > row.expires_at_ms {
        return Err(err_resp(
            StatusCode::GONE,
            "challenge_expired",
            "Domain verification challenge has expired (72h TTL); create a new challenge",
        ));
    }
    if row.attempt_count >= MAX_DOMAIN_VERIFY_ATTEMPTS_PER_HOUR {
        return Err(err_resp(
            StatusCode::TOO_MANY_REQUESTS,
            "verification_rate_limited",
            &format!(
                "Verification probe limit reached ({MAX_DOMAIN_VERIFY_ATTEMPTS_PER_HOUR} attempts per challenge). Create a fresh challenge or wait before retrying."
            ),
        ));
    }
    if !verify_challenge_token_binding(
        key,
        row.user_id,
        &row.normalized_host,
        &row.challenge_id,
        &row.nonce,
        &row.token,
    ) {
        return Err(err_resp(
            StatusCode::UNPROCESSABLE_ENTITY,
            "challenge_token_integrity_failed",
            "Challenge token failed server HMAC binding verification",
        ));
    }

    let raw_method = requested_method.map(str::trim).unwrap_or("");
    let methods: Vec<DomainVerificationMethod> =
        if raw_method.is_empty() || raw_method.eq_ignore_ascii_case("auto") {
            vec![
                DomainVerificationMethod::WellKnownFile,
                DomainVerificationMethod::WellKnownJson,
                DomainVerificationMethod::DnsTxt,
                DomainVerificationMethod::HtmlMeta,
            ]
        } else {
            let Some(m) = DomainVerificationMethod::parse(raw_method) else {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_verification_method",
                    &format!(
                        "Unsupported verification method `{raw_method}` (expected well_known_file, well_known_json, dns_txt, html_meta, or auto)"
                    ),
                ));
            };
            vec![m]
        };

    let _ = db.record_domain_challenge_attempt(cid, None, now_ms);

    let mut last_err: Option<DomainVerifyError> = None;
    let mut verified_proof: Option<DomainVerificationProof> = None;
    for method in methods {
        match probe_domain_ownership(&row.normalized_host, &row.challenge_id, &row.token, method)
            .await
        {
            Ok(proof) => {
                verified_proof = Some(proof);
                break;
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    let Some(proof) = verified_proof else {
        let err = last_err.unwrap_or_else(|| DomainVerifyError::TokenNotFound {
            method: DomainVerificationMethod::WellKnownFile,
            detail: "no proof method matched".to_string(),
        });
        let _ = db.update_domain_challenge_last_error(cid, &err.to_string(), now_ms);
        return Err(map_domain_verify_err(err));
    };

    let verified_row = db
        .complete_domain_challenge_and_verify_domain(cid, uid, &proof)
        .map_err(map_store_err)?;

    Ok(VerifyDomainChallengeResponse {
        verified: true,
        challenge_id: row.challenge_id,
        normalized_host: verified_row.normalized_host.clone(),
        method: verified_row.method.clone(),
        verified_at: verified_row.verified_at,
        reverify_due_at: verified_row.reverify_due_at,
        resolved_ips: proof.resolved_ips,
        probe_target: proof.probe_target,
        message: format!(
            "Domain `{}` ownership cryptographically verified via {}",
            verified_row.normalized_host, verified_row.method
        ),
    })
}

pub async fn apps_domain_challenge_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateDomainChallengeRequest>,
) -> Response {
    let key_path = resolve_server_domain_verify_key_path(&state.config);
    let key = match load_domain_verify_hmac_key(key_path.as_deref()) {
        Ok(k) => k,
        Err(err) => return map_domain_verify_err(err),
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match execute_create_domain_challenge(&state.db, &key, auth.user_id, is_admin, &req.host_or_url)
    {
        Ok(dto) => (StatusCode::CREATED, Json(dto)).into_response(),
        Err(resp) => resp,
    }
}

pub async fn apps_domain_challenge_verify(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(challenge_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let requested_method = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<VerifyDomainChallengeRequest>(&body) {
            Ok(req) => Some(req.method),
            Err(_) => match serde_json::from_slice::<serde_json::Value>(&body) {
                Ok(val) if val.is_object() => val
                    .get("method")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string),
                _ => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_json",
                        "Invalid verify challenge request JSON",
                    );
                }
            },
        }
    };
    let key_path = resolve_server_domain_verify_key_path(&state.config);
    let key = match load_domain_verify_hmac_key(key_path.as_deref()) {
        Ok(k) => k,
        Err(err) => return map_domain_verify_err(err),
    };
    match execute_verify_domain_challenge(
        &state.db,
        &key,
        auth.user_id,
        &challenge_id,
        requested_method.as_deref(),
    )
    .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(resp) => resp,
    }
}

pub async fn apps_domains_mine(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state
        .db
        .list_verified_domains_by_owner(auth.user_id.0 as i64)
    {
        Ok(domains) => (StatusCode::OK, Json(MyVerifiedDomainsResponse { domains })).into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_domain_ownership_dispute(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<DomainOwnershipDisputeRequest>,
) -> Response {
    match state.db.suspend_disputed_host_listing(
        auth.user_id.0 as i64,
        &req.challenge_id,
        &req.reason,
        req.detail.as_deref(),
        None,
    ) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_domain_ownership_dispute_for_app(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(app_id): AxumPath<String>,
    Json(req): Json<DomainOwnershipDisputeRequest>,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    match state.db.suspend_disputed_host_listing(
        auth.user_id.0 as i64,
        &req.challenge_id,
        &req.reason,
        req.detail.as_deref(),
        Some(&app_id),
    ) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_admin_review_queue(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<AdminReviewQueueQuery>,
) -> Response {
    if !caller_is_admin(&state, auth.user_id) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Administrator moderator privilege required to access the MiniApp review queue",
        );
    }
    match state.db.list_admin_review_queue(query.status.as_deref()) {
        Ok(items) => {
            let total = items.len();
            (
                StatusCode::OK,
                Json(AdminReviewQueueResponse { items, total }),
            )
                .into_response()
        }
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_admin_review_decision(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(app_id): AxumPath<String>,
    Json(req): Json<AdminReviewDecisionRequest>,
) -> Response {
    if !caller_is_admin(&state, auth.user_id) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Administrator moderator privilege required to decide MiniApp review submissions",
        );
    }
    let Some(action) = ModeratorDecisionAction::parse(&req.decision) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_decision",
            &format!(
                "Unsupported decision `{}` (expected approve, request_changes, reject, suspend, or revoke)",
                req.decision
            ),
        );
    };
    let has_notes = req
        .notes
        .as_deref()
        .is_some_and(|n| !n.trim().is_empty());
    let has_codes = req.reason_codes.iter().any(|c| !c.trim().is_empty());
    if action.requires_reason() && !has_notes && !has_codes {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "reason_required",
            &format!(
                "Moderator decision `{}` requires at least one reasonCode or notes explanation",
                action.as_str()
            ),
        );
    }

    match state.db.apply_admin_review_decision(
        &app_id,
        req.version.as_deref(),
        auth.user_id.0 as i64,
        action,
        &req.reason_codes,
        req.notes.as_deref(),
    ) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_admin_audit_log(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(app_id): AxumPath<String>,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let is_admin = caller_is_admin(&state, auth.user_id);
    if !is_admin {
        let versions = match state.db.list_fapp_package_versions_meta(&app_id) {
            Ok(v) => v,
            Err(err) => return map_store_err(err),
        };
        let is_owner = versions
            .iter()
            .any(|v| v.publisher_user_id == auth.user_id.0 as i64);
        if !is_owner {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Only the app publisher or an administrator may inspect moderation audit logs",
            );
        }
    }
    match state.db.list_moderation_audit_log(&app_id) {
        Ok(entries) => (
            StatusCode::OK,
            Json(AppAuditLogResponse { app_id, entries }),
        )
            .into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_shortcuts_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state.db.list_personal_web_shortcuts(auth.user_id.0 as i64) {
        Ok(shortcuts) => (
            StatusCode::OK,
            Json(PersonalWebShortcutsResponse { shortcuts }),
        )
            .into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_shortcuts_upsert(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(shortcut_id): AxumPath<String>,
    Json(req): Json<UpsertPersonalWebShortcutRequest>,
) -> Response {
    let url = req.url.trim();
    if !url.starts_with("https://") || !is_public_http_url(url) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_shortcut_url",
            "Personal web shortcuts must use a public `https://` URL without private/loopback hosts or credentials",
        );
    }
    let Some(canonical_origin) = destination_origin(url) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_shortcut_url",
            "Could not resolve canonical origin for shortcut URL",
        );
    };
    if let Some(icon) = req.icon_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !icon.starts_with("https://") || !is_public_http_url(icon) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_icon_url",
                "Shortcut iconUrl must be a public `https://` URL",
            );
        }
    }
    let now_ms = Utc::now().timestamp_millis();
    match state.db.upsert_personal_web_shortcut(
        auth.user_id.0 as i64,
        &shortcut_id,
        &req,
        &canonical_origin,
        now_ms,
    ) {
        Ok(dto) => (StatusCode::OK, Json(dto)).into_response(),
        Err(err) => map_store_err(err),
    }
}

pub async fn apps_shortcuts_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(shortcut_id): AxumPath<String>,
) -> Response {
    match state
        .db
        .delete_personal_web_shortcut(auth.user_id.0 as i64, &shortcut_id)
    {
        Ok(_) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "shortcut_id": shortcut_id })),
        )
            .into_response(),
        Err(err) => map_store_err(err),
    }
}
