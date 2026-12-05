use crate::db::social_store::CallSignalOutcome;
use crate::routes::{check_active_membership, err_resp, map_telegram_err, parse_json_object};
use crate::server::{AppState, AuthBearer};
use crate::webrtc::signaling_hub::generate_turn_token;
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use gpui_telegram_core::types::{ChatId, UserId};
use gpui_telegram_proto::contracts::{CallInviteRequest, CallRecordDto, CallSignalRequest};
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_webrtc::signaling::SignalingFrame;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

pub async fn stickers_sets(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_sticker_sets(auth.user_id) {
        Ok(sets) => (StatusCode::OK, Json(json!({ "sets": sets }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn stickers_create_set(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let short_name = payload
        .get("short_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if short_name.len() < 3
        || short_name.len() > 64
        || !short_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_short_name",
            "short_name must be 3..=64 ASCII alphanumeric/underscore chars",
        );
    }
    let title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if title.is_empty() || title.chars().count() > 64 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_title",
            "title must be 1..=64 characters",
        );
    }
    let is_animated = payload
        .get("is_animated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_video = payload
        .get("is_video")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let Some(arr) = payload.get("stickers").and_then(|v| v.as_array()) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_stickers",
            "stickers array (1..=120) is required",
        );
    };
    if arr.is_empty() || arr.len() > 120 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_stickers",
            "stickers must contain 1..=120 entries",
        );
    }
    let mut parsed_stickers = Vec::with_capacity(arr.len());
    for s in arr {
        let emoji = s
            .get("emoji")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let file_id = s
            .get("file_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let lottie_json = s
            .get("lottie_json")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if emoji.is_empty()
            || (file_id.is_empty() && lottie_json.as_deref().unwrap_or("").trim().is_empty())
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_sticker",
                "Each sticker requires emoji and file_id or lottie_json",
            );
        }
        let mime_type = s
            .get("mime_type")
            .and_then(|v| v.as_str())
            .unwrap_or(if is_video {
                "video/webm"
            } else if is_animated {
                "application/x-tgsticker"
            } else {
                "image/webp"
            })
            .to_string();
        let width = s.get("width").and_then(|v| v.as_u64()).unwrap_or(512) as u32;
        let height = s.get("height").and_then(|v| v.as_u64()).unwrap_or(512) as u32;
        if !file_id.is_empty()
            && !state
                .db
                .user_can_access_media(auth.user_id, file_id)
                .unwrap_or(false)
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "You do not have access to the referenced sticker media",
            );
        }
        let eff_fid = if file_id.is_empty() {
            format!("lottie_{}", Uuid::new_v4().simple())
        } else {
            file_id.to_string()
        };
        parsed_stickers.push((
            emoji.to_string(),
            eff_fid,
            mime_type,
            width,
            height,
            lottie_json,
        ));
    }
    match state.db.create_sticker_set(
        auth.user_id,
        short_name,
        title,
        is_animated,
        is_video,
        &parsed_stickers,
    ) {
        Ok(set) => (StatusCode::CREATED, Json(set)).into_response(),
        Err(gpui_telegram_core::error::TelegramError::Validation(m))
            if m.contains("already exists") =>
        {
            err_resp(StatusCode::CONFLICT, "short_name_taken", &m)
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn stickers_install(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(set_id): Path<String>,
    body: Bytes,
) -> Response {
    let install = if body.is_empty() {
        true
    } else {
        serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("install")
                    .or_else(|| v.get("installed"))
                    .and_then(|b| b.as_bool())
            })
            .unwrap_or(true)
    };
    match state.db.install_sticker_set(auth.user_id, &set_id, install) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "set_id": set_id, "installed": install, "success": true })),
        )
            .into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "sticker_set_not_found",
            "Sticker set not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn gifs_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let file_id = payload
        .get("file_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if file_id.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_file_id",
            "file_id is required",
        );
    }
    if !state
        .db
        .user_can_access_media(auth.user_id, file_id)
        .unwrap_or(false)
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "You do not have access to the referenced GIF media",
        );
    }
    let title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("GIF");
    let tags = match payload.get("tags") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    let width = payload.get("width").and_then(|v| v.as_u64()).unwrap_or(320) as u32;
    let height = payload
        .get("height")
        .and_then(|v| v.as_u64())
        .unwrap_or(240) as u32;
    let mime_type = payload
        .get("mime_type")
        .and_then(|v| v.as_str())
        .unwrap_or("video/mp4");
    let preview_file_id = payload.get("preview_file_id").and_then(|v| v.as_str());
    if let Some(pfid) = preview_file_id.map(str::trim).filter(|s| !s.is_empty()) {
        if !state
            .db
            .user_can_access_media(auth.user_id, pfid)
            .unwrap_or(false)
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "You do not have access to the referenced GIF preview media",
            );
        }
    }
    match state.db.create_gif(
        title,
        &tags,
        file_id,
        width,
        height,
        mime_type,
        preview_file_id,
    ) {
        Ok(gif) => (StatusCode::CREATED, Json(gif)).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn gifs_search(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query = q.get("q").map(String::as_str).unwrap_or("");
    let limit = q
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(24)
        .clamp(1, 50);
    match state.db.search_gifs(query, limit) {
        Ok(gifs) => (
            StatusCode::OK,
            Json(json!({ "query": query, "gifs": gifs })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn stories_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_active_stories(auth.user_id) {
        Ok(stories) => (StatusCode::OK, Json(json!({ "stories": stories }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

fn extract_u64_array(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Vec<u64> {
    let mut out = Vec::new();
    for key in keys {
        if let Some(arr) = obj.get(*key).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(id) = item.as_u64() {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
    }
    out
}

fn normalize_story_privacy_mode(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "everyone" | "everybody" | "public" => Some("everyone"),
        "contacts" => Some("contacts"),
        "close_friends" => Some("close_friends"),
        "selected_users" | "selected_contacts" | "allowlist" => Some("selected_users"),
        "nobody" | "private" => Some("nobody"),
        _ => None,
    }
}

pub async fn stories_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let media_id = payload
        .get("media_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let media_url = payload.get("media_url").and_then(|v| v.as_str());
    if media_id.is_none() && media_url.is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_media",
            "media_id or media_url is required for story",
        );
    }
    if let Some(mid) = media_id {
        if !state
            .db
            .user_can_access_media(auth.user_id, mid)
            .unwrap_or(false)
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "You do not have access to the referenced story media",
            );
        }
    }
    let media_type = payload
        .get("media_type")
        .and_then(|v| v.as_str())
        .unwrap_or("photo");
    let caption = payload.get("caption").and_then(|v| v.as_str());

    let mut allow_ids = payload
        .as_object()
        .map(|obj| {
            extract_u64_array(
                obj,
                &[
                    "allow_user_ids",
                    "allowed_user_ids",
                    "selected_user_ids",
                    "close_friend_ids",
                ],
            )
        })
        .unwrap_or_default();
    let mut deny_ids = payload
        .as_object()
        .map(|obj| extract_u64_array(obj, &["deny_user_ids", "excluded_user_ids"]))
        .unwrap_or_default();

    let (mode_str, had_obj) = match payload.get("privacy") {
        None | Some(Value::Null) => ("contacts", false),
        Some(Value::String(s)) => match normalize_story_privacy_mode(s) {
            Some(m) => (m, false),
            None => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_privacy",
                    "Unknown story privacy mode",
                );
            }
        },
        Some(Value::Object(obj)) => {
            let raw_mode = obj
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("contacts");
            let Some(m) = normalize_story_privacy_mode(raw_mode) else {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_privacy",
                    "Unknown story privacy mode",
                );
            };
            for id in extract_u64_array(
                obj,
                &[
                    "allow_user_ids",
                    "allowed_user_ids",
                    "selected_user_ids",
                    "close_friend_ids",
                ],
            ) {
                if !allow_ids.contains(&id) {
                    allow_ids.push(id);
                }
            }
            for id in extract_u64_array(obj, &["deny_user_ids", "excluded_user_ids"]) {
                if !deny_ids.contains(&id) {
                    deny_ids.push(id);
                }
            }
            (m, true)
        }
        Some(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_privacy",
                "privacy must be a string or object",
            );
        }
    };

    let privacy_storage = if had_obj || !allow_ids.is_empty() || !deny_ids.is_empty() {
        serde_json::to_string(
            &json!({ "mode": mode_str, "allow_user_ids": allow_ids, "deny_user_ids": deny_ids, }),
        )
        .unwrap_or_else(|_| mode_str.to_string())
    } else {
        mode_str.to_string()
    };

    let ttl_secs = payload
        .get("ttl_hours")
        .and_then(|v| v.as_i64())
        .unwrap_or(24)
        .clamp(1, 48)
        * 3600;
    match state.db.create_story(
        auth.user_id,
        media_id,
        media_url,
        media_type,
        caption,
        &privacy_storage,
        ttl_secs,
    ) {
        Ok(story) => {
            let mut recipients = std::collections::HashSet::new();
            recipients.insert(auth.user_id.0);
            if let Ok(contacts) = state.db.list_contacts(auth.user_id) {
                for c in contacts {
                    if state
                        .db
                        .can_viewer_see_story(&story.story_id, UserId(c.user_id))
                        .unwrap_or(false)
                    {
                        recipients.insert(c.user_id);
                    }
                }
            }
            for uid in allow_ids {
                if state
                    .db
                    .can_viewer_see_story(&story.story_id, UserId(uid))
                    .unwrap_or(false)
                {
                    recipients.insert(uid);
                }
            }
            let frame = WsServerFrame::Update(UpdateEvent::StoryUpdated {
                story: story.clone(),
            });
            for uid in recipients {
                state
                    .gateway_hub
                    .broadcast_to_user(UserId(uid), frame.clone());
            }
            (StatusCode::CREATED, Json(story)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn stories_view(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(story_id): Path<String>,
    body: Bytes,
) -> Response {
    let reaction = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("reaction").and_then(|s| s.as_str()).map(String::from))
    };
    match state
        .db
        .view_story(&story_id, auth.user_id, reaction.as_deref())
    {
        Ok(views) => (
            StatusCode::OK,
            Json(json!({ "story_id": story_id, "views_count": views })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn stories_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(story_id): Path<String>,
) -> Response {
    match state.db.delete_story(&story_id, auth.user_id) {
        Ok(true) => {
            let deleted_sentinel = gpui_telegram_proto::contracts::StoryDto {
                story_id: story_id.clone(),
                user_id: auth.user_id.0,
                username: None,
                first_name: String::new(),
                media_id: None,
                media_type: "photo".to_string(),
                caption: None,
                privacy: "nobody".to_string(),
                views_count: 0,
                is_viewed: true,
                created_at_ms: 0,
                expires_at_ms: 0,
            };
            let frame = WsServerFrame::Update(UpdateEvent::StoryUpdated {
                story: deleted_sentinel,
            });
            state
                .gateway_hub
                .broadcast_to_user(auth.user_id, frame.clone());
            if let Ok(contacts) = state.db.list_contacts(auth.user_id) {
                for c in contacts {
                    state
                        .gateway_hub
                        .broadcast_to_user(UserId(c.user_id), frame.clone());
                }
            }
            (
                StatusCode::OK,
                Json(json!({ "deleted": true, "story_id": story_id })),
            )
                .into_response()
        }
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Story not found or not owned by user",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn calls_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_calls_for_user(auth.user_id) {
        Ok(calls) => (StatusCode::OK, Json(json!({ "calls": calls }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn resolve_call_peer_from_chat(
    state: &AppState,
    caller_id: UserId,
    chat_id: ChatId,
) -> Result<(crate::db::schema::UserRecord, crate::db::schema::ChatRecord), Response> {
    let (chat, _, _) = check_active_membership(state, chat_id, caller_id)?;
    let members = state.db.get_chat_members(chat_id).unwrap_or_default();
    let mut peer_candidates = Vec::new();
    for member_id in members {
        if member_id != caller_id {
            if let Ok(Some(u)) = state.db.get_user(member_id) {
                peer_candidates.push(u);
            }
        }
    }
    if peer_candidates.is_empty() && crate::server::is_welcome_bot_chat(chat_id) {
        if let Ok(Some(bot)) = state.db.get_user(UserId(777_000)) {
            peer_candidates.push(bot);
        }
    }
    let peer = peer_candidates
        .iter()
        .find(|u| u.is_bot)
        .cloned()
        .or_else(|| peer_candidates.into_iter().next())
        .ok_or_else(|| {
            err_resp(
                StatusCode::NOT_FOUND,
                "user_not_found",
                "Callee user not found",
            )
        })?;
    Ok((peer, chat))
}

pub async fn calls_invite(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CallInviteRequest>,
) -> Response {
    if req.callee_id == auth.user_id.0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_callee",
            "Cannot call yourself",
        );
    }

    let mut resolved_chat = match req.chat_id {
        Some(cid) => state.db.get_chat(ChatId(cid)).ok().flatten(),
        None => None,
    };

    let target_user = match state.db.get_user(UserId(req.callee_id)) {
        Ok(Some(u)) => u,
        Ok(None) => {
            if let Some(cand_cid) = i64::try_from(req.callee_id)
                .ok()
                .filter(|_| req.callee_id > 0)
            {
                if let Ok(Some(_)) = state.db.get_chat(ChatId(cand_cid)) {
                    match resolve_call_peer_from_chat(&state, auth.user_id, ChatId(cand_cid)).await
                    {
                        Ok((peer, chat)) => {
                            resolved_chat = Some(chat);
                            peer
                        }
                        Err(resp) => return resp,
                    }
                } else if let Some(explicit_cid) = req.chat_id {
                    match resolve_call_peer_from_chat(&state, auth.user_id, ChatId(explicit_cid))
                        .await
                    {
                        Ok((peer, chat)) => {
                            resolved_chat = Some(chat);
                            peer
                        }
                        Err(resp) => return resp,
                    }
                } else {
                    return err_resp(
                        StatusCode::NOT_FOUND,
                        "user_not_found",
                        "Callee user not found",
                    );
                }
            } else if let Some(explicit_cid) = req.chat_id {
                match resolve_call_peer_from_chat(&state, auth.user_id, ChatId(explicit_cid)).await
                {
                    Ok((peer, chat)) => {
                        resolved_chat = Some(chat);
                        peer
                    }
                    Err(resp) => return resp,
                }
            } else {
                return err_resp(
                    StatusCode::NOT_FOUND,
                    "user_not_found",
                    "Callee user not found",
                );
            }
        }
        Err(e) => return map_telegram_err(e),
    };

    if target_user.user_id == auth.user_id {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_callee",
            "Cannot call yourself",
        );
    }
    if state
        .db
        .is_user_blocked(target_user.user_id, auth.user_id)
        .unwrap_or(false)
        || state
            .db
            .is_user_blocked(auth.user_id, target_user.user_id)
            .unwrap_or(false)
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "user_is_blocked",
            "Cannot initiate a call with a blocked user",
        );
    }

    if !target_user.is_bot
        && !crate::routes::privacy::evaluate_privacy_rule(
            &state.db,
            target_user.user_id,
            auth.user_id,
            crate::routes::privacy::PrivacyCategory::Calls,
        )
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "privacy_restricted",
            "Callee's privacy settings forbid incoming calls from this user",
        );
    }

    let resolved_chat_id = resolved_chat
        .as_ref()
        .map(|c| c.chat_id)
        .or(req.chat_id.map(ChatId));
    let is_ai_bot = target_user.is_bot
        || resolved_chat
            .as_ref()
            .is_some_and(|c| c.chat_type == 4 || crate::server::is_welcome_bot_chat(c.chat_id));

    let call_id = format!("call_{}", Uuid::new_v4().simple());
    let now_ms = Utc::now().timestamp_millis();
    let initial_state = if is_ai_bot { "active" } else { "ringing" };
    let rec = CallRecordDto {
        call_id: call_id.clone(),
        caller_id: auth.user_id.0,
        callee_id: target_user.user_id.0,
        is_video: req.is_video,
        state: initial_state.into(),
        duration_secs: 0,
        rating: None,
        started_at_ms: now_ms,
        ended_at_ms: None,
    };
    if let Err(e) = state.db.save_call(&rec, resolved_chat_id) {
        return map_telegram_err(e);
    }

    if is_ai_bot {
        let talk_session_id = format!("talk_{}_{}", auth.user_id.0, Uuid::new_v4().simple());
        let (talk_state, talk_generation, talk_signal_seq) = {
            let mut sessions = state.talk_sessions.write();
            let coord = sessions
                .entry(talk_session_id.clone())
                .or_insert_with(gpui_telegram_agent::TalkCoordinator::new);
            coord.session_id = talk_session_id.clone();
            coord.generation = coord.generation.saturating_add(1);
            coord.signal_seq = coord.signal_seq.saturating_add(1);
            coord.state = gpui_telegram_agent::TalkSessionState::Listening;
            (coord.state, coord.generation, coord.signal_seq)
        };
        state
            .user_active_talk_sessions
            .write()
            .insert(auth.user_id, talk_session_id.clone());
        let transcript_seed = json!([
            {
                "role": "system",
                "mode": "ai_talk",
                "call_id": call_id,
                "chat_id": resolved_chat_id.map(|c| c.0),
                "bot_id": target_user.user_id.0,
                "bot_name": target_user.first_name,
                "is_video": req.is_video,
                "started_at_ms": now_ms
            }
        ]);
        let _ = state.db.upsert_talk_session(
            &talk_session_id,
            auth.user_id.0,
            "listening",
            &transcript_seed,
            now_ms,
        );
        let tap_chat = resolved_chat_id.unwrap_or(ChatId(target_user.user_id.0 as i64));
        let ai_tap = Arc::new(gpui_telegram_webrtc::media::DefaultAiMediaTap::new(
            48_000, 1, 0.05,
        ));
        state.signaling_hub.join_sfu_room(tap_chat, auth.user_id);
        state
            .signaling_hub
            .join_sfu_room(tap_chat, target_user.user_id);
        state.signaling_hub.attach_ai_tap(tap_chat, ai_tap);
        let ev = WsServerFrame::Update(UpdateEvent::CallUpdated {
            call_id: call_id.clone(),
            state: "active".into(),
            signal: None,
        });
        state
            .gateway_hub
            .broadcast_to_user(auth.user_id, ev.clone());
        state.gateway_hub.broadcast_to_user(target_user.user_id, ev);
        return (
            StatusCode::CREATED,
            Json(json!({
                "call_id": call_id,
                "caller_id": auth.user_id.0,
                "callee_id": target_user.user_id.0,
                "chat_id": resolved_chat_id.map(|c| c.0),
                "is_video": req.is_video,
                "state": "active",
                "status": "active",
                "duration_secs": 0,
                "rating": Value::Null,
                "started_at_ms": now_ms,
                "ended_at_ms": Value::Null,
                "mode": "ai_talk",
                "is_bot": true,
                "bot_name": target_user.first_name,
                "talk_session_id": talk_session_id,
                "talk_state": talk_state,
                "talk_generation": talk_generation,
                "talk_signal_seq": talk_signal_seq,
            })),
        )
            .into_response();
    }

    let frame = SignalingFrame::Invite {
        call_id: call_id.clone(),
        from_user: auth.user_id,
        to_user: target_user.user_id,
        is_video: req.is_video,
    };
    let _ = state
        .signaling_hub
        .dispatch_frame(auth.user_id, frame)
        .await;
    let ev = WsServerFrame::Update(UpdateEvent::CallUpdated {
        call_id: call_id.clone(),
        state: "ringing".into(),
        signal: None,
    });
    state
        .gateway_hub
        .broadcast_to_user(target_user.user_id, ev.clone());
    state.gateway_hub.broadcast_to_user(auth.user_id, ev);
    (
        StatusCode::CREATED,
        Json(json!({
            "call_id": call_id,
            "caller_id": auth.user_id.0,
            "callee_id": target_user.user_id.0,
            "chat_id": resolved_chat_id.map(|c| c.0),
            "is_video": req.is_video,
            "state": "ringing",
            "status": "invited",
            "duration_secs": 0,
            "rating": Value::Null,
            "started_at_ms": now_ms,
            "ended_at_ms": Value::Null,
            "mode": "rtc",
        })),
    )
        .into_response()
}

pub async fn calls_signal(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CallSignalRequest>,
) -> Response {
    let st = req.signal_type.to_ascii_lowercase();
    let frame = match st.as_str() {
        "ringing" => SignalingFrame::Ringing {
            call_id: req.call_id.clone(),
        },
        "accept" => SignalingFrame::Accept {
            call_id: req.call_id.clone(),
        },
        "offer" => {
            if req.sdp.as_deref().unwrap_or("").trim().is_empty() {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    "sdp is required for offer",
                );
            }
            SignalingFrame::Offer {
                call_id: req.call_id.clone(),
                sdp: req.sdp.clone().unwrap_or_default(),
            }
        }
        "answer" => {
            if req.sdp.as_deref().unwrap_or("").trim().is_empty() {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    "sdp is required for answer",
                );
            }
            SignalingFrame::Answer {
                call_id: req.call_id.clone(),
                sdp: req.sdp.clone().unwrap_or_default(),
            }
        }
        "ice_candidate" | "ice" => {
            if req.candidate.as_deref().unwrap_or("").trim().is_empty() {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_payload",
                    "candidate is required for ice_candidate",
                );
            }
            let sdp_mline_index = match req.sdp_mline_index {
                Some(i) => match u16::try_from(i) {
                    Ok(idx) => Some(idx),
                    Err(_) => {
                        return err_resp(
                            StatusCode::BAD_REQUEST,
                            "invalid_payload",
                            "sdp_mline_index must fit in u16",
                        );
                    }
                },
                None => None,
            };
            SignalingFrame::IceCandidate {
                call_id: req.call_id.clone(),
                candidate: req.candidate.clone().unwrap_or_default(),
                sdp_mid: req.sdp_mid.clone(),
                sdp_mline_index,
            }
        }
        "hangup" | "end" | "decline" => SignalingFrame::Hangup {
            call_id: req.call_id.clone(),
            reason: req.reason.clone().unwrap_or_else(|| "hangup".into()),
        },
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_signal",
                "Unsupported WebRTC signal_type",
            );
        }
    };

    let updated = match state.db.apply_call_signal(
        &req.call_id,
        auth.user_id.0,
        &st,
        Utc::now().timestamp_millis(),
    ) {
        Ok(CallSignalOutcome::Applied(c)) => c,
        Ok(CallSignalOutcome::NotFound) => {
            return err_resp(StatusCode::NOT_FOUND, "not_found", "Call not found");
        }
        Ok(CallSignalOutcome::Forbidden(msg)) => {
            return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
        }
        Ok(CallSignalOutcome::Conflict { code, message }) => {
            return err_resp(StatusCode::CONFLICT, code, message);
        }
        Err(e) => return map_telegram_err(e),
    };

    if let Err(err) = state
        .signaling_hub
        .dispatch_frame(auth.user_id, frame)
        .await
    {
        match err {
            gpui_telegram_core::error::TelegramError::PermissionDenied(msg) => {
                return err_resp(StatusCode::FORBIDDEN, "forbidden", &msg);
            }
            other => {
                tracing::debug!(call_id = %req.call_id, signal_type = %st, error = %other, "SignalingHub dispatch_frame non-fatal fallback");
            }
        }
    }

    let peer = if updated.caller_id == auth.user_id.0 {
        UserId(updated.callee_id)
    } else {
        UserId(updated.caller_id)
    };
    state.gateway_hub.broadcast_to_user(
        peer,
        WsServerFrame::Update(UpdateEvent::CallUpdated {
            call_id: req.call_id.clone(),
            state: updated.state.clone(),
            signal: Some(req.clone()),
        }),
    );
    (StatusCode::OK, Json(json!({ "call_id": req.call_id, "user_id": auth.user_id.0, "status": "relayed", "call": updated }))).into_response()
}

async fn apply_call_lifecycle_alias(
    auth: AuthBearer,
    state: Arc<AppState>,
    body: Bytes,
    action: &str,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let call_id = match payload
        .get("call_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_payload",
                "call_id is required",
            );
        }
    };
    let reason = payload
        .get("reason")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let updated = match state.db.apply_call_signal(
        &call_id,
        auth.user_id.0,
        action,
        Utc::now().timestamp_millis(),
    ) {
        Ok(CallSignalOutcome::Applied(c)) => c,
        Ok(CallSignalOutcome::NotFound) => {
            return err_resp(StatusCode::NOT_FOUND, "not_found", "Call not found");
        }
        Ok(CallSignalOutcome::Forbidden(msg)) => {
            return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
        }
        Ok(CallSignalOutcome::Conflict { code, message }) => {
            return err_resp(StatusCode::CONFLICT, code, message);
        }
        Err(e) => return map_telegram_err(e),
    };

    let frame = match action {
        "accept" => SignalingFrame::Accept {
            call_id: call_id.clone(),
        },
        _ => SignalingFrame::Hangup {
            call_id: call_id.clone(),
            reason: reason.clone().unwrap_or_else(|| action.to_string()),
        },
    };
    if let Err(err) = state
        .signaling_hub
        .dispatch_frame(auth.user_id, frame)
        .await
    {
        tracing::debug!(
            call_id = %call_id,
            action = %action,
            error = %err,
            "SignalingHub dispatch_frame non-fatal fallback on call lifecycle alias"
        );
    }

    let peer = if updated.caller_id == auth.user_id.0 {
        UserId(updated.callee_id)
    } else {
        UserId(updated.caller_id)
    };
    let signal_req = CallSignalRequest {
        call_id: call_id.clone(),
        signal_type: action.to_string(),
        sdp: None,
        candidate: None,
        sdp_mid: None,
        sdp_mline_index: None,
        reason,
    };
    state.gateway_hub.broadcast_to_user(
        peer,
        WsServerFrame::Update(UpdateEvent::CallUpdated {
            call_id,
            state: updated.state.clone(),
            signal: Some(signal_req),
        }),
    );

    (StatusCode::OK, Json(updated)).into_response()
}

pub async fn calls_accept(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    apply_call_lifecycle_alias(auth, state, body, "accept").await
}

pub async fn calls_decline(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    apply_call_lifecycle_alias(auth, state, body, "decline").await
}

pub async fn calls_hangup(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    apply_call_lifecycle_alias(auth, state, body, "hangup").await
}

pub async fn calls_rate(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(call_id): Path<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rating = match payload
        .get("rating")
        .and_then(|v| v.as_u64())
        .filter(|&r| (1..=5).contains(&r))
    {
        Some(r) => r as u8,
        None => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_rating",
                "rating must be between 1 and 5",
            );
        }
    };
    let feedback = payload.get("feedback").and_then(|v| v.as_str());

    let call = match state.db.get_call(&call_id) {
        Ok(Some(c)) => c,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Call not found"),
        Err(e) => return map_telegram_err(e),
    };
    if call.caller_id != auth.user_id.0 && call.callee_id != auth.user_id.0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller did not participate in this call",
        );
    }

    match state
        .db
        .update_call_state_and_rating(&call_id, None, None, Some(rating), feedback)
    {
        Ok(Some(c)) => (StatusCode::OK, Json(c)).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Call not found"),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn webrtc_turn_credentials_clean(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    if state.config.turn_enabled() {
        let mut uris = state.config.stun_urls.clone();
        uris.extend(state.config.turn_urls.iter().cloned());
        let secret = state.config.turn_secret.as_deref().unwrap_or("");
        let token = generate_turn_token(auth.user_id, secret, uris, 12);
        (
            StatusCode::OK,
            Json(json!({
                "turn_enabled": true,
                "urls": token.uris,
                "uris": token.uris,
                "username": token.username,
                "credential": token.credential,
                "ttl_seconds": 43200,
                "expires_at": token.expires_at.to_rfc3339(),
            })),
        )
            .into_response()
    } else {
        let uris = state.config.stun_urls.clone();
        (
            StatusCode::OK,
            Json(json!({
                "turn_enabled": false,
                "urls": uris,
                "uris": uris,
                "username": "",
                "credential": "",
                "ttl_seconds": 0,
                "expires_at": Value::Null,
            })),
        )
            .into_response()
    }
}
