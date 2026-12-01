//! Axum 0.8 HTTP XRPC routes for `bsky_feedgen`.

use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use atproto_core::lexicon::app_bsky::feed::{
    DescribeFeedGeneratorOutput, GetFeedSkeletonOutput, SendInteractionsInput,
};
use atproto_core::syntax::{AtUri, DidDocument};

use crate::error::{FeedGenError, FeedGenResult};
use crate::service::FeedGenService;

/// Constructs the Axum 0.8 router serving all Bluesky Custom Feed Generator endpoints.
pub fn build_router(svc: FeedGenService) -> Router {
    Router::new()
        .route("/.well-known/did.json", get(well_known_did))
        .route("/xrpc/_health", get(health))
        .route(
            "/xrpc/app.bsky.feed.describeFeedGenerator",
            get(describe_feed_generator),
        )
        .route(
            "/xrpc/app.bsky.feed.getFeedSkeleton",
            get(get_feed_skeleton),
        )
        .route(
            "/xrpc/app.bsky.feed.sendInteractions",
            post(send_interactions),
        )
        .with_state(svc)
}

fn auth_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
}

fn parse_query_pairs(raw: Option<&str>) -> Vec<(String, String)> {
    raw.map(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    })
    .unwrap_or_default()
}

fn first_param<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

async fn well_known_did(State(svc): State<FeedGenService>) -> Json<DidDocument> {
    Json(svc.did_document())
}

async fn health() -> Json<Value> {
    Json(json!({ "version": env!("CARGO_PKG_VERSION") }))
}

async fn describe_feed_generator(
    State(svc): State<FeedGenService>,
) -> Json<DescribeFeedGeneratorOutput> {
    Json(svc.describe_feed_generator())
}

async fn get_feed_skeleton(
    State(svc): State<FeedGenService>,
    headers: HeaderMap,
    RawQuery(raw_q): RawQuery,
) -> FeedGenResult<Json<GetFeedSkeletonOutput>> {
    let pairs = parse_query_pairs(raw_q.as_deref());
    let feed_raw = first_param(&pairs, "feed")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| FeedGenError::InvalidRequest("missing required parameter 'feed'".to_owned()))?;
    let feed_uri = AtUri::parse(feed_raw).map_err(|_| {
        FeedGenError::UnknownFeed(format!("invalid feed AT-URI '{feed_raw}'"))
    })?;

    let limit = match first_param(&pairs, "limit") {
        Some(raw) => raw.parse::<usize>().map_err(|_| {
            FeedGenError::InvalidRequest(format!("invalid limit '{raw}': expected integer 1..=100"))
        })?,
        None => 50,
    };
    let cursor = first_param(&pairs, "cursor").filter(|c| !c.is_empty());

    let viewer = svc.authenticate_optional(
        auth_header(&headers),
        Some("app.bsky.feed.getFeedSkeleton"),
    )?;

    let out = svc.get_feed_skeleton_direct(&feed_uri, viewer.as_ref(), limit, cursor)?;
    Ok(Json(out))
}

async fn send_interactions(
    State(svc): State<FeedGenService>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> FeedGenResult<Json<Value>> {
    let viewer = svc.authenticate_required(
        auth_header(&headers),
        Some("app.bsky.feed.sendInteractions"),
    )?;
    let input: SendInteractionsInput = serde_json::from_slice(&body)
        .map_err(|e| FeedGenError::InvalidRequest(format!("invalid interactions JSON: {e}")))?;
    svc.send_interactions_direct(&viewer, &input)?;
    Ok(Json(json!({})))
}
