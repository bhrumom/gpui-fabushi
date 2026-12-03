use crate::db::schema::{ChatMemberRecord, ChatRecord, UserRecord};
use crate::routes::{check_active_membership, err_resp, map_telegram_err, parse_json_object};
use crate::server::{extract_message_content_text, is_welcome_bot_chat, AppState, AuthBearer};
use axum::{body::Bytes, extract::{Path, State}, http::StatusCode, response::{IntoResponse, Json, Response}};
use chrono::Utc;
use gpui_telegram_core::types::{ChatId, MsgId, TopicId, UserId};
use serde_json::{json, Map, Value};
use std::sync::Arc;

fn chat_kind_str(chat_type: u8, is_bot: bool) -> &'static str {
    if is_bot || chat_type == 4 { "bot" } else {
        match chat_type { 0 => "direct", 2 => "supergroup", 3 => "channel", 5 => "saved", _ => "group" }
    }
}

fn exposed_chat_username(chat: &ChatRecord) -> Option<String> {
    if is_welcome_bot_chat(chat.chat_id) {
        Some("fabushi_ai_bot".to_string())
    } else {
        chat.username.clone()
    }
}

fn format_peer_display_name(user: &UserRecord) -> String {
    match &user.last_name {
        Some(ln) if !ln.trim().is_empty() => format!("{} {}", user.first_name.trim(), ln.trim()).trim().to_string(),
        _ => user.first_name.trim().to_string(),
    }
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
        )
    })
}

fn truncate_title_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    if max_chars <= 1 {
        return trimmed.chars().take(max_chars).collect();
    }
    let prefix: String = trimmed.chars().take(max_chars - 1).collect();
    let cleaned = prefix
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '、' | '&' | '·'));
    format!("{cleaned}…")
}

fn auto_generate_group_title_from_members(
    state: &AppState,
    creator_id: UserId,
    member_ids: &[UserId],
) -> String {
    const MAX_AUTO_TITLE_CHARS: usize = 72;
    let resolve_name = |uid: UserId| -> String {
        if let Ok(Some(u)) = state.db.get_user(uid) {
            let display = format_peer_display_name(&u);
            if !display.is_empty() {
                return display;
            }
            if let Some(un) = u.username.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return un.to_string();
            }
        }
        if let Some(inst) = state.fabushi_bots.get_by_user_id(uid.0 as i64) {
            let name = inst.profile().name;
            if !name.trim().is_empty() {
                return name.trim().to_string();
            }
            let un = inst.settings().username;
            if !un.trim().is_empty() {
                return un.trim().to_string();
            }
        }
        format!("User {}", uid.0)
    };

    let mut names: Vec<String> = Vec::new();
    fn push_unique(names: &mut Vec<String>, name: String) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(trimmed)) {
            names.push(trimmed.to_string());
        }
    }

    for &uid in member_ids {
        push_unique(&mut names, resolve_name(uid));
    }
    if names.len() == 1 {
        push_unique(&mut names, resolve_name(creator_id));
    }

    if names.is_empty() {
        return "Group Chat".to_string();
    }

    let use_cjk = names.iter().any(|n| contains_cjk(n));
    let sep = if use_cjk { "、" } else { ", " };
    let joined = names.join(sep);
    truncate_title_chars(&joined, MAX_AUTO_TITLE_CHARS)
}

fn resolve_direct_peer_and_bot(
    state: &AppState,
    viewer_id: UserId,
    chat: &ChatRecord,
    members: &[UserId],
) -> (Option<UserRecord>, bool) {
    let is_direct_or_bot = matches!(chat.chat_type, 0 | 4) || is_welcome_bot_chat(chat.chat_id);
    if !is_direct_or_bot {
        return (None, false);
    }
    let mut candidates = Vec::new();
    for &member_uid in members {
        if member_uid != viewer_id {
            if let Ok(Some(u)) = state.db.get_user(member_uid) {
                candidates.push(u);
            }
        }
    }
    if candidates.is_empty() && is_welcome_bot_chat(chat.chat_id) {
        if let Ok(Some(u)) = state.db.get_user(UserId(777_000)) {
            candidates.push(u);
        }
    }
    let peer = candidates
        .iter()
        .find(|u| u.is_bot)
        .cloned()
        .or_else(|| candidates.into_iter().next());

    let peer_is_bot = peer.as_ref().is_some_and(|u| u.is_bot);
    let peer_username_bot = peer
        .as_ref()
        .and_then(|u| u.username.as_deref())
        .is_some_and(|un| un.to_ascii_lowercase().ends_with("bot"));
    let chat_username_bot = chat
        .username
        .as_deref()
        .is_some_and(|un| un.to_ascii_lowercase().ends_with("bot"));
    let is_bot = is_welcome_bot_chat(chat.chat_id)
        || chat.chat_type == 4
        || peer_is_bot
        || peer_username_bot
        || chat_username_bot;
    (peer, is_bot)
}

fn resolve_bot_cloud_avatar(
    state: &AppState,
    peer: Option<&UserRecord>,
    is_bot: bool,
) -> (Option<String>, Option<String>, Option<String>) {
    if !is_bot {
        return (None, None, None);
    }
    let Some(u) = peer else {
        return (None, None, None);
    };
    let buid = u.user_id.0 as i64;
    if let Some(inst) = state.fabushi_bots.get_by_user_id(buid) {
        let prof = inst.profile();
        let aid = inst.agent_id.clone();
        let shape = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_shape(
            &prof.avatar_shape,
            &aid,
        );
        let color = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_color(
            &prof.avatar_color,
            &aid,
        );
        return (Some(aid), Some(shape), Some(color));
    }
    if let Ok(Some(bot)) = state.db.get_bot_by_user_id(buid) {
        let aid = if bot.agent_id.trim().is_empty() {
            gpui_telegram_proto::miniapp_contracts::derive_safe_agent_id(
                None,
                &bot.username,
                bot.bot_user_id,
            )
        } else {
            bot.agent_id.clone()
        };
        let shape = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_shape(
            &bot.avatar_shape,
            &aid,
        );
        let color = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_color(
            &bot.avatar_color,
            &aid,
        );
        return (Some(aid), Some(shape), Some(color));
    }
    let aid = gpui_telegram_proto::miniapp_contracts::derive_safe_agent_id(
        None,
        u.username.as_deref().unwrap_or(""),
        buid,
    );
    let shape = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_shape("", &aid);
    let color = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_color("", &aid);
    (Some(aid), Some(shape), Some(color))
}

fn resolve_group_lead_user_id(state: &AppState, chat: &ChatRecord, members: &[UserId]) -> Option<u64> {
    if !matches!(chat.chat_type, 1 | 2 | 3) {
        return None;
    }
    for &uid in members {
        if let Ok(Some(m)) = state.db.get_chat_member(chat.chat_id, uid) {
            if !crate::db::ServerDatabase::is_inactive_member_role(&m.role)
                && m.admin_title
                    .as_deref()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("lead"))
            {
                return Some(uid.0);
            }
        }
    }
    None
}

pub async fn chats_list_clean(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    crate::routes::enforce_ttl_expiry(&state).await;
    let chats = match state.db.list_user_chats(auth.user_id) {
        Ok(c) => c,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "database_error", &e.to_string()),
    };
    let summaries: Vec<Value> = chats.into_iter().map(|c| {
        let members = state.db.get_chat_members(c.chat_id).unwrap_or_default();
        let (peer, is_bot_chat) = resolve_direct_peer_and_bot(&state, auth.user_id, &c, &members);
        let (peer_agent_id, peer_avatar_shape, peer_avatar_color) =
            resolve_bot_cloud_avatar(&state, peer.as_ref(), is_bot_chat);
        let lead_user_id = resolve_group_lead_user_id(&state, &c, &members);
        let (is_archived, is_pinned, is_muted, mute_until_ms) = state.db.get_user_chat_setting(auth.user_id, c.chat_id).unwrap_or((false, false, false, None));
        let rs = state.db.get_read_state(c.chat_id, auth.user_id, TopicId(0)).ok().flatten();
        let draft = state.db.get_draft(auth.user_id, c.chat_id, 0).ok().flatten();
        let latest_msg = if c.last_message_id.0 > 0 {
            state.db.list_messages_with_topic_for_user(c.chat_id, None, None, 1, Some(auth.user_id)).ok().and_then(|mut l| l.pop()).and_then(|rec| {
                crate::messaging::pipeline::MessagePipeline::record_to_item(&rec).ok().map(|item| extract_message_content_text(&item.content))
            }).filter(|s| !s.is_empty())
        } else { None };
        let peer_user_id = peer.as_ref().map(|u| u.user_id.0);
        let peer_username = peer.as_ref().and_then(|u| u.username.clone());
        let peer_display_name = peer.as_ref().map(format_peer_display_name);
        let peer_phone = peer.as_ref().and_then(|u| {
            if u.is_bot
                || crate::routes::privacy::evaluate_privacy_rule(
                    &state.db,
                    u.user_id,
                    auth.user_id,
                    crate::routes::privacy::PrivacyCategory::Phone,
                )
            {
                u.phone.clone()
            } else {
                None
            }
        });
        let peer_bio = peer.as_ref().and_then(|u| {
            if u.is_bot
                || crate::routes::privacy::evaluate_privacy_rule(
                    &state.db,
                    u.user_id,
                    auth.user_id,
                    crate::routes::privacy::PrivacyCategory::Bio,
                )
            {
                u.bio.clone()
            } else {
                None
            }
        });
        let is_blocked = peer
            .as_ref()
            .and_then(|u| state.db.is_user_blocked(auth.user_id, u.user_id).ok())
            .unwrap_or(false);
        let ttl_seconds = state.db.get_chat_ttl(c.chat_id).unwrap_or(0);
        let marked_unread = state.db.get_chat_marked_unread(auth.user_id, c.chat_id).unwrap_or(false);
        let rs_unread = rs.as_ref().map(|r| r.unread_count).unwrap_or(0);
        let effective_unread = if marked_unread { rs_unread.max(1) } else { rs_unread };
        let no_forwards = (c.flags & gpui_telegram_core::types::ChatFlags::BIT_NO_FORWARDS) != 0;
        let default_banned_rights = state.db.get_chat_default_banned_rights(c.chat_id).unwrap_or(0);
        let mut obj = Map::new();
        obj.insert("chat_id".into(), json!(c.chat_id.0));
        obj.insert("id".into(), json!(c.chat_id.0));
        obj.insert("title".into(), json!(c.title));
        obj.insert("about".into(), json!(c.about));
        obj.insert("username".into(), json!(exposed_chat_username(&c)));
        obj.insert("chat_type".into(), json!(c.chat_type));
        obj.insert("kind".into(), json!(chat_kind_str(c.chat_type, is_bot_chat)));
        obj.insert("creator_id".into(), json!(c.creator_id.0));
        obj.insert("is_group".into(), json!(matches!(c.chat_type, 1 | 2)));
        obj.insert("is_channel".into(), json!(c.chat_type == 3));
        obj.insert("is_bot".into(), json!(is_bot_chat));
        obj.insert("peer_user_id".into(), json!(peer_user_id));
        obj.insert("peer_username".into(), json!(peer_username));
        obj.insert("peer_display_name".into(), json!(peer_display_name));
        obj.insert("peer_phone".into(), json!(peer_phone));
        obj.insert("peer_bio".into(), json!(peer_bio));
        obj.insert("peer_agent_id".into(), json!(peer_agent_id));
        obj.insert("peer_avatar_shape".into(), json!(peer_avatar_shape));
        obj.insert("peer_avatar_color".into(), json!(peer_avatar_color));
        obj.insert("lead_user_id".into(), json!(lead_user_id));
        obj.insert("is_blocked".into(), json!(is_blocked));
        obj.insert("message_ttl_seconds".into(), json!(ttl_seconds));
        obj.insert("slowmode_seconds".into(), json!(c.slowmode_seconds));
        obj.insert("linked_chat_id".into(), json!(c.linked_chat_id.map(|lc| lc.0)));
        obj.insert("no_forwards".into(), json!(no_forwards));
        obj.insert("has_protected_content".into(), json!(no_forwards));
        obj.insert("default_banned_rights".into(), json!(default_banned_rights));
        obj.insert("is_forum".into(), json!(c.is_forum));
        obj.insert("is_archived".into(), json!(is_archived));
        obj.insert("is_pinned".into(), json!(is_pinned));
        obj.insert("is_muted".into(), json!(is_muted));
        obj.insert("mute_until_ms".into(), json!(mute_until_ms));
        obj.insert("marked_unread".into(), json!(marked_unread));
        obj.insert("pts".into(), json!(c.pts));
        obj.insert("last_message_id".into(), json!(c.last_message_id.0));
        obj.insert("last_message_date_ms".into(), json!(c.last_message_date_ms));
        obj.insert("unread_count".into(), json!(effective_unread));
        obj.insert("read_inbox_max_id".into(), json!(rs.as_ref().map(|r| r.inbox_max_id.0).unwrap_or(0)));
        obj.insert("read_outbox_max_id".into(), json!(rs.as_ref().map(|r| r.outbox_max_id.0).unwrap_or(0)));
        obj.insert("member_count".into(), json!(members.len()));
        obj.insert("pinned_message_id".into(), json!(c.pinned_message_id.map(|m| m.0)));
        if let Some(txt) = latest_msg { obj.insert("last_message".into(), json!(txt)); }
        if let Some(d) = draft { obj.insert("draft".into(), serde_json::to_value(d).unwrap_or(Value::Null)); }
        Value::Object(obj)
    }).collect();
    let total = summaries.len();
    (StatusCode::OK, Json(json!({ "chats": summaries, "total": total }))).into_response()
}

pub async fn chats_create_strict(auth: AuthBearer, State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let payload = match parse_json_object(&body) { Ok(v) => v, Err(r) => return r };
    let client_nonce = payload
        .get("client_nonce")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    // Serialize idempotent nonce lookups/insertions synchronously (no `.await` inside handler)
    // so concurrent retries with the same `(creator_user_id, client_nonce)` never race to spawn
    // duplicate groups, while non-nonce requests execute without contention.
    let _nonce_gate = client_nonce
        .as_ref()
        .map(|_| state.chat_create_nonce_gate.lock());

    if let Some(ref nonce) = client_nonce {
        if let Some(existing_cid) = state.chat_create_nonces.read().get(auth.user_id, nonce) {
            if let Ok(Some(existing_chat)) = state.db.get_chat(existing_cid) {
                let is_member = existing_chat.creator_id == auth.user_id
                    || state
                        .db
                        .get_chat_member(existing_cid, auth.user_id)
                        .ok()
                        .flatten()
                        .is_some_and(|m| !crate::db::ServerDatabase::is_inactive_member_role(&m.role));
                if is_member {
                    return (
                        StatusCode::CREATED,
                        Json(chat_detail_json(&state, auth.user_id, &existing_chat)),
                    )
                        .into_response();
                }
            }
            state.chat_create_nonces.write().remove(auth.user_id, nonce);
        }
    }

    let peer_user_id = payload
        .get("peer_user_id")
        .or_else(|| payload.get("user_id"))
        .and_then(|v| v.as_u64())
        .map(UserId);
    let mut chat_type: u8 = match payload.get("chat_type").or_else(|| payload.get("kind")) {
        None | Some(Value::Null) => if let Some(p) = peer_user_id { if p == auth.user_id { 5 } else { 0 } } else { 1 },
        Some(Value::Number(n)) => match n.as_u64() { Some(v @ 0..=5) => v as u8, _ => return err_resp(StatusCode::BAD_REQUEST, "invalid_chat_type", "chat_type must be 0..=5") },
        Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
            "direct" | "private" | "dm" => 0, "group" => 1, "supergroup" => 2, "channel" => 3, "bot" => 4, "saved" | "saved_messages" => 5,
            _ => return err_resp(StatusCode::BAD_REQUEST, "invalid_chat_type", "Unsupported chat_type"),
        },
        Some(_) => return err_resp(StatusCode::BAD_REQUEST, "invalid_chat_type", "chat_type must be a string or integer"),
    };
    let about = payload.get("about").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let username = payload.get("username").and_then(|v| v.as_str()).map(|s| s.trim().trim_start_matches('@').to_string()).filter(|s| !s.is_empty());
    let is_forum = payload.get("is_forum").and_then(|v| v.as_bool()).unwrap_or(false);
    if is_forum && chat_type == 1 { chat_type = 2; }

    let mut member_ids: Vec<UserId> = Vec::new();
    if let Some(peer) = peer_user_id {
        if peer != auth.user_id {
            match state.db.get_user(peer) {
                Ok(Some(u)) => { if u.is_bot && chat_type == 0 { chat_type = 4; } member_ids.push(peer); }
                Ok(None) => return err_resp(StatusCode::NOT_FOUND, "peer_not_found", "Target peer user not found"),
                Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "database_error", &e.to_string()),
            }
        }
    }
    if let Some(arr) = payload.get("member_ids").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(id) = v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).map(UserId) {
                if id.0 == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID as u64 {
                    crate::server::ensure_default_ai_bot(&state.db);
                }
                if id == auth.user_id {
                    continue;
                }
                let resolved_uid = if matches!(state.db.get_user(id), Ok(Some(_))) {
                    Some(id)
                } else if let Ok(Some(dm_chat)) = state.db.get_chat(ChatId(id.0 as i64)) {
                    // Defensive fallback: if a client passed a 1:1/bot DM chat_id instead of peer_user_id,
                    // resolve the peer user_id from that DM if the caller is a member.
                    if matches!(dm_chat.chat_type, 0 | 4) {
                        let dm_members = state.db.get_chat_members(dm_chat.chat_id).unwrap_or_default();
                        if dm_members.contains(&auth.user_id) {
                            dm_members
                                .into_iter()
                                .find(|&u| u != auth.user_id && matches!(state.db.get_user(u), Ok(Some(_))))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(valid_uid) = resolved_uid {
                    if valid_uid != auth.user_id && !member_ids.contains(&valid_uid) {
                        member_ids.push(valid_uid);
                    }
                }
            }
        }
    }
    if let Some(arr) = payload.get("member_usernames").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(un) = v.as_str().map(|s| s.trim().trim_start_matches('@')).filter(|s| !s.is_empty()) {
                if let Ok(Some(u)) = state.db.get_user_by_username(un) {
                    if u.user_id != auth.user_id && !member_ids.contains(&u.user_id) {
                        member_ids.push(u.user_id);
                    }
                } else if let Some(inst) = state.fabushi_bots.get_by_agent_id_or_username(un) {
                    let buid = UserId(inst.bot_user_id as u64);
                    if buid != auth.user_id && !member_ids.contains(&buid) {
                        member_ids.push(buid);
                    }
                } else if let Ok(Some(bot_rec)) = state.db.get_bot_by_username(un) {
                    let buid = UserId(bot_rec.bot_user_id as u64);
                    if buid != auth.user_id && !member_ids.contains(&buid) {
                        member_ids.push(buid);
                    }
                }
            }
        }
    }

    if matches!(chat_type, 1 | 2 | 3) {
        for &target_uid in &member_ids {
            let is_bot = state.db.get_user(target_uid).ok().flatten().is_some_and(|u| u.is_bot);
            if !is_bot
                && !crate::routes::privacy::evaluate_privacy_rule(
                    &state.db,
                    target_uid,
                    auth.user_id,
                    crate::routes::privacy::PrivacyCategory::Groups,
                )
            {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "privacy_restricted",
                    "Target user's privacy settings forbid adding them to groups or channels",
                );
            }
        }
    }

    let can_auto_title_group = matches!(chat_type, 1 | 2) && !member_ids.is_empty();
    let title = match payload.get("title") {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.chars().count() > 255 {
                return err_resp(StatusCode::BAD_REQUEST, "invalid_title", "title must be 1..=255 characters");
            }
            if !t.is_empty() {
                t.to_string()
            } else if can_auto_title_group {
                auto_generate_group_title_from_members(&state, auth.user_id, &member_ids)
            } else if chat_type == 5 {
                "Saved Messages".to_string()
            } else if let Some(peer) = peer_user_id {
                state.db.get_user(peer).ok().flatten().map(|u| u.first_name).unwrap_or_else(|| format!("User {}", peer.0))
            } else {
                return err_resp(StatusCode::BAD_REQUEST, "invalid_title", "title must be 1..=255 characters");
            }
        }
        Some(Value::Null) | None => {
            if chat_type == 5 {
                "Saved Messages".to_string()
            } else if let Some(peer) = peer_user_id {
                state.db.get_user(peer).ok().flatten().map(|u| u.first_name).unwrap_or_else(|| format!("User {}", peer.0))
            } else if can_auto_title_group {
                auto_generate_group_title_from_members(&state, auth.user_id, &member_ids)
            } else {
                return err_resp(StatusCode::BAD_REQUEST, "invalid_title", "title is required and must be a non-empty string");
            }
        }
        Some(_) => return err_resp(StatusCode::BAD_REQUEST, "invalid_title", "title must be a string"),
    };

    // Reuse existing DM if direct/saved chat with same peer already exists
    if matches!(chat_type, 0 | 4 | 5) && member_ids.len() <= 1 {
        if let Ok(existing) = state.db.list_user_chats(auth.user_id) {
            for ch in existing {
                if ch.chat_type == chat_type {
                    let ms = state.db.get_chat_members(ch.chat_id).unwrap_or_default();
                    let matches = match (chat_type, member_ids.first()) {
                        (5, None) => ms.len() == 1 && ms.contains(&auth.user_id),
                        (_, Some(p)) => ms.len() == 2 && ms.contains(&auth.user_id) && ms.contains(p),
                        _ => false,
                    };
                    if matches {
                        if let Some(nonce) = client_nonce {
                            state
                                .chat_create_nonces
                                .write()
                                .insert(auth.user_id, nonce, ch.chat_id);
                        }
                        return (StatusCode::CREATED, Json(chat_detail_json(&state, auth.user_id, &ch))).into_response();
                    }
                }
            }
        }
    }
    let now_ms = Utc::now().timestamp_millis();
    let chat_id = match state.db.next_chat_id() {
        Ok(id) => id,
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "database_error", &e.to_string()),
    };
    let peer_type = match chat_type { 0 | 4 | 5 => 1, 2 | 3 => 3, _ => 2 };
    let rec = ChatRecord {
        chat_id, chat_type, peer_type, title, username, about: about.clone(), creator_id: auth.user_id,
        is_forum, flags: 0, photo_file_id: None, slowmode_seconds: 0, linked_chat_id: None, pinned_message_id: None,
        pts: 0, last_message_id: MsgId(0), last_message_date_ms: 0, unread_count: 0, account_generation: 1,
        created_at_ms: now_ms, updated_at_ms: now_ms,
    };
    let requested_lead_uid = payload
        .get("lead_user_id")
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0)
        .map(UserId);
    let effective_lead_uid = if matches!(chat_type, 1 | 2 | 3) {
        requested_lead_uid
            .filter(|uid| member_ids.contains(uid))
            .or_else(|| {
                member_ids.iter().copied().find(|&uid| {
                    state
                        .db
                        .get_user(uid)
                        .ok()
                        .flatten()
                        .is_some_and(|u| u.is_bot)
                        || state.fabushi_bots.get_by_user_id(uid.0 as i64).is_some()
                })
            })
    } else {
        None
    };
    let mut members_to_insert = Vec::with_capacity(1 + member_ids.len());
    members_to_insert.push(ChatMemberRecord {
        chat_id, user_id: auth.user_id, role: "owner".into(), permissions_bitmask: 0xFFFF,
        admin_title: None, admin_rights: crate::messaging::permissions::ADMIN_RIGHTS_ALL_20, banned_rights: 0, until_date_ms: None, joined_at_ms: now_ms, invited_by: None, updated_at_ms: now_ms,
    });
    for &m in &member_ids {
        let is_lead = effective_lead_uid == Some(m);
        members_to_insert.push(ChatMemberRecord {
            chat_id,
            user_id: m,
            role: if is_lead { "admin".into() } else { "member".into() },
            permissions_bitmask: 0xFFFF,
            admin_title: is_lead.then(|| "Lead".to_string()),
            admin_rights: if is_lead { 0x1F } else { 0 },
            banned_rights: 0,
            until_date_ms: None,
            joined_at_ms: now_ms,
            invited_by: Some(auth.user_id),
            updated_at_ms: now_ms,
        });
    }
    if let Err(e) = state.db.create_chat_with_members(&rec, &members_to_insert) {
        return map_telegram_err(e);
    }
    if is_forum {
        let general_topic = crate::db::schema::ForumTopicRecord {
            chat_id,
            topic_id: gpui_telegram_core::types::TopicId(1),
            title: "General".to_string(),
            icon_color: 0x6FB9F0,
            icon_emoji_id: None,
            creator_id: auth.user_id,
            is_pinned: true,
            is_closed: false,
            is_hidden: false,
            last_message_id: None,
            unread_count: 0,
            created_at_ms: now_ms,
        };
        let _ = state.db.create_forum_topic(&general_topic);
    }
    if chat_type != 5 {
        if let Ok(priv_settings) = state.db.get_user_privacy_settings(auth.user_id) {
            if priv_settings.global_ttl_seconds > 0 {
                let _ = state.db.set_chat_ttl(chat_id, priv_settings.global_ttl_seconds);
            }
        }
    }
    state.gateway_hub.subscribe_chat(chat_id.0, auth.user_id);
    for &m in &member_ids {
        state.gateway_hub.subscribe_chat(chat_id.0, m);
        let new_role = if effective_lead_uid == Some(m) { "admin" } else { "member" };
        crate::routes::telegram_bot_api::record_chat_member_change_for_bots(
            &state,
            chat_id,
            auth.user_id,
            m,
            "left",
            new_role,
        );
    }
    if let Some(nonce) = client_nonce {
        state
            .chat_create_nonces
            .write()
            .insert(auth.user_id, nonce, chat_id);
    }
    (StatusCode::CREATED, Json(chat_detail_json(&state, auth.user_id, &rec))).into_response()
}

pub(crate) fn chat_detail_json(state: &AppState, user_id: UserId, chat: &ChatRecord) -> Value {
    let members = state.db.get_chat_members(chat.chat_id).unwrap_or_default();
    let members_count = if members.is_empty() { 1 } else { members.len() };
    let (peer, is_bot) = resolve_direct_peer_and_bot(state, user_id, chat, &members);
    let (peer_agent_id, peer_avatar_shape, peer_avatar_color) =
        resolve_bot_cloud_avatar(state, peer.as_ref(), is_bot);
    let lead_user_id = resolve_group_lead_user_id(state, chat, &members);
    let (is_archived, is_pinned, is_muted, mute_until_ms) = state
        .db
        .get_user_chat_setting(user_id, chat.chat_id)
        .unwrap_or((false, false, false, None));
    let rs = state.db.get_read_state(chat.chat_id, user_id, TopicId(0)).ok().flatten();
    let draft = state.db.get_draft(user_id, chat.chat_id, 0).ok().flatten();
    let peer_user_id = peer.as_ref().map(|u| u.user_id.0);
    let peer_username = peer.as_ref().and_then(|u| u.username.clone());
    let peer_display_name = peer.as_ref().map(format_peer_display_name);
    let peer_phone = peer.as_ref().and_then(|u| {
        if u.is_bot
            || crate::routes::privacy::evaluate_privacy_rule(
                &state.db,
                u.user_id,
                user_id,
                crate::routes::privacy::PrivacyCategory::Phone,
            )
        {
            u.phone.clone()
        } else {
            None
        }
    });
    let peer_bio = peer.as_ref().and_then(|u| {
        if u.is_bot
            || crate::routes::privacy::evaluate_privacy_rule(
                &state.db,
                u.user_id,
                user_id,
                crate::routes::privacy::PrivacyCategory::Bio,
            )
        {
            u.bio.clone()
        } else {
            None
        }
    });
    let is_blocked = peer
        .as_ref()
        .and_then(|u| state.db.is_user_blocked(user_id, u.user_id).ok())
        .unwrap_or(false);
    let ttl_seconds = state.db.get_chat_ttl(chat.chat_id).unwrap_or(0);
    let marked_unread = state.db.get_chat_marked_unread(user_id, chat.chat_id).unwrap_or(false);
    let rs_unread = rs.as_ref().map(|r| r.unread_count).unwrap_or(0);
    let effective_unread = if marked_unread { rs_unread.max(1) } else { rs_unread };
    let no_forwards = (chat.flags & gpui_telegram_core::types::ChatFlags::BIT_NO_FORWARDS) != 0;
    let default_banned_rights = state.db.get_chat_default_banned_rights(chat.chat_id).unwrap_or(0);
    let mut obj = Map::new();
    obj.insert("chat_id".into(), json!(chat.chat_id.0));
    obj.insert("id".into(), json!(chat.chat_id.0));
    obj.insert("title".into(), json!(chat.title));
    obj.insert("about".into(), json!(chat.about));
    obj.insert("username".into(), json!(exposed_chat_username(chat)));
    obj.insert("chat_type".into(), json!(chat.chat_type));
    obj.insert("kind".into(), json!(chat_kind_str(chat.chat_type, is_bot)));
    obj.insert("creator_id".into(), json!(chat.creator_id.0));
    obj.insert("is_forum".into(), json!(chat.is_forum));
    obj.insert("photo_file_id".into(), json!(chat.photo_file_id));
    obj.insert("members_count".into(), json!(members_count));
    obj.insert("member_count".into(), json!(members_count));
    obj.insert("is_group".into(), json!(matches!(chat.chat_type, 1 | 2)));
    obj.insert("is_channel".into(), json!(chat.chat_type == 3));
    obj.insert("is_bot".into(), json!(is_bot));
    obj.insert("peer_user_id".into(), json!(peer_user_id));
    obj.insert("peer_username".into(), json!(peer_username));
    obj.insert("peer_display_name".into(), json!(peer_display_name));
    obj.insert("peer_phone".into(), json!(peer_phone));
    obj.insert("peer_bio".into(), json!(peer_bio));
    obj.insert("peer_agent_id".into(), json!(peer_agent_id));
    obj.insert("peer_avatar_shape".into(), json!(peer_avatar_shape));
    obj.insert("peer_avatar_color".into(), json!(peer_avatar_color));
    obj.insert("lead_user_id".into(), json!(lead_user_id));
    obj.insert("is_blocked".into(), json!(is_blocked));
    obj.insert("message_ttl_seconds".into(), json!(ttl_seconds));
    obj.insert("slowmode_seconds".into(), json!(chat.slowmode_seconds));
    obj.insert("linked_chat_id".into(), json!(chat.linked_chat_id.map(|lc| lc.0)));
    obj.insert("no_forwards".into(), json!(no_forwards));
    obj.insert("has_protected_content".into(), json!(no_forwards));
    obj.insert("default_banned_rights".into(), json!(default_banned_rights));
    obj.insert("is_archived".into(), json!(is_archived));
    obj.insert("is_pinned".into(), json!(is_pinned));
    obj.insert("is_muted".into(), json!(is_muted));
    obj.insert("mute_until_ms".into(), json!(mute_until_ms));
    obj.insert("marked_unread".into(), json!(marked_unread));
    obj.insert("pts".into(), json!(chat.pts));
    obj.insert("last_message_id".into(), json!(chat.last_message_id.0));
    obj.insert("last_message_date_ms".into(), json!(chat.last_message_date_ms));
    obj.insert("unread_count".into(), json!(effective_unread));
    obj.insert("read_inbox_max_id".into(), json!(rs.as_ref().map(|r| r.inbox_max_id.0).unwrap_or(0)));
    obj.insert("read_outbox_max_id".into(), json!(rs.as_ref().map(|r| r.outbox_max_id.0).unwrap_or(0)));
    obj.insert("pinned_message_id".into(), json!(chat.pinned_message_id.map(|m| m.0)));
    obj.insert("draft".into(), json!(draft));
    obj.insert("created_at_ms".into(), json!(chat.created_at_ms));
    Value::Object(obj)
}

pub async fn chats_get_scoped(auth: AuthBearer, State(state): State<Arc<AppState>>, Path(chat_id): Path<i64>) -> Response {
    if chat_id <= 0 { return err_resp(StatusCode::BAD_REQUEST, "invalid_chat_id", "chat_id must be a positive integer"); }
    let chat = match state.db.get_chat(ChatId(chat_id)) {
        Ok(Some(c)) => c,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Chat not found"),
        Err(e) => return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "database_error", &e.to_string()),
    };
    let is_member = chat.creator_id == auth.user_id || state.db.get_chat_member(ChatId(chat_id), auth.user_id).ok().flatten()
        .map(|m| !crate::db::ServerDatabase::is_inactive_member_role(&m.role)).unwrap_or(false);
    if !is_member { return err_resp(StatusCode::NOT_FOUND, "not_found", "Chat not found"); }
    (StatusCode::OK, Json(chat_detail_json(&state, auth.user_id, &chat))).into_response()
}

pub async fn chats_delete_chat(auth: AuthBearer, State(state): State<Arc<AppState>>, Path(chat_id): Path<i64>) -> Response {
    let (chat, _member, is_admin) = match check_active_membership(&state, ChatId(chat_id), auth.user_id) {
        Ok(ctx) => ctx, Err(r) => return r,
    };
    if !matches!(chat.chat_type, 0 | 4 | 5) && chat.creator_id != auth.user_id && !is_admin {
        return err_resp(StatusCode::FORBIDDEN, "forbidden", "Only chat owner or admin can delete this chat");
    }
    match state.db.delete_chat(ChatId(chat_id)) {
        Ok(true) => {
            state.gateway_hub.unsubscribe_chat(chat_id, auth.user_id);
            for uid in state.gateway_hub.get_chat_subscribers(chat_id) {
                state.gateway_hub.unsubscribe_chat(chat_id, uid);
            }
            (StatusCode::OK, Json(json!({ "deleted": true, "chat_id": chat_id }))).into_response()
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "not_found", "Chat not found"),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, "database_error", &e.to_string()),
    }
}
