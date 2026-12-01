//! HTTP handlers for `app.bsky.actor.*`, `app.fabushi.bot.*`, and all 21 `app.bsky.graph.*` routes.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::error::AppViewResult;
use crate::http::{
    QueryParams, accept_labelers, auth_optional, auth_required, parse_json_body, xrpc_json_response,
};
use crate::service::AppViewService;
use crate::types::{MuteActorInput, MuteActorListInput, MuteThreadInput};

// ---------------------------------------------------------------------------
// app.bsky.actor.* & app.fabushi.bot.*
// ---------------------------------------------------------------------------

pub async fn get_profile(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.actor.getProfile")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let (profile, target_did) = svc
        .get_profile(&actor, viewer.as_ref(), labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), Some(&target_did));
    Ok(xrpc_json_response(profile, &labelers, rev))
}

pub async fn get_profiles(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.actor.getProfiles")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actors = q.get_at_identifiers("actors")?;
    let out = svc
        .get_profiles(&actors, viewer.as_ref(), labelers.clone())
        .await?;
    let rev = svc.resolve_repo_rev_header(viewer.as_ref(), None);
    Ok(xrpc_json_response(out, &labelers, rev))
}

pub async fn search_actors(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.actor.searchActors")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let query_str = q.get("q").or_else(|| q.get("term")).unwrap_or("");
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .search_actors(query_str, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn search_actors_typeahead(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.actor.searchActorsTypeahead")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let query_str = q.get("q").or_else(|| q.get("term")).unwrap_or("");
    let limit = q.get_i64("limit")?;
    let out = svc
        .search_actors_typeahead(query_str, limit, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_suggestions(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.actor.getSuggestions")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_suggestions(limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_bot_declaration(
    State(svc): State<AppViewService>,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let out = svc.get_bot_declaration(&actor)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

// ---------------------------------------------------------------------------
// app.bsky.graph.*
// ---------------------------------------------------------------------------

pub async fn get_followers(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getFollowers")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_followers(&actor, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_follows(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getFollows")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_follows(&actor, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_known_followers(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.getKnownFollowers")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_known_followers(&actor, &viewer, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_relationships(
    State(svc): State<AppViewService>,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let others = q.get_at_identifiers("others")?;
    let out = svc.get_relationships(&actor, &others)?;
    Ok((StatusCode::OK, Json(out)).into_response())
}

pub async fn get_lists(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getLists")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_lists(&actor, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_list(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getList")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let list = q.get_at_uri("list")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_list(&list, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_blocks(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.getBlocks")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_blocks(&viewer, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_list_blocks(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.getListBlocks")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_list_blocks(&viewer, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_mutes(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.getMutes")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_mutes(&viewer, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_list_mutes(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.getListMutes")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_list_mutes(&viewer, limit, cursor, labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn mute_actor(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.muteActor")?;
    let input: MuteActorInput = parse_json_body(&body)?;
    svc.mute_actor(&viewer, &input)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn unmute_actor(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.unmuteActor")?;
    let input: MuteActorInput = parse_json_body(&body)?;
    svc.unmute_actor(&viewer, &input.actor)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn mute_actor_list(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.muteActorList")?;
    let input: MuteActorListInput = parse_json_body(&body)?;
    svc.mute_actor_list(&viewer, &input.list)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn unmute_actor_list(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.unmuteActorList")?;
    let input: MuteActorListInput = parse_json_body(&body)?;
    svc.unmute_actor_list(&viewer, &input.list)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn mute_thread(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.muteThread")?;
    let input: MuteThreadInput = parse_json_body(&body)?;
    svc.mute_thread(&viewer, &input.root)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn unmute_thread(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    body: Bytes,
) -> AppViewResult<Response> {
    let viewer = auth_required(&svc, &headers, "app.bsky.graph.unmuteThread")?;
    let input: MuteThreadInput = parse_json_body(&body)?;
    svc.unmute_thread(&viewer, &input.root)?;
    Ok((StatusCode::OK, Json(serde_json::json!({}))).into_response())
}

pub async fn get_starter_pack(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getStarterPack")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uri = q.get_at_uri("starterPack")?;
    let out = svc
        .get_starter_pack(&uri, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_starter_packs(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getStarterPacks")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let uris = q.get_at_uris("uris")?;
    let out = svc
        .get_starter_packs(&uris, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_actor_starter_packs(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getActorStarterPacks")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .get_actor_starter_packs(&actor, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn search_starter_packs(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.searchStarterPacks")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let query_str = q.get("q").unwrap_or("");
    let limit = q.get_i64("limit")?;
    let cursor = q.get("cursor");
    let out = svc
        .search_starter_packs(query_str, limit, cursor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}

pub async fn get_suggested_follows_by_actor(
    State(svc): State<AppViewService>,
    headers: HeaderMap,
    raw_query: RawQuery,
) -> AppViewResult<Response> {
    let viewer = auth_optional(&svc, &headers, "app.bsky.graph.getSuggestedFollowsByActor")?;
    let labelers = accept_labelers(&svc, &headers)?;
    let q = QueryParams::parse(raw_query);
    let actor = q.get_at_identifier("actor")?;
    let out = svc
        .get_suggested_follows_by_actor(&actor, viewer.as_ref(), labelers.clone())
        .await?;
    Ok(xrpc_json_response(out, &labelers, None))
}
