//! HTTP handlers for Notifications, Bookmarks, Drafts, Labeler, Unspecced, and Video routes.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use atproto_core::lexicon::app_bsky::bookmark::{CreateBookmarkInput, DeleteBookmarkInput};

use crate::error::AppViewResult;
use crate::http::{
    QueryParams, accept_labelers, auth_optional, auth_required, header_str, parse_json_body,
    xrpc_json_response,
};
use crate::service::AppViewService;
use crate::types::{CreateDraftInput, DeleteDraftInput, UpdateDraftInput};

// ---------------------------------------------------------------------------
// Notifications (4)
// ---------------------------------------------------------------------------

pub async fn list_notifications(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.notification.listNotifications")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let reasons = q.get_all("reasons");
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .list_notifications(&viewer, &reasons, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_grouped_notifications(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.notification.getGroupedNotifications")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let reasons = q.get_all("reasons");
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_grouped_notifications(&viewer, &reasons, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_unread_count(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.notification.getUnreadCount")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let out = svc
        .get_unread_count(&viewer, q.get("seenAt"), labelers)
        .await?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateSeenInput {
    seen_at: String,
}

pub async fn update_seen(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.notification.updateSeen")?;
    let input: RawUpdateSeenInput = parse_json_body(&body)?;
    svc.update_seen(&viewer, &input.seen_at)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

// ---------------------------------------------------------------------------
// Bookmarks (3)
// ---------------------------------------------------------------------------

pub async fn create_bookmark(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.bookmark.createBookmark")?;
    let input: CreateBookmarkInput = parse_json_body(&body)?;
    svc.create_bookmark(&viewer, &input)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn delete_bookmark(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.bookmark.deleteBookmark")?;
    let input: DeleteBookmarkInput = parse_json_body(&body)?;
    svc.delete_bookmark(&viewer, &input)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn get_bookmarks(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.bookmark.getBookmarks")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_bookmarks(&viewer, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

// ---------------------------------------------------------------------------
// Drafts (4)
// ---------------------------------------------------------------------------

pub async fn create_draft(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.draft.createDraft")?;
    let input: CreateDraftInput = parse_json_body(&body)?;
    let out = svc.create_draft(&viewer, &input)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

pub async fn update_draft(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.draft.updateDraft")?;
    let input: UpdateDraftInput = parse_json_body(&body)?;
    svc.update_draft(&viewer, &input)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn delete_draft(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.draft.deleteDraft")?;
    let input: DeleteDraftInput = parse_json_body(&body)?;
    svc.delete_draft(&viewer, &input)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn get_drafts(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.draft.getDrafts")?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc.get_drafts(&viewer, limit, cursor)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

// ---------------------------------------------------------------------------
// Labeler (1)
// ---------------------------------------------------------------------------

pub async fn get_labeler_services(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.labeler.getServices")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let dids = q.get_dids("dids")?;
    let detailed = q.get_bool("detailed")?.unwrap_or(false);
    let out = svc
        .get_labeler_services(&dids, detailed, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

// ---------------------------------------------------------------------------
// Unspecced (5)
// ---------------------------------------------------------------------------

pub async fn get_trending_topics(
    State(svc): State<AppViewService>,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let out = svc.get_trending_topics(limit)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

pub async fn get_trends(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.unspecced.getTrends")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let out = svc.get_trends(limit, viewer.as_ref(), labelers.clone()).await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_popular_feed_generators(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.unspecced.getPopularFeedGenerators")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let query_str = q.get("query");
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_popular_feed_generators(query_str, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_tagged_suggestions(State(svc): State<AppViewService>) -> AppViewResult<Response> {
    let out = svc.get_tagged_suggestions()?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

pub async fn get_config(State(svc): State<AppViewService>) -> impl IntoResponse {
    (StatusCode::OK, Json(svc.get_config()))
}

// ---------------------------------------------------------------------------
// Video (3)
// ---------------------------------------------------------------------------

pub async fn upload_video(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.video.uploadVideo")?;
    let content_type = header_str(&headers, "content-type").unwrap_or("video/mp4");
    let out = svc.upload_video(&viewer, content_type, body.to_vec())?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

pub async fn get_job_status(
    State(svc): State<AppViewService>,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let q = QueryParams::parse(raw_query);
    let job_id = q.get_required("jobId")?;
    let out = svc.get_video_job_status(&job_id)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

pub async fn get_upload_limits(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.video.getUploadLimits")?;
    let out = svc.get_video_upload_limits(&viewer)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}
