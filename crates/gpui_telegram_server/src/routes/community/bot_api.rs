//! Standard Telegram Bot API `/bot/{token}/community.*` and `/bot{token}/community.*` dispatcher.

use crate::atproto_bridge::bot_runner::is_quoting_allowed_by_postgate;
use crate::atproto_bridge::projector::{
    check_ozone_moderator_for_did, enrich_create_comment_response_value,
    enrich_create_post_response_value, enrich_feed_response_value, enrich_post_detail_value,
    enrich_search_response_value, sync_comment_to_pds, sync_like_to_pds, sync_mod_action_to_ozone,
    sync_post_to_pds, sync_repost_to_pds,
};
use crate::db::miniapp_store::BotRegistryRecord;
use crate::routes::community::auth::ensure_bot_actor_synced;
use crate::routes::community::bot_dispatch::{
    check_bot_comment_loop_guard_tx, dispatch_comment_bot_effects, dispatch_post_bot_effects,
};
use crate::routes::community::lists_search::{
    execute_community_search, parse_search_sort, parse_search_tab,
};
use crate::routes::community::posts::{
    ensure_comment_publicly_interactable_conn, ensure_post_mod_target_allowed_conn,
    ensure_post_publicly_interactable_conn, is_post_publicly_interactable, load_post_detail_conn,
    sanitize_create_post_response_conn, sanitize_post_embedded_refs_conn,
    validate_create_post_references_conn,
};
use crate::routes::community::{
    authorized_media_user_ids_for_bot, broadcast_community_event, collect_post_media_ids,
    delete_post_in_search, sync_post_in_search, validate_community_media_access_db,
};
use crate::server::AppState;
use atproto_core::syntax::Did;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use chrono::Utc;
use gpui_telegram_community::store::ops;
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_proto::community_contracts::{
    ActorKind, CommentSort, CommunityNotificationDto, CommunityNotificationKind,
    CommunitySearchRequestDto, CreateCommentRequest, CreatePostRequest, FeedQueryParams,
    ModActionKind, ModActionRequest, NotificationsListResponse, PostFormat, PostStatus,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};
use std::sync::Arc;

fn bot_ok(result: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "result": result })),
    )
        .into_response()
}

fn bot_err(status: StatusCode, error_code: i64, description: &str) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error_code": error_code, "description": description })),
    )
        .into_response()
}

fn bot_map_err(err: TelegramError) -> Response {
    match err {
        TelegramError::Auth(m) | TelegramError::AuthFailed(m) => {
            bot_err(StatusCode::UNAUTHORIZED, 401, &m)
        }
        TelegramError::NotFound(m) => bot_err(StatusCode::NOT_FOUND, 404, &m),
        TelegramError::PermissionDenied(m) => bot_err(StatusCode::FORBIDDEN, 403, &m),
        TelegramError::Validation(m) => {
            let lower = m.to_ascii_lowercase();
            if lower.contains("already exists") || lower.contains("already taken") {
                bot_err(StatusCode::CONFLICT, 409, &m)
            } else if lower.contains("poll is closed") || lower.contains("cannot edit a deleted") {
                bot_err(StatusCode::GONE, 410, &m)
            } else {
                bot_err(StatusCode::BAD_REQUEST, 400, &m)
            }
        }
        TelegramError::Database(m) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &m),
        other => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &other.to_string()),
    }
}

fn p_str<'a>(params: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = params
            .get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s);
        }
    }
    None
}

fn p_i64(params: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = params.get(*k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<i64>().ok()) {
                return Some(s);
            }
        }
    }
    None
}

fn p_bool(params: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    for k in keys {
        if let Some(v) = params.get(*k) {
            if let Some(b) = v.as_bool() {
                return Some(b);
            }
            if let Some(n) = v.as_i64() {
                return Some(n != 0);
            }
            if let Some(s) = v.as_str() {
                match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => return Some(true),
                    "false" | "0" | "no" => return Some(false),
                    _ => {}
                }
            }
        }
    }
    None
}

fn resolve_entity_id_from_at_uri(state: &AppState, raw: &str) -> String {
    if raw.starts_with("at://")
        && let Ok(Some(link)) = state.db.get_atproto_record_link_by_uri(raw)
    {
        return link.entity_id;
    }
    raw.to_owned()
}

/// Dispatches all `/bot/{token}/community.<method>` and `/bot{token}/community.<method>` calls.
pub async fn dispatch_community_bot_api(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    method_lc: &str,
    raw_method: &str,
    params: &Map<String, Value>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    let bot_actor = match ensure_bot_actor_synced(&state.db, bot, now_ms) {
        Ok(a) => a,
        Err(e) => return bot_map_err(e),
    };

    match method_lc {
        "community.getfeed" => handle_get_feed(state, &bot_actor.actor_id, params, now_ms),
        "community.getpost" => handle_get_post(state, &bot_actor.actor_id, params),
        "community.createpost" => handle_create_post(state, bot, &bot_actor, params, now_ms).await,
        "community.createcomment" => handle_create_comment(state, &bot_actor, params, now_ms).await,
        "community.vote" => handle_vote(state, &bot_actor.actor_id, params, now_ms),
        "community.like" => handle_like(state, &bot_actor, params, now_ms).await,
        "community.repost" => handle_repost(state, &bot_actor, params, now_ms).await,
        "community.quotepost" => handle_quote_post(state, bot, &bot_actor, params, now_ms).await,
        "community.search" => handle_search(state, &bot_actor.actor_id, params),
        "community.getmentions" => handle_get_mentions(state, &bot_actor.actor_id, params),
        "community.modaction" | "community.moderate" => {
            handle_mod_action(state, &bot_actor, params, now_ms).await
        }
        _ => bot_err(
            StatusCode::NOT_FOUND,
            404,
            &format!("Not Found: unknown method '{raw_method}'"),
        ),
    }
}

fn handle_get_feed(
    state: &Arc<AppState>,
    actor_id: &str,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    let q = FeedQueryParams {
        tab: p_str(params, &["tab"]).map(str::to_string),
        sort: p_str(params, &["sort"]).map(str::to_string),
        time: p_str(params, &["time"]).map(str::to_string),
        actor_filter: p_str(params, &["actor_filter"]).map(str::to_string),
        community: p_str(params, &["community", "community_slug"]).map(str::to_string),
        list_id: p_str(params, &["list_id"]).map(str::to_string),
        actor: p_str(params, &["actor"]).map(str::to_string),
        flair: p_str(params, &["flair"]).map(str::to_string),
        cursor: p_str(params, &["cursor"]).map(str::to_string),
        limit: p_i64(params, &["limit"]).map(|n| n.clamp(1, 100) as usize),
    };
    let req = q.into_feed_request();
    match state.db.pool().with_reader(|conn| {
        let mut resp = ops::get_feed_conn(conn, actor_id, &req, now_ms)?;
        for item in &mut resp.items {
            sanitize_post_embedded_refs_conn(conn, &mut item.post);
        }
        Ok(resp)
    }) {
        Ok(resp) => {
            let mut val = serde_json::to_value(resp).unwrap_or_default();
            enrich_feed_response_value(&state.db, &mut val);
            bot_ok(val)
        }
        Err(e) => bot_map_err(e),
    }
}

fn handle_get_post(state: &Arc<AppState>, actor_id: &str, params: &Map<String, Value>) -> Response {
    let Some(raw_post_id) = p_str(params, &["post_id", "at_uri"]) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: post_id is required",
        );
    };
    let post_id = resolve_entity_id_from_at_uri(state, raw_post_id);
    let sort = p_str(params, &["comment_sort", "sort"])
        .and_then(CommentSort::parse)
        .unwrap_or(CommentSort::Best);
    let max_depth = p_i64(params, &["max_depth"]).map(|d| d.clamp(1, 32) as u32);
    let limit = p_i64(params, &["limit", "comments_limit"])
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    match state.db.pool().with_reader(|conn| {
        load_post_detail_conn(conn, &post_id, Some(actor_id), sort, max_depth, limit)
    }) {
        Ok(resp) => {
            let mut val = serde_json::to_value(resp).unwrap_or_default();
            enrich_post_detail_value(&state.db, &mut val);
            bot_ok(val)
        }
        Err(e) => bot_map_err(e),
    }
}

fn build_create_post_from_params(
    params: &Map<String, Value>,
    force_quote: bool,
) -> Result<CreatePostRequest, String> {
    let mut normalized = params.clone();
    if let Some(t) = normalized.remove("text") {
        normalized.entry("body".to_string()).or_insert(t);
    }
    if let Some(c) = normalized.remove("community") {
        normalized.entry("community_slug".to_string()).or_insert(c);
    }
    if force_quote {
        if !normalized.contains_key("quoted_post_id") {
            if let Some(pid) = normalized
                .get("post_id")
                .or_else(|| normalized.get("at_uri"))
                .or_else(|| normalized.get("quoted_uri"))
                .cloned()
            {
                normalized.insert("quoted_post_id".to_string(), pid);
            }
        }
        normalized.insert("format".to_string(), json!("quote"));
    }
    let mut req: CreatePostRequest = serde_json::from_value(Value::Object(normalized))
        .map_err(|e| format!("Bad Request: invalid post parameters: {e}"))?;
    if force_quote {
        req.format = PostFormat::Quote;
        if req
            .quoted_post_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            return Err("Bad Request: quoted_post_id (or post_id) is required".to_string());
        }
    }
    Ok(req)
}

async fn handle_create_post_inner(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    force_quote: bool,
    now_ms: i64,
) -> Response {
    let mut req = match build_create_post_from_params(params, force_quote) {
        Ok(r) => r,
        Err(msg) => return bot_err(StatusCode::BAD_REQUEST, 400, &msg),
    };
    if let Some(ref qid) = req.quoted_post_id {
        let resolved_qid = resolve_entity_id_from_at_uri(state, qid);
        req.quoted_post_id = Some(resolved_qid.clone());
        if let Ok(Some(qlink)) = state
            .db
            .get_atproto_record_link_by_entity("post", &resolved_qid)
            && let Ok(Some(blink)) = state
                .db
                .get_atproto_actor_link_by_actor_id(&bot_actor.actor_id)
            && let Ok(bot_did) = Did::parse(&blink.did)
            && !is_quoting_allowed_by_postgate(state, &qlink.at_uri, &bot_did)
        {
            return bot_err(
                StatusCode::FORBIDDEN,
                403,
                "Forbidden: quoting this post is disabled by its Postgate",
            );
        }
    }
    let media_ids = collect_post_media_ids(&req);
    let allowed_uids = authorized_media_user_ids_for_bot(bot, bot_actor);
    if let Err(e) = validate_community_media_access_db(&state.db, &allowed_uids, &media_ids) {
        return bot_map_err(e);
    }

    let mut create_mod_verdict: Option<gpui_telegram_proto::ModerationVerdictDto> = None;
    if req.status == PostStatus::Published
        && req.visibility == gpui_telegram_proto::ContentVisibility::Public
    {
        let billing_uid = (bot.owner_user_id > 0)
            .then_some(gpui_telegram_core::types::UserId(bot.owner_user_id as u64))
            .or_else(|| {
                bot_actor
                    .owner_user_id
                    .and_then(|u| u64::try_from(u).ok())
                    .filter(|&u| u > 0)
                    .map(gpui_telegram_core::types::UserId)
            });
        let Some(uid) = billing_uid else {
            return bot_err(
                StatusCode::FORBIDDEN,
                403,
                "Public community bot publishing requires an owner user account for official AI moderation quota",
            );
        };
        let mut combined_body = req.body.clone();
        for tp in &req.thread_parts {
            if !tp.body.trim().is_empty() {
                combined_body.push_str("\n\n");
                combined_body.push_str(&tp.body);
            }
        }
        let urls: Vec<String> = req
            .link_preview
            .as_ref()
            .map(|lp| vec![lp.url.clone()])
            .unwrap_or_default();
        let sub = fabushi_harness::moderation::ModerationSubmission {
            domain: gpui_telegram_proto::ModerationContentDomain::CommunityPost,
            target_id: format!("bot_post_pending_{}", bot.bot_user_id),
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            author_user_id: Some(uid.0 as i64),
            title: req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| combined_body.chars().take(60).collect()),
            summary_or_body: combined_body,
            urls,
            artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
                name: "tags.json".to_string(),
                content: serde_json::to_string(&req.tags).unwrap_or_else(|_| "[]".to_string()),
            }],
            metadata_json: Some(json!({
                "community_slug": req.community_slug,
                "author_actor_id": bot_actor.actor_id,
                "format": req.format.as_str(),
            })),
        };
        let outcome = match crate::routes::moderation::moderate_public_content(state, uid, &sub)
            .await
        {
            Ok(o) => o,
            Err(resp) => return resp,
        };
        create_mod_verdict = Some(outcome.verdict().clone());
    }

    let res = state.db.pool().with_transaction(|tx| {
        validate_create_post_references_conn(tx, &req)?;
        let mut created = ops::create_post_tx(tx, &bot_actor.actor_id, &req, now_ms)?;
        sanitize_create_post_response_conn(tx, &mut created);
        Ok(created)
    });
    match res {
        Ok(mut created) => {
            if let Some(ref v) = create_mod_verdict {
                let _ = state.db.stamp_community_post_moderation(
                    &created.post.post_id,
                    created.post.visibility,
                    v,
                );
                created.post.moderation_status = Some(v.outcome.as_str().to_string());
                created.post.moderation_summary = Some(if v.summary_zh.trim().is_empty() {
                    v.summary_en.clone()
                } else {
                    v.summary_zh.clone()
                });
            }
            if is_post_publicly_interactable(&created.post) {
                let _ = state.community_search_indexer.index_post(&created.post);
                let _ = sync_post_to_pds(state, bot_actor, &created.post).await;
                for tp in &created.thread_posts {
                    if is_post_publicly_interactable(tp) {
                        let _ = state.community_search_indexer.index_post(tp);
                        let _ = sync_post_to_pds(state, bot_actor, tp).await;
                    }
                }
                let _ = state.community_search_indexer.commit();
                broadcast_community_event(
                    state,
                    "post_created",
                    created.post.community_id.clone(),
                    Some(created.post.post_id.clone()),
                    None,
                    Some(bot_actor.actor_id.clone()),
                    &json!({
                        "post_id": created.post.post_id,
                        "community_slug": created.post.community_slug,
                        "author_actor_id": bot_actor.actor_id,
                        "author_kind": bot_actor.actor_kind.as_str(),
                        "text": created.post.body,
                        "via": "bot_api",
                    }),
                );
                dispatch_post_bot_effects(state, &created.post, bot_actor, now_ms);
            }
            let mut val = serde_json::to_value(&created).unwrap_or_default();
            enrich_create_post_response_value(&state.db, &mut val);
            bot_ok(val)
        }
        Err(e) => bot_map_err(e),
    }
}

async fn handle_create_post(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    handle_create_post_inner(state, bot, bot_actor, params, false, now_ms).await
}

async fn handle_quote_post(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    handle_create_post_inner(state, bot, bot_actor, params, true, now_ms).await
}

async fn handle_create_comment(
    state: &Arc<AppState>,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    let Some(raw_post_id) = p_str(params, &["post_id", "at_uri"]) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: post_id is required",
        );
    };
    let post_id = resolve_entity_id_from_at_uri(state, raw_post_id);
    let Some(body) = p_str(params, &["body", "text"]) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: body (or text) is required",
        );
    };
    let parent_comment_id =
        p_str(params, &["parent_comment_id"]).map(|s| resolve_entity_id_from_at_uri(state, s));
    let is_mod_distinguished = p_bool(params, &["is_mod_distinguished"]).unwrap_or(false);

    let req = CreateCommentRequest {
        parent_comment_id: parent_comment_id.clone(),
        body: body.to_string(),
        media: Vec::new(),
        is_mod_distinguished,
    };

    let res = state.db.pool().with_transaction(|tx| {
        let tx_now_ms = Utc::now().timestamp_millis().max(now_ms);
        let post = ops::get_post_conn(tx, &post_id, Some(&bot_actor.actor_id))?
            .ok_or_else(|| TelegramError::NotFound(format!("Post '{post_id}' not found")))?;
        if !is_post_publicly_interactable(&post) {
            return Err(TelegramError::NotFound(format!(
                "Post '{post_id}' not found"
            )));
        }
        check_bot_comment_loop_guard_tx(
            tx,
            bot_actor,
            &post_id,
            parent_comment_id.as_deref(),
            false,
        )?;
        let reply_target_actor_id = if let Some(pid) = parent_comment_id.as_deref() {
            tx.query_row(
                "SELECT author_actor_id FROM community_comments WHERE comment_id = ?1",
                params![pid],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| TelegramError::Database(e.to_string()))?
        } else {
            Some(post.author_actor_id.clone())
        };
        let created = ops::create_comment_tx(tx, &bot_actor.actor_id, &post_id, &req, tx_now_ms)?;
        Ok((post, created, reply_target_actor_id, tx_now_ms))
    });

    match res {
        Ok((post, created, reply_target_actor_id, tx_now_ms)) => {
            let _ = sync_comment_to_pds(state, bot_actor, &post, &created.comment).await;
            broadcast_community_event(
                state,
                "comment_created",
                post.community_id.clone(),
                Some(post.post_id.clone()),
                Some(created.comment.comment_id.clone()),
                Some(bot_actor.actor_id.clone()),
                &json!({
                    "comment_id": created.comment.comment_id,
                    "post_id": post.post_id,
                    "author_actor_id": bot_actor.actor_id,
                    "via": "bot_api",
                }),
            );
            dispatch_comment_bot_effects(
                state,
                &post,
                &created.comment,
                bot_actor,
                reply_target_actor_id.as_deref(),
                tx_now_ms,
            );
            let mut val = serde_json::to_value(&created).unwrap_or_default();
            enrich_create_comment_response_value(&state.db, &mut val);
            bot_ok(val)
        }
        Err(e) => bot_map_err(e),
    }
}

fn resolve_target_post_or_comment<'a>(
    params: &'a Map<String, Value>,
) -> Result<(bool, &'a str), String> {
    if let Some(cid) = p_str(params, &["comment_id"]) {
        return Ok((true, cid));
    }
    if let Some(pid) = p_str(params, &["post_id"]) {
        return Ok((false, pid));
    }
    if let Some(tid) = p_str(params, &["target_id"]) {
        let is_comment = p_str(params, &["target_kind", "target_type"])
            .is_some_and(|k| k.trim().eq_ignore_ascii_case("comment"));
        return Ok((is_comment, tid));
    }
    Err("Bad Request: post_id, comment_id, or target_id is required".to_string())
}

fn handle_vote(
    state: &Arc<AppState>,
    actor_id: &str,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    let Some(dir) = p_i64(params, &["direction"]).filter(|&d| (-1..=1).contains(&d)) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: direction (-1, 0, or 1) is required",
        );
    };
    let (is_comment, target_id) = match resolve_target_post_or_comment(params) {
        Ok(v) => v,
        Err(msg) => return bot_err(StatusCode::BAD_REQUEST, 400, &msg),
    };

    let res = state.db.pool().with_transaction(|tx| {
        if is_comment {
            let _ = ensure_comment_publicly_interactable_conn(tx, target_id)?;
            ops::vote_comment_tx(tx, actor_id, target_id, dir as i8, now_ms)
        } else {
            let _ = ensure_post_publicly_interactable_conn(tx, target_id)?;
            ops::vote_post_tx(tx, actor_id, target_id, dir as i8, now_ms)
        }
    });
    match res {
        Ok(resp) => {
            if !is_comment {
                if let Ok(Some(refreshed)) = state
                    .db
                    .pool()
                    .with_reader(|conn| ops::get_post_conn(conn, target_id, None))
                {
                    sync_post_in_search(state, &refreshed);
                }
            }
            broadcast_community_event(
                state,
                "vote_updated",
                None,
                (!is_comment).then(|| target_id.to_string()),
                is_comment.then(|| target_id.to_string()),
                Some(actor_id.to_string()),
                &json!({ "target_id": resp.target_id, "score": resp.score }),
            );
            bot_ok(serde_json::to_value(resp).unwrap_or_default())
        }
        Err(e) => bot_map_err(e),
    }
}

async fn handle_like(
    state: &Arc<AppState>,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    let (is_comment, raw_target_id) = match resolve_target_post_or_comment(params) {
        Ok(v) => v,
        Err(msg) => return bot_err(StatusCode::BAD_REQUEST, 400, &msg),
    };
    let target_id = resolve_entity_id_from_at_uri(state, raw_target_id);
    let actor_id = &bot_actor.actor_id;
    let res = state.db.pool().with_transaction(|tx| {
        if is_comment {
            let _ = ensure_comment_publicly_interactable_conn(tx, &target_id)?;
            ops::toggle_like_comment_tx(tx, actor_id, &target_id, now_ms)
        } else {
            let _ = ensure_post_publicly_interactable_conn(tx, &target_id)?;
            ops::toggle_like_post_tx(tx, actor_id, &target_id, now_ms)
        }
    });
    match res {
        Ok(resp) => {
            let tkind = if is_comment { "comment" } else { "post" };
            sync_like_to_pds(state, bot_actor, tkind, &target_id, resp.active).await;
            broadcast_community_event(
                state,
                "like_updated",
                None,
                (!is_comment).then(|| target_id.clone()),
                is_comment.then(|| target_id.clone()),
                Some(actor_id.clone()),
                &json!({ "target_id": resp.target_id, "active": resp.active, "count": resp.count }),
            );
            bot_ok(serde_json::to_value(resp).unwrap_or_default())
        }
        Err(e) => bot_map_err(e),
    }
}

async fn handle_repost(
    state: &Arc<AppState>,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    let Some(raw_post_id) = p_str(params, &["post_id", "at_uri"]) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: post_id is required",
        );
    };
    let post_id = resolve_entity_id_from_at_uri(state, raw_post_id);
    let actor_id = &bot_actor.actor_id;
    match state.db.pool().with_transaction(|tx| {
        let _ = ensure_post_publicly_interactable_conn(tx, &post_id)?;
        ops::toggle_repost_tx(tx, actor_id, &post_id, now_ms)
    }) {
        Ok(resp) => {
            sync_repost_to_pds(state, bot_actor, &post_id, resp.reposted).await;
            broadcast_community_event(
                state,
                "post_reposted",
                None,
                Some(post_id),
                None,
                Some(actor_id.clone()),
                &json!({ "post_id": resp.post_id, "reposted": resp.reposted, "reposts_count": resp.reposts_count }),
            );
            bot_ok(serde_json::to_value(resp).unwrap_or_default())
        }
        Err(e) => bot_map_err(e),
    }
}

fn handle_search(state: &Arc<AppState>, actor_id: &str, params: &Map<String, Value>) -> Response {
    let query = p_str(params, &["query", "q"]).unwrap_or("").to_string();
    let req = CommunitySearchRequestDto {
        query,
        tab: p_str(params, &["tab"])
            .map(parse_search_tab)
            .unwrap_or_default(),
        sort: p_str(params, &["sort"])
            .map(parse_search_sort)
            .unwrap_or_default(),
        community_slug: p_str(params, &["community_slug", "community"]).map(str::to_string),
        author_handle: p_str(params, &["author_handle", "author"]).map(str::to_string),
        flair: p_str(params, &["flair"]).map(str::to_string),
        actor_kind: p_str(params, &["actor_kind"]).and_then(ActorKind::parse),
        has_media: p_bool(params, &["has_media"]),
        has_poll: p_bool(params, &["has_poll"]),
        limit: p_i64(params, &["limit"]).unwrap_or(25).clamp(1, 50) as usize,
        offset: p_i64(params, &["offset"]).unwrap_or(0).max(0) as usize,
    };
    match execute_community_search(
        &state.db,
        Some(&state.community_search_indexer),
        Some(actor_id),
        &req,
    ) {
        Ok(resp) => {
            let mut val = serde_json::to_value(resp).unwrap_or_default();
            enrich_search_response_value(&state.db, &mut val);
            bot_ok(val)
        }
        Err(e) => bot_map_err(e),
    }
}

fn handle_get_mentions(
    state: &Arc<AppState>,
    actor_id: &str,
    params: &Map<String, Value>,
) -> Response {
    let limit = p_i64(params, &["limit"]).unwrap_or(50).clamp(1, 200);
    let unread_only = p_bool(params, &["unread_only"]).unwrap_or(false);
    let include_replies = p_bool(params, &["include_replies"]).unwrap_or(true);

    let list_sql: &'static str = match (include_replies, unread_only) {
        (true, false) => {
            "SELECT n.notif_id, n.recipient_actor_id, n.actor_id, a.handle, a.display_name,
                    a.actor_kind, n.kind, n.target_post_id, n.target_comment_id,
                    n.preview_text, n.is_read, n.created_at_ms
             FROM community_notifications n
             JOIN community_actors a ON a.actor_id = n.actor_id
             WHERE n.recipient_actor_id = ?1
               AND n.kind IN ('mention', 'bot_summon', 'reply', 'bot_reply')
             ORDER BY n.created_at_ms DESC, n.rowid DESC
             LIMIT ?2"
        }
        (true, true) => {
            "SELECT n.notif_id, n.recipient_actor_id, n.actor_id, a.handle, a.display_name,
                    a.actor_kind, n.kind, n.target_post_id, n.target_comment_id,
                    n.preview_text, n.is_read, n.created_at_ms
             FROM community_notifications n
             JOIN community_actors a ON a.actor_id = n.actor_id
             WHERE n.recipient_actor_id = ?1
               AND n.kind IN ('mention', 'bot_summon', 'reply', 'bot_reply')
               AND n.is_read = 0
             ORDER BY n.created_at_ms DESC, n.rowid DESC
             LIMIT ?2"
        }
        (false, false) => {
            "SELECT n.notif_id, n.recipient_actor_id, n.actor_id, a.handle, a.display_name,
                    a.actor_kind, n.kind, n.target_post_id, n.target_comment_id,
                    n.preview_text, n.is_read, n.created_at_ms
             FROM community_notifications n
             JOIN community_actors a ON a.actor_id = n.actor_id
             WHERE n.recipient_actor_id = ?1
               AND n.kind IN ('mention', 'bot_summon')
             ORDER BY n.created_at_ms DESC, n.rowid DESC
             LIMIT ?2"
        }
        (false, true) => {
            "SELECT n.notif_id, n.recipient_actor_id, n.actor_id, a.handle, a.display_name,
                    a.actor_kind, n.kind, n.target_post_id, n.target_comment_id,
                    n.preview_text, n.is_read, n.created_at_ms
             FROM community_notifications n
             JOIN community_actors a ON a.actor_id = n.actor_id
             WHERE n.recipient_actor_id = ?1
               AND n.kind IN ('mention', 'bot_summon')
               AND n.is_read = 0
             ORDER BY n.created_at_ms DESC, n.rowid DESC
             LIMIT ?2"
        }
    };
    let count_sql: &'static str = if include_replies {
        "SELECT COUNT(*) FROM community_notifications
         WHERE recipient_actor_id = ?1 AND is_read = 0
           AND kind IN ('mention', 'bot_summon', 'reply', 'bot_reply')"
    } else {
        "SELECT COUNT(*) FROM community_notifications
         WHERE recipient_actor_id = ?1 AND is_read = 0
           AND kind IN ('mention', 'bot_summon')"
    };

    match state.db.pool().with_reader(|conn| {
        let unread_count: i64 = conn
            .query_row(count_sql, params![actor_id], |r| r.get(0))
            .map_err(|e| TelegramError::Database(e.to_string()))?;
        let mut stmt = conn
            .prepare(list_sql)
            .map_err(|e| TelegramError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(params![actor_id, limit], |r| {
                let ak: String = r.get(5)?;
                let nk: String = r.get(6)?;
                Ok(CommunityNotificationDto {
                    notif_id: r.get(0)?,
                    recipient_actor_id: r.get(1)?,
                    actor_id: r.get(2)?,
                    actor_handle: r.get(3)?,
                    actor_display_name: r.get(4)?,
                    actor_kind: ActorKind::parse(&ak).unwrap_or(ActorKind::Human),
                    kind: CommunityNotificationKind::parse(&nk)
                        .unwrap_or(CommunityNotificationKind::System),
                    target_post_id: r.get(7)?,
                    target_comment_id: r.get(8)?,
                    preview_text: r.get(9)?,
                    is_read: r.get::<_, i64>(10)? != 0,
                    created_at_ms: r.get(11)?,
                })
            })
            .map_err(|e| TelegramError::Database(e.to_string()))?;
        let mut notifications = Vec::new();
        for r in rows {
            notifications.push(r.map_err(|e| TelegramError::Database(e.to_string()))?);
        }
        Ok(NotificationsListResponse {
            notifications,
            unread_count: unread_count.max(0) as u64,
        })
    }) {
        Ok(out) => bot_ok(serde_json::to_value(out).unwrap_or_default()),
        Err(e) => bot_map_err(e),
    }
}

async fn handle_mod_action(
    state: &Arc<AppState>,
    bot_actor: &gpui_telegram_proto::community_contracts::CommunityActorDto,
    params: &Map<String, Value>,
    now_ms: i64,
) -> Response {
    let Some(action) = p_str(params, &["action"]).and_then(ModActionKind::parse) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: valid moderation 'action' is required",
        );
    };
    let Some(target_kind_raw) = p_str(params, &["target_kind"]) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: target_kind is required",
        );
    };
    let Some(raw_target_id) = p_str(params, &["target_id", "at_uri", "actor_did"]) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: target_id is required",
        );
    };
    let target_kind = target_kind_raw.trim().to_ascii_lowercase();
    let resolved_target_id = resolve_entity_id_from_at_uri(state, raw_target_id);
    let reason = p_str(params, &["reason"]).map(str::to_string);

    let explicit_slug = p_str(params, &["community_slug", "slug", "community"]).map(str::to_string);
    let resolved_slug = match explicit_slug {
        Some(s) => Some(s),
        None if target_kind == "post" => state
            .db
            .pool()
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT c.slug FROM community_posts p
                     JOIN communities c ON c.community_id = p.community_id
                     WHERE p.post_id = ?1",
                    params![&resolved_target_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(|e| TelegramError::Database(e.to_string()))
            })
            .ok()
            .flatten(),
        None => None,
    };

    let Some(slug) = resolved_slug else {
        // Global Bluesky/ATProto moderation requires active Ozone moderator/admin RBAC
        let is_ozone_mod = state
            .db
            .get_atproto_actor_link_by_actor_id(&bot_actor.actor_id)
            .ok()
            .flatten()
            .and_then(|l| Did::parse(&l.did).ok())
            .and_then(|did| check_ozone_moderator_for_did(state, &did))
            .is_some();
        if !is_ozone_mod {
            return bot_err(
                StatusCode::FORBIDDEN,
                403,
                "Forbidden: bot does not hold Ozone moderator privileges for global moderation",
            );
        }
        if target_kind == "post" {
            match action {
                ModActionKind::Remove => {
                    let _ = state.db.pool().with_transaction(|tx| {
                        tx.execute(
                            "UPDATE community_posts SET is_removed = 1, removed_reason = ?2, updated_at_ms = ?3 WHERE post_id = ?1",
                            params![&resolved_target_id, reason.as_deref(), now_ms],
                        ).map_err(|e| TelegramError::Database(e.to_string()))?;
                        Ok(())
                    });
                    delete_post_in_search(state, &resolved_target_id);
                }
                ModActionKind::Approve => {
                    let _ = state.db.pool().with_transaction(|tx| {
                        tx.execute(
                            "UPDATE community_posts SET is_removed = 0, updated_at_ms = ?2 WHERE post_id = ?1",
                            params![&resolved_target_id, now_ms],
                        ).map_err(|e| TelegramError::Database(e.to_string()))?;
                        Ok(())
                    });
                }
                _ => {}
            }
        }
        sync_mod_action_to_ozone(
            state,
            bot_actor,
            action,
            &target_kind,
            &resolved_target_id,
            reason.as_deref(),
        )
        .await;
        return bot_ok(json!({
            "action": action.as_str(),
            "target_kind": target_kind,
            "target_id": resolved_target_id,
            "moderator_actor_id": bot_actor.actor_id,
            "scope": "ozone_global",
        }));
    };

    let req = ModActionRequest {
        action,
        target_kind: target_kind.clone(),
        target_id: resolved_target_id,
        reason,
        flair: p_str(params, &["flair"]).map(str::to_string),
        queue_item_id: p_str(params, &["queue_item_id"]).map(str::to_string),
    };

    match state.db.pool().with_transaction(|tx| {
        if target_kind == "post" {
            ensure_post_mod_target_allowed_conn(tx, &req.target_id)?;
        }
        ops::apply_mod_action_tx(tx, &slug, &bot_actor.actor_id, &req, now_ms)
    }) {
        Ok(entry) => {
            if target_kind == "post" {
                match req.action {
                    ModActionKind::Remove => delete_post_in_search(state, &req.target_id),
                    ModActionKind::Approve | ModActionKind::SetPostFlair => {
                        if let Ok(Some(post)) = state
                            .db
                            .pool()
                            .with_reader(|conn| ops::get_post_conn(conn, &req.target_id, None))
                        {
                            sync_post_in_search(state, &post);
                        }
                    }
                    _ => {}
                }
            }
            sync_mod_action_to_ozone(
                state,
                bot_actor,
                req.action,
                &target_kind,
                &req.target_id,
                req.reason.as_deref(),
            )
            .await;
            broadcast_community_event(
                state,
                "mod_action",
                Some(entry.community_id.clone()),
                (target_kind == "post").then(|| req.target_id.clone()),
                (target_kind == "comment").then(|| req.target_id.clone()),
                Some(bot_actor.actor_id.clone()),
                &json!({
                    "log_id": entry.log_id,
                    "action": entry.action.as_str(),
                    "target_kind": entry.target_kind,
                    "target_id": entry.target_id,
                }),
            );
            bot_ok(serde_json::to_value(entry).unwrap_or_default())
        }
        Err(e) => bot_map_err(e),
    }
}
