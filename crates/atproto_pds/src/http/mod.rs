//! Axum HTTP & WebSocket routing layer for `atproto_pds`.

pub mod repo_routes;
pub mod server_routes;
pub mod sync_routes;
pub mod well_known;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::routing::{any, get, post};

use crate::error::{PdsError, PdsResult};
use crate::jwt::{extract_bearer_token, verify_admin_basic_auth};
use crate::service::{AuthAccount, PdsService};

/// Builds the complete Axum [`Router`] exposing all ATProto PDS XRPC, WebSocket,
/// well-known, health, `/tls-check`, and catchall service-proxy endpoints.
pub fn build_router(pds: PdsService) -> Router {
    let max_body = (pds.config().blob_upload_limit as usize).saturating_add(1024 * 1024);

    Router::new()
        // Operational, health & well-known routes
        .route("/xrpc/_health", get(well_known::health))
        .route("/.well-known/atproto-did", get(well_known::atproto_did))
        .route("/.well-known/did.json", get(well_known::did_json))
        .route(
            "/.well-known/oauth-protected-resource",
            get(well_known::oauth_protected_resource),
        )
        .route("/tls-check", get(well_known::tls_check))
        .route("/robots.txt", get(well_known::robots_txt))
        // com.atproto.server.*
        .route(
            "/xrpc/com.atproto.server.describeServer",
            get(server_routes::describe_server),
        )
        .route(
            "/xrpc/com.atproto.server.createAccount",
            post(server_routes::create_account),
        )
        .route(
            "/xrpc/com.atproto.server.createSession",
            post(server_routes::create_session),
        )
        .route(
            "/xrpc/com.atproto.server.refreshSession",
            post(server_routes::refresh_session),
        )
        .route(
            "/xrpc/com.atproto.server.getSession",
            get(server_routes::get_session),
        )
        .route(
            "/xrpc/com.atproto.server.deleteSession",
            post(server_routes::delete_session),
        )
        .route(
            "/xrpc/com.atproto.server.createAppPassword",
            post(server_routes::create_app_password),
        )
        .route(
            "/xrpc/com.atproto.server.listAppPasswords",
            get(server_routes::list_app_passwords),
        )
        .route(
            "/xrpc/com.atproto.server.revokeAppPassword",
            post(server_routes::revoke_app_password),
        )
        .route(
            "/xrpc/com.atproto.server.getServiceAuth",
            get(server_routes::get_service_auth),
        )
        .route(
            "/xrpc/com.atproto.server.checkAccountStatus",
            get(server_routes::check_account_status),
        )
        .route(
            "/xrpc/com.atproto.server.activateAccount",
            post(server_routes::activate_account),
        )
        .route(
            "/xrpc/com.atproto.server.deactivateAccount",
            post(server_routes::deactivate_account),
        )
        .route(
            "/xrpc/com.atproto.server.deleteAccount",
            post(server_routes::delete_account),
        )
        .route(
            "/xrpc/com.atproto.server.createInviteCode",
            post(server_routes::create_invite_code),
        )
        .route(
            "/xrpc/com.atproto.server.createInviteCodes",
            post(server_routes::create_invite_codes),
        )
        .route(
            "/xrpc/com.atproto.server.getAccountInviteCodes",
            get(server_routes::get_account_invite_codes),
        )
        .route(
            "/xrpc/com.atproto.server.reserveSigningKey",
            post(server_routes::reserve_signing_key),
        )
        // com.atproto.moderation.* & com.atproto.admin.*
        .route(
            "/xrpc/com.atproto.moderation.createReport",
            post(server_routes::create_report),
        )
        .route(
            "/xrpc/com.atproto.admin.getAccountInfo",
            get(server_routes::admin_get_account_info),
        )
        .route(
            "/xrpc/com.atproto.admin.updateSubjectStatus",
            post(server_routes::admin_update_subject_status),
        )
        .route(
            "/xrpc/com.atproto.admin.disableAccountInvites",
            post(server_routes::admin_disable_account_invites),
        )
        .route(
            "/xrpc/com.atproto.admin.deleteAccount",
            post(server_routes::admin_delete_account),
        )
        // com.atproto.repo.*, com.atproto.identity.*, app.bsky.actor.*Preferences
        .route(
            "/xrpc/com.atproto.repo.describeRepo",
            get(repo_routes::describe_repo),
        )
        .route(
            "/xrpc/com.atproto.repo.createRecord",
            post(repo_routes::create_record),
        )
        .route(
            "/xrpc/com.atproto.repo.putRecord",
            post(repo_routes::put_record),
        )
        .route(
            "/xrpc/com.atproto.repo.deleteRecord",
            post(repo_routes::delete_record),
        )
        .route(
            "/xrpc/com.atproto.repo.applyWrites",
            post(repo_routes::apply_writes),
        )
        .route(
            "/xrpc/com.atproto.repo.getRecord",
            get(repo_routes::get_record),
        )
        .route(
            "/xrpc/com.atproto.repo.listRecords",
            get(repo_routes::list_records),
        )
        .route(
            "/xrpc/com.atproto.repo.importRepo",
            post(repo_routes::import_repo),
        )
        .route(
            "/xrpc/com.atproto.repo.uploadBlob",
            post(repo_routes::upload_blob),
        )
        .route(
            "/xrpc/com.atproto.repo.listMissingBlobs",
            get(repo_routes::list_missing_blobs),
        )
        .route(
            "/xrpc/com.atproto.identity.resolveHandle",
            get(repo_routes::resolve_handle),
        )
        .route(
            "/xrpc/com.atproto.identity.updateHandle",
            post(repo_routes::update_handle),
        )
        .route(
            "/xrpc/com.atproto.identity.getRecommendedDidCredentials",
            get(repo_routes::get_recommended_did_credentials),
        )
        .route(
            "/xrpc/app.bsky.actor.getPreferences",
            get(repo_routes::get_preferences),
        )
        .route(
            "/xrpc/app.bsky.actor.putPreferences",
            post(repo_routes::put_preferences),
        )
        // com.atproto.sync.*
        .route(
            "/xrpc/com.atproto.sync.getRepo",
            get(sync_routes::get_repo),
        )
        .route(
            "/xrpc/com.atproto.sync.getBlocks",
            get(sync_routes::get_blocks),
        )
        .route(
            "/xrpc/com.atproto.sync.getRecord",
            get(sync_routes::get_record),
        )
        .route(
            "/xrpc/com.atproto.sync.getBlob",
            get(sync_routes::get_blob),
        )
        .route(
            "/xrpc/com.atproto.sync.listBlobs",
            get(sync_routes::list_blobs),
        )
        .route(
            "/xrpc/com.atproto.sync.listRepos",
            get(sync_routes::list_repos),
        )
        .route(
            "/xrpc/com.atproto.sync.getLatestCommit",
            get(sync_routes::get_latest_commit),
        )
        .route(
            "/xrpc/com.atproto.sync.getRepoStatus",
            get(sync_routes::get_repo_status),
        )
        .route(
            "/xrpc/com.atproto.sync.subscribeRepos",
            any(sync_routes::subscribe_repos),
        )
        // Catchall XRPC Service Proxy (`pipethrough`)
        .route("/xrpc/{nsid}", any(well_known::proxy_catchall))
        .layer(axum::middleware::from_fn(reject_proxied_protected_middleware))
        .layer(DefaultBodyLimit::max(max_body))
        .layer(axum::middleware::from_fn(permissive_cors_middleware))
        .with_state(pds)
}

async fn permissive_cors_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.method() == Method::OPTIONS {
        let mut resp = axum::response::IntoResponse::into_response(StatusCode::NO_CONTENT);
        apply_permissive_cors_headers(resp.headers_mut());
        return resp;
    }
    let mut resp = next.run(req).await;
    apply_permissive_cors_headers(resp.headers_mut());
    resp
}

fn apply_permissive_cors_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
}

async fn reject_proxied_protected_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if req.headers().contains_key("atproto-proxy")
        && let Some(nsid) = req.uri().path().strip_prefix("/xrpc/")
    {
        let Ok(parsed) = atproto_core::syntax::Nsid::parse(nsid) else {
            return axum::response::IntoResponse::into_response(PdsError::InvalidRequest(format!(
                "invalid XRPC NSID '{nsid}'"
            )));
        };
        let norm = parsed.normalize();
        if crate::proxy::is_protected_method(norm.as_str()) {
            return axum::response::IntoResponse::into_response(PdsError::InvalidToken(format!(
                "cannot proxy protected method '{nsid}'"
            )));
        }
    }
    next.run(req).await
}

/// Extracts and verifies an Access JWT (`typ: "at+jwt"`) from request headers.
pub(crate) fn require_access_auth(pds: &PdsService, headers: &HeaderMap) -> PdsResult<AuthAccount> {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let token = extract_bearer_token(auth_header)?;
    pds.authenticate_access_token(token)
}

/// Extracts a raw Bearer Refresh JWT from request headers.
pub(crate) fn extract_refresh_bearer(headers: &HeaderMap) -> PdsResult<&str> {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    extract_bearer_token(auth_header)
}

/// Verifies Admin HTTP Basic auth (`admin:<PDS_ADMIN_PASSWORD>`).
pub(crate) fn require_admin_auth(pds: &PdsService, headers: &HeaderMap) -> PdsResult<()> {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    verify_admin_basic_auth(auth_header, &pds.config().admin_password)
}

/// Rejects requests that attach an `atproto-proxy` header to a protected local PDS method.
pub(crate) fn reject_proxy_on_protected(headers: &HeaderMap, nsid: &str) -> PdsResult<()> {
    if headers.contains_key("atproto-proxy") {
        return Err(PdsError::InvalidToken(format!(
            "cannot proxy protected method '{nsid}'"
        )));
    }
    Ok(())
}
