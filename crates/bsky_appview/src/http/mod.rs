//! Axum 0.8 HTTP router, shared query/header helpers, discovery, health, and image proxy routes.

pub mod actor_graph_routes;
pub mod feed_routes;
pub mod notif_misc_routes;

use std::collections::HashMap;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use serde::Serialize;
use serde::de::DeserializeOwned;

use atproto_core::syntax::{AtIdentifier, AtUri, Did};

use crate::error::{AppViewError, AppViewResult};
use crate::labelers::{AcceptedLabeler, format_content_labelers_header};
use crate::media_proxy::parse_image_route_params;
use crate::service::AppViewService;

/// Builds the full `axum::Router` for `bsky_appview`.
pub fn build_router(svc: AppViewService) -> Router {
    Router::new()
        // Discovery, Health & Thumbnail Proxy
        .route("/.well-known/did.json", get(did_document))
        .route("/xrpc/_health", get(health))
        .route("/img/{*rest}", get(proxy_image))
        // app.bsky.feed.* (16 endpoints)
        .route("/xrpc/app.bsky.feed.getTimeline", get(feed_routes::get_timeline))
        .route("/xrpc/app.bsky.feed.getAuthorFeed", get(feed_routes::get_author_feed))
        .route("/xrpc/app.bsky.feed.getPostThread", get(feed_routes::get_post_thread))
        .route("/xrpc/app.bsky.feed.getPosts", get(feed_routes::get_posts))
        .route("/xrpc/app.bsky.feed.getLikes", get(feed_routes::get_likes))
        .route("/xrpc/app.bsky.feed.getRepostedBy", get(feed_routes::get_reposted_by))
        .route("/xrpc/app.bsky.feed.getQuotes", get(feed_routes::get_quotes))
        .route("/xrpc/app.bsky.feed.getActorLikes", get(feed_routes::get_actor_likes))
        .route("/xrpc/app.bsky.feed.searchPosts", get(feed_routes::search_posts))
        .route("/xrpc/app.bsky.feed.getFeed", get(feed_routes::get_feed))
        .route("/xrpc/app.bsky.feed.getFeedGenerator", get(feed_routes::get_feed_generator))
        .route("/xrpc/app.bsky.feed.getFeedGenerators", get(feed_routes::get_feed_generators))
        .route("/xrpc/app.bsky.feed.getActorFeeds", get(feed_routes::get_actor_feeds))
        .route("/xrpc/app.bsky.feed.getSuggestedFeeds", get(feed_routes::get_suggested_feeds))
        .route("/xrpc/app.bsky.feed.getListFeed", get(feed_routes::get_list_feed))
        .route("/xrpc/app.bsky.feed.sendInteractions", post(feed_routes::send_interactions))
        // app.bsky.actor.* & app.fabushi.bot.* (6 endpoints)
        .route("/xrpc/app.bsky.actor.getProfile", get(actor_graph_routes::get_profile))
        .route("/xrpc/app.bsky.actor.getProfiles", get(actor_graph_routes::get_profiles))
        .route("/xrpc/app.bsky.actor.searchActors", get(actor_graph_routes::search_actors))
        .route(
            "/xrpc/app.bsky.actor.searchActorsTypeahead",
            get(actor_graph_routes::search_actors_typeahead),
        )
        .route("/xrpc/app.bsky.actor.getSuggestions", get(actor_graph_routes::get_suggestions))
        .route(
            "/xrpc/app.fabushi.bot.getDeclaration",
            get(actor_graph_routes::get_bot_declaration),
        )
        // app.bsky.graph.* (21 endpoints)
        .route("/xrpc/app.bsky.graph.getFollowers", get(actor_graph_routes::get_followers))
        .route("/xrpc/app.bsky.graph.getFollows", get(actor_graph_routes::get_follows))
        .route(
            "/xrpc/app.bsky.graph.getKnownFollowers",
            get(actor_graph_routes::get_known_followers),
        )
        .route(
            "/xrpc/app.bsky.graph.getRelationships",
            get(actor_graph_routes::get_relationships),
        )
        .route("/xrpc/app.bsky.graph.getLists", get(actor_graph_routes::get_lists))
        .route("/xrpc/app.bsky.graph.getList", get(actor_graph_routes::get_list))
        .route("/xrpc/app.bsky.graph.getBlocks", get(actor_graph_routes::get_blocks))
        .route("/xrpc/app.bsky.graph.getListBlocks", get(actor_graph_routes::get_list_blocks))
        .route("/xrpc/app.bsky.graph.getMutes", get(actor_graph_routes::get_mutes))
        .route("/xrpc/app.bsky.graph.getListMutes", get(actor_graph_routes::get_list_mutes))
        .route("/xrpc/app.bsky.graph.muteActor", post(actor_graph_routes::mute_actor))
        .route("/xrpc/app.bsky.graph.unmuteActor", post(actor_graph_routes::unmute_actor))
        .route(
            "/xrpc/app.bsky.graph.muteActorList",
            post(actor_graph_routes::mute_actor_list),
        )
        .route(
            "/xrpc/app.bsky.graph.unmuteActorList",
            post(actor_graph_routes::unmute_actor_list),
        )
        .route("/xrpc/app.bsky.graph.muteThread", post(actor_graph_routes::mute_thread))
        .route("/xrpc/app.bsky.graph.unmuteThread", post(actor_graph_routes::unmute_thread))
        .route("/xrpc/app.bsky.graph.getStarterPack", get(actor_graph_routes::get_starter_pack))
        .route(
            "/xrpc/app.bsky.graph.getStarterPacks",
            get(actor_graph_routes::get_starter_packs),
        )
        .route(
            "/xrpc/app.bsky.graph.getActorStarterPacks",
            get(actor_graph_routes::get_actor_starter_packs),
        )
        .route(
            "/xrpc/app.bsky.graph.searchStarterPacks",
            get(actor_graph_routes::search_starter_packs),
        )
        .route(
            "/xrpc/app.bsky.graph.getSuggestedFollowsByActor",
            get(actor_graph_routes::get_suggested_follows_by_actor),
        )
        // Notifications (4), Bookmarks (3), Drafts (4), Labeler (1), Unspecced (5), Video (3)
        .route(
            "/xrpc/app.bsky.notification.listNotifications",
            get(notif_misc_routes::list_notifications),
        )
        .route(
            "/xrpc/app.bsky.notification.getGroupedNotifications",
            get(notif_misc_routes::get_grouped_notifications),
        )
        .route(
            "/xrpc/app.bsky.notification.getUnreadCount",
            get(notif_misc_routes::get_unread_count),
        )
        .route(
            "/xrpc/app.bsky.notification.updateSeen",
            post(notif_misc_routes::update_seen),
        )
        .route(
            "/xrpc/app.bsky.bookmark.createBookmark",
            post(notif_misc_routes::create_bookmark),
        )
        .route(
            "/xrpc/app.bsky.bookmark.deleteBookmark",
            post(notif_misc_routes::delete_bookmark),
        )
        .route(
            "/xrpc/app.bsky.bookmark.getBookmarks",
            get(notif_misc_routes::get_bookmarks),
        )
        .route(
            "/xrpc/app.bsky.draft.createDraft",
            post(notif_misc_routes::create_draft),
        )
        .route(
            "/xrpc/app.bsky.draft.updateDraft",
            post(notif_misc_routes::update_draft),
        )
        .route(
            "/xrpc/app.bsky.draft.deleteDraft",
            post(notif_misc_routes::delete_draft),
        )
        .route(
            "/xrpc/app.bsky.draft.getDrafts",
            get(notif_misc_routes::get_drafts),
        )
        .route(
            "/xrpc/app.bsky.labeler.getServices",
            get(notif_misc_routes::get_labeler_services),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTrendingTopics",
            get(notif_misc_routes::get_trending_topics),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTrends",
            get(notif_misc_routes::get_trends),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getPopularFeedGenerators",
            get(notif_misc_routes::get_popular_feed_generators),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getTaggedSuggestions",
            get(notif_misc_routes::get_tagged_suggestions),
        )
        .route(
            "/xrpc/app.bsky.unspecced.getConfig",
            get(notif_misc_routes::get_config),
        )
        .route(
            "/xrpc/app.bsky.video.uploadVideo",
            post(notif_misc_routes::upload_video),
        )
        .route(
            "/xrpc/app.bsky.video.getJobStatus",
            get(notif_misc_routes::get_job_status),
        )
        .route(
            "/xrpc/app.bsky.video.getUploadLimits",
            get(notif_misc_routes::get_upload_limits),
        )
        // Unknown XRPC methods -> 501 MethodNotImplemented JSON
        .route("/xrpc/{*rest}", any(unknown_xrpc_method))
        .with_state(svc)
}

async fn did_document(State(svc): State<AppViewService>) -> impl IntoResponse {
    (StatusCode::OK, Json(svc.did_document()))
}

async fn health() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({ "version": env!("CARGO_PKG_VERSION") })),
    )
}

pub async fn proxy_image(
    State(svc): State<AppViewService>,
    Path(rest): Path<String>,
) -> AppViewResult<Response> {
    let trimmed = rest.trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 3 {
        return Err(AppViewError::InvalidRequest(
            "invalid image proxy path (expected /img/{preset}/{did}/{cid})".to_owned(),
        ));
    }
    let (parsed_preset, parsed_did, parsed_cid) =
        parse_image_route_params(parts[0], parts[1], parts[2])?;
    let (mime, bytes) = svc
        .fetch_and_render_image(parsed_preset, &parsed_did, &parsed_cid)
        .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime).unwrap_or_else(|_| HeaderValue::from_static("image/jpeg")),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn unknown_xrpc_method(Path(rest): Path<String>) -> AppViewResult<Response> {
    Err(AppViewError::MethodNotImplemented(format!(
        "XRPC method '{rest}' is not implemented by bsky_appview"
    )))
}

// ---------------------------------------------------------------------------
// Shared Request/Response Helpers
// ---------------------------------------------------------------------------

pub(crate) struct QueryParams {
    map: HashMap<String, Vec<String>>,
}

impl QueryParams {
    pub fn parse(raw: RawQuery) -> Self {
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        if let Some(q) = raw.0 {
            for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
                map.entry(k.into_owned()).or_default().push(v.into_owned());
            }
        }
        Self { map }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).and_then(|v| v.first()).map(String::as_str)
    }

    pub fn get_all(&self, key: &str) -> Vec<String> {
        self.map.get(key).cloned().unwrap_or_default()
    }

    pub fn get_required(&self, key: &str) -> AppViewResult<String> {
        self.get(key)
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppViewError::BadQueryString(format!("missing required query parameter '{key}'"))
            })
    }

    pub fn get_i64(&self, key: &str) -> AppViewResult<Option<i64>> {
        match self.get(key) {
            None => Ok(None),
            Some(s) => s
                .parse::<i64>()
                .map(Some)
                .map_err(|_| AppViewError::BadQueryString(format!("invalid integer '{key}'='{s}'"))),
        }
    }

    pub fn get_bool(&self, key: &str) -> AppViewResult<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some("true") | Some("1") => Ok(Some(true)),
            Some("false") | Some("0") => Ok(Some(false)),
            Some(other) => Err(AppViewError::BadQueryString(format!(
                "invalid boolean '{key}'='{other}'"
            ))),
        }
    }

    pub fn get_at_uri(&self, key: &str) -> AppViewResult<AtUri> {
        let raw = self.get_required(key)?;
        AtUri::parse(&raw)
            .map_err(|e| AppViewError::InvalidRequest(format!("invalid AT-URI '{key}': {e}")))
    }

    pub fn get_at_identifier(&self, key: &str) -> AppViewResult<AtIdentifier> {
        let raw = self.get_required(key)?;
        AtIdentifier::parse(&raw)
            .map_err(|e| AppViewError::InvalidRequest(format!("invalid identifier '{key}': {e}")))
    }

    pub fn get_at_uris(&self, key: &str) -> AppViewResult<Vec<AtUri>> {
        let raw = self.get_all(key);
        let mut out = Vec::with_capacity(raw.len());
        for s in raw {
            out.push(AtUri::parse(&s).map_err(|e| {
                AppViewError::InvalidRequest(format!("invalid AT-URI in '{key}': {e}"))
            })?);
        }
        Ok(out)
    }

    pub fn get_at_identifiers(&self, key: &str) -> AppViewResult<Vec<AtIdentifier>> {
        let raw = self.get_all(key);
        let mut out = Vec::with_capacity(raw.len());
        for s in raw {
            out.push(AtIdentifier::parse(&s).map_err(|e| {
                AppViewError::InvalidRequest(format!("invalid identifier in '{key}': {e}"))
            })?);
        }
        Ok(out)
    }

    pub fn get_dids(&self, key: &str) -> AppViewResult<Vec<Did>> {
        let raw = self.get_all(key);
        let mut out = Vec::with_capacity(raw.len());
        for s in raw {
            out.push(Did::parse(&s).map_err(|e| {
                AppViewError::InvalidRequest(format!("invalid DID in '{key}': {e}"))
            })?);
        }
        Ok(out)
    }
}

pub(crate) fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub(crate) fn auth_optional(
    svc: &AppViewService,
    headers: &HeaderMap,
    lxm: &str,
) -> AppViewResult<Option<Did>> {
    svc.auth().authenticate_optional(
        header_str(headers, "authorization"),
        &svc.config().service_did,
        Some(lxm),
    )
}

pub(crate) fn auth_required(
    svc: &AppViewService,
    headers: &HeaderMap,
    lxm: &str,
) -> AppViewResult<Did> {
    svc.auth().authenticate_required(
        header_str(headers, "authorization"),
        &svc.config().service_did,
        Some(lxm),
    )
}

pub(crate) fn accept_labelers(
    svc: &AppViewService,
    headers: &HeaderMap,
) -> AppViewResult<Vec<AcceptedLabeler>> {
    svc.resolve_accepted_labelers(header_str(headers, "atproto-accept-labelers"))
}

pub(crate) fn parse_json_body<T: DeserializeOwned>(body: &Bytes) -> AppViewResult<T> {
    serde_json::from_slice(body)
        .map_err(|e| AppViewError::InvalidRequest(format!("invalid JSON body: {e}")))
}

/// Builds a JSON response with `atproto-content-labelers` and optional `Atproto-Repo-Rev`.
pub(crate) fn xrpc_json_response<T: Serialize>(
    payload: T,
    accepted: &[AcceptedLabeler],
    repo_rev: Option<String>,
) -> Response {
    let mut headers = HeaderMap::new();
    let labelers_val = format_content_labelers_header(accepted);
    if let Ok(hv) = HeaderValue::from_str(&labelers_val) {
        headers.insert(HeaderName::from_static("atproto-content-labelers"), hv);
    }
    if let Some(rev) = repo_rev
        && let Ok(hv) = HeaderValue::from_str(&rev)
    {
        headers.insert(HeaderName::from_static("atproto-repo-rev"), hv);
    }
    (StatusCode::OK, headers, Json(payload)).into_response()
}
