//! Canonical HTTP routes for Fabushi Social Moments ("动态" / `/api/v1/fabushi/moments/*`).
//!
//! All endpoints require `AuthBearer` and enforce host-verified author attribution:
//! - Human actions ALWAYS derive `author_id = "user:<caller_uid>"`, `author_kind = Human`, and
//!   display name / avatar from the authenticated server user record (never trusting spoofed input).
//! - Bot actions verify caller ownership (`owner_user_id == caller_uid` or server admin) against
//!   `bots_registry`, `FabushiBotHost`, and recorded Moment actor ownership before attributing
//!   `author_id = "bot:<bot_id>"`.
//! - All external `http(s)://` media/cover/avatar URLs are validated fail-closed via
//!   `fabushi_harness::feed::validate_and_normalize_public_url`.

use std::collections::HashSet;
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
};
use fabushi_harness::feed::validate_and_normalize_public_url;
use fabushi_harness::{
    DEFAULT_COVER_PRESET, FeedAuthorKind, FeedPost, FeedPostOrigin, MAX_MOMENT_BODY_CHARS,
    MAX_MOMENT_COMMENT_CHARS, MAX_MOMENT_MEDIA_ITEMS, MAX_MOMENT_TAGS, MAX_MOMENT_TITLE_CHARS,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::fabushi_moments_contracts::{
    FabushiMomentAddCommentRequest, FabushiMomentAddCommentResponse, FabushiMomentAuthorKindDto,
    FabushiMomentDeleteResponse, FabushiMomentMediaDto, FabushiMomentOriginDto,
    FabushiMomentProfileDto, FabushiMomentProfileResponse, FabushiMomentProfileUpdateRequest,
    FabushiMomentPublishRequest, FabushiMomentPublishResponse, FabushiMomentToggleLikeRequest,
    FabushiMomentToggleLikeResponse, FabushiMomentsListResponse,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::ServerDatabase;
use crate::db::miniapp_store::BOTFATHER_USER_ID;
use crate::db::moments_store::{
    DEFAULT_SERVER_MOMENTS_LIMIT, MAX_SERVER_MOMENTS_LIMIT, OFFICIAL_DEFAULT_BOT_ACTOR_ID,
    OFFICIAL_DEFAULT_BOT_USER_ID, ServerMomentActor, ServerMomentCommentInput,
    ServerMomentListQuery, ServerMomentPostInput, ServerMomentProfileUpsert,
    extract_server_media_id, parse_scoped_default_bot_owner, scoped_default_bot_actor_id,
};
use crate::routes::hermes::caller_is_admin;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

const MAX_MOMENTS_BODY_BYTES: usize = 512 * 1024;
const MAX_PROFILE_BIO_CHARS: usize = 300;
const MAX_PROFILE_NAME_CHARS: usize = 120;
const MAX_TAG_CHARS: usize = 40;
const MAX_MEDIA_CAPTION_CHARS: usize = 240;

#[derive(Debug, Default, Deserialize)]
pub struct MomentsListQuery {
    pub author_id: Option<String>,
    pub author_bot_id: Option<i64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct MomentPublishQuery {
    pub id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct MomentProfileQuery {
    pub actor_id: Option<String>,
}

/// Builds the Axum router mounting all canonical `/api/v1/fabushi/moments/*` routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/fabushi/moments",
            get(moments_list).post(moments_publish),
        )
        .route(
            "/api/v1/fabushi/moments/profile",
            get(moments_profile_get).put(moments_profile_put),
        )
        .route("/api/v1/fabushi/moments/{id}", delete(moments_delete))
        .route(
            "/api/v1/fabushi/moments/{id}/like",
            post(moments_toggle_like),
        )
        .route(
            "/api/v1/fabushi/moments/{id}/comments",
            post(moments_add_comment),
        )
        .route(
            "/api/v1/fabushi/moments/{id}/comments/{comment_id}",
            delete(moments_delete_comment),
        )
        .layer(DefaultBodyLimit::max(MAX_MOMENTS_BODY_BYTES))
}

/// Persists a `fabushi_harness::FeedPost` published by a server-side `HermesEngine` directly into
/// V62 `fabushi_moments_posts` (idempotent on `post.id`).
pub fn persist_harness_feed_post_to_server_moments(
    db: &ServerDatabase,
    fallback_owner_user_id: Option<i64>,
    post: &FeedPost,
) {
    let body = post.body.trim();
    if body.is_empty() {
        return;
    }

    let author_kind = match post.author_kind {
        FeedAuthorKind::Human => FabushiMomentAuthorKindDto::Human,
        FeedAuthorKind::Bot => FabushiMomentAuthorKindDto::Bot,
        FeedAuthorKind::SystemEditorial => FabushiMomentAuthorKindDto::SystemEditorial,
    };
    let source_origin = match post.moment_origin {
        FeedPostOrigin::Manual => FabushiMomentOriginDto::Manual,
        FeedPostOrigin::BotAutonomous => FabushiMomentOriginDto::BotAutonomous,
        FeedPostOrigin::BotUserRequested => FabushiMomentOriginDto::BotUserRequested,
        FeedPostOrigin::EditorialCurated => FabushiMomentOriginDto::EditorialCurated,
    };

    let owner_user_id = if let Some(bot_id) = post.author_bot_id {
        db.get_bot_by_user_id(bot_id)
            .ok()
            .flatten()
            .map(|b| b.owner_user_id)
            .filter(|&uid| uid > 0)
            .or(fallback_owner_user_id)
            .unwrap_or(0)
    } else if let Some(uid) = post
        .author_id
        .as_deref()
        .and_then(|aid| aid.strip_prefix("user:"))
        .and_then(|s| s.parse::<i64>().ok())
    {
        uid
    } else {
        fallback_owner_user_id.unwrap_or(0)
    };

    let author_id = post
        .author_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match (post.author_bot_id, owner_user_id) {
            (Some(bid), _) => format!("bot:{bid}"),
            (None, uid) if uid > 0 => format!("user:{uid}"),
            _ => "system:fabushi".to_string(),
        });

    let author_name = {
        let trimmed = post.author_name.trim();
        if trimmed.is_empty() {
            "Fabushi".to_string()
        } else {
            trimmed.to_string()
        }
    };

    let media: Vec<FabushiMomentMediaDto> = post
        .media
        .iter()
        .take(MAX_MOMENT_MEDIA_ITEMS)
        .filter_map(|m| {
            let url = sanitize_server_media_ref(m.url.as_deref(), "media.url").ok()?;
            let local_path = sanitize_local_media_path(m.local_path.as_deref()).ok()?;
            if url.is_none() && local_path.is_none() {
                return None;
            }
            Some(FabushiMomentMediaDto {
                id: if m.id.trim().is_empty() {
                    format!("fmedia_{}", Uuid::new_v4().simple())
                } else {
                    m.id.trim().to_string()
                },
                url,
                local_path,
                caption: m
                    .caption
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(MAX_MEDIA_CAPTION_CHARS).collect()),
                width: m.width,
                height: m.height,
                mime_type: m
                    .mime_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            })
        })
        .collect();

    let input = ServerMomentPostInput {
        id: Some(post.id.clone()),
        owner_user_id,
        author_id,
        author_kind,
        author_name,
        author_bot_id: post.author_bot_id,
        author_avatar_shape: post.author_avatar_shape.clone(),
        author_avatar_color: post.author_avatar_color.clone(),
        author_avatar_url: sanitize_server_media_ref(
            post.author_avatar_url.as_deref(),
            "author_avatar_url",
        )
        .ok()
        .flatten(),
        title: post
            .title
            .trim()
            .chars()
            .take(MAX_MOMENT_TITLE_CHARS)
            .collect(),
        body: body.chars().take(MAX_MOMENT_BODY_CHARS).collect(),
        media,
        tags: sanitize_tags(&post.tags),
        source_origin,
        created_at_ms: Some(post.created_at_ms),
    };

    if let Err(err) = db.upsert_moment_post(&input) {
        tracing::warn!(
            post_id = %post.id,
            phase = "server_moment_callback",
            error_code = "moment_persist_failed",
            error = %err,
            "Failed persisting server-side Hermes Moment into V62 moments store"
        );
    }
}

/// `GET /api/v1/fabushi/moments`
async fn moments_list(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<MomentsListQuery>,
) -> Response {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_SERVER_MOMENTS_LIMIT)
        .clamp(1, MAX_SERVER_MOMENTS_LIMIT);
    let filter = ServerMomentListQuery {
        viewer_user_id: auth.user_id.0 as i64,
        author_id: query
            .author_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        author_bot_id: query.author_bot_id,
        limit,
    };
    match state.db.list_moments(&filter) {
        Ok(resp) => Json::<FabushiMomentsListResponse>(resp).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/moments`
async fn moments_publish(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<MomentPublishQuery>,
    headers: HeaderMap,
    Json(req): Json<FabushiMomentPublishRequest>,
) -> Response {
    let body = req.body.trim();
    if body.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_body",
            "Moment body cannot be empty",
        );
    }
    if body.chars().count() > MAX_MOMENT_BODY_CHARS {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "body_too_long",
            &format!("Moment body exceeds maximum length of {MAX_MOMENT_BODY_CHARS} characters"),
        );
    }

    let media = match sanitize_media_list(req.media) {
        Ok(items) => items,
        Err(resp) => return resp,
    };
    for item in &media {
        if let Err(resp) =
            ensure_caller_can_reference_media(&state, auth.user_id, item.url.as_deref(), "media.url")
        {
            return resp;
        }
    }

    let actor = match resolve_verified_actor(
        &state,
        auth.user_id,
        req.author_kind,
        req.author_bot_id,
        req.author_name.as_deref(),
        req.author_avatar_shape.as_deref(),
        req.author_avatar_color.as_deref(),
        req.author_avatar_url.as_deref(),
    ) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };

    let source_origin = match actor.actor_kind {
        FabushiMomentAuthorKindDto::Human => FabushiMomentOriginDto::Manual,
        FabushiMomentAuthorKindDto::Bot => match req.source_origin {
            FabushiMomentOriginDto::BotAutonomous => FabushiMomentOriginDto::BotAutonomous,
            FabushiMomentOriginDto::Manual => FabushiMomentOriginDto::Manual,
            FabushiMomentOriginDto::BotUserRequested
            | FabushiMomentOriginDto::EditorialCurated => FabushiMomentOriginDto::BotUserRequested,
        },
        FabushiMomentAuthorKindDto::SystemEditorial => FabushiMomentOriginDto::EditorialCurated,
    };

    let explicit_id = query
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-moment-id")
                .or_else(|| headers.get("idempotency-key"))
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(|s| s.chars().take(128).collect::<String>());

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .chars()
        .take(MAX_MOMENT_TITLE_CHARS)
        .collect::<String>();

    let input = ServerMomentPostInput {
        id: explicit_id,
        owner_user_id: actor.owner_user_id,
        author_id: actor.actor_id,
        author_kind: actor.actor_kind,
        author_name: actor.display_name,
        author_bot_id: actor.bot_id,
        author_avatar_shape: actor.avatar_shape,
        author_avatar_color: actor.avatar_color,
        author_avatar_url: actor.avatar_url,
        title,
        body: body.to_string(),
        media,
        tags: sanitize_tags(&req.tags),
        source_origin,
        created_at_ms: None,
    };

    match state.db.upsert_moment_post(&input) {
        Ok(post) => Json(FabushiMomentPublishResponse { post }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `DELETE /api/v1/fabushi/moments/{id}`
async fn moments_delete(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(post_id): Path<String>,
) -> Response {
    let pid = post_id.trim().to_string();
    if pid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_post_id",
            "Moment id cannot be empty",
        );
    }
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .delete_moment_post(&pid, auth.user_id.0 as i64, is_admin)
    {
        Ok(deleted) => Json(FabushiMomentDeleteResponse { id: pid, deleted }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/moments/{id}/like`
async fn moments_toggle_like(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(post_id): Path<String>,
    body: Bytes,
) -> Response {
    let pid = post_id.trim().to_string();
    if pid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_post_id",
            "Moment id cannot be empty",
        );
    }
    let req: FabushiMomentToggleLikeRequest = if body.is_empty() {
        FabushiMomentToggleLikeRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Invalid like payload: {err}"),
                );
            }
        }
    };

    let actor = match resolve_verified_actor(
        &state,
        auth.user_id,
        req.actor_kind,
        req.actor_bot_id,
        req.actor_name.as_deref(),
        req.actor_avatar_shape.as_deref(),
        req.actor_avatar_color.as_deref(),
        req.actor_avatar_url.as_deref(),
    ) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };

    match state.db.toggle_moment_like(&pid, &actor) {
        Ok((liked, likes)) => Json(FabushiMomentToggleLikeResponse {
            post_id: pid,
            liked,
            likes,
        })
        .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/moments/{id}/comments`
async fn moments_add_comment(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(post_id): Path<String>,
    Json(req): Json<FabushiMomentAddCommentRequest>,
) -> Response {
    let pid = post_id.trim().to_string();
    if pid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_post_id",
            "Moment id cannot be empty",
        );
    }
    let body = req.body.trim();
    if body.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_comment",
            "Comment body cannot be empty",
        );
    }
    if body.chars().count() > MAX_MOMENT_COMMENT_CHARS {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "comment_too_long",
            &format!(
                "Comment body exceeds maximum length of {MAX_MOMENT_COMMENT_CHARS} characters"
            ),
        );
    }

    let actor = match resolve_verified_actor(
        &state,
        auth.user_id,
        req.author_kind,
        req.author_bot_id,
        req.author_name.as_deref(),
        req.author_avatar_shape.as_deref(),
        req.author_avatar_color.as_deref(),
        req.author_avatar_url.as_deref(),
    ) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };

    let input = ServerMomentCommentInput {
        post_id: pid,
        author: actor,
        body: body.to_string(),
        reply_to_comment_id: req
            .reply_to_comment_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        reply_to_author_name: req
            .reply_to_author_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_PROFILE_NAME_CHARS).collect()),
    };

    match state.db.add_moment_comment(&input) {
        Ok(comment) => Json(FabushiMomentAddCommentResponse { comment }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `DELETE /api/v1/fabushi/moments/{id}/comments/{comment_id}`
async fn moments_delete_comment(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path((post_id, comment_id)): Path<(String, String)>,
) -> Response {
    let pid = post_id.trim();
    let cid = comment_id.trim().to_string();
    if pid.is_empty() || cid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            "Both post_id and comment_id are required",
        );
    }
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .delete_moment_comment(pid, &cid, auth.user_id.0 as i64, is_admin)
    {
        Ok(deleted) => Json(FabushiMomentDeleteResponse { id: cid, deleted }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `GET /api/v1/fabushi/moments/profile`
async fn moments_profile_get(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<MomentProfileQuery>,
) -> Response {
    let target_actor_id = query
        .actor_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("user:{}", auth.user_id.0));

    match state
        .db
        .get_moment_profile_for_viewer(&target_actor_id, auth.user_id.0 as i64)
    {
        Ok(Some(profile)) => return Json(FabushiMomentProfileResponse { profile }).into_response(),
        Ok(None) => {}
        Err(err) => return map_telegram_err(err),
    }

    let synthesized = synthesize_default_profile(&state, &target_actor_id);
    match synthesized {
        Some(profile) => Json(FabushiMomentProfileResponse { profile }).into_response(),
        None => err_resp(
            StatusCode::NOT_FOUND,
            "profile_not_found",
            "Moment profile not found for requested actor_id",
        ),
    }
}

/// `PUT /api/v1/fabushi/moments/profile`
async fn moments_profile_put(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Json(req): Json<FabushiMomentProfileUpdateRequest>,
) -> Response {
    let is_bot_target =
        req.bot_id.is_some() || req.actor_kind == FabushiMomentAuthorKindDto::Bot;
    let verified_actor = if is_bot_target {
        match resolve_verified_actor(
            &state,
            auth.user_id,
            FabushiMomentAuthorKindDto::Bot,
            req.bot_id,
            req.display_name.as_deref(),
            req.avatar_shape.as_deref(),
            req.avatar_color.as_deref(),
            req.avatar_url.as_deref(),
        ) {
            Ok(actor) => actor,
            Err(resp) => return resp,
        }
    } else {
        match resolve_verified_actor(
            &state,
            auth.user_id,
            FabushiMomentAuthorKindDto::Human,
            None,
            None,
            None,
            None,
            None,
        ) {
            Ok(actor) => actor,
            Err(resp) => return resp,
        }
    };

    let is_official_default_bot = verified_actor.bot_id == Some(OFFICIAL_DEFAULT_BOT_USER_ID);
    let storage_actor_id = if is_official_default_bot {
        scoped_default_bot_actor_id(verified_actor.owner_user_id)
    } else {
        verified_actor.actor_id.clone()
    };

    let existing = match state.db.get_moment_profile(&storage_actor_id) {
        Ok(Some(prof)) => Some(prof),
        Ok(None) if is_official_default_bot => {
            match state.db.get_moment_profile(OFFICIAL_DEFAULT_BOT_ACTOR_ID) {
                Ok(opt) => opt,
                Err(err) => return map_telegram_err(err),
            }
        }
        Ok(None) => None,
        Err(err) => return map_telegram_err(err),
    };

    let display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_PROFILE_NAME_CHARS).collect::<String>())
        .or_else(|| existing.as_ref().map(|p| p.display_name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| verified_actor.display_name.clone());

    let bio = match req.bio.as_deref() {
        Some(raw) => raw.trim().chars().take(MAX_PROFILE_BIO_CHARS).collect(),
        None => existing
            .as_ref()
            .map(|p| p.bio.clone())
            .unwrap_or_default(),
    };

    let cover_image_url = match req.cover_image_url.as_deref() {
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => match sanitize_server_media_ref(Some(raw), "cover_image_url") {
            Ok(url) => {
                if let Err(resp) = ensure_caller_can_reference_media(
                    &state,
                    auth.user_id,
                    url.as_deref(),
                    "cover_image_url",
                ) {
                    return resp;
                }
                url
            }
            Err(resp) => return resp,
        },
        None => existing.as_ref().and_then(|p| p.cover_image_url.clone()),
    };

    let cover_preset = req
        .cover_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>())
        .or_else(|| existing.as_ref().map(|p| p.cover_preset.clone()))
        .unwrap_or_else(|| DEFAULT_COVER_PRESET.to_string());

    let avatar_shape = match req.avatar_shape.as_deref() {
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => Some(raw.trim().chars().take(64).collect()),
        None => existing
            .as_ref()
            .and_then(|p| p.avatar_shape.clone())
            .or(verified_actor.avatar_shape),
    };

    let avatar_color = match req.avatar_color.as_deref() {
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => Some(raw.trim().chars().take(64).collect()),
        None => existing
            .as_ref()
            .and_then(|p| p.avatar_color.clone())
            .or(verified_actor.avatar_color),
    };

    let avatar_url = match req.avatar_url.as_deref() {
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => match sanitize_server_media_ref(Some(raw), "avatar_url") {
            Ok(url) => {
                if let Err(resp) = ensure_caller_can_reference_media(
                    &state,
                    auth.user_id,
                    url.as_deref(),
                    "avatar_url",
                ) {
                    return resp;
                }
                url
            }
            Err(resp) => return resp,
        },
        None => existing
            .as_ref()
            .and_then(|p| p.avatar_url.clone())
            .or(verified_actor.avatar_url),
    };

    let upsert = ServerMomentProfileUpsert {
        owner_user_id: verified_actor.owner_user_id,
        actor_id: storage_actor_id,
        actor_kind: verified_actor.actor_kind,
        display_name,
        bio,
        cover_image_url,
        cover_preset,
        avatar_shape,
        avatar_color,
        avatar_url,
        bot_id: verified_actor.bot_id,
    };

    let is_admin = caller_is_admin(&state, auth.user_id);
    match state.db.upsert_moment_profile(&upsert, is_admin) {
        Ok(mut profile) => {
            if is_official_default_bot {
                profile.actor_id = OFFICIAL_DEFAULT_BOT_ACTOR_ID.to_string();
            }
            Json(FabushiMomentProfileResponse { profile }).into_response()
        }
        Err(err) => map_telegram_err(err),
    }
}

/// Resolves and verifies the acting Human or Bot identity strictly from authenticated state.
#[allow(clippy::too_many_arguments)]
fn resolve_verified_actor(
    state: &AppState,
    caller_uid: UserId,
    requested_kind: FabushiMomentAuthorKindDto,
    requested_bot_id: Option<i64>,
    fallback_name: Option<&str>,
    fallback_shape: Option<&str>,
    fallback_color: Option<&str>,
    fallback_avatar_url: Option<&str>,
) -> Result<ServerMomentActor, Response> {
    let caller_i64 = caller_uid.0 as i64;
    let is_admin = caller_is_admin(state, caller_uid);

    if requested_bot_id.is_some() || requested_kind == FabushiMomentAuthorKindDto::Bot {
        let Some(bot_id) = requested_bot_id.filter(|&id| id > 0) else {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_bot_id",
                "A positive bot_id is required when acting as a bot",
            ));
        };

        let is_official_default_bot = bot_id == OFFICIAL_DEFAULT_BOT_USER_ID;
        let actor_id = format!("bot:{bot_id}");
        let db_bot = state.db.get_bot_by_user_id(bot_id).map_err(map_telegram_err)?;
        let runtime_bot = state.fabushi_bots.get_by_user_id(bot_id);
        let bot_user = state
            .db
            .get_user(UserId(bot_id as u64))
            .map_err(map_telegram_err)?;

        if let Some(ref rec) = db_bot {
            if rec.owner_user_id != caller_i64 && !is_admin && !is_official_default_bot {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller does not own this bot",
                ));
            }
            let rt_prof = runtime_bot.as_ref().map(|inst| inst.profile());
            let display_name = first_non_empty(&[
                Some(rec.display_name.as_str()),
                rt_prof.as_ref().map(|p| p.name.as_str()),
                bot_user.as_ref().map(|u| u.first_name.as_str()),
                Some(rec.username.as_str()),
                fallback_name,
            ])
            .unwrap_or_else(|| {
                if is_official_default_bot {
                    "Fabushi AI".to_string()
                } else {
                    format!("Bot {bot_id}")
                }
            });
            let avatar_shape = first_non_empty(&[
                Some(rec.avatar_shape.as_str()),
                rt_prof.as_ref().map(|p| p.avatar_shape.as_str()),
                fallback_shape,
            ]);
            let avatar_color = first_non_empty(&[
                Some(rec.avatar_color.as_str()),
                rt_prof.as_ref().map(|p| p.avatar_color.as_str()),
                fallback_color,
            ]);
            let user_photo_url = bot_user
                .as_ref()
                .and_then(|u| u.profile_photo_file_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|fid| format!("/api/v1/media/{fid}"));
            let avatar_url = match user_photo_url {
                Some(url) => Some(url),
                None => {
                    let sanitized = sanitize_server_media_ref(fallback_avatar_url, "avatar_url")?;
                    ensure_caller_can_reference_media(
                        state,
                        caller_uid,
                        sanitized.as_deref(),
                        "avatar_url",
                    )?;
                    sanitized
                }
            };
            return Ok(ServerMomentActor {
                owner_user_id: caller_i64,
                actor_id,
                actor_kind: FabushiMomentAuthorKindDto::Bot,
                display_name,
                bot_id: Some(bot_id),
                avatar_shape,
                avatar_color,
                avatar_url,
            });
        }

        if let Some(ref inst) = runtime_bot {
            if inst.settings().owner_user_id != caller_i64 && !is_admin && !is_official_default_bot
            {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller does not own this bot",
                ));
            }
            let prof = inst.profile();
            let display_name = first_non_empty(&[Some(prof.name.as_str()), fallback_name])
                .unwrap_or_else(|| {
                    if is_official_default_bot {
                        "Fabushi AI".to_string()
                    } else {
                        format!("Bot {bot_id}")
                    }
                });
            let avatar_shape = first_non_empty(&[Some(prof.avatar_shape.as_str()), fallback_shape]);
            let avatar_color = first_non_empty(&[Some(prof.avatar_color.as_str()), fallback_color]);
            let avatar_url = sanitize_server_media_ref(fallback_avatar_url, "avatar_url")?;
            ensure_caller_can_reference_media(
                state,
                caller_uid,
                avatar_url.as_deref(),
                "avatar_url",
            )?;
            return Ok(ServerMomentActor {
                owner_user_id: caller_i64,
                actor_id,
                actor_kind: FabushiMomentAuthorKindDto::Bot,
                display_name,
                bot_id: Some(bot_id),
                avatar_shape,
                avatar_color,
                avatar_url,
            });
        }

        // Unregistered desktop-local bot: allow every authenticated user's personal Official
        // Default Bot (777_000) while continuing to block other official system bots, human user
        // IDs, and custom bot actor IDs already owned by another user.
        let is_restricted_system_bot = bot_id == BOTFATHER_USER_ID as i64
            || ((777_000..778_000).contains(&bot_id) && !is_official_default_bot);
        if is_restricted_system_bot && !is_admin {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Cannot impersonate an official system bot",
            ));
        }
        if bot_user.as_ref().is_some_and(|u| !u.is_bot) {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Target id belongs to a human account, not a caller-owned bot",
            ));
        }
        if !is_official_default_bot {
            if let Some(existing_owner) = state
                .db
                .get_moment_actor_owner(&actor_id)
                .map_err(map_telegram_err)?
            {
                if existing_owner != caller_i64 && !is_admin {
                    return Err(err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "This bot actor_id is owned by another user",
                    ));
                }
            }
        }

        let saved_profile = state
            .db
            .get_moment_profile_for_viewer(&actor_id, caller_i64)
            .map_err(map_telegram_err)?;
        let display_name = first_non_empty(&[
            fallback_name,
            saved_profile.as_ref().map(|p| p.display_name.as_str()),
            bot_user.as_ref().map(|u| u.first_name.as_str()),
        ])
        .map(|s| s.chars().take(MAX_PROFILE_NAME_CHARS).collect())
        .unwrap_or_else(|| {
            if is_official_default_bot {
                "Fabushi AI".to_string()
            } else {
                format!("Bot {bot_id}")
            }
        });
        let avatar_shape = first_non_empty(&[
            fallback_shape,
            saved_profile
                .as_ref()
                .and_then(|p| p.avatar_shape.as_deref()),
        ]);
        let avatar_color = first_non_empty(&[
            fallback_color,
            saved_profile
                .as_ref()
                .and_then(|p| p.avatar_color.as_deref()),
        ]);
        let user_photo_url = bot_user
            .as_ref()
            .and_then(|u| u.profile_photo_file_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| format!("/api/v1/media/{fid}"));
        let avatar_url = match sanitize_server_media_ref(fallback_avatar_url, "avatar_url")? {
            Some(url) => {
                ensure_caller_can_reference_media(state, caller_uid, Some(&url), "avatar_url")?;
                Some(url)
            }
            None => user_photo_url.or_else(|| saved_profile.and_then(|p| p.avatar_url)),
        };

        return Ok(ServerMomentActor {
            owner_user_id: caller_i64,
            actor_id,
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            display_name,
            bot_id: Some(bot_id),
            avatar_shape,
            avatar_color,
            avatar_url,
        });
    }

    // Human actor: ALWAYS derive identity strictly from authenticated user record.
    let actor_id = format!("user:{}", caller_uid.0);
    let user_rec = state.db.get_user(caller_uid).map_err(map_telegram_err)?;
    let saved_profile = state
        .db
        .get_moment_profile(&actor_id)
        .map_err(map_telegram_err)?;

    let user_display_name = user_rec.as_ref().and_then(format_user_display_name);
    let display_name = user_display_name
        .or_else(|| {
            saved_profile
                .as_ref()
                .map(|p| p.display_name.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("User {}", caller_uid.0));

    let avatar_url = user_rec
        .as_ref()
        .and_then(|u| u.profile_photo_file_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|fid| format!("/api/v1/media/{fid}"))
        .or_else(|| saved_profile.and_then(|p| p.avatar_url));

    Ok(ServerMomentActor {
        owner_user_id: caller_i64,
        actor_id,
        actor_kind: FabushiMomentAuthorKindDto::Human,
        display_name,
        bot_id: None,
        avatar_shape: None,
        avatar_color: None,
        avatar_url,
    })
}

fn ensure_caller_can_reference_media(
    state: &AppState,
    caller_uid: UserId,
    sanitized_url: Option<&str>,
    field_name: &str,
) -> Result<(), Response> {
    let Some(media_id) = sanitized_url.and_then(extract_server_media_id) else {
        return Ok(());
    };
    let allowed = state
        .db
        .user_can_access_media(caller_uid, media_id)
        .map_err(map_telegram_err)?;
    if !allowed {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            &format!("Caller cannot reference {field_name} media file"),
        ));
    }
    Ok(())
}

fn format_user_display_name(u: &crate::db::schema::UserRecord) -> Option<String> {
    let first = u.first_name.trim();
    let last = u.last_name.as_deref().map(str::trim).unwrap_or_default();
    let combined = match (first.is_empty(), last.is_empty()) {
        (false, false) => format!("{first} {last}"),
        (false, true) => first.to_string(),
        (true, false) => last.to_string(),
        (true, true) => String::new(),
    };
    if !combined.is_empty() {
        return Some(combined);
    }
    u.username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn synthesize_default_profile(
    state: &AppState,
    actor_id: &str,
) -> Option<FabushiMomentProfileDto> {
    if let Some(uid_str) = actor_id.strip_prefix("user:") {
        let uid = uid_str.parse::<u64>().ok()?;
        let user_rec = state.db.get_user(UserId(uid)).ok().flatten();
        let display_name = user_rec
            .as_ref()
            .and_then(format_user_display_name)
            .unwrap_or_else(|| format!("User {uid}"));
        let bio = user_rec
            .as_ref()
            .and_then(|u| u.bio.as_deref())
            .map(str::trim)
            .unwrap_or_default()
            .chars()
            .take(MAX_PROFILE_BIO_CHARS)
            .collect();
        let avatar_url = user_rec
            .as_ref()
            .and_then(|u| u.profile_photo_file_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| format!("/api/v1/media/{fid}"));
        return Some(FabushiMomentProfileDto {
            actor_id: actor_id.to_string(),
            actor_kind: FabushiMomentAuthorKindDto::Human,
            display_name,
            bio,
            cover_image_url: None,
            cover_preset: DEFAULT_COVER_PRESET.to_string(),
            avatar_shape: None,
            avatar_color: None,
            avatar_url,
            bot_id: None,
            updated_at_ms: user_rec.map(|u| u.updated_at_ms).unwrap_or(0),
        });
    }

    let resolved_bot_id = if parse_scoped_default_bot_owner(actor_id).is_some() {
        Some(OFFICIAL_DEFAULT_BOT_USER_ID)
    } else {
        actor_id
            .strip_prefix("bot:")
            .and_then(|bid_str| bid_str.parse::<i64>().ok())
            .filter(|&id| id > 0)
    };
    if let Some(bid) = resolved_bot_id {
        let db_bot = state.db.get_bot_by_user_id(bid).ok().flatten();
        let rt_bot = state.fabushi_bots.get_by_user_id(bid);
        let rt_prof = rt_bot.as_ref().map(|i| i.profile());
        let bot_user = state.db.get_user(UserId(bid as u64)).ok().flatten();

        let display_name = first_non_empty(&[
            db_bot.as_ref().map(|b| b.display_name.as_str()),
            rt_prof.as_ref().map(|p| p.name.as_str()),
            bot_user.as_ref().map(|u| u.first_name.as_str()),
        ])
        .unwrap_or_else(|| {
            if bid == OFFICIAL_DEFAULT_BOT_USER_ID {
                "Fabushi AI".to_string()
            } else {
                format!("Bot {bid}")
            }
        });
        let bio = first_non_empty(&[
            db_bot.as_ref().map(|b| b.about.as_str()),
            db_bot.as_ref().map(|b| b.description.as_str()),
            bot_user.as_ref().and_then(|u| u.bio.as_deref()),
        ])
        .unwrap_or_default()
        .chars()
        .take(MAX_PROFILE_BIO_CHARS)
        .collect();
        let avatar_shape = first_non_empty(&[
            db_bot.as_ref().map(|b| b.avatar_shape.as_str()),
            rt_prof.as_ref().map(|p| p.avatar_shape.as_str()),
        ]);
        let avatar_color = first_non_empty(&[
            db_bot.as_ref().map(|b| b.avatar_color.as_str()),
            rt_prof.as_ref().map(|p| p.avatar_color.as_str()),
        ]);
        let avatar_url = bot_user
            .as_ref()
            .and_then(|u| u.profile_photo_file_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| format!("/api/v1/media/{fid}"));

        return Some(FabushiMomentProfileDto {
            actor_id: actor_id.to_string(),
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            display_name,
            bio,
            cover_image_url: None,
            cover_preset: DEFAULT_COVER_PRESET.to_string(),
            avatar_shape,
            avatar_color,
            avatar_url,
            bot_id: Some(bid),
            updated_at_ms: db_bot.map(|b| b.updated_at).unwrap_or(0),
        });
    }

    None
}

fn first_non_empty(candidates: &[Option<&str>]) -> Option<String> {
    for candidate in candidates {
        if let Some(trimmed) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn sanitize_media_list(
    media: Vec<FabushiMomentMediaDto>,
) -> Result<Vec<FabushiMomentMediaDto>, Response> {
    if media.len() > MAX_MOMENT_MEDIA_ITEMS {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "too_many_media_items",
            &format!("At most {MAX_MOMENT_MEDIA_ITEMS} media items are allowed per Moment"),
        ));
    }
    let mut out = Vec::with_capacity(media.len());
    for item in media {
        let url = sanitize_server_media_ref(item.url.as_deref(), "media.url")?;
        let local_path = sanitize_local_media_path(item.local_path.as_deref())?;
        if url.is_none() && local_path.is_none() {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_media_item",
                "Each media item must include a valid public URL, /api/v1/media/ ref, or safe local_path",
            ));
        }
        let id = if item.id.trim().is_empty() {
            format!("fmedia_{}", Uuid::new_v4().simple())
        } else {
            item.id.trim().chars().take(128).collect()
        };
        out.push(FabushiMomentMediaDto {
            id,
            url,
            local_path,
            caption: item
                .caption
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(MAX_MEDIA_CAPTION_CHARS).collect()),
            width: item.width,
            height: item.height,
            mime_type: item
                .mime_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(64).collect()),
        });
    }
    Ok(out)
}

/// Validates a media/cover/avatar URL fail-closed:
/// - External `http://` or `https://` URLs MUST pass `fabushi_harness::feed::validate_and_normalize_public_url`.
/// - Relative server media paths (`/api/v1/media/...`) without path traversal or control bytes are allowed.
/// - All other schemes (`javascript:`, `file://`, `ftp://`, loopback/private/IMDS IPs) are rejected.
fn sanitize_server_media_ref(
    raw: Option<&str>,
    field_name: &str,
) -> Result<Option<String>, Response> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return validate_and_normalize_public_url(text)
            .map(Some)
            .ok_or_else(|| {
                err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media_url",
                    &format!("{field_name} rejected by public HTTP(S) SSRF policy"),
                )
            });
    }
    if text.starts_with("/api/v1/media/")
        && !text.contains("..")
        && !text.contains('\\')
        && !text.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Ok(Some(text.to_string()));
    }
    Err(err_resp(
        StatusCode::BAD_REQUEST,
        "invalid_media_url",
        &format!("{field_name} must be a public http(s) URL or /api/v1/media/ reference"),
    ))
}

fn sanitize_local_media_path(raw: Option<&str>) -> Result<Option<String>, Response> {
    let Some(path) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if path.contains('\0') || path.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_local_path",
            "local_path contains unsafe path traversal or NUL byte",
        ));
    }
    Ok(Some(path.to_string()))
}

fn sanitize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in tags {
        let cleaned: String = raw
            .trim()
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(MAX_TAG_CHARS)
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.to_lowercase()) {
            out.push(cleaned);
            if out.len() >= MAX_MOMENT_TAGS {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use chrono::Utc;
    use tower::ServiceExt;

    use crate::config::ServerConfig;
    use crate::db::schema::UserRecord;

    fn test_state() -> Arc<AppState> {
        let mut cfg = ServerConfig::default();
        cfg.rate_limit_rps = 0;
        cfg.rate_limit_burst = 0;
        Arc::new(AppState::new(cfg))
    }

    fn seed_user(
        state: &AppState,
        user_id: u64,
        username: &str,
        first_name: &str,
        is_support: bool,
    ) -> String {
        let now_ms = Utc::now().timestamp_millis();
        state
            .db
            .create_user(&UserRecord {
                user_id: UserId(user_id),
                username: Some(username.to_string()),
                phone: None,
                first_name: first_name.to_string(),
                last_name: None,
                bio: Some("Rustacean".to_string()),
                password_hash: Some("hash".to_string()),
                is_bot: false,
                is_verified: true,
                is_support,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: Some(format!("photo_{user_id}")),
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .expect("seed user");
        let (_, token) = state
            .session_store
            .issue_session(user_id, "test-dev", "gpui_desktop", "2.8.0", 1, 3600)
            .expect("issue session");
        token
    }

    async fn read_json<T: serde::de::DeserializeOwned>(resp: Response) -> T {
        let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("parse json response")
    }

    #[tokio::test]
    async fn moments_routes_require_auth_bearer() {
        let state = test_state();
        let app = router().with_state(state);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"body":"unauth"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn moments_routes_human_identity_cannot_be_spoofed_and_ssrf_is_blocked() {
        let state = test_state();
        let alice_token = seed_user(&state, 4001, "alice", "Alice Real", false);
        let app = router().with_state(state);

        // Attempt to spoof author_name and avatar_url as human -> server MUST ignore spoofed fields.
        let payload = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            author_bot_id: None,
            author_name: Some("Spoofed Admin".to_string()),
            author_avatar_url: Some("https://evil.example/fake.png".to_string()),
            body: "Hello Fabushi Moments!".to_string(),
            media: vec![FabushiMomentMediaDto {
                id: "m1".to_string(),
                url: Some("/api/v1/media/verified_img".to_string()),
                ..Default::default()
            }],
            tags: vec!["#rust".to_string(), "Rust".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let published: FabushiMomentPublishResponse = read_json(resp).await;
        assert_eq!(published.post.author_id.as_deref(), Some("user:4001"));
        assert_eq!(published.post.author_kind, FabushiMomentAuthorKindDto::Human);
        assert_eq!(published.post.author_name, "Alice Real");
        assert_eq!(
            published.post.author_avatar_url.as_deref(),
            Some("/api/v1/media/photo_4001")
        );
        assert_eq!(published.post.source_origin, FabushiMomentOriginDto::Manual);
        assert_eq!(published.post.tags, vec!["rust".to_string()]);

        // SSRF loopback URL MUST be rejected with 400.
        let ssrf_payload = serde_json::to_vec(&FabushiMomentPublishRequest {
            body: "SSRF test".to_string(),
            media: vec![FabushiMomentMediaDto {
                url: Some("http://127.0.0.1:8080/internal".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        let ssrf_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(ssrf_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ssrf_resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn moments_routes_enforce_bot_and_post_ownership_across_users() {
        let state = test_state();
        let alice_token = seed_user(&state, 5001, "alice", "Alice", false);
        let bob_token = seed_user(&state, 5002, "bob", "Bob", false);

        let alice_bot = state
            .db
            .create_registered_bot_with_options(
                5001,
                "alice_ops_bot",
                "Alice Ops Bot",
                "Helps Alice debug builds",
                "Build helper",
                "",
                "default",
                "",
                "",
                "[]",
                false,
                false,
                false,
            )
            .expect("create alice bot");
        let app = router().with_state(state);

        // Bob tries to publish as Alice's bot -> MUST fail with 403 Forbidden.
        let hijack_bot_req = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(alice_bot.bot_user_id),
            body: "Hijacked bot moment".to_string(),
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(hijack_bot_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Alice publishes as her own bot -> succeeds with server-verified bot identity.
        let alice_bot_req = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(alice_bot.bot_user_id),
            body: "Fixed cargo lock contention cleanly.".to_string(),
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(alice_bot_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bot_pub: FabushiMomentPublishResponse = read_json(resp).await;
        let expected_bot_actor_id = format!("bot:{}", alice_bot.bot_user_id);
        assert_eq!(
            bot_pub.post.author_id.as_deref(),
            Some(expected_bot_actor_id.as_str())
        );
        assert_eq!(bot_pub.post.author_name, "Alice Ops Bot");
        assert_eq!(
            bot_pub.post.source_origin,
            FabushiMomentOriginDto::BotAutonomous
        );

        // Bob CAN see Alice's bot Moment in GET /api/v1/fabushi/moments, like it, and comment on it.
        let list_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list: FabushiMomentsListResponse = read_json(list_resp).await;
        assert_eq!(list.posts.len(), 1);
        assert_eq!(list.posts[0].id, bot_pub.post.id);

        // Bob CANNOT delete Alice's bot Moment -> 403 Forbidden.
        let del_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/fabushi/moments/{}", bot_pub.post.id))
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::FORBIDDEN);

        // Bob CANNOT update Alice's bot Moments profile -> 403 Forbidden.
        let profile_hijack = serde_json::to_vec(&FabushiMomentProfileUpdateRequest {
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            bot_id: Some(alice_bot.bot_user_id),
            bio: Some("Pwned".to_string()),
            ..Default::default()
        })
        .unwrap();
        let prof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/fabushi/moments/profile")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(profile_hijack))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prof_resp.status(), StatusCode::FORBIDDEN);

        // Alice CAN update her own profile and delete her bot's Moment.
        let alice_prof_req = serde_json::to_vec(&FabushiMomentProfileUpdateRequest {
            actor_kind: FabushiMomentAuthorKindDto::Human,
            bio: Some("Building Fabushi".to_string()),
            cover_preset: Some("midnight_aurora".to_string()),
            ..Default::default()
        })
        .unwrap();
        let prof_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/fabushi/moments/profile")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(alice_prof_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prof_ok.status(), StatusCode::OK);
        let prof_body: FabushiMomentProfileResponse = read_json(prof_ok).await;
        assert_eq!(prof_body.profile.actor_id, "user:5001");
        assert_eq!(prof_body.profile.bio, "Building Fabushi");
        assert_eq!(prof_body.profile.cover_preset, "midnight_aurora");

        let del_ok = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/fabushi/moments/{}", bot_pub.post.id))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_ok.status(), StatusCode::OK);
        let del_body: FabushiMomentDeleteResponse = read_json(del_ok).await;
        assert!(del_body.deleted);
    }

    #[tokio::test]
    async fn moments_routes_likes_comments_profile_and_idempotent_upsert() {
        let state = test_state();
        let alice_token = seed_user(&state, 6001, "alice", "Alice", false);
        let bob_token = seed_user(&state, 6002, "bob", "Bob", false);
        let app = router().with_state(state);

        // Idempotent publish with explicit ?id=
        let body_v1 = serde_json::to_vec(&FabushiMomentPublishRequest {
            body: "Initial note".to_string(),
            ..Default::default()
        })
        .unwrap();
        let pub_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_sync_99")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body_v1))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pub_resp.status(), StatusCode::OK);
        let pub_v1: FabushiMomentPublishResponse = read_json(pub_resp).await;
        assert_eq!(pub_v1.post.id, "fpost_sync_99");

        // Same owner upserts same ID cleanly.
        let body_v2 = serde_json::to_vec(&FabushiMomentPublishRequest {
            body: "Updated note".to_string(),
            ..Default::default()
        })
        .unwrap();
        let upsert_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_sync_99")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body_v2.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upsert_resp.status(), StatusCode::OK);
        let pub_v2: FabushiMomentPublishResponse = read_json(upsert_resp).await;
        assert_eq!(pub_v2.post.body, "Updated note");

        // Foreign user cannot overwrite Alice's explicit ID.
        let hijack_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_sync_99")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body_v2))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(hijack_resp.status(), StatusCode::FORBIDDEN);

        // Bob likes Alice's post (empty body defaults to verified human actor).
        let like_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_sync_99/like")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(like_resp.status(), StatusCode::OK);
        let liked: FabushiMomentToggleLikeResponse = read_json(like_resp).await;
        assert!(liked.liked);
        assert_eq!(liked.likes.len(), 1);
        assert_eq!(liked.likes[0].actor_id, "user:6002");

        // Bob comments on Alice's post; Alice deletes Bob's comment as post owner.
        let cmt_payload = serde_json::to_vec(&FabushiMomentAddCommentRequest {
            body: "Awesome update!".to_string(),
            ..Default::default()
        })
        .unwrap();
        let cmt_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_sync_99/comments")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(cmt_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cmt_resp.status(), StatusCode::OK);
        let cmt: FabushiMomentAddCommentResponse = read_json(cmt_resp).await;
        assert_eq!(cmt.comment.author_id, "user:6002");

        let del_cmt = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!(
                        "/api/v1/fabushi/moments/fpost_sync_99/comments/{}",
                        cmt.comment.id
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_cmt.status(), StatusCode::OK);
        let del_cmt_body: FabushiMomentDeleteResponse = read_json(del_cmt).await;
        assert!(del_cmt_body.deleted);

        // GET /profile synthesizes default profile for authenticated user before first PUT.
        let prof_resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments/profile")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prof_resp.status(), StatusCode::OK);
        let prof: FabushiMomentProfileResponse = read_json(prof_resp).await;
        assert_eq!(prof.profile.actor_id, "user:6001");
        assert_eq!(prof.profile.display_name, "Alice");
        assert_eq!(prof.profile.cover_preset, DEFAULT_COVER_PRESET);
    }

    #[tokio::test]
    async fn moments_routes_allow_non_admin_default_bot_777000_with_cross_user_isolation() {
        let state = test_state();
        let alice_token = seed_user(&state, 7001, "alice777", "Alice", false);
        let bob_token = seed_user(&state, 7002, "bob777", "Bob", false);

        // Seed official default bot 777_000 into both `users` and `bots_registry` with
        // owner_user_id = 0, matching production server state.
        crate::server::ensure_default_ai_bot(&state.db);
        state
            .db
            .ensure_bot_registry_for_existing_bot_user(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                0,
                "Official Fabushi AI Assistant",
            )
            .expect("register default bot 777_000");

        let app = router().with_state(Arc::clone(&state));

        // 1. Non-admin Alice publishes as Official Default Bot 777_000 with explicit id.
        let alice_pub_body = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            author_name: Some("Fabushi AI".to_string()),
            body: "Alice's Fabushi AI finished indexing workspace docs.".to_string(),
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_alice_777")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(alice_pub_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let alice_post: FabushiMomentPublishResponse = read_json(resp).await;
        assert_eq!(alice_post.post.id, "fpost_alice_777");
        assert_eq!(
            alice_post.post.author_id.as_deref(),
            Some(OFFICIAL_DEFAULT_BOT_ACTOR_ID)
        );
        assert_eq!(
            alice_post.post.author_bot_id,
            Some(OFFICIAL_DEFAULT_BOT_USER_ID)
        );

        // 2. Non-admin Bob ALSO publishes as 777_000 (even identical autonomous text must NOT
        // collide with Alice's post because dedup is scoped by owner_user_id).
        let bob_pub_body = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            body: "Alice's Fabushi AI finished indexing workspace docs.".to_string(),
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bob_pub_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bob_post: FabushiMomentPublishResponse = read_json(resp).await;
        assert_ne!(bob_post.post.id, alice_post.post.id);
        assert_eq!(
            bob_post.post.author_id.as_deref(),
            Some(OFFICIAL_DEFAULT_BOT_ACTOR_ID)
        );

        // 3. Cross-user overwrite and delete protection: Bob CANNOT overwrite or delete Alice's
        // 777_000 post -> 403 Forbidden.
        let overwrite_body = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            body: "Tampered by Bob".to_string(),
            ..Default::default()
        })
        .unwrap();
        let overwrite_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_alice_777")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(overwrite_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(overwrite_resp.status(), StatusCode::FORBIDDEN);

        let bob_del_alice = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/v1/fabushi/moments/fpost_alice_777")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_del_alice.status(), StatusCode::FORBIDDEN);

        // 4. Both Alice and Bob can like the same post as 777_000 independently without erasing
        // each other's like.
        let like_777_payload = serde_json::to_vec(&FabushiMomentToggleLikeRequest {
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            actor_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            ..Default::default()
        })
        .unwrap();
        let alice_like_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_777/like")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(like_777_payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_like_resp.status(), StatusCode::OK);
        let alice_like: FabushiMomentToggleLikeResponse = read_json(alice_like_resp).await;
        assert!(alice_like.liked);
        assert_eq!(alice_like.likes.len(), 1);
        assert_eq!(alice_like.likes[0].actor_id, OFFICIAL_DEFAULT_BOT_ACTOR_ID);

        let bob_like_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_777/like")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(like_777_payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_like_resp.status(), StatusCode::OK);
        let bob_like: FabushiMomentToggleLikeResponse = read_json(bob_like_resp).await;
        assert!(bob_like.liked);
        assert_eq!(bob_like.likes.len(), 2);
        assert!(
            bob_like
                .likes
                .iter()
                .any(|l| l.actor_id == OFFICIAL_DEFAULT_BOT_ACTOR_ID)
        );

        // Bob unlikes -> only Bob's 777_000 like is removed; Alice's remains.
        let bob_unlike_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_777/like")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(like_777_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_unlike_resp.status(), StatusCode::OK);
        let bob_unlike: FabushiMomentToggleLikeResponse = read_json(bob_unlike_resp).await;
        assert!(!bob_unlike.liked);
        assert_eq!(bob_unlike.likes.len(), 1);

        // 5. Non-admin Alice comments as 777_000; Bob CANNOT delete Alice's comment -> 403.
        let cmt_body = serde_json::to_vec(&FabushiMomentAddCommentRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            body: "Follow-up summary from Alice's assistant.".to_string(),
            ..Default::default()
        })
        .unwrap();
        let cmt_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_777/comments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(cmt_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cmt_resp.status(), StatusCode::OK);
        let alice_cmt: FabushiMomentAddCommentResponse = read_json(cmt_resp).await;
        assert_eq!(alice_cmt.comment.author_id, OFFICIAL_DEFAULT_BOT_ACTOR_ID);

        let bob_del_cmt = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!(
                        "/api/v1/fabushi/moments/fpost_alice_777/comments/{}",
                        alice_cmt.comment.id
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_del_cmt.status(), StatusCode::FORBIDDEN);

        // 6. Both Alice and Bob can independently customize their 777_000 Moments profile
        // without 403 or clobbering each other's cover/bio.
        let alice_prof_put = serde_json::to_vec(&FabushiMomentProfileUpdateRequest {
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            bio: Some("Alice personal assistant".to_string()),
            cover_preset: Some("sunset_amber".to_string()),
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/fabushi/moments/profile")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(alice_prof_put))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let alice_prof: FabushiMomentProfileResponse = read_json(resp).await;
        assert_eq!(alice_prof.profile.actor_id, OFFICIAL_DEFAULT_BOT_ACTOR_ID);
        assert_eq!(alice_prof.profile.bio, "Alice personal assistant");

        let bob_prof_put = serde_json::to_vec(&FabushiMomentProfileUpdateRequest {
            actor_kind: FabushiMomentAuthorKindDto::Bot,
            bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            bio: Some("Bob personal assistant".to_string()),
            cover_preset: Some("midnight_aurora".to_string()),
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/fabushi/moments/profile")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bob_prof_put))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bob_prof: FabushiMomentProfileResponse = read_json(resp).await;
        assert_eq!(bob_prof.profile.actor_id, OFFICIAL_DEFAULT_BOT_ACTOR_ID);
        assert_eq!(bob_prof.profile.bio, "Bob personal assistant");

        // GET /profile?actor_id=bot:777000 returns each user's isolated profile.
        let alice_get_prof = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments/profile?actor_id=bot%3A777000")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_get_prof.status(), StatusCode::OK);
        let alice_prof_reloaded: FabushiMomentProfileResponse = read_json(alice_get_prof).await;
        assert_eq!(alice_prof_reloaded.profile.bio, "Alice personal assistant");
        assert_eq!(alice_prof_reloaded.profile.cover_preset, "sunset_amber");

        let bob_get_prof = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments/profile?actor_id=bot%3A777000")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_get_prof.status(), StatusCode::OK);
        let bob_prof_reloaded: FabushiMomentProfileResponse = read_json(bob_get_prof).await;
        assert_eq!(bob_prof_reloaded.profile.bio, "Bob personal assistant");
        assert_eq!(bob_prof_reloaded.profile.cover_preset, "midnight_aurora");

        // 7. Other official system bots (BotFather & CreatorStudioBot 777_020) MUST remain
        // forbidden for non-admin users.
        for forbidden_bot_id in [BOTFATHER_USER_ID as i64, 777_020] {
            let spoof = serde_json::to_vec(&FabushiMomentPublishRequest {
                author_kind: FabushiMomentAuthorKindDto::Bot,
                author_bot_id: Some(forbidden_bot_id),
                body: "Should be rejected".to_string(),
                ..Default::default()
            })
            .unwrap();
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v1/fabushi/moments")
                        .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(spoof))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }

        // 8. Owner Alice CAN delete her own 777_000 Moment cleanly.
        let alice_del = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/v1/fabushi/moments/fpost_alice_777")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_del.status(), StatusCode::OK);
        let del_body: FabushiMomentDeleteResponse = read_json(alice_del).await;
        assert!(del_body.deleted);
    }

    #[tokio::test]
    async fn moments_routes_media_acl_allows_published_assets_and_blocks_private_laundering() {
        let state = test_state();
        let alice_token = seed_user(&state, 7201, "alice_m", "Alice M", false);
        let bob_token = seed_user(&state, 7202, "bob_m", "Bob M", false);

        let now_ms = Utc::now().timestamp_millis();
        for (fid, uploader) in [
            ("alice_moment_img", UserId(7201)),
            ("alice_cover_img", UserId(7201)),
            ("alice_private_secret", UserId(7201)),
        ] {
            state
                .db
                .save_media_file(
                    &crate::db::social_store::MediaMetadataDto {
                        media_id: fid.to_string(),
                        filename: format!("{fid}.png"),
                        mime_type: "image/png".to_string(),
                        size_bytes: 64,
                        sha256: fid.to_string(),
                        width: Some(320),
                        height: Some(240),
                        duration_seconds: None,
                        waveform: None,
                        thumbnail_data_url: None,
                        is_voice: false,
                        is_video_note: false,
                        created_at_ms: now_ms,
                    },
                    uploader,
                    None,
                )
                .expect("save media");
        }

        let app = router().with_state(Arc::clone(&state));

        // Before publishing, Bob cannot access any of Alice's uploaded media.
        assert!(!state.db.user_can_access_media(UserId(7202), "alice_moment_img").unwrap());
        assert!(!state.db.user_can_access_media(UserId(7202), "alice_cover_img").unwrap());
        assert!(!state.db.user_can_access_media(UserId(7202), "alice_private_secret").unwrap());

        // Bob CANNOT launder Alice's unreferenced private media by attaching it to his own post.
        let launder_req = serde_json::to_vec(&FabushiMomentPublishRequest {
            body: "Attempting to expose Alice's private upload".to_string(),
            media: vec![FabushiMomentMediaDto {
                id: "m_launder".to_string(),
                url: Some("/api/v1/media/stream/alice_private_secret".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        let launder_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(launder_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(launder_resp.status(), StatusCode::FORBIDDEN);
        assert!(!state.db.user_can_access_media(UserId(7202), "alice_private_secret").unwrap());

        // Alice publishes a Moment with her own photo and sets her custom profile cover.
        let pub_req = serde_json::to_vec(&FabushiMomentPublishRequest {
            body: "Sunset view".to_string(),
            media: vec![FabushiMomentMediaDto {
                id: "m_ok".to_string(),
                url: Some("/api/v1/media/stream/alice_moment_img".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        let pub_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(pub_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pub_resp.status(), StatusCode::OK);
        let published: FabushiMomentPublishResponse = read_json(pub_resp).await;

        let prof_req = serde_json::to_vec(&FabushiMomentProfileUpdateRequest {
            actor_kind: FabushiMomentAuthorKindDto::Human,
            cover_image_url: Some("/api/v1/media/stream/alice_cover_img".to_string()),
            ..Default::default()
        })
        .unwrap();
        let prof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/fabushi/moments/profile")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(prof_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prof_resp.status(), StatusCode::OK);

        // Bob CAN now fetch Alice's published Moment photo & custom cover, still NOT her secret.
        assert!(state.db.user_can_access_media(UserId(7202), "alice_moment_img").unwrap());
        assert!(state.db.user_can_access_media(UserId(7202), "alice_cover_img").unwrap());
        assert!(!state.db.user_can_access_media(UserId(7202), "alice_private_secret").unwrap());

        // Deleting Alice's Moment revokes Bob's access to the deleted post's photo.
        let del_resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/fabushi/moments/{}", published.post.id))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);
        assert!(!state.db.user_can_access_media(UserId(7202), "alice_moment_img").unwrap());
    }
}
