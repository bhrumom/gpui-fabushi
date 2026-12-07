use crate::db::miniapp_store::{
    BOTFATHER_USER_ID, BotRegistryRecord, MiniAppRecord, percent_decode_component,
};
use crate::db::schema::{ChatRecord, UserRecord};
use crate::messaging::pipeline::MessagePipeline;
use crate::routes::bots_miniapps::{bot_record_to_entry, miniapp_record_to_entry};
use crate::routes::broadcast_chat_pts;
use crate::search::PublicCatalogSearchService;
use crate::server::{AppState, extract_message_content_text};
use crate::ws::bot_event_hub::{
    CallbackResolveError, DEFAULT_BOT_LOOP_MAX_HOPS, InlineQueryAnswerPayload, InlineResolveError,
    PendingCallbackQuery,
};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use gpui_telegram_core::types::{ChatId, MsgId, PeerId, TopicId, UserId};
use gpui_telegram_proto::creations::{CREATOR_STUDIO_BOT_USER_ID, CreationKind};
use gpui_telegram_proto::message::{
    ForceReply, InlineKeyboardButton, InlineKeyboardMarkup, KeyboardButton, KeyboardButtonPollType,
    KeyboardButtonRequestPeer, MessageContent, MessageEntity, MessageEntityType, MessageItem,
    ReplyHeader, ReplyKeyboardMarkup, ReplyKeyboardRemove, ReplyMarkup, WebAppInfo,
};
use gpui_telegram_proto::miniapp_contracts::{BotCommandSpec, validate_bot_command};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

// ============================================================================
// Standard Telegram Bot API Response Helpers
// ============================================================================

pub(crate) fn bot_ok(result: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "result": result })),
    )
        .into_response()
}

pub(crate) fn bot_err(status: StatusCode, error_code: i64, description: &str) -> Response {
    (
        status,
        Json(json!({ "ok": false, "error_code": error_code, "description": description })),
    )
        .into_response()
}

pub(crate) fn extract_bot_auth_header(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    if raw.len() > 4 && raw[..4].eq_ignore_ascii_case("bot ") {
        let tok = raw[4..].trim();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

// ============================================================================
// JSON Serializers (1:1 Official Telegram Bot API Shapes)
// ============================================================================

pub(crate) fn tg_user_json(user: &UserRecord) -> Value {
    let mut obj = Map::new();
    obj.insert("id".to_string(), json!(user.user_id.0));
    obj.insert("is_bot".to_string(), json!(user.is_bot));
    obj.insert("first_name".to_string(), json!(user.first_name));
    if let Some(last) = user.last_name.as_deref().filter(|s| !s.trim().is_empty()) {
        obj.insert("last_name".to_string(), json!(last));
    }
    if let Some(un) = user.username.as_deref().filter(|s| !s.trim().is_empty()) {
        obj.insert("username".to_string(), json!(un));
    }
    if !user.is_bot {
        obj.insert("language_code".to_string(), json!("zh-hans"));
    }
    Value::Object(obj)
}

pub(crate) fn tg_bot_user_json(bot: &BotRegistryRecord) -> Value {
    json!({
        "id": bot.bot_user_id,
        "is_bot": true,
        "first_name": bot.display_name,
        "username": bot.username,
        "can_join_groups": bot.can_join_groups,
        "can_read_all_group_messages": bot.can_read_all_group_messages,
        "supports_inline_queries": bot.is_inline,
        "has_main_web_app": bot.has_main_app,
    })
}

pub(crate) fn tg_private_chat_json(user: &UserRecord) -> Value {
    let mut obj = Map::new();
    obj.insert("id".to_string(), json!(user.user_id.0));
    obj.insert("type".to_string(), json!("private"));
    obj.insert("first_name".to_string(), json!(user.first_name));
    if let Some(last) = user.last_name.as_deref().filter(|s| !s.trim().is_empty()) {
        obj.insert("last_name".to_string(), json!(last));
    }
    if let Some(un) = user.username.as_deref().filter(|s| !s.trim().is_empty()) {
        obj.insert("username".to_string(), json!(un));
    }
    Value::Object(obj)
}

pub(crate) fn tg_group_chat_json(chat: &ChatRecord) -> Value {
    let chat_type = match chat.chat_type {
        1 => "group",
        2 => "supergroup",
        3 => "channel",
        _ => "group",
    };
    let mut obj = Map::new();
    obj.insert("id".to_string(), json!(chat.chat_id.0));
    obj.insert("type".to_string(), json!(chat_type));
    obj.insert("title".to_string(), json!(chat.title));
    if let Some(un) = chat.username.as_deref().filter(|s| !s.trim().is_empty()) {
        obj.insert("username".to_string(), json!(un));
    }
    Value::Object(obj)
}

pub(crate) fn tg_poll_json(poll: &gpui_telegram_proto::cards::PollCard) -> Value {
    let opts: Vec<Value> = poll
        .options
        .iter()
        .map(|o| json!({ "text": o.text, "voter_count": o.vote_count }))
        .collect();
    let mut obj = Map::new();
    obj.insert("id".into(), json!(poll.id));
    obj.insert("question".into(), json!(poll.question));
    obj.insert("options".into(), Value::Array(opts));
    obj.insert("total_voter_count".into(), json!(poll.total_voters));
    obj.insert("is_closed".into(), json!(poll.is_closed));
    obj.insert("is_anonymous".into(), json!(poll.is_anonymous));
    obj.insert(
        "type".into(),
        json!(if poll.is_quiz { "quiz" } else { "regular" }),
    );
    obj.insert(
        "allows_multiple_answers".into(),
        json!(poll.allows_multiple_answers),
    );
    if let Some(corr) = poll.correct_option_id {
        obj.insert("correct_option_id".into(), json!(corr));
    }
    if let Some(ref sol) = poll.solution {
        obj.insert("explanation".into(), json!(sol));
    }
    if let Some(cp) = poll.close_period {
        obj.insert("open_period".into(), json!(cp));
    }
    if let Some(cd) = poll.close_date {
        obj.insert("close_date".into(), json!(cd));
    }
    Value::Object(obj)
}

pub(crate) fn tg_inline_keyboard_reply_markup(kb: &[Vec<InlineKeyboardButton>]) -> Value {
    let rows: Vec<Value> = kb
        .iter()
        .map(|row| {
            Value::Array(
                row.iter()
                    .map(|b| {
                        let mut m = Map::new();
                        m.insert("text".to_string(), json!(b.text));
                        if let Some(url) = b.url.as_deref() {
                            m.insert("url".to_string(), json!(url));
                        }
                        if let Some(wurl) = b.effective_web_app_url() {
                            m.insert("web_app".to_string(), json!({ "url": wurl }));
                        }
                        if let Some(sq) = b.switch_inline_query.as_deref() {
                            m.insert("switch_inline_query".to_string(), json!(sq));
                        }
                        if let Some(sqc) = b.switch_inline_query_current_chat.as_deref() {
                            m.insert("switch_inline_query_current_chat".to_string(), json!(sqc));
                        }
                        if let Some(ct) = b.copy_text.as_deref() {
                            m.insert("copy_text".to_string(), json!({ "text": ct }));
                        }
                        if let Some(ref login) = b.login_url {
                            m.insert("login_url".to_string(), json!(login));
                        }
                        if b.pay {
                            m.insert("pay".to_string(), json!(true));
                        }
                        if let Some(cb) = b.callback_data.as_deref() {
                            if let Some(sq) = cb.strip_prefix("switch_inline:") {
                                if !m.contains_key("switch_inline_query") {
                                    m.insert("switch_inline_query".to_string(), json!(sq));
                                }
                            } else {
                                m.insert("callback_data".to_string(), json!(cb));
                            }
                        }
                        Value::Object(m)
                    })
                    .collect(),
            )
        })
        .collect();
    json!({ "inline_keyboard": rows })
}

fn build_tg_message_json(
    msg_id: MsgId,
    from_val: Value,
    chat_val: Value,
    date_secs: i64,
    text: &str,
    kb_opt: Option<&Vec<Vec<InlineKeyboardButton>>>,
    entities: &[MessageEntity],
) -> Value {
    let mut obj = Map::new();
    obj.insert("message_id".to_string(), json!(msg_id.0));
    obj.insert("from".to_string(), from_val);
    obj.insert("chat".to_string(), chat_val);
    obj.insert("date".to_string(), json!(date_secs));
    obj.insert("text".to_string(), json!(text));
    if !entities.is_empty() {
        let ents: Vec<Value> = entities
            .iter()
            .filter_map(|e| {
                let kind = match &e.entity_type {
                    MessageEntityType::Bold => Some("bold"),
                    MessageEntityType::Italic => Some("italic"),
                    MessageEntityType::Underline => Some("underline"),
                    MessageEntityType::Strikethrough => Some("strikethrough"),
                    MessageEntityType::Spoiler => Some("spoiler"),
                    MessageEntityType::Code => Some("code"),
                    MessageEntityType::Pre { .. } => Some("pre"),
                    MessageEntityType::Url => Some("url"),
                    MessageEntityType::TextUrl { .. } => Some("text_link"),
                    MessageEntityType::Mention => Some("mention"),
                    MessageEntityType::Hashtag => Some("hashtag"),
                    MessageEntityType::BotCommand => Some("bot_command"),
                    MessageEntityType::CustomEmoji { .. } => Some("custom_emoji"),
                    MessageEntityType::Blockquote { collapsed: false } => Some("blockquote"),
                    MessageEntityType::Blockquote { collapsed: true } => {
                        Some("expandable_blockquote")
                    }
                    MessageEntityType::MentionName { .. } => Some("text_mention"),
                    MessageEntityType::Email => Some("email"),
                    MessageEntityType::Phone => Some("phone_number"),
                    MessageEntityType::Cashtag => Some("cashtag"),
                    MessageEntityType::BankCard => Some("bank_card"),
                    MessageEntityType::FormattedDate { .. } => Some("date_time"),
                    MessageEntityType::DiffInsert => Some("diff_insert"),
                    MessageEntityType::DiffDelete => Some("diff_delete"),
                    MessageEntityType::DiffReplace => Some("diff_replace"),
                }?;
                let mut em = Map::new();
                em.insert("offset".to_string(), json!(e.offset));
                em.insert("length".to_string(), json!(e.length));
                em.insert("type".to_string(), json!(kind));
                match &e.entity_type {
                    MessageEntityType::TextUrl { url } => {
                        em.insert("url".to_string(), json!(url));
                    }
                    MessageEntityType::Pre {
                        language: Some(lang),
                    } => {
                        em.insert("language".to_string(), json!(lang));
                    }
                    MessageEntityType::CustomEmoji { document_id } => {
                        em.insert(
                            "custom_emoji_id".to_string(),
                            json!(document_id.to_string()),
                        );
                    }
                    MessageEntityType::MentionName { user_id } => {
                        em.insert("user".to_string(), json!({ "id": user_id }));
                    }
                    MessageEntityType::FormattedDate { timestamp, format } => {
                        em.insert("unix_time".to_string(), json!(timestamp));
                        if let Some(fmt) = format {
                            em.insert("date_time_format".to_string(), json!(fmt));
                        }
                    }
                    _ => {}
                }
                Some(Value::Object(em))
            })
            .collect();
        if !ents.is_empty() {
            obj.insert("entities".to_string(), Value::Array(ents));
        }
    }
    if let Some(kb) = kb_opt.filter(|k| !k.is_empty()) {
        obj.insert(
            "reply_markup".to_string(),
            tg_inline_keyboard_reply_markup(kb),
        );
    }
    Value::Object(obj)
}

pub(crate) fn reply_markup_to_tg_json(rm: &ReplyMarkup) -> Value {
    match rm {
        ReplyMarkup::InlineKeyboard(ikb) => tg_inline_keyboard_reply_markup(&ikb.inline_keyboard),
        ReplyMarkup::ReplyKeyboard(rk) => {
            let mut m = Map::new();
            let rows: Vec<Value> = rk
                .keyboard
                .iter()
                .map(|row| {
                    Value::Array(
                        row.iter()
                            .map(|b| {
                                let mut bm = Map::new();
                                bm.insert("text".into(), json!(b.text));
                                if b.request_contact {
                                    bm.insert("request_contact".into(), json!(true));
                                }
                                if b.request_location {
                                    bm.insert("request_location".into(), json!(true));
                                }
                                if let Some(ref poll) = b.request_poll {
                                    bm.insert("request_poll".into(), json!(poll));
                                }
                                if let Some(ref peer) = b.request_peer {
                                    bm.insert("request_peer".into(), json!(peer));
                                }
                                if let Some(ref wa) = b.web_app {
                                    bm.insert("web_app".into(), json!(wa));
                                }
                                Value::Object(bm)
                            })
                            .collect(),
                    )
                })
                .collect();
            m.insert("keyboard".into(), Value::Array(rows));
            if rk.resize {
                m.insert("resize_keyboard".into(), json!(true));
            }
            if rk.one_time {
                m.insert("one_time_keyboard".into(), json!(true));
            }
            if rk.persistent {
                m.insert("is_persistent".into(), json!(true));
            }
            if rk.selective {
                m.insert("selective".into(), json!(true));
            }
            if let Some(ref ph) = rk.input_field_placeholder {
                m.insert("input_field_placeholder".into(), json!(ph));
            }
            Value::Object(m)
        }
        ReplyMarkup::ReplyKeyboardRemove(rem) => {
            let mut m = Map::new();
            m.insert("remove_keyboard".into(), json!(rem.remove_keyboard));
            if rem.selective {
                m.insert("selective".into(), json!(true));
            }
            Value::Object(m)
        }
        ReplyMarkup::ForceReply(fr) => {
            let mut m = Map::new();
            m.insert("force_reply".into(), json!(fr.force_reply));
            if let Some(ref ph) = fr.input_field_placeholder {
                m.insert("input_field_placeholder".into(), json!(ph));
            }
            if fr.selective {
                m.insert("selective".into(), json!(true));
            }
            Value::Object(m)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_tg_message_json_from_content(
    msg_id: MsgId,
    from_val: Value,
    chat_val: Value,
    date_secs: i64,
    content: &MessageContent,
    reply_markup_opt: Option<&ReplyMarkup>,
    kb_opt: Option<&Vec<Vec<InlineKeyboardButton>>>,
    topic_id: Option<i64>,
    media_group_id: Option<i64>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("message_id".into(), json!(msg_id.0));
    obj.insert("from".into(), from_val);
    obj.insert("chat".into(), chat_val);
    obj.insert("date".into(), json!(date_secs));
    if let Some(tid) = topic_id.filter(|&t| t > 0) {
        obj.insert("message_thread_id".into(), json!(tid));
    }
    if let Some(gid) = media_group_id {
        obj.insert("media_group_id".into(), json!(gid.to_string()));
    }
    match content {
        MessageContent::Text { text, entities } => {
            let base = build_tg_message_json(
                msg_id,
                Value::Null,
                Value::Null,
                date_secs,
                text,
                None,
                entities,
            );
            if let Some(bobj) = base.as_object() {
                if let Some(t) = bobj.get("text") {
                    obj.insert("text".into(), t.clone());
                }
                if let Some(e) = bobj.get("entities") {
                    obj.insert("entities".into(), e.clone());
                }
            }
        }
        MessageContent::Photo {
            file_id,
            caption,
            width,
            height,
        } => {
            let uid: String = file_id.chars().take(16).collect();
            obj.insert(
                "photo".into(),
                json!([{
                    "file_id": file_id,
                    "file_unique_id": uid,
                    "width": width,
                    "height": height,
                }]),
            );
            if let Some(cap) = caption.as_deref().filter(|s| !s.is_empty()) {
                obj.insert("caption".into(), json!(cap));
            }
        }
        MessageContent::Video {
            file_id,
            duration,
            width,
            height,
            caption,
        } => {
            let uid: String = file_id.chars().take(16).collect();
            obj.insert(
                "video".into(),
                json!({
                    "file_id": file_id,
                    "file_unique_id": uid,
                    "width": width,
                    "height": height,
                    "duration": duration,
                }),
            );
            if let Some(cap) = caption.as_deref().filter(|s| !s.is_empty()) {
                obj.insert("caption".into(), json!(cap));
            }
        }
        MessageContent::Document {
            file_id,
            file_name,
            mime_type,
            size_bytes,
            caption,
        } => {
            let uid: String = file_id.chars().take(16).collect();
            obj.insert(
                "document".into(),
                json!({
                    "file_id": file_id,
                    "file_unique_id": uid,
                    "file_name": file_name,
                    "mime_type": mime_type,
                    "file_size": size_bytes,
                }),
            );
            if let Some(cap) = caption.as_deref().filter(|s| !s.is_empty()) {
                obj.insert("caption".into(), json!(cap));
            }
        }
        MessageContent::Audio {
            file_id,
            duration,
            title,
            performer,
            caption,
        } => {
            let uid: String = file_id.chars().take(16).collect();
            obj.insert(
                "audio".into(),
                json!({
                    "file_id": file_id,
                    "file_unique_id": uid,
                    "duration": duration,
                    "title": title,
                    "performer": performer,
                }),
            );
            if let Some(cap) = caption.as_deref().filter(|s| !s.is_empty()) {
                obj.insert("caption".into(), json!(cap));
            }
        }
        MessageContent::Voice(v) => {
            let uid: String = v.file_id.chars().take(16).collect();
            obj.insert(
                "voice".into(),
                json!({
                    "file_id": v.file_id,
                    "file_unique_id": uid,
                    "duration": v.duration_seconds,
                    "mime_type": v.mime_type,
                    "file_size": v.size_bytes,
                }),
            );
            if let Some(t) = v.transcript.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("caption".into(), json!(t));
            }
        }
        MessageContent::VideoNote(v) => {
            let uid: String = v.file_id.chars().take(16).collect();
            obj.insert(
                "video_note".into(),
                json!({
                    "file_id": v.file_id,
                    "file_unique_id": uid,
                    "length": v.diameter,
                    "duration": v.duration_seconds,
                    "file_size": v.size_bytes,
                }),
            );
        }
        MessageContent::Sticker(s) => {
            let uid: String = s.file_id.chars().take(16).collect();
            obj.insert(
                "sticker".into(),
                json!({
                    "file_id": s.file_id,
                    "file_unique_id": uid,
                    "width": s.width,
                    "height": s.height,
                    "is_animated": s.is_animated,
                    "is_video": s.is_video,
                    "emoji": s.emoji,
                    "file_size": s.size_bytes,
                }),
            );
        }
        MessageContent::Animation(a) => {
            let uid: String = a.file_id.chars().take(16).collect();
            obj.insert(
                "animation".into(),
                json!({
                    "file_id": a.file_id,
                    "file_unique_id": uid,
                    "width": a.width,
                    "height": a.height,
                    "duration": a.duration_seconds,
                    "file_name": a.file_name,
                    "mime_type": a.mime_type,
                    "file_size": a.size_bytes,
                }),
            );
            if let Some(cap) = a.caption.as_deref().filter(|s| !s.is_empty()) {
                obj.insert("caption".into(), json!(cap));
            }
        }
        MessageContent::Location(l) => {
            obj.insert(
                "location".into(),
                json!({
                    "latitude": l.latitude,
                    "longitude": l.longitude,
                    "horizontal_accuracy": l.horizontal_accuracy,
                }),
            );
        }
        MessageContent::LiveLocation(l) => {
            obj.insert(
                "location".into(),
                json!({
                    "latitude": l.latitude,
                    "longitude": l.longitude,
                    "horizontal_accuracy": l.horizontal_accuracy,
                    "live_period": l.live_period_seconds,
                    "heading": l.heading,
                    "proximity_alert_radius": l.proximity_alert_radius,
                }),
            );
        }
        MessageContent::Venue(v) => {
            obj.insert(
                "location".into(),
                json!({ "latitude": v.latitude, "longitude": v.longitude }),
            );
            obj.insert(
                "venue".into(),
                json!({
                    "location": { "latitude": v.latitude, "longitude": v.longitude },
                    "title": v.title,
                    "address": v.address,
                    "foursquare_id": v.foursquare_id,
                    "foursquare_type": v.foursquare_type,
                }),
            );
        }
        MessageContent::Contact(c) => {
            obj.insert(
                "contact".into(),
                json!({
                    "phone_number": c.phone_number,
                    "first_name": c.first_name,
                    "last_name": c.last_name,
                    "user_id": c.user_id,
                    "vcard": c.vcard,
                }),
            );
        }
        MessageContent::Poll(p) => {
            obj.insert("poll".into(), tg_poll_json(p));
        }
        MessageContent::Dice(d) => {
            obj.insert("dice".into(), json!({ "emoji": d.emoji, "value": d.value }));
        }
        MessageContent::Todo(t) => {
            let tasks: Vec<Value> = t
                .items
                .iter()
                .map(|i| json!({ "id": i.id, "text": i.title, "completed": i.completed }))
                .collect();
            obj.insert(
                "checklist".into(),
                json!({
                    "id": t.id,
                    "title": t.title,
                    "tasks": tasks,
                    "completed_count": t.completed_count,
                }),
            );
        }
        _ => {
            obj.insert("text".into(), json!(extract_message_content_text(content)));
        }
    }
    if let Some(rm) = reply_markup_opt {
        obj.insert("reply_markup".into(), reply_markup_to_tg_json(rm));
    } else if let Some(kb) = kb_opt.filter(|k| !k.is_empty()) {
        obj.insert("reply_markup".into(), tg_inline_keyboard_reply_markup(kb));
    }
    Value::Object(obj)
}

fn extract_bot_command_entities(text: &str) -> Vec<MessageEntity> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('/') {
        return Vec::new();
    }
    let token_end = trimmed
        .find(|c: char| c.is_whitespace())
        .unwrap_or(trimmed.len());
    let cmd_tok = &trimmed[..token_end];
    if cmd_tok.len() <= 1 {
        return Vec::new();
    }
    let leading_ws = text.len() - trimmed.len();
    let offset = text[..leading_ws].encode_utf16().count() as u32;
    let length = cmd_tok.encode_utf16().count() as u32;
    vec![MessageEntity::new(
        offset,
        length,
        MessageEntityType::BotCommand,
    )]
}

// ============================================================================
// Update Enqueueing + Webhook Delivery + Cross-Route Hooks
// ============================================================================

pub(crate) fn enqueue_update_and_maybe_webhook(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    partial_update: Value,
) {
    let payload_str = match serde_json::to_string(&partial_update) {
        Ok(s) => s,
        Err(_) => return,
    };
    let Ok(saved) = state
        .db
        .enqueue_bot_api_update(bot.bot_user_id, &payload_str)
    else {
        return;
    };
    let mut full_update = match partial_update {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    full_update.insert("update_id".to_string(), json!(saved.update_id));
    let delivery_body = Value::Object(full_update);

    // Always wake blocking getUpdates long-polls AND push to active /api/v1/bots/ws sockets.
    state
        .bot_event_hub
        .publish_update(bot.bot_user_id, delivery_body.clone());

    let webhook_url = bot.webhook_url.trim().to_string();
    if webhook_url.is_empty() {
        return;
    }

    // Filter against configured webhook allowed_updates when non-empty.
    if let Ok(allowed) = serde_json::from_str::<Vec<String>>(&bot.webhook_allowed_updates_json) {
        if !allowed.is_empty() {
            let matches = delivery_body.as_object().is_some_and(|obj| {
                obj.keys()
                    .any(|k| k != "update_id" && allowed.iter().any(|a| a == k))
            });
            if !matches {
                return;
            }
        }
    }

    let secret_token = bot.webhook_secret_token.clone();
    let allow_private = state.config.ssrf_allow_private_nets;
    let bot_user_id = bot.bot_user_id;
    let weak_state = Arc::downgrade(state);
    let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();

    tokio::spawn(async move {
        const BACKOFFS_SECS: [u64; 3] = [1, 3, 9];
        for (attempt, &delay_secs) in BACKOFFS_SECS.iter().enumerate() {
            let validated =
                match crate::security::ssrf::validate_outbound_url(&webhook_url, allow_private)
                    .await
                {
                    Ok(v) => v,
                    Err(reason) => {
                        tracing::warn!(
                            webhook_url = %webhook_url,
                            reason = %reason,
                            "Blocked Bot API webhook delivery by SSRF guard"
                        );
                        if let Some(st) = weak_state.upgrade() {
                            let _ = st.db.record_bot_webhook_error(
                                bot_user_id,
                                chrono::Utc::now().timestamp(),
                                &format!("SSRF blocked: {reason}"),
                            );
                        }
                        return;
                    }
                };
            let client = match crate::security::ssrf::build_ssrf_safe_http_client(
                &validated,
                Duration::from_secs(3),
                Duration::from_secs(6),
            ) {
                Ok(c) => c,
                Err(reason) => {
                    if let Some(st) = weak_state.upgrade() {
                        let _ = st.db.record_bot_webhook_error(
                            bot_user_id,
                            chrono::Utc::now().timestamp(),
                            &format!("HTTP client error: {reason}"),
                        );
                    }
                    return;
                }
            };
            let mut req = client.post(validated.url).json(&delivery_body);
            if !secret_token.trim().is_empty() {
                req = req.header("X-Telegram-Bot-Api-Secret-Token", secret_token.trim());
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Some(st) = weak_state.upgrade() {
                        let _ = st.db.clear_bot_webhook_error(bot_user_id);
                    }
                    return;
                }
                Ok(resp) if resp.status().is_client_error() => {
                    let msg = format!(
                        "Wrong response from the webhook: {}",
                        resp.status().as_u16()
                    );
                    if let Some(st) = weak_state.upgrade() {
                        let _ = st.db.record_bot_webhook_error(
                            bot_user_id,
                            chrono::Utc::now().timestamp(),
                            &msg,
                        );
                    }
                    return;
                }
                Ok(resp) => {
                    let msg = format!(
                        "Wrong response from the webhook: {}",
                        resp.status().as_u16()
                    );
                    if let Some(st) = weak_state.upgrade() {
                        let _ = st.db.record_bot_webhook_error(
                            bot_user_id,
                            chrono::Utc::now().timestamp(),
                            &msg,
                        );
                    }
                }
                Err(e) => {
                    if let Some(st) = weak_state.upgrade() {
                        let _ = st.db.record_bot_webhook_error(
                            bot_user_id,
                            chrono::Utc::now().timestamp(),
                            &format!("Webhook delivery failed: {e}"),
                        );
                    }
                }
            }
            if attempt + 1 < BACKOFFS_SECS.len() {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
                    _ = shutdown_rx.changed() => return,
                }
            }
        }
    });
}

/// Enqueues a `community_mention` or `community_comment` update into `bot_api_updates` (`getUpdates`)
/// and triggers a non-blocking webhook POST with `X-Telegram-Bot-Api-Secret-Token` if configured.
pub fn enqueue_community_bot_update(
    state: &Arc<AppState>,
    target_bot_user_id: i64,
    kind: &str,
    payload: Value,
) {
    if target_bot_user_id <= 0 || target_bot_user_id == BOTFATHER_USER_ID as i64 {
        return;
    }
    let Ok(Some(bot)) = state.db.get_bot_by_user_id(target_bot_user_id) else {
        return;
    };
    enqueue_update_and_maybe_webhook(state, &bot, json!({ kind: payload }));
}

fn text_mentions_bot_at_boundary(text: &str, bot_username: &str) -> bool {
    let target = format!("@{}", bot_username.to_ascii_lowercase());
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(&target) {
        let idx = start + rel;
        let prev_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_';
        let after = idx + target.len();
        let next_ok =
            after >= bytes.len() || (!bytes[after].is_ascii_alphanumeric() && bytes[after] != b'_');
        if prev_ok && next_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn command_matches_bot_privacy(text: &str, bot_username: &str) -> bool {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('/') {
        return false;
    }
    let tok_end = trimmed
        .find(|c: char| c.is_whitespace())
        .unwrap_or(trimmed.len());
    let cmd_tok = &trimmed[1..tok_end];
    if cmd_tok.is_empty() {
        return false;
    }
    if let Some((_, target)) = cmd_tok.split_once('@') {
        target.eq_ignore_ascii_case(bot_username)
    } else {
        true
    }
}

/// Enqueues a `message` or `channel_post` update respecting Bot Privacy Mode (`can_read_all_group_messages`).
#[allow(clippy::too_many_arguments)]
pub fn record_incoming_user_message_for_bot(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    msg_id: MsgId,
    text: &str,
    reply_to_msg_id: Option<MsgId>,
    topic_id: Option<TopicId>,
    date_ms: i64,
    is_service_event: bool,
) {
    let Ok(Some(chat)) = state.db.get_chat(chat_id) else {
        return;
    };
    let Ok(Some(sender)) = state.db.get_user(sender_id) else {
        return;
    };
    if !sender.is_bot {
        state.bot_event_hub.reset_chat_hops(chat_id);
    } else {
        return;
    }
    let members = state.db.get_chat_members(chat_id).unwrap_or_default();
    let is_dm = matches!(chat.chat_type, 0 | 4);
    let is_channel = chat.chat_type == 3;
    let entities = extract_bot_command_entities(text);
    let entities_val = if !entities.is_empty() {
        Some(
            entities
                .iter()
                .map(|e| json!({ "offset": e.offset, "length": e.length, "type": "bot_command" }))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };

    let replied_msg =
        reply_to_msg_id.and_then(|rid| state.db.get_message(chat_id, rid).ok().flatten());

    for member_id in members {
        if member_id == sender_id
            || member_id.0 == BOTFATHER_USER_ID
            || member_id.0 == CREATOR_STUDIO_BOT_USER_ID as u64
        {
            continue;
        }
        let Ok(Some(bot)) = state.db.get_bot_by_user_id(member_id.0 as i64) else {
            continue;
        };

        if is_dm {
            let _ = state
                .db
                .mark_user_started_bot_chat(sender_id.0 as i64, bot.bot_user_id);
        } else if !is_channel && !bot.can_read_all_group_messages && !is_service_event {
            let is_mentioned = text_mentions_bot_at_boundary(text, &bot.username);
            let is_cmd_for_bot = command_matches_bot_privacy(text, &bot.username);
            let is_reply_to_bot = replied_msg
                .as_ref()
                .is_some_and(|r| r.sender_id == UserId(bot.bot_user_id as u64));
            if !is_mentioned && !is_cmd_for_bot && !is_reply_to_bot {
                continue;
            }
        }

        let chat_val = if is_dm {
            tg_private_chat_json(&sender)
        } else {
            tg_group_chat_json(&chat)
        };
        let mut msg_obj = Map::new();
        msg_obj.insert("message_id".to_string(), json!(msg_id.0));
        msg_obj.insert("from".to_string(), tg_user_json(&sender));
        msg_obj.insert("chat".to_string(), chat_val.clone());
        msg_obj.insert("date".to_string(), json!(date_ms / 1000));
        msg_obj.insert("text".to_string(), json!(text));
        if let Some(tid) = topic_id.filter(|t| t.0 > 0) {
            msg_obj.insert("message_thread_id".to_string(), json!(tid.0));
        }
        if let Some(ref rmsg) = replied_msg {
            let rtext = MessagePipeline::record_to_item(rmsg)
                .ok()
                .map(|i| extract_message_content_text(&i.content))
                .unwrap_or_default();
            let rfrom = state
                .db
                .get_user(rmsg.sender_id)
                .ok()
                .flatten()
                .map(|u| tg_user_json(&u))
                .unwrap_or_else(|| json!({ "id": rmsg.sender_id.0 }));
            msg_obj.insert(
                "reply_to_message".to_string(),
                json!({
                    "message_id": rmsg.message_id.0,
                    "from": rfrom,
                    "chat": chat_val,
                    "date": rmsg.date_ms / 1000,
                    "text": rtext,
                }),
            );
        }
        if let Some(ref ents) = entities_val {
            msg_obj.insert("entities".to_string(), json!(ents));
        }
        let field_key = if is_channel {
            "channel_post"
        } else {
            "message"
        };
        enqueue_update_and_maybe_webhook(state, &bot, json!({ field_key: Value::Object(msg_obj) }));
    }
}

/// Enqueues a `callback_query` update for a bot when a user clicks an inline keyboard button.
pub fn record_incoming_callback_query_for_bot(
    state: &Arc<AppState>,
    chat_id: ChatId,
    sender_id: UserId,
    bot_user_id: UserId,
    msg_id: MsgId,
    callback_data: &str,
) -> Option<String> {
    if bot_user_id.0 == BOTFATHER_USER_ID || bot_user_id.0 == CREATOR_STUDIO_BOT_USER_ID as u64 {
        return None;
    }
    let bot = state
        .db
        .get_bot_by_user_id(bot_user_id.0 as i64)
        .ok()
        .flatten()?;
    let sender = state.db.get_user(sender_id).ok().flatten()?;
    let chat = state.db.get_chat(chat_id).ok().flatten()?;
    let is_dm = matches!(chat.chat_type, 0 | 4);
    if is_dm {
        let _ = state
            .db
            .mark_user_started_bot_chat(sender_id.0 as i64, bot.bot_user_id);
    }
    let qid = format!("cbq_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    state
        .bot_event_hub
        .register_callback_query(PendingCallbackQuery {
            query_id: qid.clone(),
            bot_user_id: bot.bot_user_id,
            chat_id,
            message_id: msg_id,
            from_user_id: sender_id,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
            answered: false,
        });
    let chat_val = if is_dm {
        tg_private_chat_json(&sender)
    } else {
        tg_group_chat_json(&chat)
    };
    let existing_msg = state.db.get_message(chat_id, msg_id).ok().flatten();
    let msg_text = existing_msg
        .as_ref()
        .and_then(|r| MessagePipeline::record_to_item(r).ok())
        .map(|item| extract_message_content_text(&item.content))
        .unwrap_or_default();
    let msg_date = existing_msg
        .as_ref()
        .map(|r| r.date_ms / 1000)
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let msg_val = json!({
        "message_id": msg_id.0,
        "from": tg_bot_user_json(&bot),
        "chat": chat_val,
        "date": msg_date,
        "text": msg_text,
    });
    let update = json!({
        "callback_query": {
            "id": qid,
            "from": tg_user_json(&sender),
            "message": msg_val,
            "chat_instance": chat_id.0.to_string(),
            "data": callback_data,
        }
    });
    enqueue_update_and_maybe_webhook(state, &bot, update);
    Some(qid)
}

/// Emits `edited_message` or `edited_channel_post` updates to eligible bots in the chat.
pub fn record_edited_message_for_bots(
    state: &Arc<AppState>,
    chat_id: ChatId,
    msg_id: MsgId,
    sender_id: UserId,
    new_text: &str,
    edit_date_ms: i64,
) {
    let Ok(Some(chat)) = state.db.get_chat(chat_id) else {
        return;
    };
    let Ok(Some(sender)) = state.db.get_user(sender_id) else {
        return;
    };
    let is_dm = matches!(chat.chat_type, 0 | 4);
    let is_channel = chat.chat_type == 3;
    let members = state.db.get_chat_members(chat_id).unwrap_or_default();
    let field_key = if is_channel {
        "edited_channel_post"
    } else {
        "edited_message"
    };
    for member_id in members {
        if member_id == sender_id
            || member_id.0 == BOTFATHER_USER_ID
            || member_id.0 == CREATOR_STUDIO_BOT_USER_ID as u64
        {
            continue;
        }
        let Ok(Some(bot)) = state.db.get_bot_by_user_id(member_id.0 as i64) else {
            continue;
        };
        if !is_dm
            && !is_channel
            && !bot.can_read_all_group_messages
            && !text_mentions_bot_at_boundary(new_text, &bot.username)
            && !command_matches_bot_privacy(new_text, &bot.username)
        {
            continue;
        }
        let chat_val = if is_dm {
            tg_private_chat_json(&sender)
        } else {
            tg_group_chat_json(&chat)
        };
        enqueue_update_and_maybe_webhook(
            state,
            &bot,
            json!({
                field_key: {
                    "message_id": msg_id.0,
                    "from": tg_user_json(&sender),
                    "chat": chat_val,
                    "date": edit_date_ms / 1000,
                    "edit_date": edit_date_ms / 1000,
                    "text": new_text,
                }
            }),
        );
    }
}

/// Emits `chosen_inline_result` update to a specific bot.
pub fn record_chosen_inline_result_for_bot(
    state: &Arc<AppState>,
    bot_user_id: i64,
    from_uid: UserId,
    result_id: &str,
    query: &str,
    inline_message_id: Option<&str>,
) {
    if bot_user_id <= 0
        || bot_user_id == BOTFATHER_USER_ID as i64
        || bot_user_id == CREATOR_STUDIO_BOT_USER_ID as i64
    {
        return;
    }
    let Ok(Some(bot)) = state.db.get_bot_by_user_id(bot_user_id) else {
        return;
    };
    let Ok(Some(from_user)) = state.db.get_user(from_uid) else {
        return;
    };
    let mut payload = Map::new();
    payload.insert("result_id".into(), json!(result_id));
    payload.insert("from".into(), tg_user_json(&from_user));
    payload.insert("query".into(), json!(query));
    if let Some(imid) = inline_message_id.filter(|s| !s.trim().is_empty()) {
        payload.insert("inline_message_id".into(), json!(imid));
    }
    enqueue_update_and_maybe_webhook(
        state,
        &bot,
        json!({ "chosen_inline_result": Value::Object(payload) }),
    );
}

/// Emits `my_chat_member` (if target is a bot) and `chat_member` (to admin bots in the chat).
pub fn record_chat_member_change_for_bots(
    state: &Arc<AppState>,
    chat_id: ChatId,
    actor_id: UserId,
    target_uid: UserId,
    old_role: &str,
    new_role: &str,
) {
    let Ok(Some(chat)) = state.db.get_chat(chat_id) else {
        return;
    };
    let Ok(Some(actor)) = state.db.get_user(actor_id) else {
        return;
    };
    let Ok(Some(target)) = state.db.get_user(target_uid) else {
        return;
    };
    let now_secs = chrono::Utc::now().timestamp();
    let old_status = super::telegram_bot_api_admin::role_to_tg_status(old_role);
    let new_status = super::telegram_bot_api_admin::role_to_tg_status(new_role);
    let chat_val = if matches!(chat.chat_type, 0 | 4) {
        tg_private_chat_json(&actor)
    } else {
        tg_group_chat_json(&chat)
    };
    let change_obj = json!({
        "chat": chat_val,
        "from": tg_user_json(&actor),
        "date": now_secs,
        "old_chat_member": {
            "status": old_status,
            "user": tg_user_json(&target),
        },
        "new_chat_member": {
            "status": new_status,
            "user": tg_user_json(&target),
        },
    });

    // 1. If target user is a registered bot, send `my_chat_member` directly to it.
    if target_uid.0 != BOTFATHER_USER_ID && target_uid.0 != CREATOR_STUDIO_BOT_USER_ID as u64 {
        if let Ok(Some(target_bot)) = state.db.get_bot_by_user_id(target_uid.0 as i64) {
            enqueue_update_and_maybe_webhook(
                state,
                &target_bot,
                json!({ "my_chat_member": change_obj }),
            );
        }
    }

    // 2. Notify other admin bots in the chat with `chat_member`.
    if let Ok(details) = state.db.get_chat_member_details(chat_id) {
        for d in details {
            if d.user_id == target_uid
                || d.user_id.0 == BOTFATHER_USER_ID
                || d.user_id.0 == CREATOR_STUDIO_BOT_USER_ID as u64
            {
                continue;
            }
            if !crate::db::ServerDatabase::is_admin_member_role(&d.role)
                && chat.creator_id != d.user_id
            {
                continue;
            }
            if let Ok(Some(admin_bot)) = state.db.get_bot_by_user_id(d.user_id.0 as i64) {
                enqueue_update_and_maybe_webhook(
                    state,
                    &admin_bot,
                    json!({ "chat_member": change_obj }),
                );
            }
        }
    }
}

/// Emits `chat_join_request` update to admin bots in the chat.
pub fn record_chat_join_request_for_bots(
    state: &Arc<AppState>,
    chat_id: ChatId,
    requester_uid: UserId,
    invite_link: Option<&str>,
    bio: Option<&str>,
) {
    let Ok(Some(chat)) = state.db.get_chat(chat_id) else {
        return;
    };
    let Ok(Some(requester)) = state.db.get_user(requester_uid) else {
        return;
    };
    let mut jr = Map::new();
    jr.insert("chat".into(), tg_group_chat_json(&chat));
    jr.insert("from".into(), tg_user_json(&requester));
    jr.insert("user_chat_id".into(), json!(requester.user_id.0));
    jr.insert("date".into(), json!(chrono::Utc::now().timestamp()));
    if let Some(b) = bio.filter(|s| !s.trim().is_empty()) {
        jr.insert("bio".into(), json!(b));
    }
    if let Some(link) = invite_link.filter(|s| !s.trim().is_empty()) {
        jr.insert("invite_link".into(), json!({ "invite_link": link }));
    }
    let payload = json!({ "chat_join_request": Value::Object(jr) });
    if let Ok(details) = state.db.get_chat_member_details(chat_id) {
        for d in details {
            if d.user_id.0 == BOTFATHER_USER_ID || d.user_id.0 == CREATOR_STUDIO_BOT_USER_ID as u64
            {
                continue;
            }
            if !crate::db::ServerDatabase::is_admin_member_role(&d.role)
                && chat.creator_id != d.user_id
            {
                continue;
            }
            if let Ok(Some(admin_bot)) = state.db.get_bot_by_user_id(d.user_id.0 as i64) {
                enqueue_update_and_maybe_webhook(state, &admin_bot, payload.clone());
            }
        }
    }
}

/// Emits `message_reaction` update to bot members in the chat.
pub fn record_message_reaction_for_bots(
    state: &Arc<AppState>,
    chat_id: ChatId,
    msg_id: MsgId,
    actor_uid: UserId,
    old_emojis: &[String],
    new_emojis: &[String],
) {
    let Ok(Some(chat)) = state.db.get_chat(chat_id) else {
        return;
    };
    let Ok(Some(actor)) = state.db.get_user(actor_uid) else {
        return;
    };
    let chat_val = if matches!(chat.chat_type, 0 | 4) {
        tg_private_chat_json(&actor)
    } else {
        tg_group_chat_json(&chat)
    };
    let to_tg = |list: &[String]| -> Vec<Value> {
        list.iter()
            .map(|e| json!({ "type": "emoji", "emoji": e }))
            .collect()
    };
    let payload = json!({
        "message_reaction": {
            "chat": chat_val,
            "message_id": msg_id.0,
            "user": tg_user_json(&actor),
            "date": chrono::Utc::now().timestamp(),
            "old_reaction": to_tg(old_emojis),
            "new_reaction": to_tg(new_emojis),
        }
    });
    for member_id in state.db.get_chat_members(chat_id).unwrap_or_default() {
        if member_id == actor_uid
            || member_id.0 == BOTFATHER_USER_ID
            || member_id.0 == CREATOR_STUDIO_BOT_USER_ID as u64
        {
            continue;
        }
        if let Ok(Some(bot)) = state.db.get_bot_by_user_id(member_id.0 as i64) {
            enqueue_update_and_maybe_webhook(state, &bot, payload.clone());
        }
    }
}

/// Emits `poll` update to the poll creator when it is a registered bot.
pub fn record_poll_update_for_bots(
    state: &Arc<AppState>,
    poll_creator_uid: UserId,
    poll: &gpui_telegram_proto::cards::PollCard,
) {
    if poll_creator_uid.0 == BOTFATHER_USER_ID
        || poll_creator_uid.0 == CREATOR_STUDIO_BOT_USER_ID as u64
    {
        return;
    }
    if let Ok(Some(bot)) = state.db.get_bot_by_user_id(poll_creator_uid.0 as i64) {
        enqueue_update_and_maybe_webhook(state, &bot, json!({ "poll": tg_poll_json(poll) }));
    }
}

/// Emits `poll_answer` update to a non-anonymous poll creator bot when a user votes.
pub fn record_poll_answer_for_bot(
    state: &Arc<AppState>,
    poll_creator_uid: UserId,
    poll_id: i64,
    voter_uid: UserId,
    option_ids: &[u8],
) {
    if poll_creator_uid.0 == BOTFATHER_USER_ID
        || poll_creator_uid.0 == CREATOR_STUDIO_BOT_USER_ID as u64
    {
        return;
    }
    let Ok(Some(bot)) = state.db.get_bot_by_user_id(poll_creator_uid.0 as i64) else {
        return;
    };
    let Ok(Some(voter)) = state.db.get_user(voter_uid) else {
        return;
    };
    enqueue_update_and_maybe_webhook(
        state,
        &bot,
        json!({
            "poll_answer": {
                "poll_id": poll_id.to_string(),
                "user": tg_user_json(&voter),
                "option_ids": option_ids,
            }
        }),
    );
}

/// Enqueues a `message.write_access_allowed` Bot API update when a user grants DM write permission.
pub fn enqueue_write_access_allowed_update(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    user_id: UserId,
    msg_id: Option<MsgId>,
    web_app_name: Option<&str>,
    from_attachment_menu: bool,
    from_request: bool,
) {
    let Some(sender) = state.db.get_user(user_id).ok().flatten() else {
        return;
    };
    let mut waa = Map::new();
    waa.insert("from_request".to_string(), json!(from_request));
    waa.insert(
        "from_attachment_menu".to_string(),
        json!(from_attachment_menu),
    );
    if let Some(name) = web_app_name.filter(|s| !s.trim().is_empty()) {
        waa.insert("web_app_name".to_string(), json!(name.trim()));
    }
    let update = json!({
        "message": {
            "message_id": msg_id.map(|m| m.0).unwrap_or(0),
            "from": tg_user_json(&sender),
            "chat": tg_private_chat_json(&sender),
            "date": chrono::Utc::now().timestamp(),
            "write_access_allowed": Value::Object(waa),
        }
    });
    enqueue_update_and_maybe_webhook(state, bot, update);
}

/// Enqueues a `message.web_app_data` Bot API update when a Mini App invokes `Telegram.WebApp.sendData`.
pub fn enqueue_web_app_data_update(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    app: &MiniAppRecord,
    user_id: UserId,
    msg_id: MsgId,
    data: &str,
) {
    let Some(sender) = state.db.get_user(user_id).ok().flatten() else {
        return;
    };
    let update = json!({
        "message": {
            "message_id": msg_id.0,
            "from": tg_user_json(&sender),
            "chat": tg_private_chat_json(&sender),
            "date": chrono::Utc::now().timestamp(),
            "web_app_data": { "data": data, "button_text": app.title, }
        }
    });
    enqueue_update_and_maybe_webhook(state, bot, update);
}

// ============================================================================
// Request Parameter & Keyboard Parsers
// ============================================================================

pub(crate) struct UploadedBotFile {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

pub(crate) struct ParsedBotApiParams {
    pub params: Map<String, Value>,
    /// Uncoerced raw string values for parameters originating from URL query-string
    /// or `application/x-www-form-urlencoded` body. Keys parsed from a JSON body are
    /// intentionally absent here so handlers can distinguish raw form/query strings
    /// from typed JSON values.
    pub raw_strings: HashMap<String, String>,
    pub files: HashMap<String, UploadedBotFile>,
    /// Populated when a non-empty JSON request body fails to parse as a JSON object.
    pub json_parse_error: Option<String>,
}

impl ParsedBotApiParams {
    fn strict_optional_str(&self, key: &str) -> Result<Option<&str>, String> {
        if let Some(raw) = self.raw_strings.get(key) {
            return Ok(Some(raw.as_str()));
        }
        match self.params.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(format!("Bad Request: {key} must be a string")),
        }
    }

    fn strict_optional_bool(&self, key: &str) -> Result<Option<bool>, ()> {
        if let Some(raw) = self.raw_strings.get(key) {
            return match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Ok(Some(true)),
                "false" | "0" => Ok(Some(false)),
                _ => Err(()),
            };
        }
        match self.params.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(Value::Number(n)) => match n.as_i64() {
                Some(1) => Ok(Some(true)),
                Some(0) => Ok(Some(false)),
                _ => Err(()),
            },
            Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Ok(Some(true)),
                "false" | "0" => Ok(Some(false)),
                _ => Err(()),
            },
            Some(_) => Err(()),
        }
    }
}

fn parse_bot_api_params(
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    body: &[u8],
) -> ParsedBotApiParams {
    let mut params = Map::new();
    let mut raw_strings = HashMap::new();
    let mut files = HashMap::new();
    let mut json_parse_error = None;
    let content_type_raw = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let content_type = content_type_raw.to_ascii_lowercase();

    if content_type.starts_with("multipart/form-data") && !body.is_empty() {
        let (mp_params, mp_raw, mp_files) =
            super::telegram_bot_api_media::parse_multipart_form_data(body, content_type_raw);
        params = mp_params;
        raw_strings = mp_raw;
        files = mp_files;
    } else if !body.is_empty() && !body.iter().all(u8::is_ascii_whitespace) {
        let trimmed = std::str::from_utf8(body).map(str::trim).unwrap_or("");
        let is_form = content_type.contains("application/x-www-form-urlencoded");
        let looks_json = !is_form
            && (content_type.contains("application/json")
                || trimmed.starts_with('{')
                || trimmed.starts_with('['));
        if looks_json {
            match serde_json::from_slice::<Value>(body) {
                Ok(Value::Object(obj)) => {
                    for (k, v) in obj {
                        params.insert(k, v);
                    }
                }
                _ => {
                    json_parse_error = Some("Bad Request: invalid JSON body".to_string());
                }
            }
        } else if !trimmed.is_empty() {
            for pair in trimmed.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (rk, rv) = pair.split_once('=').unwrap_or((pair, ""));
                let k = percent_decode_component(&rk.replace('+', " "));
                let v_str = percent_decode_component(&rv.replace('+', " "));
                if !k.is_empty() {
                    params.insert(k.clone(), parse_scalar_or_json(&v_str));
                    raw_strings.insert(k, v_str);
                }
            }
        }
    }

    for (k, v) in query {
        if !params.contains_key(k) {
            params.insert(k.clone(), parse_scalar_or_json(v));
            raw_strings.insert(k.clone(), v.clone());
        }
    }

    ParsedBotApiParams {
        params,
        raw_strings,
        files,
        json_parse_error,
    }
}

pub(crate) fn parse_scalar_or_json(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed == "true" {
        return Value::Bool(true);
    }
    if trimmed == "false" {
        return Value::Bool(false);
    }
    if trimmed == "null" {
        return Value::Null;
    }
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            return parsed;
        }
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Value::Number(n.into());
    }
    Value::String(raw.to_string())
}

pub(crate) fn param_str<'a>(params: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    params.get(key).and_then(|v| v.as_str())
}

pub(crate) fn param_id_string(params: &Map<String, Value>, key: &str) -> Option<String> {
    match params.get(key)? {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn param_i64(params: &Map<String, Value>, key: &str) -> Option<i64> {
    let v = params.get(key)?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<i64>().ok();
    }
    None
}

pub(crate) fn param_f64(params: &Map<String, Value>, key: &str) -> Option<f64> {
    let v = params.get(key)?;
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<f64>().ok();
    }
    None
}

pub(crate) fn param_bool(params: &Map<String, Value>, key: &str) -> Option<bool> {
    let v = params.get(key)?;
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
    None
}

fn parse_inline_keyboard_markup(val: Option<&Value>) -> Vec<Vec<InlineKeyboardButton>> {
    let Some(markup) = val else {
        return Vec::new();
    };
    let parsed_val: Value;
    let obj = if let Some(s) = markup.as_str() {
        match serde_json::from_str::<Value>(s) {
            Ok(v) => {
                parsed_val = v;
                &parsed_val
            }
            Err(_) => return Vec::new(),
        }
    } else {
        markup
    };
    let Some(rows) = obj.get("inline_keyboard").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| row.as_array())
        .map(|row| {
            row.iter()
                .filter_map(|btn| {
                    let text = btn.get("text").and_then(|v| v.as_str())?.trim().to_string();
                    if text.is_empty() {
                        return None;
                    }
                    let url = btn
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let web_app_url = btn
                        .get("web_app")
                        .and_then(|w| w.get("url"))
                        .and_then(|v| v.as_str())
                        .or_else(|| btn.get("web_app_url").and_then(|v| v.as_str()))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let callback_data = btn
                        .get("callback_data")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .or_else(|| {
                            btn.get("switch_inline_query")
                                .and_then(|v| v.as_str())
                                .map(|q| format!("switch_inline:{}", q))
                        });
                    let switch_inline_query = btn
                        .get("switch_inline_query")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let switch_inline_query_current_chat = btn
                        .get("switch_inline_query_current_chat")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let copy_text = btn
                        .get("copy_text")
                        .and_then(|v| {
                            v.as_str()
                                .or_else(|| v.get("text").and_then(|t| t.as_str()))
                        })
                        .map(String::from);
                    let login_url = btn
                        .get("login_url")
                        .and_then(|v| serde_json::from_value(v.clone()).ok());
                    let pay = btn.get("pay").and_then(|v| v.as_bool()).unwrap_or(false);
                    let web_app = web_app_url
                        .as_ref()
                        .map(|u| gpui_telegram_proto::message::WebAppInfo { url: u.clone() });
                    Some(InlineKeyboardButton {
                        text,
                        callback_data,
                        url,
                        web_app_url,
                        web_app,
                        switch_inline_query,
                        switch_inline_query_current_chat,
                        copy_text,
                        login_url,
                        pay,
                    })
                })
                .collect::<Vec<_>>()
        })
        .filter(|r| !r.is_empty())
        .collect()
}

pub(crate) fn parse_reply_markup(
    val: Option<&Value>,
) -> (Vec<Vec<InlineKeyboardButton>>, Option<ReplyMarkup>) {
    let Some(markup) = val.filter(|v| !v.is_null()) else {
        return (Vec::new(), None);
    };
    let parsed_val: Value;
    let obj = if let Some(s) = markup.as_str() {
        match serde_json::from_str::<Value>(s) {
            Ok(v) => {
                parsed_val = v;
                &parsed_val
            }
            Err(_) => return (Vec::new(), None),
        }
    } else {
        markup
    };

    if obj.get("inline_keyboard").is_some() {
        let rows = parse_inline_keyboard_markup(Some(obj));
        if !rows.is_empty() {
            return (
                rows.clone(),
                Some(ReplyMarkup::InlineKeyboard(InlineKeyboardMarkup {
                    inline_keyboard: rows,
                })),
            );
        }
        return (Vec::new(), None);
    }

    if let Some(kb_rows) = obj.get("keyboard").and_then(|v| v.as_array()) {
        let keyboard: Vec<Vec<KeyboardButton>> = kb_rows
            .iter()
            .filter_map(|row| row.as_array())
            .map(|row| {
                row.iter()
                    .filter_map(|btn| {
                        if let Some(s) = btn.as_str() {
                            let t = s.trim();
                            return (!t.is_empty()).then(|| KeyboardButton {
                                text: t.to_string(),
                                ..Default::default()
                            });
                        }
                        let text = btn.get("text").and_then(|v| v.as_str())?.trim().to_string();
                        if text.is_empty() {
                            return None;
                        }
                        let request_contact = btn
                            .get("request_contact")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let request_location = btn
                            .get("request_location")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let request_poll = btn.get("request_poll").and_then(|v| {
                            serde_json::from_value::<KeyboardButtonPollType>(v.clone()).ok()
                        });
                        let request_peer = btn
                            .get("request_peer")
                            .or_else(|| btn.get("request_users"))
                            .or_else(|| btn.get("request_chat"))
                            .and_then(|v| {
                                serde_json::from_value::<KeyboardButtonRequestPeer>(v.clone())
                                    .ok()
                                    .or_else(|| {
                                        Some(KeyboardButtonRequestPeer {
                                            request_id: v
                                                .get("request_id")
                                                .and_then(|x| x.as_i64())
                                                .unwrap_or(1)
                                                as i32,
                                            peer_type: if btn.get("request_chat").is_some() {
                                                "chat".into()
                                            } else {
                                                "user".into()
                                            },
                                            user_is_bot: v
                                                .get("user_is_bot")
                                                .and_then(|x| x.as_bool()),
                                            max_quantity: v
                                                .get("max_quantity")
                                                .and_then(|x| x.as_u64())
                                                .map(|x| x as u32),
                                        })
                                    })
                            });
                        let web_app = btn
                            .get("web_app")
                            .and_then(|w| w.get("url"))
                            .and_then(|u| u.as_str())
                            .map(|u| WebAppInfo {
                                url: u.trim().to_string(),
                            });
                        Some(KeyboardButton {
                            text,
                            request_contact,
                            request_location,
                            request_poll,
                            request_peer,
                            web_app,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|r| !r.is_empty())
            .collect();
        if !keyboard.is_empty() {
            let rm = ReplyMarkup::ReplyKeyboard(ReplyKeyboardMarkup {
                keyboard,
                resize: obj
                    .get("resize_keyboard")
                    .or_else(|| obj.get("resize"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                one_time: obj
                    .get("one_time_keyboard")
                    .or_else(|| obj.get("one_time"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                persistent: obj
                    .get("is_persistent")
                    .or_else(|| obj.get("persistent"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                selective: obj
                    .get("selective")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                input_field_placeholder: obj
                    .get("input_field_placeholder")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            });
            return (Vec::new(), Some(rm));
        }
    }

    if obj.get("remove_keyboard").and_then(|v| v.as_bool()) == Some(true) {
        return (
            Vec::new(),
            Some(ReplyMarkup::ReplyKeyboardRemove(ReplyKeyboardRemove {
                remove_keyboard: true,
                selective: obj
                    .get("selective")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })),
        );
    }

    if obj.get("force_reply").and_then(|v| v.as_bool()) == Some(true) {
        return (
            Vec::new(),
            Some(ReplyMarkup::ForceReply(ForceReply {
                force_reply: true,
                input_field_placeholder: obj
                    .get("input_field_placeholder")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                selective: obj
                    .get("selective")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })),
        );
    }

    // Fallback: tagged proto ReplyMarkup JSON directly
    if let Ok(rm) = serde_json::from_value::<ReplyMarkup>(obj.clone()) {
        let kb = match &rm {
            ReplyMarkup::InlineKeyboard(ikb) => ikb.inline_keyboard.clone(),
            _ => Vec::new(),
        };
        return (kb, Some(rm));
    }

    (Vec::new(), None)
}

// ============================================================================
// Chat Target Resolution for Bot API (`user_id`, `@username`, or `chat_id`)
// ============================================================================

pub(crate) enum BotTargetChat {
    PrivateUser {
        user: UserRecord,
        existing_chat: Option<ChatRecord>,
    },
    GroupChat {
        chat: ChatRecord,
    },
}

pub(crate) fn resolve_bot_target_chat(
    state: &AppState,
    bot: &BotRegistryRecord,
    chat_id_val: Option<&Value>,
) -> std::result::Result<BotTargetChat, Response> {
    let Some(raw) = chat_id_val else {
        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: chat_id is empty",
        ));
    };

    let numeric_id = raw
        .as_i64()
        .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<i64>().ok()));

    if let Some(id) = numeric_id {
        if id <= 0 {
            return Err(bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: chat not found",
            ));
        }
        // 1. User ID (Telegram Bot API passes human user_id as private chat_id)
        if let Ok(Some(user)) = state.db.get_user(UserId(id as u64)) {
            if user.is_bot {
                return Err(bot_err(
                    StatusCode::FORBIDDEN,
                    403,
                    "Forbidden: bots can't send messages to bots",
                ));
            }
            let existing_cid = state
                .db
                .find_companion_chat_id_for_user(bot.bot_user_id, user.user_id.0 as i64)
                .ok()
                .flatten();
            let existing_chat = existing_cid.and_then(|cid| state.db.get_chat(cid).ok().flatten());
            return Ok(BotTargetChat::PrivateUser {
                user,
                existing_chat,
            });
        }

        // 2. Internal ChatId (companion DM or group/supergroup/channel)
        if let Ok(Some(chat)) = state.db.get_chat(ChatId(id)) {
            if matches!(chat.chat_type, 0 | 4) {
                let members = state.db.get_chat_members(chat.chat_id).unwrap_or_default();
                let bot_uid = UserId(bot.bot_user_id as u64);
                if !members.contains(&bot_uid) {
                    return Err(bot_err(
                        StatusCode::BAD_REQUEST,
                        400,
                        "Bad Request: chat not found",
                    ));
                }
                let peer_user = members
                    .into_iter()
                    .find(|uid| *uid != bot_uid)
                    .and_then(|uid| state.db.get_user(uid).ok().flatten())
                    .filter(|u| !u.is_bot);
                if let Some(user) = peer_user {
                    return Ok(BotTargetChat::PrivateUser {
                        user,
                        existing_chat: Some(chat),
                    });
                }
            } else {
                let is_member = state
                    .db
                    .is_user_in_chat(chat.chat_id, UserId(bot.bot_user_id as u64))
                    .unwrap_or(false);
                if !is_member {
                    return Err(bot_err(
                        StatusCode::FORBIDDEN,
                        403,
                        "Forbidden: bot is not a member of the chat",
                    ));
                }
                return Ok(BotTargetChat::GroupChat { chat });
            }
        }

        return Err(bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: chat not found",
        ));
    }

    if let Some(username_raw) = raw.as_str() {
        let clean = username_raw.trim().trim_start_matches('@');
        if !clean.is_empty() {
            if let Ok(Some(user)) = state.db.get_user_by_username(clean) {
                if user.is_bot {
                    return Err(bot_err(
                        StatusCode::FORBIDDEN,
                        403,
                        "Forbidden: bots can't send messages to bots",
                    ));
                }
                let existing_cid = state
                    .db
                    .find_companion_chat_id_for_user(bot.bot_user_id, user.user_id.0 as i64)
                    .ok()
                    .flatten();
                let existing_chat =
                    existing_cid.and_then(|cid| state.db.get_chat(cid).ok().flatten());
                return Ok(BotTargetChat::PrivateUser {
                    user,
                    existing_chat,
                });
            }
            if let Ok(Some(chat)) = state.db.get_chat_by_username(clean) {
                let is_member = state
                    .db
                    .is_user_in_chat(chat.chat_id, UserId(bot.bot_user_id as u64))
                    .unwrap_or(false);
                if !is_member {
                    return Err(bot_err(
                        StatusCode::FORBIDDEN,
                        403,
                        "Forbidden: bot is not a member of the chat",
                    ));
                }
                return Ok(BotTargetChat::GroupChat { chat });
            }
        }
    }

    Err(bot_err(
        StatusCode::BAD_REQUEST,
        400,
        "Bad Request: chat not found",
    ))
}

pub(crate) fn resolve_sendable_bot_target(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    chat_id_val: Option<&Value>,
    enforce_anti_loop: bool,
) -> std::result::Result<(ChatId, Value), Response> {
    let target = resolve_bot_target_chat(state, bot, chat_id_val)?;
    match target {
        BotTargetChat::PrivateUser {
            user,
            existing_chat,
        } => {
            let blocked = state
                .db
                .is_user_blocked(user.user_id, UserId(bot.bot_user_id as u64))
                .unwrap_or(false);
            if blocked {
                return Err(bot_err(
                    StatusCode::FORBIDDEN,
                    403,
                    "Forbidden: bot was blocked by the user",
                ));
            }
            let perm = state
                .db
                .get_user_bot_permission(user.user_id.0 as i64, bot.bot_user_id)
                .ok();
            let allowed = perm
                .as_ref()
                .is_some_and(|p| p.allows_write_to_pm || p.has_started_chat);
            if !allowed {
                return Err(bot_err(
                    StatusCode::FORBIDDEN,
                    403,
                    "Forbidden: bot can't initiate conversation with a user",
                ));
            }
            let cid = match existing_chat {
                Some(c) => c.chat_id,
                None => state
                    .db
                    .ensure_companion_bot_chat_record(user.user_id, UserId(bot.bot_user_id as u64))
                    .map(|(cid, _)| cid)
                    .map_err(|e| bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()))?,
            };
            state.gateway_hub.subscribe_chat(cid.0, user.user_id);
            state
                .gateway_hub
                .subscribe_chat(cid.0, UserId(bot.bot_user_id as u64));
            Ok((cid, tg_private_chat_json(&user)))
        }
        BotTargetChat::GroupChat { chat } => {
            if enforce_anti_loop {
                let bot_uid = UserId(bot.bot_user_id as u64);
                let member_opt = state
                    .db
                    .get_chat_member(chat.chat_id, bot_uid)
                    .ok()
                    .flatten();
                let is_creator = chat.creator_id == bot_uid;
                let is_admin = is_creator
                    || member_opt
                        .as_ref()
                        .is_some_and(|m| crate::db::ServerDatabase::is_admin_member_role(&m.role));
                if let Err(msg) = crate::messaging::permissions::check_channel_post_allowed(
                    &chat,
                    bot_uid,
                    member_opt.as_ref(),
                    is_admin,
                ) {
                    return Err(bot_err(
                        StatusCode::FORBIDDEN,
                        403,
                        &format!("Forbidden: {msg}"),
                    ));
                }
                let now_ms = chrono::Utc::now().timestamp_millis();
                let restrictions = crate::messaging::permissions::effective_member_restrictions(
                    &state.db,
                    &chat,
                    member_opt.as_ref(),
                    is_admin,
                    now_ms,
                );
                if (restrictions
                    & (crate::messaging::permissions::RESTRICT_VIEW_MESSAGES
                        | crate::messaging::permissions::RESTRICT_SEND_MESSAGES))
                    != 0
                {
                    return Err(bot_err(
                        StatusCode::FORBIDDEN,
                        403,
                        "Forbidden: bot is restricted from sending messages in this chat",
                    ));
                }
            }
            if enforce_anti_loop && matches!(chat.chat_type, 1 | 2) {
                let members = state.db.get_chat_members(chat.chat_id).unwrap_or_default();
                let has_other_bot = members.iter().any(|uid| {
                    uid.0 as i64 != bot.bot_user_id
                        && state
                            .db
                            .get_user(*uid)
                            .ok()
                            .flatten()
                            .is_some_and(|u| u.is_bot)
                });
                if has_other_bot {
                    if let Err(_hops) = state
                        .bot_event_hub
                        .record_bot_group_hop(chat.chat_id, DEFAULT_BOT_LOOP_MAX_HOPS)
                    {
                        return Err(bot_err(
                            StatusCode::TOO_MANY_REQUESTS,
                            429,
                            &format!(
                                "Too Many Requests: anti-bot-loop max_hops ({DEFAULT_BOT_LOOP_MAX_HOPS}) exceeded"
                            ),
                        ));
                    }
                }
            }
            Ok((chat.chat_id, tg_group_chat_json(&chat)))
        }
    }
}

pub(crate) fn enforce_bot_group_send_acl(
    state: &AppState,
    bot: &BotRegistryRecord,
    chat_id: ChatId,
    content: &MessageContent,
    topic_id: Option<TopicId>,
) -> std::result::Result<(), Response> {
    let Ok(Some(chat)) = state.db.get_chat(chat_id) else {
        return Ok(());
    };
    if !matches!(chat.chat_type, 1 | 2 | 3) {
        return Ok(());
    }
    let bot_uid = UserId(bot.bot_user_id as u64);
    let member_opt = state.db.get_chat_member(chat_id, bot_uid).ok().flatten();
    let is_creator = chat.creator_id == bot_uid;
    let is_admin = is_creator
        || member_opt
            .as_ref()
            .is_some_and(|m| crate::db::ServerDatabase::is_admin_member_role(&m.role));
    if let Err(msg) = crate::messaging::permissions::check_channel_post_allowed(
        &chat,
        bot_uid,
        member_opt.as_ref(),
        is_admin,
    ) {
        return Err(bot_err(
            StatusCode::FORBIDDEN,
            403,
            &format!("Forbidden: {msg}"),
        ));
    }
    if let Err(msg) = crate::messaging::permissions::check_forum_topic_post_allowed(
        &state.db, chat_id, topic_id, is_admin,
    ) {
        return Err(bot_err(
            StatusCode::FORBIDDEN,
            403,
            &format!("Forbidden: {msg}"),
        ));
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let restrictions = crate::messaging::permissions::effective_member_restrictions(
        &state.db,
        &chat,
        member_opt.as_ref(),
        is_admin,
        now_ms,
    );
    if let Err(msg) =
        crate::messaging::permissions::check_content_restrictions(restrictions, content)
    {
        return Err(bot_err(
            StatusCode::FORBIDDEN,
            403,
            &format!("Forbidden: {msg}"),
        ));
    }
    Ok(())
}

// ============================================================================
// HTTP Dispatchers
// ============================================================================

/// Handler for `/{bot_token_seg}/{method}` where `bot_token_seg` must start with `bot`.
pub async fn telegram_bot_api_dispatch(
    State(state): State<Arc<AppState>>,
    Path((bot_token_seg, method)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(path_token) = bot_token_seg.strip_prefix("bot") else {
        return bot_err(StatusCode::NOT_FOUND, 404, "Not Found");
    };
    let token = extract_bot_auth_header(&headers).unwrap_or(path_token);
    dispatch_bot_api_call(&state, token, &method, &query, &headers, &body).await
}

/// Alternate split handler for `/bot/{token}/{method}`.
pub async fn telegram_bot_api_dispatch_split(
    State(state): State<Arc<AppState>>,
    Path((token, method)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let effective = extract_bot_auth_header(&headers).unwrap_or(token.as_str());
    dispatch_bot_api_call(&state, effective, &method, &query, &headers, &body).await
}

/// Header-authenticated handler for `/bot/{method}` using `Authorization: Bot <token>`.
pub async fn telegram_bot_api_dispatch_header(
    State(state): State<Arc<AppState>>,
    Path(method): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(token) = extract_bot_auth_header(&headers) else {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    };
    dispatch_bot_api_call(&state, token, &method, &query, &headers, &body).await
}

async fn dispatch_bot_api_call(
    state: &Arc<AppState>,
    raw_token: &str,
    method: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let token = raw_token.trim();
    if token.is_empty() {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    }
    let Some(bot) = state.db.get_bot_by_token(token).ok().flatten() else {
        return bot_err(StatusCode::UNAUTHORIZED, 401, "Unauthorized");
    };

    let parsed = parse_bot_api_params(query, headers, body);
    if let Some(err_msg) = parsed.json_parse_error {
        return bot_err(StatusCode::BAD_REQUEST, 400, &err_msg);
    }
    let params = &parsed.params;
    let method_lc = method.trim().to_ascii_lowercase();

    match method_lc.as_str() {
        "getme" => handle_get_me(&bot),
        "getupdates" => handle_get_updates(state, &bot, params).await,
        "setwebhook" => handle_set_webhook(state, &bot, params).await,
        "deletewebhook" => handle_delete_webhook(state, &bot, params),
        "getwebhookinfo" => handle_get_webhook_info(state, &bot),
        "sendmessage" => handle_send_message(state, &bot, params),
        "editmessagetext" => handle_edit_message_text(state, &bot, params),
        "deletemessage" => handle_delete_message(state, &bot, params),
        "pinchatmessage" => handle_pin_chat_message(state, &bot, params),
        "unpinchatmessage" => handle_unpin_chat_message(state, &bot, params),
        "unpinallchatmessages" => handle_unpin_all_chat_messages(state, &bot, params),
        "answercallbackquery" => handle_answer_callback_query(state, &bot, params),
        "answerinlinequery" => handle_answer_inline_query(state, &bot, &parsed),
        "answerwebappquery" => handle_answer_web_app_query(state, &bot, params),
        "recommendcontent" => handle_recommend_content(state, &parsed),
        "setmycommands" => handle_set_my_commands(state, &bot, params),
        "getmycommands" => handle_get_my_commands(&bot),
        "deletemycommands" => handle_delete_my_commands(state, &bot),
        "setchatmenubutton" => handle_set_chat_menu_button(state, &bot, params),
        "getchatmenubutton" => handle_get_chat_menu_button(&bot),
        "setmydescription" => handle_set_my_description(state, &bot, params),
        "getmydescription" => handle_get_my_description(state, &bot, params),
        "setmyshortdescription" => handle_set_my_short_description(state, &bot, params),
        "getmyshortdescription" => handle_get_my_short_description(state, &bot, params),
        "setmyname" => handle_set_my_name(state, &bot, params),
        "getmyname" => handle_get_my_name(state, &bot, params),
        "setmyprivacypolicy" => handle_set_my_privacy_policy(state, &bot, params),
        "getmyprivacypolicy" => handle_get_my_privacy_policy(&bot),
        "publishminiapp" => handle_publish_mini_app(state, &bot, params),
        // Media, Files & Rich Content Methods
        "getfile" => super::telegram_bot_api_media::handle_get_file(state, &bot, params),
        "sendphoto" => super::telegram_bot_api_media::handle_send_photo(state, &bot, &parsed).await,
        "sendvideo" => super::telegram_bot_api_media::handle_send_video(state, &bot, &parsed).await,
        "senddocument" => {
            super::telegram_bot_api_media::handle_send_document(state, &bot, &parsed).await
        }
        "sendaudio" => super::telegram_bot_api_media::handle_send_audio(state, &bot, &parsed).await,
        "sendvoice" => super::telegram_bot_api_media::handle_send_voice(state, &bot, &parsed).await,
        "sendvideonote" => {
            super::telegram_bot_api_media::handle_send_video_note(state, &bot, &parsed).await
        }
        "sendsticker" => {
            super::telegram_bot_api_media::handle_send_sticker(state, &bot, &parsed).await
        }
        "sendanimation" => {
            super::telegram_bot_api_media::handle_send_animation(state, &bot, &parsed).await
        }
        "sendmediagroup" => {
            super::telegram_bot_api_media::handle_send_media_group(state, &bot, &parsed).await
        }
        "sendlocation" => super::telegram_bot_api_media::handle_send_location(state, &bot, params),
        "sendvenue" => super::telegram_bot_api_media::handle_send_venue(state, &bot, params),
        "sendcontact" => super::telegram_bot_api_media::handle_send_contact(state, &bot, params),
        "sendpoll" => super::telegram_bot_api_media::handle_send_poll(state, &bot, params),
        "stoppoll" => super::telegram_bot_api_media::handle_stop_poll(state, &bot, params),
        "senddice" => super::telegram_bot_api_media::handle_send_dice(state, &bot, params),
        "sendchecklist" => {
            super::telegram_bot_api_media::handle_send_checklist(state, &bot, params)
        }
        "sendchataction" => {
            super::telegram_bot_api_media::handle_send_chat_action(state, &bot, params)
        }
        "sendmessagedraft" => {
            super::telegram_bot_api_media::handle_send_message_draft(state, &bot, params)
        }
        "forwardmessage" => {
            super::telegram_bot_api_media::handle_forward_message(state, &bot, params)
        }
        "copymessage" => super::telegram_bot_api_media::handle_copy_message(state, &bot, params),
        "editmessagecaption" => {
            super::telegram_bot_api_media::handle_edit_message_caption(state, &bot, params)
        }
        "editmessagemedia" => {
            super::telegram_bot_api_media::handle_edit_message_media(state, &bot, &parsed).await
        }
        "editmessagereplymarkup" => {
            super::telegram_bot_api_media::handle_edit_message_reply_markup(state, &bot, params)
        }
        "setmessagereaction" => {
            super::telegram_bot_api_media::handle_set_message_reaction(state, &bot, params)
        }
        // Chat, Moderation, Invites, Join Requests & Forum Topics
        "getchat" => super::telegram_bot_api_admin::handle_get_chat(state, &bot, params),
        "getchatmember" => {
            super::telegram_bot_api_admin::handle_get_chat_member(state, &bot, params)
        }
        "getchatmembercount" | "getchatmemberscount" => {
            super::telegram_bot_api_admin::handle_get_chat_member_count(state, &bot, params)
        }
        "getchatadministrators" => {
            super::telegram_bot_api_admin::handle_get_chat_administrators(state, &bot, params)
        }
        "banchatmember" => {
            super::telegram_bot_api_admin::handle_ban_chat_member(state, &bot, params)
        }
        "unbanchatmember" => {
            super::telegram_bot_api_admin::handle_unban_chat_member(state, &bot, params)
        }
        "restrictchatmember" => {
            super::telegram_bot_api_admin::handle_restrict_chat_member(state, &bot, params)
        }
        "promotechatmember" => {
            super::telegram_bot_api_admin::handle_promote_chat_member(state, &bot, params)
        }
        "setchatadministratorcustomtitle" => {
            super::telegram_bot_api_admin::handle_set_chat_administrator_custom_title(
                state, &bot, params,
            )
        }
        "setchatpermissions" => {
            super::telegram_bot_api_admin::handle_set_chat_permissions(state, &bot, params)
        }
        "leavechat" => super::telegram_bot_api_admin::handle_leave_chat(state, &bot, params),
        "exportchatinvitelink" => {
            super::telegram_bot_api_admin::handle_export_chat_invite_link(state, &bot, params)
        }
        "createchatinvitelink" => {
            super::telegram_bot_api_admin::handle_create_chat_invite_link(state, &bot, params)
        }
        "revokechatinvitelink" => {
            super::telegram_bot_api_admin::handle_revoke_chat_invite_link(state, &bot, params)
        }
        "approvechatjoinrequest" => {
            super::telegram_bot_api_admin::handle_approve_chat_join_request(state, &bot, params)
        }
        "declinechatjoinrequest" => {
            super::telegram_bot_api_admin::handle_decline_chat_join_request(state, &bot, params)
        }
        "createforumtopic" => {
            super::telegram_bot_api_admin::handle_create_forum_topic(state, &bot, params)
        }
        "editforumtopic" => {
            super::telegram_bot_api_admin::handle_edit_forum_topic(state, &bot, params)
        }
        "closeforumtopic" => {
            super::telegram_bot_api_admin::handle_set_forum_topic_closed(state, &bot, params, true)
        }
        "reopenforumtopic" => {
            super::telegram_bot_api_admin::handle_set_forum_topic_closed(state, &bot, params, false)
        }
        "deleteforumtopic" => {
            super::telegram_bot_api_admin::handle_delete_forum_topic(state, &bot, params)
        }
        m if m.starts_with("community.") => {
            crate::routes::community::bot_api::dispatch_community_bot_api(
                state, &bot, m, method, params,
            )
            .await
        }
        _ => bot_err(
            StatusCode::NOT_FOUND,
            404,
            &format!("Not Found: unknown method '{}'", method),
        ),
    }
}

// ============================================================================
// Method Implementations
// ============================================================================

fn handle_get_me(bot: &BotRegistryRecord) -> Response {
    bot_ok(tg_bot_user_json(bot))
}

fn parse_allowed_updates_param(val: Option<&Value>) -> Option<HashSet<String>> {
    let v = val?;
    let arr: Vec<String> = match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) => serde_json::from_str::<Vec<String>>(s)
            .ok()
            .unwrap_or_default()
            .into_iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        _ => Vec::new(),
    };
    if arr.is_empty() {
        None
    } else {
        Some(arr.into_iter().collect())
    }
}

async fn handle_get_updates(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    if !bot.webhook_url.trim().is_empty() {
        return bot_err(
            StatusCode::CONFLICT,
            409,
            "Conflict: can't use getUpdates method while webhook is active; use deleteWebhook to delete the webhook first",
        );
    }

    let offset = param_i64(params, "offset");
    let limit = param_i64(params, "limit").unwrap_or(100).clamp(1, 100) as usize;
    let timeout_secs = param_i64(params, "timeout").unwrap_or(0).clamp(0, 50) as u64;
    let allowed_updates = parse_allowed_updates_param(params.get("allowed_updates"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    let channel = state.bot_event_hub.channel_for(bot.bot_user_id);
    let mut shutdown_rx = state.gateway_hub.subscribe_shutdown();

    loop {
        // Pin and enable Notify BEFORE reading SQLite so concurrent enqueues cannot race.
        let notified = channel.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let records = match state.db.get_bot_api_updates_filtered(
            bot.bot_user_id,
            offset,
            limit,
            allowed_updates.as_ref(),
        ) {
            Ok(r) => r,
            Err(e) => return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
        };

        if !records.is_empty() || timeout_secs == 0 || tokio::time::Instant::now() >= deadline {
            let updates: Vec<Value> = records
                .into_iter()
                .map(|r| {
                    let mut map = match serde_json::from_str::<Value>(&r.payload_json) {
                        Ok(Value::Object(m)) => m,
                        _ => Map::new(),
                    };
                    map.insert("update_id".to_string(), json!(r.update_id));
                    Value::Object(map)
                })
                .collect();
            return bot_ok(Value::Array(updates));
        }

        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => { return bot_ok(Value::Array(Vec::new())); }
            _ = shutdown_rx.changed() => { return bot_ok(Value::Array(Vec::new())); }
        }

        if let Ok(Some(fresh)) = state.db.get_bot_by_user_id(bot.bot_user_id) {
            if !fresh.webhook_url.trim().is_empty() {
                return bot_err(
                    StatusCode::CONFLICT,
                    409,
                    "Conflict: can't use getUpdates method while webhook is active; use deleteWebhook to delete the webhook first",
                );
            }
        }
    }
}

async fn handle_set_webhook(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let url = param_str(params, "url").unwrap_or("").trim();
    if !url.is_empty() {
        if let Err(msg) =
            crate::security::ssrf::validate_outbound_url(url, state.config.ssrf_allow_private_nets)
                .await
        {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: bad webhook: {msg}"),
            );
        }
    }
    let secret = param_str(params, "secret_token").unwrap_or("");
    let max_connections = param_i64(params, "max_connections")
        .unwrap_or(40)
        .clamp(1, 100);
    let allowed_updates_json = match parse_allowed_updates_param(params.get("allowed_updates")) {
        Some(set) => {
            let mut v: Vec<String> = set.into_iter().collect();
            v.sort();
            serde_json::to_string(&v).unwrap_or_else(|_| "[]".into())
        }
        None => "[]".to_string(),
    };
    if param_bool(params, "drop_pending_updates").unwrap_or(false) {
        let _ = state.db.clear_bot_api_updates(bot.bot_user_id);
    }
    match state.db.update_bot_webhook_full(
        bot.bot_user_id,
        url,
        secret,
        &allowed_updates_json,
        max_connections,
    ) {
        Ok(_) => {
            // Wake any blocking getUpdates callers so they promptly observe the 409 conflict.
            state
                .bot_event_hub
                .channel_for(bot.bot_user_id)
                .notify
                .notify_waiters();
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

fn handle_delete_webhook(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    if param_bool(params, "drop_pending_updates").unwrap_or(false) {
        let _ = state.db.clear_bot_api_updates(bot.bot_user_id);
    }
    match state
        .db
        .update_bot_webhook_full(bot.bot_user_id, "", "", "[]", 40)
    {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

fn handle_get_webhook_info(state: &AppState, bot: &BotRegistryRecord) -> Response {
    let pending = state.db.count_bot_api_updates(bot.bot_user_id).unwrap_or(0);
    let mut info = Map::new();
    info.insert("url".into(), json!(bot.webhook_url));
    info.insert("has_custom_certificate".into(), json!(false));
    info.insert("pending_update_count".into(), json!(pending));
    info.insert(
        "max_connections".into(),
        json!(bot.webhook_max_connections.clamp(1, 100)),
    );
    if let Ok(allowed) = serde_json::from_str::<Vec<String>>(&bot.webhook_allowed_updates_json) {
        if !allowed.is_empty() {
            info.insert("allowed_updates".into(), json!(allowed));
        }
    }
    if !bot.webhook_last_error_message.trim().is_empty() {
        info.insert("last_error_date".into(), json!(bot.webhook_last_error_date));
        info.insert(
            "last_error_message".into(),
            json!(bot.webhook_last_error_message),
        );
    }
    bot_ok(Value::Object(info))
}

fn handle_send_message(
    state: &Arc<AppState>,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let text_raw = param_str(params, "text").unwrap_or("").trim();
    if text_raw.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message text is empty",
        );
    }

    let (target_cid, response_chat_val) =
        match resolve_sendable_bot_target(state, bot, params.get("chat_id"), true) {
            Ok(t) => t,
            Err(resp) => return resp,
        };

    let reply_to_id = param_i64(params, "reply_to_message_id").or_else(|| {
        params
            .get("reply_parameters")
            .and_then(|rp| rp.get("message_id"))
            .and_then(|v| v.as_i64())
    });
    let topic_id = param_i64(params, "message_thread_id")
        .filter(|&t| t > 0)
        .map(TopicId);
    let (kb_rows, reply_markup) = parse_reply_markup(params.get("reply_markup"));
    let entities = parse_message_entities_from_params(params, text_raw);

    let content = MessageContent::text_with_entities(text_raw, entities.clone());
    if let Err(resp) = enforce_bot_group_send_acl(state, bot, target_cid, &content, topic_id) {
        return resp;
    }
    let mut msg = MessageItem::new(
        MsgId(0),
        target_cid,
        UserId(bot.bot_user_id as u64),
        PeerId::Chat(target_cid),
        content.clone(),
    );
    msg.flags.is_out = false;
    msg.flags.is_silent = param_bool(params, "disable_notification").unwrap_or(false);
    msg.topic_id = topic_id;
    if let Some(rid) = reply_to_id.filter(|&id| id > 0) {
        msg.reply_to = Some(ReplyHeader::new(MsgId(rid)));
    }
    if !kb_rows.is_empty() {
        msg.inline_keyboard = Some(kb_rows.clone());
    }
    msg.reply_markup = reply_markup.clone();

    let pts_update = match state.message_pipeline.process_incoming_message(msg) {
        Ok(u) => u,
        Err(e) => return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    };
    let (saved_id, date_secs) = match &pts_update.event {
        gpui_telegram_proto::sync::UpdateEvent::NewMessage(saved) => {
            (saved.id, saved.date.timestamp())
        }
        _ => (MsgId(0), chrono::Utc::now().timestamp()),
    };
    if saved_id.0 > 0 {
        if !kb_rows.is_empty() {
            if let Ok(kb_json) = serde_json::to_string(&kb_rows) {
                let _ = state
                    .db
                    .save_message_extras(target_cid, saved_id, Some(&kb_json), None);
            }
        }
        if let Some(ref rm) = reply_markup {
            if let Ok(rm_json) = serde_json::to_string(rm) {
                let _ =
                    state
                        .db
                        .save_message_reply_markup(target_cid, saved_id, Some(&rm_json), None);
            }
        }
    }
    state
        .bot_event_hub
        .clear_bot_drafts(bot.bot_user_id, target_cid);
    broadcast_chat_pts(state, target_cid, pts_update);

    let msg_json = build_tg_message_json_from_content(
        saved_id,
        tg_bot_user_json(bot),
        response_chat_val,
        date_secs,
        &content,
        reply_markup.as_ref(),
        if kb_rows.is_empty() {
            None
        } else {
            Some(&kb_rows)
        },
        topic_id.map(|t| t.0),
        None,
    );
    bot_ok(msg_json)
}

fn parse_message_entities_from_params(
    params: &Map<String, Value>,
    text: &str,
) -> Vec<MessageEntity> {
    parse_entities_for_key(params, "entities", text)
}

pub(crate) fn parse_entities_for_key(
    params: &Map<String, Value>,
    key: &str,
    text: &str,
) -> Vec<MessageEntity> {
    let Some(arr) = params.get(key).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            let raw_offset = v.get("offset").and_then(|o| o.as_i64())?;
            let raw_length = v.get("length").and_then(|l| l.as_i64())?;
            let (offset, length) = gpui_telegram_proto::message::validate_signed_utf16_range(
                text, raw_offset, raw_length,
            )
            .ok()?;
            let kind = v.get("type").and_then(|t| t.as_str())?;
            let entity_type = match kind {
                "bold" => MessageEntityType::Bold,
                "italic" => MessageEntityType::Italic,
                "underline" => MessageEntityType::Underline,
                "strikethrough" => MessageEntityType::Strikethrough,
                "spoiler" => MessageEntityType::Spoiler,
                "code" => MessageEntityType::Code,
                "pre" => MessageEntityType::Pre {
                    language: v.get("language").and_then(|l| l.as_str()).map(String::from),
                },
                "url" => MessageEntityType::Url,
                "text_link" => MessageEntityType::TextUrl {
                    url: v
                        .get("url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string(),
                },
                "mention" => MessageEntityType::Mention,
                "hashtag" => MessageEntityType::Hashtag,
                "bot_command" => MessageEntityType::BotCommand,
                "custom_emoji" => MessageEntityType::CustomEmoji {
                    document_id: v
                        .get("custom_emoji_id")
                        .and_then(|c| {
                            c.as_u64()
                                .or_else(|| c.as_str().and_then(|s| s.parse::<u64>().ok()))
                        })
                        .unwrap_or(0),
                },
                "blockquote" => MessageEntityType::Blockquote { collapsed: false },
                "expandable_blockquote" => MessageEntityType::Blockquote { collapsed: true },
                "text_mention" => MessageEntityType::MentionName {
                    user_id: v
                        .get("user")
                        .and_then(|u| u.get("id"))
                        .and_then(|id| id.as_i64())
                        .or_else(|| v.get("user_id").and_then(|id| id.as_i64()))
                        .unwrap_or(0),
                },
                "email" => MessageEntityType::Email,
                "phone_number" => MessageEntityType::Phone,
                "cashtag" => MessageEntityType::Cashtag,
                "bank_card" => MessageEntityType::BankCard,
                "date_time" => MessageEntityType::FormattedDate {
                    timestamp: v.get("unix_time").and_then(|t| t.as_i64()).unwrap_or(0),
                    format: v
                        .get("date_time_format")
                        .and_then(|f| f.as_str())
                        .map(String::from),
                },
                "diff_insert" => MessageEntityType::DiffInsert,
                "diff_delete" => MessageEntityType::DiffDelete,
                "diff_replace" => MessageEntityType::DiffReplace,
                _ => return None,
            };
            Some(MessageEntity::new(offset, length, entity_type))
        })
        .collect()
}

fn handle_edit_message_text(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let text_raw = param_str(params, "text").unwrap_or("").trim();
    if text_raw.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message text is empty",
        );
    }
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };

    let target = match resolve_bot_target_chat(state, bot, params.get("chat_id")) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let (cid, response_chat_val) = match target {
        BotTargetChat::PrivateUser {
            user,
            existing_chat: Some(chat),
        } => (chat.chat_id, tg_private_chat_json(&user)),
        BotTargetChat::PrivateUser {
            existing_chat: None,
            ..
        } => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message to edit not found",
            );
        }
        BotTargetChat::GroupChat { chat } => (chat.chat_id, tg_group_chat_json(&chat)),
    };

    let msg_id = MsgId(msg_id_raw);
    let Ok(Some(existing)) = state.db.get_message(cid, msg_id) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to edit not found",
        );
    };
    if existing.sender_id.0 != bot.bot_user_id as u64 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message can't be edited",
        );
    }
    let existing_is_encrypted = serde_json::from_str::<MessageContent>(&existing.content_json)
        .is_ok_and(|c| matches!(c, MessageContent::Encrypted(_)));
    if existing_is_encrypted || state.db.get_secret_chat(cid).ok().flatten().is_some() {
        return bot_err(
            StatusCode::FORBIDDEN,
            403,
            "Forbidden: cannot overwrite encrypted or secret chat message with plaintext",
        );
    }

    let entities = parse_message_entities_from_params(params, text_raw);
    let mut pts_update = match state.message_pipeline.edit_message(
        cid,
        msg_id,
        MessageContent::text_with_entities(text_raw, entities.clone()),
    ) {
        Ok(u) => u,
        Err(e) => return bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    };

    let (kb_rows, rm_opt) = if params.contains_key("reply_markup") {
        let (rows, rm) = parse_reply_markup(params.get("reply_markup"));
        let json_str = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string());
        let rm_json = rm.as_ref().and_then(|r| serde_json::to_string(r).ok());
        let _ =
            state
                .db
                .update_message_reply_markup(cid, msg_id, rm_json.as_deref(), Some(&json_str));
        (if rows.is_empty() { None } else { Some(rows) }, rm)
    } else {
        let kb = state
            .db
            .get_message_extras(cid, msg_id)
            .ok()
            .and_then(|(ikb, _, _)| ikb)
            .and_then(|s| serde_json::from_str::<Vec<Vec<InlineKeyboardButton>>>(&s).ok());
        let rm = existing
            .reply_markup_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<ReplyMarkup>(s).ok());
        (kb, rm)
    };
    if let gpui_telegram_proto::sync::UpdateEvent::EditMessage(ref mut edited_msg) =
        pts_update.event
    {
        edited_msg.inline_keyboard = kb_rows.clone();
        edited_msg.reply_markup = rm_opt.clone();
    }
    broadcast_chat_pts(state, cid, pts_update);

    let msg_json = build_tg_message_json_from_content(
        msg_id,
        tg_bot_user_json(bot),
        response_chat_val,
        existing.date_ms / 1000,
        &MessageContent::text_with_entities(text_raw, entities),
        rm_opt.as_ref(),
        kb_rows.as_ref(),
        existing.topic_id.map(|t| t.0),
        existing.grouped_id,
    );
    bot_ok(msg_json)
}

fn handle_delete_message(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(msg_id_raw) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };
    let target = match resolve_bot_target_chat(state, bot, params.get("chat_id")) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let (cid, group_chat_opt) = match target {
        BotTargetChat::PrivateUser {
            existing_chat: Some(c),
            ..
        } => (c.chat_id, None),
        BotTargetChat::PrivateUser {
            existing_chat: None,
            ..
        } => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message to delete not found",
            );
        }
        BotTargetChat::GroupChat { chat } => (chat.chat_id, Some(chat)),
    };
    let msg_id = MsgId(msg_id_raw);
    let Some(msg) = state
        .db
        .get_message(cid, msg_id)
        .ok()
        .flatten()
        .filter(|m| m.deleted_at_ms.is_none())
    else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to delete not found",
        );
    };
    let bot_uid = UserId(bot.bot_user_id as u64);
    if let Some(ref chat) = group_chat_opt {
        if msg.sender_id != bot_uid {
            let is_creator = chat.creator_id == bot_uid;
            let has_delete_right = if is_creator {
                true
            } else if let Ok(Some(member)) = state.db.get_chat_member(chat.chat_id, bot_uid) {
                let role = member.role.trim().to_ascii_lowercase();
                matches!(role.as_str(), "owner" | "creator")
                    || (matches!(role.as_str(), "admin" | "administrator")
                        && (member.admin_rights
                            & crate::messaging::permissions::ADMIN_RIGHTS_DELETE_MESSAGES)
                            != 0)
            } else {
                false
            };
            if !has_delete_right {
                return bot_err(
                    StatusCode::FORBIDDEN,
                    403,
                    "Forbidden: bot lacks delete_messages permission",
                );
            }
        }
    }
    let before_json: Value = serde_json::from_str(&msg.content_json).unwrap_or(Value::Null);
    let prev_pins = state.db.list_pinned_messages(cid).unwrap_or_default();
    let removed_pinned = prev_pins.contains(&msg_id.0);
    match state
        .message_pipeline
        .delete_messages(cid, vec![msg_id], true)
    {
        Ok(pts) => {
            state
                .search_indexer
                .delete_chat_message_nonblocking(cid.0.to_string(), msg_id.0.to_string());
            state.search_indexer.commit_nonblocking();
            broadcast_chat_pts(state, cid, pts);
            crate::messaging::permissions::record_admin_log_event(
                &state.db,
                &state.gateway_hub,
                cid,
                bot_uid,
                "message_deleted",
                Some(msg.sender_id),
                Some(msg_id),
                Some(&before_json),
                None,
            );
            if removed_pinned {
                let pinned_ids = state.db.list_pinned_messages(cid).unwrap_or_default();
                crate::routes::broadcast_chat_event(
                    state,
                    cid,
                    gpui_telegram_proto::sync::UpdateEvent::PinnedMessagesChanged {
                        chat_id: cid,
                        pinned_ids: pinned_ids.into_iter().map(MsgId).collect(),
                    },
                );
            }
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

fn resolve_bot_pin_target_chat(
    state: &AppState,
    bot: &BotRegistryRecord,
    chat_id_val: Option<&Value>,
    require_existing_dm: bool,
) -> std::result::Result<Option<ChatId>, Response> {
    let target = resolve_bot_target_chat(state, bot, chat_id_val)?;
    match target {
        BotTargetChat::PrivateUser {
            user,
            existing_chat,
        } => {
            if state
                .db
                .is_user_blocked(user.user_id, UserId(bot.bot_user_id as u64))
                .unwrap_or(false)
            {
                return Err(bot_err(
                    StatusCode::FORBIDDEN,
                    403,
                    "Forbidden: bot was blocked by the user",
                ));
            }
            match existing_chat {
                Some(c) => Ok(Some(c.chat_id)),
                None if require_existing_dm => Err(bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: message to pin not found",
                )),
                None => Ok(None),
            }
        }
        BotTargetChat::GroupChat { chat } => {
            let bot_uid = UserId(bot.bot_user_id as u64);
            let allowed = if chat.creator_id == bot_uid {
                true
            } else if let Ok(Some(member)) = state.db.get_chat_member(chat.chat_id, bot_uid) {
                let role = member.role.trim().to_ascii_lowercase();
                matches!(role.as_str(), "owner" | "creator")
                    || (matches!(role.as_str(), "admin" | "administrator")
                        && (member.admin_rights & crate::server::ADMIN_RIGHTS_PIN_MESSAGES) != 0)
            } else {
                false
            };
            if !allowed {
                return Err(bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: not enough rights to manage pinned messages in the chat",
                ));
            }
            Ok(Some(chat.chat_id))
        }
    }
}

fn emit_bot_pinned_messages_changed(state: &AppState, cid: ChatId, ids: &[i64]) {
    if let Ok((_, pts_update)) = state.pts_engine.advance_pts(
        cid,
        1,
        gpui_telegram_proto::sync::UpdateEvent::PinnedMessagesChanged {
            chat_id: cid,
            pinned_ids: ids.iter().copied().map(MsgId).collect(),
        },
    ) {
        broadcast_chat_pts(state, cid, pts_update);
    }
}

fn handle_pin_chat_message(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(message_id) = param_i64(params, "message_id").filter(|&id| id > 0) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message_id is required",
        );
    };
    let Some(cid) = (match resolve_bot_pin_target_chat(state, bot, params.get("chat_id"), true) {
        Ok(c) => c,
        Err(resp) => return resp,
    }) else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to pin not found",
        );
    };
    if !state
        .db
        .get_message(cid, MsgId(message_id))
        .ok()
        .flatten()
        .is_some_and(|m| m.deleted_at_ms.is_none())
    {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: message to pin not found",
        );
    }
    match state
        .db
        .pin_message(cid, MsgId(message_id), UserId(bot.bot_user_id as u64))
    {
        Ok(ids) => {
            emit_bot_pinned_messages_changed(state, cid, &ids);
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

fn handle_unpin_chat_message(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let msg_id_opt = param_i64(params, "message_id").filter(|&id| id > 0);
    let Some(cid) =
        (match resolve_bot_pin_target_chat(state, bot, params.get("chat_id"), msg_id_opt.is_some())
        {
            Ok(c) => c,
            Err(resp) => return resp,
        })
    else {
        return bot_ok(json!(true));
    };

    let target_mid = if let Some(mid) = msg_id_opt {
        if state
            .db
            .get_message(cid, MsgId(mid))
            .ok()
            .flatten()
            .is_none()
        {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: message to unpin not found",
            );
        }
        Some(MsgId(mid))
    } else {
        match state.db.list_pinned_messages(cid) {
            Ok(list) => match list.first().copied() {
                Some(latest) => Some(MsgId(latest)),
                None => return bot_ok(json!(true)),
            },
            Err(e) => return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
        }
    };

    match state.db.unpin_message(cid, target_mid) {
        Ok(ids) => {
            emit_bot_pinned_messages_changed(state, cid, &ids);
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

fn handle_unpin_all_chat_messages(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let Some(cid) = (match resolve_bot_pin_target_chat(state, bot, params.get("chat_id"), false) {
        Ok(c) => c,
        Err(resp) => return resp,
    }) else {
        return bot_ok(json!(true));
    };
    match state.db.unpin_message(cid, None) {
        Ok(_) => {
            emit_bot_pinned_messages_changed(state, cid, &[]);
            bot_ok(json!(true))
        }
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

fn handle_answer_callback_query(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let qid = param_str(params, "callback_query_id").unwrap_or("").trim();
    if qid.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: callback_query_id is empty",
        );
    }

    let pending = match state
        .bot_event_hub
        .resolve_callback_query(qid, bot.bot_user_id)
    {
        Ok(p) => p,
        Err(CallbackResolveError::NotFound) => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: query is too old and response timeout expired or query ID is invalid",
            );
        }
        Err(CallbackResolveError::WrongBot) => {
            return bot_err(
                StatusCode::FORBIDDEN,
                403,
                "Forbidden: callback query belongs to another bot",
            );
        }
        Err(CallbackResolveError::AlreadyAnswered) => {
            return bot_ok(json!(true));
        }
    };

    let text = param_str(params, "text")
        .map(|s| s.chars().take(200).collect::<String>())
        .filter(|s| !s.is_empty());
    let show_alert = param_bool(params, "show_alert").unwrap_or(false);
    let url = param_str(params, "url")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if let Some(ref u) = url {
        let lower = u.to_ascii_lowercase();
        if u.chars().any(char::is_control)
            || lower.starts_with("javascript:")
            || lower.starts_with("data:")
            || lower.starts_with("file:")
            || lower.starts_with("vbscript:")
        {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: unsupported callback url scheme",
            );
        }
    }

    state.gateway_hub.broadcast_to_user(
        pending.from_user_id,
        gpui_telegram_proto::ws::WsServerFrame::Update(
            gpui_telegram_proto::sync::UpdateEvent::CallbackQueryAnswered {
                query_id: qid.to_string(),
                chat_id: pending.chat_id,
                message_id: pending.message_id,
                text,
                show_alert,
                url,
            },
        ),
    );
    bot_ok(json!(true))
}

fn handle_answer_inline_query(
    state: &AppState,
    bot: &BotRegistryRecord,
    parsed: &ParsedBotApiParams,
) -> Response {
    let params = &parsed.params;
    let qid_opt = if let Some(raw) = parsed.raw_strings.get("inline_query_id") {
        let t = raw.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    } else {
        param_id_string(params, "inline_query_id")
    };
    let Some(qid) = qid_opt else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: inline_query_id is empty",
        );
    };

    let results_arr = match params.get("results") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(arr)) => arr,
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: results must be a JSON array",
                );
            }
        },
        _ => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: results must be a JSON array",
            );
        }
    };

    if results_arr.len() > 50 {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: RESULTS_TOO_MUCH (max 50 results)",
        );
    }

    let mut seen_ids = HashSet::with_capacity(results_arr.len());
    for (idx, item) in results_arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: results[{idx}] must be an object"),
            );
        };
        let (raw_id_len, id_str) = match obj.get("id") {
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    (s.len(), None)
                } else {
                    (s.len(), Some(t.to_string()))
                }
            }
            Some(Value::Number(n)) => {
                let s = n.to_string();
                (s.len(), Some(s))
            }
            _ => (0, None),
        };
        let Some(rid) = id_str else {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: results[{idx}].id is required"),
            );
        };
        if raw_id_len > 64 {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: results[{idx}].id exceeds 64 bytes"),
            );
        }
        if !seen_ids.insert(rid) {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: RESULT_ID_DUPLICATE",
            );
        }
        let has_type = obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_type {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                &format!("Bad Request: results[{idx}].type is required"),
            );
        }
    }

    let cache_time: i64 = if let Some(raw) = parsed.raw_strings.get("cache_time") {
        match raw.trim().parse::<i64>() {
            Ok(ct) if ct >= 0 => ct,
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: cache_time must be a non-negative integer",
                );
            }
        }
    } else if let Some(v) = params.get("cache_time").filter(|v| !v.is_null()) {
        let parsed_ct = v
            .as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
        match parsed_ct {
            Some(ct) if ct >= 0 => ct,
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: cache_time must be a non-negative integer",
                );
            }
        }
    } else {
        300
    };

    let is_personal = match parsed.strict_optional_bool("is_personal") {
        Ok(b) => b.unwrap_or(false),
        Err(()) => {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: is_personal must be a boolean",
            );
        }
    };

    let next_offset: Option<String> = if let Some(raw) = parsed.raw_strings.get("next_offset") {
        if raw.len() > 64 {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: next_offset must be a string up to 64 bytes",
            );
        }
        if raw.is_empty() {
            None
        } else {
            Some(raw.clone())
        }
    } else if let Some(v) = params.get("next_offset").filter(|v| !v.is_null()) {
        match v {
            Value::String(s) if s.len() <= 64 => {
                if s.is_empty() {
                    None
                } else {
                    Some(s.clone())
                }
            }
            Value::Number(n) => {
                let s = n.to_string();
                if s.len() <= 64 {
                    Some(s)
                } else {
                    return bot_err(
                        StatusCode::BAD_REQUEST,
                        400,
                        "Bad Request: next_offset must be a string up to 64 bytes",
                    );
                }
            }
            _ => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: next_offset must be a string up to 64 bytes",
                );
            }
        }
    } else {
        None
    };

    let btn_opt: Option<Value> = if let Some(raw) = parsed.raw_strings.get("button") {
        if raw.trim().is_empty() {
            None
        } else {
            Some(serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.clone())))
        }
    } else {
        params.get("button").filter(|v| !v.is_null()).cloned()
    };
    let mut validated_btn: Option<Value> = None;
    if let Some(btn_raw) = btn_opt {
        let btn_parsed = match &btn_raw {
            Value::Object(_) => Some(btn_raw),
            Value::String(s) => serde_json::from_str::<Value>(s)
                .ok()
                .filter(Value::is_object),
            _ => None,
        };
        let valid_btn = btn_parsed
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|o| o.get("text"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !valid_btn {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: button must be an object with non-empty text",
            );
        }
        validated_btn = btn_parsed;
    }

    let switch_pm_text = param_str(params, "switch_pm_text")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let switch_pm_parameter = param_str(params, "switch_pm_parameter")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let payload = InlineQueryAnswerPayload {
        results: results_arr,
        cache_time,
        is_personal,
        next_offset,
        switch_pm_text,
        switch_pm_parameter,
        button: validated_btn,
    };

    match state
        .bot_event_hub
        .resolve_inline_query(&qid, bot.bot_user_id, payload)
    {
        Ok(()) => bot_ok(json!(true)),
        Err(InlineResolveError::NotFound | InlineResolveError::WrongBot) => bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: QUERY_ID_INVALID",
        ),
    }
}

fn handle_recommend_content(state: &AppState, parsed: &ParsedBotApiParams) -> Response {
    let raw_query = match parsed.strict_optional_str("query") {
        Ok(v) => v,
        Err(msg) => return bot_err(StatusCode::BAD_REQUEST, 400, &msg),
    };
    let raw_q = match parsed.strict_optional_str("q") {
        Ok(v) => v,
        Err(msg) => return bot_err(StatusCode::BAD_REQUEST, 400, &msg),
    };
    let query_opt = raw_query
        .filter(|s| !s.trim().is_empty())
        .or_else(|| raw_q.filter(|s| !s.trim().is_empty()))
        .or(raw_query)
        .or(raw_q);

    let genre_opt = match parsed.strict_optional_str("genre") {
        Ok(v) => v.map(str::trim).filter(|s| !s.is_empty()),
        Err(msg) => return bot_err(StatusCode::BAD_REQUEST, 400, &msg),
    };

    let kind_raw = match parsed.strict_optional_str("kind") {
        Ok(v) => v.map(str::trim),
        Err(_) => {
            return bot_err(StatusCode::BAD_REQUEST, 400, "Bad Request: invalid kind");
        }
    };
    let kind_opt = match kind_raw {
        None | Some("") => None,
        Some(raw) if raw.eq_ignore_ascii_case("all") => None,
        Some(raw) if raw.eq_ignore_ascii_case("apps") => Some(CreationKind::App),
        Some(raw) => match CreationKind::parse(raw) {
            Some(k) => Some(k),
            None => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    &format!("Bad Request: invalid kind '{raw}'"),
                );
            }
        },
    };

    let limit = if let Some(raw) = parsed.raw_strings.get("limit") {
        let t = raw.trim();
        if t.is_empty() {
            10usize
        } else {
            match t.parse::<i64>() {
                Ok(n) if n <= 0 => 0usize,
                Ok(n) => (n as usize).min(50),
                Err(_) => {
                    return bot_err(
                        StatusCode::BAD_REQUEST,
                        400,
                        "Bad Request: limit must be an integer",
                    );
                }
            }
        }
    } else if let Some(raw_lim) = parsed.params.get("limit").filter(|v| !v.is_null()) {
        let parsed_lim = raw_lim
            .as_i64()
            .or_else(|| raw_lim.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
        match parsed_lim {
            Some(n) if n <= 0 => 0usize,
            Some(n) => (n as usize).min(50),
            None => {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: limit must be an integer",
                );
            }
        }
    } else {
        10usize
    };

    if limit == 0 {
        return bot_ok(json!([]));
    }

    // Layer 4 Zero-Leak Guarantee: query EXCLUSIVELY PublicCatalogSearchService.
    let catalog = PublicCatalogSearchService::new(Arc::clone(&state.db));
    match catalog.recommend(query_opt, kind_opt, genre_opt, limit) {
        Ok(mut resp) => {
            for item in &mut resp.items {
                item.reason =
                    crate::routes::creator_bot::sanitize_recommendation_reason(&item.reason);
            }
            bot_ok(serde_json::to_value(&resp.items).unwrap_or_else(|_| json!([])))
        }
        Err(_) => bot_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            500,
            "Internal server error",
        ),
    }
}

fn handle_answer_web_app_query(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let qid = param_str(params, "web_app_query_id").unwrap_or("").trim();
    if qid.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: web_app_query_id is empty",
        );
    }
    let Some(sess) = state.db.get_mini_app_session(qid).ok().flatten() else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: QUERY_ID_INVALID",
        );
    };
    if sess.bot_user_id != bot.bot_user_id {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: QUERY_ID_INVALID",
        );
    }

    let result_obj = match params.get("result") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) if v.is_object() => Some(v.clone()),
        _ => None,
    };
    let Some(res_val) = result_obj else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: result must be a JSON InlineQueryResult object",
        );
    };

    let msg_text = res_val
        .get("input_message_content")
        .and_then(|imc| imc.get("message_text"))
        .and_then(|v| v.as_str())
        .or_else(|| res_val.get("description").and_then(|v| v.as_str()))
        .or_else(|| res_val.get("title").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim();
    if msg_text.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: result message_text cannot be empty",
        );
    }

    let kb_rows = parse_inline_keyboard_markup(res_val.get("reply_markup"));
    let target_cid = if sess.chat_id > 0 {
        ChatId(sess.chat_id)
    } else {
        match state.db.ensure_companion_bot_chat_record(
            UserId(sess.user_id as u64),
            UserId(bot.bot_user_id as u64),
        ) {
            Ok((cid, _)) => cid,
            Err(e) => return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
        }
    };
    state
        .gateway_hub
        .subscribe_chat(target_cid.0, UserId(sess.user_id as u64));
    state
        .gateway_hub
        .subscribe_chat(target_cid.0, UserId(bot.bot_user_id as u64));

    let mut msg = MessageItem::new(
        MsgId(0),
        target_cid,
        UserId(bot.bot_user_id as u64),
        PeerId::Chat(target_cid),
        MessageContent::plain_text(msg_text),
    );
    msg.flags.is_out = false;
    if !kb_rows.is_empty() {
        msg.inline_keyboard = Some(kb_rows.clone());
    }
    let pts_update = match state.message_pipeline.process_incoming_message(msg) {
        Ok(u) => u,
        Err(e) => return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    };
    let saved_id = match &pts_update.event {
        gpui_telegram_proto::sync::UpdateEvent::NewMessage(saved) => saved.id,
        _ => MsgId(0),
    };
    if !kb_rows.is_empty() && saved_id.0 > 0 {
        if let Ok(kb_json) = serde_json::to_string(&kb_rows) {
            let _ = state
                .db
                .save_message_extras(target_cid, saved_id, Some(&kb_json), None);
        }
    }
    broadcast_chat_pts(state, target_cid, pts_update);

    bot_ok(
        json!({ "inline_message_id": format!("webapp:{}:{}:{}", target_cid.0, saved_id.0, qid) }),
    )
}

fn handle_set_my_commands(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let raw_cmds = match params.get("commands") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) => Some(v.clone()),
        None => None,
    };
    let Some(Value::Array(arr)) = raw_cmds else {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: commands must be a JSON array",
        );
    };
    let mut specs = Vec::with_capacity(arr.len());
    for item in arr {
        let raw_cmd = item.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if raw_cmd.chars().any(char::is_whitespace) {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: BOT_COMMAND_INVALID (command cannot contain whitespace)",
            );
        }
        let clean_cmd = match validate_bot_command(raw_cmd) {
            Ok(c) => c,
            Err(e) => return bot_err(StatusCode::BAD_REQUEST, 400, &format!("Bad Request: {e}")),
        };
        let description = item
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if description.is_empty() {
            return bot_err(
                StatusCode::BAD_REQUEST,
                400,
                "Bad Request: command description cannot be empty",
            );
        }
        specs.push(BotCommandSpec {
            command: clean_cmd,
            description,
        });
    }
    let json_str = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".into());
    match state.db.update_bot_commands(bot.bot_user_id, &json_str) {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

fn handle_get_my_commands(bot: &BotRegistryRecord) -> Response {
    let cmds: Vec<BotCommandSpec> = serde_json::from_str(&bot.commands_json).unwrap_or_default();
    bot_ok(json!(cmds))
}

fn handle_delete_my_commands(state: &AppState, bot: &BotRegistryRecord) -> Response {
    match state.db.update_bot_commands(bot.bot_user_id, "[]") {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
    }
}

fn handle_set_chat_menu_button(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let mb_val = match params.get("menu_button") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v) if v.is_object() => Some(v.clone()),
        _ => None,
    };
    let Some(mb) = mb_val else {
        // When menu_button is omitted in Telegram Bot API, reset to default
        return match state
            .db
            .update_bot_menu_button_typed(bot.bot_user_id, "default", "", "")
        {
            Ok(_) => bot_ok(json!(true)),
            Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
        };
    };

    let mb_type = mb
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .trim()
        .to_ascii_lowercase();
    match mb_type.as_str() {
        "default" => match state
            .db
            .update_bot_menu_button_typed(bot.bot_user_id, "default", "", "")
        {
            Ok(_) => bot_ok(json!(true)),
            Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
        },
        "commands" => {
            match state
                .db
                .update_bot_menu_button_typed(bot.bot_user_id, "commands", "", "")
            {
                Ok(_) => bot_ok(json!(true)),
                Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
            }
        }
        "web_app" => {
            let text = mb.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
            let url = mb
                .get("web_app")
                .and_then(|w| w.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if text.is_empty() || url.is_empty() {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: web_app menu button requires text and web_app.url",
                );
            }
            let lower_url = url.to_ascii_lowercase();
            let is_safe_url = !url.chars().any(char::is_control)
                && !lower_url.starts_with("javascript:")
                && !lower_url.starts_with("data:")
                && !lower_url.starts_with("file:")
                && !lower_url.starts_with("vbscript:")
                && ((url.starts_with('/') && !url.starts_with("//"))
                    || url::Url::parse(url)
                        .ok()
                        .is_some_and(|u| matches!(u.scheme(), "http" | "https")));
            if !is_safe_url {
                return bot_err(
                    StatusCode::BAD_REQUEST,
                    400,
                    "Bad Request: unsafe web_app menu button url scheme",
                );
            }
            match state
                .db
                .update_bot_menu_button_typed(bot.bot_user_id, "web_app", text, url)
            {
                Ok(_) => bot_ok(json!(true)),
                Err(e) => bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string()),
            }
        }
        _ => bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: invalid menu_button type",
        ),
    }
}

fn handle_get_chat_menu_button(bot: &BotRegistryRecord) -> Response {
    let mb_type = if bot.menu_button_type.trim().is_empty() {
        if !bot.menu_button_url.trim().is_empty() {
            "web_app"
        } else {
            "default"
        }
    } else {
        bot.menu_button_type.trim()
    };
    match mb_type {
        "web_app" => bot_ok(json!({
            "type": "web_app",
            "text": if bot.menu_button_text.trim().is_empty() { "Open App" } else { bot.menu_button_text.trim() },
            "web_app": { "url": bot.menu_button_url }
        })),
        "commands" => bot_ok(json!({ "type": "commands" })),
        _ => bot_ok(json!({ "type": "default" })),
    }
}

fn handle_set_my_description(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let desc = param_str(params, "description").unwrap_or("").trim();
    let lang = param_str(params, "language_code")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !lang.is_empty() {
        return match state.db.upsert_bot_localized_info(
            bot.bot_user_id,
            &lang,
            None,
            Some(desc),
            None,
        ) {
            Ok(_) => bot_ok(json!(true)),
            Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
        };
    }
    let _ = state
        .db
        .upsert_bot_localized_info(bot.bot_user_id, "", None, Some(desc), None);
    match state.db.update_bot_description(bot.bot_user_id, desc) {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

fn handle_get_my_description(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let lang = param_str(params, "language_code")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !lang.is_empty() {
        if let Ok(Some(loc)) = state.db.get_bot_localized_info(bot.bot_user_id, &lang) {
            if let Some(d) = loc.description {
                return bot_ok(json!({ "description": d }));
            }
        }
    }
    bot_ok(json!({ "description": bot.description }))
}

fn handle_set_my_short_description(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let short = param_str(params, "short_description").unwrap_or("").trim();
    let lang = param_str(params, "language_code")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !lang.is_empty() {
        return match state.db.upsert_bot_localized_info(
            bot.bot_user_id,
            &lang,
            None,
            None,
            Some(short),
        ) {
            Ok(_) => bot_ok(json!(true)),
            Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
        };
    }
    let _ = state
        .db
        .upsert_bot_localized_info(bot.bot_user_id, "", None, None, Some(short));
    match state.db.update_bot_about(bot.bot_user_id, short) {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

fn handle_get_my_short_description(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let lang = param_str(params, "language_code")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !lang.is_empty() {
        if let Ok(Some(loc)) = state.db.get_bot_localized_info(bot.bot_user_id, &lang) {
            if let Some(sd) = loc.short_description {
                return bot_ok(json!({ "short_description": sd }));
            }
        }
    }
    bot_ok(json!({ "short_description": bot.about }))
}

fn handle_set_my_name(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let name = param_str(params, "name").unwrap_or("").trim();
    if name.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: name cannot be empty",
        );
    }
    let lang = param_str(params, "language_code")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !lang.is_empty() {
        return match state.db.upsert_bot_localized_info(
            bot.bot_user_id,
            &lang,
            Some(name),
            None,
            None,
        ) {
            Ok(_) => bot_ok(json!(true)),
            Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
        };
    }
    let _ = state
        .db
        .upsert_bot_localized_info(bot.bot_user_id, "", Some(name), None, None);
    match state.db.update_bot_name(bot.bot_user_id, name) {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

fn handle_get_my_name(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let lang = param_str(params, "language_code")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !lang.is_empty() {
        if let Ok(Some(loc)) = state.db.get_bot_localized_info(bot.bot_user_id, &lang) {
            if let Some(n) = loc.name {
                return bot_ok(json!({ "name": n }));
            }
        }
    }
    bot_ok(json!({ "name": bot.display_name }))
}

fn handle_set_my_privacy_policy(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let url = param_str(params, "privacy_policy_url")
        .or_else(|| param_str(params, "url"))
        .unwrap_or("")
        .trim();
    match state.db.update_bot_privacy_policy(bot.bot_user_id, url) {
        Ok(_) => bot_ok(json!(true)),
        Err(e) => bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    }
}

fn handle_get_my_privacy_policy(bot: &BotRegistryRecord) -> Response {
    bot_ok(json!({ "privacy_policy_url": bot.privacy_policy_url }))
}

fn handle_publish_mini_app(
    state: &AppState,
    bot: &BotRegistryRecord,
    params: &Map<String, Value>,
) -> Response {
    let short_name = param_str(params, "short_name").unwrap_or("").trim();
    let title = param_str(params, "title").unwrap_or("").trim();
    if short_name.len() < 3 || title.is_empty() {
        return bot_err(
            StatusCode::BAD_REQUEST,
            400,
            "Bad Request: short_name (>=3 chars) and title are required",
        );
    }
    let description = param_str(params, "description").unwrap_or("").trim();
    let category = param_str(params, "category").unwrap_or("developer").trim();
    let icon_emoji = param_str(params, "icon_emoji").unwrap_or("🧩").trim();
    let html_bundle = param_str(params, "html_bundle");
    let raw_web_url = param_str(params, "web_url").unwrap_or("").trim();
    let is_main_app = param_bool(params, "is_main_app");
    let header_color = super::bots_miniapps::sanitize_css_color(
        param_str(params, "header_color").unwrap_or("").trim(),
    )
    .unwrap_or_default();
    let background_color = super::bots_miniapps::sanitize_css_color(
        param_str(params, "background_color").unwrap_or("").trim(),
    )
    .unwrap_or_default();
    let ui_schema_json = params
        .get("ui_schema")
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into()))
        .unwrap_or_else(|| "{}".to_string());

    let app = match state.db.create_or_upsert_mini_app_with_options(
        bot.bot_user_id,
        &bot.username,
        short_name,
        title,
        description,
        category,
        icon_emoji,
        if raw_web_url.is_empty() {
            None
        } else {
            Some(raw_web_url)
        },
        &ui_schema_json,
        true,
        param_bool(params, "is_attach_enabled").unwrap_or(false) || bot.allow_attach_menu,
        false,
        &header_color,
        &background_color,
        is_main_app,
        false,
    ) {
        Ok(a) => a,
        Err(e) => return bot_err(StatusCode::BAD_REQUEST, 400, &e.to_string()),
    };

    if let Some(html) = html_bundle.filter(|h| !h.trim().is_empty()) {
        if let Err(e) = state.db.upsert_mini_app_hosted_bundle(&app.app_id, html) {
            return bot_err(StatusCode::INTERNAL_SERVER_ERROR, 500, &e.to_string());
        }
    } else if crate::routes::bots_miniapps::is_external_miniapp_url(
        raw_web_url,
        &bot.username,
        &app.short_name,
    ) {
        let _ = state.db.delete_mini_app_hosted_bundle(&app.app_id);
    }

    let entry = miniapp_record_to_entry(state, &app, bot.owner_user_id, None);
    let _ = bot_record_to_entry(bot);
    bot_ok(serde_json::to_value(&entry).unwrap_or_else(|_| json!({ "app_id": app.app_id })))
}

// ============================================================================
// Official-Compatible `/js/telegram-web-app.js` Bridge Runtime
// ============================================================================

/// GET /js/telegram-web-app.js
pub async fn serve_telegram_web_app_js() -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        TELEGRAM_WEB_APP_JS,
    )
        .into_response()
}

const TELEGRAM_WEB_APP_JS: &str = r#"(function () {
  if (window.Telegram && window.Telegram.WebApp && window.Telegram.WebApp._gpuiBridgeReady) { return; }

  function parseInitData(raw) {
    var result = {};
    if (!raw) return result;
    try {
      var params = new URLSearchParams(raw);
      params.forEach(function (value, key) {
        if (key === 'user' || key === 'receiver' || key === 'chat') {
          try { result[key] = JSON.parse(value); } catch (_) { result[key] = value; }
        } else {
          result[key] = value;
        }
      });
    } catch (_) {}
    return result;
  }

  function extractInitDataFromLocation() {
    if (typeof window.__TG_INIT_DATA__ === 'string' && window.__TG_INIT_DATA__) { return window.__TG_INIT_DATA__; }
    try {
      var qs = new URLSearchParams(window.location.search);
      if (qs.get('tgWebAppData')) return qs.get('tgWebAppData');
      if (qs.get('init_data')) return qs.get('init_data');
      var hash = (window.location.hash || '').replace(/^#/, '');
      if (hash) {
        var hs = new URLSearchParams(hash);
        if (hs.get('tgWebAppData')) return hs.get('tgWebAppData');
        if (hs.get('init_data')) return hs.get('init_data');
      }
    } catch (_) {}
    return '';
  }

  function postToHost(eventType, eventData) {
    var payload = eventData === undefined ? {} : eventData;
    var payloadJson = typeof payload === 'string' ? payload : JSON.stringify(payload);
    try {
      if (window.TelegramWebviewProxy && typeof window.TelegramWebviewProxy.postEvent === 'function') {
        window.TelegramWebviewProxy.postEvent(eventType, payloadJson);
        return;
      }
    } catch (_) {}
    try {
      if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.telegramWebviewProxy &&
        typeof window.webkit.messageHandlers.telegramWebviewProxy.postMessage === 'function'
      ) {
        window.webkit.messageHandlers.telegramWebviewProxy.postMessage({ eventType: eventType, eventData: payloadJson });
        return;
      }
    } catch (_) {}
    try {
      if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.TelegramWebviewProxy &&
        typeof window.webkit.messageHandlers.TelegramWebviewProxy.postMessage === 'function'
      ) {
        window.webkit.messageHandlers.TelegramWebviewProxy.postMessage({ eventType: eventType, eventData: payload });
        return;
      }
    } catch (_) {}
    try {
      if (window.parent && window.parent !== window && typeof window.parent.postMessage === 'function') {
        window.parent.postMessage({ type: 'telegram_web_app_event', eventType: eventType, eventData: payload }, '*');
      }
    } catch (_) {}
  }

  var listeners = {};
  var pendingWriteCallbacks = [];
  var pendingPopupCallbacks = [];

  function emitEvent(eventType, eventData) {
    var list = listeners[eventType] || [];
    for (var i = 0; i < list.length; i++) { try { list[i](eventData); } catch (_) {} }
  }

  function handleHostEvent(eventType, rawEventData) {
    if (!eventType) return;
    var eventData = rawEventData;
    if (typeof eventData === 'string') {
      try { eventData = JSON.parse(eventData); } catch (_) {}
    }
    if (eventType === 'main_button_pressed') {
      mainButton._fireClick();
    } else if (eventType === 'secondary_button_pressed') {
      secondaryButton._fireClick();
    } else if (eventType === 'back_button_pressed') {
      backButton._fireClick();
    } else if (eventType === 'settings_button_pressed') {
      settingsButton._fireClick();
    } else if (eventType === 'write_access_requested') {
      var allowed = !!(eventData && eventData.status === 'allowed');
      if (allowed && webApp.initDataUnsafe && webApp.initDataUnsafe.user) {
        webApp.initDataUnsafe.user.allows_write_to_pm = true;
      }
      while (pendingWriteCallbacks.length) {
        var cb = pendingWriteCallbacks.shift();
        try { cb(allowed); } catch (_) {}
      }
    } else if (eventType === 'popup_closed') {
      while (pendingPopupCallbacks.length) {
        var pcb = pendingPopupCallbacks.shift();
        try { pcb(eventData ? eventData.button_id : null); } catch (_) {}
      }
    } else if (eventType === 'theme_changed' && eventData && eventData.theme_params && typeof eventData.theme_params === 'object') {
      webApp.themeParams = Object.assign({}, webApp.themeParams || {}, eventData.theme_params);
    }
    emitEvent(eventType, eventData);
  }

  window.addEventListener('message', function (ev) {
    var data = ev && ev.data;
    if (typeof data === 'string') {
      try { data = JSON.parse(data); } catch (_) { return; }
    }
    if (!data || typeof data !== 'object') return;
    if (data.type === 'telegram_web_app_event') return;
    if (data.eventType) {
      handleHostEvent(data.eventType, data.eventData);
    }
  });

  function makeBottomButton(isSecondary) {
    var clickCallbacks = [];
    var btn = {
      text: isSecondary ? 'Cancel' : 'Continue',
      color: isSecondary ? '#f3f4f6' : '#2481cc',
      textColor: isSecondary ? '#111827' : '#ffffff',
      isVisible: false,
      isActive: true,
      isProgressVisible: false,
      hasShineEffect: false,
      position: isSecondary ? 'left' : 'bottom',
      setText: function (t) { btn.text = String(t || ''); btn._sync(); return btn; },
      onClick: function (fn) { if (typeof fn === 'function') clickCallbacks.push(fn); return btn; },
      offClick: function (fn) {
        clickCallbacks = clickCallbacks.filter(function (c) { return c !== fn; });
        return btn;
      },
      show: function () { btn.isVisible = true; btn._sync(); return btn; },
      hide: function () { btn.isVisible = false; btn._sync(); return btn; },
      enable: function () { btn.isActive = true; btn._sync(); return btn; },
      disable: function () { btn.isActive = false; btn._sync(); return btn; },
      showProgress: function () { btn.isProgressVisible = true; btn._sync(); return btn; },
      hideProgress: function () { btn.isProgressVisible = false; btn._sync(); return btn; },
      setParams: function (p) {
        if (!p || typeof p !== 'object') return btn;
        if (p.text !== undefined) btn.text = String(p.text);
        if (p.color !== undefined) btn.color = String(p.color);
        if (p.text_color !== undefined) btn.textColor = String(p.text_color);
        if (p.is_active !== undefined) btn.isActive = !!p.is_active;
        if (p.is_visible !== undefined) btn.isVisible = !!p.is_visible;
        if (p.has_shine_effect !== undefined) btn.hasShineEffect = !!p.has_shine_effect;
        if (p.position !== undefined) btn.position = String(p.position);
        btn._sync();
        return btn;
      },
      _sync: function () {
        postToHost(
          isSecondary ? 'web_app_setup_secondary_button' : 'web_app_setup_main_button',
          {
            is_visible: btn.isVisible,
            is_active: btn.isActive,
            is_progress_visible: btn.isProgressVisible,
            text: btn.text,
            color: btn.color,
            text_color: btn.textColor,
            has_shine_effect: btn.hasShineEffect,
            position: btn.position
          }
        );
      },
      _fireClick: function () { clickCallbacks.slice().forEach(function (fn) { try { fn(); } catch (_) {} }); }
    };
    return btn;
  }

  var mainButton = makeBottomButton(false);
  var secondaryButton = makeBottomButton(true);

  var backClickCallbacks = [];
  var backButton = {
    isVisible: false,
    onClick: function (fn) { if (typeof fn === 'function') backClickCallbacks.push(fn); return backButton; },
    offClick: function (fn) {
      backClickCallbacks = backClickCallbacks.filter(function (c) { return c !== fn; });
      return backButton;
    },
    show: function () {
      backButton.isVisible = true;
      postToHost('web_app_setup_back_button', { is_visible: true });
      return backButton;
    },
    hide: function () {
      backButton.isVisible = false;
      postToHost('web_app_setup_back_button', { is_visible: false });
      return backButton;
    },
    _fireClick: function () { backClickCallbacks.slice().forEach(function (fn) { try { fn(); } catch (_) {} }); }
  };

  var settingsClickCallbacks = [];
  var settingsButton = {
    isVisible: false,
    onClick: function (fn) { if (typeof fn === 'function') settingsClickCallbacks.push(fn); return settingsButton; },
    offClick: function (fn) {
      settingsClickCallbacks = settingsClickCallbacks.filter(function (c) { return c !== fn; });
      return settingsButton;
    },
    show: function () {
      settingsButton.isVisible = true;
      postToHost('web_app_setup_settings_button', { is_visible: true });
      return settingsButton;
    },
    hide: function () {
      settingsButton.isVisible = false;
      postToHost('web_app_setup_settings_button', { is_visible: false });
      return settingsButton;
    },
    _fireClick: function () { settingsClickCallbacks.slice().forEach(function (fn) { try { fn(); } catch (_) {} }); }
  };

  function resolveApiBase() {
    if (typeof window.__TG_API_BASE__ === 'string' && window.__TG_API_BASE__) {
      return window.__TG_API_BASE__.replace(/\/$/, '');
    }
    var m = (window.location.pathname || '').match(/^\/miniapps\/([^/]+)\/([^/]+)/);
    if (m) { return '/api/v1/miniapps/' + m[1] + '/' + m[2]; }
    return '';
  }

  function storageFetch(path, opts) {
    var base = resolveApiBase();
    if (!base) return Promise.reject(new Error('No Mini App storage endpoint'));
    var hdrs = Object.assign({ 'Content-Type': 'application/json' }, (opts && opts.headers) || {});
    if (typeof window.__TG_AUTH_TOKEN__ === 'string' && window.__TG_AUTH_TOKEN__) {
      hdrs['Authorization'] = 'Bearer ' + window.__TG_AUTH_TOKEN__;
    }
    return fetch(base + path, Object.assign({}, opts, { headers: hdrs })).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      return r.json();
    });
  }

  function localStorageKey() { return 'tg_cloud_storage:' + (resolveApiBase() || 'default'); }
  function localStorageReadMap() {
    try { return JSON.parse(window.localStorage.getItem(localStorageKey()) || '{}') || {}; } catch (_) { return {}; }
  }
  function localStorageWriteMap(map) {
    try { window.localStorage.setItem(localStorageKey(), JSON.stringify(map)); } catch (_) {}
  }

  var CloudStorage = {
    setItem: function (key, value, cb) {
      var k = String(key);
      var v = String(value);
      return storageFetch('/storage', { method: 'PUT', body: JSON.stringify({ key: k, value: v }) })
        .catch(function () {
          var m = localStorageReadMap();
          m[k] = v;
          localStorageWriteMap(m);
          postToHost('web_app_cloud_storage_set', { key: k, value: v });
          return true;
        }).then(function () { if (cb) cb(null, true); return true; })
        .catch(function (e) { if (cb) cb(e, false); return false; });
    },
    getItem: function (key, cb) {
      var k = String(key);
      return storageFetch('/storage', { method: 'GET' }).then(function (j) {
          return (j.entries && Object.prototype.hasOwnProperty.call(j.entries, k)) ? j.entries[k] : '';
        }).catch(function () {
          var m = localStorageReadMap();
          return Object.prototype.hasOwnProperty.call(m, k) ? m[k] : '';
        }).then(function (val) { if (cb) cb(null, val); return val; });
    },
    getItems: function (keys, cb) {
      var list = Array.isArray(keys) ? keys : [];
      return storageFetch('/storage', { method: 'GET' }).then(function (j) { return j.entries || {}; })
        .catch(function () { return localStorageReadMap(); }).then(function (all) {
          var out = {};
          list.forEach(function (k) { out[k] = Object.prototype.hasOwnProperty.call(all, k) ? all[k] : ''; });
          if (cb) cb(null, out);
          return out;
        });
    },
    removeItem: function (key, cb) {
      var k = String(key);
      return storageFetch('/storage/' + encodeURIComponent(k), { method: 'DELETE' }).catch(function () {
          var m = localStorageReadMap();
          delete m[k];
          localStorageWriteMap(m);
          postToHost('web_app_cloud_storage_delete', { key: k });
          return true;
        }).then(function () { if (cb) cb(null, true); return true; });
    },
    removeItems: function (keys, cb) {
      var list = Array.isArray(keys) ? keys : [];
      return Promise.all(list.map(function (k) { return CloudStorage.removeItem(k); }))
        .then(function () { if (cb) cb(null, true); return true; });
    },
    getKeys: function (cb) {
      return storageFetch('/storage', { method: 'GET' }).then(function (j) { return Object.keys(j.entries || {}); })
        .catch(function () { return Object.keys(localStorageReadMap()); })
        .then(function (keys) { if (cb) cb(null, keys); return keys; });
    }
  };

  var rawInit = extractInitDataFromLocation();
  var unsafe = parseInitData(rawInit);

  var webApp = {
    _gpuiBridgeReady: true,
    initData: rawInit,
    initDataUnsafe: unsafe,
    version: '8.0',
    platform: 'macos',
    colorScheme: 'light',
    themeParams: {
      bg_color: '#ffffff',
      secondary_bg_color: '#f4f6f9',
      text_color: '#111827',
      hint_color: '#6b7280',
      link_color: '#2481cc',
      button_color: '#2481cc',
      button_text_color: '#ffffff',
      header_bg_color: '#ffffff'
    },
    headerColor: '#ffffff',
    backgroundColor: '#ffffff',
    bottomBarColor: '#ffffff',
    isExpanded: true,
    isFullscreen: false,
    isClosingConfirmationEnabled: false,
    isVerticalSwipesEnabled: true,
    viewportHeight: window.innerHeight || 720,
    viewportStableHeight: window.innerHeight || 720,
    MainButton: mainButton,
    BottomButton: mainButton,
    SecondaryButton: secondaryButton,
    BackButton: backButton,
    SettingsButton: settingsButton,
    CloudStorage: CloudStorage,
    HapticFeedback: {
      impactOccurred: function (style) {
        postToHost('web_app_trigger_haptic_feedback', { type: 'impact', impact_style: style || 'medium' });
      },
      notificationOccurred: function (type) {
        postToHost('web_app_trigger_haptic_feedback', { type: 'notification', notification_type: type || 'success' });
      },
      selectionChanged: function () { postToHost('web_app_trigger_haptic_feedback', { type: 'selection_change' }); }
    },
    ready: function () { postToHost('web_app_ready', {}); },
    expand: function () { webApp.isExpanded = true; postToHost('web_app_expand', {}); },
    requestFullscreen: function () {
      webApp.isFullscreen = true;
      postToHost('web_app_request_fullscreen', {});
      emitEvent('fullscreenChanged', { is_fullscreen: true });
    },
    exitFullscreen: function () {
      webApp.isFullscreen = false;
      postToHost('web_app_exit_fullscreen', {});
      emitEvent('fullscreenChanged', { is_fullscreen: false });
    },
    close: function () { postToHost('web_app_close', {}); },
    enableClosingConfirmation: function () {
      webApp.isClosingConfirmationEnabled = true;
      postToHost('web_app_setup_closing_behavior', { need_confirmation: true });
    },
    disableClosingConfirmation: function () {
      webApp.isClosingConfirmationEnabled = false;
      postToHost('web_app_setup_closing_behavior', { need_confirmation: false });
    },
    setHeaderColor: function (color) {
      webApp.headerColor = String(color || '#ffffff');
      postToHost('web_app_set_header_color', { color: webApp.headerColor });
    },
    setBackgroundColor: function (color) {
      webApp.backgroundColor = String(color || '#ffffff');
      postToHost('web_app_set_background_color', { color: webApp.backgroundColor });
    },
    sendData: function (data) {
      var str = typeof data === 'string' ? data : JSON.stringify(data);
      postToHost('web_app_data_send', { data: str });
      var base = resolveApiBase();
      if (base && typeof window.__TG_AUTH_TOKEN__ === 'string' && window.__TG_AUTH_TOKEN__) {
        fetch(base + '/action', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', 'Authorization': 'Bearer ' + window.__TG_AUTH_TOKEN__ },
          body: JSON.stringify({
            action_type: 'send_data',
            data: str,
            query_id: (webApp.initDataUnsafe && webApp.initDataUnsafe.query_id) || undefined
          })
        }).catch(function () {});
      }
    },
    requestWriteAccess: function (cb) {
      return new Promise(function (resolve) {
        var settled = false;
        function finish(allowed) {
          if (settled) return;
          settled = true;
          if (allowed && webApp.initDataUnsafe && webApp.initDataUnsafe.user) {
            webApp.initDataUnsafe.user.allows_write_to_pm = true;
          }
          emitEvent('writeAccessRequested', { status: allowed ? 'allowed' : 'cancelled' });
          if (typeof cb === 'function') { try { cb(allowed); } catch (_) {} }
          resolve(allowed);
        }

        if (webApp.initDataUnsafe && webApp.initDataUnsafe.user && webApp.initDataUnsafe.user.allows_write_to_pm === true) {
          finish(true);
          return;
        }

        var hasNativeHost =
          (window.TelegramWebviewProxy && typeof window.TelegramWebviewProxy.postEvent === 'function') ||
          (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.TelegramWebviewProxy) ||
          (window.parent && window.parent !== window);

        if (hasNativeHost) {
          pendingWriteCallbacks.push(finish);
          postToHost('web_app_request_write_access', {});
          return;
        }

        var botId = window.__TG_BOT_ID__;
        var token = window.__TG_AUTH_TOKEN__;
        if (botId && token) {
          var allowed = window.confirm('允许该机器人向您发送消息吗？');
          if (allowed) {
            fetch('/api/v1/bots/' + botId + '/allow-send-message', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token },
              body: JSON.stringify({ from_attachment_menu: false })
            }).then(function (r) { finish(r.ok); }).catch(function () { finish(false); });
          } else {
            finish(false);
          }
          return;
        }

        finish(false);
      });
    },
    openLink: function (url, options) {
      postToHost('web_app_open_link', { url: String(url || ''), options: options || {} });
      if (!window.TelegramWebviewProxy && window.parent === window) {
        window.open(String(url || ''), '_blank', 'noopener');
      }
    },
    openTelegramLink: function (url) { postToHost('web_app_open_tg_link', { path_full: String(url || '') }); },
    showPopup: function (params, cb) {
      return new Promise(function (resolve) {
        function done(id) { if (typeof cb === 'function') { try { cb(id); } catch (_) {} } resolve(id); }
        var hasHost =
          (window.TelegramWebviewProxy && typeof window.TelegramWebviewProxy.postEvent === 'function') ||
          (window.parent && window.parent !== window);
        if (hasHost) {
          pendingPopupCallbacks.push(done);
          postToHost('web_app_open_popup', params || {});
        } else {
          window.alert((params && params.message) || '');
          done('ok');
        }
      });
    },
    showAlert: function (message, cb) {
      return webApp.showPopup({ message: String(message || ''), buttons: [{ type: 'ok' }] }, function () {
        if (typeof cb === 'function') cb();
      });
    },
    showConfirm: function (message, cb) {
      var hasHost =
        (window.TelegramWebviewProxy && typeof window.TelegramWebviewProxy.postEvent === 'function') ||
        (window.parent && window.parent !== window);
      if (!hasHost) {
        var res = window.confirm(String(message || ''));
        if (typeof cb === 'function') cb(res);
        return Promise.resolve(res);
      }
      return webApp.showPopup(
        { message: String(message || ''), buttons: [{ id: 'ok', type: 'ok' }, { id: 'cancel', type: 'cancel' }] },
        function (id) { var ok = id === 'ok'; if (typeof cb === 'function') cb(ok); }
      );
    },
    onEvent: function (eventType, cb) {
      if (!eventType || typeof cb !== 'function') return;
      if (!listeners[eventType]) listeners[eventType] = [];
      if (listeners[eventType].indexOf(cb) === -1) listeners[eventType].push(cb);
    },
    offEvent: function (eventType, cb) {
      if (!eventType || !listeners[eventType]) return;
      listeners[eventType] = listeners[eventType].filter(function (fn) { return fn !== cb; });
    }
  };

  window.Telegram = window.Telegram || {};
  window.Telegram.WebApp = webApp;
  window.Telegram.WebView = window.Telegram.WebView || {};
  window.Telegram.WebView.receiveEvent = handleHostEvent;
  window.Telegram.WebView.postEvent = postToHost;

  (function installUniversalWebMcp() {
    var existing = window.__GPUI_WEBMCP__ || {};
    if (existing._isHostWrapper || existing._isEarlyShim) {
      return;
    }
    var isTopFrame = (window === window.top);
    var toolsMap = existing._tools || {};
    var stateProvider = typeof existing._stateProvider === 'function' ? existing._stateProvider : null;
    var pageErrors = Array.isArray(existing._pageErrors) ? existing._pageErrors : [];
    var pendingToolWaiters = [];
    var toolsChangedTimer = null;
    function pushPageError(msg) {
      var clean = String(msg || '').replace(/\s+/g, ' ').trim().slice(0, 240);
      if (!clean) return;
      if (pageErrors.length && pageErrors[pageErrors.length - 1] === clean) return;
      pageErrors.push(clean);
      if (pageErrors.length > 5) pageErrors.shift();
    }
    if (!window.__gpuiWebMcpErrorListenersInstalled) {
      window.__gpuiWebMcpErrorListenersInstalled = true;
      window.addEventListener('error', function (ev) {
        try {
          var m = (ev && ev.message) || (ev && ev.error && ev.error.message) || 'Page script error';
          pushPageError(m);
        } catch (_) {}
      });
      window.addEventListener('unhandledrejection', function (ev) {
        try {
          var r = ev && ev.reason;
          var m = (r && r.message) ? r.message : String(r || 'Unhandled promise rejection');
          pushPageError(m);
        } catch (_) {}
      });
    }
    function readVisibleToast() {
      try {
        var sels = ['#toast', '[role="alert"]', '.toast', '.error-banner'];
        for (var i = 0; i < sels.length; i++) {
          var el = document.querySelector(sels[i]);
          if (!el) continue;
          var cs = window.getComputedStyle ? window.getComputedStyle(el) : null;
          if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || cs.opacity === '0')) continue;
          var txt = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 240);
          if (txt) return txt;
        }
      } catch (_) {}
      return '';
    }
    function enrichSummaryWithDiagnostics(summary) {
      var out = (summary && typeof summary === 'object') ? Object.assign({}, summary) : {};
      var toast = readVisibleToast();
      if (toast && !out.visible_toast) out.visible_toast = toast;
      if (pageErrors.length && !out.page_errors) out.page_errors = pageErrors.slice();
      return out;
    }
    function readAppStateSummary() {
      try {
        if (typeof stateProvider === 'function') {
          var provided = stateProvider();
          if (provided && typeof provided === 'object') return enrichSummaryWithDiagnostics(provided);
        }
        if (window.STATE && typeof window.STATE === 'object') {
          return enrichSummaryWithDiagnostics({ kind: 'schema_miniapp', state: window.STATE });
        }
      } catch (_) {}
      return enrichSummaryWithDiagnostics({
        kind: 'generic_dom',
        title: document.title || '',
        url: String(window.location && window.location.href || ''),
        main_button: { is_visible: !!mainButton.isVisible, text: mainButton.text },
        secondary_button: { is_visible: !!secondaryButton.isVisible, text: secondaryButton.text }
      });
    }
    function inspectPage() {
      var controls = [];
      try {
        var nodes = document.querySelectorAll('button, a, input, select, textarea, [role="button"], .chip');
        for (var i = 0; i < nodes.length && controls.length < 48; i++) {
          var el = nodes[i];
          var tag = (el.tagName || '').toLowerCase();
          var text = (el.innerText || el.textContent || el.value || '').trim().slice(0, 64);
          controls.push({
            index: i,
            tag: tag,
            id: el.id || null,
            type: el.type || null,
            placeholder: el.placeholder || null,
            text: text,
            disabled: !!el.disabled
          });
        }
      } catch (_) {}
      var res = {
        title: document.title || '',
        headings: Array.prototype.slice.call(document.querySelectorAll('h1,h2,h3'), 0, 8).map(function (h) {
          return (h.innerText || h.textContent || '').trim().slice(0, 80);
        }),
        controls: controls,
        state_summary: readAppStateSummary()
      };
      var toast = readVisibleToast();
      if (toast) res.visible_toast = toast;
      if (pageErrors.length) res.page_errors = pageErrors.slice();
      return res;
    }
    function builtinTools() {
      return {
        get_state: {
          name: 'get_state',
          description: '读取当前小程序运行状态或页面结构摘要',
          inputSchema: { type: 'object', properties: {} },
          annotations: { readOnlyHint: true },
          execute: function () { return readAppStateSummary(); }
        },
        page_inspect: {
          name: 'page_inspect',
          description: '探测当前页面中的标题、按钮、输入框与可交互组件',
          inputSchema: { type: 'object', properties: {} },
          annotations: { readOnlyHint: true },
          execute: function () { return inspectPage(); }
        },
        page_click: {
          name: 'page_click',
          description: '点击指定 CSS selector 或包含指定文案的按钮/卡片',
          inputSchema: { type: 'object', properties: { selector: { type: 'string' }, text: { type: 'string' } } },
          execute: function (args) {
            var a = args || {};
            var target = null;
            if (a.selector) target = document.querySelector(String(a.selector));
            if (!target && a.text) {
              var needle = String(a.text).trim();
              var els = document.querySelectorAll('button, a, [role="button"], .chip, .card, .btn');
              for (var i = 0; i < els.length; i++) {
                var txt = (els[i].innerText || els[i].textContent || '').trim();
                if (txt.indexOf(needle) !== -1) { target = els[i]; break; }
              }
            }
            if (!target) throw new Error('未找到可点击目标元素');
            target.click();
            return { clicked: (target.innerText || target.id || target.tagName || '').trim().slice(0, 80), state: readAppStateSummary() };
          }
        },
        page_fill: {
          name: 'page_fill',
          description: '填写输入框或更新指定 Mini App 组件字段并触发变更事件',
          inputSchema: {
            type: 'object',
            required: ['value'],
            properties: { selector: { type: 'string' }, widget_id: { type: 'string' }, value: {} }
          },
          execute: function (args) {
            var a = args || {};
            if (a.widget_id && typeof window.dispatchAction === 'function') {
              return Promise.resolve(window.dispatchAction('widget_event', a.widget_id, a.value)).then(function () {
                return { updated_widget: a.widget_id, state: readAppStateSummary() };
              });
            }
            var inp = a.selector ? document.querySelector(String(a.selector)) : document.querySelector('input, textarea, select');
            if (!inp) throw new Error('未找到可填写的输入框');
            inp.value = a.value == null ? '' : String(a.value);
            inp.dispatchEvent(new Event('input', { bubbles: true }));
            inp.dispatchEvent(new Event('change', { bubbles: true }));
            return { filled: inp.id || inp.tagName, value: inp.value, state: readAppStateSummary() };
          }
        },
        page_press_main_button: {
          name: 'page_press_main_button',
          description: '点击 Mini App 底部主操作按钮（MainButton）',
          inputSchema: { type: 'object', properties: {} },
          execute: function () {
            mainButton._fireClick();
            return { pressed: 'main_button', state: readAppStateSummary() };
          }
        },
        page_press_secondary_button: {
          name: 'page_press_secondary_button',
          description: '点击 Mini App 底部次按钮（SecondaryButton）',
          inputSchema: { type: 'object', properties: {} },
          execute: function () {
            secondaryButton._fireClick();
            return { pressed: 'secondary_button', state: readAppStateSummary() };
          }
        }
      };
    }
    function listDescriptors() {
      var merged = {};
      var builtins = builtinTools();
      var bk = Object.keys(builtins);
      for (var i = 0; i < bk.length; i++) merged[bk[i]] = builtins[bk[i]];
      var tk = Object.keys(toolsMap);
      for (var j = 0; j < tk.length; j++) merged[tk[j]] = toolsMap[tk[j]];
      return Object.keys(merged).map(function (name) {
        var t = merged[name];
        return {
          name: t.name,
          description: String(t.description || ''),
          input_schema: t.inputSchema || { type: 'object', properties: {} },
          read_only: !!(t.annotations && t.annotations.readOnlyHint)
        };
      });
    }
    function wakeToolWaiters(toolName) {
      if (!pendingToolWaiters.length) return;
      var remaining = [];
      for (var i = 0; i < pendingToolWaiters.length; i++) {
        var w = pendingToolWaiters[i];
        var found = toolsMap[w.toolName] || builtinTools()[w.toolName];
        if ((w.toolName === toolName || found) && found && typeof found.execute === 'function') {
          if (w.timer) clearTimeout(w.timer);
          try { w.resolve(found); } catch (_) {}
        } else {
          remaining.push(w);
        }
      }
      pendingToolWaiters = remaining;
    }
    function waitForTool(toolName, maxWaitMs) {
      var existingTool = toolsMap[toolName] || builtinTools()[toolName];
      if (existingTool && typeof existingTool.execute === 'function') {
        return Promise.resolve(existingTool);
      }
      var budget = Number(maxWaitMs || 2500);
      return new Promise(function (resolve) {
        var entry = { toolName: String(toolName || ''), resolve: resolve, timer: null };
        entry.timer = setTimeout(function () {
          pendingToolWaiters = pendingToolWaiters.filter(function (item) { return item !== entry; });
          resolve(toolsMap[entry.toolName] || builtinTools()[entry.toolName] || null);
        }, budget);
        pendingToolWaiters.push(entry);
      });
    }
    function scheduleToolsChanged() {
      if (toolsChangedTimer) clearTimeout(toolsChangedTimer);
      toolsChangedTimer = setTimeout(function () {
        toolsChangedTimer = null;
        var descriptors = listDescriptors();
        var curUrl = String(window.location && window.location.href || '');
        if (!isTopFrame && window.parent && window.parent !== window) {
          try {
            window.parent.postMessage({ type: 'gpui_webmcp_tools_changed', url: curUrl, tools: descriptors }, '*');
          } catch (_) {}
        } else {
          postToHost('gpui_webmcp_tools_changed', { url: curUrl, in_iframe: false, tools: descriptors });
        }
      }, 0);
    }
    function emitReadySignal() {
      var curUrl = String(window.location && window.location.href || '');
      if (!isTopFrame && window.parent && window.parent !== window) {
        try {
          window.parent.postMessage({
            type: 'gpui_webmcp_ready',
            url: curUrl,
            tools: listDescriptors(),
            state_summary: readAppStateSummary()
          }, '*');
        } catch (_) {}
        return true;
      }
      postToHost('__gpui_webmcp_page_ready', {
        url: curUrl,
        in_iframe: false,
        tools: listDescriptors(),
        state_summary: readAppStateSummary()
      });
      return true;
    }
    function registerTool(def) {
      if (!def || !def.name || typeof def.execute !== 'function') return;
      var name = String(def.name);
      toolsMap[name] = def;
      wakeToolWaiters(name);
      scheduleToolsChanged();
    }
    function setStateProvider(fn) {
      stateProvider = typeof fn === 'function' ? fn : null;
      if (window.__GPUI_WEBMCP__) window.__GPUI_WEBMCP__._stateProvider = stateProvider;
    }
    function reportStatus(statusOrSummary) {
      var payload = {};
      if (typeof statusOrSummary === 'string') {
        payload = { status_text: statusOrSummary };
      } else if (statusOrSummary && typeof statusOrSummary === 'object') {
        payload = Object.assign({}, statusOrSummary);
      }
      if (!isTopFrame && window.parent && window.parent !== window) {
        try {
          window.parent.postMessage({ type: 'gpui_webmcp_state_update', payload: payload }, '*');
        } catch (_) {}
      } else {
        postToHost('webmcp_state_update', payload);
      }
    }
    var modelContext = {
      registerTool: registerTool,
      unregisterTool: function (name) { delete toolsMap[String(name || '')]; scheduleToolsChanged(); },
      provideContext: function (ctx) {
        toolsMap = {};
        var arr = (ctx && Array.isArray(ctx.tools)) ? ctx.tools : [];
        for (var i = 0; i < arr.length; i++) registerTool(arr[i]);
        if (ctx && typeof ctx.getState === 'function') setStateProvider(ctx.getState);
        scheduleToolsChanged();
      },
      clearContext: function () { toolsMap = {}; setStateProvider(null); scheduleToolsChanged(); },
      setStateProvider: setStateProvider,
      reportStatus: reportStatus
    };
    try {
      if (!navigator.modelContext) {
        Object.defineProperty(navigator, 'modelContext', { value: modelContext, configurable: true });
      } else {
        navigator.modelContext.registerTool = modelContext.registerTool;
        navigator.modelContext.unregisterTool = modelContext.unregisterTool;
        navigator.modelContext.provideContext = modelContext.provideContext;
        navigator.modelContext.clearContext = modelContext.clearContext;
        navigator.modelContext.setStateProvider = modelContext.setStateProvider;
        navigator.modelContext.reportStatus = modelContext.reportStatus;
      }
    } catch (_) {}
    window.__GPUI_WEBMCP__ = {
      _tools: toolsMap,
      _stateProvider: stateProvider,
      _pageErrors: pageErrors,
      discover: listDescriptors,
      readState: readAppStateSummary,
      checkReady: emitReadySignal,
      invoke: function (requestId, operation, toolName, args, replyTarget) {
        function reply(ok, result, err) {
          var respPayload = {
            request_id: String(requestId || ''),
            ok: !!ok,
            result: result == null ? {} : result,
            error: err ? String(err) : null,
            tools: (operation === 'discover' || !ok) ? listDescriptors() : [],
            state_summary: readAppStateSummary(),
            control_mode: 'ai_controlling'
          };
          if (replyTarget && typeof replyTarget.postMessage === 'function') {
            try {
              replyTarget.postMessage({
                type: 'gpui_webmcp_response',
                request_id: respPayload.request_id,
                payload: respPayload
              }, '*');
              return;
            } catch (_) {}
          }
          postToHost('webmcp_response', respPayload);
        }
        try {
          if (operation === 'discover') { reply(true, { count: listDescriptors().length }, null); return; }
          if (operation === 'get_state') { reply(true, readAppStateSummary(), null); return; }
          var builtins = builtinTools();
          var t = toolsMap[toolName] || builtins[toolName];
          if (!t || typeof t.execute !== 'function') {
            if (toolName) {
              waitForTool(String(toolName), 2500).then(function (found) {
                if (!found || typeof found.execute !== 'function') {
                  reply(false, {}, '未注册的 WebMCP 工具: ' + String(toolName || ''));
                  return;
                }
                try {
                  Promise.resolve(found.execute(args || {})).then(function (res) { reply(true, res, null); })
                    .catch(function (e) { reply(false, {}, e && e.message ? e.message : String(e)); });
                } catch (e) {
                  reply(false, {}, e && e.message ? e.message : String(e));
                }
              });
              return;
            }
            reply(false, {}, '未注册的 WebMCP 工具: ' + String(toolName || ''));
            return;
          }
          Promise.resolve(t.execute(args || {})).then(function (res) { reply(true, res, null); })
            .catch(function (e) { reply(false, {}, e && e.message ? e.message : String(e)); });
        } catch (e) {
          reply(false, {}, e && e.message ? e.message : String(e));
        }
      }
    };
    if (!isTopFrame) {
      window.addEventListener('message', function (ev) {
        try {
          var d = typeof ev.data === 'string' ? JSON.parse(ev.data) : ev.data;
          if (!d || typeof d !== 'object') return;
          if (d.type === 'gpui_webmcp_invoke') {
            var target = ev.source || window.parent;
            if (window.__GPUI_WEBMCP__ && typeof window.__GPUI_WEBMCP__.invoke === 'function') {
              window.__GPUI_WEBMCP__.invoke(d.request_id, d.operation, d.tool_name, d.arguments, target);
            }
          } else if (d.type === 'gpui_webmcp_ping_ready') {
            emitReadySignal();
          }
        } catch (_) {}
      });
    }
    if (document.readyState === 'interactive' || document.readyState === 'complete') {
      emitReadySignal();
    } else {
      window.addEventListener('DOMContentLoaded', emitReadySignal);
    }
  })();
})();
"#;
