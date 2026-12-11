//! Canonical HTTP routes for Fabushi Cloud MiniApp Repositories, Revisions,
//! Diffs, Live `.fapp` Previews, SemVer Auto-Bump, Server Preflight, Release Channels
//! (`stable` / `beta` + Instant Zero-Re-Review Rollback), GitHub Sync, and Remix/Fork:
//!
//! - `GET  /api/v1/fabushi/apps/{app_id}/repo` (OptionalAuth: owner/admin or published `allowRemix`)
//! - `GET  /api/v1/fabushi/apps/{app_id}/repo/revisions` (OptionalAuth)
//! - `GET  /api/v1/fabushi/apps/{app_id}/repo/tree` (OptionalAuth)
//! - `GET  /api/v1/fabushi/apps/{app_id}/repo/diff` (OptionalAuth)
//! - `POST /api/v1/fabushi/apps/{app_id}/repo/commits` (AuthBearer, Owner/Admin)
//! - `POST /api/v1/fabushi/apps/{app_id}/repo/revert` (AuthBearer, Owner/Admin)
//! - `GET  /api/v1/fabushi/apps/{app_id}/repo/preview.fapp` (AuthBearer, Owner/Admin)
//! - `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version` (AuthBearer, Owner/Admin)
//! - `POST /api/v1/fabushi/apps/{app_id}/repo/preflight` (AuthBearer, Owner/Admin)
//! - `GET  /api/v1/fabushi/apps/{app_id}/channels` (OptionalAuth)
//! - `PUT  /api/v1/fabushi/apps/{app_id}/channels` (AuthBearer, Owner/Admin)
//! - `PUT  /api/v1/fabushi/apps/{app_id}/repo/github` (AuthBearer, Owner/Admin)
//! - `POST /api/v1/fabushi/apps/{app_id}/fork` (AuthBearer)

use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post, put},
};
use fabushi_harness::apps::{
    FappVerificationPolicy, compute_tree_diff, is_valid_app_id, run_preflight_fapp, sha256_hex,
};
use gpui_telegram_proto::miniapp_package_contracts::FABUSHI_FAPP_MIME_TYPE;
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppChannelUpdateRequest, MiniAppCommitRequest,
    MiniAppForkRequest, MiniAppGitHubLinkRequest, MiniAppRepoPreflightResponse,
    MiniAppRevertRequest,
};
use gpui_telegram_proto::miniapp_submission_contracts::PreflightReportDto;
use serde::Deserialize;
use serde_json::json;

use crate::db::fapp_repo_store::harness_diff_to_proto;
use crate::db::fapp_store::FappStoreError;
use crate::routes::actions::OptionalAuth;
use crate::routes::err_resp;
use crate::routes::fapp_apps::{HEADER_FABUSHI_PACKAGE_SHA256, map_store_err};
use crate::routes::hermes::caller_is_admin;
use crate::server::{AppState, AuthBearer};

const MAX_REPO_COMMIT_BODY_BYTES: usize = 48 * 1024 * 1024;
const MAX_REPO_CONTROL_BODY_BYTES: usize = 256 * 1024;
const PRIVATE_NO_STORE: &str = "private, no-store";

/// Query params for `GET /api/v1/fabushi/apps/{app_id}/repo/revisions`.
#[derive(Debug, Default, Deserialize)]
pub struct RepoRevisionsQuery {
    pub branch: Option<String>,
    pub limit: Option<usize>,
}

/// Query params for `GET /api/v1/fabushi/apps/{app_id}/repo/tree`.
#[derive(Debug, Default, Deserialize)]
pub struct RepoTreeQuery {
    #[serde(alias = "rev", alias = "revId")]
    pub rev_id: Option<String>,
    #[serde(alias = "includeContent")]
    pub include_content: Option<bool>,
}

/// Query params for `GET /api/v1/fabushi/apps/{app_id}/repo/diff`.
#[derive(Debug, Default, Deserialize)]
pub struct RepoDiffQuery {
    #[serde(alias = "from_rev_id", alias = "fromRevId")]
    pub from: Option<String>,
    #[serde(alias = "to_rev_id", alias = "toRevId")]
    pub to: Option<String>,
}

/// Query params for `GET /api/v1/fabushi/apps/{app_id}/repo/preview.fapp` and `POST .../preflight`.
#[derive(Debug, Default, Deserialize)]
pub struct RepoRevisionRefQuery {
    #[serde(alias = "rev", alias = "revId")]
    pub rev_id: Option<String>,
}

/// Optional JSON body for `POST /api/v1/fabushi/apps/{app_id}/repo/preflight`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoPreflightBody {
    #[serde(default, alias = "rev_id", alias = "rev")]
    pub rev_id: Option<String>,
}

/// Builds the Axum router mounting all canonical MiniApp Repo, Channel, GitHub, and Fork routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/apps/{app_id}/repo", get(apps_repo_get))
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/revisions",
            get(apps_repo_revisions),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/tree",
            get(apps_repo_tree),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/diff",
            get(apps_repo_diff),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/commits",
            post(apps_repo_commit).layer(DefaultBodyLimit::max(MAX_REPO_COMMIT_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/revert",
            post(apps_repo_revert).layer(DefaultBodyLimit::max(MAX_REPO_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/preview.zip",
            get(apps_repo_preview_fapp),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/preview.fapp",
            get(apps_repo_preview_fapp),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/bump-version",
            post(apps_repo_bump_version).layer(DefaultBodyLimit::max(MAX_REPO_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/preflight",
            post(apps_repo_preflight).layer(DefaultBodyLimit::max(MAX_REPO_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/channels",
            get(apps_channels_get)
                .put(apps_channels_put)
                .layer(DefaultBodyLimit::max(MAX_REPO_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/github",
            put(apps_repo_github_put).layer(DefaultBodyLimit::max(MAX_REPO_CONTROL_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/fork",
            post(apps_repo_fork).layer(DefaultBodyLimit::max(MAX_REPO_CONTROL_BODY_BYTES)),
        )
}

fn optional_actor_ctx(state: &AppState, auth: &Option<AuthBearer>) -> (Option<i64>, bool) {
    match auth {
        Some(caller) => (
            Some(caller.user_id.0 as i64),
            caller_is_admin(state, caller.user_id),
        ),
        None => (None, false),
    }
}

fn map_repo_read_err(err: FappStoreError, has_auth: bool) -> Response {
    if !has_auth {
        if let FappStoreError::Forbidden(msg) = err {
            return err_resp(StatusCode::UNAUTHORIZED, "unauthorized", &msg);
        }
    }
    map_store_err(err)
}

fn map_repo_mutation_err(state: &AppState, app_id: &str, err: FappStoreError) -> Response {
    if let FappStoreError::Conflict(msg) = err {
        let current_head = state.db.get_miniapp_repo_head_rev_id(app_id);
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "revision_conflict",
                "message": msg,
                "currentHeadRevId": current_head,
            })),
        )
            .into_response();
    }
    map_store_err(err)
}

fn with_private_no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_NO_STORE),
    );
    resp
}

// ---------------------------------------------------------------------------
// 1. GET /api/v1/fabushi/apps/{app_id}/repo
// ---------------------------------------------------------------------------

pub async fn apps_repo_get(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
) -> Response {
    let (actor_uid, is_admin) = optional_actor_ctx(&state, &auth);
    match state
        .db
        .get_or_hydrate_miniapp_repo(&app_id, actor_uid, is_admin)
    {
        Ok(info) => with_private_no_store((StatusCode::OK, Json(info)).into_response()),
        Err(err) => map_repo_read_err(err, auth.is_some()),
    }
}

// ---------------------------------------------------------------------------
// 2. GET /api/v1/fabushi/apps/{app_id}/repo/revisions
// ---------------------------------------------------------------------------

pub async fn apps_repo_revisions(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    Query(query): Query<RepoRevisionsQuery>,
) -> Response {
    let (actor_uid, is_admin) = optional_actor_ctx(&state, &auth);
    match state.db.list_miniapp_revisions(
        &app_id,
        actor_uid,
        is_admin,
        query.branch.as_deref(),
        query.limit,
    ) {
        Ok(resp) => with_private_no_store((StatusCode::OK, Json(resp)).into_response()),
        Err(err) => map_repo_read_err(err, auth.is_some()),
    }
}

// ---------------------------------------------------------------------------
// 3. GET /api/v1/fabushi/apps/{app_id}/repo/tree
// ---------------------------------------------------------------------------

pub async fn apps_repo_tree(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    Query(query): Query<RepoTreeQuery>,
) -> Response {
    let (actor_uid, is_admin) = optional_actor_ctx(&state, &auth);
    let include_content = query.include_content.unwrap_or(true);
    match state.db.get_miniapp_tree_response(
        &app_id,
        query.rev_id.as_deref(),
        include_content,
        actor_uid,
        is_admin,
    ) {
        Ok(resp) => with_private_no_store((StatusCode::OK, Json(resp)).into_response()),
        Err(err) => map_repo_read_err(err, auth.is_some()),
    }
}

// ---------------------------------------------------------------------------
// 4. GET /api/v1/fabushi/apps/{app_id}/repo/diff
// ---------------------------------------------------------------------------

pub async fn apps_repo_diff(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    Query(query): Query<RepoDiffQuery>,
) -> Response {
    let (actor_uid, is_admin) = optional_actor_ctx(&state, &auth);
    match state.db.diff_miniapp_revisions(
        &app_id,
        query.from.as_deref(),
        query.to.as_deref(),
        actor_uid,
        is_admin,
    ) {
        Ok(resp) => with_private_no_store((StatusCode::OK, Json(resp)).into_response()),
        Err(err) => map_repo_read_err(err, auth.is_some()),
    }
}

// ---------------------------------------------------------------------------
// 5. POST /api/v1/fabushi/apps/{app_id}/repo/commits (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_commit(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: MiniAppCommitRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid MiniAppCommitRequest JSON: {err}"),
            );
        }
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .commit_miniapp_revision(&app_id, auth.user_id.0 as i64, is_admin, &req)
    {
        Ok(resp) => with_private_no_store((StatusCode::CREATED, Json(resp)).into_response()),
        Err(err) => map_repo_mutation_err(&state, &app_id, err),
    }
}

// ---------------------------------------------------------------------------
// 6. POST /api/v1/fabushi/apps/{app_id}/repo/revert (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_revert(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: MiniAppRevertRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid MiniAppRevertRequest JSON: {err}"),
            );
        }
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .revert_miniapp_revision(&app_id, auth.user_id.0 as i64, is_admin, &req)
    {
        Ok(resp) => with_private_no_store((StatusCode::CREATED, Json(resp)).into_response()),
        Err(err) => map_repo_mutation_err(&state, &app_id, err),
    }
}

// ---------------------------------------------------------------------------
// 7. GET /api/v1/fabushi/apps/{app_id}/repo/preview.fapp (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_preview_fapp(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    Query(query): Query<RepoRevisionRefQuery>,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let is_admin = caller_is_admin(&state, auth.user_id);
    let (repo, rev_id, _, tree) = match state.db.load_miniapp_revision_tree(
        &app_id,
        query.rev_id.as_deref(),
        Some(auth.user_id.0 as i64),
        is_admin,
        true,
    ) {
        Ok(v) => v,
        Err(err) => return map_store_err(err),
    };

    let (fapp_bytes, _manifest) = match tree.pack_preview_fapp() {
        Ok(packed) => packed,
        Err(err) => {
            return err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "preview_pack_failed",
                &fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400),
            );
        }
    };
    let digest = sha256_hex(&fapp_bytes);
    let short_rev: String = rev_id.chars().take(12).collect();
    let safe_filename: String = format!("{}-preview-{short_rev}.zip", repo.slug)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .collect();

    let mut resp = (StatusCode::OK, fapp_bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(FABUSHI_FAPP_MIME_TYPE),
    );
    if let Ok(v) = HeaderValue::from_str(&digest) {
        headers.insert(HeaderName::from_static(HEADER_FABUSHI_PACKAGE_SHA256), v);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_NO_STORE),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

// ---------------------------------------------------------------------------
// 8. POST /api/v1/fabushi/apps/{app_id}/repo/bump-version (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_bump_version(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: MiniAppBumpVersionRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid MiniAppBumpVersionRequest JSON: {err}"),
            );
        }
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .bump_miniapp_version(&app_id, auth.user_id.0 as i64, is_admin, &req)
    {
        Ok(resp) => with_private_no_store((StatusCode::CREATED, Json(resp)).into_response()),
        Err(err) => map_repo_mutation_err(&state, &app_id, err),
    }
}

// ---------------------------------------------------------------------------
// 9. POST /api/v1/fabushi/apps/{app_id}/repo/preflight (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_preflight(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    Query(query): Query<RepoRevisionRefQuery>,
    body: Bytes,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let body_req: RepoPreflightBody = if body.is_empty() {
        RepoPreflightBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(err) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Invalid preflight request JSON: {err}"),
                );
            }
        }
    };
    let requested_rev = body_req.rev_id.or(query.rev_id);
    let is_admin = caller_is_admin(&state, auth.user_id);
    let (_repo, rev_id, _, tree) = match state.db.load_miniapp_revision_tree(
        &app_id,
        requested_rev.as_deref(),
        Some(auth.user_id.0 as i64),
        is_admin,
        true,
    ) {
        Ok(v) => v,
        Err(err) => return map_store_err(err),
    };

    let (preview_bytes, _manifest) = match tree.pack_preview_fapp() {
        Ok(packed) => packed,
        Err(err) => {
            return err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "preflight_pack_failed",
                &fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400),
            );
        }
    };

    let policy = FappVerificationPolicy::default()
        .allow_local_dev(true)
        .allow_self_signed_community(true);
    let analysis = match run_preflight_fapp(&preview_bytes, &policy) {
        Ok(a) => a,
        Err(err) => {
            return err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "preflight_failed",
                &fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400),
            );
        }
    };
    let preflight_report: PreflightReportDto =
        match serde_json::to_value(&analysis.report).and_then(serde_json::from_value) {
            Ok(dto) => dto,
            Err(err) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "serialization_error",
                    &format!("Failed converting preflight report: {err}"),
                );
            }
        };

    let upgrade_diff = match state.db.load_latest_published_fapp_tree(&app_id) {
        Ok(Some((prev_label, prev_tree))) => {
            let report = compute_tree_diff(&prev_tree, &tree);
            Some(harness_diff_to_proto(
                &app_id,
                Some(prev_label),
                rev_id.clone(),
                report,
            ))
        }
        _ => None,
    };

    let resp = MiniAppRepoPreflightResponse {
        app_id,
        rev_id,
        preflight_report,
        upgrade_diff,
    };
    with_private_no_store((StatusCode::OK, Json(resp)).into_response())
}

// ---------------------------------------------------------------------------
// 10. GET /api/v1/fabushi/apps/{app_id}/channels (OptionalAuth)
// ---------------------------------------------------------------------------

pub async fn apps_channels_get(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
) -> Response {
    let (actor_uid, is_admin) = optional_actor_ctx(&state, &auth);
    match state.db.get_miniapp_channels(&app_id, actor_uid, is_admin) {
        Ok(resp) => with_private_no_store((StatusCode::OK, Json(resp)).into_response()),
        Err(err) => map_repo_read_err(err, auth.is_some()),
    }
}

// ---------------------------------------------------------------------------
// 11. PUT /api/v1/fabushi/apps/{app_id}/channels (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_channels_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: MiniAppChannelUpdateRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid MiniAppChannelUpdateRequest JSON: {err}"),
            );
        }
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .set_miniapp_channel(&app_id, auth.user_id.0 as i64, is_admin, &req)
    {
        Ok(resp) => with_private_no_store((StatusCode::OK, Json(resp)).into_response()),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 12. PUT /api/v1/fabushi/apps/{app_id}/repo/github (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_github_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: MiniAppGitHubLinkRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid MiniAppGitHubLinkRequest JSON: {err}"),
            );
        }
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .update_miniapp_github_settings(&app_id, auth.user_id.0 as i64, is_admin, &req)
    {
        Ok(info) => with_private_no_store((StatusCode::OK, Json(info)).into_response()),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 13. POST /api/v1/fabushi/apps/{app_id}/fork (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_repo_fork(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: MiniAppForkRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid MiniAppForkRequest JSON: {err}"),
            );
        }
    };
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .fork_miniapp_repo(&app_id, auth.user_id.0 as i64, is_admin, &req)
    {
        Ok(resp) => with_private_no_store((StatusCode::CREATED, Json(resp)).into_response()),
        Err(err) => map_store_err(err),
    }
}
