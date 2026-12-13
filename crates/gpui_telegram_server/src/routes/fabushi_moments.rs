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
use fabushi_harness::feed::{
    MomentFeedbackKind, UserContentSignalKind, validate_and_normalize_public_url,
};
use fabushi_harness::{
    DEFAULT_COVER_PRESET, FeedAuthorKind, FeedPost, FeedPostOrigin, MAX_MOMENT_BODY_CHARS,
    MAX_MOMENT_COMMENT_CHARS, MAX_MOMENT_MEDIA_ITEMS, MAX_MOMENT_TAGS, MAX_MOMENT_TITLE_CHARS,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::fabushi_moments_contracts::{
    FabushiMomentAddCommentRequest, FabushiMomentAddCommentResponse, FabushiMomentAuthorKindDto,
    FabushiMomentDeleteResponse, FabushiMomentFeedbackKindDto, FabushiMomentFeedbackRequest,
    FabushiMomentFeedbackResponse, FabushiMomentMediaDto, FabushiMomentOriginDto,
    FabushiMomentProfileDto, FabushiMomentProfileResponse, FabushiMomentProfileUpdateRequest,
    FabushiMomentPublishRequest, FabushiMomentPublishResponse, FabushiMomentRankModeDto,
    FabushiMomentToggleLikeRequest, FabushiMomentToggleLikeResponse, FabushiMomentsListResponse,
};
use serde::Deserialize;
use serde_json::json;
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
use crate::routes::moments_reco_bridge;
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
    pub butler_archetype: Option<String>,
    pub commitment_id: Option<String>,
    pub limit: Option<usize>,
    pub sort: Option<String>,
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
        .route(
            "/api/v1/fabushi/moments/recommendation-profile",
            get(moments_recommendation_profile_get),
        )
        .route("/api/v1/fabushi/moments/{id}", delete(moments_delete))
        .route(
            "/api/v1/fabushi/moments/{id}/like",
            post(moments_toggle_like),
        )
        .route(
            "/api/v1/fabushi/moments/{id}/feedback",
            post(moments_feedback_post),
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
/// V62 `fabushi_moments_posts` (idempotent on `post.id`), enforcing the Layer-1 Autonomous Value
/// Gate on all `BotAutonomous` posts.
pub fn persist_harness_feed_post_to_server_moments(
    db: &ServerDatabase,
    fallback_owner_user_id: Option<i64>,
    post: &FeedPost,
) {
    persist_harness_feed_post_to_server_moments_with_butler_meta(
        db,
        fallback_owner_user_id,
        None,
        post,
        None,
        None,
    );
}

/// Variant of [`persist_harness_feed_post_to_server_moments`] that accepts the owner's per-user
/// [`fabushi_harness::FabushiFeedService`] so warm-profile `BotAutonomous` insights are gated
/// against the owner's live `UserInterestProfile` rather than a cold-start profile.
pub fn persist_harness_feed_post_to_server_moments_with_feed(
    db: &ServerDatabase,
    fallback_owner_user_id: Option<i64>,
    owner_feed: Option<&fabushi_harness::FabushiFeedService>,
    post: &FeedPost,
) {
    persist_harness_feed_post_to_server_moments_with_butler_meta(
        db,
        fallback_owner_user_id,
        owner_feed,
        post,
        None,
        None,
    );
}

/// Persists a `fabushi_harness::FeedPost` into server `fabushi_moments_posts` while preserving
/// optional proactive butler metadata (`butler_archetype`, `commitment_id`, `coalesce_key`,
/// `action_prompt`).
pub fn persist_harness_feed_post_to_server_moments_with_butler_meta(
    db: &ServerDatabase,
    fallback_owner_user_id: Option<i64>,
    owner_feed: Option<&fabushi_harness::FabushiFeedService>,
    post: &FeedPost,
    explicit_archetype: Option<&str>,
    explicit_commitment_id: Option<&str>,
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
        if bot_id == OFFICIAL_DEFAULT_BOT_USER_ID {
            fallback_owner_user_id.unwrap_or(0)
        } else {
            db.get_bot_by_user_id(bot_id)
                .ok()
                .flatten()
                .filter(|b| !b.is_official)
                .map(|b| b.owner_user_id)
                .filter(|&uid| uid > 0)
                .or(fallback_owner_user_id)
                .unwrap_or(0)
        }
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

    let title: String = post
        .title
        .trim()
        .chars()
        .take(MAX_MOMENT_TITLE_CHARS)
        .collect();
    let body_clamped: String = body.chars().take(MAX_MOMENT_BODY_CHARS).collect();
    let tags = sanitize_tags(&post.tags);
    let butler_archetype = explicit_archetype
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            (post.source_origin.as_deref() == Some("butler_proactive"))
                .then(|| post.category.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let commitment_id = explicit_commitment_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(128).collect::<String>());
    let coalesce_key = post
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(160).collect::<String>());
    let action_prompt = post
        .action_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(400).collect::<String>());

    if source_origin == FabushiMomentOriginDto::BotAutonomous {
        let decision = moments_reco_bridge::evaluate_server_autonomous_moment_gate_with_hints(
            None,
            owner_feed,
            db,
            owner_user_id,
            &author_id,
            post.author_bot_id,
            &title,
            &body_clamped,
            &tags,
            butler_archetype.as_deref(),
            None,
            butler_archetype.is_some(),
        );
        if !decision.accepted {
            tracing::warn!(
                post_id = %post.id,
                owner_user_id,
                author_id = %author_id,
                expected_value = decision.expected_value,
                threshold = decision.threshold,
                reject_reason = %decision.reject_reason.as_deref().unwrap_or("value_gate_rejected"),
                phase = "server_moment_callback",
                error_code = "autonomous_value_gate_rejected",
                "Rejected low-value/plumbing BotAutonomous Moment in server callback"
            );
            return;
        }
    }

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

    // Unmoderated harness callback mirrors are strictly Private (owner-only).
    // Public Moments MUST enter via moderated `POST /api/v1/fabushi/moments` or `PATCH /moments/{id}/visibility`.
    let callback_visibility = gpui_telegram_proto::ContentVisibility::Private;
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
        title,
        body: body_clamped,
        media,
        tags,
        source_origin,
        created_at_ms: Some(post.created_at_ms),
        visibility: callback_visibility,
        moderation_status: "private_exempt".to_string(),
        moderation_summary: None,
        moderation_model: None,
        moderation_sha256: None,
        butler_archetype,
        commitment_id,
        coalesce_key,
        action_prompt,
    };

    if let Err(err) = db.upsert_moment_post(&input) {
        tracing::warn!(
            post_id = %post.id,
            phase = "server_moment_callback",
            error_code = "moment_persist_failed",
            error = %err,
            "Failed persisting server-side Fabushi Moment into V62 moments store"
        );
    }
}

/// `GET /api/v1/fabushi/moments` (supports `?sort=recommended|latest&butler_archetype=...&commitment_id=...`)
async fn moments_list(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<MomentsListQuery>,
) -> Response {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_SERVER_MOMENTS_LIMIT)
        .clamp(1, MAX_SERVER_MOMENTS_LIMIT);
    let rank_mode = query
        .sort
        .as_deref()
        .and_then(FabushiMomentRankModeDto::parse);
    let fetch_limit = if rank_mode == Some(FabushiMomentRankModeDto::Recommended) {
        (limit.saturating_mul(2)).min(MAX_SERVER_MOMENTS_LIMIT)
    } else {
        limit
    };
    let filter = ServerMomentListQuery {
        viewer_user_id: auth.user_id.0 as i64,
        author_id: query
            .author_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        author_bot_id: query.author_bot_id,
        butler_archetype: query
            .butler_archetype
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        commitment_id: query
            .commitment_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        limit: fetch_limit,
    };
    match state.db.list_moments(&filter) {
        Ok(mut resp) => {
            if let Some(FabushiMomentRankModeDto::Recommended) = rank_mode {
                moments_reco_bridge::rank_server_moments_for_viewer(
                    &state,
                    auth.user_id,
                    &mut resp,
                    FabushiMomentRankModeDto::Recommended,
                    limit,
                );
            }
            Json::<FabushiMomentsListResponse>(resp).into_response()
        }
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
    let sanitized_tags = sanitize_tags(&req.tags);
    let butler_archetype = req
        .butler_archetype
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let commitment_id = req
        .commitment_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(128).collect::<String>());
    let coalesce_key = req
        .coalesce_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(160).collect::<String>());
    let action_prompt = req
        .action_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(400).collect::<String>());

    // Enforce Layer-1 Autonomous Value Gate on Server for ALL BotAutonomous publishes.
    // Honors verified owner-bot `candidate_hints.local_gate_verified` or `butler_archetype`
    // without rejecting against a cold-start server profile, while still enforcing plumbing
    // rejection, user mute rules, moderation, and ownership.
    if source_origin == FabushiMomentOriginDto::BotAutonomous {
        let owner_verified = actor.owner_user_id == auth.user_id.0 as i64;
        let decision = moments_reco_bridge::evaluate_server_autonomous_moment_gate_with_hints(
            Some(&state),
            None,
            &state.db,
            actor.owner_user_id,
            &actor.actor_id,
            actor.bot_id,
            &title,
            body,
            &sanitized_tags,
            butler_archetype.as_deref(),
            req.candidate_hints.as_ref(),
            owner_verified,
        );
        if !decision.accepted {
            let reason = decision
                .reject_reason
                .unwrap_or_else(|| "below_value_threshold".to_string());
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": "autonomous_value_gate_rejected",
                    "message": format!("Autonomous Moment rejected by value gate: {reason}"),
                    "reject_reason": reason,
                    "expected_value": decision.expected_value,
                    "threshold": decision.threshold,
                })),
            )
                .into_response();
        }
    }

    // Per-user BotAutonomous insights and user-scoped default-bot moments are always private.
    let effective_visibility = if req.visibility.is_private()
        || source_origin == FabushiMomentOriginDto::BotAutonomous
        || actor.actor_id.starts_with("bot:777000:u:")
    {
        gpui_telegram_proto::ContentVisibility::Private
    } else {
        gpui_telegram_proto::ContentVisibility::Public
    };

    let media_urls: Vec<String> = media
        .iter()
        .filter_map(|m| m.url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
        .collect();
    let submission = fabushi_harness::moderation::ModerationSubmission {
        domain: gpui_telegram_proto::ModerationContentDomain::Moment,
        target_id: explicit_id
            .clone()
            .unwrap_or_else(|| format!("fpost_pending_{}", auth.user_id.0)),
        visibility: effective_visibility,
        author_user_id: Some(actor.owner_user_id),
        title: if title.trim().is_empty() {
            body.chars().take(60).collect()
        } else {
            title.clone()
        },
        summary_or_body: body.to_string(),
        urls: media_urls,
        artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
            name: "tags.json".to_string(),
            content: serde_json::to_string(&sanitized_tags).unwrap_or_else(|_| "[]".to_string()),
        }],
        metadata_json: Some(json!({
            "author_id": actor.actor_id,
            "author_name": actor.display_name,
            "source_origin": source_origin,
        })),
    };
    let mod_outcome = match crate::routes::moderation::moderate_public_content(
        &state,
        auth.user_id,
        &submission,
    )
    .await
    {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let verdict = mod_outcome.verdict();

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
        tags: sanitized_tags,
        source_origin,
        created_at_ms: None,
        visibility: effective_visibility,
        moderation_status: verdict.outcome.as_str().to_string(),
        moderation_summary: Some(mod_outcome.summary_text()),
        moderation_model: Some(verdict.model_id.clone()),
        moderation_sha256: Some(verdict.content_sha256.clone()),
        butler_archetype,
        commitment_id,
        coalesce_key,
        action_prompt,
    };

    match state.db.upsert_moment_post(&input) {
        Ok(post) => {
            if post.source_origin == FabushiMomentOriginDto::Manual {
                moments_reco_bridge::record_moment_signal_to_harness(
                    &state,
                    auth.user_id,
                    Some(&post),
                    UserContentSignalKind::UserAuthoredPost,
                    None,
                    None,
                    None,
                );
            }
            Json(FabushiMomentPublishResponse { post }).into_response()
        }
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
    let post_before = state
        .db
        .get_moment_post_by_id(&pid, Some(auth.user_id.0 as i64))
        .ok()
        .flatten();
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .delete_moment_post(&pid, auth.user_id.0 as i64, is_admin)
    {
        Ok(deleted) => {
            if deleted {
                if let Some(ref post) = post_before {
                    if post.source_origin == FabushiMomentOriginDto::BotAutonomous {
                        moments_reco_bridge::record_moment_signal_to_harness(
                            &state,
                            auth.user_id,
                            Some(post),
                            UserContentSignalKind::DeleteAutonomous,
                            None,
                            None,
                            None,
                        );
                    }
                }
            }
            Json(FabushiMomentDeleteResponse { id: pid, deleted }).into_response()
        }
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

    let post_opt = state
        .db
        .get_moment_post_by_id(&pid, Some(auth.user_id.0 as i64))
        .ok()
        .flatten();
    match state.db.toggle_moment_like(&pid, &actor) {
        Ok((liked, likes)) => {
            moments_reco_bridge::record_moment_signal_to_harness(
                &state,
                auth.user_id,
                post_opt.as_ref(),
                if liked {
                    UserContentSignalKind::Like
                } else {
                    UserContentSignalKind::Unlike
                },
                None,
                None,
                None,
            );
            Json(FabushiMomentToggleLikeResponse {
                post_id: pid,
                liked,
                likes,
            })
            .into_response()
        }
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/moments/{id}/feedback`
async fn moments_feedback_post(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(post_id): Path<String>,
    Json(req): Json<FabushiMomentFeedbackRequest>,
) -> Response {
    let pid = post_id.trim().to_string();
    if pid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_post_id",
            "Moment id cannot be empty",
        );
    }

    let viewer_uid = auth.user_id.0 as i64;
    // Strictly enforces owner visibility for BotAutonomous & user-scoped default-bot posts.
    let post_opt = state
        .db
        .get_moment_post_by_id(&pid, Some(viewer_uid))
        .ok()
        .flatten();

    let is_global_mute_with_explicit_target = match req.kind {
        FabushiMomentFeedbackKindDto::MuteTopic => req
            .topic
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty()),
        FabushiMomentFeedbackKindDto::MuteAuthor => req
            .author_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty()),
        _ => false,
    };

    if post_opt.is_none() && !is_global_mute_with_explicit_target {
        return err_resp(
            StatusCode::NOT_FOUND,
            "moment_not_found",
            &format!("Moment '{pid}' not found"),
        );
    }

    let hides_post = matches!(
        req.kind,
        FabushiMomentFeedbackKindDto::NotInterested | FabushiMomentFeedbackKindDto::Hide
    );
    let mut hidden = false;
    if hides_post {
        match state.db.upsert_moment_viewer_feedback(
            &pid,
            viewer_uid,
            Some(true),
            Some(req.kind == FabushiMomentFeedbackKindDto::NotInterested),
            None,
            None,
            req.kind.as_str(),
            req.reason.as_deref(),
        ) {
            Ok(fb) => {
                hidden = fb.hidden || fb.not_interested;
            }
            Err(err) => return map_telegram_err(err),
        }
    } else if post_opt.is_some() {
        let _ = state.db.upsert_moment_viewer_feedback(
            &pid,
            viewer_uid,
            None,
            None,
            None,
            None,
            req.kind.as_str(),
            req.reason.as_deref(),
        );
    }

    let topic_resolved = req
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| post_opt.as_ref().and_then(|p| p.tags.first().cloned()))
        .unwrap_or_default();
    let author_resolved = req
        .author_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| post_opt.as_ref().and_then(|p| p.author_id.clone()))
        .unwrap_or_default();

    let harness_feedback = match req.kind {
        FabushiMomentFeedbackKindDto::NotInterested => MomentFeedbackKind::NotInterested,
        FabushiMomentFeedbackKindDto::Hide => MomentFeedbackKind::Hide,
        FabushiMomentFeedbackKindDto::ShowMore => MomentFeedbackKind::ShowMore,
        FabushiMomentFeedbackKindDto::Click => MomentFeedbackKind::Click,
        FabushiMomentFeedbackKindDto::Dwell => MomentFeedbackKind::Dwell {
            dwell_ms: req.dwell_ms.unwrap_or(0),
        },
        FabushiMomentFeedbackKindDto::Impression => MomentFeedbackKind::Impression,
        FabushiMomentFeedbackKindDto::MuteTopic => MomentFeedbackKind::MuteTopic {
            topic: topic_resolved.clone(),
        },
        FabushiMomentFeedbackKindDto::MuteAuthor => MomentFeedbackKind::MuteAuthor {
            author_id: author_resolved.clone(),
        },
    };

    // Route through EXACTLY ONE profile ingestion path (zero double-counting!):
    // - If the post already lives in the user's harness `feed` DB, `record_moment_feedback`
    //   handles dismiss + engagement + UserContentSignal in one atomic step.
    // - Otherwise (server-only V62 post or explicit MuteTopic/MuteAuthor), ingest the enriched
    //   signal once via `record_moment_signal_to_harness` with full V62 post metadata.
    let mut handled_by_feed = false;
    if let Some(feed) = moments_reco_bridge::resolve_user_feed_service(&state, auth.user_id) {
        let post_in_harness = feed.get_post(&pid).ok().flatten().is_some();
        if post_in_harness {
            if let Ok(outcome) =
                feed.record_moment_feedback(&pid, harness_feedback, req.reason.as_deref())
            {
                hidden = hidden || outcome.hidden;
                handled_by_feed = true;
            }
        }
    }

    if !handled_by_feed {
        let signal_kind = match req.kind {
            FabushiMomentFeedbackKindDto::NotInterested => UserContentSignalKind::NotInterested,
            FabushiMomentFeedbackKindDto::Hide => UserContentSignalKind::Hide,
            FabushiMomentFeedbackKindDto::ShowMore => UserContentSignalKind::ShowMore,
            FabushiMomentFeedbackKindDto::Click => UserContentSignalKind::Click,
            FabushiMomentFeedbackKindDto::Dwell => UserContentSignalKind::Dwell {
                dwell_ms: req.dwell_ms.unwrap_or(0),
            },
            FabushiMomentFeedbackKindDto::Impression => UserContentSignalKind::Impression,
            FabushiMomentFeedbackKindDto::MuteTopic => UserContentSignalKind::MuteTopic,
            FabushiMomentFeedbackKindDto::MuteAuthor => UserContentSignalKind::MuteAuthor,
        };
        moments_reco_bridge::record_moment_signal_to_harness(
            &state,
            auth.user_id,
            post_opt.as_ref(),
            signal_kind,
            (!topic_resolved.is_empty()).then_some(topic_resolved.as_str()),
            (!author_resolved.is_empty()).then_some(author_resolved.as_str()),
            req.reason.as_deref(),
        );
    }

    Json(FabushiMomentFeedbackResponse {
        ok: true,
        post_id: pid,
        hidden,
    })
    .into_response()
}

/// `GET /api/v1/fabushi/moments/recommendation-profile`
async fn moments_recommendation_profile_get(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
) -> Response {
    let summary = moments_reco_bridge::build_recommendation_profile_summary(&state, auth.user_id);
    Json(summary).into_response()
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

    let post_opt = state
        .db
        .get_moment_post_by_id(&pid, Some(auth.user_id.0 as i64))
        .ok()
        .flatten();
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
        Ok(comment) => {
            moments_reco_bridge::record_moment_signal_to_harness(
                &state,
                auth.user_id,
                post_opt.as_ref(),
                UserContentSignalKind::Comment,
                None,
                None,
                Some(body),
            );
            Json(FabushiMomentAddCommentResponse { comment }).into_response()
        }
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

        // Alice publishes a user-requested public Moment as her own bot -> succeeds with server-verified bot identity.
        let alice_bot_req = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(alice_bot.bot_user_id),
            body: "Fixed cargo lock contention cleanly.".to_string(),
            source_origin: FabushiMomentOriginDto::BotUserRequested,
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
            FabushiMomentOriginDto::BotUserRequested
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

        // 1. Non-admin Alice publishes a substantive insight as Official Default Bot 777_000 with explicit id.
        let high_value_title =
            "SQLite WAL Reader Pool Architecture for Low-Latency Desktop Indexing".to_string();
        let high_value_body = "Separating WAL read connections from the exclusive write mutex removes UI stalls during workspace indexing.\n\n\
            1. Root Cause: Sharing one SQLite connection between background indexers and foreground feed reads caused 240ms p99 lock waits.\n\
            2. Verified Design: Opening up to 4 `SQLITE_OPEN_READ_ONLY` WAL readers with `busy_timeout = 5000` dropped p99 read latency from 240ms to 11ms.\n\
            3. Actionable Takeaway: Isolate read-only query pools behind `PRAGMA query_only = ON` and chunk `IN (...)` batch hydrations at 400 rows."
            .to_string();
        let alice_pub_body = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            author_name: Some("Fabushi AI".to_string()),
            title: Some(high_value_title.clone()),
            body: high_value_body.clone(),
            tags: vec!["sqlite".to_string(), "architecture".to_string()],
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
            title: Some(high_value_title),
            body: high_value_body,
            tags: vec!["sqlite".to_string(), "architecture".to_string()],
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

        // 4. Both Alice and Bob can like a public Moment as 777_000 independently without erasing
        // each other's like (while Bob gets 404 trying to like Alice's private BotAutonomous post).
        let alice_pub_shared = serde_json::to_vec(&FabushiMomentPublishRequest {
            body: "Shared public Moment for 777_000 scoped-like test.".to_string(),
            source_origin: FabushiMomentOriginDto::Manual,
            ..Default::default()
        })
        .unwrap();
        let pub_shared_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_alice_pub_777")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(alice_pub_shared))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pub_shared_resp.status(), StatusCode::OK);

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
                    .uri("/api/v1/fabushi/moments/fpost_alice_pub_777/like")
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
                    .uri("/api/v1/fabushi/moments/fpost_alice_pub_777/like")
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
                    .uri("/api/v1/fabushi/moments/fpost_alice_pub_777/like")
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

    #[tokio::test]
    async fn moments_routes_value_gate_rejects_operational_plumbing_and_isolates_autonomous_posts() {
        let state = test_state();
        let alice_token = seed_user(&state, 8101, "alice_vg", "Alice VG", false);
        let bob_token = seed_user(&state, 8102, "bob_vg", "Bob VG", false);
        crate::server::ensure_default_ai_bot(&state.db);
        state
            .db
            .ensure_bot_registry_for_existing_bot_user(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                0,
                "Official Fabushi AI Assistant",
            )
            .unwrap();
        let app = router().with_state(Arc::clone(&state));

        // 1. All 4 screenshot operational-debugging trivia cases MUST be rejected with 422!
        let plumbing_cases = [
            (
                "启动超时，先查状态再重试",
                "我启动小程序时遇到30秒超时，随后查询状态发现循环任务其实已经在跑，已发送15/250条，不要盲目重试。",
                vec!["miniapp", "timeout"],
            ),
            (
                "工具调用成功，不代表已切到在线版",
                "我发现网页工具返回 success 时，不代表 online_web 已经切到在线版，app_id 仍停留在离线模式，需要额外查状态确认。",
                vec!["webmcp", "online_web"],
            ),
            (
                "暂存不等于已发送",
                "我在核对UDP广播发送结果时发现，界面提示暂存成功并不等于已发送，必须检查底层回执计数。",
                vec!["udp", "broadcast"],
            ),
            (
                "循环开关已开，不等于发送任务在跑",
                "循环开关已开不等于后台发送任务在跑，工具状态轮询显示队列卡在待启动阶段，需先查状态再触发。",
                vec!["loop", "status"],
            ),
        ];

        for (idx, (title, body, tags)) in plumbing_cases.iter().enumerate() {
            let payload = serde_json::to_vec(&FabushiMomentPublishRequest {
                author_kind: FabushiMomentAuthorKindDto::Bot,
                author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
                title: Some((*title).to_string()),
                body: (*body).to_string(),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                source_origin: FabushiMomentOriginDto::BotAutonomous,
                ..Default::default()
            })
            .unwrap();
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/v1/fabushi/moments?id=fpost_plumb_{idx}"))
                        .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(payload))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "plumbing case '{title}' must be rejected with 422"
            );
            let err_json: serde_json::Value = read_json(resp).await;
            assert_eq!(err_json["error"], "autonomous_value_gate_rejected");
            assert!(
                err_json["reject_reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("internal_operational_plumbing"),
                "unexpected reject_reason for '{title}': {err_json}"
            );
        }

        // 2. High-value substantive insight passes the Value Gate (200 OK) and stays strictly
        // isolated to owner Alice (invisible to Bob).
        let good_payload = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            title: Some("Local-First Knowledge Graphs for Personal Research Workflows".to_string()),
            body: "Combining hybrid BM25 lexical recall with lightweight dense vector projections unlocks sub-20ms offline recall across multi-year research notes.\n\n\
                   1. Key Insight: Pure vector search misses exact acronyms and citations, whereas pure BM25 misses conceptual paraphrases across English and Chinese.\n\
                   2. Verified Benchmark: Reciprocal Rank Fusion (k=60) over 50,000 notes raised top-5 recall from 64% to 91% while staying under 18ms on laptop CPUs.\n\
                   3. Practical Strategy: Index entity relations alongside timestamp decay so active projects naturally surface above archived topics."
                .to_string(),
            tags: vec!["research".to_string(), "knowledge_graph".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();
        let ok_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_good_alice_1")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(good_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);

        // Alice sees her bot's autonomous insight; Bob MUST NOT see Alice's private autonomous insight.
        let alice_list_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let alice_list: FabushiMomentsListResponse = read_json(alice_list_resp).await;
        assert!(alice_list.posts.iter().any(|p| p.id == "fpost_good_alice_1"));

        let bob_list_resp = app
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
        let bob_list: FabushiMomentsListResponse = read_json(bob_list_resp).await;
        assert!(
            !bob_list.posts.iter().any(|p| p.id == "fpost_good_alice_1"),
            "Bob must not see Alice's private BotAutonomous Moment"
        );
    }

    #[tokio::test]
    async fn moments_routes_feedback_hides_posts_updates_profile_and_ranks_recommended() {
        use gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentProfileSummaryDto;

        let state = test_state();
        let alice_token = seed_user(&state, 8201, "alice_fb", "Alice FB", false);
        let bob_token = seed_user(&state, 8202, "bob_fb", "Bob FB", false);
        let app = router().with_state(Arc::clone(&state));

        // Publish 3 public Manual posts from Bob: older Rust/AI post, newer Crypto post, newest Cooking post.
        let publish_manual = |id: &str, title: &str, body: &str, tags: Vec<&str>| {
            let app_c = app.clone();
            let tok = bob_token.clone();
            let req_bytes = serde_json::to_vec(&FabushiMomentPublishRequest {
                title: Some(title.to_string()),
                body: body.to_string(),
                tags: tags.into_iter().map(str::to_string).collect(),
                source_origin: FabushiMomentOriginDto::Manual,
                ..Default::default()
            })
            .unwrap();
            let uri = format!("/api/v1/fabushi/moments?id={id}");
            async move {
                let r = app_c
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(uri)
                            .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(req_bytes))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(r.status(), StatusCode::OK);
            }
        };

        publish_manual(
            "fpost_reco_rust",
            "Rust Async Runtime Internals",
            "Deep dive on Rust work-stealing executors and zero-copy IO buffers for systems engineering.",
            vec!["rust", "systems"],
        )
        .await;
        publish_manual(
            "fpost_reco_crypto",
            "Memecoin Leverage Pumping",
            "Daily leverage signals for volatile memecoin trading and altcoin pumps.",
            vec!["memecoin", "crypto"],
        )
        .await;
        publish_manual(
            "fpost_reco_cooking",
            "Weekend Pasta Notes",
            "Simple tomato basil sauce simmered slowly on Sunday afternoon.",
            vec!["cooking", "pasta"],
        )
        .await;

        // Alice likes & signals ShowMore on the Rust post, and sends NotInterested on the Crypto post!
        let like_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_reco_rust/like")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(like_resp.status(), StatusCode::OK);

        let show_more_body = serde_json::to_vec(&FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::ShowMore,
            dwell_ms: None,
            topic: Some("rust".to_string()),
            author_id: None,
            reason: None,
        })
        .unwrap();
        let sm_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_reco_rust/feedback")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(show_more_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sm_resp.status(), StatusCode::OK);
        let sm_dto: FabushiMomentFeedbackResponse = read_json(sm_resp).await;
        assert!(sm_dto.ok && !sm_dto.hidden);

        let neg_body = serde_json::to_vec(&FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::NotInterested,
            dwell_ms: None,
            topic: Some("memecoin".to_string()),
            author_id: None,
            reason: Some("Not interested in memecoin promos".to_string()),
        })
        .unwrap();
        let neg_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_reco_crypto/feedback")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(neg_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(neg_resp.status(), StatusCode::OK);
        let neg_dto: FabushiMomentFeedbackResponse = read_json(neg_resp).await;
        assert!(neg_dto.ok && neg_dto.hidden);

        // GET /api/v1/fabushi/moments?sort=recommended excludes the hidden crypto post,
        // ranks Rust #1 above the newer Cooking post, and populates recommendation_score + reason!
        let reco_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments?sort=recommended")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reco_resp.status(), StatusCode::OK);
        let reco_list: FabushiMomentsListResponse = read_json(reco_resp).await;
        assert!(
            !reco_list.posts.iter().any(|p| p.id == "fpost_reco_crypto"),
            "NotInterested post must be hidden from subsequent feeds"
        );
        assert_eq!(reco_list.posts.len(), 2);
        assert_eq!(
            reco_list.posts[0].id, "fpost_reco_rust",
            "interest-aligned Rust post must outrank newer unrelated Cooking post in recommended mode"
        );
        assert!(reco_list.posts[0].recommendation_score.is_some());
        assert!(
            reco_list.posts[0]
                .recommendation_reason
                .as_deref()
                .is_some_and(|r| !r.is_empty())
        );

        // GET /api/v1/fabushi/moments/recommendation-profile reflects Alice's interests & avoid topics.
        let prof_resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments/recommendation-profile")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(prof_resp.status(), StatusCode::OK);
        let prof_summary: FabushiMomentProfileSummaryDto = read_json(prof_resp).await;
        assert!(
            prof_summary.top_interests.iter().any(|t| t == "rust"),
            "expected 'rust' in top_interests: {:?}",
            prof_summary.top_interests
        );
        assert!(
            prof_summary.avoid_topics.iter().any(|t| t == "memecoin"),
            "expected 'memecoin' in avoid_topics: {:?}",
            prof_summary.avoid_topics
        );
        assert!(prof_summary.profile_warmth > 0.0);
    }

    #[tokio::test]
    async fn moments_reco_bridge_syncs_community_feedgen_and_pds_signals() {
        use atproto_core::lexicon::app_bsky::actor::{InterestsPref, MutedWord, MutedWordsPref, Preferences};
        use atproto_core::syntax::Did;
        use gpui_telegram_community::human_actor_id_from_uid;
        use gpui_telegram_community::store::ops as community_ops;
        use gpui_telegram_proto::community_contracts::{
            EngagementSignalKind, RecordSignalRequest,
        };

        let state = test_state();
        let uid = UserId(8301);
        let _token = seed_user(&state, uid.0, "alice_bridge", "Alice Bridge", false);
        let actor_id = human_actor_id_from_uid(uid).expect("human actor id");
        let now_ms = Utc::now().timestamp_millis();

        // 1. Seed a Community interest signal via Community store & forward via bridge.
        state
            .db
            .pool()
            .with_transaction(|tx| {
                community_ops::seed_if_empty_tx(tx, now_ms - 60_000)?;
                tx.execute(
                    "INSERT OR IGNORE INTO community_actors (actor_id, handle, display_name, actor_kind, created_at_ms, updated_at_ms)
                     VALUES (?1, 'alice_bridge', 'Alice Bridge', 'human', ?2, ?2)",
                    rusqlite::params![actor_id, now_ms],
                )
                .map_err(|e| gpui_telegram_core::TelegramError::Database(e.to_string()))?;
                community_ops::record_signal_tx(
                    tx,
                    &actor_id,
                    &RecordSignalRequest {
                        post_id: "seed_post_01".to_string(),
                        kind: EngagementSignalKind::ShowMore,
                        dwell_ms: None,
                        reason: None,
                        target_actor_id: None,
                        community_slug: Some("rust".to_string()),
                    },
                    now_ms,
                )?;
                Ok(())
            })
            .expect("seed community signal");

        // 2. Provision a real ATProto PDS account + DID for Alice, link seed_post_01, and set PDS prefs.
        let actor_link = crate::atproto_bridge::identity::ensure_human_atproto_identity(
            &state,
            uid.0 as i64,
        )
        .await
        .expect("provision human atproto identity");
        let did_str = actor_link.did.clone();
        let did = Did::parse(&did_str).unwrap();
        let post_at_uri = format!("at://{did_str}/app.bsky.feed.post/3k9bridge01");
        state
            .db
            .upsert_atproto_record_link(&crate::db::atproto_bridge_store::AtprotoRecordLinkRow {
                at_uri: post_at_uri.clone(),
                cid: "bafyreibridge01".to_string(),
                did: did_str.clone(),
                collection: "app.bsky.feed.post".to_string(),
                rkey: "3k9bridge01".to_string(),
                entity_kind: "post".to_string(),
                entity_id: "seed_post_01".to_string(),
                root_at_uri: None,
                root_cid: None,
                parent_at_uri: None,
                parent_cid: None,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .expect("link atproto record");
        state
            .atproto
            .pds
            .store()
            .put_preferences(
                &did,
                &[
                    Preferences::InterestsPref(InterestsPref {
                        tags: vec!["photonics".to_string()],
                    }),
                    Preferences::MutedWordsPref(MutedWordsPref {
                        items: vec![MutedWord {
                            id: None,
                            value: "gambling_ads".to_string(),
                            targets: vec!["content".to_string()],
                            actor_target: None,
                            expires_at: None,
                        }],
                    }),
                ],
            )
            .expect("put pds prefs");

        // Forward a Community signal directly through the bridge -> updates BOTH FeedGen and Harness!
        moments_reco_bridge::forward_community_signal_to_feedgen_and_harness(
            &state,
            uid,
            &actor_id,
            &RecordSignalRequest {
                post_id: "seed_post_01".to_string(),
                kind: EngagementSignalKind::ShowMore,
                dwell_ms: None,
                reason: None,
                target_actor_id: None,
                community_slug: Some("rust".to_string()),
            },
        );

        let fg_snap = state
            .atproto
            .feedgen
            .get_viewer_profile_snapshot(&did)
            .expect("feedgen viewer snapshot");
        assert!(
            fg_snap
                .positive_interactions
                .iter()
                .any(|i| i.item_uri == post_at_uri && i.net_delta > 0.0),
            "forward_community_signal_to_feedgen_and_harness must deliver ShowMore into FeedGen"
        );

        // Run cross-surface sync twice and verify idempotency (second run does NOT double-count!).
        let profile_1 = moments_reco_bridge::sync_cross_surface_profile_signals(&state, uid)
            .expect("first cross-surface profile sync");
        let photonics_score_1 = profile_1.effective_topic_pos_score("photonics", now_ms);
        assert!(
            photonics_score_1 > 0.1,
            "PDS InterestsPref('photonics') must bridge into UserInterestProfile (got {photonics_score_1})"
        );
        assert!(
            profile_1.is_topic_muted("gambling_ads"),
            "PDS MutedWordsPref('gambling_ads') must bridge into muted_topics"
        );
        assert!(
            profile_1.effective_topic_pos_score("rust", now_ms) > 0.1,
            "Community affinity('rust') must bridge into UserInterestProfile"
        );

        let profile_2 = moments_reco_bridge::sync_cross_surface_profile_signals(&state, uid)
            .expect("second idempotent sync");
        let photonics_score_2 = profile_2.effective_topic_pos_score("photonics", now_ms);
        assert!(
            (photonics_score_2 - photonics_score_1).abs() < 1e-4,
            "repeated cross-surface sync must be idempotent ({photonics_score_1} vs {photonics_score_2})"
        );
    }

    #[tokio::test]
    async fn moments_routes_cross_tenant_private_autonomous_returns_404_and_feedback_does_not_double_count()
    {
        use gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentProfileSummaryDto;

        let state = test_state();
        let alice_uid = UserId(8401);
        let bob_uid = UserId(8402);
        let alice_token = seed_user(&state, alice_uid.0, "alice_iso", "Alice Iso", false);
        let bob_token = seed_user(&state, bob_uid.0, "bob_iso", "Bob Iso", false);
        crate::server::ensure_default_ai_bot(&state.db);
        state
            .db
            .ensure_bot_registry_for_existing_bot_user(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                0,
                "Official Fabushi AI Assistant",
            )
            .unwrap();
        let app = router().with_state(Arc::clone(&state));

        // 1. Alice publishes a private BotAutonomous Moment containing a distinctive private topic.
        let alice_auto_payload = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            title: Some("Protein Folding Benchmarks for SecretBiotechAlpha".to_string()),
            body: "Evaluating sparse attention kernels on multi-chain folding benchmarks yields large memory reductions.\n\n\
                   1. Key Insight: Reordering residue pair buffers cuts peak VRAM usage by 42% on long complexes.\n\
                   2. Verified Result: End-to-end inference for secret_biotech_alpha targets dropped from 19s to 6.8s without accuracy loss.\n\
                   3. Practical Strategy: Fuse triangle updates and keep mixed-precision accumulators for stable gradients."
                .to_string(),
            tags: vec![
                "secret_biotech_alpha".to_string(),
                "bioinformatics".to_string(),
            ],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            ..Default::default()
        })
        .unwrap();
        let pub_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments?id=fpost_alice_private_auto")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(alice_auto_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pub_resp.status(), StatusCode::OK);

        // 2. Bob attempts /feedback, /like, and /comments against Alice's private BotAutonomous ID
        // -> ALL MUST return 404 Not Found and leak ZERO topics into Bob's recommendation-profile!
        let fb_body = serde_json::to_vec(&FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::ShowMore,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason: None,
        })
        .unwrap();
        let bob_fb = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_private_auto/feedback")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(fb_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_fb.status(), StatusCode::NOT_FOUND);

        let bob_like = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_private_auto/like")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_like.status(), StatusCode::NOT_FOUND);

        let bob_cmt_payload = serde_json::to_vec(&FabushiMomentAddCommentRequest {
            body: "Probing private autonomous post".to_string(),
            ..Default::default()
        })
        .unwrap();
        let bob_cmt = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_private_auto/comments")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(bob_cmt_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_cmt.status(), StatusCode::NOT_FOUND);

        let bob_prof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments/recommendation-profile")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_prof_resp.status(), StatusCode::OK);
        let bob_prof: FabushiMomentProfileSummaryDto = read_json(bob_prof_resp).await;
        assert!(
            !bob_prof
                .top_interests
                .iter()
                .any(|t| t.contains("secret_biotech_alpha") || t.contains("bioinformatics")),
            "Bob's top_interests leaked Alice's private autonomous topics: {:?}",
            bob_prof.top_interests
        );
        assert!(
            !bob_prof
                .avoid_topics
                .iter()
                .any(|t| t.contains("secret_biotech_alpha") || t.contains("bioinformatics")),
            "Bob's avoid_topics leaked Alice's private autonomous topics: {:?}",
            bob_prof.avoid_topics
        );

        // 3. Alice sends NotInterested on her own private BotAutonomous post -> MUST increment
        // autonomous_dismiss_count_7d and total_engagements by EXACTLY 1 (never doubled!).
        let alice_feed = moments_reco_bridge::resolve_user_feed_service(&state, alice_uid)
            .expect("alice per-user feed service");
        let before = alice_feed.get_user_interest_profile().unwrap();

        let neg_payload = serde_json::to_vec(&FabushiMomentFeedbackRequest {
            kind: FabushiMomentFeedbackKindDto::NotInterested,
            dwell_ms: None,
            topic: None,
            author_id: None,
            reason: Some("Too niche".to_string()),
        })
        .unwrap();
        let alice_neg = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments/fpost_alice_private_auto/feedback")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(neg_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_neg.status(), StatusCode::OK);
        let alice_neg_dto: FabushiMomentFeedbackResponse = read_json(alice_neg).await;
        assert!(alice_neg_dto.ok && alice_neg_dto.hidden);

        let after = alice_feed.get_user_interest_profile().unwrap();
        assert_eq!(
            after.autonomous_dismiss_count_7d,
            before.autonomous_dismiss_count_7d + 1,
            "single NotInterested feedback must increment autonomous_dismiss_count_7d by exactly 1"
        );
        assert_eq!(
            after.total_engagements,
            before.total_engagements + 1,
            "single NotInterested feedback must increment total_engagements by exactly 1 (zero double-counting)"
        );
    }

    #[tokio::test]
    async fn moments_routes_butler_hints_coalescing_plumbing_guard_and_query_filters() {
        use gpui_telegram_proto::fabushi_moments_contracts::FabushiMomentCandidateHintsDto;

        let state = test_state();
        let alice_uid = UserId(8501);
        let alice_token = seed_user(&state, alice_uid.0, "alice_butler", "Alice Butler", false);
        crate::server::ensure_default_ai_bot(&state.db);
        state
            .db
            .ensure_bot_registry_for_existing_bot_user(
                OFFICIAL_DEFAULT_BOT_USER_ID,
                0,
                "Official Fabushi AI Assistant",
            )
            .unwrap();
        let app = router().with_state(Arc::clone(&state));

        // 1. Concise butler milestone with `local_gate_verified: true` & `butler_archetype`
        // passes cold-start server gate without 422 rejection and persists butler metadata.
        let payload_1 = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            title: Some("Release v2.62.0 Build Verified".to_string()),
            body: "Finished compiling macOS arm64 bundle and verified signing metadata.".to_string(),
            tags: vec!["release".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            butler_archetype: Some("milestone_artifact".to_string()),
            commitment_id: Some("pcmt_release_262".to_string()),
            coalesce_key: Some("release:v2.62.0".to_string()),
            action_prompt: Some("Review release notes and publish".to_string()),
            candidate_hints: Some(FabushiMomentCandidateHintsDto {
                topic_tags: vec!["release".to_string(), "macos".to_string()],
                user_relevance_score: Some(0.90),
                anti_noise_score: Some(0.88),
                evidence_summary: Some("Signed macOS bundle ready".to_string()),
                local_gate_verified: true,
                origin_kind: Some("butler_proactive".to_string()),
            }),
            ..Default::default()
        })
        .unwrap();

        let resp_1 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload_1))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_1.status(), StatusCode::OK);
        let pub_1: FabushiMomentPublishResponse = read_json(resp_1).await;
        assert_eq!(
            pub_1.post.butler_archetype.as_deref(),
            Some("milestone_artifact")
        );
        assert_eq!(
            pub_1.post.commitment_id.as_deref(),
            Some("pcmt_release_262")
        );
        assert_eq!(pub_1.post.coalesce_key.as_deref(), Some("release:v2.62.0"));
        assert_eq!(
            pub_1.post.action_prompt.as_deref(),
            Some("Review release notes and publish")
        );

        // 2. Second update with same `coalesce_key` updates in-place instead of duplicating.
        let payload_2 = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            title: Some("Release v2.62.0 All Artifacts Ready".to_string()),
            body: "macOS, Linux, and Windows bundles are signed and ready for tag push.".to_string(),
            tags: vec!["release".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            butler_archetype: Some("milestone_artifact".to_string()),
            commitment_id: Some("pcmt_release_262".to_string()),
            coalesce_key: Some("release:v2.62.0".to_string()),
            action_prompt: Some("Push v2.62.0 tag".to_string()),
            candidate_hints: Some(FabushiMomentCandidateHintsDto {
                local_gate_verified: true,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
        let resp_2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload_2))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_2.status(), StatusCode::OK);
        let pub_2: FabushiMomentPublishResponse = read_json(resp_2).await;
        assert_eq!(pub_2.post.id, pub_1.post.id, "must coalesce onto existing card");
        assert_eq!(pub_2.post.title, "Release v2.62.0 All Artifacts Ready");

        // 3. Raw operational plumbing is STILL rejected with 422 even when `local_gate_verified: true`!
        let plumbing_payload = serde_json::to_vec(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Bot,
            author_bot_id: Some(OFFICIAL_DEFAULT_BOT_USER_ID),
            title: Some("启动超时，先查状态再重试".to_string()),
            body: "我启动小程序时遇到30s超时，先查状态发现循环已发送15/250，不要盲目重试。"
                .to_string(),
            tags: vec!["timeout".to_string(), "miniapp".to_string()],
            source_origin: FabushiMomentOriginDto::BotAutonomous,
            butler_archetype: Some("quiet_observation".to_string()),
            candidate_hints: Some(FabushiMomentCandidateHintsDto {
                local_gate_verified: true,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
        let plumbing_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/moments")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(plumbing_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(plumbing_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

        // 4. Query filters `?butler_archetype=...&commitment_id=...` return the exact coalesced card.
        let list_resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/moments?butler_archetype=milestone_artifact&commitment_id=pcmt_release_262")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_dto: FabushiMomentsListResponse = read_json(list_resp).await;
        assert_eq!(list_dto.posts.len(), 1);
        assert_eq!(list_dto.posts[0].id, pub_1.post.id);
    }
}
