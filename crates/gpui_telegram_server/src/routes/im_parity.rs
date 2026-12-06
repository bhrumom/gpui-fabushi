use crate::db::im_parity_store::ScheduledMessageRecord;
use crate::messaging::permissions::{
    ADMIN_RIGHTS_BAN_USERS, ADMIN_RIGHTS_CHANGE_INFO, ADMIN_RIGHTS_INVITE_USERS,
    ADMIN_RIGHTS_MANAGE_CALL, ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS, RESTRICT_VIEW_MESSAGES,
    banned_rights_to_json, check_channel_post_allowed, check_content_restrictions,
    check_forum_topic_post_allowed, check_slowmode, content_media_type,
    effective_member_restrictions, normalize_content_value, parse_banned_rights,
    record_admin_log_event, roll_server_dice_value,
};
use crate::messaging::pipeline::MessagePipeline;
use crate::messaging::workers::deliver_scheduled_row;
use crate::routes::messages::format_message_json;
use crate::routes::privacy::{PrivacyCategory, evaluate_privacy_rule};
use crate::routes::{
    broadcast_chat_event, broadcast_chat_pts, check_active_membership, err_resp, map_telegram_err,
    parse_json_object,
};
use crate::search::schema::SearchDocument;
use crate::server::{AppState, AuthBearer, extract_message_content_text};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post, put},
};
use chrono::Utc;
use gpui_telegram_core::types::{ChatFlags, ChatId, MessageFlags, MsgId, PeerId, TopicId, UserId};
use gpui_telegram_proto::message::{ForwardInfo, MessageContent, MessageEntity, MessageItem};
use gpui_telegram_proto::sync::{ChatActionEvent, GroupCallParticipantDto, PtsUpdate, UpdateEvent};
use gpui_telegram_proto::ws::WsServerFrame;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct GroupCallRoomState {
    pub room_id: String,
    pub chat_id: ChatId,
    pub title: Option<String>,
    pub created_by: UserId,
    pub created_at_ms: i64,
    pub participants: HashMap<UserId, GroupCallParticipantDto>,
    pub active_speakers: Vec<UserId>,
    pub screen_sharer: Option<UserId>,
}

impl GroupCallRoomState {
    pub fn to_json(&self, sfu_subscribers: Vec<u64>) -> Value {
        let participants: Vec<&GroupCallParticipantDto> = self.participants.values().collect();
        json!({
            "active": true,
            "chat_id": self.chat_id.0,
            "room_id": self.room_id,
            "title": self.title,
            "created_by": self.created_by.0,
            "created_at_ms": self.created_at_ms,
            "participants": participants,
            "participant_count": participants.len(),
            "active_speakers": self.active_speakers.iter().map(|u| u.0).collect::<Vec<_>>(),
            "screen_sharer": self.screen_sharer.map(|u| u.0),
            "sfu_subscribers": sfu_subscribers,
        })
    }

    pub fn to_update_event(&self) -> UpdateEvent {
        UpdateEvent::GroupCallUpdated {
            chat_id: self.chat_id,
            room_id: self.room_id.clone(),
            participants: self.participants.values().cloned().collect(),
            active_speakers: self.active_speakers.clone(),
            screen_sharer: self.screen_sharer,
        }
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // Area 1: Scheduled Messages
        .route(
            "/api/v1/chats/{chat_id}/scheduled",
            get(scheduled_list)
                .put(scheduled_update_body)
                .delete(scheduled_delete_query_or_body),
        )
        .route(
            "/api/v1/chats/{chat_id}/scheduled/{msg_id}",
            put(scheduled_update_path).delete(scheduled_delete_path),
        )
        .route(
            "/api/v1/chats/{chat_id}/scheduled/{msg_id}/send-now",
            post(scheduled_send_now),
        )
        // Area 3: Join Requests
        .route(
            "/api/v1/chats/{chat_id}/join-requests",
            get(join_requests_list),
        )
        .route(
            "/api/v1/chats/{chat_id}/join-requests/{user_id}/approve",
            post(join_requests_approve),
        )
        .route(
            "/api/v1/chats/{chat_id}/join-requests/{user_id}/decline",
            post(join_requests_decline),
        )
        // Areas 4-5: Permissions, Restrict, Ownership, Comments, Admin Log, Boosts
        .route(
            "/api/v1/chats/{chat_id}/permissions",
            put(chat_permissions_update),
        )
        .route(
            "/api/v1/chats/{chat_id}/members/{user_id}/restrict",
            put(chat_member_restrict),
        )
        .route(
            "/api/v1/chats/{chat_id}/transfer-ownership",
            post(chat_transfer_ownership),
        )
        .route(
            "/api/v1/chats/{chat_id}/messages/{msg_id}/comments",
            get(channel_post_comments),
        )
        .route("/api/v1/chats/{chat_id}/admin-log", get(admin_log_list))
        .route(
            "/api/v1/chats/{chat_id}/boosts",
            get(boosts_list).post(boosts_create),
        )
        // Area 6: Forward Batch, Todo Checklists, Poll Voters, Saved Tags, Mark Unread, Reports, Translate
        .route("/api/v1/messages/forward", post(messages_forward_batch))
        .route(
            "/api/v1/chats/{chat_id}/messages/{msg_id}/todo/toggle",
            post(todo_toggle),
        )
        .route(
            "/api/v1/chats/{chat_id}/messages/{msg_id}/todo/append",
            post(todo_append),
        )
        .route("/api/v1/polls/{poll_id}/voters", get(poll_voters_list))
        .route(
            "/api/v1/saved/tags",
            get(saved_tags_list)
                .post(saved_tags_add)
                .delete(saved_tags_delete),
        )
        .route("/api/v1/saved/tags/{tag}", delete(saved_tags_delete_path))
        .route(
            "/api/v1/chats/{chat_id}/mark-unread",
            post(chat_mark_unread),
        )
        .route("/api/v1/reports", post(reports_create))
        .route("/api/v1/messages/translate", post(messages_translate))
        // Area 8: Shared Media Pagination
        .route(
            "/api/v1/chats/{chat_id}/shared_media",
            get(shared_media_list),
        )
        // Area 9: Stories Reply, Secret Chats, Group Calls SFU
        .route("/api/v1/stories/{story_id}/reply", post(stories_reply))
        .route("/api/v1/secret-chats/init", post(secret_chat_init))
        .route("/api/v1/secret-chats/accept", post(secret_chat_accept))
        .route("/api/v1/secret-chats/rekey", post(secret_chat_rekey))
        .route("/api/v1/secret-chats/destroy", post(secret_chat_destroy))
        .route("/api/v1/secret-chats/{chat_id}", get(secret_chat_get))
        .route("/api/v1/calls/group/create", post(group_call_create))
        .route("/api/v1/calls/group/join", post(group_call_join))
        .route("/api/v1/calls/group/leave", post(group_call_leave))
        .route("/api/v1/calls/group/mute", post(group_call_mute))
        .route(
            "/api/v1/calls/group/raise-hand",
            post(group_call_raise_hand),
        )
        .route(
            "/api/v1/calls/group/screen-share",
            post(group_call_screen_share),
        )
        .route("/api/v1/calls/group/{chat_id}", get(group_call_get))
}

fn format_scheduled_json(r: &ScheduledMessageRecord) -> Value {
    let content: Value = serde_json::from_str(&r.content_json).unwrap_or(Value::Null);
    let text = serde_json::from_str::<MessageContent>(&r.content_json)
        .ok()
        .map(|c| extract_message_content_text(&c))
        .unwrap_or_default();
    json!({
        "scheduled_id": r.scheduled_id,
        "message_id": r.scheduled_id,
        "id": r.scheduled_id,
        "chat_id": r.chat_id,
        "sender_id": r.sender_id,
        "topic_id": r.topic_id,
        "text": text,
        "content": content,
        "silent": r.silent,
        "scheduled_at_ms": r.scheduled_at_ms,
        "send_when_online": r.send_when_online,
        "schedule_repeat_period": r.schedule_repeat_period,
        "status": r.status,
        "created_at_ms": r.created_at_ms,
        "updated_at_ms": r.updated_at_ms,
    })
}

async fn scheduled_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    let (_chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let sender_filter = if is_admin { None } else { Some(auth.user_id) };
    match state
        .db
        .list_scheduled_messages(ChatId(chat_id), sender_filter)
    {
        Ok(rows) => {
            let items: Vec<Value> = rows.iter().map(format_scheduled_json).collect();
            (
                StatusCode::OK,
                Json(json!({ "chat_id": chat_id, "messages": items, "scheduled": items })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn scheduled_update_impl(
    state: &AppState,
    auth: &AuthBearer,
    chat_id: i64,
    sched_id: i64,
    payload: Value,
) -> Response {
    let (chat, member_opt, is_admin) =
        match check_active_membership(state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let existing = match state.db.get_scheduled_message(ChatId(chat_id), sched_id) {
        Ok(Some(r)) if r.status == "pending" => r,
        Ok(_) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                "Scheduled message not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    if existing.sender_id != auth.user_id.0 && !is_admin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot edit another user's scheduled message",
        );
    }
    let now_ms = Utc::now().timestamp_millis();
    let new_sched_ts = payload.get("scheduled_at_ms").and_then(|v| v.as_i64());
    if let Some(ts) = new_sched_ts {
        if ts <= now_ms || ts > now_ms + 365 * 86_400_000 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_schedule_time",
                "scheduled_at_ms must be in the future (<= 365 days)",
            );
        }
    }
    let parsed_new_content: Option<MessageContent> = if let Some(cval) =
        payload.get("content").filter(|v| !v.is_null())
    {
        let norm = normalize_content_value(cval);
        match serde_json::from_value::<MessageContent>(norm) {
            Ok(c) => Some(c),
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_content",
                    &format!("Invalid content: {e}"),
                );
            }
        }
    } else if let Some(txt) = payload.get("text").and_then(|v| v.as_str()) {
        let trimmed = txt.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 4096 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_text",
                "text must be 1..=4096 chars",
            );
        }
        let entities: Vec<MessageEntity> = payload
            .get("entities")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        if let Err(e) = gpui_telegram_proto::message::validate_message_entities(trimmed, &entities)
        {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_entities", &e.to_string());
        }
        Some(MessageContent::Text {
            text: trimmed.to_string(),
            entities,
        })
    } else {
        None
    };
    if let Some(ref c) = parsed_new_content {
        let existing_is_encrypted = serde_json::from_str::<MessageContent>(&existing.content_json)
            .is_ok_and(|orig| matches!(orig, MessageContent::Encrypted(_)));
        let is_secret_chat = state
            .db
            .get_secret_chat(ChatId(chat_id))
            .ok()
            .flatten()
            .is_some();
        if (existing_is_encrypted || is_secret_chat) && !matches!(c, MessageContent::Encrypted(_)) {
            return err_resp(
                StatusCode::FORBIDDEN,
                "e2ee_plaintext_forbidden",
                "Cannot replace an E2EE encrypted or secret chat scheduled message with plaintext content",
            );
        }
        if let MessageContent::Encrypted(env) = c {
            if env.sender_user_id != auth.user_id.0 {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "e2ee_sender_mismatch",
                    "EncryptedEnvelope sender_user_id must match authenticated user",
                );
            }
        }
        let restrictions =
            effective_member_restrictions(&state.db, &chat, member_opt.as_ref(), is_admin, now_ms);
        if let Err(msg) = check_content_restrictions(restrictions, c) {
            return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
        }
        if matches!(chat.chat_type, 0 | 4) {
            if let Ok(members) = state.db.get_chat_members(ChatId(chat_id)) {
                for peer_uid in members {
                    if peer_uid != auth.user_id {
                        if state
                            .db
                            .is_user_blocked(peer_uid, auth.user_id)
                            .unwrap_or(false)
                            || state
                                .db
                                .is_user_blocked(auth.user_id, peer_uid)
                                .unwrap_or(false)
                        {
                            return err_resp(
                                StatusCode::FORBIDDEN,
                                "user_is_blocked",
                                "Cannot schedule messages in a blocked direct chat",
                            );
                        }
                        if chat.chat_type == 0
                            && !state
                                .db
                                .get_user(peer_uid)
                                .ok()
                                .flatten()
                                .is_some_and(|u| u.is_bot)
                        {
                            if !evaluate_privacy_rule(
                                &state.db,
                                peer_uid,
                                auth.user_id,
                                PrivacyCategory::Messages,
                            ) {
                                return err_resp(
                                    StatusCode::FORBIDDEN,
                                    "privacy_restricted",
                                    "Recipient's privacy settings forbid direct messages from this user",
                                );
                            }
                            if matches!(c, MessageContent::Voice(_) | MessageContent::VideoNote(_))
                                && !evaluate_privacy_rule(
                                    &state.db,
                                    peer_uid,
                                    auth.user_id,
                                    PrivacyCategory::VoiceMessages,
                                )
                            {
                                return err_resp(
                                    StatusCode::FORBIDDEN,
                                    "privacy_restricted",
                                    "Recipient's privacy settings forbid voice/video messages from this user",
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    let new_content_json = parsed_new_content
        .as_ref()
        .and_then(|c| serde_json::to_string(c).ok());
    let new_entities_json = payload
        .get("entities")
        .and_then(|v| serde_json::to_string(v).ok());
    let send_when_online = payload.get("send_when_online").and_then(|v| v.as_bool());
    let repeat_period = payload
        .get("schedule_repeat_period")
        .map(|v| v.as_i64().filter(|&p| p > 0));
    let silent = payload.get("silent").and_then(|v| v.as_bool());

    match state.db.update_scheduled_message(
        ChatId(chat_id),
        sched_id,
        new_content_json.as_deref(),
        new_entities_json.as_deref(),
        new_sched_ts,
        send_when_online,
        repeat_period,
        silent,
    ) {
        Ok(Some(updated)) => {
            (StatusCode::OK, Json(format_scheduled_json(&updated))).into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Scheduled message not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

async fn scheduled_update_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    scheduled_update_impl(&state, &auth, chat_id, msg_id, payload).await
}

async fn scheduled_update_body(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(sched_id) = payload
        .get("scheduled_id")
        .or_else(|| payload.get("message_id"))
        .or_else(|| payload.get("id"))
        .and_then(|v| v.as_i64())
        .filter(|&id| id > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            "Positive scheduled_id or message_id required",
        );
    };
    scheduled_update_impl(&state, &auth, chat_id, sched_id, payload).await
}

async fn scheduled_delete_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
) -> Response {
    let (_chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let existing = match state.db.get_scheduled_message(ChatId(chat_id), msg_id) {
        Ok(Some(r)) if r.status == "pending" => r,
        Ok(_) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                "Scheduled message not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    if existing.sender_id != auth.user_id.0 && !is_admin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot delete another user's scheduled message",
        );
    }
    match state.db.delete_scheduled_message(ChatId(chat_id), msg_id) {
        Ok(true) => (
            StatusCode::OK,
            Json(json!({ "deleted": true, "scheduled_id": msg_id })),
        )
            .into_response(),
        Ok(false) => err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Scheduled message not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

async fn scheduled_delete_query_or_body(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let (_chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let mut ids: Vec<i64> = Vec::new();
    if let Some(id) = q
        .get("message_id")
        .or_else(|| q.get("scheduled_id"))
        .and_then(|s| s.parse::<i64>().ok())
    {
        ids.push(id);
    }
    if !body.is_empty() {
        if let Ok(val) = serde_json::from_slice::<Value>(&body) {
            if let Some(arr) = val
                .get("ids")
                .or_else(|| val.get("message_ids"))
                .and_then(|v| v.as_array())
            {
                for item in arr {
                    if let Some(id) = item.as_i64() {
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                }
            } else if let Some(id) = val
                .get("scheduled_id")
                .or_else(|| val.get("message_id"))
                .and_then(|v| v.as_i64())
            {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    if ids.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_id",
            "scheduled_id, message_id, or ids required",
        );
    }
    let mut deleted = Vec::new();
    for sid in ids {
        if let Ok(Some(r)) = state.db.get_scheduled_message(ChatId(chat_id), sid) {
            if r.status == "pending" && (r.sender_id == auth.user_id.0 || is_admin) {
                if state
                    .db
                    .delete_scheduled_message(ChatId(chat_id), sid)
                    .unwrap_or(false)
                {
                    deleted.push(sid);
                }
            }
        }
    }
    if deleted.is_empty() {
        return err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "No matching scheduled messages found",
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "deleted": true, "deleted_ids": deleted, "scheduled_id": deleted[0] })),
    )
        .into_response()
}

async fn scheduled_send_now(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
) -> Response {
    let (chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let existing = match state.db.get_scheduled_message(ChatId(chat_id), msg_id) {
        Ok(Some(r)) if r.status == "pending" => r,
        Ok(_) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                "Pending scheduled message not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    if existing.sender_id != auth.user_id.0 && !is_admin {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot deliver another user's scheduled message",
        );
    }
    let now_ms = Utc::now().timestamp_millis();
    let sender_uid = UserId(existing.sender_id);
    let sender_is_admin = if sender_uid == auth.user_id {
        is_admin
    } else {
        chat.creator_id == sender_uid
            || state
                .db
                .get_chat_member(ChatId(chat_id), sender_uid)
                .ok()
                .flatten()
                .is_some_and(|m| crate::db::ServerDatabase::is_admin_member_role(&m.role))
    };
    if let Err(retry_after) = check_slowmode(&state.db, &chat, sender_uid, sender_is_admin, now_ms)
    {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "slowmode_wait",
                "message": format!("Slow mode active; wait {retry_after}s before sending another message"),
                "retry_after": retry_after,
                "retry_after_seconds": retry_after,
            })),
        ).into_response();
        if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert("Retry-After", hv);
        }
        return resp;
    }
    let Some(claimed) = state
        .db
        .claim_single_scheduled_message(ChatId(chat_id), msg_id)
        .ok()
        .flatten()
    else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Scheduled message already delivered or cancelled",
        );
    };
    match deliver_scheduled_row(&state.db, &state.message_pipeline, &state.gateway_hub, Some(&state.search_indexer), &claimed) {
        Ok(Some((delivered_mid, pts))) => (
            StatusCode::OK,
            Json(json!({ "sent": true, "chat_id": chat_id, "scheduled_id": msg_id, "message_id": delivered_mid.0, "pts": pts })),
        ).into_response(),
        Ok(None) => err_resp(StatusCode::FORBIDDEN, "cancelled", "Scheduled message could not be delivered due to chat restrictions or block"),
        Err(e) => map_telegram_err(e),
    }
}

// --- Area 3: Join Requests Approval Queue ---

fn can_manage_join_requests(
    chat: &crate::db::schema::ChatRecord,
    member: Option<&crate::db::schema::ChatMemberRecord>,
    user_id: UserId,
    is_admin: bool,
) -> bool {
    if chat.creator_id == user_id {
        return true;
    }
    if !is_admin {
        return false;
    }
    let rights = member.map(|m| m.admin_rights).unwrap_or(0);
    (rights & (ADMIN_RIGHTS_INVITE_USERS | ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS)) != 0
}

async fn join_requests_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if !can_manage_join_requests(&chat, member.as_ref(), auth.user_id, is_admin) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to view join requests",
        );
    }
    let status_filter = q.get("status").map(String::as_str).or(Some("pending"));
    match state
        .db
        .list_chat_join_requests(ChatId(chat_id), status_filter)
    {
        Ok(requests) => (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "requests": requests, "join_requests": requests })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn join_requests_approve(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, user_id)): Path<(i64, u64)>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if !can_manage_join_requests(&chat, member.as_ref(), auth.user_id, is_admin) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to approve join requests",
        );
    }
    match state
        .db
        .approve_chat_join_request(ChatId(chat_id), UserId(user_id), auth.user_id)
    {
        Ok(req) => {
            state.gateway_hub.subscribe_chat(chat_id, UserId(user_id));
            if let Ok(pts_update) = state.pts_engine.append_update(
                ChatId(chat_id),
                UpdateEvent::ChatAction(ChatActionEvent::UserJoined {
                    user_id: UserId(user_id),
                }),
            ) {
                broadcast_chat_pts(&state, ChatId(chat_id), pts_update);
            }
            let ev = WsServerFrame::Update(UpdateEvent::JoinRequestUpdated {
                chat_id: ChatId(chat_id),
                user_id: UserId(user_id),
                status: "approved".into(),
            });
            state
                .gateway_hub
                .broadcast_to_user(UserId(user_id), ev.clone());
            if let Ok(admins) = state.db.list_chat_admin_user_ids(ChatId(chat_id)) {
                for adm in admins {
                    state.gateway_hub.broadcast_to_user(adm, ev.clone());
                }
            }
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "join_request_approved",
                Some(UserId(user_id)),
                None,
                None,
                Some(&json!({ "request_id": req.request_id, "user_id": user_id })),
            );
            (
                StatusCode::OK,
                Json(json!({ "approved": true, "status": "approved", "request": req })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn join_requests_decline(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, user_id)): Path<(i64, u64)>,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if !can_manage_join_requests(&chat, member.as_ref(), auth.user_id, is_admin) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to decline join requests",
        );
    }
    match state
        .db
        .decline_chat_join_request(ChatId(chat_id), UserId(user_id), auth.user_id)
    {
        Ok(req) => {
            let ev = WsServerFrame::Update(UpdateEvent::JoinRequestUpdated {
                chat_id: ChatId(chat_id),
                user_id: UserId(user_id),
                status: "declined".into(),
            });
            state
                .gateway_hub
                .broadcast_to_user(UserId(user_id), ev.clone());
            if let Ok(admins) = state.db.list_chat_admin_user_ids(ChatId(chat_id)) {
                for adm in admins {
                    state.gateway_hub.broadcast_to_user(adm, ev.clone());
                }
            }
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "join_request_declined",
                Some(UserId(user_id)),
                None,
                None,
                Some(&json!({ "request_id": req.request_id, "user_id": user_id })),
            );
            (
                StatusCode::OK,
                Json(json!({ "declined": true, "status": "declined", "request": req })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

// --- Areas 4 & 5: Permissions, Restrict, Ownership Transfer, Comments, Admin Log, Boosts ---

async fn chat_permissions_update(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (chat, member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let is_creator = chat.creator_id == auth.user_id;
    let has_right = is_creator
        || (is_admin
            && (member.as_ref().map(|m| m.admin_rights).unwrap_or(0)
                & (ADMIN_RIGHTS_CHANGE_INFO | ADMIN_RIGHTS_BAN_USERS))
                != 0);
    if !has_right {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to update default permissions",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rights_val = payload
        .get("default_banned_rights")
        .or_else(|| payload.get("banned_rights"))
        .or_else(|| payload.get("permissions"))
        .unwrap_or(&payload);
    let Some(mask) = parse_banned_rights(rights_val) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_permissions",
            "Valid permissions bitmask or object required",
        );
    };
    let before_mask = state
        .db
        .get_chat_default_banned_rights(ChatId(chat_id))
        .unwrap_or(0);
    match state
        .db
        .set_chat_default_banned_rights(ChatId(chat_id), mask)
    {
        Ok(saved) => {
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "default_permissions_changed",
                None,
                None,
                Some(&json!({ "default_banned_rights": before_mask })),
                Some(&json!({ "default_banned_rights": saved })),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "chat_id": chat_id,
                    "default_banned_rights": saved,
                    "permissions": banned_rights_to_json(saved),
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn chat_member_restrict(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, user_id)): Path<(i64, u64)>,
    body: Bytes,
) -> Response {
    let (chat, caller_member, is_admin) =
        match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    let is_creator = chat.creator_id == auth.user_id;
    let can_ban = is_creator
        || (is_admin
            && (caller_member.as_ref().map(|m| m.admin_rights).unwrap_or(0)
                & ADMIN_RIGHTS_BAN_USERS)
                != 0);
    if !can_ban {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin lacks ban_users permission",
        );
    }
    let Some(mut target) = state
        .db
        .get_chat_member(ChatId(chat_id), UserId(user_id))
        .ok()
        .flatten()
    else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "Target user is not a member of this chat",
        );
    };
    if chat.creator_id == UserId(user_id)
        || (!is_creator && crate::db::ServerDatabase::is_admin_member_role(&target.role))
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot restrict chat owner or peer admin",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rights_val = payload
        .get("banned_rights")
        .or_else(|| payload.get("permissions"))
        .unwrap_or(&payload);
    let Some(mask) = parse_banned_rights(rights_val) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_permissions",
            "Valid banned_rights bitmask or permissions object required",
        );
    };
    let until_date_ms = payload
        .get("until_date_ms")
        .and_then(|v| v.as_i64())
        .or_else(|| {
            payload
                .get("until_date")
                .and_then(|v| v.as_i64())
                .map(|s| if s > 10_000_000_000 { s } else { s * 1000 })
        })
        .filter(|&u| u > 0);
    let before = json!({ "role": target.role, "banned_rights": target.banned_rights, "until_date_ms": target.until_date_ms });
    let new_role = if (mask & RESTRICT_VIEW_MESSAGES) != 0 {
        "banned"
    } else if mask != 0 {
        "restricted"
    } else {
        "member"
    };
    target.role = new_role.to_string();
    target.banned_rights = mask;
    target.until_date_ms = until_date_ms;
    target.admin_rights = 0;
    target.updated_at_ms = Utc::now().timestamp_millis();
    match state.db.add_chat_member(&target) {
        Ok(()) => {
            if new_role == "banned" {
                state.gateway_hub.unsubscribe_chat(chat_id, UserId(user_id));
            }
            let action = if new_role == "banned" {
                "member_banned"
            } else {
                "member_restricted"
            };
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                action,
                Some(UserId(user_id)),
                None,
                Some(&before),
                Some(
                    &json!({ "role": new_role, "banned_rights": mask, "until_date_ms": until_date_ms }),
                ),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "chat_id": chat_id,
                    "user_id": user_id,
                    "role": new_role,
                    "banned_rights": mask,
                    "until_date_ms": until_date_ms,
                    "permissions": banned_rights_to_json(mask),
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn chat_transfer_ownership(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (chat, _m, _is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    if chat.creator_id != auth.user_id {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only chat owner can transfer ownership",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(new_owner_raw) = payload
        .get("new_owner_id")
        .or_else(|| payload.get("new_owner_user_id"))
        .or_else(|| payload.get("user_id"))
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "new_owner_id is required",
        );
    };
    let password = payload
        .get("password")
        .or_else(|| payload.get("cloud_password"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let Some(hash) = state.db.get_two_factor_hash(auth.user_id).ok().flatten() else {
        return err_resp(
            StatusCode::FORBIDDEN,
            "two_factor_required",
            "Cloud 2FA password must be enabled to transfer ownership",
        );
    };
    if password.is_empty() || !crate::auth::verify_password(password, &hash) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "invalid_cloud_password",
            "Invalid 2FA cloud password",
        );
    }
    let new_owner = UserId(new_owner_raw);
    if new_owner == auth.user_id {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "Target user is already the owner",
        );
    }
    let Some(target_user) = state.db.get_user(new_owner).ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Target user not found");
    };
    if target_user.is_bot {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "Cannot transfer ownership to a bot",
        );
    }
    let is_active_member = state
        .db
        .get_chat_member(ChatId(chat_id), new_owner)
        .ok()
        .flatten()
        .is_some_and(|m| !crate::db::ServerDatabase::is_inactive_member_role(&m.role));
    if !is_active_member {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "not_a_member",
            "New owner must be an active chat member",
        );
    }
    match state
        .db
        .transfer_chat_ownership(ChatId(chat_id), auth.user_id, new_owner)
    {
        Ok(updated) => {
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                ChatId(chat_id),
                auth.user_id,
                "ownership_transferred",
                Some(new_owner),
                None,
                Some(&json!({ "owner_id": auth.user_id.0 })),
                Some(&json!({ "owner_id": new_owner.0 })),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "transferred": true,
                    "chat_id": updated.chat_id.0,
                    "previous_owner_id": auth.user_id.0,
                    "new_owner_id": updated.creator_id.0,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn channel_post_comments(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let Some((disc_cid, disc_mid)) = state
        .db
        .get_channel_discussion_mirror(ChatId(chat_id), MsgId(msg_id))
        .ok()
        .flatten()
    else {
        return (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "message_id": msg_id, "discussion_chat_id": Value::Null, "discussion_message_id": Value::Null, "comments": [], "total": 0 })),
        ).into_response();
    };
    let rows = state
        .db
        .list_discussion_comments(disc_cid, disc_mid, auth.user_id, limit)
        .unwrap_or_default();
    let comments: Vec<Value> = rows
        .iter()
        .map(|r| format_message_json(&state, r, auth.user_id))
        .collect();
    let total = comments.len();
    (
        StatusCode::OK,
        Json(json!({
            "chat_id": chat_id,
            "message_id": msg_id,
            "discussion_chat_id": disc_cid.0,
            "discussion_message_id": disc_mid.0,
            "comments": comments,
            "total": total,
        })),
    )
        .into_response()
}

fn expand_admin_log_filter(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        match part.as_str() {
            "messages" => out.extend(["message_edited".into(), "message_deleted".into()]),
            "members" => out.extend([
                "member_joined".into(),
                "member_left".into(),
                "member_kicked".into(),
                "member_banned".into(),
                "member_restricted".into(),
                "member_promoted".into(),
                "member_updated".into(),
                "ownership_transferred".into(),
            ]),
            "info" => out.extend([
                "chat_info_changed".into(),
                "slowmode_changed".into(),
                "default_permissions_changed".into(),
                "ttl_changed".into(),
                "linked_chat_changed".into(),
                "no_forwards_changed".into(),
            ]),
            "pins" => out.extend(["message_pinned".into(), "message_unpinned".into()]),
            "invites" => out.extend(["invite_created".into(), "invite_revoked".into()]),
            "join_requests" => out.extend([
                "join_request_approved".into(),
                "join_request_declined".into(),
            ]),
            other => out.push(other.to_string()),
        }
    }
    out
}

async fn admin_log_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (chat, _m, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !is_admin && chat.creator_id != auth.user_id {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Admin rights required to view recent actions",
        );
    }
    let actions_vec = q
        .get("filter")
        .or_else(|| q.get("action"))
        .map(|s| expand_admin_log_filter(s))
        .filter(|v| !v.is_empty());
    let admin_id = q
        .get("admin_id")
        .and_then(|s| s.parse::<u64>().ok())
        .map(UserId);
    let q_text = q.get("q").map(String::as_str);
    let before_id = q.get("before_id").and_then(|s| s.parse::<i64>().ok());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 100);

    match state.db.query_admin_log(ChatId(chat_id), actions_vec.as_deref(), admin_id, q_text, before_id, limit) {
        Ok((entries, total, has_more)) => (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "entries": entries, "total": total, "has_more": has_more })),
        ).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

fn compute_boost_level(boost_count: u32) -> (u32, u32) {
    const THRESHOLDS: &[u32] = &[0, 1, 3, 6, 10, 15, 25, 40, 60, 85, 120];
    let mut level = 0u32;
    for (idx, &req) in THRESHOLDS.iter().enumerate() {
        if boost_count >= req {
            level = idx as u32;
        }
    }
    let next = THRESHOLDS
        .get((level as usize) + 1)
        .copied()
        .unwrap_or(boost_count + 40);
    (level, next)
}

async fn boosts_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let now_ms = Utc::now().timestamp_millis();
    match state.db.list_active_chat_boosts(ChatId(chat_id), now_ms) {
        Ok(boosts) => {
            let boost_count: u32 = boosts.iter().map(|b| b.multiplier).sum();
            let my_boosts: u32 = boosts
                .iter()
                .filter(|b| b.user_id == auth.user_id.0)
                .map(|b| b.multiplier)
                .sum();
            let (level, next_level_boosts) = compute_boost_level(boost_count);
            (
                StatusCode::OK,
                Json(json!({
                    "chat_id": chat_id,
                    "boost_count": boost_count,
                    "level": level,
                    "next_level_boosts": next_level_boosts,
                    "my_boosts": my_boosts,
                    "boosts": boosts,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn boosts_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (chat, _m, _is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id)
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !matches!(chat.chat_type, 1 | 2 | 3) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_type",
            "Only groups, supergroups, and channels can be boosted",
        );
    }
    let payload = if body.is_empty() {
        json!({})
    } else {
        match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let slot_id = payload
        .get("slot_id")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 4) as u32;
    let duration_days = payload
        .get("duration_days")
        .and_then(|v| v.as_u64())
        .unwrap_or(30)
        .clamp(1, 365) as u32;
    match state
        .db
        .create_chat_boost(ChatId(chat_id), auth.user_id, slot_id, duration_days)
    {
        Ok(boost) => {
            let active = state
                .db
                .list_active_chat_boosts(ChatId(chat_id), Utc::now().timestamp_millis())
                .unwrap_or_default();
            let boost_count: u32 = active.iter().map(|b| b.multiplier).sum();
            let (level, next_level_boosts) = compute_boost_level(boost_count);
            (
                StatusCode::CREATED,
                Json(json!({
                    "boost_id": boost.boost_id,
                    "chat_id": chat_id,
                    "user_id": auth.user_id.0,
                    "slot_id": boost.slot_id,
                    "boost_count": boost_count,
                    "level": level,
                    "next_level_boosts": next_level_boosts,
                    "expires_at_ms": boost.expires_at_ms,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

// --- Area 6: Batch Forward, Todo Checklists, Poll Voters, Saved Tags, Mark Unread, Reports, Translate ---

pub fn strip_content_caption(content: &mut MessageContent) {
    match content {
        MessageContent::Photo { caption, .. } => *caption = None,
        MessageContent::Video { caption, .. } => *caption = None,
        MessageContent::Audio { caption, .. } => *caption = None,
        MessageContent::Document { caption, .. } => *caption = None,
        MessageContent::Media(m) => m.caption = None,
        MessageContent::Animation(a) => a.caption = None,
        _ => {}
    }
}

async fn messages_forward_batch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(from_cid) = payload
        .get("from_chat_id")
        .or_else(|| payload.get("source_chat_id"))
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_from_chat_id",
            "Positive from_chat_id is required",
        );
    };
    let Some(to_cid) = payload
        .get("to_chat_id")
        .or_else(|| payload.get("chat_id"))
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_to_chat_id",
            "Positive to_chat_id is required",
        );
    };
    let mut msg_ids: Vec<i64> = payload
        .get("message_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_i64())
                .filter(|&id| id > 0)
                .collect()
        })
        .unwrap_or_default();
    if msg_ids.is_empty() {
        if let Some(single) = payload
            .get("message_id")
            .and_then(|v| v.as_i64())
            .filter(|&id| id > 0)
        {
            msg_ids.push(single);
        }
    }
    if msg_ids.is_empty() || msg_ids.len() > 100 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_message_ids",
            "1..=100 message_ids required",
        );
    }

    let (src_chat, _, _) = match check_active_membership(&state, ChatId(from_cid), auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if (src_chat.flags & ChatFlags::BIT_NO_FORWARDS) != 0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forwards_protected",
            "Forwarding is disabled for this chat",
        );
    }
    let (dst_chat, dst_member, dst_is_admin) =
        match check_active_membership(&state, ChatId(to_cid), auth.user_id) {
            Ok(c) => c,
            Err(r) => return r,
        };
    if state
        .db
        .get_secret_chat(ChatId(to_cid))
        .ok()
        .flatten()
        .is_some()
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "e2ee_plaintext_forbidden",
            "Cannot forward plaintext messages into a Secret Chat",
        );
    }
    let mut dst_dm_peer_uid: Option<UserId> = None;
    if matches!(dst_chat.chat_type, 0 | 4) {
        if let Ok(members) = state.db.get_chat_members(ChatId(to_cid)) {
            for peer_uid in members {
                if peer_uid != auth.user_id {
                    dst_dm_peer_uid = Some(peer_uid);
                    if state
                        .db
                        .is_user_blocked(peer_uid, auth.user_id)
                        .unwrap_or(false)
                        || state
                            .db
                            .is_user_blocked(auth.user_id, peer_uid)
                            .unwrap_or(false)
                    {
                        return err_resp(
                            StatusCode::FORBIDDEN,
                            "user_is_blocked",
                            "Cannot forward messages into a blocked direct chat",
                        );
                    }
                    if dst_chat.chat_type == 0
                        && !state
                            .db
                            .get_user(peer_uid)
                            .ok()
                            .flatten()
                            .is_some_and(|u| u.is_bot)
                        && !evaluate_privacy_rule(
                            &state.db,
                            peer_uid,
                            auth.user_id,
                            PrivacyCategory::Messages,
                        )
                    {
                        return err_resp(
                            StatusCode::FORBIDDEN,
                            "privacy_restricted",
                            "Recipient's privacy settings forbid direct messages from this user",
                        );
                    }
                }
            }
        }
    }
    if let Err(msg) =
        check_channel_post_allowed(&dst_chat, auth.user_id, dst_member.as_ref(), dst_is_admin)
    {
        return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
    }
    let topic_id = payload
        .get("topic_id")
        .and_then(|v| v.as_i64())
        .filter(|&t| t > 0)
        .map(TopicId);
    if let Err(msg) =
        check_forum_topic_post_allowed(&state.db, ChatId(to_cid), topic_id, dst_is_admin)
    {
        return err_resp(StatusCode::FORBIDDEN, "topic_closed", msg);
    }
    let now_ms = Utc::now().timestamp_millis();
    if let Err(retry_after) =
        check_slowmode(&state.db, &dst_chat, auth.user_id, dst_is_admin, now_ms)
    {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "slowmode_wait", "retry_after": retry_after, "retry_after_seconds": retry_after })),
        ).into_response();
        if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert("Retry-After", hv);
        }
        return resp;
    }

    let drop_author = payload
        .get("drop_author")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let drop_captions = payload
        .get("drop_captions")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let silent = payload
        .get("silent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let scheduled_at_ms = payload.get("scheduled_at_ms").and_then(|v| v.as_i64());
    if let Some(ts) = scheduled_at_ms {
        if ts <= now_ms || ts > now_ms + 365 * 86_400_000 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_schedule_time",
                "scheduled_at_ms must be in the future",
            );
        }
    }

    let restrictions = effective_member_restrictions(
        &state.db,
        &dst_chat,
        dst_member.as_ref(),
        dst_is_admin,
        now_ms,
    );
    let mut forwarded = Vec::new();
    for mid in msg_ids {
        let Some(orig) = state
            .db
            .get_message(ChatId(from_cid), MsgId(mid))
            .ok()
            .flatten()
            .filter(|r| r.deleted_at_ms.is_none())
        else {
            continue;
        };
        if state
            .db
            .is_message_hidden_for_user(auth.user_id, ChatId(from_cid), MsgId(mid))
            .unwrap_or(false)
        {
            continue;
        }
        let Ok(orig_item) = MessagePipeline::record_to_item(&orig) else {
            continue;
        };
        let mut content = orig_item.content;
        if let MessageContent::Dice(ref mut d) = content {
            d.value = roll_server_dice_value(&d.emoji);
        }
        if drop_captions {
            strip_content_caption(&mut content);
        }
        if let Err(msg) = check_content_restrictions(restrictions, &content) {
            return err_resp(StatusCode::FORBIDDEN, "restricted", msg);
        }
        if matches!(
            content,
            MessageContent::Voice(_) | MessageContent::VideoNote(_)
        ) {
            if let Some(peer_uid) = dst_dm_peer_uid {
                if dst_chat.chat_type == 0
                    && !state
                        .db
                        .get_user(peer_uid)
                        .ok()
                        .flatten()
                        .is_some_and(|u| u.is_bot)
                    && !evaluate_privacy_rule(
                        &state.db,
                        peer_uid,
                        auth.user_id,
                        PrivacyCategory::VoiceMessages,
                    )
                {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "privacy_restricted",
                        "Recipient's privacy settings forbid voice/video messages from this user",
                    );
                }
            }
        }
        let fwd_info = if drop_author {
            None
        } else {
            let link_allowed = evaluate_privacy_rule(
                &state.db,
                orig.sender_id,
                auth.user_id,
                PrivacyCategory::Forwards,
            );
            let from_name = state
                .db
                .get_user(orig.sender_id)
                .ok()
                .flatten()
                .map(|u| u.first_name);
            Some(ForwardInfo {
                from_id: if link_allowed {
                    PeerId::User(orig.sender_id)
                } else {
                    PeerId::User(UserId(0))
                },
                from_name,
                date: orig.date_ms / 1000,
                original_message_id: Some(MsgId(mid)),
            })
        };

        if let Some(sched_ts) = scheduled_at_ms {
            let pending = state
                .db
                .count_pending_scheduled_messages(ChatId(to_cid))
                .unwrap_or(0);
            if pending >= 100 {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "schedule_limit_exceeded",
                    "Max 100 scheduled messages per chat",
                );
            }
            let content_json = serde_json::to_string(&content).unwrap_or_else(|_| "{}".into());
            let new_sched = crate::db::im_parity_store::NewScheduledMessage {
                chat_id: ChatId(to_cid),
                sender_id: auth.user_id,
                topic_id: topic_id.map(|t| t.0),
                content_json,
                entities_json: "[]".into(),
                reply_to_msg_id: None,
                reply_to_chat_id: None,
                quote_text: None,
                quote_entities_json: None,
                silent,
                reply_markup_json: None,
                inline_keyboard_json: None,
                grouped_id: None,
                media_spoiler: orig.media_spoiler,
                invert_caption: orig.invert_caption,
                ttl_seconds: None,
                scheduled_at_ms: sched_ts,
                send_when_online: false,
                schedule_repeat_period: None,
            };
            if let Ok(rec) = state.db.enqueue_scheduled_message(&new_sched) {
                forwarded.push(format_scheduled_json(&rec));
            }
            continue;
        }

        let to_peer = if dst_chat.chat_type == 0 {
            PeerId::User(auth.user_id)
        } else {
            PeerId::Chat(ChatId(to_cid))
        };
        let mut item = MessageItem::new(
            MsgId(0),
            ChatId(to_cid),
            auth.user_id,
            to_peer,
            content.clone(),
        );
        item.topic_id = topic_id;
        item.forward_info = fwd_info;
        item.media_spoiler = orig.media_spoiler;
        item.invert_caption = orig.invert_caption;
        item.flags = MessageFlags {
            is_out: true,
            is_silent: silent,
            is_forwarded: !drop_author,
            ..Default::default()
        };
        match state.message_pipeline.process_incoming_message_strict(item) {
            Ok(pts_update) => {
                let new_mid = match &pts_update.event {
                    UpdateEvent::NewMessage(m) => m.id,
                    _ => MsgId(0),
                };
                if pts_update.pts_count > 0 {
                    if !matches!(content, MessageContent::Encrypted(_)) {
                        let preview = extract_message_content_text(&content);
                        state
                            .search_indexer
                            .index_message_nonblocking(SearchDocument::new(
                                new_mid.0.to_string(),
                                to_cid.to_string(),
                                auth.user_id.0.to_string(),
                                pts_update.timestamp_ms,
                                preview,
                                content_media_type(&content).map(str::to_string),
                            ));
                        state.search_indexer.commit_nonblocking();
                    }
                    broadcast_chat_pts(&state, ChatId(to_cid), pts_update.clone());
                }
                if let Ok(Some(rec)) = state.db.get_message(ChatId(to_cid), new_mid) {
                    forwarded.push(format_message_json(&state, &rec, auth.user_id));
                }
            }
            Err(e) => return map_telegram_err(e),
        }
    }
    if forwarded.is_empty() {
        return err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            "No forwardable messages found",
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "from_chat_id": from_cid, "to_chat_id": to_cid, "forwarded": forwarded, "messages": forwarded, "count": forwarded.len() })),
    ).into_response()
}

async fn todo_toggle(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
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
            "Unencrypted checklists are forbidden in Secret Chats",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let item_id_owned = payload
        .get("item_id")
        .or_else(|| payload.get("id"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        });
    let item_id = item_id_owned.as_deref();
    let index = payload
        .get("index")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    if item_id.is_none() && index.is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_params",
            "item_id or index is required",
        );
    }
    match state.db.toggle_todo_item_atomic(
        ChatId(chat_id),
        MsgId(msg_id),
        auth.user_id,
        item_id,
        index,
    ) {
        Ok((pts, todo, completers)) => {
            let ev = UpdateEvent::TodoUpdated {
                chat_id: ChatId(chat_id),
                message_id: MsgId(msg_id),
                todo: todo.clone(),
            };
            broadcast_chat_pts(
                &state,
                ChatId(chat_id),
                PtsUpdate::new(ChatId(chat_id), pts, 1, ev, Utc::now().timestamp_millis()),
            );
            (StatusCode::OK, Json(json!({ "success": true, "pts": pts, "todo": todo, "item_completers": completers }))).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn todo_append(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((chat_id, msg_id)): Path<(i64, i64)>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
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
            "Unencrypted checklists are forbidden in Secret Chats",
        );
    }
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let mut new_items: Vec<(Option<String>, String)> = Vec::new();
    if let Some(arr) = payload.get("items").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                new_items.push((None, s.to_string()));
            } else if let Some(obj) = item.as_object() {
                let id = obj.get("id").and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                });
                let title = obj
                    .get("title")
                    .or_else(|| obj.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                new_items.push((id, title));
            }
        }
    } else if let Some(title) = payload
        .get("title")
        .or_else(|| payload.get("text"))
        .and_then(|v| v.as_str())
    {
        let id = payload.get("id").and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        });
        new_items.push((id, title.to_string()));
    }
    if new_items.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_params",
            "items[] or title is required",
        );
    }
    match state
        .db
        .append_todo_items_atomic(ChatId(chat_id), MsgId(msg_id), auth.user_id, new_items)
    {
        Ok((pts, todo)) => {
            let ev = UpdateEvent::TodoUpdated {
                chat_id: ChatId(chat_id),
                message_id: MsgId(msg_id),
                todo: todo.clone(),
            };
            broadcast_chat_pts(
                &state,
                ChatId(chat_id),
                PtsUpdate::new(ChatId(chat_id), pts, 1, ev, Utc::now().timestamp_millis()),
            );
            (
                StatusCode::OK,
                Json(json!({ "success": true, "pts": pts, "todo": todo })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn poll_voters_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(poll_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let option_id = q.get("option_id").and_then(|s| s.parse::<u8>().ok());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let offset = q
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    match state.db.list_poll_voters(poll_id, option_id, limit, offset) {
        Ok((cid, is_anon, voters, total)) => {
            if let Err(r) = check_active_membership(&state, cid, auth.user_id) {
                return r;
            }
            if is_anon {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "poll_is_anonymous",
                    "Cannot list voters of an anonymous poll",
                );
            }
            (
                StatusCode::OK,
                Json(json!({ "poll_id": poll_id, "voters": voters, "total": total })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn saved_tags_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let tag_filter = q
        .get("tag")
        .or_else(|| q.get("emoji"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    match state.db.list_saved_tags(auth.user_id, tag_filter) {
        Ok(tags) => (StatusCode::OK, Json(json!({ "tags": tags }))).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn saved_tags_add(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let tag = payload
        .get("tag")
        .or_else(|| payload.get("emoji"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if tag.is_empty() || tag.chars().count() > 64 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_tag",
            "tag must be 1..=64 characters",
        );
    }
    let Some(msg_id) = payload
        .get("message_id")
        .and_then(|v| v.as_i64())
        .filter(|&id| id > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_message_id",
            "Positive message_id is required",
        );
    };
    let chat_id = match payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&id| id > 0)
    {
        Some(cid) => {
            if let Err(r) = check_active_membership(&state, ChatId(cid), auth.user_id) {
                return r;
            }
            ChatId(cid)
        }
        None => match state.db.get_or_create_saved_chat_id(auth.user_id) {
            Ok(cid) => cid,
            Err(e) => return map_telegram_err(e),
        },
    };
    let title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match state.db.upsert_saved_tag(auth.user_id, chat_id, MsgId(msg_id), tag, title) {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({ "saved": true, "chat_id": chat_id.0, "message_id": msg_id, "tag": tag, "emoji": tag, "title": title })),
        ).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn saved_tags_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let body_val = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    let tag = q
        .get("tag")
        .or_else(|| q.get("emoji"))
        .map(String::as_str)
        .or_else(|| {
            body_val
                .get("tag")
                .or_else(|| body_val.get("emoji"))
                .and_then(|v| v.as_str())
        })
        .map(str::trim)
        .unwrap_or("");
    if tag.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "invalid_tag", "tag is required");
    }
    let chat_id = q
        .get("chat_id")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| body_val.get("chat_id").and_then(|v| v.as_i64()))
        .filter(|&c| c > 0)
        .map(ChatId);
    let msg_id = q
        .get("message_id")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| body_val.get("message_id").and_then(|v| v.as_i64()))
        .filter(|&m| m > 0)
        .map(MsgId);
    match state
        .db
        .delete_saved_tag(auth.user_id, chat_id, msg_id, tag)
    {
        Ok(removed) => (
            StatusCode::OK,
            Json(json!({ "deleted": removed > 0, "removed": removed, "tag": tag })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn saved_tags_delete_path(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(tag): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let clean = tag.trim();
    if clean.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "invalid_tag", "tag is required");
    }
    let chat_id = q
        .get("chat_id")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&c| c > 0)
        .map(ChatId);
    let msg_id = q
        .get("message_id")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&m| m > 0)
        .map(MsgId);
    match state
        .db
        .delete_saved_tag(auth.user_id, chat_id, msg_id, clean)
    {
        Ok(removed) => (
            StatusCode::OK,
            Json(json!({ "deleted": removed > 0, "removed": removed, "tag": clean })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn chat_mark_unread(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let unread = if body.is_empty() {
        true
    } else {
        let payload = match parse_json_object(&body) {
            Ok(v) => v,
            Err(r) => return r,
        };
        payload
            .get("unread")
            .or_else(|| payload.get("marked_unread"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    };
    match state
        .db
        .set_chat_marked_unread(auth.user_id, ChatId(chat_id), unread)
    {
        Ok(saved) => (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "marked_unread": saved, "unread": saved })),
        )
            .into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn reports_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let reason = payload
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if reason.is_empty() || reason.chars().count() > 256 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_reason",
            "Non-empty reason (<= 256 chars) is required",
        );
    }
    let chat_id = payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0);
    let user_id = payload
        .get("user_id")
        .and_then(|v| v.as_u64())
        .filter(|&u| u > 0);
    let message_id = payload
        .get("message_id")
        .and_then(|v| v.as_i64())
        .filter(|&m| m > 0);
    if chat_id.is_none() && user_id.is_none() && message_id.is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_target",
            "At least one of chat_id, user_id, or message_id is required",
        );
    }
    let target_type = payload
        .get("target_type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if message_id.is_some() {
            "message"
        } else if user_id.is_some() {
            "user"
        } else {
            "chat"
        });
    let comment = payload
        .get("comment")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match state.db.create_moderation_report(auth.user_id, target_type, chat_id, user_id, message_id, reason, comment) {
        Ok((report_id, created_at_ms)) => (
            StatusCode::CREATED,
            Json(json!({ "report_id": report_id, "status": "open", "target_type": target_type, "reason": reason, "created_at_ms": created_at_ms })),
        ).into_response(),
        Err(e) => map_telegram_err(e),
    }
}

async fn messages_translate(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let to_lang = payload
        .get("to_lang")
        .or_else(|| payload.get("target_lang"))
        .or_else(|| payload.get("target_language"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if to_lang.len() < 2
        || to_lang.len() > 16
        || !to_lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_target_lang",
            "Valid target language code (2..=16 ASCII) is required",
        );
    }
    let from_lang = payload
        .get("from_lang")
        .or_else(|| payload.get("source_lang"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");

    let opt_cid = payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0);
    let opt_mid = payload
        .get("message_id")
        .and_then(|v| v.as_i64())
        .filter(|&m| m > 0);
    if let (Some(cid), Some(mid)) = (opt_cid, opt_mid) {
        if check_active_membership(&state, ChatId(cid), auth.user_id).is_ok()
            && let Some(rec) = state
                .db
                .get_message(ChatId(cid), MsgId(mid))
                .ok()
                .flatten()
                .filter(|r| r.deleted_at_ms.is_none())
            && !state
                .db
                .is_message_hidden_for_user(auth.user_id, ChatId(cid), MsgId(mid))
                .unwrap_or(false)
            && MessagePipeline::record_to_item(&rec)
                .is_ok_and(|item| matches!(item.content, MessageContent::Encrypted(_)))
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "encrypted_message",
                "Cannot translate E2EE encrypted messages on server",
            );
        }
    }
    if let Some(cid) = opt_cid {
        if state
            .db
            .get_secret_chat(ChatId(cid))
            .ok()
            .flatten()
            .is_some()
        {
            return err_resp(
                StatusCode::FORBIDDEN,
                "e2ee_plaintext_forbidden",
                "Cannot translate messages from a Secret Chat on server",
            );
        }
    }

    let source_text = if let Some(txt) = payload
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        txt.to_string()
    } else if let (Some(cid), Some(mid)) = (opt_cid, opt_mid) {
        if let Err(r) = check_active_membership(&state, ChatId(cid), auth.user_id) {
            return r;
        }
        let Some(rec) = state
            .db
            .get_message(ChatId(cid), MsgId(mid))
            .ok()
            .flatten()
            .filter(|r| r.deleted_at_ms.is_none())
        else {
            return err_resp(StatusCode::NOT_FOUND, "not_found", "Message not found");
        };
        if state
            .db
            .is_message_hidden_for_user(auth.user_id, ChatId(cid), MsgId(mid))
            .unwrap_or(false)
        {
            return err_resp(StatusCode::NOT_FOUND, "not_found", "Message not found");
        }
        let Ok(item) = MessagePipeline::record_to_item(&rec) else {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_message",
                "Could not decode message content",
            );
        };
        if matches!(item.content, MessageContent::Encrypted(_)) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "encrypted_message",
                "Cannot translate E2EE encrypted messages on server",
            );
        }
        extract_message_content_text(&item.content)
    } else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_text",
            "text or (chat_id, message_id) is required",
        );
    };
    if source_text.trim().is_empty() || source_text.chars().count() > 4096 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_text",
            "Text to translate must be 1..=4096 chars",
        );
    }

    let client = crate::security::ssrf::shared_http_client();

    if let Some(lt_url) = std::env::var("TRANSLATE_API_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let mut req_body =
            json!({ "q": source_text, "source": from_lang, "target": to_lang, "format": "text" });
        if let Some(key) = std::env::var("TRANSLATE_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            req_body["api_key"] = json!(key);
        }
        let resp = match client.post(&lt_url).json(&req_body).send().await {
            Ok(r) => r,
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_GATEWAY,
                    "translation_upstream_error",
                    &e.to_string(),
                );
            }
        };
        if !resp.status().is_success() {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "translation_upstream_error",
                &format!("Translation provider HTTP {}", resp.status().as_u16()),
            );
        }
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        let translated = val
            .get("translatedText")
            .or_else(|| val.get("translated_text"))
            .or_else(|| val.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if translated.is_empty() {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "translation_empty",
                "Translation provider returned empty text",
            );
        }
        return (
            StatusCode::OK,
            Json(json!({ "translated_text": translated, "text": translated, "to_lang": to_lang, "from_lang": from_lang, "provider": "libretranslate" })),
        ).into_response();
    }

    let offline_test = std::env::var("GPUI_OFFLINE_TEST").ok().as_deref() == Some("1");
    let ai_endpoint_and_key: Option<(String, String, String)> = if offline_test {
        None
    } else if let Some(gw) = std::env::var("AI_GATEWAY_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let token = std::env::var("AI_GATEWAY_BEARER_TOKEN").unwrap_or_default();
        let model = std::env::var("DEFAULT_AGENT_MODEL").unwrap_or_else(|_| "gpt-4o-mini".into());
        let ep = if gw.ends_with("/chat/completions") {
            gw
        } else {
            format!("{}/v1/chat/completions", gw.trim_end_matches('/'))
        };
        Some((ep, token, model))
    } else if let (Some(base), Some(key)) = (
        std::env::var("OPENAI_API_BASE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        std::env::var("OPENAI_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    ) {
        let model = std::env::var("DEFAULT_AGENT_MODEL").unwrap_or_else(|_| "gpt-4o-mini".into());
        let ep = if base.ends_with("/chat/completions") {
            base
        } else {
            format!("{}/chat/completions", base.trim_end_matches('/'))
        };
        Some((ep, key, model))
    } else if let Some(key) = std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let model = std::env::var("DEFAULT_AGENT_MODEL").unwrap_or_else(|_| "deepseek-chat".into());
        Some((
            "https://api.deepseek.com/v1/chat/completions".into(),
            key,
            model,
        ))
    } else {
        None
    };

    let Some((endpoint, api_key, model)) = ai_endpoint_and_key else {
        let (translated, detected_from) =
            crate::messaging::translator::translate_self_hosted(&source_text, from_lang, to_lang);
        return (
            StatusCode::OK,
            Json(json!({
                "translated_text": translated,
                "text": translated,
                "to_lang": to_lang,
                "from_lang": detected_from,
                "provider": "builtin_self_hosted"
            })),
        )
            .into_response();
    };

    let mut req_builder = client.post(&endpoint).json(&json!({
        "model": model,
        "temperature": 0.1,
        "messages": [
            { "role": "system", "content": format!("Translate the user text into language '{to_lang}'. Output ONLY the translated text without quotes or commentary.") },
            { "role": "user", "content": source_text }
        ]
    }));
    if !api_key.is_empty() {
        req_builder = req_builder.bearer_auth(&api_key);
    }
    let resp = match req_builder.send().await {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                "translation_upstream_error",
                &e.to_string(),
            );
        }
    };
    if !resp.status().is_success() {
        return err_resp(
            StatusCode::BAD_GATEWAY,
            "translation_upstream_error",
            &format!("AI translation gateway HTTP {}", resp.status().as_u16()),
        );
    }
    let val: Value = resp.json().await.unwrap_or(Value::Null);
    let translated = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if translated.is_empty() {
        return err_resp(
            StatusCode::BAD_GATEWAY,
            "translation_empty",
            "Translation gateway returned empty response",
        );
    }
    (
        StatusCode::OK,
        Json(json!({ "translated_text": translated, "text": translated, "to_lang": to_lang, "from_lang": from_lang, "provider": "ai_gateway" })),
    ).into_response()
}

// --- Area 8: Shared Media Pagination (All 13 Types) ---

async fn shared_media_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (chat, _, _) = match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let kind = q
        .get("type")
        .or_else(|| q.get("media_type"))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "media".to_string());
    let before_id = q
        .get("before_id")
        .or_else(|| q.get("offset_id"))
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&v| v > 0);
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, 100);

    if kind == "members" {
        let members = state
            .db
            .get_chat_member_details(ChatId(chat_id))
            .unwrap_or_default();
        let total = members.len();
        let items: Vec<Value> = members
            .into_iter()
            .take(limit)
            .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
            .collect();
        return (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "type": kind, "items": items, "has_more": total > items.len(), "next_before_id": Value::Null, "total": total })),
        ).into_response();
    }
    if kind == "common_groups" {
        let peer_uid = state
            .db
            .get_chat_members(ChatId(chat_id))
            .unwrap_or_default()
            .into_iter()
            .find(|&u| u != auth.user_id);
        let items: Vec<Value> = match peer_uid {
            Some(peer) => state.db.list_common_group_chats(auth.user_id, peer, limit).unwrap_or_default().into_iter()
                .map(|c| json!({ "chat_id": c.chat_id.0, "title": c.title, "username": c.username, "chat_type": c.chat_type }))
                .collect(),
            None => Vec::new(),
        };
        let total = items.len();
        return (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "type": kind, "items": items, "has_more": false, "next_before_id": Value::Null, "total": total })),
        ).into_response();
    }
    if kind == "stories" {
        let peer_uid = state
            .db
            .get_chat_members(ChatId(chat_id))
            .unwrap_or_default()
            .into_iter()
            .find(|&u| u != auth.user_id);
        let items: Vec<Value> = match peer_uid {
            Some(peer) => state
                .db
                .list_active_stories(auth.user_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.user_id == peer.0)
                .take(limit)
                .map(|s| serde_json::to_value(s).unwrap_or(Value::Null))
                .collect(),
            None => Vec::new(),
        };
        let total = items.len();
        return (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "type": kind, "items": items, "has_more": false, "next_before_id": Value::Null, "total": total })),
        ).into_response();
    }
    if kind == "similar_channels" {
        let token = chat.title.split_whitespace().next().unwrap_or("");
        let items: Vec<Value> = state.db.search_public_chats(token, limit).unwrap_or_default().into_iter()
            .filter(|c| c.chat_id != ChatId(chat_id) && c.chat_type == 3)
            .map(|c| json!({ "chat_id": c.chat_id.0, "title": c.title, "username": c.username, "about": c.about }))
            .collect();
        let total = items.len();
        return (
            StatusCode::OK,
            Json(json!({ "chat_id": chat_id, "type": kind, "items": items, "has_more": false, "next_before_id": Value::Null, "total": total })),
        ).into_response();
    }

    match state
        .db
        .list_shared_media_page(ChatId(chat_id), auth.user_id, &kind, before_id, limit)
    {
        Ok((rows, has_more, total)) => {
            let next_before_id = rows.last().map(|r| r.message_id.0);
            let items: Vec<Value> = rows
                .iter()
                .map(|r| format_message_json(&state, r, auth.user_id))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "chat_id": chat_id,
                    "type": kind,
                    "items": items,
                    "has_more": has_more,
                    "next_before_id": if has_more { json!(next_before_id) } else { Value::Null },
                    "total": total,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

// --- Area 9: Stories Reply & Secret Chats Lifecycle ---

async fn stories_reply(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(story_id): Path<String>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let text = payload
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() || text.chars().count() > 4096 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_text",
            "Story reply text must be 1..=4096 chars",
        );
    }
    let entities: Vec<MessageEntity> = payload
        .get("entities")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    if let Err(e) = gpui_telegram_proto::message::validate_message_entities(text, &entities) {
        return err_resp(StatusCode::BAD_REQUEST, "invalid_entities", &e.to_string());
    }
    let (author_id, _privacy, story_caption) =
        match state.db.get_story_for_reply(&story_id, auth.user_id) {
            Ok(res) => res,
            Err(e) => return map_telegram_err(e),
        };
    let dm_chat_id = if author_id == auth.user_id {
        match state.db.get_or_create_saved_chat_id(auth.user_id) {
            Ok(cid) => cid,
            Err(e) => return map_telegram_err(e),
        }
    } else {
        let mut found = None;
        if let Ok(chats) = state.db.list_user_chats(auth.user_id) {
            for c in chats {
                if c.chat_type == 0 {
                    let members = state.db.get_chat_members(c.chat_id).unwrap_or_default();
                    if members.len() == 2 && members.contains(&author_id) {
                        found = Some(c.chat_id);
                        break;
                    }
                }
            }
        }
        match found {
            Some(cid) => cid,
            None => {
                let cid = match state.db.next_chat_id() {
                    Ok(id) => id,
                    Err(e) => return map_telegram_err(e),
                };
                let now_ms = Utc::now().timestamp_millis();
                let title = state
                    .db
                    .get_user(author_id)
                    .ok()
                    .flatten()
                    .map(|u| u.first_name)
                    .unwrap_or_else(|| format!("User {}", author_id.0));
                let rec = crate::db::schema::ChatRecord {
                    chat_id: cid,
                    chat_type: 0,
                    peer_type: 1,
                    title,
                    username: None,
                    about: None,
                    creator_id: auth.user_id,
                    is_forum: false,
                    flags: 0,
                    photo_file_id: None,
                    slowmode_seconds: 0,
                    linked_chat_id: None,
                    pinned_message_id: None,
                    pts: 0,
                    last_message_id: MsgId(0),
                    last_message_date_ms: 0,
                    unread_count: 0,
                    account_generation: 1,
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                };
                let members = vec![
                    crate::db::schema::ChatMemberRecord {
                        chat_id: cid,
                        user_id: auth.user_id,
                        role: "owner".into(),
                        permissions_bitmask: 0xFFFF,
                        admin_title: None,
                        admin_rights: 0x000F_FFFF,
                        banned_rights: 0,
                        until_date_ms: None,
                        joined_at_ms: now_ms,
                        invited_by: None,
                        updated_at_ms: now_ms,
                    },
                    crate::db::schema::ChatMemberRecord {
                        chat_id: cid,
                        user_id: author_id,
                        role: "member".into(),
                        permissions_bitmask: 0xFFFF,
                        admin_title: None,
                        admin_rights: 0,
                        banned_rights: 0,
                        until_date_ms: None,
                        joined_at_ms: now_ms,
                        invited_by: Some(auth.user_id),
                        updated_at_ms: now_ms,
                    },
                ];
                if let Err(e) = state.db.create_chat_with_members(&rec, &members) {
                    return map_telegram_err(e);
                }
                state.gateway_hub.subscribe_chat(cid.0, auth.user_id);
                state.gateway_hub.subscribe_chat(cid.0, author_id);
                cid
            }
        }
    };

    let mut item = MessageItem::new(
        MsgId(0),
        dm_chat_id,
        auth.user_id,
        PeerId::User(author_id),
        MessageContent::Text {
            text: text.to_string(),
            entities,
        },
    );
    item.flags = MessageFlags {
        is_out: true,
        ..Default::default()
    };
    let quote = story_caption
        .filter(|s| !s.trim().is_empty())
        .map(|cap| format!("Story {story_id}: {cap}"))
        .unwrap_or_else(|| format!("Story {story_id}"));
    item.reply_to = Some(gpui_telegram_proto::message::ReplyHeader {
        reply_to_msg_id: MsgId(0),
        reply_to_peer_id: Some(PeerId::User(author_id)),
        quote_text: Some(quote),
    });

    match state.message_pipeline.process_incoming_message_strict(item) {
        Ok(pts_update) => {
            let mid = match &pts_update.event {
                UpdateEvent::NewMessage(m) => m.id.0,
                _ => 0,
            };
            broadcast_chat_pts(&state, dm_chat_id, pts_update.clone());
            (
                StatusCode::CREATED,
                Json(json!({ "story_id": story_id, "chat_id": dm_chat_id.0, "message_id": mid, "pts": pts_update.pts })),
            ).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

fn compute_dh_fingerprint(key_a: &str, key_b: &str) -> String {
    let mut hasher = Sha256::new();
    let (first, second) = if key_a <= key_b {
        (key_a, key_b)
    } else {
        (key_b, key_a)
    };
    hasher.update(first.as_bytes());
    hasher.update(b":");
    hasher.update(second.as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn extract_secret_pub_key(payload: &Value) -> Option<String> {
    payload
        .get("public_key_b64")
        .or_else(|| payload.get("dh_public_key_b64"))
        .or_else(|| payload.get("new_dh_public_key_b64"))
        .or_else(|| payload.get("new_public_key_b64"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn secret_chat_init(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(peer_raw) = payload
        .get("peer_user_id")
        .or_else(|| payload.get("recipient_user_id"))
        .or_else(|| payload.get("user_id"))
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_peer",
            "Positive peer_user_id is required",
        );
    };
    let peer_uid = UserId(peer_raw);
    if peer_uid == auth.user_id {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_peer",
            "Cannot initiate secret chat with yourself",
        );
    }
    let Some(pub_key) = extract_secret_pub_key(&payload) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_public_key",
            "public_key_b64 is required",
        );
    };
    if state.db.get_user(peer_uid).ok().flatten().is_none() {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Peer user not found");
    }
    if state
        .db
        .is_user_blocked(peer_uid, auth.user_id)
        .unwrap_or(false)
        || state
            .db
            .is_user_blocked(auth.user_id, peer_uid)
            .unwrap_or(false)
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "user_is_blocked",
            "Cannot initiate secret chat with a blocked user",
        );
    }
    let device_id = payload
        .get("device_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let ttl_seconds = payload
        .get("ttl_seconds")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(31_536_000) as u32;
    match state
        .db
        .create_secret_chat(auth.user_id, peer_uid, device_id, &pub_key, ttl_seconds)
    {
        Ok(sc) => {
            state.gateway_hub.subscribe_chat(sc.chat_id, auth.user_id);
            state.gateway_hub.subscribe_chat(sc.chat_id, peer_uid);
            let ev = WsServerFrame::Update(UpdateEvent::SecretChatUpdated {
                chat_id: ChatId(sc.chat_id),
                state: sc.state.clone(),
                peer_public_key_b64: Some(pub_key),
                key_fingerprint: sc.key_fingerprint.clone(),
                ttl_seconds: Some(sc.ttl_seconds),
            });
            state
                .gateway_hub
                .broadcast_to_user(auth.user_id, ev.clone());
            state.gateway_hub.broadcast_to_user(peer_uid, ev);
            (StatusCode::CREATED, Json(sc)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn secret_chat_accept(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(cid) = payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_id",
            "Positive chat_id is required",
        );
    };
    let Some(pub_key) = extract_secret_pub_key(&payload) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_public_key",
            "public_key_b64 is required",
        );
    };
    let Some(sc) = state.db.get_secret_chat(ChatId(cid)).ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Secret chat not found");
    };
    if sc.recipient_user_id != auth.user_id.0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the recipient can accept this secret chat",
        );
    }
    if sc.state != "requested" {
        return err_resp(
            StatusCode::CONFLICT,
            "invalid_state",
            "Secret chat is not in requested state",
        );
    }
    let fingerprint = payload
        .get("key_fingerprint")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| compute_dh_fingerprint(&sc.initiator_public_key_b64, &pub_key));
    let device_id = payload.get("device_id").and_then(|v| v.as_str());
    match state
        .db
        .accept_secret_chat(ChatId(cid), device_id, &pub_key, &fingerprint)
    {
        Ok(updated) => {
            let ev = WsServerFrame::Update(UpdateEvent::SecretChatUpdated {
                chat_id: ChatId(cid),
                state: updated.state.clone(),
                peer_public_key_b64: Some(pub_key),
                key_fingerprint: updated.key_fingerprint.clone(),
                ttl_seconds: Some(updated.ttl_seconds),
            });
            state
                .gateway_hub
                .broadcast_to_user(UserId(updated.initiator_user_id), ev.clone());
            state
                .gateway_hub
                .broadcast_to_user(UserId(updated.recipient_user_id), ev);
            (StatusCode::OK, Json(updated)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn secret_chat_rekey(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(cid) = payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_id",
            "Positive chat_id is required",
        );
    };
    let Some(pub_key) = extract_secret_pub_key(&payload) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_public_key",
            "public_key_b64 is required",
        );
    };
    let Some(sc) = state.db.get_secret_chat(ChatId(cid)).ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Secret chat not found");
    };
    if sc.initiator_user_id != auth.user_id.0 && sc.recipient_user_id != auth.user_id.0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller is not a participant of this secret chat",
        );
    }
    if sc.state != "ready" {
        return err_resp(
            StatusCode::CONFLICT,
            "invalid_state",
            "Secret chat must be ready before rekeying",
        );
    }
    let other_key = if auth.user_id.0 == sc.initiator_user_id {
        sc.recipient_public_key_b64.as_deref().unwrap_or("")
    } else {
        &sc.initiator_public_key_b64
    };
    let fingerprint = payload
        .get("key_fingerprint")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| compute_dh_fingerprint(&pub_key, other_key));
    match state
        .db
        .rekey_secret_chat(ChatId(cid), auth.user_id, &pub_key, &fingerprint)
    {
        Ok(updated) => {
            let ev = WsServerFrame::Update(UpdateEvent::SecretChatUpdated {
                chat_id: ChatId(cid),
                state: "rekeyed".into(),
                peer_public_key_b64: Some(pub_key),
                key_fingerprint: updated.key_fingerprint.clone(),
                ttl_seconds: Some(updated.ttl_seconds),
            });
            state
                .gateway_hub
                .broadcast_to_user(UserId(updated.initiator_user_id), ev.clone());
            state
                .gateway_hub
                .broadcast_to_user(UserId(updated.recipient_user_id), ev);
            (StatusCode::OK, Json(updated)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn secret_chat_destroy(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(cid) = payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_id",
            "Positive chat_id is required",
        );
    };
    let Some(sc) = state.db.get_secret_chat(ChatId(cid)).ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Secret chat not found");
    };
    if sc.initiator_user_id != auth.user_id.0 && sc.recipient_user_id != auth.user_id.0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller is not a participant of this secret chat",
        );
    }
    match state.db.destroy_secret_chat(ChatId(cid)) {
        Ok(destroyed) => {
            let _ = state.search_indexer.delete_chat(cid.to_string()).await;
            let _ = state.search_indexer.commit().await;
            let ev = WsServerFrame::Update(UpdateEvent::SecretChatUpdated {
                chat_id: ChatId(cid),
                state: "destroyed".into(),
                peer_public_key_b64: None,
                key_fingerprint: None,
                ttl_seconds: None,
            });
            state
                .gateway_hub
                .broadcast_to_user(UserId(destroyed.initiator_user_id), ev.clone());
            state
                .gateway_hub
                .broadcast_to_user(UserId(destroyed.recipient_user_id), ev);
            (StatusCode::OK, Json(destroyed)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

async fn secret_chat_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    let Some(sc) = state.db.get_secret_chat(ChatId(chat_id)).ok().flatten() else {
        return err_resp(StatusCode::NOT_FOUND, "not_found", "Secret chat not found");
    };
    if sc.initiator_user_id != auth.user_id.0 && sc.recipient_user_id != auth.user_id.0 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller is not a participant of this secret chat",
        );
    }
    (StatusCode::OK, Json(sc)).into_response()
}

// --- Area 9: Group Voice/Video Calls (SFU) Routes ---

fn extract_group_call_chat_id(payload: &Value) -> Result<ChatId, Response> {
    payload
        .get("chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0)
        .map(ChatId)
        .ok_or_else(|| {
            err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_chat_id",
                "Positive chat_id is required",
            )
        })
}

async fn group_call_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match extract_group_call_chat_id(&payload) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (chat, member, is_admin) = match check_active_membership(&state, chat_id, auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if matches!(chat.chat_type, 2 | 3) {
        let is_creator = chat.creator_id == auth.user_id;
        let can_manage = is_creator
            || (is_admin
                && (member.as_ref().map(|m| m.admin_rights).unwrap_or(0)
                    & ADMIN_RIGHTS_MANAGE_CALL)
                    != 0);
        if !can_manage {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Admin manage_call permission required to create group call",
            );
        }
    }
    let title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let muted = payload
        .get("muted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let video_enabled = payload
        .get("video_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    state.signaling_hub.join_sfu_room(chat_id, auth.user_id);
    let (ev, json_body) = {
        let mut rooms = state.group_calls.write();
        let room = rooms.entry(chat_id).or_insert_with(|| GroupCallRoomState {
            room_id: format!("gcall_{}", uuid::Uuid::new_v4().simple()),
            chat_id,
            title: title.clone(),
            created_by: auth.user_id,
            created_at_ms: Utc::now().timestamp_millis(),
            participants: HashMap::new(),
            active_speakers: Vec::new(),
            screen_sharer: None,
        });
        room.participants.insert(
            auth.user_id,
            GroupCallParticipantDto {
                user_id: auth.user_id,
                muted,
                hand_raised: false,
                screen_sharing: false,
                video_enabled,
            },
        );
        if !muted && !room.active_speakers.contains(&auth.user_id) {
            room.active_speakers.push(auth.user_id);
        }
        let subs: Vec<u64> = state
            .signaling_hub
            .get_sfu_subscribers(chat_id)
            .into_iter()
            .map(|u| u.0)
            .collect();
        (room.to_update_event(), room.to_json(subs))
    };
    broadcast_chat_event(&state, chat_id, ev);
    (StatusCode::CREATED, Json(json_body)).into_response()
}

async fn group_call_join(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match extract_group_call_chat_id(&payload) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = check_active_membership(&state, chat_id, auth.user_id) {
        return r;
    }
    let muted = payload
        .get("muted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let video_enabled = payload
        .get("video_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let result = {
        let mut rooms = state.group_calls.write();
        let Some(room) = rooms.get_mut(&chat_id) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "group_call_not_found",
                "No active group call in this chat",
            );
        };
        state.signaling_hub.join_sfu_room(chat_id, auth.user_id);
        room.participants.insert(
            auth.user_id,
            GroupCallParticipantDto {
                user_id: auth.user_id,
                muted,
                hand_raised: false,
                screen_sharing: false,
                video_enabled,
            },
        );
        if !muted && !room.active_speakers.contains(&auth.user_id) {
            room.active_speakers.push(auth.user_id);
        }
        let subs: Vec<u64> = state
            .signaling_hub
            .get_sfu_subscribers(chat_id)
            .into_iter()
            .map(|u| u.0)
            .collect();
        (room.to_update_event(), room.to_json(subs))
    };
    broadcast_chat_event(&state, chat_id, result.0);
    (StatusCode::OK, Json(result.1)).into_response()
}

async fn group_call_leave(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match extract_group_call_chat_id(&payload) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = check_active_membership(&state, chat_id, auth.user_id) {
        return r;
    }
    state.signaling_hub.leave_sfu_room(chat_id, auth.user_id);
    let (ev, resp_body) = {
        let mut rooms = state.group_calls.write();
        let Some(room) = rooms.get_mut(&chat_id) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "group_call_not_found",
                "No active group call in this chat",
            );
        };
        room.participants.remove(&auth.user_id);
        room.active_speakers.retain(|&u| u != auth.user_id);
        if room.screen_sharer == Some(auth.user_id) {
            room.screen_sharer = None;
        }
        let room_id = room.room_id.clone();
        let empty = room.participants.is_empty();
        let ev = room.to_update_event();
        if empty {
            rooms.remove(&chat_id);
            (
                ev,
                json!({ "left": true, "ended": true, "active": false, "chat_id": chat_id.0, "room_id": room_id }),
            )
        } else {
            let subs: Vec<u64> = state
                .signaling_hub
                .get_sfu_subscribers(chat_id)
                .into_iter()
                .map(|u| u.0)
                .collect();
            let mut body_val = room.to_json(subs);
            if let Some(obj) = body_val.as_object_mut() {
                obj.insert("left".into(), json!(true));
            }
            (ev, body_val)
        }
    };
    broadcast_chat_event(&state, chat_id, ev);
    (StatusCode::OK, Json(resp_body)).into_response()
}

async fn group_call_mute(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match extract_group_call_chat_id(&payload) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let (chat, member, is_admin) = match check_active_membership(&state, chat_id, auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let target_uid = payload
        .get("target_user_id")
        .or_else(|| payload.get("user_id"))
        .and_then(|v| v.as_u64())
        .map(UserId)
        .unwrap_or(auth.user_id);
    if target_uid != auth.user_id {
        let can_manage = chat.creator_id == auth.user_id
            || (is_admin
                && (member.as_ref().map(|m| m.admin_rights).unwrap_or(0)
                    & ADMIN_RIGHTS_MANAGE_CALL)
                    != 0);
        if !can_manage {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Admin manage_call permission required to mute another participant",
            );
        }
    }
    let muted = payload
        .get("muted")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let result = {
        let mut rooms = state.group_calls.write();
        let Some(room) = rooms.get_mut(&chat_id) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "group_call_not_found",
                "No active group call in this chat",
            );
        };
        let Some(p) = room.participants.get_mut(&target_uid) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "participant_not_found",
                "User is not in this group call",
            );
        };
        p.muted = muted;
        if muted {
            room.active_speakers.retain(|&u| u != target_uid);
        } else if !room.active_speakers.contains(&target_uid) {
            room.active_speakers.push(target_uid);
        }
        let subs: Vec<u64> = state
            .signaling_hub
            .get_sfu_subscribers(chat_id)
            .into_iter()
            .map(|u| u.0)
            .collect();
        (room.to_update_event(), room.to_json(subs))
    };
    broadcast_chat_event(&state, chat_id, result.0);
    (StatusCode::OK, Json(result.1)).into_response()
}

async fn group_call_raise_hand(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match extract_group_call_chat_id(&payload) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = check_active_membership(&state, chat_id, auth.user_id) {
        return r;
    }
    let raised = payload
        .get("raised")
        .or_else(|| payload.get("hand_raised"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let result = {
        let mut rooms = state.group_calls.write();
        let Some(room) = rooms.get_mut(&chat_id) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "group_call_not_found",
                "No active group call in this chat",
            );
        };
        let Some(p) = room.participants.get_mut(&auth.user_id) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "participant_not_found",
                "Caller is not in this group call",
            );
        };
        p.hand_raised = raised;
        let subs: Vec<u64> = state
            .signaling_hub
            .get_sfu_subscribers(chat_id)
            .into_iter()
            .map(|u| u.0)
            .collect();
        (room.to_update_event(), room.to_json(subs))
    };
    broadcast_chat_event(&state, chat_id, result.0);
    (StatusCode::OK, Json(result.1)).into_response()
}

async fn group_call_screen_share(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match extract_group_call_chat_id(&payload) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = check_active_membership(&state, chat_id, auth.user_id) {
        return r;
    }
    let enabled = payload
        .get("enabled")
        .or_else(|| payload.get("active"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let result = {
        let mut rooms = state.group_calls.write();
        let Some(room) = rooms.get_mut(&chat_id) else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "group_call_not_found",
                "No active group call in this chat",
            );
        };
        if !room.participants.contains_key(&auth.user_id) {
            return err_resp(
                StatusCode::NOT_FOUND,
                "participant_not_found",
                "Caller is not in this group call",
            );
        }
        if enabled {
            for p in room.participants.values_mut() {
                p.screen_sharing = p.user_id == auth.user_id;
            }
            room.screen_sharer = Some(auth.user_id);
        } else {
            if let Some(p) = room.participants.get_mut(&auth.user_id) {
                p.screen_sharing = false;
            }
            if room.screen_sharer == Some(auth.user_id) {
                room.screen_sharer = None;
            }
        }
        let subs: Vec<u64> = state
            .signaling_hub
            .get_sfu_subscribers(chat_id)
            .into_iter()
            .map(|u| u.0)
            .collect();
        (room.to_update_event(), room.to_json(subs))
    };
    broadcast_chat_event(&state, chat_id, result.0);
    (StatusCode::OK, Json(result.1)).into_response()
}

async fn group_call_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
) -> Response {
    if let Err(r) = check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        return r;
    }
    let rooms = state.group_calls.read();
    let Some(room) = rooms.get(&ChatId(chat_id)) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "group_call_not_found",
            "No active group call in this chat",
        );
    };
    let subs: Vec<u64> = state
        .signaling_hub
        .get_sfu_subscribers(ChatId(chat_id))
        .into_iter()
        .map(|u| u.0)
        .collect();
    (StatusCode::OK, Json(room.to_json(subs))).into_response()
}
