//! Canonical HTTP routes for Fabushi Code Scenes ("动态 · 代码场景" / `/api/v1/fabushi/scenes/*`).
//!
//! Public guest-readable feed (`GET /api/v1/fabushi/scenes`, `/bundle`, `/comments`,
//! `/vendor/{file}`) paired with `AuthBearer`-gated publishing (`POST /api/v1/fabushi/scenes`),
//! host-verified Bot/Human actor attribution, likes, bookmarks, comments, and owner deletion.

use std::sync::Arc;

use axum::{
    Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    handler::Handler,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use fabushi_harness::scenes::{
    resolve_vendor_three_asset, sanitize_scene_slug, validate_scene_html_bundle,
    validate_scene_resource_url,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CreateCodeSceneRequest, CreateSceneCommentRequest, DEFAULT_SCENE_ASPECT_RATIO,
    DEFAULT_SCENE_AUTHOR_KIND, DeleteCodeSceneResponse, MAX_SCENE_COMMENT_CHARS,
    MAX_SCENE_CONTROLS_HINT_CHARS, MAX_SCENE_DESCRIPTION_CHARS, MAX_SCENE_SUBTITLE_CHARS,
    MAX_SCENE_TAG_CHARS, MAX_SCENE_TAGS, MAX_SCENE_TECH_STACK, MAX_SCENE_TITLE_CHARS,
    SceneCommentMutationResponse, SceneCommentsResponse, SceneMutationResponse, ScenesListQuery,
    ScenesListResponse,
};

use crate::db::miniapp_store::BOTFATHER_USER_ID;
use crate::db::moments_store::{OFFICIAL_DEFAULT_BOT_USER_ID, extract_server_media_id};
use crate::db::scenes_store::NewCodeSceneInput;
use crate::routes::hermes::caller_is_admin;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer, OptionalAuthBearer};

/// Maximum JSON request body size for publishing a code scene (3 MiB to hold up to 2 MiB HTML + JSON escaping).
const MAX_SCENE_PUBLISH_BODY_BYTES: usize = 3 * 1024 * 1024;
const MAX_SCENE_COMMENT_BODY_BYTES: usize = 16 * 1024;
const MAX_AUTHOR_NAME_CHARS: usize = 120;
const MAX_AVATAR_SHAPE_CHARS: usize = 48;

/// Builds the Axum router mounting all canonical `/api/v1/fabushi/scenes/*` routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/fabushi/scenes",
            get(scenes_list).post(
                scenes_create.layer(DefaultBodyLimit::max(MAX_SCENE_PUBLISH_BODY_BYTES)),
            ),
        )
        .route(
            "/api/v1/fabushi/scenes/vendor/{file}",
            get(scenes_vendor_asset),
        )
        .route(
            "/api/v1/fabushi/scenes/{id}",
            get(scenes_get).delete(scenes_delete),
        )
        .route("/api/v1/fabushi/scenes/{id}/bundle", get(scenes_bundle))
        .route("/api/v1/fabushi/scenes/{id}/like", post(scenes_toggle_like))
        .route(
            "/api/v1/fabushi/scenes/{id}/bookmark",
            post(scenes_toggle_bookmark),
        )
        .route("/api/v1/fabushi/scenes/{id}/view", post(scenes_record_view))
        .route(
            "/api/v1/fabushi/scenes/{id}/comments",
            get(scenes_comments_list).post(
                scenes_comments_create.layer(DefaultBodyLimit::max(MAX_SCENE_COMMENT_BODY_BYTES)),
            ),
        )
}

struct VerifiedSceneAuthor {
    author_name: String,
    author_handle: String,
    author_actor_id: String,
    author_kind: String,
    author_bot_id: Option<i64>,
    author_avatar_shape: Option<String>,
    author_avatar_color: Option<String>,
    author_avatar_url: Option<String>,
}

fn first_non_empty(candidates: &[Option<&str>]) -> Option<String> {
    candidates
        .iter()
        .flatten()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

fn normalize_handle(raw: Option<&str>, fallback: String) -> String {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) => format!("@{}", u.trim_start_matches('@')),
        None => fallback,
    }
}

fn ensure_caller_can_reference_media(
    state: &AppState,
    caller_uid: UserId,
    url: Option<&str>,
    field_name: &str,
) -> Result<(), Response> {
    let Some(media_id) = url.and_then(extract_server_media_id) else {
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

fn validate_optional_scene_url(
    state: &AppState,
    caller_uid: UserId,
    raw: Option<&str>,
    field_name: &str,
    err_code: &str,
) -> Result<Option<String>, Response> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let valid = validate_scene_resource_url(trimmed, field_name)
        .map_err(|msg| err_resp(StatusCode::BAD_REQUEST, err_code, &msg))?;
    ensure_caller_can_reference_media(state, caller_uid, Some(&valid), field_name)?;
    Ok(Some(valid))
}

fn resolve_verified_human_author(state: &AppState, user_id: UserId) -> VerifiedSceneAuthor {
    let uid = user_id.0;
    let actor_id = format!("user:{uid}");
    let user_rec = state.db.get_user(user_id).ok().flatten();
    let saved_profile = state.db.get_moment_profile(&actor_id).ok().flatten();

    let (author_name, author_handle) =
        if let Ok(Some(contact)) = state.db.miniapp_get_user_contact_row(user_id) {
            let display = format!(
                "{} {}",
                contact.first_name.trim(),
                contact.last_name.as_deref().unwrap_or("").trim()
            )
            .trim()
            .to_string();
            let name = first_non_empty(&[
                (!display.is_empty()).then_some(display.as_str()),
                contact.username.as_deref(),
                saved_profile.as_ref().map(|p| p.display_name.as_str()),
            ])
            .unwrap_or_else(|| format!("Creator {uid}"));
            let handle = normalize_handle(contact.username.as_deref(), format!("@user_{uid}"));
            (name, handle)
        } else {
            let user_display = user_rec.as_ref().map(|u| {
                format!(
                    "{} {}",
                    u.first_name.trim(),
                    u.last_name.as_deref().unwrap_or("").trim()
                )
                .trim()
                .to_string()
            });
            let name = first_non_empty(&[
                user_display.as_deref(),
                user_rec.as_ref().and_then(|u| u.username.as_deref()),
                saved_profile.as_ref().map(|p| p.display_name.as_str()),
            ])
            .unwrap_or_else(|| format!("Creator {uid}"));
            let handle = normalize_handle(
                user_rec.as_ref().and_then(|u| u.username.as_deref()),
                format!("@user_{uid}"),
            );
            (name, handle)
        };

    let author_avatar_url = user_rec
        .as_ref()
        .and_then(|u| u.profile_photo_file_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|fid| format!("/api/v1/media/{fid}"))
        .or_else(|| saved_profile.as_ref().and_then(|p| p.avatar_url.clone()));
    let author_avatar_color = saved_profile
        .and_then(|p| p.avatar_color)
        .filter(|c| !c.trim().is_empty())
        .or_else(|| Some("#6366F1".to_string()));

    VerifiedSceneAuthor {
        author_name: author_name.chars().take(MAX_AUTHOR_NAME_CHARS).collect(),
        author_handle,
        author_actor_id: actor_id,
        author_kind: DEFAULT_SCENE_AUTHOR_KIND.to_string(),
        author_bot_id: None,
        author_avatar_shape: None,
        author_avatar_color,
        author_avatar_url,
    }
}

/// Resolves and verifies the acting Human or owned-Bot author strictly from authenticated state,
/// matching `routes/fabushi_moments.rs::resolve_verified_actor` and rejecting spoofed/unowned
/// `author_bot_id` claims with HTTP 403 Forbidden.
fn resolve_verified_scene_author(
    state: &AppState,
    caller_uid: UserId,
    req: &CreateCodeSceneRequest,
) -> Result<VerifiedSceneAuthor, Response> {
    let caller_i64 = caller_uid.0 as i64;
    let is_admin = caller_is_admin(state, caller_uid);
    let kind_wants_bot = req
        .author_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|k| k.eq_ignore_ascii_case("bot") || k.eq_ignore_ascii_case("agent"));

    if req.author_bot_id.is_some() || kind_wants_bot {
        let Some(bot_id) = req.author_bot_id.filter(|&id| id > 0) else {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_bot_id",
                "A positive author_bot_id is required when publishing a code scene as a bot",
            ));
        };

        let is_official_default_bot = bot_id == OFFICIAL_DEFAULT_BOT_USER_ID;
        let actor_id = format!("bot:{bot_id}");
        let db_bot = state
            .db
            .get_bot_by_user_id(bot_id)
            .map_err(map_telegram_err)?;
        let runtime_bot = state.fabushi_bots.get_by_user_id(bot_id);
        let bot_user = state
            .db
            .get_user(UserId(bot_id as u64))
            .map_err(map_telegram_err)?;
        let fallback_shape = req
            .author_avatar_shape
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_AVATAR_SHAPE_CHARS).collect::<String>());

        if let Some(ref rec) = db_bot {
            if rec.owner_user_id != caller_i64 && !is_admin && !is_official_default_bot {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller does not own this bot",
                ));
            }
            let rt_prof = runtime_bot.as_ref().map(|inst| inst.profile());
            let saved_profile = state
                .db
                .get_moment_profile_for_viewer(&actor_id, caller_i64)
                .map_err(map_telegram_err)?;
            let author_name = first_non_empty(&[
                Some(rec.display_name.as_str()),
                rt_prof.as_ref().map(|p| p.name.as_str()),
                bot_user.as_ref().map(|u| u.first_name.as_str()),
                Some(rec.username.as_str()),
            ])
            .unwrap_or_else(|| {
                if is_official_default_bot {
                    "Fabushi AI".to_string()
                } else {
                    format!("Bot {bot_id}")
                }
            });
            let author_handle = normalize_handle(
                Some(rec.username.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| bot_user.as_ref().and_then(|u| u.username.as_deref())),
                format!("@bot_{bot_id}"),
            );
            let author_avatar_shape = first_non_empty(&[
                Some(rec.avatar_shape.as_str()),
                rt_prof.as_ref().map(|p| p.avatar_shape.as_str()),
                fallback_shape.as_deref(),
            ]);
            let author_avatar_color = first_non_empty(&[
                Some(rec.avatar_color.as_str()),
                rt_prof.as_ref().map(|p| p.avatar_color.as_str()),
                saved_profile
                    .as_ref()
                    .and_then(|p| p.avatar_color.as_deref()),
            ])
            .or_else(|| Some("#6366F1".to_string()));
            let user_photo_url = bot_user
                .as_ref()
                .and_then(|u| u.profile_photo_file_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|fid| format!("/api/v1/media/{fid}"));
            let author_avatar_url = match user_photo_url {
                Some(url) => Some(url),
                None => validate_optional_scene_url(
                    state,
                    caller_uid,
                    req.author_avatar_url.as_deref(),
                    "author_avatar_url",
                    "invalid_author_avatar_url",
                )?
                .or_else(|| saved_profile.and_then(|p| p.avatar_url)),
            };
            return Ok(VerifiedSceneAuthor {
                author_name: author_name.chars().take(MAX_AUTHOR_NAME_CHARS).collect(),
                author_handle,
                author_actor_id: actor_id,
                author_kind: "bot".to_string(),
                author_bot_id: Some(bot_id),
                author_avatar_shape,
                author_avatar_color,
                author_avatar_url,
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
            let saved_profile = state
                .db
                .get_moment_profile_for_viewer(&actor_id, caller_i64)
                .map_err(map_telegram_err)?;
            let author_name = first_non_empty(&[
                Some(prof.name.as_str()),
                bot_user.as_ref().map(|u| u.first_name.as_str()),
            ])
            .unwrap_or_else(|| {
                if is_official_default_bot {
                    "Fabushi AI".to_string()
                } else {
                    format!("Bot {bot_id}")
                }
            });
            let author_handle = normalize_handle(
                bot_user.as_ref().and_then(|u| u.username.as_deref()),
                format!("@bot_{bot_id}"),
            );
            let author_avatar_shape =
                first_non_empty(&[Some(prof.avatar_shape.as_str()), fallback_shape.as_deref()]);
            let author_avatar_color = first_non_empty(&[
                Some(prof.avatar_color.as_str()),
                saved_profile
                    .as_ref()
                    .and_then(|p| p.avatar_color.as_deref()),
            ])
            .or_else(|| Some("#6366F1".to_string()));
            let author_avatar_url = validate_optional_scene_url(
                state,
                caller_uid,
                req.author_avatar_url.as_deref(),
                "author_avatar_url",
                "invalid_author_avatar_url",
            )?
            .or_else(|| saved_profile.and_then(|p| p.avatar_url));
            return Ok(VerifiedSceneAuthor {
                author_name: author_name.chars().take(MAX_AUTHOR_NAME_CHARS).collect(),
                author_handle,
                author_actor_id: actor_id,
                author_kind: "bot".to_string(),
                author_bot_id: Some(bot_id),
                author_avatar_shape,
                author_avatar_color,
                author_avatar_url,
            });
        }

        // Unregistered desktop-local bot: block restricted system bots, human accounts, and
        // bot actor IDs already claimed by another user.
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
            let existing_owner = state
                .db
                .get_scene_actor_owner(&actor_id)
                .map_err(map_telegram_err)?
                .or(state
                    .db
                    .get_moment_actor_owner(&actor_id)
                    .map_err(map_telegram_err)?)
                .or(state
                    .db
                    .get_shop_seller_owner(&actor_id)
                    .map_err(map_telegram_err)?);
            if let Some(existing_owner) = existing_owner {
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
        let author_name = first_non_empty(&[
            saved_profile.as_ref().map(|p| p.display_name.as_str()),
            bot_user.as_ref().map(|u| u.first_name.as_str()),
        ])
        .unwrap_or_else(|| {
            if is_official_default_bot {
                "Fabushi AI".to_string()
            } else {
                format!("Bot {bot_id}")
            }
        });
        let author_handle = normalize_handle(
            bot_user.as_ref().and_then(|u| u.username.as_deref()),
            if is_official_default_bot {
                "@fabushi_ai".to_string()
            } else {
                format!("@bot_{bot_id}")
            },
        );
        let author_avatar_shape = first_non_empty(&[
            fallback_shape.as_deref(),
            saved_profile
                .as_ref()
                .and_then(|p| p.avatar_shape.as_deref()),
        ]);
        let author_avatar_color = first_non_empty(&[saved_profile
            .as_ref()
            .and_then(|p| p.avatar_color.as_deref())])
        .or_else(|| Some("#6366F1".to_string()));
        let user_photo_url = bot_user
            .as_ref()
            .and_then(|u| u.profile_photo_file_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| format!("/api/v1/media/{fid}"));
        let author_avatar_url = match validate_optional_scene_url(
            state,
            caller_uid,
            req.author_avatar_url.as_deref(),
            "author_avatar_url",
            "invalid_author_avatar_url",
        )? {
            Some(url) => Some(url),
            None => user_photo_url.or_else(|| saved_profile.and_then(|p| p.avatar_url)),
        };

        return Ok(VerifiedSceneAuthor {
            author_name: author_name.chars().take(MAX_AUTHOR_NAME_CHARS).collect(),
            author_handle,
            author_actor_id: actor_id,
            author_kind: "bot".to_string(),
            author_bot_id: Some(bot_id),
            author_avatar_shape,
            author_avatar_color,
            author_avatar_url,
        });
    }

    Ok(resolve_verified_human_author(state, caller_uid))
}

fn clean_string_list(raw: &[String], max_items: usize, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        if out.len() >= max_items {
            break;
        }
        let cleaned: String = item
            .trim()
            .trim_start_matches('#')
            .chars()
            .take(max_chars)
            .collect();
        if !cleaned.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(&cleaned)) {
            out.push(cleaned);
        }
    }
    out
}

fn uid_i64(user_id: UserId) -> i64 {
    user_id.0 as i64
}

/// `GET /api/v1/fabushi/scenes`
async fn scenes_list(
    State(state): State<Arc<AppState>>,
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    Query(query): Query<ScenesListQuery>,
) -> Response {
    let viewer_uid = opt_auth.map(|a| uid_i64(a.user_id));
    let state_bg = Arc::clone(&state);
    match tokio::task::spawn_blocking(move || state_bg.db.list_code_scenes(&query, viewer_uid)).await
    {
        Ok(Ok((scenes, total))) => Json(ScenesListResponse { scenes, total }).into_response(),
        Ok(Err(err)) => map_telegram_err(err),
        Err(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene_list_failed",
            "Code scenes list task failed",
        ),
    }
}

/// `GET /api/v1/fabushi/scenes/{id}`
async fn scenes_get(
    State(state): State<Arc<AppState>>,
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    Path(scene_id): Path<String>,
) -> Response {
    let viewer_uid = opt_auth.map(|a| uid_i64(a.user_id));
    let state_bg = Arc::clone(&state);
    match tokio::task::spawn_blocking(move || state_bg.db.get_code_scene(&scene_id, viewer_uid))
        .await
    {
        Ok(Ok(Some(scene))) => Json(SceneMutationResponse { scene }).into_response(),
        Ok(Ok(None)) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Ok(Err(err)) => map_telegram_err(err),
        Err(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene_get_failed",
            "Code scene lookup task failed",
        ),
    }
}

/// `GET /api/v1/fabushi/scenes/{id}/bundle`
async fn scenes_bundle(
    State(state): State<Arc<AppState>>,
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    Path(scene_id): Path<String>,
    req_headers: axum::http::HeaderMap,
) -> Response {
    let viewer_uid = opt_auth.map(|a| uid_i64(a.user_id));
    let state_bg = Arc::clone(&state);
    let loaded = tokio::task::spawn_blocking(move || {
        state_bg
            .db
            .get_code_scene_html_bundle_for_viewer(&scene_id, viewer_uid)
    })
    .await;
    match loaded {
        Ok(Ok(Some((_slug, html)))) => {
            let digest = fabushi_harness::apps::package::sha256_hex(html.as_bytes());
            let etag = format!("\"scene-bundle-{}\"", &digest[..digest.len().min(24)]);
            let cache_control = if viewer_uid.is_some() {
                "private, max-age=300"
            } else {
                "public, max-age=300"
            };
            let matches_etag = req_headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|raw| {
                    raw.split(',').any(|cand| {
                        let c = cand
                            .trim()
                            .trim_start_matches("W/")
                            .trim_start_matches("w/")
                            .trim();
                        c == "*" || c == etag
                    })
                });
            if matches_etag {
                let mut resp = StatusCode::NOT_MODIFIED.into_response();
                let headers = resp.headers_mut();
                if let Ok(v) = HeaderValue::from_str(&etag) {
                    headers.insert(header::ETAG, v);
                }
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(cache_control),
                );
                return resp;
            }
            let mut resp = (StatusCode::OK, html).into_response();
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            if let Ok(v) = HeaderValue::from_str(&etag) {
                headers.insert(header::ETAG, v);
            }
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            resp
        }
        Ok(Ok(None)) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene bundle not found"),
        Ok(Err(err)) => map_telegram_err(err),
        Err(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene_bundle_failed",
            "Code scene bundle task failed",
        ),
    }
}

/// `GET /api/v1/fabushi/scenes/vendor/{file}`
/// Serves offline Three.js r180 vendor files (`three.module.js`, `three.module.min.js`,
/// `three.core.min.js`, `three.core.js`).
async fn scenes_vendor_asset(Path(file): Path<String>) -> Response {
    let Some(bytes) = resolve_vendor_three_asset(&file) else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Vendor asset not found");
    };
    let mut resp = (StatusCode::OK, bytes.to_vec()).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

/// `POST /api/v1/fabushi/scenes`
async fn scenes_create(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Json(req): Json<CreateCodeSceneRequest>,
) -> Response {
    let title = req.title.trim();
    if title.is_empty() || title.chars().count() > MAX_SCENE_TITLE_CHARS {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_title",
            "Scene title must be 1..=96 characters",
        );
    }
    let subtitle: String = req
        .subtitle
        .trim()
        .chars()
        .take(MAX_SCENE_SUBTITLE_CHARS)
        .collect();
    let description: String = req
        .description
        .trim()
        .chars()
        .take(MAX_SCENE_DESCRIPTION_CHARS)
        .collect();
    let controls_hint: String = req
        .controls_hint
        .trim()
        .chars()
        .take(MAX_SCENE_CONTROLS_HINT_CHARS)
        .collect();

    let html_bundle = match validate_scene_html_bundle(&req.html_bundle) {
        Ok(h) => h,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_html_bundle", &msg),
    };

    let video_url = match validate_optional_scene_url(
        &state,
        auth.user_id,
        req.video_url.as_deref(),
        "video_url",
        "invalid_video_url",
    ) {
        Ok(url) => url,
        Err(resp) => return resp,
    };
    let cover_image_url = match validate_optional_scene_url(
        &state,
        auth.user_id,
        req.cover_image_url.as_deref(),
        "cover_image_url",
        "invalid_cover_image_url",
    ) {
        Ok(url) => url,
        Err(resp) => return resp,
    };
    let source_repo_url = match validate_optional_scene_url(
        &state,
        auth.user_id,
        req.source_repo_url.as_deref(),
        "source_repo_url",
        "invalid_source_repo_url",
    ) {
        Ok(url) => url,
        Err(resp) => return resp,
    };

    let author = match resolve_verified_scene_author(&state, auth.user_id, &req) {
        Ok(a) => a,
        Err(resp) => return resp,
    };

    let slug = sanitize_scene_slug(
        req.slug
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(title),
    );
    let aspect_ratio = match req.aspect_ratio.trim() {
        "9:16" => "9:16".to_string(),
        "1:1" => "1:1".to_string(),
        "16:9" => "16:9".to_string(),
        _ => DEFAULT_SCENE_ASPECT_RATIO.to_string(),
    };
    let tags = clean_string_list(&req.tags, MAX_SCENE_TAGS, MAX_SCENE_TAG_CHARS);
    let tech_stack = clean_string_list(&req.tech_stack, MAX_SCENE_TECH_STACK, 48);

    let mut urls = Vec::new();
    for opt in [&source_repo_url, &video_url, &cover_image_url] {
        if let Some(u) = opt {
            urls.push(u.clone());
        }
    }
    let html_snippet: String = html_bundle.chars().take(24_000).collect();
    let submission = fabushi_harness::moderation::ModerationSubmission {
        domain: gpui_telegram_proto::ModerationContentDomain::CodeScene,
        target_id: slug.clone(),
        visibility: req.visibility,
        author_user_id: Some(uid_i64(auth.user_id)),
        title: title.to_string(),
        summary_or_body: if subtitle.trim().is_empty() {
            description.clone()
        } else {
            format!("{subtitle}\n\n{description}")
        },
        urls,
        artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
            name: "scene.html".to_string(),
            content: html_snippet,
        }],
        metadata_json: Some(serde_json::json!({
            "slug": slug,
            "runtime_kind": req.runtime_kind.as_str(),
            "tags": tags,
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

    let input = NewCodeSceneInput {
        owner_user_id: uid_i64(auth.user_id),
        author_name: author.author_name,
        author_handle: author.author_handle,
        author_actor_id: author.author_actor_id,
        author_kind: author.author_kind,
        author_bot_id: author.author_bot_id,
        author_avatar_shape: author.author_avatar_shape,
        author_avatar_color: author.author_avatar_color,
        author_avatar_url: author.author_avatar_url,
        slug,
        title: title.to_string(),
        subtitle,
        description,
        runtime_kind: req.runtime_kind,
        aspect_ratio,
        duration_secs: req.duration_secs.min(3600),
        tags,
        controls_hint,
        tech_stack,
        source_repo_url,
        video_url,
        cover_image_url,
        html_bundle,
        visibility: req.visibility,
        moderation_status: verdict.outcome.as_str().to_string(),
        moderation_summary: Some(mod_outcome.summary_text()),
        moderation_model: Some(verdict.model_id.clone()),
        moderation_sha256: Some(verdict.content_sha256.clone()),
    };

    match state.db.create_code_scene(&input) {
        Ok(scene) => (StatusCode::CREATED, Json(SceneMutationResponse { scene })).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/scenes/{id}/like`
async fn scenes_toggle_like(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(scene_id): Path<String>,
) -> Response {
    match state
        .db
        .toggle_code_scene_like(&scene_id, uid_i64(auth.user_id))
    {
        Ok(Some(eng)) => Json(eng).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/scenes/{id}/bookmark`
async fn scenes_toggle_bookmark(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(scene_id): Path<String>,
) -> Response {
    match state
        .db
        .toggle_code_scene_bookmark(&scene_id, uid_i64(auth.user_id))
    {
        Ok(Some(eng)) => Json(eng).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/scenes/{id}/view`
async fn scenes_record_view(
    State(state): State<Arc<AppState>>,
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    Path(scene_id): Path<String>,
) -> Response {
    let viewer_uid = opt_auth.map(|a| uid_i64(a.user_id));
    match state.db.record_code_scene_view(&scene_id, viewer_uid) {
        Ok(Some(eng)) => Json(eng).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Err(err) => map_telegram_err(err),
    }
}

/// `GET /api/v1/fabushi/scenes/{id}/comments`
async fn scenes_comments_list(
    State(state): State<Arc<AppState>>,
    OptionalAuthBearer(opt_auth): OptionalAuthBearer,
    Path(scene_id): Path<String>,
) -> Response {
    let viewer_uid = opt_auth.map(|a| uid_i64(a.user_id));
    let state_bg = Arc::clone(&state);
    match tokio::task::spawn_blocking(move || {
        state_bg
            .db
            .list_code_scene_comments_for_viewer(&scene_id, viewer_uid)
    })
    .await
    {
        Ok(Ok(Some((comments, total)))) => {
            Json(SceneCommentsResponse { comments, total }).into_response()
        }
        Ok(Ok(None)) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Ok(Err(err)) => map_telegram_err(err),
        Err(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene_comments_failed",
            "Code scene comments task failed",
        ),
    }
}

/// `POST /api/v1/fabushi/scenes/{id}/comments`
async fn scenes_comments_create(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(scene_id): Path<String>,
    Json(req): Json<CreateSceneCommentRequest>,
) -> Response {
    let body = req.body.trim();
    if body.is_empty() || body.chars().count() > MAX_SCENE_COMMENT_CHARS {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_comment",
            "Comment must be 1..=500 characters",
        );
    }
    let author = resolve_verified_human_author(&state, auth.user_id);
    match state.db.create_code_scene_comment(
        &scene_id,
        uid_i64(auth.user_id),
        &author.author_name,
        &author.author_handle,
        &author.author_actor_id,
        body,
    ) {
        Ok(Some((comment, comments_count))) => (
            StatusCode::CREATED,
            Json(SceneCommentMutationResponse {
                comment,
                comments_count,
            }),
        )
            .into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Err(err) => map_telegram_err(err),
    }
}

/// `DELETE /api/v1/fabushi/scenes/{id}`
async fn scenes_delete(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(scene_id): Path<String>,
) -> Response {
    let is_admin = caller_is_admin(&state, auth.user_id);
    match state
        .db
        .delete_code_scene(&scene_id, uid_i64(auth.user_id), is_admin)
    {
        Ok(Some(deleted_id)) => Json(DeleteCodeSceneResponse {
            deleted: true,
            scene_id: deleted_id,
        })
        .into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Code scene not found"),
        Err(err) => map_telegram_err(err),
    }
}

/// Maximum size for `assets/market_worlds/manifest.json` (4 MiB).
const MAX_WORLDS_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// Builds the Axum router mounting read-only `.fworld` v2 delivery routes:
/// - `GET /api/v1/fabushi/worlds/manifest`
/// - `GET /api/v1/fabushi/worlds/{slug}`
pub fn worlds_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/worlds/manifest", get(worlds_manifest))
        .route("/api/v1/fabushi/worlds/{slug}", get(worlds_download))
}

fn etag_matches(req_headers: &axum::http::HeaderMap, etag: &str) -> bool {
    req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',').any(|cand| {
                let c = cand
                    .trim()
                    .trim_start_matches("W/")
                    .trim_start_matches("w/")
                    .trim();
                c == "*" || c == etag
            })
        })
}

fn read_contained_world_file(
    worlds_dir: &std::path::Path,
    file_name: &str,
    max_bytes: u64,
) -> Result<Option<(Vec<u8>, String)>, String> {
    let Ok(canon_dir) = std::fs::canonicalize(worlds_dir) else {
        return Ok(None);
    };
    let target = canon_dir.join(file_name);
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat world asset failed: {e}")),
    };
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "world asset exceeds maximum allowed size ({} > {max_bytes})",
            meta.len()
        ));
    }
    let canon_target = std::fs::canonicalize(&target)
        .map_err(|e| format!("canonicalize world asset failed: {e}"))?;
    if !canon_target.starts_with(&canon_dir) {
        return Err("world asset escaped market_worlds root".to_string());
    }
    let bytes = std::fs::read(&canon_target)
        .map_err(|e| format!("read world asset failed: {e}"))?;
    let sha256 = fabushi_harness::apps::package::sha256_hex(&bytes);
    Ok(Some((bytes, sha256)))
}

/// `GET /api/v1/fabushi/worlds/manifest`
/// Serves compiled `.fworld` manifest JSON with strong `ETag`/`304` and `x-fabushi-fworld-sha256`.
async fn worlds_manifest(
    State(state): State<Arc<AppState>>,
    req_headers: axum::http::HeaderMap,
) -> Response {
    let Some(worlds_dir) = state
        .market_worlds_dir
        .clone()
        .or_else(|| crate::server::resolve_market_worlds_dir(state.config.is_in_memory()))
    else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Worlds manifest not found");
    };

    let loaded = tokio::task::spawn_blocking(move || {
        read_contained_world_file(&worlds_dir, "manifest.json", MAX_WORLDS_MANIFEST_BYTES)
    })
    .await;

    match loaded {
        Ok(Ok(Some((bytes, sha256)))) => {
            let etag = format!("\"fworld-manifest-{}\"", &sha256[..sha256.len().min(32)]);
            if etag_matches(&req_headers, &etag) {
                let mut resp = StatusCode::NOT_MODIFIED.into_response();
                let headers = resp.headers_mut();
                if let Ok(v) = HeaderValue::from_str(&etag) {
                    headers.insert(header::ETAG, v);
                }
                if let Ok(v) = HeaderValue::from_str(&sha256) {
                    headers.insert(
                        axum::http::HeaderName::from_static("x-fabushi-fworld-sha256"),
                        v,
                    );
                }
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=300"),
                );
                return resp;
            }
            let mut resp = (StatusCode::OK, bytes).into_response();
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            if let Ok(v) = HeaderValue::from_str(&etag) {
                headers.insert(header::ETAG, v);
            }
            if let Ok(v) = HeaderValue::from_str(&sha256) {
                headers.insert(
                    axum::http::HeaderName::from_static("x-fabushi-fworld-sha256"),
                    v,
                );
            }
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=300"),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            resp
        }
        Ok(Ok(None)) => err_resp(StatusCode::NOT_FOUND, "not_found", "Worlds manifest not found"),
        Ok(Err(msg)) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "worlds_manifest_failed", &msg),
        Err(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "worlds_manifest_failed",
            "Worlds manifest task failed",
        ),
    }
}

/// `GET /api/v1/fabushi/worlds/{slug}`
/// Streams a compiled `.fworld` v2 archive with strong `ETag`/`304`, `x-fabushi-fworld-sha256`,
/// path-traversal sanitization, and `public, max-age=31536000, immutable` caching.
async fn worlds_download(
    State(state): State<Arc<AppState>>,
    Path(raw_slug): Path<String>,
    req_headers: axum::http::HeaderMap,
) -> Response {
    let trimmed = raw_slug.trim();
    let stripped = trimmed.strip_suffix(".fworld").unwrap_or(trimmed);
    let clean_slug = match fabushi_harness::fworld::validate_fworld_slug(stripped) {
        Ok(s) => s,
        Err(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_world_slug",
                "Invalid .fworld slug",
            );
        }
    };

    let Some(worlds_dir) = state
        .market_worlds_dir
        .clone()
        .or_else(|| crate::server::resolve_market_worlds_dir(state.config.is_in_memory()))
    else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "World bundle not found");
    };

    let file_name = format!("{clean_slug}.fworld");
    let max_bytes = fabushi_harness::fworld::FBWORLD_MAX_COMPRESSED_BYTES as u64;
    let loaded = tokio::task::spawn_blocking(move || {
        read_contained_world_file(&worlds_dir, &file_name, max_bytes)
    })
    .await;

    match loaded {
        Ok(Ok(Some((bytes, sha256)))) => {
            let etag = format!("\"fworld-{sha256}\"");
            if etag_matches(&req_headers, &etag) {
                let mut resp = StatusCode::NOT_MODIFIED.into_response();
                let headers = resp.headers_mut();
                if let Ok(v) = HeaderValue::from_str(&etag) {
                    headers.insert(header::ETAG, v);
                }
                if let Ok(v) = HeaderValue::from_str(&sha256) {
                    headers.insert(
                        axum::http::HeaderName::from_static("x-fabushi-fworld-sha256"),
                        v,
                    );
                }
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                );
                return resp;
            }
            let mut resp = (StatusCode::OK, bytes).into_response();
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            if let Ok(v) = HeaderValue::from_str(&etag) {
                headers.insert(header::ETAG, v);
            }
            if let Ok(v) = HeaderValue::from_str(&sha256) {
                headers.insert(
                    axum::http::HeaderName::from_static("x-fabushi-fworld-sha256"),
                    v,
                );
            }
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            resp
        }
        Ok(Ok(None)) => err_resp(StatusCode::NOT_FOUND, "not_found", "World bundle not found"),
        Ok(Err(msg)) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "worlds_download_failed", &msg),
        Err(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "worlds_download_failed",
            "World bundle read task failed",
        ),
    }
}

#[cfg(test)]
mod worlds_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use fabushi_harness::fworld::{
        FWorldBuildInput, FWorldMetaJson, OwnedFWorld, encode_fworld_zstd,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn worlds_routes_serve_manifest_and_fworld_with_etag_304_sha256_and_block_traversal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let worlds_dir = dir.path().join("market_worlds");
        std::fs::create_dir_all(&worlds_dir).expect("mkdir worlds");

        let mut input = FWorldBuildInput::default();
        input.meta = FWorldMetaJson {
            slug: "demo-slice".to_string(),
            app_id: "io.fabushi.showcase.demo-slice".to_string(),
            title: "Demo Slice".to_string(),
            ..FWorldMetaJson::default()
        };
        let fworld_bytes = encode_fworld_zstd(&input, 3).expect("encode .fworld");
        let expected_sha = fabushi_harness::apps::package::sha256_hex(&fworld_bytes);
        std::fs::write(worlds_dir.join("demo-slice.fworld"), &fworld_bytes).expect("write fworld");

        let manifest_json = serde_json::json!({
            "schema": "fabushi.market-worlds-manifest/v1",
            "version": 2,
            "worlds": [{
                "slug": "demo-slice",
                "app_id": "io.fabushi.showcase.demo-slice",
                "file": "demo-slice.fworld",
                "sha256": expected_sha,
                "size_bytes": fworld_bytes.len(),
            }]
        })
        .to_string();
        std::fs::write(worlds_dir.join("manifest.json"), &manifest_json).expect("write manifest");

        let mut cfg = crate::config::ServerConfig::default();
        cfg.database_url = ":memory:".to_string();
        cfg.media_storage_path = dir.path().join("media").to_string_lossy().to_string();
        let mut state = AppState::try_new(cfg).expect("AppState");
        state.market_worlds_dir = Some(worlds_dir);
        let app = crate::server::build_router_with_state(Arc::new(state));

        // 1. Manifest returns 200 + ETag + SHA256, then 304 on If-None-Match.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/fabushi/worlds/manifest")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let manifest_etag = resp
            .headers()
            .get(header::ETAG)
            .expect("manifest ETag")
            .to_str()
            .unwrap()
            .to_string();
        assert!(resp.headers().get("x-fabushi-fworld-sha256").is_some());

        let resp_304 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/fabushi/worlds/manifest")
                    .header(header::IF_NONE_MATCH, &manifest_etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED);

        // 2. Download `.fworld` returns 200 octet-stream + immutable cache + exact sha256 + valid FBWLD002.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/fabushi/worlds/demo-slice")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            resp.headers().get("x-fabushi-fworld-sha256").unwrap(),
            expected_sha.as_str()
        );
        let world_etag = resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let body = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let parsed = OwnedFWorld::from_zstd_bytes(&body, true).expect("parse streamed .fworld");
        assert_eq!(parsed.meta().slug, "demo-slice");

        // 3. Strong ETag returns 304 Not Modified.
        let resp_world_304 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/fabushi/worlds/demo-slice")
                    .header(header::IF_NONE_MATCH, &world_etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_world_304.status(), StatusCode::NOT_MODIFIED);

        // 4. Path traversal and invalid slugs are rejected with 400 Bad Request.
        for bad_uri in [
            "/api/v1/fabushi/worlds/..%2Fsecret",
            "/api/v1/fabushi/worlds/.hidden",
            "/api/v1/fabushi/worlds/bad.slug.name",
        ] {
            let bad = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri(bad_uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(bad.status(), StatusCode::BAD_REQUEST, "expected 400 for {bad_uri}");
        }

        // 5. Unknown valid slug returns honest 404 Not Found.
        let missing = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/v1/fabushi/worlds/does-not-exist")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
}
