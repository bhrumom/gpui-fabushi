use crate::db::ServerDatabase;
use crate::db::miniapp_store::BotRegistryRecord;
use crate::db::schema::{ChatMemberRecord, ChatRecord, ForumTopicRecord, UserRecord};
use crate::messaging::permissions::{
    ADMIN_RIGHTS_ADD_ADMINS, ADMIN_RIGHTS_ANONYMOUS, ADMIN_RIGHTS_BAN_USERS,
    ADMIN_RIGHTS_CHANGE_INFO, ADMIN_RIGHTS_DELETE_MESSAGES, ADMIN_RIGHTS_DELETE_STORIES,
    ADMIN_RIGHTS_EDIT_MESSAGES, ADMIN_RIGHTS_EDIT_STORIES, ADMIN_RIGHTS_INVITE_USERS,
    ADMIN_RIGHTS_MANAGE_CALL, ADMIN_RIGHTS_MANAGE_TOPICS, ADMIN_RIGHTS_OTHER,
    ADMIN_RIGHTS_PIN_MESSAGES, ADMIN_RIGHTS_POST_MESSAGES, ADMIN_RIGHTS_POST_STORIES,
    RESTRICT_ADD_PARTICIPANTS, RESTRICT_CHANGE_INFO, RESTRICT_CREATE_TOPICS, RESTRICT_EMBED_LINKS,
    RESTRICT_PIN_MESSAGES, RESTRICT_SEND_AUDIO, RESTRICT_SEND_FILES, RESTRICT_SEND_GIFS,
    RESTRICT_SEND_MESSAGES, RESTRICT_SEND_PHOTOS, RESTRICT_SEND_POLLS, RESTRICT_SEND_STICKERS,
    RESTRICT_SEND_VIDEO_NOTES, RESTRICT_SEND_VIDEOS, RESTRICT_SEND_VOICE, banned_rights_to_json,
    parse_admin_rights, parse_banned_rights, record_admin_log_event,
};
use crate::routes::telegram_bot_api::{
    BotTargetChat, bot_err, bot_ok, param_bool, param_i64, param_str,
    record_chat_member_change_for_bots, resolve_bot_target_chat, tg_bot_user_json,
    tg_group_chat_json, tg_private_chat_json, tg_user_json,
};
use crate::server::AppState;
use axum::http::StatusCode;
use axum::response::Response;
use gpui_telegram_core::types::{ChatFlags, TopicId, UserId};
use gpui_telegram_proto::contracts::{ForumTopicDto, InviteLinkDto};
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub(crate) fn role_to_tg_status(role: &str) -> &'static str {
    match role.trim().to_ascii_lowercase().as_str() {
        "owner" | "creator" => "creator",
        "admin" | "administrator" => "administrator",
        "restricted" => "restricted",
        "kicked" | "banned" => "kicked",
        "left" => "left",
        _ => "member",
    }
}

pub(crate) fn tg_chat_member_json(
    user: &UserRecord,
    member: Option<&ChatMemberRecord>,
    is_creator: bool,
) -> Value {
    let status = if is_creator {
        "creator"
    } else if let Some(m) = member {
        role_to_tg_status(&m.role)
    } else {
        "left"
    };
    let mut obj = Map::new();
    obj.insert("status".into(), json!(status));
    obj.insert("user".into(), tg_user_json(user));
    if let Some(m) = member {
        if matches!(status, "creator" | "administrator") {
            obj.insert(
                "is_anonymous".into(),
                json!((m.admin_rights & ADMIN_RIGHTS_ANONYMOUS) != 0),
            );
            if let Some(ref ct) = m.admin_title {
                if !ct.trim().is_empty() {
                    obj.insert("custom_title".into(), json!(ct));
                }
            }
        }
        if status == "administrator" {
            let r = m.admin_rights;
            obj.insert("can_be_edited".into(), json!(true));
            obj.insert(
                "can_manage_chat".into(),
                json!((r & ADMIN_RIGHTS_OTHER) != 0 || r != 0),
            );
            obj.insert(
                "can_change_info".into(),
                json!((r & ADMIN_RIGHTS_CHANGE_INFO) != 0),
            );
            obj.insert(
                "can_post_messages".into(),
                json!((r & ADMIN_RIGHTS_POST_MESSAGES) != 0),
            );
            obj.insert(
                "can_edit_messages".into(),
                json!((r & ADMIN_RIGHTS_EDIT_MESSAGES) != 0),
            );
            obj.insert(
                "can_delete_messages".into(),
                json!((r & ADMIN_RIGHTS_DELETE_MESSAGES) != 0),
            );
            obj.insert(
                "can_invite_users".into(),
                json!((r & ADMIN_RIGHTS_INVITE_USERS) != 0),
            );
            obj.insert(
                "can_restrict_members".into(),
                json!((r & ADMIN_RIGHTS_BAN_USERS) != 0),
            );
            obj.insert(
                "can_pin_messages".into(),
                json!((r & ADMIN_RIGHTS_PIN_MESSAGES) != 0),
            );
            obj.insert(
                "can_manage_topics".into(),
                json!((r & ADMIN_RIGHTS_MANAGE_TOPICS) != 0),
            );
            obj.insert(
                "can_promote_members".into(),
                json!((r & ADMIN_RIGHTS_ADD_ADMINS) != 0),
            );
            obj.insert(
                "can_manage_video_chats".into(),
                json!((r & ADMIN_RIGHTS_MANAGE_CALL) != 0),
            );
            obj.insert(
                "can_post_stories".into(),
                json!((r & ADMIN_RIGHTS_POST_STORIES) != 0),
            );
            obj.insert(
                "can_edit_stories".into(),
                json!((r & ADMIN_RIGHTS_EDIT_STORIES) != 0),
            );
            obj.insert(
                "can_delete_stories".into(),
                json!((r & ADMIN_RIGHTS_DELETE_STORIES) != 0),
            );
        } else if status == "restricted" {
            let b = m.banned_rights;
            obj.insert("is_member".into(), json!(true));
            obj.insert(
                "can_send_messages".into(),
                json!((b & RESTRICT_SEND_MESSAGES) == 0),
            );
            obj.insert(
                "can_send_audios".into(),
                json!((b & RESTRICT_SEND_AUDIO) == 0),
            );
            obj.insert(
                "can_send_documents".into(),
                json!((b & RESTRICT_SEND_FILES) == 0),
            );
            obj.insert(
                "can_send_photos".into(),
                json!((b & RESTRICT_SEND_PHOTOS) == 0),
            );
            obj.insert(
                "can_send_videos".into(),
                json!((b & RESTRICT_SEND_VIDEOS) == 0),
            );
            obj.insert(
                "can_send_video_notes".into(),
                json!((b & RESTRICT_SEND_VIDEO_NOTES) == 0),
            );
            obj.insert(
                "can_send_voice_notes".into(),
                json!((b & RESTRICT_SEND_VOICE) == 0),
            );
            obj.insert(
                "can_send_polls".into(),
                json!((b & RESTRICT_SEND_POLLS) == 0),
            );
            obj.insert(
                "can_send_other_messages".into(),
                json!((b & (RESTRICT_SEND_STICKERS | RESTRICT_SEND_GIFS)) == 0),
            );
            obj.insert(
                "can_add_web_page_previews".into(),
                json!((b & RESTRICT_EMBED_LINKS) == 0),
            );
            obj.insert(
                "can_change_info".into(),
                json!((b & RESTRICT_CHANGE_INFO) == 0),
            );
            obj.insert(
                "can_invite_users".into(),
                json!((b & RESTRICT_ADD_PARTICIPANTS) == 0),
            );
            obj.insert(
                "can_pin_messages".into(),
                json!((b & RESTRICT_PIN_MESSAGES) == 0),
            );
            obj.insert(
                "can_manage_topics".into(),
                json!((b & RESTRICT_CREATE_TOPICS) == 0),
            );
            if let Some(u) = m.until_date_ms.filter(|&v| v > 0) {
                obj.insert("until_date".into(), json!(u / 1000));
            }
        } else if status == "kicked" {
            if let Some(u) = m.until_date_ms.filter(|&v| v > 0) {
                obj.insert("until_date".into(), json!(u / 1000));
            }
        }
    }
    Value::Object(obj)
}

fn require_bot_group_chat(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Result<ChatRecord, Response> {
    match resolve_bot_target_chat(state, bot, params.get("chat_id"))? {
        BotTargetChat::GroupChat { chat } => Ok(chat),
        BotTargetChat::PrivateUser { .. } => Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: method is available only for groups, supergroups, and channels",
        )),
    }
}

fn require_bot_admin_right(
    state: &AppState,
    bot: &BotRegistryRecord,
    chat: &ChatRecord,
    required_bit: u32,
) -> Result<(), Response> {
    let bot_uid = UserId(bot.bot_user_id as u64);
    if chat.creator_id == bot_uid {
        return Ok(());
    }
    let Some(member) = state
        .db
        .get_chat_member(chat.chat_id, bot_uid)
        .ok()
        .flatten()
    else {
        return Err(bot_err(
            StatusCode::FORBIDDEN,
            403,
            "Forbidden: bot is not a member of the chat",
        ));
    };
    let role = member.role.trim().to_ascii_lowercase();
    if matches!(role.as_str(), "owner" | "creator") {
        return Ok(());
    }
    if matches!(role.as_str(), "admin" | "administrator")
        && (required_bit == 0 || (member.admin_rights & required_bit) != 0)
    {
        return Ok(());
    }
    Err(bot_err(
        StatusCode::BAD_REQUEST,
        400,
        "Bad Request: not enough rights to perform this action in the chat",
    ))
}

fn tg_invite_link_json(bot: &BotRegistryRecord, inv: &InviteLinkDto) -> Value {
    let mut obj = Map::new();
    obj.insert("invite_link".into(), json!(inv.link));
    obj.insert("creator".into(), tg_bot_user_json(bot));
    obj.insert("creates_join_request".into(), json!(inv.request_needed));
    obj.insert("is_primary".into(), json!(false));
    obj.insert("is_revoked".into(), json!(inv.is_revoked));
    if let Some(ref name) = inv.title {
        obj.insert("name".into(), json!(name));
    }
    if let Some(exp_ms) = inv.expire_date_ms {
        obj.insert("expire_date".into(), json!(exp_ms / 1000));
    }
    if let Some(lim) = inv.usage_limit {
        obj.insert("member_limit".into(), json!(lim));
    }
    Value::Object(obj)
}

pub(crate) fn handle_get_chat(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let target = match resolve_bot_target_chat(state, bot, params.get("chat_id")) {
        Ok(t) => t,
        Err(r) => return r,
    };
    match target {
        BotTargetChat::PrivateUser {
            user,
            existing_chat,
        } => {
            let bot_uid = UserId(bot.bot_user_id as u64);
            if state
                .db
                .is_user_blocked(user.user_id, bot_uid)
                .unwrap_or(false)
                || state
                    .db
                    .is_user_blocked(bot_uid, user.user_id)
                    .unwrap_or(false)
            {
                return bot_err(
                    StatusCode::FORBIDDEN,
                    403,
                    "Forbidden: bot was blocked by the user",
                );
            }
            let has_perm = state
                .db
                .get_user_bot_permission(user.user_id.0 as i64, bot.bot_user_id)
                .ok()
                .is_some_and(|p| p.allows_write_to_pm || p.has_started_chat);
            let shares_chat = existing_chat.is_some()
                || has_perm
                || state
                    .db
                    .list_user_chats(bot_uid)
                    .unwrap_or_default()
                    .into_iter()
                    .any(|c| {
                        state
                            .db
                            .is_user_in_chat(c.chat_id, user.user_id)
                            .unwrap_or(false)
                    });
            if !shares_chat {
                return bot_err(StatusCode::BAD_REQUEST, 400, "Bad Request: chat not found");
            }
            let mut obj = match tg_private_chat_json(&user) {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            let bio_allowed = crate::routes::privacy::evaluate_privacy_rule(
                &state.db,
                user.user_id,
                bot_uid,
                crate::routes::privacy::PrivacyCategory::Bio,
            );
            if bio_allowed {
                if let Some(bio) = user.bio.as_deref().filter(|s| !s.trim().is_empty()) {
                    obj.insert("bio".into(), json!(bio));
                }
            }
            bot_ok(Value::Object(obj))
        }
        BotTargetChat::GroupChat { chat } => {
            let mut obj = match tg_group_chat_json(&chat) {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            if let Some(about) = chat.about.as_deref().filter(|s| !s.trim().is_empty()) {
                obj.insert("description".into(), json!(about));
            }
            if chat.is_forum {
                obj.insert("is_forum".into(), json!(true));
            }
            if chat.slowmode_seconds > 0 {
                obj.insert("slow_mode_delay".into(), json!(chat.slowmode_seconds));
            }
            if let Some(lc) = chat.linked_chat_id {
                obj.insert("linked_chat_id".into(), json!(lc.0));
            }
            if (chat.flags & ChatFlags::BIT_NO_FORWARDS) != 0 {
                obj.insert("has_protected_content".into(), json!(true));
            }
            let dbr = state
                .db
                .get_chat_default_banned_rights(chat.chat_id)
                .unwrap_or(0);
            obj.insert("permissions".into(), banned_rights_to_json(dbr));
            bot_ok(Value::Object(obj))
        }
    }
}

pub(crate) fn handle_get_chat_member(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target = match resolve_bot_target_chat(state, bot, params.get("chat_id")) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(user) = state.db.get_user(UserId(uid_raw as u64)).ok().flatten() else {
        return bot_err(StatusCode::BAD_REQUEST, 400, "Bad Request: user not found");
    };
    match target {
        BotTargetChat::PrivateUser { existing_chat, .. } => {
            let member = existing_chat.as_ref().and_then(|c| {
                state
                    .db
                    .get_chat_member(c.chat_id, user.user_id)
                    .ok()
                    .flatten()
            });
            bot_ok(tg_chat_member_json(&user, member.as_ref(), false))
        }
        BotTargetChat::GroupChat { chat } => {
            let member = state
                .db
                .get_chat_member(chat.chat_id, user.user_id)
                .ok()
                .flatten();
            let is_creator = chat.creator_id == user.user_id;
            bot_ok(tg_chat_member_json(&user, member.as_ref(), is_creator))
        }
    }
}

pub(crate) fn handle_get_chat_member_count(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let target = match resolve_bot_target_chat(state, bot, params.get("chat_id")) {
        Ok(t) => t,
        Err(r) => return r,
    };
    match target {
        BotTargetChat::PrivateUser { .. } => bot_ok(json!(2)),
        BotTargetChat::GroupChat { chat } => {
            let details = state
                .db
                .get_chat_member_details(chat.chat_id)
                .unwrap_or_default();
            let count = details
                .iter()
                .filter(|m| !ServerDatabase::is_inactive_member_role(&m.role))
                .count();
            bot_ok(json!(count))
        }
    }
}

pub(crate) fn handle_get_chat_administrators(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let details = state
        .db
        .get_chat_member_details(chat.chat_id)
        .unwrap_or_default();
    let mut admins = Vec::new();
    for d in details {
        let is_creator = chat.creator_id == d.user_id
            || d.role.eq_ignore_ascii_case("creator")
            || d.role.eq_ignore_ascii_case("owner");
        if is_creator || ServerDatabase::is_admin_member_role(&d.role) {
            if let Ok(Some(user)) = state.db.get_user(d.user_id) {
                let member = state
                    .db
                    .get_chat_member(chat.chat_id, d.user_id)
                    .ok()
                    .flatten();
                admins.push(tg_chat_member_json(&user, member.as_ref(), is_creator));
            }
        }
    }
    bot_ok(Value::Array(admins))
}

pub(crate) fn handle_ban_chat_member(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_BAN_USERS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target_uid = UserId(uid_raw as u64);
    if chat.creator_id == target_uid {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: can't remove chat owner",
        );
    }
    let prev_role = state
        .db
        .get_chat_member(chat.chat_id, target_uid)
        .ok()
        .flatten()
        .map(|m| m.role)
        .unwrap_or_else(|| "left".into());
    let now_ms = chrono::Utc::now().timestamp_millis();
    let until_date_ms = param_i64(params, "until_date")
        .filter(|&v| v > 0)
        .map(|s| if s > 10_000_000_000 { s } else { s * 1000 });
    let rec = ChatMemberRecord {
        chat_id: chat.chat_id,
        user_id: target_uid,
        role: "kicked".to_string(),
        permissions_bitmask: 0,
        admin_title: None,
        admin_rights: 0,
        banned_rights: crate::messaging::permissions::RESTRICT_VIEW_MESSAGES
            | crate::messaging::permissions::RESTRICT_SEND_MESSAGES,
        until_date_ms,
        joined_at_ms: now_ms,
        invited_by: None,
        updated_at_ms: now_ms,
    };
    if let Err(e) = state.db.add_chat_member(&rec) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    state
        .gateway_hub
        .unsubscribe_chat(chat.chat_id.0, target_uid);
    let bot_uid = UserId(bot.bot_user_id as u64);
    record_admin_log_event(
        &state.db,
        &state.gateway_hub,
        chat.chat_id,
        bot_uid,
        "member_banned",
        Some(target_uid),
        None,
        Some(&json!({ "role": prev_role })),
        Some(&json!({ "role": "kicked", "until_date_ms": until_date_ms })),
    );
    record_chat_member_change_for_bots(
        state,
        chat.chat_id,
        bot_uid,
        target_uid,
        &prev_role,
        "kicked",
    );
    bot_ok(json!(true))
}

pub(crate) fn handle_unban_chat_member(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_BAN_USERS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target_uid = UserId(uid_raw as u64);
    let only_if_banned = param_bool(params, "only_if_banned").unwrap_or(false);
    let existing = state
        .db
        .get_chat_member(chat.chat_id, target_uid)
        .ok()
        .flatten();
    if let Some(m) = existing {
        let is_banned = matches!(
            m.role.trim().to_ascii_lowercase().as_str(),
            "kicked" | "banned"
        );
        if only_if_banned && !is_banned {
            return bot_ok(json!(true));
        }
        let _ = state.db.remove_chat_member(chat.chat_id, target_uid);
        let bot_uid = UserId(bot.bot_user_id as u64);
        record_admin_log_event(
            &state.db,
            &state.gateway_hub,
            chat.chat_id,
            bot_uid,
            "member_updated",
            Some(target_uid),
            None,
            Some(&json!({ "role": m.role })),
            Some(&json!({ "role": "left" })),
        );
        record_chat_member_change_for_bots(
            state,
            chat.chat_id,
            bot_uid,
            target_uid,
            &m.role,
            "left",
        );
    }
    bot_ok(json!(true))
}

pub(crate) fn handle_restrict_chat_member(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_BAN_USERS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target_uid = UserId(uid_raw as u64);
    if chat.creator_id == target_uid {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: can't restrict chat owner",
        );
    }
    let perm_val = match params.get("permissions") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) => Some(v.clone()),
        None => None,
    };
    let banned_rights = perm_val
        .as_ref()
        .and_then(parse_banned_rights)
        .unwrap_or(RESTRICT_SEND_MESSAGES);
    let existing = state
        .db
        .get_chat_member(chat.chat_id, target_uid)
        .ok()
        .flatten();
    let prev_role = existing
        .as_ref()
        .map(|m| m.role.clone())
        .unwrap_or_else(|| "member".into());
    let now_ms = chrono::Utc::now().timestamp_millis();
    let until_date_ms = param_i64(params, "until_date")
        .filter(|&v| v > 0)
        .map(|s| if s > 10_000_000_000 { s } else { s * 1000 });
    let new_role = if banned_rights == 0 {
        "member"
    } else {
        "restricted"
    };
    let rec = ChatMemberRecord {
        chat_id: chat.chat_id,
        user_id: target_uid,
        role: new_role.to_string(),
        permissions_bitmask: existing
            .as_ref()
            .map(|m| m.permissions_bitmask)
            .unwrap_or(0xFFFF),
        admin_title: None,
        admin_rights: 0,
        banned_rights,
        until_date_ms,
        joined_at_ms: existing.as_ref().map(|m| m.joined_at_ms).unwrap_or(now_ms),
        invited_by: existing.and_then(|m| m.invited_by),
        updated_at_ms: now_ms,
    };
    if let Err(e) = state.db.add_chat_member(&rec) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    let bot_uid = UserId(bot.bot_user_id as u64);
    record_admin_log_event(
        &state.db,
        &state.gateway_hub,
        chat.chat_id,
        bot_uid,
        "member_restricted",
        Some(target_uid),
        None,
        Some(&json!({ "role": prev_role })),
        Some(
            &json!({ "role": new_role, "banned_rights": banned_rights, "until_date_ms": until_date_ms }),
        ),
    );
    record_chat_member_change_for_bots(
        state,
        chat.chat_id,
        bot_uid,
        target_uid,
        &prev_role,
        new_role,
    );
    bot_ok(json!(true))
}

pub(crate) fn handle_promote_chat_member(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_ADD_ADMINS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target_uid = UserId(uid_raw as u64);
    if chat.creator_id == target_uid {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: can't modify chat owner",
        );
    }
    let Some(existing) = state
        .db
        .get_chat_member(chat.chat_id, target_uid)
        .ok()
        .flatten()
    else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user is not a member of the chat",
        );
    };
    let bot_uid = UserId(bot.bot_user_id as u64);
    let bot_is_creator = chat.creator_id == bot_uid;
    let bot_member = state
        .db
        .get_chat_member(chat.chat_id, bot_uid)
        .ok()
        .flatten();
    let bot_rights = bot_member.as_ref().map(|m| m.admin_rights).unwrap_or(0);
    if !bot_is_creator
        && ServerDatabase::is_admin_member_role(&existing.role)
        && target_uid != bot_uid
    {
        return bot_err(
            StatusCode::FORBIDDEN,
            403,
            "Forbidden: only chat owner can modify existing administrators",
        );
    }
    let rights = parse_admin_rights(&Value::Object(params.clone())).unwrap_or(0);
    if !bot_is_creator && (rights & !bot_rights) != 0 {
        return bot_err(
            StatusCode::FORBIDDEN,
            403,
            "Forbidden: cannot grant administrative rights the bot does not possess",
        );
    }
    let new_role = if rights == 0 { "member" } else { "admin" };
    let custom_title = param_str(params, "custom_title")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref ct) = custom_title {
        if ct.chars().count() > 16 {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: custom_title too long",
            );
        }
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let rec = ChatMemberRecord {
        chat_id: chat.chat_id,
        user_id: target_uid,
        role: new_role.to_string(),
        permissions_bitmask: existing.permissions_bitmask,
        admin_title: if new_role == "admin" {
            custom_title.or(existing.admin_title)
        } else {
            None
        },
        admin_rights: rights,
        banned_rights: 0,
        until_date_ms: None,
        joined_at_ms: existing.joined_at_ms,
        invited_by: existing.invited_by,
        updated_at_ms: now_ms,
    };
    if let Err(e) = state.db.add_chat_member(&rec) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    let bot_uid = UserId(bot.bot_user_id as u64);
    record_admin_log_event(
        &state.db,
        &state.gateway_hub,
        chat.chat_id,
        bot_uid,
        if new_role == "admin" {
            "member_promoted"
        } else {
            "member_updated"
        },
        Some(target_uid),
        None,
        Some(&json!({ "role": existing.role, "admin_rights": existing.admin_rights })),
        Some(&json!({ "role": new_role, "admin_rights": rights })),
    );
    record_chat_member_change_for_bots(
        state,
        chat.chat_id,
        bot_uid,
        target_uid,
        &existing.role,
        new_role,
    );
    bot_ok(json!(true))
}

pub(crate) fn handle_set_chat_administrator_custom_title(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_ADD_ADMINS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let custom_title = param_str(params, "custom_title").unwrap_or("").trim();
    if custom_title.chars().count() > 16 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: custom_title exceeds 16 chars",
        );
    }
    let target_uid = UserId(uid_raw as u64);
    let Some(mut member) = state
        .db
        .get_chat_member(chat.chat_id, target_uid)
        .ok()
        .flatten()
    else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user is not a member of the chat",
        );
    };
    if !ServerDatabase::is_admin_member_role(&member.role) && chat.creator_id != target_uid {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user is not an administrator",
        );
    }
    member.admin_title = if custom_title.is_empty() {
        None
    } else {
        Some(custom_title.to_string())
    };
    member.updated_at_ms = chrono::Utc::now().timestamp_millis();
    if let Err(e) = state.db.add_chat_member(&member) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    bot_ok(json!(true))
}

pub(crate) fn handle_set_chat_permissions(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let has_right = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_BAN_USERS).is_ok()
        || require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_CHANGE_INFO).is_ok();
    if !has_right {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: not enough rights to change chat permissions",
        );
    }
    let perm_val = match params.get("permissions") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) => Some(v.clone()),
        None => None,
    };
    let Some(mask) = perm_val.as_ref().and_then(parse_banned_rights) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: permissions object is required",
        );
    };
    let prev = state
        .db
        .get_chat_default_banned_rights(chat.chat_id)
        .unwrap_or(0);
    if let Err(e) = state.db.set_chat_default_banned_rights(chat.chat_id, mask) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    record_admin_log_event(
        &state.db,
        &state.gateway_hub,
        chat.chat_id,
        UserId(bot.bot_user_id as u64),
        "default_permissions_changed",
        None,
        None,
        Some(&json!({ "default_banned_rights": prev })),
        Some(&json!({ "default_banned_rights": mask })),
    );
    bot_ok(json!(true))
}

pub(crate) fn handle_leave_chat(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let bot_uid = UserId(bot.bot_user_id as u64);
    let prev_role = state
        .db
        .get_chat_member(chat.chat_id, bot_uid)
        .ok()
        .flatten()
        .map(|m| m.role)
        .unwrap_or_else(|| "member".into());
    if let Err(e) = state.db.remove_chat_member(chat.chat_id, bot_uid) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    state.gateway_hub.unsubscribe_chat(chat.chat_id.0, bot_uid);
    record_chat_member_change_for_bots(state, chat.chat_id, bot_uid, bot_uid, &prev_role, "left");
    bot_ok(json!(true))
}

pub(crate) fn handle_export_chat_invite_link(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_INVITE_USERS) {
        return r;
    }
    match state.db.create_chat_invite_with_base_url(
        chat.chat_id,
        UserId(bot.bot_user_id as u64),
        Some("Primary"),
        None,
        None,
        false,
        state.config.normalized_public_base_url(),
    ) {
        Ok(inv) => bot_ok(json!(inv.link)),
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

pub(crate) fn handle_create_chat_invite_link(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_INVITE_USERS) {
        return r;
    }
    let name = param_str(params, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let creates_join_request = param_bool(params, "creates_join_request").unwrap_or(false);
    let member_limit = if creates_join_request {
        None
    } else {
        param_i64(params, "member_limit")
            .filter(|&v| v > 0)
            .map(|v| v as u32)
    };
    let expire_date_ms = param_i64(params, "expire_date")
        .filter(|&v| v > 0)
        .map(|s| if s > 10_000_000_000 { s } else { s * 1000 });
    match state.db.create_chat_invite_with_base_url(
        chat.chat_id,
        UserId(bot.bot_user_id as u64),
        name,
        member_limit,
        expire_date_ms,
        creates_join_request,
        state.config.normalized_public_base_url(),
    ) {
        Ok(inv) => {
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                chat.chat_id,
                UserId(bot.bot_user_id as u64),
                "invite_created",
                None,
                None,
                None,
                Some(&json!({ "invite_id": inv.invite_id, "request_needed": inv.request_needed })),
            );
            bot_ok(tg_invite_link_json(bot, &inv))
        }
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

pub(crate) fn handle_revoke_chat_invite_link(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_INVITE_USERS) {
        return r;
    }
    let invite_link = param_str(params, "invite_link").unwrap_or("").trim();
    if invite_link.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: invite_link is required",
        );
    }
    let code = ServerDatabase::extract_invite_code(invite_link);
    let invites = state
        .db
        .list_chat_invites_with_base_url(chat.chat_id, state.config.normalized_public_base_url())
        .unwrap_or_default();
    let Some(mut found) = invites
        .into_iter()
        .find(|i| i.code == code || i.link == invite_link || i.invite_id == invite_link)
    else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: INVITE_HASH_INVALID",
        );
    };
    if let Err(e) = state.db.revoke_chat_invite(chat.chat_id, &found.invite_id) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    found.is_revoked = true;
    record_admin_log_event(
        &state.db,
        &state.gateway_hub,
        chat.chat_id,
        UserId(bot.bot_user_id as u64),
        "invite_revoked",
        None,
        None,
        None,
        Some(&json!({ "invite_id": found.invite_id })),
    );
    bot_ok(tg_invite_link_json(bot, &found))
}

pub(crate) fn handle_approve_chat_join_request(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_INVITE_USERS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target_uid = UserId(uid_raw as u64);
    let bot_uid = UserId(bot.bot_user_id as u64);
    match state
        .db
        .approve_chat_join_request(chat.chat_id, target_uid, bot_uid)
    {
        Ok(_) => {
            state.gateway_hub.subscribe_chat(chat.chat_id.0, target_uid);
            let ev = WsServerFrame::Update(UpdateEvent::JoinRequestUpdated {
                chat_id: chat.chat_id,
                user_id: target_uid,
                status: "approved".into(),
            });
            state.gateway_hub.broadcast_to_user(target_uid, ev.clone());
            if let Ok(admins) = state.db.list_chat_admin_user_ids(chat.chat_id) {
                for adm in admins {
                    state.gateway_hub.broadcast_to_user(adm, ev.clone());
                }
            }
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                chat.chat_id,
                bot_uid,
                "join_request_approved",
                Some(target_uid),
                None,
                None,
                Some(&json!({ "status": "approved" })),
            );
            record_chat_member_change_for_bots(
                state,
                chat.chat_id,
                bot_uid,
                target_uid,
                "left",
                "member",
            );
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &format!("Bad Request: {e}")),
    }
}

pub(crate) fn handle_decline_chat_join_request(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_INVITE_USERS) {
        return r;
    }
    let Some(uid_raw) = param_i64(params, "user_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: user_id is required",
        );
    };
    let target_uid = UserId(uid_raw as u64);
    let bot_uid = UserId(bot.bot_user_id as u64);
    match state
        .db
        .decline_chat_join_request(chat.chat_id, target_uid, bot_uid)
    {
        Ok(_) => {
            let ev = WsServerFrame::Update(UpdateEvent::JoinRequestUpdated {
                chat_id: chat.chat_id,
                user_id: target_uid,
                status: "declined".into(),
            });
            state.gateway_hub.broadcast_to_user(target_uid, ev.clone());
            if let Ok(admins) = state.db.list_chat_admin_user_ids(chat.chat_id) {
                for adm in admins {
                    state.gateway_hub.broadcast_to_user(adm, ev.clone());
                }
            }
            record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                chat.chat_id,
                bot_uid,
                "join_request_declined",
                Some(target_uid),
                None,
                None,
                Some(&json!({ "status": "declined" })),
            );
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &format!("Bad Request: {e}")),
    }
}

fn topic_record_to_dto(t: &ForumTopicRecord) -> ForumTopicDto {
    ForumTopicDto {
        chat_id: t.chat_id.0,
        topic_id: t.topic_id.0,
        title: t.title.clone(),
        icon_color: t.icon_color,
        icon_emoji_id: t.icon_emoji_id.map(|v| v as i64),
        creator_id: t.creator_id.0,
        is_pinned: t.is_pinned,
        is_closed: t.is_closed,
        is_hidden: t.is_hidden,
        last_message_id: t.last_message_id.map(|m| m.0),
        unread_count: t.unread_count,
        created_at_ms: t.created_at_ms,
    }
}

pub(crate) fn handle_create_forum_topic(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !chat.is_forum {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: the chat is not a forum",
        );
    }
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_MANAGE_TOPICS) {
        return r;
    }
    let name = param_str(params, "name").unwrap_or("").trim();
    if name.is_empty() || name.chars().count() > 128 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: name must be 1..=128 chars",
        );
    }
    let icon_color = param_i64(params, "icon_color").unwrap_or(0x6FB9F0) as u32;
    let icon_emoji_id = param_str(params, "icon_custom_emoji_id")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or_else(|| {
            param_i64(params, "icon_custom_emoji_id")
                .filter(|&v| v > 0)
                .map(|v| v as u64)
        });

    let existing = state.db.list_forum_topics(chat.chat_id).unwrap_or_default();
    let max_id = existing.iter().map(|t| t.topic_id.0).max().unwrap_or(1);
    let topic_id = TopicId((max_id + 1).max(2));
    let topic = ForumTopicRecord {
        chat_id: chat.chat_id,
        topic_id,
        title: name.to_string(),
        icon_color,
        icon_emoji_id,
        creator_id: UserId(bot.bot_user_id as u64),
        is_pinned: false,
        is_closed: false,
        is_hidden: false,
        last_message_id: None,
        unread_count: 0,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    if let Err(e) = state.db.create_forum_topic(&topic) {
        return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
    }
    crate::routes::broadcast_chat_event(
        state,
        chat.chat_id,
        UpdateEvent::ForumTopicChanged {
            chat_id: chat.chat_id,
            topic: topic_record_to_dto(&topic),
        },
    );
    let mut out = Map::new();
    out.insert("message_thread_id".into(), json!(topic_id.0));
    out.insert("name".into(), json!(topic.title));
    out.insert("icon_color".into(), json!(topic.icon_color));
    if let Some(eid) = topic.icon_emoji_id {
        out.insert("icon_custom_emoji_id".into(), json!(eid.to_string()));
    }
    bot_ok(Value::Object(out))
}

pub(crate) fn handle_edit_forum_topic(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_MANAGE_TOPICS) {
        return r;
    }
    let Some(tid) = param_i64(params, "message_thread_id").filter(|&t| t > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_thread_id is required",
        );
    };
    let name = param_str(params, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let icon_emoji_id = param_str(params, "icon_custom_emoji_id")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or_else(|| {
            param_i64(params, "icon_custom_emoji_id")
                .filter(|&v| v > 0)
                .map(|v| v as u64)
        });
    match state.db.update_forum_topic(
        chat.chat_id,
        TopicId(tid),
        name,
        None,
        icon_emoji_id,
        None,
        None,
        None,
    ) {
        Ok(updated) => {
            crate::routes::broadcast_chat_event(
                state,
                chat.chat_id,
                UpdateEvent::ForumTopicChanged {
                    chat_id: chat.chat_id,
                    topic: topic_record_to_dto(&updated),
                },
            );
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &format!("Bad Request: {e}")),
    }
}

pub(crate) fn handle_set_forum_topic_closed(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
    is_closed: bool,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_MANAGE_TOPICS) {
        return r;
    }
    let Some(tid) = param_i64(params, "message_thread_id").filter(|&t| t > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_thread_id is required",
        );
    };
    match state.db.update_forum_topic(
        chat.chat_id,
        TopicId(tid),
        None,
        None,
        None,
        None,
        Some(is_closed),
        None,
    ) {
        Ok(updated) => {
            crate::routes::broadcast_chat_event(
                state,
                chat.chat_id,
                UpdateEvent::ForumTopicChanged {
                    chat_id: chat.chat_id,
                    topic: topic_record_to_dto(&updated),
                },
            );
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &format!("Bad Request: {e}")),
    }
}

pub(crate) fn handle_delete_forum_topic(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let chat = match require_bot_group_chat(state, bot, params) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = require_bot_admin_right(state, bot, &chat, ADMIN_RIGHTS_MANAGE_TOPICS) {
        return r;
    }
    let Some(tid) = param_i64(params, "message_thread_id").filter(|&t| t > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_thread_id is required",
        );
    };
    if tid == 1 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: General forum topic (message_thread_id=1) cannot be deleted",
        );
    }
    match state.db.delete_forum_topic(chat.chat_id, TopicId(tid)) {
        Ok(true) => bot_ok(json!(true)),
        Ok(false) => bot_err(StatusCode::BAD_REQUEST, 400, "Bad Request: TOPIC_NOT_FOUND"),
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}
