//! Canonical `/api/v1/fabushi/federation/*` HTTP routes for decentralized Site-as-a-Bot
//! onboarding, Skills invocation, external MiniApps/Games ingestion, and unified Swipe Feed.
//!
//! Backed strictly by per-user Layer-1 [`fabushi_harness::federation::FabushiFederationService`]
//! mounted on [`fabushi_harness::server_ops::FabushiServerOps`].

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use fabushi_harness::federation::{FederatedFeedQuery, FederatedItemKind, FederationError};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::{AppState, AuthBearer};

#[derive(Debug, Default, Deserialize)]
pub struct FederationSiteInput {
    pub url: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct FederationFeedHttpQuery {
    pub domain: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<usize>,
    pub q: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct FederationSkillInvokeInput {
    pub query: Option<String>,
    pub q: Option<String>,
}

fn federation_err(err: FederationError) -> Response {
    let (status, code) = match &err {
        FederationError::InvalidUrl { .. } => (StatusCode::BAD_REQUEST, "invalid_site_url"),
        FederationError::UnsafeUrl { .. } => (StatusCode::FORBIDDEN, "unsafe_site_url"),
        FederationError::OriginMismatch { .. } => (StatusCode::FORBIDDEN, "origin_mismatch"),
        FederationError::NotFound { .. } => (StatusCode::NOT_FOUND, "federated_site_not_found"),
        FederationError::SkillNotFound { .. } => {
            (StatusCode::NOT_FOUND, "federated_skill_not_found")
        }
        FederationError::SkillNotCallable { .. } => {
            (StatusCode::BAD_REQUEST, "federated_skill_not_callable")
        }
        FederationError::Parse { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "manifest_parse_error"),
        FederationError::Network { .. } => (StatusCode::BAD_GATEWAY, "federation_network_error"),
        FederationError::Storage(_) | FederationError::ServerOps(_) | FederationError::Serde(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "federation_internal_error")
        }
    };
    let safe_msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 512);
    (
        status,
        Json(json!({
            "error": {
                "code": code,
                "message": safe_msg,
            }
        })),
    )
        .into_response()
}

/// `POST /api/v1/fabushi/federation/discover`
pub async fn federation_discover(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<FederationSiteInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().discover(&body.url).await {
        Ok(bundle) => (StatusCode::OK, Json(bundle)).into_response(),
        Err(err) => federation_err(err),
    }
}

/// `POST /api/v1/fabushi/federation/sites`
pub async fn federation_sites_connect(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<FederationSiteInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().connect_site(&body.url).await {
        Ok(report) => (StatusCode::CREATED, Json(report)).into_response(),
        Err(err) => federation_err(err),
    }
}

/// `GET /api/v1/fabushi/federation/sites`
pub async fn federation_sites_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().list_sites() {
        Ok(sites) => (StatusCode::OK, Json(json!({ "sites": sites }))).into_response(),
        Err(err) => federation_err(err),
    }
}

/// `GET /api/v1/fabushi/federation/sites/{domain}`
pub async fn federation_sites_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(domain): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().get_site(&domain) {
        Ok(site) => (StatusCode::OK, Json(site)).into_response(),
        Err(err) => federation_err(err),
    }
}

/// `POST /api/v1/fabushi/federation/sites/{domain}/sync`
pub async fn federation_sites_sync(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(domain): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().sync_site(&domain).await {
        Ok(report) => (StatusCode::OK, Json(report)).into_response(),
        Err(err) => federation_err(err),
    }
}

/// `DELETE /api/v1/fabushi/federation/sites/{domain}`
pub async fn federation_sites_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(domain): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().remove_site(&domain) {
        Ok(removed) => (
            StatusCode::OK,
            Json(json!({ "domain": domain, "removed": removed })),
        )
            .into_response(),
        Err(err) => federation_err(err),
    }
}

/// `GET /api/v1/fabushi/federation/feed`
pub async fn federation_feed_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<FederationFeedHttpQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let kind = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(FederatedItemKind::parse_loose);
    let fed_query = FederatedFeedQuery {
        domain: query.domain,
        kind,
        limit: query.limit,
        interest_query: query.q,
    };
    match ws.ops.federation().list_feed_items(&fed_query) {
        Ok(items) => (
            StatusCode::OK,
            Json(json!({ "items": items, "count": items.len() })),
        )
            .into_response(),
        Err(err) => federation_err(err),
    }
}

/// `GET /api/v1/fabushi/federation/apps`
pub async fn federation_apps_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.federation().list_ecosystem_apps() {
        Ok(entries) => {
            let apps: Vec<Value> = entries
                .into_iter()
                .map(|(site, app, manifest)| {
                    json!({
                        "domain": site.domain,
                        "bot_id": site.bot.bot_id,
                        "bot_handle": site.bot.handle,
                        "bot_name": site.bot.display_name,
                        "app": app,
                        "manifest": manifest,
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({ "apps": apps, "count": apps.len() })),
            )
                .into_response()
        }
        Err(err) => federation_err(err),
    }
}

/// `POST /api/v1/fabushi/federation/sites/{domain}/skills/{slug}/invoke`
pub async fn federation_skill_invoke(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((domain, slug)): Path<(String, String)>,
    Json(body): Json<FederationSkillInvokeInput>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let q = body.query.as_deref().or(body.q.as_deref());
    match ws
        .ops
        .federation()
        .invoke_site_skill(&domain, &slug, q)
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(err) => federation_err(err),
    }
}
