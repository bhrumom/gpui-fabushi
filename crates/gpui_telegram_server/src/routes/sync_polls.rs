use crate::routes::{
    broadcast_chat_event, broadcast_chat_pts, check_active_membership, err_resp, map_telegram_err,
    parse_json_object,
};
use crate::server::{AppState, AuthBearer};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use gpui_telegram_core::types::{ChatId, MsgId, PeerId, TopicId};
use gpui_telegram_proto::contracts::{
    PollHttpResponse, ReactionHttpRequest, ReactionHttpResponse, ReadChatHttpResponse,
    VotePollHttpRequest,
};
use gpui_telegram_proto::message::{DeleteTombstone, MessageContent, MessageEntity};
use gpui_telegram_proto::sync::{
    PtsUpdate, ReadHistoryEvent, SyncGetDifferenceRequest, UpdateEvent,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

async fn edit_impl(
    state: &Arc<AppState>,
    auth: &AuthBearer,
    chat_id: i64,
    msg_id: i64,
    text: &str,
    entities: Vec<MessageEntity>,
    content_opt: Option<&Value>,
    reply_markup_opt: Option<&Value>,
    inline_keyboard_opt: Option<&Value>,
) -> Response {
    if chat_id <= 0 || msg_id <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            "Positive chat_id and message_id required",
        );
    }
    let content = if let Some(cval) = content_opt.filter(|v| !v.is_null()) {
        let normalized = crate::messaging::permissions::normalize_content_value(cval);
        let mut parsed: MessageContent = match serde_json::from_value(normalized) {
            Ok(c) => c,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_content",
                    &format!("Invalid content: {e}"),
                );
            }
        };
        if let MessageContent::Dice(ref mut d) = parsed {
            if !crate::messaging::permissions::is_supported_dice_emoji(&d.emoji) {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_dice",
                    "Unsupported dice emoji",
                );
            }
            d.value = crate::messaging::permissions::roll_server_dice_value(&d.emoji);
        }
        if let Err(resp) = crate::routes::messages::validate_msg_content(&parsed) {
            return resp;
        }
        parsed
    } else {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 4096 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_text",
                "Edited text must be 1..=4096 chars",
            );
        }
        if let Err(err) =
            gpui_telegram_proto::message::validate_message_entities(trimmed, &entities)
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_entities",
                &err.to_string(),
            );
        }
        MessageContent::Text {
            text: trimmed.to_string(),
            entities,
        }
    };
    let preview_text = crate::server::extract_message_content_text(&content);
    let (chat, member_opt, is_admin) =
        match check_active_membership(state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let msg = match state.db.get_message(ChatId(chat_id), MsgId(msg_id)) {
        Ok(Some(m)) if m.deleted_at_ms.is_none() => m,
        Ok(_) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Message not found"),
        Err(e) => return map_telegram_err(e),
    };
    if msg.sender_id != auth.user_id {
        let is_creator = chat.creator_id == auth.user_id;
        let has_edit_right = is_admin
            && (member_opt.as_ref().map(|m| m.admin_rights).unwrap_or(0)
                & crate::messaging::permissions::ADMIN_RIGHTS_EDIT_MESSAGES)
                != 0;
        let blocked_creator_target =
            !is_creator && msg.sender_id == chat.creator_id && chat.chat_type != 3;
        if (!is_creator && !has_edit_right) || blocked_creator_target {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Admin edit_messages permission required to edit another user's message",
            );
        }
    }
    let existing_is_encrypted = serde_json::from_str::<MessageContent>(&msg.content_json)
        .is_ok_and(|c| matches!(c, MessageContent::Encrypted(_)));
    let is_secret_chat = state
        .db
        .get_secret_chat(ChatId(chat_id))
        .ok()
        .flatten()
        .is_some();
    if (existing_is_encrypted || is_secret_chat) && !matches!(content, MessageContent::Encrypted(_))
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "e2ee_plaintext_forbidden",
            "Cannot replace an E2EE encrypted message or secret chat message with plaintext content",
        );
    }
    if let MessageContent::Encrypted(ref env) = content {
        if env.sender_user_id != auth.user_id.0 {
            return err_resp(
                StatusCode::FORBIDDEN,
                "e2ee_sender_mismatch",
                "EncryptedEnvelope sender_user_id must match authenticated user",
            );
        }
    }
    let before_json: Value = serde_json::from_str(&msg.content_json).unwrap_or(Value::Null);
    match state
        .message_pipeline
        .edit_message(ChatId(chat_id), MsgId(msg_id), content.clone())
    {
        Ok(pts_update) => {
            if reply_markup_opt.is_some() || inline_keyboard_opt.is_some() {
                let rm_str = reply_markup_opt
                    .filter(|v| !v.is_null())
                    .and_then(|v| serde_json::to_string(v).ok());
                let ikb_str = inline_keyboard_opt
                    .filter(|v| !v.is_null())
                    .and_then(|v| serde_json::to_string(v).ok());
                let _ = state.db.update_message_reply_markup(
                    ChatId(chat_id),
                    MsgId(msg_id),
                    rm_str.as_deref(),
                    ikb_str.as_deref(),
                );
            }
            if !matches!(content, MessageContent::Encrypted(_)) {
                state.search_indexer.index_message_nonblocking(
                    crate::search::schema::SearchDocument::new(
                        msg_id.to_string(),
                        chat_id.to_string(),
                        msg.sender_id.0.to_string(),
                        msg.date_ms,
                        preview_text.clone(),
                        crate::messaging::permissions::content_media_type(&content)
                            .map(str::to_string)
                            .or_else(|| msg.media_type.clone()),
                    ),
                );
                state.search_indexer.commit_nonblocking();
            }
            broadcast_chat_pts(state, ChatId(chat_id), pts_update.clone());
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "message_edited",
                Some(msg.sender_id),
                Some(MsgId(msg_id)),
                Some(&before_json),
                Some(&serde_json::to_value(&content).unwrap_or(Value::Null)),
            );
            let edited_at_ms = chrono::Utc::now().timestamp_millis();
            if !matches!(content, MessageContent::Encrypted(_)) {
                crate::routes::telegram_bot_api::record_edited_message_for_bots(
                    state,
                    ChatId(chat_id),
                    MsgId(msg_id),
                    auth.user_id,
                    &preview_text,
                    edited_at_ms,
                );
            }
            (StatusCode::OK, Json(json!({ "success": true, "chat_id": chat_id, "message_id": msg_id, "pts": pts_update.pts, "edited_at_ms": edited_at_ms, "text": preview_text, "content": content }))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn messages_edit_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let entities: Vec<MessageEntity> = payload
        .get("entities")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    edit_impl(
        &state,
        &auth,
        chat_id,
        msg_id,
        text,
        entities,
        payload.get("content"),
        payload.get("reply_markup"),
        payload
            .get("inline_keyboard")
            .or_else(|| payload.get("bot_keyboard")),
    )
    .await
}

pub async fn messages_edit_legacy(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = payload.get("chat_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let msg_id = payload
        .get("message_id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let entities: Vec<MessageEntity> = payload
        .get("entities")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    edit_impl(
        &state,
        &auth,
        chat_id,
        msg_id,
        text,
        entities,
        payload.get("content"),
        payload.get("reply_markup"),
        payload
            .get("inline_keyboard")
            .or_else(|| payload.get("bot_keyboard")),
    )
    .await
}

async fn delete_impl(
    state: &AppState,
    auth: &AuthBearer,
    chat_id: i64,
    ids: Vec<i64>,
    for_everyone: bool,
) -> Response {
    if chat_id <= 0 || ids.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_params",
            "Positive chat_id and message_ids required",
        );
    }
    let (chat, member_opt, is_admin) =
        match check_active_membership(state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let msg_ids: Vec<MsgId> = ids.iter().copied().map(MsgId).collect();

    if !for_everyone {
        let now_ms = chrono::Utc::now().timestamp_millis();
        match state
            .db
            .hide_messages_for_user(auth.user_id, ChatId(chat_id), &msg_ids, now_ms)
        {
            Ok(_) => {
                let tombstone = DeleteTombstone::new(PeerId::Chat(ChatId(chat_id)), msg_ids, false);
                state.gateway_hub.broadcast_to_user(
                    auth.user_id,
                    gpui_telegram_proto::ws::WsServerFrame::Update(UpdateEvent::DeleteMessages(
                        tombstone,
                    )),
                );
                return (
                    StatusCode::OK,
                    Json(json!({
                        "success": true,
                        "chat_id": chat_id,
                        "deleted_ids": ids,
                        "revoke": false,
                        "for_everyone": false,
                        "pts": chat.pts,
                    })),
                )
                    .into_response();
            }
            Err(e) => return map_telegram_err(e),
        }
    }

    let is_private_chat = matches!(chat.chat_type, 0 | 4 | 5);
    let is_creator = chat.creator_id == auth.user_id;
    let can_delete_others_for_everyone = is_private_chat
        || is_creator
        || (is_admin
            && (member_opt.as_ref().map(|m| m.admin_rights).unwrap_or(0)
                & crate::messaging::permissions::ADMIN_RIGHTS_DELETE_MESSAGES)
                != 0);
    let mut snapshots = Vec::new();
    for &id in &ids {
        if let Ok(Some(msg)) = state.db.get_message(ChatId(chat_id), MsgId(id)) {
            if msg.sender_id != auth.user_id && !can_delete_others_for_everyone {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Cannot delete another user's message for everyone",
                );
            }
            snapshots.push((msg.sender_id, MsgId(id), msg.content_json));
        }
    }
    let prev_pins = state
        .db
        .list_pinned_messages(ChatId(chat_id))
        .unwrap_or_default();
    let removed_pinned = prev_pins.iter().any(|pid| ids.contains(pid));
    match state
        .message_pipeline
        .delete_messages(ChatId(chat_id), msg_ids, true)
    {
        Ok(pts_update) => {
            for &id in &ids {
                state
                    .search_indexer
                    .delete_chat_message_nonblocking(chat_id.to_string(), id.to_string());
            }
            state.search_indexer.commit_nonblocking();
            broadcast_chat_pts(state, ChatId(chat_id), pts_update.clone());
            for (orig_sender, mid, content_raw) in snapshots {
                let before: Value = serde_json::from_str(&content_raw).unwrap_or(Value::Null);
                crate::messaging::permissions::record_admin_log_event(
                    &state.db,
                    &state.gateway_hub,
                    ChatId(chat_id),
                    auth.user_id,
                    "message_deleted",
                    Some(orig_sender),
                    Some(mid),
                    Some(&before),
                    None,
                );
            }
            if removed_pinned {
                let pinned_ids = state
                    .db
                    .list_pinned_messages(ChatId(chat_id))
                    .unwrap_or_default();
                broadcast_chat_event(
                    state,
                    ChatId(chat_id),
                    UpdateEvent::PinnedMessagesChanged {
                        chat_id: ChatId(chat_id),
                        pinned_ids: pinned_ids.into_iter().map(MsgId).collect(),
                    },
                );
            }
            (StatusCode::OK, Json(json!({ "success": true, "chat_id": chat_id, "deleted_ids": ids, "revoke": true, "for_everyone": true, "pts": pts_update.pts }))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn messages_delete_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let for_everyone = q
        .get("for_everyone")
        .or_else(|| q.get("revoke"))
        .map(|s| s != "false" && s != "0")
        .unwrap_or(true);
    delete_impl(&state, &auth, chat_id, vec![msg_id], for_everyone).await
}

pub async fn messages_delete_legacy(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = payload.get("chat_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let mut ids: Vec<i64> = payload
        .get("message_ids")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        if let Some(single) = payload.get("message_id").and_then(|v| v.as_i64()) {
            ids.push(single);
        }
    }
    let for_everyone = payload
        .get("for_everyone")
        .and_then(|v| v.as_bool())
        .or_else(|| payload.get("revoke").and_then(|v| v.as_bool()))
        .unwrap_or(true);
    delete_impl(&state, &auth, chat_id, ids, for_everyone).await
}

async fn reaction_impl(
    state: &Arc<AppState>,
    auth: &AuthBearer,
    chat_id: i64,
    msg_id: i64,
    emoji: &str,
    action: &str,
) -> Response {
    if emoji.trim().is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_emoji",
            "emoji is required",
        );
    }
    if let Err(r) = check_active_membership(state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let old_emojis: Vec<String> = state
        .db
        .list_message_reactions(ChatId(chat_id), MsgId(msg_id), auth.user_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.chosen)
        .map(|r| r.emoji)
        .collect();
    match state.db.toggle_reaction_atomic(
        ChatId(chat_id),
        MsgId(msg_id),
        auth.user_id,
        emoji.trim(),
        action,
    ) {
        Ok((pts, details, counts)) => {
            let new_emojis: Vec<String> = details
                .iter()
                .filter(|r| r.chosen)
                .map(|r| r.emoji.clone())
                .collect();
            let ev = UpdateEvent::ReactionUpdated(gpui_telegram_proto::sync::ReactionEvent::new(
                ChatId(chat_id),
                MsgId(msg_id),
                auth.user_id,
                counts.clone(),
            ));
            broadcast_chat_pts(
                state,
                ChatId(chat_id),
                PtsUpdate::new(
                    ChatId(chat_id),
                    pts,
                    1,
                    ev,
                    chrono::Utc::now().timestamp_millis(),
                ),
            );
            crate::routes::telegram_bot_api::record_message_reaction_for_bots(
                state,
                ChatId(chat_id),
                MsgId(msg_id),
                auth.user_id,
                &old_emojis,
                &new_emojis,
            );
            (
                StatusCode::OK,
                Json(ReactionHttpResponse {
                    success: true,
                    chat_id,
                    message_id: msg_id,
                    pts,
                    reactions: counts,
                    details,
                    status: None,
                    reactions_authoritative: true,
                }),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn messages_reaction_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    Json(req): Json<ReactionHttpRequest>,
) -> Response {
    reaction_impl(
        &state,
        &auth,
        chat_id,
        msg_id,
        &req.emoji,
        req.action.as_deref().unwrap_or("toggle"),
    )
    .await
}

pub async fn messages_reaction_legacy(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = payload.get("chat_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let msg_id = payload
        .get("message_id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let emoji = payload.get("emoji").and_then(|v| v.as_str()).unwrap_or("");
    let action = payload
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("toggle");
    reaction_impl(&state, &auth, chat_id, msg_id, emoji, action).await
}

pub async fn polls_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (c, m_opt, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    if state
        .db
        .get_secret_chat(ChatId(chat_id))
        .ok()
        .flatten()
        .is_some()
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "e2ee_plaintext_forbidden",
            "Unencrypted polls are forbidden in Secret Chats",
        );
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    if let Err(msg) = crate::messaging::permissions::check_channel_post_allowed(
        &c,
        auth.user_id,
        m_opt.as_ref(),
        is_admin,
    ) {
        return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
    }
    let topic_id = payload
        .get("topic_id")
        .and_then(|v| v.as_i64())
        .filter(|&t| t > 0);
    if let Err(msg) = crate::messaging::permissions::check_forum_topic_post_allowed(
        &state.db,
        ChatId(chat_id),
        topic_id.map(TopicId),
        is_admin,
    ) {
        return err_resp(StatusCode::FORBIDDEN, "topic_closed", msg);
    }
    let restrictions = crate::messaging::permissions::effective_member_restrictions(
        &state.db,
        &c,
        m_opt.as_ref(),
        is_admin,
        now_ms,
    );
    if (restrictions
        & (crate::messaging::permissions::RESTRICT_SEND_MESSAGES
            | crate::messaging::permissions::RESTRICT_SEND_POLLS))
        != 0
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "User is restricted from sending polls",
        );
    }
    if let Err(retry_after) =
        crate::messaging::permissions::check_slowmode(&state.db, &c, auth.user_id, is_admin, now_ms)
    {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "slowmode_wait", "retry_after": retry_after, "retry_after_seconds": retry_after })),
        ).into_response();
        if let Ok(hv) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert("Retry-After", hv);
        }
        return resp;
    }
    if matches!(c.chat_type, 0 | 4) {
        if let Ok(members) = state.db.get_chat_members(ChatId(chat_id)) {
            for peer_uid in members {
                if peer_uid != auth.user_id
                    && (state
                        .db
                        .is_user_blocked(peer_uid, auth.user_id)
                        .unwrap_or(false)
                        || state
                            .db
                            .is_user_blocked(auth.user_id, peer_uid)
                            .unwrap_or(false))
                {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "user_is_blocked",
                        "Cannot send messages in a blocked direct chat",
                    );
                }
            }
        }
    }
    let question = payload
        .get("question")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if question.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_question",
            "Poll question is required",
        );
    }
    let options: Vec<String> = payload
        .get("options")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("text").and_then(|t| t.as_str()))
                        .map(|s| s.trim().to_string())
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let is_anonymous = payload
        .get("is_anonymous")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let multiple_choice = payload
        .get("multiple_choice")
        .or_else(|| payload.get("allows_multiple_answers"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_quiz = payload
        .get("is_quiz")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| payload.get("type").and_then(|v| v.as_str()) == Some("quiz"));
    let correct_option_id = payload
        .get("correct_option_id")
        .and_then(|v| v.as_u64())
        .map(|v| v as u8);
    let solution = payload
        .get("solution")
        .or_else(|| payload.get("explanation"))
        .and_then(|v| v.as_str());
    let ext = crate::db::poll_store::PollExtendedOptions {
        close_period: payload
            .get("close_period")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32),
        close_date: payload.get("close_date").and_then(|v| v.as_i64()),
        close_date_ms: payload.get("close_date_ms").and_then(|v| v.as_i64()),
        shuffle_options: payload
            .get("shuffle_options")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        revoting_disabled: payload
            .get("revoting_disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        open_answers: payload
            .get("open_answers")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        hide_results_until_close: payload
            .get("hide_results_until_close")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        solution_entities: payload
            .get("solution_entities")
            .or_else(|| payload.get("explanation_entities"))
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
    };
    match state.db.create_poll_atomic_extended(
        ChatId(chat_id),
        auth.user_id,
        question,
        &options,
        is_anonymous,
        multiple_choice,
        is_quiz,
        correct_option_id,
        solution,
        topic_id,
        &ext,
    ) {
        Ok((msg_id, pts, poll, item)) => {
            state.search_indexer.index_message_nonblocking(
                crate::search::schema::SearchDocument::new(
                    msg_id.0.to_string(),
                    chat_id.to_string(),
                    auth.user_id.0.to_string(),
                    item.date.timestamp_millis(),
                    format!("[Poll: {}]", question),
                    Some("poll".into()),
                ),
            );
            state.search_indexer.commit_nonblocking();
            broadcast_chat_pts(
                &state,
                ChatId(chat_id),
                PtsUpdate::new(
                    ChatId(chat_id),
                    pts,
                    1,
                    UpdateEvent::NewMessage(item),
                    chrono::Utc::now().timestamp_millis(),
                ),
            );
            (StatusCode::CREATED, Json(json!({ "success": true, "chat_id": chat_id, "message_id": msg_id.0, "pts": pts, "poll": poll }))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn polls_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(poll_id): Path<i64>,
) -> Response {
    match state.db.get_poll_for_user(poll_id, auth.user_id) {
        Ok(Some((cid, poll))) => {
            if let Err(r) = check_active_membership(&state, cid, auth.user_id) {
                return r;
            }
            (
                StatusCode::OK,
                Json(json!({ "chat_id": cid.0, "poll": poll })),
            )
                .into_response()
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Poll not found"),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn polls_vote(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(poll_id): Path<i64>,
    Json(req): Json<VotePollHttpRequest>,
) -> Response {
    match state.db.get_poll_for_user(poll_id, auth.user_id) {
        Ok(Some((cid, _))) => {
            if let Err(r) = check_active_membership(&state, cid, auth.user_id) {
                return r;
            }
        }
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Poll not found"),
        Err(e) => return map_telegram_err(e),
    }
    match state
        .db
        .vote_poll_atomic(poll_id, auth.user_id, &req.option_ids)
    {
        Ok((cid, mid, pts, poll)) => {
            broadcast_chat_pts(
                &state,
                cid,
                PtsUpdate::new(
                    cid,
                    pts,
                    1,
                    UpdateEvent::PollUpdated {
                        chat_id: cid,
                        message_id: mid,
                        poll: poll.clone(),
                    },
                    chrono::Utc::now().timestamp_millis(),
                ),
            );
            if let Ok(Some(creator_uid)) = state.db.get_poll_creator_id(poll_id) {
                crate::routes::telegram_bot_api::record_poll_update_for_bots(
                    &state,
                    creator_uid,
                    &poll,
                );
                if !poll.is_anonymous {
                    crate::routes::telegram_bot_api::record_poll_answer_for_bot(
                        &state,
                        creator_uid,
                        poll_id,
                        auth.user_id,
                        &req.option_ids,
                    );
                }
            }
            (
                StatusCode::OK,
                Json(PollHttpResponse {
                    success: true,
                    pts,
                    poll,
                }),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn polls_close(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(poll_id): Path<i64>,
) -> Response {
    match state.db.get_poll_for_user(poll_id, auth.user_id) {
        Ok(Some((cid, _))) => {
            if let Err(r) = check_active_membership(&state, cid, auth.user_id) {
                return r;
            }
        }
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Poll not found"),
        Err(e) => return map_telegram_err(e),
    }
    match state.db.close_poll_atomic(poll_id, auth.user_id) {
        Ok((cid, mid, pts, poll)) => {
            broadcast_chat_pts(
                &state,
                cid,
                PtsUpdate::new(
                    cid,
                    pts,
                    1,
                    UpdateEvent::PollUpdated {
                        chat_id: cid,
                        message_id: mid,
                        poll: poll.clone(),
                    },
                    chrono::Utc::now().timestamp_millis(),
                ),
            );
            if let Ok(Some(creator_uid)) = state.db.get_poll_creator_id(poll_id) {
                crate::routes::telegram_bot_api::record_poll_update_for_bots(
                    &state,
                    creator_uid,
                    &poll,
                );
            }
            (
                StatusCode::OK,
                Json(PollHttpResponse {
                    success: true,
                    pts,
                    poll,
                }),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn read_impl(
    state: &AppState,
    auth: &AuthBearer,
    chat_id: i64,
    max_id: i64,
    topic_id: i64,
) -> Response {
    if chat_id <= 0 || max_id < 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_read_cursor",
            "Valid chat_id and max_id required",
        );
    }
    if let Err(r) = check_active_membership(state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    match state
        .db
        .mark_chat_read_atomic(ChatId(chat_id), auth.user_id, MsgId(max_id), topic_id)
    {
        Ok((inbox_max, outbox_max, unread, pts, senders)) => {
            let ev_in = UpdateEvent::ReadHistory(ReadHistoryEvent::new(
                ChatId(chat_id),
                inbox_max,
                false,
                unread,
            ));
            state.gateway_hub.broadcast_to_user(
                auth.user_id,
                gpui_telegram_proto::ws::WsServerFrame::Update(ev_in),
            );
            let ev_out = UpdateEvent::ReadHistory(ReadHistoryEvent::new(
                ChatId(chat_id),
                inbox_max,
                true,
                0,
            ));
            for s in senders {
                state.gateway_hub.broadcast_to_user(
                    s,
                    gpui_telegram_proto::ws::WsServerFrame::Update(ev_out.clone()),
                );
            }
            (
                StatusCode::OK,
                Json(ReadChatHttpResponse {
                    success: true,
                    chat_id,
                    pts,
                    read_inbox_max_id: inbox_max.0,
                    read_outbox_max_id: outbox_max.0,
                    unread_count: unread,
                }),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn chats_read_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let payload = parse_json_object(&body).unwrap_or_else(|_| json!({}));
    let max_id = payload.get("max_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let topic_id = payload
        .get("topic_id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    read_impl(&state, &auth, chat_id, max_id, topic_id).await
}

pub async fn messages_read_legacy(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = payload.get("chat_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let max_id = payload.get("max_id").and_then(|v| v.as_i64()).unwrap_or(0);
    let topic_id = payload
        .get("topic_id")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    read_impl(&state, &auth, chat_id, max_id, topic_id).await
}

pub async fn sync_get_difference_clean(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let pts = payload.get("pts").and_then(|v| v.as_u64()).unwrap_or(0);
    let limit = payload
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(100)
        .clamp(1, 200) as u32;
    let diff_svc = crate::sync::diff::SyncDifferenceService::new(state.db.clone());
    if let Some(cid) = payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
    {
        if let Err(r) = check_active_membership(&state, ChatId(cid), auth.user_id) {
            return r;
        }
        let req = SyncGetDifferenceRequest::new(ChatId(cid), pts, limit);
        return match diff_svc.get_difference_for_user(&req, auth.user_id) {
            Ok(resp) => (StatusCode::OK, Json(json!({
                "chat_id": resp.chat_id.0, "pts": resp.pts, "new_pts": resp.pts, "current_pts": resp.current_pts,
                "has_more": resp.has_more, "messages": resp.new_messages, "other_updates": resp.other_updates,
                "updates": resp.updates, "snapshot_required": resp.snapshot_required,
            }))).into_response(),
            Err(e) => map_telegram_err(e),
        };
    }
    let chat_ids = state
        .db
        .list_user_member_chat_ids(auth.user_id)
        .unwrap_or_default();
    let per_chat_pts: HashMap<i64, u64> = payload
        .get("chat_pts")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.parse::<i64>().ok()?, v.as_u64()?)))
                .collect()
        })
        .unwrap_or_default();
    let mut diffs = Vec::new();
    for cid in chat_ids {
        let from = per_chat_pts.get(&cid.0).copied().unwrap_or(pts);
        if let Ok(resp) = diff_svc.get_difference_for_user(
            &SyncGetDifferenceRequest::new(cid, from, limit),
            auth.user_id,
        ) {
            if !resp.updates.is_empty() || resp.current_pts > from || resp.snapshot_required {
                diffs.push(json!({
                    "chat_id": cid.0, "pts": resp.pts, "current_pts": resp.current_pts,
                    "has_more": resp.has_more, "messages": resp.new_messages,
                    "other_updates": resp.other_updates, "updates": resp.updates,
                    "snapshot_required": resp.snapshot_required,
                }));
            }
        }
    }
    (StatusCode::OK, Json(json!({ "chats": diffs }))).into_response()
}
