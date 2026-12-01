//! HTTP handlers for all 16 `app.bsky.feed.*` XRPC endpoints.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use atproto_core::lexicon::app_bsky::feed::SendInteractionsInput;
use atproto_core::syntax::Did;

use crate::error::{AppViewError, AppViewResult};
use crate::http::{
    QueryParams, accept_labelers, auth_optional, auth_required, header_str, parse_json_body,
    xrpc_json_response,
};
use crate::service::AppViewService;
use crate::service::feed_ops::{SearchPostsParams, parse_opt_cid};

pub async fn get_timeline(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.feed.getTimeline")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_timeline(&viewer, limit, cursor, labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(Some(&viewer), None);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn get_author_feed(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getAuthorFeed")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let filter = q.get("filter");
    let include_pins = q.get_bool("includePins")?.unwrap_or(false);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let (out, author_did) = svc
        .get_author_feed(
            &actor,
            filter,
            include_pins,
            limit,
            cursor,
            viewer.as_ref(),
            labelers.clone(),
        )
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), Some(&author_did));
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn get_post_thread(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getPostThread")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uri = q.get_at_uri("uri")?;
    let depth = q.get_i64("depth")?;
    let parent_height = q.get_i64("parentHeight")?;
    let out = svc
        .get_post_thread(&uri, depth, parent_height, viewer.as_ref(), labelers.clone())
        .await?;
    let subj_did = uri.authority().as_did();
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), subj_did);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn get_posts(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getPosts")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uris = q.get_at_uris("uris")?;
    let out = svc
        .get_posts(&uris, viewer.as_ref(), labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), None);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn get_likes(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getLikes")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uri = q.get_at_uri("uri")?;
    let cid = parse_opt_cid(q.get("cid"))?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_likes(&uri, cid, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_reposted_by(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getRepostedBy")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uri = q.get_at_uri("uri")?;
    let cid = parse_opt_cid(q.get("cid"))?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_reposted_by(&uri, cid, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_quotes(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getQuotes")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uri = q.get_at_uri("uri")?;
    let cid = parse_opt_cid(q.get("cid"))?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_quotes(&uri, cid, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_actor_likes(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getActorLikes")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let (out, actor_did) = svc
        .get_actor_likes(&actor, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), Some(&actor_did));
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn search_posts(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.searchPosts")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let raw_q = q.get("q").unwrap_or("").to_owned();
    if raw_q.trim().is_empty() {
        return Err(AppViewError::InvalidRequest(
            "query parameter 'q' must not be empty".to_owned(),
        ));
    }
    let params = SearchPostsParams {
        q: raw_q,
        sort: q.get("sort").map(str::to_owned),
        author: q.get("author").map(str::to_owned),
        mentions: q.get("mentions").map(str::to_owned),
        since: q.get("since").map(str::to_owned),
        until: q.get("until").map(str::to_owned),
        lang: q.get("lang").map(str::to_owned),
        domain: q.get("domain").map(str::to_owned),
        url: q.get("url").map(str::to_owned),
        tag: q.get_all("tag"),
        limit: q.get_i64("limit")?,
        cursor: q.get("cursor").map(str::to_owned),
    };
    let out = svc
        .search_posts(params, viewer.as_ref(), labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), None);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn get_feed(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getFeed")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let feed = q.get_at_uri("feed")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let inbound_auth = header_str(&headers, "authorization");
    let out = svc
        .get_feed(
            &feed,
            limit,
            cursor,
            viewer.as_ref(),
            inbound_auth,
            labelers.clone(),
        )
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), None);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn get_feed_generator(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getFeedGenerator")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let feed = q.get_at_uri("feed")?;
    let out = svc
        .get_feed_generator(&feed, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_feed_generators(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getFeedGenerators")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let feeds = q.get_at_uris("feeds")?;
    let out = svc
        .get_feed_generators(&feeds, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_actor_feeds(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getActorFeeds")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_actor_feeds(&actor, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_suggested_feeds(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getSuggestedFeeds")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_suggested_feeds(limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_list_feed(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.feed.getListFeed")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let list = q.get_at_uri("list")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_list_feed(&list, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), None);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn send_interactions(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.feed.sendInteractions")?;
    let input: SendInteractionsInput = parse_json_body(&body)?;
    let target_fg = header_str(&headers, "atproto-proxy")
        .and_then(|raw| raw.split('#').next())
        .and_then(|d| Did::parse(d.trim()).ok());
    svc.send_interactions(&viewer, &input, target_fg.as_ref())
        .await?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}
