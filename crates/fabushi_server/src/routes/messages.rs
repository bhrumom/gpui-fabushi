use crate::db::schema::MessageRecord;
use crate::messaging::pipeline::MessagePipeline;
use crate::routes::{
    broadcast_chat_pts, check_active_membership, err_resp, map_client_err, parse_json_object,
};
use crate::search::schema::SearchDocument;
use crate::server::{
    AppState, AuthBearer, detect_target_bots_in_chat, extract_message_content_text,
    maybe_trigger_bot_reply_with_media,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::{DateTime, Utc};
use fabushi_core::types::{ChatId, MessageFlags, MsgId, PeerId, TopicId, UserId};
use fabushi_proto::message::{
    ForwardInfo, InlineKeyboardButton, MediaItem, MessageContent, MessageEntity, MessageItem,
    ReplyHeader, VoiceItem,
};
use fabushi_proto::user_vault::{ArchiveLocalBotReplyRequest, ArchiveLocalBotReplyResponse};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

fn sender_identity_from_user(u: &crate::db::schema::UserRecord) -> (String, String, bool) {
    let name = match &u.last_name {
        Some(ln) if !ln.trim().is_empty() => format!("{} {}", u.first_name.trim(), ln.trim()),
        _ => u.first_name.trim().to_string(),
    };
    let display = if name.is_empty() {
        u.username
            .clone()
            .unwrap_or_else(|| format!("User {}", u.user_id.0))
    } else {
        name
    };
    let mut initials = String::new();
    for part in display.split_whitespace().take(2) {
        if let Some(ch) = part.chars().next() {
            initials.push(ch.to_ascii_uppercase());
        }
    }
    if initials.is_empty() {
        initials.push('U');
    }
    (display, initials, u.is_bot)
}

fn compute_sender_identity(state: &AppState, sender_id: UserId) -> (String, String, bool) {
    if let Ok(Some(u)) = state.db.get_user(sender_id) {
        return sender_identity_from_user(&u);
    }
    (format!("User {}", sender_id.0), "U".to_string(), false)
}

pub fn format_message_json(state: &AppState, rec: &MessageRecord, viewer_id: UserId) -> Value {
    format_message_json_with(state, rec, viewer_id, None)
}

struct HistoryPageCache {
    chat_ttl: u32,
    users: HashMap<u64, crate::db::schema::UserRecord>,
    reactions: HashMap<i64, Vec<fabushi_proto::contracts::ReactionDetailDto>>,
    extras: HashMap<i64, (Option<String>, Option<i64>, u32)>,
}

pub fn format_messages_json(
    state: &AppState,
    rows: &[MessageRecord],
    viewer_id: UserId,
) -> Vec<Value> {
    if rows.is_empty() {
        return Vec::new();
    }
    let chat_id = rows[0].chat_id;
    let ids: Vec<MsgId> = rows.iter().map(|r| r.message_id).collect();
    let mut sender_ids: Vec<UserId> = rows.iter().map(|r| r.sender_id).collect();
    sender_ids.sort_by_key(|u| u.0);
    sender_ids.dedup();
    let cache = HistoryPageCache {
        chat_ttl: state.db.get_chat_ttl(chat_id).unwrap_or(0),
        users: state.db.get_users_by_ids(&sender_ids).unwrap_or_default(),
        reactions: state
            .db
            .list_message_reactions_for_page(chat_id, &ids, viewer_id)
            .unwrap_or_default(),
        extras: state
            .db
            .get_message_extras_for_page(chat_id, &ids)
            .unwrap_or_default(),
    };
    rows.iter()
        .map(|r| format_message_json_with(state, r, viewer_id, Some(&cache)))
        .collect()
}

fn format_message_json_with(
    state: &AppState,
    rec: &MessageRecord,
    viewer_id: UserId,
    cache: Option<&HistoryPageCache>,
) -> Value {
    let item = MessagePipeline::record_to_item(rec).ok();
    let mut text = item
        .as_ref()
        .map(|i| extract_message_content_text(&i.content))
        .unwrap_or_default();
    let mut content_val = item
        .as_ref()
        .and_then(|i| serde_json::to_value(&i.content).ok())
        .unwrap_or(Value::Null);
    if let Some(MessageContent::Poll(p)) = item.as_ref().map(|i| &i.content) {
        if let Ok(Some((_, live_poll))) = state.db.get_poll_for_user(p.poll_id as i64, viewer_id) {
            text = format!("[Poll: {}]", live_poll.question);
            content_val =
                serde_json::to_value(MessageContent::Poll(live_poll)).unwrap_or(content_val);
        }
    }
    let todo_meta = if matches!(
        item.as_ref().map(|i| &i.content),
        Some(MessageContent::Todo(_))
    ) {
        state
            .db
            .get_message_todo_meta(rec.chat_id, rec.message_id)
            .ok()
            .flatten()
    } else {
        None
    };
    let (discussion_chat_id, comments_count) = match state
        .db
        .get_channel_discussion_mirror(rec.chat_id, rec.message_id)
        .ok()
        .flatten()
    {
        Some((disc_cid, disc_mid)) => {
            let cnt = state
                .db
                .count_discussion_comments(disc_cid, disc_mid)
                .unwrap_or(0);
            (Some(disc_cid.0), Some(cnt))
        }
        None => (None, None),
    };
    let (sender_name, sender_initials, is_bot_sender) = cache
        .and_then(|c| c.users.get(&rec.sender_id.0))
        .map(sender_identity_from_user)
        .unwrap_or_else(|| compute_sender_identity(state, rec.sender_id));
    let reactions = if let Some(c) = cache {
        c.reactions
            .get(&rec.message_id.0)
            .cloned()
            .unwrap_or_default()
    } else {
        state
            .db
            .list_message_reactions(rec.chat_id, rec.message_id, viewer_id)
            .unwrap_or_default()
    };
    let (ikb_raw, sched_ms, views) = if let Some(c) = cache {
        c.extras
            .get(&rec.message_id.0)
            .cloned()
            .unwrap_or((None, None, 0))
    } else {
        state
            .db
            .get_message_extras(rec.chat_id, rec.message_id)
            .unwrap_or((None, None, 0))
    };
    let reply_markup_val: Option<Value> = rec
        .reply_markup_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let ikb: Option<Value> = ikb_raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .or_else(|| {
            item.as_ref()
                .and_then(|i| i.inline_keyboard.as_ref())
                .and_then(|k| serde_json::to_value(k).ok())
        });
    let effective_ttl = rec.ttl_seconds.filter(|&v| v > 0).unwrap_or_else(|| {
        cache
            .map(|c| c.chat_ttl)
            .unwrap_or_else(|| state.db.get_chat_ttl(rec.chat_id).unwrap_or(0))
    });
    let (ttl_opt, expires_at_ms) = if effective_ttl > 0 {
        (
            Some(effective_ttl),
            Some(rec.date_ms + (effective_ttl as i64 * 1000)),
        )
    } else {
        (None, None)
    };
    let date_iso = DateTime::from_timestamp_millis(rec.date_ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339();
    let is_silent =
        (rec.flags_bitmask & MessageFlags::BIT_SILENT) != 0 || (rec.flags_bitmask & 0x20) != 0;
    let mut obj = serde_json::Map::new();
    obj.insert("message_id".into(), json!(rec.message_id.0));
    obj.insert("id".into(), json!(rec.message_id.0));
    obj.insert("chat_id".into(), json!(rec.chat_id.0));
    obj.insert("sender_id".into(), json!(rec.sender_id.0));
    obj.insert("sender_name".into(), json!(sender_name));
    obj.insert("sender_initials".into(), json!(sender_initials));
    obj.insert("is_bot_sender".into(), json!(is_bot_sender));
    obj.insert("via_bot_id".into(), json!(rec.via_bot_id));
    obj.insert("topic_id".into(), json!(rec.topic_id.map(|t| t.0)));
    obj.insert("reply_to".into(), json!(rec.reply_to_id.map(|m| m.0)));
    obj.insert("pts".into(), json!(rec.pts));
    obj.insert("date_ms".into(), json!(rec.date_ms));
    obj.insert("date".into(), json!(date_iso));
    obj.insert("text".into(), json!(text));
    obj.insert("content".into(), content_val);
    obj.insert("is_outgoing".into(), json!(rec.sender_id == viewer_id));
    obj.insert("is_edited".into(), json!(rec.edit_date_ms.is_some()));
    obj.insert("edit_date_ms".into(), json!(rec.edit_date_ms));
    obj.insert("reactions".into(), json!(reactions));
    obj.insert(
        "reply_to_info".into(),
        json!(item.as_ref().and_then(|i| i.reply_to.as_ref())),
    );
    obj.insert(
        "forward_info".into(),
        json!(item.as_ref().and_then(|i| i.forward_info.as_ref())),
    );
    obj.insert("inline_keyboard".into(), json!(ikb));
    obj.insert("bot_keyboard".into(), json!(ikb));
    obj.insert("reply_markup".into(), json!(reply_markup_val));
    obj.insert("grouped_id".into(), json!(rec.grouped_id));
    obj.insert("media_spoiler".into(), json!(rec.media_spoiler));
    obj.insert("invert_caption".into(), json!(rec.invert_caption));
    obj.insert("scheduled_at_ms".into(), json!(sched_ms));
    obj.insert("views".into(), json!(views));
    obj.insert("is_silent".into(), json!(is_silent));
    obj.insert("ttl_seconds".into(), json!(ttl_opt));
    obj.insert("expires_at_ms".into(), json!(expires_at_ms));
    obj.insert("todo_meta".into(), json!(todo_meta));
    obj.insert("discussion_chat_id".into(), json!(discussion_chat_id));
    obj.insert("comments_count".into(), json!(comments_count));
    obj.insert("effect_id".into(), json!(rec.effect_id));
    Value::Object(obj)
}

fn parse_pos_opt(params: &HashMap<String, String>, key: &str) -> Result<Option<i64>, Response> {
    match params.get(key) {
        None => Ok(None),
        Some(s) => match s.parse::<i64>() {
            Ok(v) if v > 0 => Ok(Some(v)),
            _ => Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_param",
                &format!("{key} must be a positive integer"),
            )),
        },
    }
}

pub async fn history_for_chat(
    state: &AppState,
    viewer_id: UserId,
    chat_id: i64,
    params: HashMap<String, String>,
) -> Response {
    if chat_id <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_id",
            "chat_id must be a positive integer",
        );
    }
    let limit = match params.get("limit") {
        None => 50u32,
        Some(s) => match s.parse::<u32>() {
            Ok(v) if (1..=100).contains(&v) => v,
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_limit",
                    "limit must be an integer between 1 and 100",
                );
            }
        },
    };
    let before_id = match parse_pos_opt(&params, "before_id") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let offset_id = match parse_pos_opt(&params, "offset_id") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let after_id = match parse_pos_opt(&params, "after_id") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let topic_id = match parse_pos_opt(&params, "topic_id") {
        Ok(v) => v.map(TopicId),
        Err(r) => return r,
    };
    if let (Some(b), Some(o)) = (before_id, offset_id) {
        if b != o {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "conflicting_pagination",
                "Conflicting before_id and offset_id",
            );
        }
    }
    let before_eff = before_id.or(offset_id);
    if before_eff.is_some() && after_id.is_some() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "conflicting_pagination",
            "Cannot specify both before_id and after_id",
        );
    }
    let (chat, _, _) = match check_active_membership(state, ChatId(chat_id), viewer_id) {
        Ok(c) => c,
        Err(r) => return r,
    };
    crate::routes::enforce_ttl_expiry(state).await;
    let saved_tag = params
        .get("saved_tag")
        .or_else(|| params.get("tag"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let query_res = if let Some(tag_val) = saved_tag {
        state.db.list_messages_page_by_saved_tag(
            viewer_id,
            ChatId(chat_id),
            tag_val,
            before_eff,
            after_id,
            limit,
        )
    } else {
        state.db.list_messages_page_for_user(
            ChatId(chat_id),
            topic_id,
            before_eff,
            after_id,
            limit,
            Some(viewer_id),
        )
    };
    match query_res {
        Ok((rows, has_more)) => {
            if chat.chat_type == 3 && !rows.is_empty() {
                let mids: Vec<MsgId> = rows.iter().map(|r| r.message_id).collect();
                let _ = state
                    .db
                    .record_channel_message_views(ChatId(chat_id), viewer_id, &mids);
            }
            let messages = format_messages_json(state, &rows, viewer_id);
            (StatusCode::OK, Json(json!({ "chat_id": chat_id, "messages": messages, "has_more": has_more, "pts": chat.pts, "current_pts": chat.pts }))).into_response()
        }
        Err(e) => map_client_err(e),
    }
}

pub async fn messages_history_clean(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let chat_id = match params.get("chat_id").and_then(|s| s.parse::<i64>().ok()) {
        Some(id) if id > 0 => id,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_chat_id",
                "Positive chat_id query parameter is required",
            );
        }
    };
    history_for_chat(&state, auth.user_id, chat_id, params).await
}

pub async fn chats_messages_history(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    history_for_chat(&state, auth.user_id, chat_id, params).await
}

pub(crate) fn validate_msg_content(c: &MessageContent) -> Result<(), Response> {
    match c {
        MessageContent::Text { text, entities } => {
            if text.trim().is_empty() || text.chars().count() > 4096 {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_text",
                    "Message text must be 1..=4096 characters",
                ));
            }
            if let Err(err) =
                fabushi_proto::message::validate_message_entities(text, entities)
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_entities",
                    &err.to_string(),
                ));
            }
            Ok(())
        }
        MessageContent::Photo { file_id, .. }
        | MessageContent::Video { file_id, .. }
        | MessageContent::Audio { file_id, .. }
        | MessageContent::Document { file_id, .. } => {
            if file_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media",
                    "file_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Media(m) => {
            if m.file_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media",
                    "file_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Voice(v) => {
            if v.file_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media",
                    "file_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::VideoNote(v) => {
            if v.file_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media",
                    "file_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Sticker(s) => {
            if s.file_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media",
                    "Sticker file_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Animation(a) => {
            if a.file_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_media",
                    "Animation file_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Contact(c) => {
            if c.phone_number.trim().is_empty() && c.first_name.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_contact",
                    "Contact requires phone_number or first_name",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Location(l) => {
            if !l.latitude.is_finite()
                || !(-90.0..=90.0).contains(&l.latitude)
                || !l.longitude.is_finite()
                || !(-180.0..=180.0).contains(&l.longitude)
            {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_location",
                    "Location coordinates out of range",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::LiveLocation(l) => {
            if !l.latitude.is_finite()
                || !(-90.0..=90.0).contains(&l.latitude)
                || !l.longitude.is_finite()
                || !(-180.0..=180.0).contains(&l.longitude)
                || !(60..=86400).contains(&l.live_period_seconds)
            {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_live_location",
                    "LiveLocation requires valid coordinates and live_period_seconds in 60..=86400",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Venue(v) => {
            if !v.latitude.is_finite()
                || !(-90.0..=90.0).contains(&v.latitude)
                || !v.longitude.is_finite()
                || !(-180.0..=180.0).contains(&v.longitude)
                || v.title.trim().is_empty()
                || v.address.trim().is_empty()
            {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_venue",
                    "Venue requires valid coordinates, title, and address",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::WebPage(w) => {
            if w.url.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_webpage",
                    "WebPage url cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Dice(d) => {
            if !crate::messaging::permissions::is_supported_dice_emoji(&d.emoji) {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_dice",
                    "Unsupported dice emoji",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Call(c) => {
            if c.call_id.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_call",
                    "Call call_id cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::ServiceAction(s) => {
            if s.action.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_service_action",
                    "ServiceAction action cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::HtmlWidget(w) => {
            let clean_url: String = w.widget_url.chars().filter(|c| !c.is_control()).collect();
            let trimmed_url = clean_url.trim();
            let lower = trimmed_url.to_ascii_lowercase();
            if w.widget_id.trim().is_empty()
                || trimmed_url.is_empty()
                || lower.starts_with("javascript:")
                || lower.starts_with("data:")
                || lower.starts_with("file:")
                || lower.starts_with("vbscript:")
            {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_html_widget",
                    "HtmlWidget requires valid widget_id and safe widget_url",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Poll(p) => {
            if p.question.trim().is_empty() || p.options.len() < 2 {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_poll",
                    "Poll requires question and >= 2 options",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Todo(t) => {
            if t.title.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_todo",
                    "Todo title cannot be empty",
                ))
            } else if t.items.is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_todo",
                    "Todo checklist must contain at least 1 item",
                ))
            } else if t.items.len() > 32 {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "todo_limit_exceeded",
                    "Todo checklist cannot exceed 32 items",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Invoice(i) => {
            if i.title.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_invoice",
                    "Invoice title cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::GenerativeCard(g) => {
            if g.card_id.trim().is_empty() || g.title.trim().is_empty() {
                Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_generative_card",
                    "GenerativeCard card_id and title cannot be empty",
                ))
            } else {
                Ok(())
            }
        }
        MessageContent::Encrypted(env) => {
            if env.version != 1 {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_e2ee_version",
                    "Unsupported EncryptedEnvelope version",
                ));
            }
            if env.sender_device_id.trim().is_empty()
                || env.sender_identity_key.trim().is_empty()
                || env.sender_signing_key.trim().is_empty()
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_e2ee_sender",
                    "EncryptedEnvelope requires non-empty sender device and key fields",
                ));
            }
            match &env.kind {
                fabushi_proto::e2ee::EncryptedPayloadKind::PairwiseFanout { recipients }
                | fabushi_proto::e2ee::EncryptedPayloadKind::SenderKeyDistribution {
                    recipients,
                } => {
                    if recipients.is_empty()
                        || recipients.iter().any(|r| {
                            r.recipient_device_id.trim().is_empty()
                                || r.ciphertext.trim().is_empty()
                        })
                    {
                        return Err(err_resp(
                            StatusCode::BAD_REQUEST,
                            "invalid_e2ee_payload",
                            "EncryptedEnvelope recipients must be non-empty with valid ciphertexts",
                        ));
                    }
                }
                fabushi_proto::e2ee::EncryptedPayloadKind::GroupSenderKey(g) => {
                    if g.ciphertext.trim().is_empty() || g.signature.trim().is_empty() {
                        return Err(err_resp(
                            StatusCode::BAD_REQUEST,
                            "invalid_e2ee_payload",
                            "GroupSenderKey payload requires ciphertext and signature",
                        ));
                    }
                }
            }
            Ok(())
        }
    }
}

pub async fn send_for_chat(
    state: &Arc<AppState>,
    auth_user: UserId,
    chat_id_raw: i64,
    payload: Value,
    success_status: StatusCode,
) -> Response {
    if chat_id_raw <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_id",
            "chat_id must be a positive integer",
        );
    }
    let chat_id = ChatId(chat_id_raw);
    let client_nonce = match payload.get("client_nonce") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) if v >= 1 && v <= i64::MAX as u64 => Some(v),
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_nonce",
                    "client_nonce must be between 1 and i64::MAX",
                );
            }
        },
        Some(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_nonce",
                "client_nonce must be a positive integer",
            );
        }
    };
    let reply_a = match payload.get("reply_to") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(id) if id > 0 => Some(id),
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_reply_to",
                    "reply_to must be > 0",
                );
            }
        },
    };
    let reply_b = match payload.get("reply_to_id") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(id) if id > 0 => Some(id),
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_reply_to",
                    "reply_to_id must be > 0",
                );
            }
        },
    };
    if let (Some(a), Some(b)) = (reply_a, reply_b) {
        if a != b {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "conflicting_reply",
                "Conflicting reply_to and reply_to_id",
            );
        }
    }
    let reply_to = reply_a.or(reply_b).map(MsgId);
    let topic_id = match payload.get("topic_id") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(t) if t > 0 => Some(TopicId(t)),
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_topic_id",
                    "topic_id must be > 0",
                );
            }
        },
    };

    let (chat, member_opt, is_admin) = match check_active_membership(state, chat_id, auth_user) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let now_ms = Utc::now().timestamp_millis();
    if let Err(msg) = crate::messaging::permissions::check_channel_post_allowed(
        &chat,
        auth_user,
        member_opt.as_ref(),
        is_admin,
    ) {
        return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
    }
    if let Err(msg) = crate::messaging::permissions::check_forum_topic_post_allowed(
        &state.db, chat_id, topic_id, is_admin,
    ) {
        return err_resp(StatusCode::FORBIDDEN, "topic_closed", msg);
    }
    let mut dm_peer_uid: Option<UserId> = None;
    if matches!(chat.chat_type, 0 | 4) {
        if let Ok(members) = state.db.get_chat_members(chat_id) {
            for peer_uid in members {
                if peer_uid != auth_user {
                    dm_peer_uid = Some(peer_uid);
                    if state
                        .db
                        .is_user_blocked(peer_uid, auth_user)
                        .unwrap_or(false)
                        || state
                            .db
                            .is_user_blocked(auth_user, peer_uid)
                            .unwrap_or(false)
                    {
                        return err_resp(
                            StatusCode::FORBIDDEN,
                            "user_is_blocked",
                            "Cannot send messages in a blocked direct chat",
                        );
                    }
                    if chat.chat_type == 0
                        && !state
                            .db
                            .get_user(peer_uid)
                            .ok()
                            .flatten()
                            .is_some_and(|u| u.is_bot)
                        && !crate::routes::privacy::evaluate_privacy_rule(
                            &state.db,
                            peer_uid,
                            auth_user,
                            crate::routes::privacy::PrivacyCategory::Messages,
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
    let send_as_peer_id = match payload.get("send_as_peer_id") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(pid) if pid > 0 => Some(pid as u64),
            _ => {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "invalid_send_as",
                    "Caller is not allowed to send as the requested peer",
                );
            }
        },
    };
    if let Some(peer_id) = send_as_peer_id {
        if peer_id != auth_user.0 {
            let allowed = check_active_membership(state, ChatId(peer_id as i64), auth_user)
                .map(|(c, _, is_adm)| {
                    matches!(c.chat_type, 2 | 3) && (c.creator_id == auth_user || is_adm)
                })
                .unwrap_or(false);
            if !allowed {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "invalid_send_as",
                    "Caller is not allowed to send as the requested peer",
                );
            }
        }
    }
    let drop_author = payload
        .get("drop_author")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let drop_captions = payload
        .get("drop_captions")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut forward_info: Option<ForwardInfo> = None;
    let mut forwarded_content: Option<MessageContent> = None;
    if let (Some(fc), Some(fm)) = (
        payload.get("forward_from_chat_id").and_then(|v| v.as_i64()),
        payload.get("forward_from_msg_id").and_then(|v| v.as_i64()),
    ) {
        let (src_chat, _, _) = match check_active_membership(state, ChatId(fc), auth_user) {
            Ok(c) => c,
            Err(_) => {
                return err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Cannot forward from inaccessible chat",
                );
            }
        };
        if (src_chat.flags & fabushi_core::types::ChatFlags::BIT_NO_FORWARDS) != 0 {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forwards_protected",
                "Forwarding is disabled for this chat",
            );
        }
        let orig = match state.db.get_message(ChatId(fc), MsgId(fm)) {
            Ok(Some(m)) if m.deleted_at_ms.is_none() => m,
            Ok(_) => {
                return err_resp(
                    StatusCode::NOT_FOUND,
                    "message_not_found",
                    "Cannot forward a missing or deleted message",
                );
            }
            Err(e) => return map_client_err(e),
        };
        if state
            .db
            .is_message_hidden_for_user(auth_user, ChatId(fc), MsgId(fm))
            .unwrap_or(false)
        {
            return err_resp(
                StatusCode::NOT_FOUND,
                "message_not_found",
                "Cannot forward a hidden or deleted message",
            );
        }
        if !drop_author {
            let link_allowed = crate::routes::privacy::evaluate_privacy_rule(
                &state.db,
                orig.sender_id,
                auth_user,
                crate::routes::privacy::PrivacyCategory::Forwards,
            );
            let from_name = state
                .db
                .get_user(orig.sender_id)
                .ok()
                .flatten()
                .map(|u| u.first_name);
            forward_info = Some(ForwardInfo {
                from_id: if link_allowed {
                    PeerId::User(orig.sender_id)
                } else {
                    PeerId::User(UserId(0))
                },
                from_name,
                date: orig.date_ms / 1000,
                original_message_id: Some(MsgId(fm)),
            });
        }
        let mut fc_item = MessagePipeline::record_to_item(&orig)
            .ok()
            .map(|i| i.content);
        if drop_captions {
            if let Some(ref mut c) = fc_item {
                crate::routes::im_parity::strip_content_caption(c);
            }
        }
        forwarded_content = fc_item;
    }
    let mut content = if let Some(cval) = payload.get("content").filter(|v| !v.is_null()) {
        let normalized = crate::messaging::permissions::normalize_content_value(cval);
        match serde_json::from_value::<MessageContent>(normalized) {
            Ok(mut c) => {
                let top_caption = payload
                    .get("caption")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let top_text = payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                match &mut c {
                    MessageContent::Document {
                        file_name,
                        caption,
                        ..
                    } => {
                        if caption
                            .as_deref()
                            .map(str::trim)
                            .is_none_or(str::is_empty)
                        {
                            *caption = top_caption.or_else(|| {
                                top_text.filter(|t| {
                                    t != file_name && *t != format!("[File: {file_name}]")
                                })
                            });
                        }
                    }
                    MessageContent::Audio {
                        title, caption, ..
                    } => {
                        if caption
                            .as_deref()
                            .map(str::trim)
                            .is_none_or(str::is_empty)
                        {
                            let title_ref = title.as_deref().unwrap_or("");
                            *caption = top_caption.or_else(|| {
                                top_text.filter(|t| {
                                    t != "[Audio]"
                                        && (title_ref.is_empty()
                                            || (t != title_ref
                                                && *t != format!("[Audio: {title_ref}]")))
                                })
                            });
                        }
                    }
                    MessageContent::Voice(v) => {
                        let top_transcript = payload
                            .get("transcript")
                            .and_then(|val| val.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let raw = v
                            .transcript
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or(top_transcript);
                        v.transcript = raw.map(|s| s.chars().take(16_000).collect());
                    }
                    _ => {}
                }
                let maybe_fid = match &c {
                    MessageContent::Media(m) => Some(m.file_id.as_str()),
                    MessageContent::Voice(v) => Some(v.file_id.as_str()),
                    MessageContent::VideoNote(v) => Some(v.file_id.as_str()),
                    MessageContent::Photo { file_id, .. }
                    | MessageContent::Video { file_id, .. }
                    | MessageContent::Audio { file_id, .. }
                    | MessageContent::Document { file_id, .. } => Some(file_id.as_str()),
                    MessageContent::Sticker(s) => Some(s.file_id.as_str()),
                    MessageContent::Animation(a) => Some(a.file_id.as_str()),
                    _ => None,
                };
                if let Some(fid) = maybe_fid.map(str::trim).filter(|s| !s.is_empty()) {
                    if !state
                        .db
                        .user_can_access_media(auth_user, fid)
                        .unwrap_or(false)
                    {
                        return err_resp(
                            StatusCode::FORBIDDEN,
                            "forbidden",
                            "You do not have access to the referenced media file",
                        );
                    }
                }
                c
            }
            Err(e) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_content",
                    &format!("Invalid content: {e}"),
                );
            }
        }
    } else if let Some(mid) = payload
        .get("media_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let caption = payload
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let top_transcript = payload
            .get("transcript")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(16_000).collect::<String>());
        match state.db.get_media_file(mid) {
            Ok(Some((m, _, _))) => {
                if !state
                    .db
                    .user_can_access_media(auth_user, mid)
                    .unwrap_or(false)
                {
                    return err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "You do not have access to the referenced media file",
                    );
                }
                if m.is_voice {
                    MessageContent::Voice(VoiceItem {
                        file_id: m.media_id,
                        duration_seconds: m.duration_seconds.unwrap_or(1),
                        waveform: m.waveform.unwrap_or_default(),
                        mime_type: m.mime_type,
                        size_bytes: m.size_bytes,
                        transcript: top_transcript,
                    })
                } else {
                    MessageContent::Media(MediaItem {
                        file_id: m.media_id,
                        file_name: Some(m.filename),
                        mime_type: m.mime_type,
                        size_bytes: m.size_bytes,
                        width: m.width,
                        height: m.height,
                        duration_seconds: m.duration_seconds,
                        thumbnail: None,
                        caption,
                    })
                }
            }
            _ => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "media_not_found",
                    "Referenced media_id not found",
                );
            }
        }
    } else if let Some(txt) = payload.get("text").and_then(|v| v.as_str()) {
        let entities: Vec<MessageEntity> = payload
            .get("entities")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        MessageContent::Text {
            text: txt.trim().to_string(),
            entities,
        }
    } else if let Some(fc) = forwarded_content {
        fc
    } else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_content",
            "text, content, media_id, or forward source is required",
        );
    };
    if let MessageContent::Dice(ref mut d) = content {
        d.value = crate::messaging::permissions::roll_server_dice_value(&d.emoji);
    }
    if let Err(r) = validate_msg_content(&content) {
        return r;
    }
    let is_secret_chat = state.db.get_secret_chat(chat_id).ok().flatten().is_some();
    if is_secret_chat && !matches!(content, MessageContent::Encrypted(_)) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "e2ee_plaintext_forbidden",
            "Secret chats only accept E2EE Encrypted messages",
        );
    }
    if let MessageContent::Encrypted(ref env) = content {
        if env.sender_user_id != auth_user.0 {
            return err_resp(
                StatusCode::FORBIDDEN,
                "e2ee_sender_mismatch",
                "EncryptedEnvelope sender_user_id must match authenticated user",
            );
        }
    }
    let restrictions = crate::messaging::permissions::effective_member_restrictions(
        &state.db,
        &chat,
        member_opt.as_ref(),
        is_admin,
        now_ms,
    );
    if let Err(msg) =
        crate::messaging::permissions::check_content_restrictions(restrictions, &content)
    {
        return err_resp(StatusCode::FORBIDDEN, "forbidden", msg);
    }
    if matches!(
        content,
        MessageContent::Voice(_) | MessageContent::VideoNote(_)
    ) {
        if let Some(peer_uid) = dm_peer_uid {
            if chat.chat_type == 0
                && !state
                    .db
                    .get_user(peer_uid)
                    .ok()
                    .flatten()
                    .is_some_and(|u| u.is_bot)
                && !crate::routes::privacy::evaluate_privacy_rule(
                    &state.db,
                    peer_uid,
                    auth_user,
                    crate::routes::privacy::PrivacyCategory::VoiceMessages,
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

    let grouped_id = payload.get("grouped_id").and_then(|v| v.as_i64());
    if let Some(gid) = grouped_id {
        if state.db.count_messages_in_album(chat_id, gid).unwrap_or(0) >= 10 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "album_limit_exceeded",
                "Albums cannot exceed 10 media items",
            );
        }
    }
    let media_spoiler = payload
        .get("media_spoiler")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let invert_caption = payload
        .get("invert_caption")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let msg_ttl_seconds = payload
        .get("ttl_seconds")
        .and_then(|v| v.as_u64())
        .filter(|&v| v > 0)
        .map(|v| v.min(31_536_000) as u32);
    let parsed_reply_markup: Option<fabushi_proto::message::ReplyMarkup> = payload
        .get("reply_markup")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let parsed_ikb = payload
        .get("inline_keyboard")
        .or_else(|| payload.get("bot_keyboard"))
        .and_then(|v| serde_json::from_value::<Vec<Vec<InlineKeyboardButton>>>(v.clone()).ok())
        .or_else(|| match &parsed_reply_markup {
            Some(fabushi_proto::message::ReplyMarkup::InlineKeyboard(ikb)) => {
                Some(ikb.inline_keyboard.clone())
            }
            _ => None,
        });
    let reply_to_chat_id = payload
        .get("reply_to_chat_id")
        .and_then(|v| v.as_i64())
        .filter(|&c| c > 0);
    if let Some(rcid) = reply_to_chat_id {
        if check_active_membership(state, ChatId(rcid), auth_user).is_err() {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Cannot quote-reply from an inaccessible chat",
            );
        }
    }
    let quote_text = payload
        .get("quote_text")
        .and_then(|v| v.as_str())
        .map(String::from);
    if let Some(ref qt) = quote_text {
        if is_secret_chat && !qt.trim().is_empty() {
            return err_resp(
                StatusCode::FORBIDDEN,
                "e2ee_plaintext_forbidden",
                "Plaintext quote_text is forbidden in Secret Chats",
            );
        }
        if qt.chars().count() > 1024 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_quote",
                "quote_text cannot exceed 1024 characters",
            );
        }
    }
    let silent = payload
        .get("silent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Area 1: Scheduled Messages Queue & send_when_online
    let scheduled_at_ms = payload.get("scheduled_at_ms").and_then(|v| v.as_i64());
    let send_when_online = payload
        .get("send_when_online")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let schedule_repeat_period = payload
        .get("schedule_repeat_period")
        .and_then(|v| v.as_i64())
        .filter(|&p| p > 0);
    if scheduled_at_ms.is_some() || send_when_online {
        if let Some(ts) = scheduled_at_ms {
            if ts <= now_ms || ts > now_ms + 365 * 86_400_000 {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_schedule_time",
                    "scheduled_at_ms must be in the future and within 365 days",
                );
            }
        }
        if send_when_online && chat.chat_type != 0 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_schedule_mode",
                "send_when_online is only supported in 1:1 direct chats",
            );
        }
        if state
            .db
            .count_pending_scheduled_messages(chat_id)
            .unwrap_or(0)
            >= 100
        {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "schedule_limit_exceeded",
                "Maximum 100 pending scheduled messages per chat reached",
            );
        }
        let content_json = serde_json::to_string(&content).unwrap_or_else(|_| "{}".into());
        let entities_json = payload
            .get("entities")
            .and_then(|v| serde_json::to_string(v).ok())
            .unwrap_or_else(|| "[]".into());
        let quote_entities_json = payload
            .get("quote_entities")
            .and_then(|v| serde_json::to_string(v).ok());
        let reply_markup_json = parsed_reply_markup
            .as_ref()
            .and_then(|rm| serde_json::to_string(rm).ok());
        let inline_keyboard_json = parsed_ikb
            .as_ref()
            .and_then(|k| serde_json::to_string(k).ok());
        let new_sched = crate::db::im_parity_store::NewScheduledMessage {
            chat_id,
            sender_id: auth_user,
            topic_id: topic_id.map(|t| t.0),
            content_json,
            entities_json,
            reply_to_msg_id: reply_to.map(|m| m.0),
            reply_to_chat_id,
            quote_text,
            quote_entities_json,
            silent,
            reply_markup_json,
            inline_keyboard_json,
            grouped_id,
            media_spoiler,
            invert_caption,
            ttl_seconds: msg_ttl_seconds,
            scheduled_at_ms: scheduled_at_ms.unwrap_or(now_ms),
            send_when_online,
            schedule_repeat_period,
        };
        let rec = match state.db.enqueue_scheduled_message(&new_sched) {
            Ok(r) => r,
            Err(e) => return map_client_err(e),
        };
        if send_when_online {
            if let Some(peer_uid) = dm_peer_uid {
                if state.gateway_hub.user_connection_count(peer_uid) > 0 {
                    if let Ok(Some(claimed)) = state
                        .db
                        .claim_single_scheduled_message(chat_id, rec.scheduled_id)
                    {
                        let _ = crate::messaging::workers::deliver_scheduled_row(
                            &state.db,
                            &state.message_pipeline,
                            &state.gateway_hub,
                            Some(&state.search_indexer),
                            &claimed,
                        );
                    }
                }
            }
        }
        let text_preview = extract_message_content_text(&content);
        return (
            success_status,
            Json(json!({
                "scheduled": true,
                "status": "scheduled",
                "scheduled_id": rec.scheduled_id,
                "message_id": rec.scheduled_id,
                "id": rec.scheduled_id,
                "chat_id": chat_id.0,
                "scheduled_at_ms": rec.scheduled_at_ms,
                "send_when_online": rec.send_when_online,
                "schedule_repeat_period": rec.schedule_repeat_period,
                "text": text_preview,
            })),
        )
            .into_response();
    }

    if let Err(retry_after) =
        crate::messaging::permissions::check_slowmode(&state.db, &chat, auth_user, is_admin, now_ms)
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
        if let Ok(hv) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert("Retry-After", hv);
        }
        return resp;
    }

    let effect_id = payload
        .get("effect_id")
        .or_else(|| payload.get("message_effect_id"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .filter(|&id| id != 0);

    let to_peer = if chat.chat_type == 0 {
        PeerId::User(auth_user)
    } else {
        PeerId::Chat(chat_id)
    };
    let mut item = MessageItem::new(MsgId(0), chat_id, auth_user, to_peer, content.clone());
    item.topic_id = topic_id;
    item.client_nonce = client_nonce;
    item.forward_info = forward_info;
    item.grouped_id = grouped_id;
    item.media_spoiler = media_spoiler;
    item.invert_caption = invert_caption;
    item.ttl_seconds = msg_ttl_seconds;
    item.effect_id = effect_id;
    item.reply_markup = parsed_reply_markup.clone();
    item.inline_keyboard = parsed_ikb.clone();
    item.flags = MessageFlags {
        is_out: true,
        is_silent: silent,
        ..Default::default()
    };
    if let Some(r_id) = reply_to {
        let mut rh = ReplyHeader::new(r_id);
        rh.reply_to_peer_id = reply_to_chat_id.map(|c| PeerId::Chat(ChatId(c)));
        rh.quote_text = quote_text;
        item.reply_to = Some(rh);
    }
    let pts_update = match state
        .message_pipeline
        .process_incoming_message_strict(item.clone())
    {
        Ok(u) => u,
        Err(e) => return map_client_err(e),
    };
    let msg_id = match &pts_update.event {
        fabushi_proto::sync::UpdateEvent::NewMessage(m)
        | fabushi_proto::sync::UpdateEvent::EditMessage(m) => m.id,
        _ => MsgId(0),
    };
    if matches!(content, MessageContent::Todo(_)) && pts_update.pts_count > 0 {
        let others_can_append = payload
            .get("others_can_append")
            .or_else(|| {
                payload
                    .get("content")
                    .and_then(|c| c.get("data"))
                    .and_then(|d| d.get("others_can_append"))
            })
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let others_can_complete = payload
            .get("others_can_complete")
            .or_else(|| {
                payload
                    .get("content")
                    .and_then(|c| c.get("data"))
                    .and_then(|d| d.get("others_can_complete"))
            })
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let _ = state.db.save_message_todo_meta(
            chat_id,
            msg_id,
            auth_user,
            others_can_append,
            others_can_complete,
        );
    }
    let via_bot_id = payload
        .get("via_bot_id")
        .and_then(|v| v.as_i64())
        .filter(|&id| id > 0);
    let inline_result_id = payload
        .get("inline_result_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let inline_query_str = payload
        .get("inline_query")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let text_preview = extract_message_content_text(&content);
    let ikb_json = parsed_ikb
        .as_ref()
        .and_then(|k| serde_json::to_string(k).ok());
    if ikb_json.is_some() {
        let _ = state
            .db
            .save_message_extras(chat_id, msg_id, ikb_json.as_deref(), None);
    }
    if let Some(vbid) = via_bot_id {
        let _ = state.db.set_message_via_bot_id(chat_id, msg_id, vbid);
        if let Some(rid) = inline_result_id {
            crate::routes::telegram_bot_api::record_chosen_inline_result_for_bot(
                state,
                vbid,
                auth_user,
                rid,
                inline_query_str,
                None,
            );
        }
    }
    let is_encrypted = matches!(content, MessageContent::Encrypted(_));
    let date_ms = state
        .db
        .get_message(chat_id, msg_id)
        .ok()
        .flatten()
        .map(|r| r.date_ms)
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let date_iso = DateTime::from_timestamp_millis(date_ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339();
    let effective_ttl =
        msg_ttl_seconds.unwrap_or_else(|| state.db.get_chat_ttl(chat_id).unwrap_or(0));
    let (ttl_opt, expires_at_ms) = if effective_ttl > 0 {
        (
            Some(effective_ttl),
            Some(date_ms + (effective_ttl as i64 * 1000)),
        )
    } else {
        (None, None)
    };
    let mut mirrored_discussion_msg_id: Option<i64> = None;
    if pts_update.pts_count > 0 {
        if !is_encrypted {
            let media_type =
                crate::messaging::permissions::content_media_type(&content).map(str::to_string);
            state
                .search_indexer
                .index_message_nonblocking(SearchDocument::new(
                    msg_id.0.to_string(),
                    chat_id.0.to_string(),
                    auth_user.0.to_string(),
                    date_ms,
                    text_preview.clone(),
                    media_type,
                ));
            state.search_indexer.commit_nonblocking();
            let hm_doc_id = format!("{}:{}", chat_id.0, msg_id.0);
            state.hybrid_memory.index_message_or_file(
                &hm_doc_id,
                chat_id.0,
                "message",
                &text_preview,
                vec![],
            );
        }
        broadcast_chat_pts(state, chat_id, pts_update.clone());

        // Area 4: Linked Discussion Group auto-mirror for Broadcast Channels
        if chat.chat_type == 3 {
            if let Some(disc_cid) = chat.linked_chat_id {
                let mut mirror_item = MessageItem::new(
                    MsgId(0),
                    disc_cid,
                    auth_user,
                    PeerId::Chat(disc_cid),
                    content.clone(),
                );
                mirror_item.forward_info = Some(ForwardInfo {
                    from_id: PeerId::Chat(chat_id),
                    from_name: Some(chat.title.clone()),
                    date: date_ms / 1000,
                    original_message_id: Some(msg_id),
                });
                mirror_item.flags = MessageFlags {
                    is_out: true,
                    is_silent: true,
                    is_forwarded: true,
                    ..Default::default()
                };
                if let Ok(mirror_pts) = state
                    .message_pipeline
                    .process_incoming_message_strict(mirror_item)
                {
                    if let fabushi_proto::sync::UpdateEvent::NewMessage(ref m) =
                        mirror_pts.event
                    {
                        let _ = state
                            .db
                            .record_channel_discussion_mirror(chat_id, msg_id, disc_cid, m.id);
                        mirrored_discussion_msg_id = Some(m.id.0);
                    }
                    broadcast_chat_pts(state, disc_cid, mirror_pts);
                }
            }
        }

        if !is_encrypted {
            crate::routes::telegram_bot_api::record_incoming_user_message_for_bot(
                state,
                chat_id,
                auth_user,
                msg_id,
                &text_preview,
                reply_to,
                topic_id,
                date_ms,
                false,
            );
            let skip_server_bot_reply = payload
                .get("skip_server_bot_reply")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !skip_server_bot_reply {
                let targets =
                    detect_target_bots_in_chat(state, chat_id, auth_user, &text_preview, reply_to);
                let has_ai_target = targets.iter().any(|buid| {
                    !state
                        .db
                        .get_bot_by_user_id(buid.0 as i64)
                        .ok()
                        .flatten()
                        .is_some_and(|b| b.is_standard_bot)
                });
                if has_ai_target {
                    let weak_state = Arc::downgrade(state);
                    let tp = text_preview.clone();
                    let inbound_content = content.clone();
                    let floating_tabs_context = payload
                        .get("floating_tabs_context")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(24_000).collect::<String>());
                    tokio::spawn(async move {
                        if let Some(state_bg) = weak_state.upgrade() {
                            maybe_trigger_bot_reply_with_media(
                                &state_bg,
                                chat_id,
                                auth_user,
                                &tp,
                                reply_to,
                                topic_id,
                                floating_tabs_context.as_deref(),
                                Some(msg_id),
                                Some(inbound_content),
                            )
                            .await;
                        }
                    });
                }
            }
        }
    }
    let (sender_name, sender_initials, _) = compute_sender_identity(state, auth_user);
    (success_status, Json(json!({
        "message_id": msg_id.0, "id": msg_id.0, "pts": pts_update.pts, "pts_count": pts_update.pts_count,
        "duplicate": pts_update.pts_count == 0, "date_ms": date_ms, "date": date_iso,
        "sender_id": auth_user.0, "sender_name": sender_name, "sender_initials": sender_initials,
        "chat_id": chat_id.0, "reply_to": reply_to.map(|m| m.0),
        "content": content,
        "inline_keyboard": parsed_ikb, "bot_keyboard": parsed_ikb, "reply_markup": parsed_reply_markup,
        "grouped_id": grouped_id, "media_spoiler": media_spoiler, "invert_caption": invert_caption,
        "client_nonce": client_nonce, "text": text_preview, "status": "sent",
        "send_as_peer_id": send_as_peer_id,
        "via_bot_id": via_bot_id,
        "ttl_seconds": ttl_opt,
        "expires_at_ms": expires_at_ms,
        "effect_id": effect_id,
        "discussion_message_id": mirrored_discussion_msg_id,
    }))).into_response()
}

pub async fn messages_send_clean(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let chat_id = match payload.get("chat_id").and_then(|v| v.as_i64()) {
        Some(id) if id > 0 => id,
        _ => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_chat_id",
                "Positive integer chat_id is required",
            );
        }
    };
    send_for_chat(&state, auth.user_id, chat_id, payload, StatusCode::OK).await
}

pub async fn chats_messages_send(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id): Path<i64>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_object(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    send_for_chat(&state, auth.user_id, chat_id, payload, StatusCode::CREATED).await
}

pub async fn archive_local_bot_reply(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(chat_id_raw): Path<i64>,
    Json(req): Json<ArchiveLocalBotReplyRequest>,
) -> Response {
    if chat_id_raw <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_chat_id",
            "chat_id must be a positive integer",
        );
    }
    if req.bot_user_id <= 0 {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_bot_user_id",
            "bot_user_id must be a positive integer",
        );
    }
    let trimmed_text = req.text.trim();
    let content = if let Some(ref card_val) = req.generative_card {
        let card: fabushi_proto::cards::GenerativeCard =
            match serde_json::from_value(card_val.clone()) {
                Ok(c) => c,
                Err(e) => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_generative_card",
                        &format!("Invalid generative_card payload: {e}"),
                    );
                }
            };
        MessageContent::GenerativeCard(card)
    } else {
        if trimmed_text.is_empty() || trimmed_text.chars().count() > 4096 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_text",
                "Message text must be 1..=4096 characters",
            );
        }
        MessageContent::plain_text(trimmed_text)
    };
    if let Some(reply_id) = req.reply_to_msg_id {
        if reply_id <= 0 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_reply_to",
                "reply_to_msg_id must be > 0",
            );
        }
    }
    if let Some(tid) = req.topic_id {
        if tid <= 0 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_topic_id",
                "topic_id must be > 0",
            );
        }
    }
    if let Some(nonce) = req.client_nonce {
        if nonce == 0 || nonce > i64::MAX as u64 {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_nonce",
                "client_nonce must be between 1 and i64::MAX",
            );
        }
    }

    let chat_id = ChatId(chat_id_raw);
    let (chat, _, _) = match check_active_membership(&state, chat_id, auth.user_id) {
        Ok(c) => c,
        Err(r) => return r,
    };

    if req.bot_user_id == crate::db::miniapp_store::BOTFATHER_USER_ID as i64
        || req.bot_user_id == fabushi_proto::CREATOR_STUDIO_BOT_USER_ID
        || req.bot_user_id == fabushi_proto::FABUSHI_MODERATION_BOT_USER_ID
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "invalid_fabushi_bot",
            "Cannot archive local reply as a server-managed system bot",
        );
    }

    let is_official_default =
        req.bot_user_id == fabushi_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
    if is_official_default {
        crate::server::ensure_default_ai_bot(&state.db);
    }

    let bot_uid = UserId(req.bot_user_id as u64);
    let bot_user_opt = match state.db.get_user(bot_uid) {
        Ok(u) => u,
        Err(e) => return map_client_err(e),
    };
    if !bot_user_opt.as_ref().is_some_and(|u| u.is_bot) {
        return err_resp(
            StatusCode::FORBIDDEN,
            "invalid_fabushi_bot",
            "Target bot_user_id is not a registered bot",
        );
    }
    let bot_reg = match state.db.get_bot_by_user_id(req.bot_user_id) {
        Ok(b) => b,
        Err(e) => return map_client_err(e),
    };
    if bot_reg
        .as_ref()
        .is_some_and(|b| b.is_standard_bot || b.coding_agent_config().is_some())
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "invalid_fabushi_bot",
            "Target bot_user_id is a standard or coding-agent bot, not a local-archiveable Fabushi Bot",
        );
    }

    let owned_by_caller = bot_reg
        .as_ref()
        .is_some_and(|b| b.owner_user_id == auth.user_id.0 as i64)
        || state
            .fabushi_bots
            .get_by_user_id(req.bot_user_id)
            .is_some_and(|inst| inst.settings().owner_user_id == auth.user_id.0 as i64);
    let bot_is_member = crate::routes::hermes::is_bot_member_of_chat(&state, bot_uid.0, chat_id);
    if !is_official_default && !owned_by_caller && !bot_is_member {
        return err_resp(
            StatusCode::FORBIDDEN,
            "bot_not_authorized_in_chat",
            "Caller is not authorized to archive a reply for this bot in this chat",
        );
    }

    let to_peer = if chat.chat_type == 0 {
        PeerId::User(auth.user_id)
    } else {
        PeerId::Chat(chat_id)
    };
    let indexed_text = extract_message_content_text(&content);
    let mut item = MessageItem::new(MsgId(0), chat_id, bot_uid, to_peer, content);
    item.client_nonce = req.client_nonce;
    item.flags = MessageFlags {
        is_out: false,
        is_silent: req.silent,
        ..Default::default()
    };
    if let Some(reply_id) = req.reply_to_msg_id {
        item.reply_to = Some(ReplyHeader::new(MsgId(reply_id)));
    }
    if let Some(tid) = req.topic_id {
        item.topic_id = Some(TopicId(tid));
    }

    let pts_update = match state.message_pipeline.process_incoming_message_strict(item) {
        Ok(u) => u,
        Err(e) => return map_client_err(e),
    };
    let msg_id = match &pts_update.event {
        fabushi_proto::sync::UpdateEvent::NewMessage(m)
        | fabushi_proto::sync::UpdateEvent::EditMessage(m) => m.id,
        _ => MsgId(0),
    };
    let date_ms = state
        .db
        .get_message(chat_id, msg_id)
        .ok()
        .flatten()
        .map(|r| r.date_ms)
        .unwrap_or(pts_update.timestamp_ms);

    if pts_update.pts_count > 0 {
        state
            .search_indexer
            .index_message_nonblocking(SearchDocument::new(
                msg_id.0.to_string(),
                chat_id.0.to_string(),
                bot_uid.0.to_string(),
                date_ms,
                indexed_text.clone(),
                None,
            ));
        state.search_indexer.commit_nonblocking();
        let hm_doc_id = format!("{}:{}", chat_id.0, msg_id.0);
        state.hybrid_memory.index_message_or_file(
            &hm_doc_id,
            chat_id.0,
            "message",
            &indexed_text,
            vec![],
        );
        broadcast_chat_pts(&state, chat_id, pts_update.clone());
    }

    (
        StatusCode::OK,
        Json(ArchiveLocalBotReplyResponse {
            message_id: msg_id.0,
            pts: pts_update.pts,
            date_ms,
        }),
    )
        .into_response()
}
