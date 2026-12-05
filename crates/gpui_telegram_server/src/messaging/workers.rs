use crate::db::ServerDatabase;
use crate::db::im_parity_store::ScheduledMessageRecord;
use crate::messaging::permissions::{
    check_channel_post_allowed, check_content_restrictions, check_forum_topic_post_allowed,
    content_media_type, effective_member_restrictions,
};
use crate::messaging::pipeline::MessagePipeline;
use crate::search::schema::SearchDocument;
use crate::search::tantivy_indexer::TantivyIndexer;
use crate::ws::gateway_hub::GatewayHub;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_core::types::{ChatId, MessageFlags, MsgId, PeerId, TopicId, UserId};
use gpui_telegram_proto::message::{MessageContent, MessageItem, ReplyHeader, ReplyMarkup};
use gpui_telegram_proto::sync::{PtsUpdate, UpdateEvent};
use gpui_telegram_proto::ws::WsServerFrame;

pub fn deliver_scheduled_row(
    db: &ServerDatabase,
    pipeline: &MessagePipeline,
    hub: &GatewayHub,
    search_indexer: Option<&TantivyIndexer>,
    row: &ScheduledMessageRecord,
) -> Result<Option<(MsgId, u64)>> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let chat_id = ChatId(row.chat_id);
    let sender_id = UserId(row.sender_id);
    let Some(chat) = db.get_chat(chat_id)? else {
        let _ = db.cancel_scheduled_message(row.scheduled_id);
        return Ok(None);
    };
    let member_opt = db.get_chat_member(chat_id, sender_id)?;
    let is_creator = chat.creator_id == sender_id;
    if !is_creator {
        match member_opt {
            Some(ref m) if !ServerDatabase::is_inactive_member_role(&m.role) => {}
            _ => {
                let _ = db.cancel_scheduled_message(row.scheduled_id);
                return Ok(None);
            }
        }
    }
    let is_admin = is_creator
        || member_opt
            .as_ref()
            .is_some_and(|m| ServerDatabase::is_admin_member_role(&m.role));

    let content: MessageContent = serde_json::from_str(&row.content_json)
        .map_err(|e| TelegramError::Serialization(e.to_string()))?;

    if matches!(chat.chat_type, 0 | 4) {
        if let Ok(members) = db.get_chat_members(chat_id) {
            for peer_uid in members {
                if peer_uid != sender_id {
                    if db.is_user_blocked(peer_uid, sender_id).unwrap_or(false)
                        || db.is_user_blocked(sender_id, peer_uid).unwrap_or(false)
                    {
                        let _ = db.cancel_scheduled_message(row.scheduled_id);
                        return Ok(None);
                    }
                    if chat.chat_type == 0
                        && !db
                            .get_user(peer_uid)
                            .ok()
                            .flatten()
                            .is_some_and(|u| u.is_bot)
                    {
                        if !crate::routes::privacy::evaluate_privacy_rule(
                            db,
                            peer_uid,
                            sender_id,
                            crate::routes::privacy::PrivacyCategory::Messages,
                        ) {
                            let _ = db.cancel_scheduled_message(row.scheduled_id);
                            return Ok(None);
                        }
                        if matches!(
                            content,
                            MessageContent::Voice(_) | MessageContent::VideoNote(_)
                        ) && !crate::routes::privacy::evaluate_privacy_rule(
                            db,
                            peer_uid,
                            sender_id,
                            crate::routes::privacy::PrivacyCategory::VoiceMessages,
                        ) {
                            let _ = db.cancel_scheduled_message(row.scheduled_id);
                            return Ok(None);
                        }
                    }
                }
            }
        }
    }

    let restrictions =
        effective_member_restrictions(db, &chat, member_opt.as_ref(), is_admin, now_ms);
    if check_content_restrictions(restrictions, &content).is_err()
        || check_channel_post_allowed(&chat, sender_id, member_opt.as_ref(), is_admin).is_err()
        || check_forum_topic_post_allowed(db, chat_id, row.topic_id.map(TopicId), is_admin).is_err()
    {
        let _ = db.cancel_scheduled_message(row.scheduled_id);
        return Ok(None);
    }

    if let Err(retry_after) =
        crate::messaging::permissions::check_slowmode(db, &chat, sender_id, is_admin, now_ms)
    {
        let defer_to = now_ms + (retry_after.max(1) as i64) * 1000;
        let _ = db.defer_scheduled_message(row.scheduled_id, defer_to);
        return Ok(None);
    }

    let to_peer = if chat.chat_type == 0 {
        PeerId::User(sender_id)
    } else {
        PeerId::Chat(chat_id)
    };
    let mut item = MessageItem::new(MsgId(0), chat_id, sender_id, to_peer, content.clone());
    item.topic_id = row.topic_id.map(TopicId);
    item.flags = MessageFlags {
        is_out: true,
        is_silent: row.silent,
        ..Default::default()
    };
    item.grouped_id = row.grouped_id;
    item.media_spoiler = row.media_spoiler;
    item.invert_caption = row.invert_caption;
    item.ttl_seconds = row.ttl_seconds;
    if let Some(ref rm_raw) = row.reply_markup_json {
        item.reply_markup = serde_json::from_str::<ReplyMarkup>(rm_raw).ok();
    }
    if let Some(ref ikb_raw) = row.inline_keyboard_json {
        item.inline_keyboard = serde_json::from_str(ikb_raw).ok();
    }
    if let Some(r_mid) = row.reply_to_msg_id {
        let mut rh = ReplyHeader::new(MsgId(r_mid));
        rh.reply_to_peer_id = row.reply_to_chat_id.map(|c| PeerId::Chat(ChatId(c)));
        rh.quote_text = row.quote_text.clone();
        item.reply_to = Some(rh);
    }

    let pts_update = pipeline.process_incoming_message_strict(item)?;
    let msg_id = match &pts_update.event {
        UpdateEvent::NewMessage(m) | UpdateEvent::EditMessage(m) => m.id,
        _ => MsgId(0),
    };
    if row.inline_keyboard_json.is_some() {
        let _ = db.save_message_extras(chat_id, msg_id, row.inline_keyboard_json.as_deref(), None);
    }
    let next_sched = row
        .schedule_repeat_period
        .filter(|&p| p > 0)
        .map(|p| now_ms + p * 1000);
    db.complete_scheduled_message(row.scheduled_id, msg_id.0, next_sched)?;

    if pts_update.pts_count > 0 {
        if !matches!(content, MessageContent::Encrypted(_)) {
            if let Some(indexer) = search_indexer {
                let preview = crate::server::extract_message_content_text(&content);
                if !preview.is_empty() {
                    indexer.index_message_nonblocking(SearchDocument::new(
                        msg_id.0.to_string(),
                        chat_id.0.to_string(),
                        sender_id.0.to_string(),
                        pts_update.timestamp_ms,
                        preview,
                        content_media_type(&content).map(str::to_string),
                    ));
                    indexer.commit_nonblocking();
                }
            }
        }
        hub.broadcast_to_chat_and_members(
            chat_id,
            None,
            WsServerFrame::PtsPush(pts_update.clone()),
        );
    }

    Ok(Some((msg_id, pts_update.pts)))
}

pub async fn dispatch_due_scheduled_messages(
    db: &ServerDatabase,
    pipeline: &MessagePipeline,
    hub: &GatewayHub,
    search_indexer: Option<&TantivyIndexer>,
) -> usize {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let Ok(due) = db.claim_due_scheduled_messages(now_ms, 50) else {
        return 0;
    };
    let mut delivered = 0usize;
    for row in due {
        if matches!(
            deliver_scheduled_row(db, pipeline, hub, search_indexer, &row),
            Ok(Some(_))
        ) {
            delivered += 1;
        }
    }
    delivered
}

pub async fn dispatch_send_when_online_for_user(
    db: &ServerDatabase,
    pipeline: &MessagePipeline,
    hub: &GatewayHub,
    search_indexer: Option<&TantivyIndexer>,
    recipient_id: UserId,
) -> usize {
    let Ok(due) = db.claim_send_when_online_for_recipient(recipient_id) else {
        return 0;
    };
    let mut delivered = 0usize;
    for row in due {
        if matches!(
            deliver_scheduled_row(db, pipeline, hub, search_indexer, &row),
            Ok(Some(_))
        ) {
            delivered += 1;
        }
    }
    delivered
}

pub async fn auto_close_due_polls(db: &ServerDatabase, hub: &GatewayHub) -> usize {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let Ok(closed) = db.close_due_polls_atomic(now_ms) else {
        return 0;
    };
    let count = closed.len();
    for (chat_id, msg_id, pts, poll) in closed {
        let update = PtsUpdate::new(
            chat_id,
            pts,
            1,
            UpdateEvent::PollUpdated {
                chat_id,
                message_id: msg_id,
                poll,
            },
            now_ms,
        );
        hub.broadcast_to_chat_and_members(chat_id, None, WsServerFrame::PtsPush(update));
    }
    count
}

pub async fn cleanup_expired_stories(db: &ServerDatabase) -> usize {
    let now_ms = chrono::Utc::now().timestamp_millis();
    db.cleanup_expired_stories(now_ms).unwrap_or(0)
}
