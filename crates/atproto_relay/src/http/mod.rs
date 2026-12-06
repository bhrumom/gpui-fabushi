//! Axum HTTP & WebSocket routing layer for `atproto_relay`.

pub mod admin_routes;
pub mod public_routes;

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::routing::{any, get, post};

use crate::error::RelayResult;
use crate::security::verify_admin_basic_auth;
use crate::service::RelayService;

/// Builds the complete Axum [`Router`] for `atproto_relay`.
pub fn build_router(relay: RelayService) -> Router {
    Router::new()
        // Health & Prometheus metrics
        .route("/xrpc/_health", get(public_routes::health))
        .route("/_health", get(public_routes::health))
        .route("/metrics", get(public_routes::metrics))
        // Public ATProto Relay Sync XRPC & Firehose
        .route(
            "/xrpc/com.atproto.sync.requestCrawl",
            post(public_routes::request_crawl),
        )
        .route(
            "/xrpc/com.atproto.sync.listHosts",
            get(public_routes::list_hosts),
        )
        .route(
            "/xrpc/com.atproto.sync.getHostStatus",
            get(public_routes::get_host_status),
        )
        .route(
            "/xrpc/com.atproto.sync.listRepos",
            get(public_routes::list_repos),
        )
        .route(
            "/xrpc/com.atproto.sync.getRepo",
            get(public_routes::get_repo),
        )
        .route(
            "/xrpc/com.atproto.sync.getRepoStatus",
            get(public_routes::get_repo_status),
        )
        .route(
            "/xrpc/com.atproto.sync.getLatestCommit",
            get(public_routes::get_latest_commit),
        )
        .route(
            "/xrpc/com.atproto.sync.subscribeRepos",
            any(public_routes::subscribe_repos),
        )
        // Jetstream JSON/zstd WebSocket stream
        .route("/subscribe", any(public_routes::jetstream_subscribe))
        // Basic-Auth Admin endpoints (/admin/*)
        .route("/admin/pds/list", get(admin_routes::pds_list))
        .route("/admin/pds/requestCrawl", post(admin_routes::pds_request_crawl))
        .route("/admin/pds/block", post(admin_routes::pds_block))
        .route("/admin/pds/unblock", post(admin_routes::pds_unblock))
        .route("/admin/repo/takeDown", post(admin_routes::repo_takedown))
        .route(
            "/admin/repo/reverseTakedown",
            post(admin_routes::repo_reverse_takedown),
        )
        .route(
            "/admin/subs/listDomainBans",
            get(admin_routes::list_domain_bans),
        )
        .route("/admin/subs/banDomain", post(admin_routes::ban_domain))
        .route(
            "/admin/subs/unblockDomain",
            post(admin_routes::unblock_domain),
        )
        .route("/admin/subs/unbanDomain", post(admin_routes::unblock_domain))
        .route("/admin/consumers/list", get(admin_routes::consumers_list))
        .layer(axum::middleware::from_fn(permissive_cors_middleware))
        .with_state(relay)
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

pub(crate) fn require_admin_auth(relay: &RelayService, headers: &HeaderMap) -> RelayResult<()> {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    verify_admin_basic_auth(auth_header, &relay.config().admin_password)
}
