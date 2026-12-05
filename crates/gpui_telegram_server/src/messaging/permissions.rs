use crate::db::ServerDatabase;
use crate::db::schema::{ChatMemberRecord, ChatRecord};
use crate::ws::gateway_hub::GatewayHub;
use gpui_telegram_core::types::{ChatId, MsgId, UserId};
use gpui_telegram_proto::message::MessageContent;
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use serde_json::{Value, json};

// --- 20 Upstream Telegram Admin Rights Bitflags ---
pub const ADMIN_RIGHTS_CHANGE_INFO: u32 = 1 << 0;
pub const ADMIN_RIGHTS_POST_MESSAGES: u32 = 1 << 1;
pub const ADMIN_RIGHTS_EDIT_MESSAGES: u32 = 1 << 2;
pub const ADMIN_RIGHTS_DELETE_MESSAGES: u32 = 1 << 3;
pub const ADMIN_RIGHTS_BAN_USERS: u32 = 1 << 4;
pub const ADMIN_RIGHTS_INVITE_USERS: u32 = 1 << 5;
pub const ADMIN_RIGHTS_POST_STORIES: u32 = 1 << 6;
pub const ADMIN_RIGHTS_PIN_MESSAGES: u32 = 1 << 7;
pub const ADMIN_RIGHTS_EDIT_STORIES: u32 = 1 << 8;
pub const ADMIN_RIGHTS_ADD_ADMINS: u32 = 1 << 9;
pub const ADMIN_RIGHTS_ANONYMOUS: u32 = 1 << 10;
pub const ADMIN_RIGHTS_MANAGE_CALL: u32 = 1 << 11;
pub const ADMIN_RIGHTS_OTHER: u32 = 1 << 12;
pub const ADMIN_RIGHTS_MANAGE_TOPICS: u32 = 1 << 13;
pub const ADMIN_RIGHTS_DELETE_STORIES: u32 = 1 << 14;
pub const ADMIN_RIGHTS_MANAGE_DIRECT: u32 = 1 << 15;
pub const ADMIN_RIGHTS_MANAGE_RANKS: u32 = 1 << 16;
pub const ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS: u32 = 1 << 17;
pub const ADMIN_RIGHTS_MANAGE_LINKED_PEERS: u32 = 1 << 18;
pub const ADMIN_RIGHTS_MANAGE_WELCOME_MESSAGES: u32 = 1 << 19;
pub const ADMIN_RIGHTS_ALL_20: u32 = 0x000F_FFFF;

// --- 18 Upstream Telegram Member Restriction / Banned Rights Bitflags ---
pub const RESTRICT_SEND_MESSAGES: u32 = 1 << 0;
pub const RESTRICT_VIEW_MESSAGES: u32 = 1 << 1;
pub const RESTRICT_SEND_PHOTOS: u32 = 1 << 2;
pub const RESTRICT_SEND_VIDEOS: u32 = 1 << 3;
pub const RESTRICT_SEND_VIDEO_NOTES: u32 = 1 << 4;
pub const RESTRICT_SEND_AUDIO: u32 = 1 << 5;
pub const RESTRICT_SEND_VOICE: u32 = 1 << 6;
pub const RESTRICT_SEND_FILES: u32 = 1 << 7;
pub const RESTRICT_SEND_STICKERS: u32 = 1 << 8;
pub const RESTRICT_SEND_GIFS: u32 = 1 << 9;
pub const RESTRICT_SEND_GAMES: u32 = 1 << 10;
pub const RESTRICT_SEND_INLINE: u32 = 1 << 11;
pub const RESTRICT_SEND_POLLS: u32 = 1 << 12;
pub const RESTRICT_EMBED_LINKS: u32 = 1 << 13;
pub const RESTRICT_CHANGE_INFO: u32 = 1 << 14;
pub const RESTRICT_ADD_PARTICIPANTS: u32 = 1 << 15;
pub const RESTRICT_PIN_MESSAGES: u32 = 1 << 16;
pub const RESTRICT_CREATE_TOPICS: u32 = 1 << 17;
pub const RESTRICT_ALL_18: u32 = 0x0003_FFFF;

pub fn parse_admin_rights(val: &Value) -> Option<u32> {
    if let Some(n) = val.as_u64() {
        return Some((n as u32) & ADMIN_RIGHTS_ALL_20);
    }
    let obj = val.as_object()?;
    let mut mask = 0u32;
    let map: &[(&[&str], u32)] = &[
        (
            &["change_info", "can_change_info"],
            ADMIN_RIGHTS_CHANGE_INFO,
        ),
        (
            &["post_messages", "can_post_messages"],
            ADMIN_RIGHTS_POST_MESSAGES,
        ),
        (
            &["edit_messages", "can_edit_messages"],
            ADMIN_RIGHTS_EDIT_MESSAGES,
        ),
        (
            &["delete_messages", "can_delete_messages"],
            ADMIN_RIGHTS_DELETE_MESSAGES,
        ),
        (
            &["ban_users", "can_restrict_members"],
            ADMIN_RIGHTS_BAN_USERS,
        ),
        (
            &["invite_users", "can_invite_users"],
            ADMIN_RIGHTS_INVITE_USERS,
        ),
        (
            &["post_stories", "can_post_stories"],
            ADMIN_RIGHTS_POST_STORIES,
        ),
        (
            &["pin_messages", "can_pin_messages"],
            ADMIN_RIGHTS_PIN_MESSAGES,
        ),
        (
            &["edit_stories", "can_edit_stories"],
            ADMIN_RIGHTS_EDIT_STORIES,
        ),
        (
            &["add_admins", "can_promote_members"],
            ADMIN_RIGHTS_ADD_ADMINS,
        ),
        (&["anonymous", "is_anonymous"], ADMIN_RIGHTS_ANONYMOUS),
        (
            &[
                "manage_call",
                "can_manage_video_chats",
                "can_manage_voice_chats",
            ],
            ADMIN_RIGHTS_MANAGE_CALL,
        ),
        (&["other", "can_manage_chat"], ADMIN_RIGHTS_OTHER),
        (
            &["manage_topics", "can_manage_topics"],
            ADMIN_RIGHTS_MANAGE_TOPICS,
        ),
        (
            &["delete_stories", "can_delete_stories"],
            ADMIN_RIGHTS_DELETE_STORIES,
        ),
        (
            &["manage_direct", "can_manage_direct_messages"],
            ADMIN_RIGHTS_MANAGE_DIRECT,
        ),
        (&["manage_ranks"], ADMIN_RIGHTS_MANAGE_RANKS),
        (
            &["process_join_requests", "can_process_join_requests"],
            ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS,
        ),
        (&["manage_linked_peers"], ADMIN_RIGHTS_MANAGE_LINKED_PEERS),
        (
            &["manage_welcome_messages"],
            ADMIN_RIGHTS_MANAGE_WELCOME_MESSAGES,
        ),
    ];
    for (keys, bit) in map {
        for k in *keys {
            if obj.get(*k).and_then(|v| v.as_bool()) == Some(true) {
                mask |= *bit;
            }
        }
    }
    Some(mask)
}

pub fn admin_rights_to_json(mask: u32) -> Value {
    json!({
        "bitmask": mask & ADMIN_RIGHTS_ALL_20,
        "change_info": (mask & ADMIN_RIGHTS_CHANGE_INFO) != 0,
        "post_messages": (mask & ADMIN_RIGHTS_POST_MESSAGES) != 0,
        "edit_messages": (mask & ADMIN_RIGHTS_EDIT_MESSAGES) != 0,
        "delete_messages": (mask & ADMIN_RIGHTS_DELETE_MESSAGES) != 0,
        "ban_users": (mask & ADMIN_RIGHTS_BAN_USERS) != 0,
        "invite_users": (mask & ADMIN_RIGHTS_INVITE_USERS) != 0,
        "post_stories": (mask & ADMIN_RIGHTS_POST_STORIES) != 0,
        "pin_messages": (mask & ADMIN_RIGHTS_PIN_MESSAGES) != 0,
        "edit_stories": (mask & ADMIN_RIGHTS_EDIT_STORIES) != 0,
        "add_admins": (mask & ADMIN_RIGHTS_ADD_ADMINS) != 0,
        "anonymous": (mask & ADMIN_RIGHTS_ANONYMOUS) != 0,
        "manage_call": (mask & ADMIN_RIGHTS_MANAGE_CALL) != 0,
        "other": (mask & ADMIN_RIGHTS_OTHER) != 0,
        "manage_topics": (mask & ADMIN_RIGHTS_MANAGE_TOPICS) != 0,
        "delete_stories": (mask & ADMIN_RIGHTS_DELETE_STORIES) != 0,
        "manage_direct": (mask & ADMIN_RIGHTS_MANAGE_DIRECT) != 0,
        "manage_ranks": (mask & ADMIN_RIGHTS_MANAGE_RANKS) != 0,
        "process_join_requests": (mask & ADMIN_RIGHTS_PROCESS_JOIN_REQUESTS) != 0,
        "manage_linked_peers": (mask & ADMIN_RIGHTS_MANAGE_LINKED_PEERS) != 0,
        "manage_welcome_messages": (mask & ADMIN_RIGHTS_MANAGE_WELCOME_MESSAGES) != 0,
    })
}

pub fn parse_banned_rights(val: &Value) -> Option<u32> {
    if let Some(n) = val.as_u64() {
        return Some((n as u32) & RESTRICT_ALL_18);
    }
    let obj = val.as_object()?;
    let mut mask = 0u32;
    let direct_map: &[(&str, &str, u32)] = &[
        ("send_messages", "can_send_messages", RESTRICT_SEND_MESSAGES),
        ("view_messages", "can_view_messages", RESTRICT_VIEW_MESSAGES),
        ("send_photos", "can_send_photos", RESTRICT_SEND_PHOTOS),
        ("send_videos", "can_send_videos", RESTRICT_SEND_VIDEOS),
        (
            "send_video_notes",
            "can_send_video_notes",
            RESTRICT_SEND_VIDEO_NOTES,
        ),
        ("send_audio", "can_send_audios", RESTRICT_SEND_AUDIO),
        ("send_voice", "can_send_voice_notes", RESTRICT_SEND_VOICE),
        ("send_files", "can_send_documents", RESTRICT_SEND_FILES),
        (
            "send_stickers",
            "can_send_other_messages",
            RESTRICT_SEND_STICKERS,
        ),
        ("send_gifs", "can_send_gifs", RESTRICT_SEND_GIFS),
        ("send_games", "can_send_games", RESTRICT_SEND_GAMES),
        ("send_inline", "can_send_inline", RESTRICT_SEND_INLINE),
        ("send_polls", "can_send_polls", RESTRICT_SEND_POLLS),
        (
            "embed_links",
            "can_add_web_page_previews",
            RESTRICT_EMBED_LINKS,
        ),
        ("change_info", "can_change_info", RESTRICT_CHANGE_INFO),
        (
            "add_participants",
            "can_invite_users",
            RESTRICT_ADD_PARTICIPANTS,
        ),
        ("pin_messages", "can_pin_messages", RESTRICT_PIN_MESSAGES),
        ("create_topics", "can_manage_topics", RESTRICT_CREATE_TOPICS),
    ];
    for &(ban_key, can_key, bit) in direct_map {
        if let Some(b) = obj.get(ban_key).and_then(|v| v.as_bool()) {
            if b {
                mask |= bit;
            }
        } else if let Some(allowed) = obj.get(can_key).and_then(|v| v.as_bool()) {
            if !allowed {
                mask |= bit;
            }
        }
    }
    if obj.get("can_send_media_messages").and_then(|v| v.as_bool()) == Some(false) {
        mask |= RESTRICT_SEND_PHOTOS
            | RESTRICT_SEND_VIDEOS
            | RESTRICT_SEND_VIDEO_NOTES
            | RESTRICT_SEND_AUDIO
            | RESTRICT_SEND_VOICE
            | RESTRICT_SEND_FILES;
    }
    if obj.get("can_send_other_messages").and_then(|v| v.as_bool()) == Some(false) {
        mask |= RESTRICT_SEND_STICKERS
            | RESTRICT_SEND_GIFS
            | RESTRICT_SEND_GAMES
            | RESTRICT_SEND_INLINE;
    }
    Some(mask)
}

pub fn banned_rights_to_json(mask: u32) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("bitmask".into(), json!(mask & RESTRICT_ALL_18));
    let pairs: &[(&str, &str, u32)] = &[
        ("send_messages", "can_send_messages", RESTRICT_SEND_MESSAGES),
        ("view_messages", "can_view_messages", RESTRICT_VIEW_MESSAGES),
        ("send_photos", "can_send_photos", RESTRICT_SEND_PHOTOS),
        ("send_videos", "can_send_videos", RESTRICT_SEND_VIDEOS),
        (
            "send_video_notes",
            "can_send_video_notes",
            RESTRICT_SEND_VIDEO_NOTES,
        ),
        ("send_audio", "can_send_audios", RESTRICT_SEND_AUDIO),
        ("send_voice", "can_send_voice_notes", RESTRICT_SEND_VOICE),
        ("send_files", "can_send_documents", RESTRICT_SEND_FILES),
        ("send_stickers", "can_send_stickers", RESTRICT_SEND_STICKERS),
        ("send_gifs", "can_send_gifs", RESTRICT_SEND_GIFS),
        ("send_games", "can_send_games", RESTRICT_SEND_GAMES),
        ("send_inline", "can_send_inline", RESTRICT_SEND_INLINE),
        ("send_polls", "can_send_polls", RESTRICT_SEND_POLLS),
        (
            "embed_links",
            "can_add_web_page_previews",
            RESTRICT_EMBED_LINKS,
        ),
        ("change_info", "can_change_info", RESTRICT_CHANGE_INFO),
        (
            "add_participants",
            "can_invite_users",
            RESTRICT_ADD_PARTICIPANTS,
        ),
        ("pin_messages", "can_pin_messages", RESTRICT_PIN_MESSAGES),
        ("create_topics", "can_manage_topics", RESTRICT_CREATE_TOPICS),
    ];
    for &(ban_key, can_key, bit) in pairs {
        let banned = (mask & bit) != 0;
        obj.insert(ban_key.into(), json!(banned));
        obj.insert(can_key.into(), json!(!banned));
    }
    obj.insert(
        "can_send_other_messages".into(),
        json!((mask & (RESTRICT_SEND_STICKERS | RESTRICT_SEND_GIFS)) == 0),
    );
    Value::Object(obj)
}

pub fn effective_member_restrictions(
    db: &ServerDatabase,
    chat: &ChatRecord,
    member: Option<&ChatMemberRecord>,
    is_admin: bool,
    now_ms: i64,
) -> u32 {
    if is_admin || matches!(chat.chat_type, 0 | 4 | 5) {
        return 0;
    }
    let default_rights =
        db.get_chat_default_banned_rights(chat.chat_id).unwrap_or(0) & RESTRICT_ALL_18;
    let personal_rights = match member {
        Some(m) => {
            if let Some(until_ms) = m.until_date_ms {
                if until_ms > 0 && until_ms <= now_ms {
                    let _ = db.clear_expired_member_restriction(chat.chat_id, m.user_id);
                    0
                } else {
                    m.banned_rights & RESTRICT_ALL_18
                }
            } else {
                m.banned_rights & RESTRICT_ALL_18
            }
        }
        None => 0,
    };
    default_rights | personal_rights
}

pub fn check_content_restrictions(
    restrictions: u32,
    content: &MessageContent,
) -> Result<(), &'static str> {
    if (restrictions & RESTRICT_VIEW_MESSAGES) != 0 {
        return Err("User is banned from this chat");
    }
    if (restrictions & RESTRICT_SEND_MESSAGES) != 0 {
        return Err("User is restricted from sending messages");
    }
    match content {
        MessageContent::Photo { .. } => {
            if (restrictions & RESTRICT_SEND_PHOTOS) != 0 {
                return Err("User is restricted from sending photos");
            }
        }
        MessageContent::Video { .. } => {
            if (restrictions & RESTRICT_SEND_VIDEOS) != 0 {
                return Err("User is restricted from sending videos");
            }
        }
        MessageContent::VideoNote(_) => {
            if (restrictions & RESTRICT_SEND_VIDEO_NOTES) != 0 {
                return Err("User is restricted from sending video notes");
            }
        }
        MessageContent::Audio { .. } => {
            if (restrictions & RESTRICT_SEND_AUDIO) != 0 {
                return Err("User is restricted from sending audio");
            }
        }
        MessageContent::Voice(_) => {
            if (restrictions & RESTRICT_SEND_VOICE) != 0 {
                return Err("User is restricted from sending voice messages");
            }
        }
        MessageContent::Document { .. } | MessageContent::Media(_) => {
            if (restrictions & RESTRICT_SEND_FILES) != 0 {
                return Err("User is restricted from sending files");
            }
        }
        MessageContent::Sticker(_) => {
            if (restrictions & RESTRICT_SEND_STICKERS) != 0 {
                return Err("User is restricted from sending stickers");
            }
        }
        MessageContent::Animation(_) => {
            if (restrictions & RESTRICT_SEND_GIFS) != 0 {
                return Err("User is restricted from sending GIFs");
            }
        }
        MessageContent::Poll(_) => {
            if (restrictions & RESTRICT_SEND_POLLS) != 0 {
                return Err("User is restricted from sending polls");
            }
        }
        MessageContent::WebPage(_) => {
            if (restrictions & RESTRICT_EMBED_LINKS) != 0 {
                return Err("User is restricted from embedding link previews");
            }
        }
        MessageContent::Text { text, .. } => {
            if (restrictions & RESTRICT_EMBED_LINKS) != 0
                && (text.contains("http://") || text.contains("https://"))
            {
                return Err("User is restricted from embedding links");
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn check_channel_post_allowed(
    chat: &ChatRecord,
    user_id: UserId,
    member: Option<&ChatMemberRecord>,
    is_admin: bool,
) -> Result<(), &'static str> {
    if chat.chat_type != 3 {
        return Ok(());
    }
    if chat.creator_id == user_id {
        return Ok(());
    }
    if is_admin {
        let rights = member.map(|m| m.admin_rights).unwrap_or(0);
        if (rights & ADMIN_RIGHTS_POST_MESSAGES) != 0 {
            return Ok(());
        }
    }
    Err("Only channel administrators with post_messages permission can post in this channel")
}

pub fn check_forum_topic_post_allowed(
    db: &ServerDatabase,
    chat_id: ChatId,
    topic_id: Option<gpui_telegram_core::types::TopicId>,
    is_admin: bool,
) -> Result<(), &'static str> {
    let Some(tid) = topic_id else {
        return Ok(());
    };
    if is_admin {
        return Ok(());
    }
    if let Ok(Some(topic)) = db.get_forum_topic(chat_id, tid) {
        if topic.is_closed {
            return Err("Forum topic is closed");
        }
    }
    Ok(())
}

pub fn check_slowmode(
    db: &ServerDatabase,
    chat: &ChatRecord,
    user_id: UserId,
    is_admin: bool,
    now_ms: i64,
) -> Result<(), u64> {
    if chat.slowmode_seconds == 0 || is_admin {
        return Ok(());
    }
    let slowmode_ms = (chat.slowmode_seconds as i64) * 1000;
    if let Ok(Some(last_ms)) = db.get_last_message_date_for_sender(chat.chat_id, user_id) {
        let elapsed = now_ms - last_ms;
        if elapsed < slowmode_ms {
            let remaining_ms = slowmode_ms - elapsed;
            let retry_after = ((remaining_ms + 999) / 1000).max(1) as u64;
            return Err(retry_after);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn record_admin_log_event(
    db: &ServerDatabase,
    gateway_hub: &GatewayHub,
    chat_id: ChatId,
    actor_user_id: UserId,
    action: &str,
    target_user_id: Option<UserId>,
    target_message_id: Option<MsgId>,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Option<i64> {
    let chat = db.get_chat(chat_id).ok().flatten()?;
    if !matches!(chat.chat_type, 1 | 2 | 3) {
        return None;
    }
    let before_str = before.and_then(|v| serde_json::to_string(v).ok());
    let after_str = after.and_then(|v| serde_json::to_string(v).ok());
    let entry_id = db
        .insert_admin_log_entry(
            chat_id,
            actor_user_id,
            action,
            target_user_id,
            target_message_id,
            before_str.as_deref(),
            after_str.as_deref(),
        )
        .ok()?;
    let frame = WsServerFrame::Update(UpdateEvent::AdminLogEntryAdded { chat_id, entry_id });
    if let Ok(admins) = db.list_chat_admin_user_ids(chat_id) {
        for adm in admins {
            gateway_hub.broadcast_to_user(adm, frame.clone());
        }
    }
    Some(entry_id)
}

pub fn content_media_type(content: &MessageContent) -> Option<&'static str> {
    match content {
        MessageContent::Photo { .. } => Some("photo"),
        MessageContent::Video { .. } => Some("video"),
        MessageContent::Audio { .. } => Some("audio"),
        MessageContent::Media(_) => Some("media"),
        MessageContent::Voice(_) => Some("voice"),
        MessageContent::VideoNote(_) => Some("video_note"),
        MessageContent::Document { .. } => Some("document"),
        MessageContent::Poll(_) => Some("poll"),
        MessageContent::Todo(_) => Some("todo"),
        MessageContent::Invoice(_) => Some("invoice"),
        MessageContent::GenerativeCard(_) => Some("generative_card"),
        MessageContent::Sticker(_) => Some("sticker"),
        MessageContent::Animation(_) => Some("animation"),
        MessageContent::Contact(_) => Some("contact"),
        MessageContent::Location(_) => Some("location"),
        MessageContent::LiveLocation(_) => Some("live_location"),
        MessageContent::Venue(_) => Some("venue"),
        MessageContent::WebPage(_) => Some("web_page"),
        MessageContent::Dice(_) => Some("dice"),
        MessageContent::Call(_) => Some("call"),
        MessageContent::ServiceAction(_) => Some("service_action"),
        MessageContent::HtmlWidget(_) => Some("html_widget"),
        MessageContent::Text { .. } | MessageContent::Encrypted(_) => None,
    }
}

pub fn is_supported_dice_emoji(emoji: &str) -> bool {
    matches!(emoji.trim(), "🎲" | "🎯" | "🏀" | "⚽" | "🎳" | "🎰")
}

pub fn roll_server_dice_value(emoji: &str) -> u8 {
    let mut buf = [0u8; 1];
    if getrandom::getrandom(&mut buf).is_err() {
        let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(1) as u64;
        buf[0] = (nanos ^ (nanos >> 8)) as u8;
    }
    match emoji.trim() {
        "🎰" => (buf[0] % 64) + 1,
        "🏀" | "⚽" => (buf[0] % 5) + 1,
        _ => (buf[0] % 6) + 1,
    }
}

pub fn normalize_content_value(raw: &Value) -> Value {
    let mut cloned = raw.clone();
    let Some(obj) = cloned.as_object_mut() else {
        return cloned;
    };
    let kind = obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(data) = obj.get_mut("data").and_then(|v| v.as_object_mut()) {
        if kind == "HtmlWidget" {
            let needs_url = data
                .get("widget_url")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().is_empty())
                .unwrap_or(true);
            if needs_url {
                if let Some(url_val) = data.get("url").cloned() {
                    data.insert("widget_url".to_string(), url_val);
                }
            }
            if !data.contains_key("bot_id") {
                data.insert("bot_id".to_string(), json!(0));
            }
            if !data.contains_key("title") {
                data.insert("title".to_string(), json!("Widget"));
            }
        } else if kind == "Dice" {
            // Client-supplied dice values are never trusted; always normalize placeholder before server-side roll.
            data.insert("value".to_string(), json!(1));
        }
    }
    cloned
}
