use crate::db::rich_store::next_pts_in_tx;
use crate::db::schema::{ChatRecord, MessageRecord, UserRecord};
use crate::db::{ServerDatabase, SqliteResultExt};
use fabushi_core::error::{Result, TelegramError};
use fabushi_core::types::{ChatFlags, ChatId, MessageId, MsgId, TopicId, UserId};
use fabushi_proto::cards::{PollCard, TodoCard, TodoItem};
use fabushi_proto::message::MessageContent;
use fabushi_proto::sync::UpdateEvent;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub const MIGRATION_V46_M2_IM_CORE: &str = r#"
CREATE TABLE IF NOT EXISTS scheduled_messages (
    scheduled_id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    sender_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    topic_id INTEGER,
    content_json TEXT NOT NULL,
    entities_json TEXT NOT NULL DEFAULT '[]',
    reply_to_msg_id INTEGER,
    reply_to_chat_id INTEGER,
    quote_text TEXT,
    quote_entities_json TEXT,
    silent INTEGER NOT NULL DEFAULT 0,
    reply_markup_json TEXT,
    inline_keyboard_json TEXT,
    grouped_id INTEGER,
    media_spoiler INTEGER NOT NULL DEFAULT 0,
    invert_caption INTEGER NOT NULL DEFAULT 0,
    ttl_seconds INTEGER,
    scheduled_at_ms INTEGER NOT NULL,
    send_when_online INTEGER NOT NULL DEFAULT 0,
    schedule_repeat_period INTEGER,
    status TEXT NOT NULL DEFAULT 'pending',
    delivered_message_id INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_scheduled_due ON scheduled_messages(status, scheduled_at_ms ASC);
CREATE INDEX IF NOT EXISTS idx_scheduled_chat_sender ON scheduled_messages(chat_id, sender_id, status);
CREATE INDEX IF NOT EXISTS idx_scheduled_online ON scheduled_messages(status, send_when_online, chat_id);

CREATE TABLE IF NOT EXISTS message_hidden_for_user (
    user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL,
    hidden_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, chat_id, message_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_hidden_user_chat ON message_hidden_for_user(user_id, chat_id, message_id);

CREATE TABLE IF NOT EXISTS chat_join_requests (
    request_id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    invite_id TEXT REFERENCES chat_invites(invite_id) ON DELETE SET NULL,
    bio TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    decided_by INTEGER REFERENCES users(user_id),
    created_at_ms INTEGER NOT NULL,
    decided_at_ms INTEGER,
    UNIQUE (chat_id, user_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_join_requests_chat_status ON chat_join_requests(chat_id, status, created_at_ms DESC);

ALTER TABLE chats ADD COLUMN default_banned_rights INTEGER NOT NULL DEFAULT 0;
CREATE INDEX IF NOT EXISTS idx_messages_chat_sender_date ON messages(chat_id, sender_id, date_ms DESC);

CREATE TABLE IF NOT EXISTS channel_discussion_mirrors (
    channel_chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    channel_msg_id INTEGER NOT NULL,
    discussion_chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    discussion_msg_id INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (channel_chat_id, channel_msg_id)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_channel_mirrors_disc ON channel_discussion_mirrors(discussion_chat_id, discussion_msg_id);

CREATE TABLE IF NOT EXISTS chat_admin_log (
    entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    actor_user_id INTEGER NOT NULL REFERENCES users(user_id),
    action TEXT NOT NULL,
    target_user_id INTEGER,
    target_message_id INTEGER,
    before_json TEXT,
    after_json TEXT,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_admin_log_chat_time ON chat_admin_log(chat_id, created_at_ms DESC, entry_id DESC);
CREATE INDEX IF NOT EXISTS idx_admin_log_filter ON chat_admin_log(chat_id, action, actor_user_id);

CREATE TABLE IF NOT EXISTS chat_boosts (
    boost_id TEXT PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    slot_id INTEGER NOT NULL DEFAULT 1,
    multiplier INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_chat_boosts_chat_exp ON chat_boosts(chat_id, expires_at_ms);
CREATE INDEX IF NOT EXISTS idx_chat_boosts_user ON chat_boosts(user_id, chat_id);

ALTER TABLE messages ADD COLUMN grouped_id INTEGER;
ALTER TABLE messages ADD COLUMN media_spoiler INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN invert_caption INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN ttl_seconds INTEGER;
ALTER TABLE messages ADD COLUMN reply_markup_json TEXT;
ALTER TABLE messages ADD COLUMN via_bot_id INTEGER;
CREATE INDEX IF NOT EXISTS idx_messages_chat_grouped ON messages(chat_id, grouped_id) WHERE grouped_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS message_todo_meta (
    chat_id INTEGER NOT NULL REFERENCES chats(chat_id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL,
    creator_id INTEGER NOT NULL REFERENCES users(user_id),
    others_can_append INTEGER NOT NULL DEFAULT 0,
    others_can_complete INTEGER NOT NULL DEFAULT 0,
    item_completers_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (chat_id, message_id)
) STRICT;

ALTER TABLE polls ADD COLUMN shuffle_options INTEGER NOT NULL DEFAULT 0;
ALTER TABLE polls ADD COLUMN revoting_disabled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE polls ADD COLUMN open_answers INTEGER NOT NULL DEFAULT 0;
ALTER TABLE polls ADD COLUMN hide_results_until_close INTEGER NOT NULL DEFAULT 0;
ALTER TABLE polls ADD COLUMN close_date_ms INTEGER;
ALTER TABLE polls ADD COLUMN solution_entities_json TEXT NOT NULL DEFAULT '[]';
CREATE INDEX IF NOT EXISTS idx_polls_close_due ON polls(is_closed, close_date_ms) WHERE is_closed = 0 AND close_date_ms IS NOT NULL;

CREATE TABLE IF NOT EXISTS saved_message_tags (
    user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    tag TEXT NOT NULL,
    title TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, chat_id, message_id, tag)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_saved_tags_user_tag ON saved_message_tags(user_id, tag);

ALTER TABLE user_chat_settings ADD COLUMN marked_unread INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS moderation_reports (
    report_id TEXT PRIMARY KEY,
    reporter_user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    target_type TEXT NOT NULL,
    target_chat_id INTEGER,
    target_user_id INTEGER,
    target_message_id INTEGER,
    reason TEXT NOT NULL,
    comment TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_moderation_reports_reporter ON moderation_reports(reporter_user_id, created_at_ms DESC);

ALTER TABLE gifs_catalog ADD COLUMN file_id TEXT;
ALTER TABLE users ADD COLUMN last_seen_ms INTEGER;

CREATE TABLE IF NOT EXISTS secret_chats (
    chat_id INTEGER PRIMARY KEY REFERENCES chats(chat_id) ON DELETE CASCADE,
    initiator_user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    recipient_user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    initiator_device_id TEXT NOT NULL DEFAULT '',
    recipient_device_id TEXT,
    state TEXT NOT NULL DEFAULT 'requested',
    initiator_public_key_b64 TEXT NOT NULL,
    recipient_public_key_b64 TEXT,
    key_fingerprint TEXT,
    rekey_generation INTEGER NOT NULL DEFAULT 1,
    ttl_seconds INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    destroyed_at_ms INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS idx_secret_chats_users ON secret_chats(initiator_user_id, recipient_user_id, state);
"#;

pub const MESSAGE_SELECT_COLS: &str = r#"chat_id, message_id, sender_id, to_peer_raw, topic_id,
    reply_to_id, pts, date_ms, content_json, media_type,
    flags_bitmask, client_nonce, edit_date_ms, deleted_at_ms,
    reply_to_json, forward_info_json, reactions_json,
    grouped_id, media_spoiler, invert_caption, ttl_seconds, reply_markup_json, via_bot_id, effect_id"#;

pub fn map_message_record_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        chat_id: ChatId(row.get(0)?),
        message_id: MsgId(row.get(1)?),
        sender_id: UserId(row.get::<_, i64>(2)? as u64),
        to_peer_raw: row.get::<_, i64>(3)? as u64,
        topic_id: row.get::<_, Option<i64>>(4)?.map(TopicId),
        reply_to_id: row.get::<_, Option<i64>>(5)?.map(MsgId),
        pts: row.get::<_, i64>(6)? as u64,
        date_ms: row.get(7)?,
        content_json: row.get(8)?,
        media_type: row.get(9)?,
        flags_bitmask: row.get::<_, i64>(10)? as u32,
        client_nonce: row.get::<_, Option<i64>>(11)?.map(|n| n as u64),
        edit_date_ms: row.get(12)?,
        deleted_at_ms: row.get(13)?,
        reply_to_json: row.get(14)?,
        forward_info_json: row.get(15)?,
        reactions_json: row.get(16)?,
        grouped_id: row.get(17)?,
        media_spoiler: row.get::<_, i64>(18).unwrap_or(0) != 0,
        invert_caption: row.get::<_, i64>(19).unwrap_or(0) != 0,
        ttl_seconds: row
            .get::<_, Option<i64>>(20)?
            .and_then(|v| (v > 0).then_some(v as u32)),
        reply_markup_json: row.get(21)?,
        via_bot_id: row.get(22)?,
        effect_id: row.get(23)?,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledMessageRecord {
    pub scheduled_id: i64,
    pub chat_id: i64,
    pub sender_id: u64,
    pub topic_id: Option<i64>,
    pub content_json: String,
    pub entities_json: String,
    pub reply_to_msg_id: Option<i64>,
    pub reply_to_chat_id: Option<i64>,
    pub quote_text: Option<String>,
    pub quote_entities_json: Option<String>,
    pub silent: bool,
    pub reply_markup_json: Option<String>,
    pub inline_keyboard_json: Option<String>,
    pub grouped_id: Option<i64>,
    pub media_spoiler: bool,
    pub invert_caption: bool,
    pub ttl_seconds: Option<u32>,
    pub scheduled_at_ms: i64,
    pub send_when_online: bool,
    pub schedule_repeat_period: Option<i64>,
    pub status: String,
    pub delivered_message_id: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct NewScheduledMessage {
    pub chat_id: ChatId,
    pub sender_id: UserId,
    pub topic_id: Option<i64>,
    pub content_json: String,
    pub entities_json: String,
    pub reply_to_msg_id: Option<i64>,
    pub reply_to_chat_id: Option<i64>,
    pub quote_text: Option<String>,
    pub quote_entities_json: Option<String>,
    pub silent: bool,
    pub reply_markup_json: Option<String>,
    pub inline_keyboard_json: Option<String>,
    pub grouped_id: Option<i64>,
    pub media_spoiler: bool,
    pub invert_caption: bool,
    pub ttl_seconds: Option<u32>,
    pub scheduled_at_ms: i64,
    pub send_when_online: bool,
    pub schedule_repeat_period: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatJoinRequestRecord {
    pub request_id: i64,
    pub chat_id: i64,
    pub user_id: u64,
    pub username: Option<String>,
    pub first_name: String,
    pub last_name: Option<String>,
    pub bio: Option<String>,
    pub invite_id: Option<String>,
    pub status: String,
    pub decided_by: Option<u64>,
    pub created_at_ms: i64,
    pub decided_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminLogEntryRecord {
    pub entry_id: i64,
    pub chat_id: i64,
    pub actor_user_id: u64,
    pub actor_name: String,
    pub action: String,
    pub target_user_id: Option<u64>,
    pub target_message_id: Option<i64>,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatBoostRecord {
    pub boost_id: String,
    pub chat_id: i64,
    pub user_id: u64,
    pub slot_id: u32,
    pub multiplier: u32,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoMetaRecord {
    pub chat_id: i64,
    pub message_id: i64,
    pub creator_id: u64,
    pub others_can_append: bool,
    pub others_can_complete: bool,
    pub item_completers: HashMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollVoterRecord {
    pub option_id: u8,
    pub user_id: u64,
    pub username: Option<String>,
    pub first_name: String,
    pub last_name: Option<String>,
    pub voted_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTagSummary {
    pub tag: String,
    pub emoji: String,
    pub title: Option<String>,
    pub count: usize,
    pub message_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretChatRecord {
    pub chat_id: i64,
    pub initiator_user_id: u64,
    pub recipient_user_id: u64,
    pub initiator_device_id: String,
    pub recipient_device_id: Option<String>,
    pub state: String,
    pub initiator_public_key_b64: String,
    pub recipient_public_key_b64: Option<String>,
    pub key_fingerprint: Option<String>,
    pub rekey_generation: u32,
    pub ttl_seconds: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub destroyed_at_ms: Option<i64>,
}

fn map_scheduled_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduledMessageRecord> {
    Ok(ScheduledMessageRecord {
        scheduled_id: r.get(0)?,
        chat_id: r.get(1)?,
        sender_id: r.get::<_, i64>(2)? as u64,
        topic_id: r.get(3)?,
        content_json: r.get(4)?,
        entities_json: r.get(5)?,
        reply_to_msg_id: r.get(6)?,
        reply_to_chat_id: r.get(7)?,
        quote_text: r.get(8)?,
        quote_entities_json: r.get(9)?,
        silent: r.get::<_, i64>(10)? != 0,
        reply_markup_json: r.get(11)?,
        inline_keyboard_json: r.get(12)?,
        grouped_id: r.get(13)?,
        media_spoiler: r.get::<_, i64>(14)? != 0,
        invert_caption: r.get::<_, i64>(15)? != 0,
        ttl_seconds: r
            .get::<_, Option<i64>>(16)?
            .and_then(|v| (v > 0).then_some(v as u32)),
        scheduled_at_ms: r.get(17)?,
        send_when_online: r.get::<_, i64>(18)? != 0,
        schedule_repeat_period: r.get(19)?,
        status: r.get(20)?,
        delivered_message_id: r.get(21)?,
        created_at_ms: r.get(22)?,
        updated_at_ms: r.get(23)?,
    })
}

const SCHED_COLS: &str = "scheduled_id, chat_id, sender_id, topic_id, content_json, entities_json, reply_to_msg_id, reply_to_chat_id, quote_text, quote_entities_json, silent, reply_markup_json, inline_keyboard_json, grouped_id, media_spoiler, invert_caption, ttl_seconds, scheduled_at_ms, send_when_online, schedule_repeat_period, status, delivered_message_id, created_at_ms, updated_at_ms";

fn select_scheduled_by_id(conn: &rusqlite::Connection, scheduled_id: i64) -> rusqlite::Result<ScheduledMessageRecord> {
    static SQL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let sql = SQL.get_or_init(|| format!("SELECT {SCHED_COLS} FROM scheduled_messages WHERE scheduled_id = ?1"));
    conn.prepare_cached(sql)?.query_row(params![scheduled_id], map_scheduled_row)
}

fn select_scheduled_in_chat(conn: &rusqlite::Connection, chat_id: i64, scheduled_id: i64) -> rusqlite::Result<ScheduledMessageRecord> {
    static SQL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let sql = SQL.get_or_init(|| format!("SELECT {SCHED_COLS} FROM scheduled_messages WHERE chat_id = ?1 AND scheduled_id = ?2"));
    conn.prepare_cached(sql)?.query_row(params![chat_id, scheduled_id], map_scheduled_row)
}

fn select_secret_chat_by_id(conn: &rusqlite::Connection, chat_id: i64) -> rusqlite::Result<SecretChatRecord> {
    static SQL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let sql = SQL.get_or_init(|| format!("SELECT {SECRET_CHAT_COLS} FROM secret_chats WHERE chat_id = ?1"));
    conn.prepare_cached(sql)?.query_row(params![chat_id], map_secret_chat_row)
}

impl ServerDatabase {
    // --- Area 1: Scheduled Messages ---

    pub fn count_pending_scheduled_messages(&self, chat_id: ChatId) -> Result<i64> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM scheduled_messages WHERE chat_id = ?1 AND status = 'pending'",
                params![chat_id.0],
                |r| r.get(0),
            )
            .map_db()
        })
    }

    pub fn enqueue_scheduled_message(
        &self,
        msg: &NewScheduledMessage,
    ) -> Result<ScheduledMessageRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO scheduled_messages (
                    chat_id, sender_id, topic_id, content_json, entities_json,
                    reply_to_msg_id, reply_to_chat_id, quote_text, quote_entities_json,
                    silent, reply_markup_json, inline_keyboard_json, grouped_id,
                    media_spoiler, invert_caption, ttl_seconds,
                    scheduled_at_ms, send_when_online, schedule_repeat_period,
                    status, delivered_message_id, created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, 'pending', NULL, ?20, ?20)"#,
                params![
                    msg.chat_id.0, msg.sender_id.0 as i64, msg.topic_id, msg.content_json, msg.entities_json,
                    msg.reply_to_msg_id, msg.reply_to_chat_id, msg.quote_text, msg.quote_entities_json,
                    msg.silent as i64, msg.reply_markup_json, msg.inline_keyboard_json, msg.grouped_id,
                    msg.media_spoiler as i64, msg.invert_caption as i64, msg.ttl_seconds.map(|v| v as i64),
                    msg.scheduled_at_ms, msg.send_when_online as i64, msg.schedule_repeat_period, now_ms,
                ],
            ).map_db()?;
            let sid = conn.last_insert_rowid();
            select_scheduled_by_id(conn, sid).map_db()
        })
    }

    pub fn list_scheduled_messages(
        &self,
        chat_id: ChatId,
        sender_filter: Option<UserId>,
    ) -> Result<Vec<ScheduledMessageRecord>> {
        self.pool.with_reader(|conn| {
            let q = format!(
                "SELECT {SCHED_COLS} FROM scheduled_messages WHERE chat_id = ?1 AND status = 'pending' AND (?2 IS NULL OR sender_id = ?2) ORDER BY scheduled_at_ms ASC, scheduled_id ASC"
            );
            let mut stmt = conn.prepare(&q).map_db()?;
            let rows = stmt.query_map(params![chat_id.0, sender_filter.map(|u| u.0 as i64)], map_scheduled_row)
                .map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn get_scheduled_message(
        &self,
        chat_id: ChatId,
        scheduled_id: i64,
    ) -> Result<Option<ScheduledMessageRecord>> {
        self.pool.with_reader(|conn| {
            select_scheduled_in_chat(conn, chat_id.0, scheduled_id).optional().map_db()
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_scheduled_message(
        &self,
        chat_id: ChatId,
        scheduled_id: i64,
        content_json: Option<&str>,
        entities_json: Option<&str>,
        scheduled_at_ms: Option<i64>,
        send_when_online: Option<bool>,
        schedule_repeat_period: Option<Option<i64>>,
        silent: Option<bool>,
    ) -> Result<Option<ScheduledMessageRecord>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let mut sets = vec!["updated_at_ms = ?1".to_string()];
            let mut vals: Vec<rusqlite::types::Value> = vec![now_ms.into()];
            if let Some(c) = content_json {
                vals.push(c.to_string().into());
                sets.push(format!("content_json = ?{}", vals.len()));
            }
            if let Some(e) = entities_json {
                vals.push(e.to_string().into());
                sets.push(format!("entities_json = ?{}", vals.len()));
            }
            if let Some(ts) = scheduled_at_ms {
                vals.push(ts.into());
                sets.push(format!("scheduled_at_ms = ?{}", vals.len()));
            }
            if let Some(swo) = send_when_online {
                vals.push((swo as i64).into());
                sets.push(format!("send_when_online = ?{}", vals.len()));
            }
            if let Some(rep) = schedule_repeat_period {
                vals.push(rep.map(Into::into).unwrap_or(rusqlite::types::Value::Null));
                sets.push(format!("schedule_repeat_period = ?{}", vals.len()));
            }
            if let Some(s) = silent { vals.push((s as i64).into()); sets.push(format!("silent = ?{}", vals.len())); }
            vals.push(chat_id.0.into());
            let cid_idx = vals.len();
            vals.push(scheduled_id.into());
            let sid_idx = vals.len();
            let sql = format!(
                "UPDATE scheduled_messages SET {} WHERE chat_id = ?{} AND scheduled_id = ?{} AND status = 'pending'",
                sets.join(", "),
                cid_idx,
                sid_idx
            );
            let n = tx.execute(&sql, rusqlite::params_from_iter(vals)).map_db()?;
            if n == 0 { return Ok(None); }
            select_scheduled_in_chat(tx, chat_id.0, scheduled_id).optional().map_db()
        })
    }

    pub fn delete_scheduled_message(&self, chat_id: ChatId, scheduled_id: i64) -> Result<bool> {
        self.pool.with_conn(|conn| {
            let n = conn.execute(
                    "DELETE FROM scheduled_messages WHERE chat_id = ?1 AND scheduled_id = ?2 AND status = 'pending'",
                    params![chat_id.0, scheduled_id],
                ).map_db()?;
            Ok(n > 0)
        })
    }

    pub fn claim_due_scheduled_messages(
        &self,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<ScheduledMessageRecord>> {
        self.pool.with_transaction(|tx| {
            let q = format!(
                "SELECT {SCHED_COLS} FROM scheduled_messages WHERE status = 'pending' AND send_when_online = 0 AND scheduled_at_ms <= ?1 ORDER BY scheduled_at_ms ASC, scheduled_id ASC LIMIT ?2"
            );
            let rows = {
                let mut stmt = tx.prepare(&q).map_db()?;
                let mapped = stmt.query_map(params![now_ms, limit as i64], map_scheduled_row).map_db()?;
                mapped.collect::<std::result::Result<Vec<_>, _>>().map_db()?
            };
            for row in &rows {
                tx.execute(
                    "UPDATE scheduled_messages SET status = 'delivering', updated_at_ms = ?1 WHERE scheduled_id = ?2 AND status = 'pending'",
                    params![now_ms, row.scheduled_id],
                ).map_db()?;
            }
            Ok(rows)
        })
    }

    pub fn claim_single_scheduled_message(
        &self,
        chat_id: ChatId,
        scheduled_id: i64,
    ) -> Result<Option<ScheduledMessageRecord>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let n = tx.execute(
                    "UPDATE scheduled_messages SET status = 'delivering', updated_at_ms = ?1 WHERE chat_id = ?2 AND scheduled_id = ?3 AND status = 'pending'",
                    params![now_ms, chat_id.0, scheduled_id],
                ).map_db()?;
            if n == 0 { return Ok(None); }
            select_scheduled_by_id(tx, scheduled_id).optional().map_db()
        })
    }

    pub fn claim_send_when_online_for_recipient(
        &self,
        recipient_id: UserId,
    ) -> Result<Vec<ScheduledMessageRecord>> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let q = format!(
                "SELECT sm.{cols} FROM scheduled_messages sm
                 JOIN chats c ON c.chat_id = sm.chat_id
                 JOIN chat_members cm ON cm.chat_id = sm.chat_id AND cm.user_id = ?1 AND LOWER(TRIM(cm.role)) NOT IN ('kicked', 'banned', 'left')
                 WHERE sm.status = 'pending' AND sm.send_when_online = 1 AND c.chat_type = 0 AND sm.sender_id != ?1
                 ORDER BY sm.created_at_ms ASC LIMIT 100",
                cols = SCHED_COLS.replace(", ", ", sm.")
            );
            let rows = {
                let mut stmt = tx.prepare(&q).map_db()?;
                let mapped = stmt.query_map(params![recipient_id.0 as i64], map_scheduled_row).map_db()?;
                mapped.collect::<std::result::Result<Vec<_>, _>>().map_db()?
            };
            for row in &rows {
                tx.execute(
                    "UPDATE scheduled_messages SET status = 'delivering', updated_at_ms = ?1 WHERE scheduled_id = ?2 AND status = 'pending'",
                    params![now_ms, row.scheduled_id],
                ).map_db()?;
            }
            Ok(rows)
        })
    }

    pub fn complete_scheduled_message(
        &self,
        scheduled_id: i64,
        delivered_message_id: i64,
        next_scheduled_at_ms: Option<i64>,
    ) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            if let Some(next_ts) = next_scheduled_at_ms {
                conn.execute(
                    "UPDATE scheduled_messages SET status = 'pending', scheduled_at_ms = ?1, delivered_message_id = ?2, updated_at_ms = ?3 WHERE scheduled_id = ?4",
                    params![next_ts, delivered_message_id, now_ms, scheduled_id],
                ).map_db()?;
            } else {
                conn.execute(
                    "UPDATE scheduled_messages SET status = 'sent', delivered_message_id = ?1, updated_at_ms = ?2 WHERE scheduled_id = ?3",
                    params![delivered_message_id, now_ms, scheduled_id],
                ).map_db()?;
            }
            Ok(())
        })
    }

    pub fn cancel_scheduled_message(&self, scheduled_id: i64) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET status = 'cancelled', updated_at_ms = ?1 WHERE scheduled_id = ?2",
                params![now_ms, scheduled_id],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn defer_scheduled_message(
        &self,
        scheduled_id: i64,
        next_scheduled_at_ms: i64,
    ) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET status = 'pending', scheduled_at_ms = ?1, updated_at_ms = ?2 WHERE scheduled_id = ?3",
                params![next_scheduled_at_ms, now_ms, scheduled_id],
            ).map_db()?;
            Ok(())
        })
    }

    // --- Area 2: Per-User Delete For Me ---

    pub fn hide_messages_for_user(
        &self,
        user_id: UserId,
        chat_id: ChatId,
        message_ids: &[MsgId],
        now_ms: i64,
    ) -> Result<usize> {
        self.pool.with_transaction(|tx| {
            let mut count = 0usize;
            for &mid in message_ids {
                count += tx.execute(
                        "INSERT OR IGNORE INTO message_hidden_for_user (user_id, chat_id, message_id, hidden_at_ms) VALUES (?1, ?2, ?3, ?4)",
                        params![user_id.0 as i64, chat_id.0, mid.0, now_ms],
                    ).map_db()?;
            }
            Ok(count)
        })
    }

    pub fn is_message_hidden_for_user(
        &self,
        user_id: UserId,
        chat_id: ChatId,
        message_id: MsgId,
    ) -> Result<bool> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM message_hidden_for_user WHERE user_id = ?1 AND chat_id = ?2 AND message_id = ?3)",
                params![user_id.0 as i64, chat_id.0, message_id.0],
                |r| r.get(0),
            ).map_db()
        })
    }
}

impl ServerDatabase {
    // --- Area 3: Join Requests Approval Queue ---

    pub fn list_chat_join_requests(
        &self,
        chat_id: ChatId,
        status_filter: Option<&str>,
    ) -> Result<Vec<ChatJoinRequestRecord>> {
        self.pool.with_reader(|conn| {
            let status_clean = status_filter.map(|s| s.trim().to_ascii_lowercase());
            let use_filter = status_clean.as_deref().filter(|s| !s.is_empty() && *s != "all");
            let mut stmt = conn.prepare_cached(
                    r#"SELECT jr.request_id, jr.chat_id, jr.user_id, u.username, COALESCE(u.first_name, 'User'),
                              u.last_name, COALESCE(jr.bio, u.bio), jr.invite_id, jr.status, jr.decided_by,
                              jr.created_at_ms, jr.decided_at_ms
                       FROM chat_join_requests jr
                       LEFT JOIN users u ON u.user_id = jr.user_id
                       WHERE jr.chat_id = ?1 AND (?2 IS NULL OR jr.status = ?2)
                       ORDER BY jr.created_at_ms DESC, jr.request_id DESC"#,
                ).map_db()?;
            let rows = stmt.query_map(params![chat_id.0, use_filter], |r| {
                    Ok(ChatJoinRequestRecord {
                        request_id: r.get(0)?,
                        chat_id: r.get(1)?,
                        user_id: r.get::<_, i64>(2)? as u64,
                        username: r.get(3)?,
                        first_name: r.get(4)?,
                        last_name: r.get(5)?,
                        bio: r.get(6)?,
                        invite_id: r.get(7)?,
                        status: r.get(8)?,
                        decided_by: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                        created_at_ms: r.get(10)?,
                        decided_at_ms: r.get(11)?,
                    })
                }).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn approve_chat_join_request(
        &self,
        chat_id: ChatId,
        user_id: UserId,
        decided_by: UserId,
    ) -> Result<ChatJoinRequestRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let req_row: Option<(i64, Option<String>, String)> = tx.query_row(
                    "SELECT request_id, invite_id, status FROM chat_join_requests WHERE chat_id = ?1 AND user_id = ?2",
                    params![chat_id.0, user_id.0 as i64],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).optional().map_db()?;
            let (_req_id, invite_id, status) = req_row
                .ok_or_else(|| TelegramError::NotFound("Join request not found".into()))?;
            if status != "pending" {
                return Err(TelegramError::NotFound("Join request is no longer pending".into()));
            }
            if let Some(ref inv_id) = invite_id {
                let inv_row: Option<(Option<i64>, i64, Option<i64>, i64)> = tx.query_row(
                        "SELECT usage_limit, usage_count, expire_date_ms, is_revoked FROM chat_invites WHERE invite_id = ?1",
                        params![inv_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    ).optional().map_db()?;
                if let Some((limit, count, exp, revoked)) = inv_row {
                    if revoked != 0 {
                        return Err(TelegramError::Validation("Linked invite link has been revoked".into()));
                    }
                    if let Some(e) = exp {
                        if e <= now_ms {
                            return Err(TelegramError::Validation("Linked invite link has expired".into()));
                        }
                    }
                    if let Some(lim) = limit {
                        if count >= lim {
                            return Err(TelegramError::Validation("Linked invite usage limit reached".into()));
                        }
                    }
                }
            }
            tx.execute(
                r#"INSERT INTO chat_members (chat_id, user_id, role, permissions_bitmask, admin_title, admin_rights, banned_rights, until_date_ms, joined_at_ms, invited_by, updated_at_ms)
                   VALUES (?1, ?2, 'member', 65535, NULL, 0, 0, NULL, ?3, ?4, ?3)
                   ON CONFLICT(chat_id, user_id) DO UPDATE SET
                       role = 'member', banned_rights = 0, until_date_ms = NULL, updated_at_ms = excluded.updated_at_ms"#,
                params![chat_id.0, user_id.0 as i64, now_ms, decided_by.0 as i64],
            ).map_db()?;
            if let Some(ref inv_id) = invite_id {
                tx.execute(
                    "UPDATE chat_invites SET usage_count = usage_count + 1 WHERE invite_id = ?1",
                    params![inv_id],
                ).map_db()?;
            }
            tx.execute(
                "UPDATE chat_join_requests SET status = 'approved', decided_by = ?1, decided_at_ms = ?2 WHERE chat_id = ?3 AND user_id = ?4",
                params![decided_by.0 as i64, now_ms, chat_id.0, user_id.0 as i64],
            ).map_db()?;
            tx.query_row(
                r#"SELECT jr.request_id, jr.chat_id, jr.user_id, u.username, COALESCE(u.first_name, 'User'),
                          u.last_name, COALESCE(jr.bio, u.bio), jr.invite_id, jr.status, jr.decided_by,
                          jr.created_at_ms, jr.decided_at_ms
                   FROM chat_join_requests jr LEFT JOIN users u ON u.user_id = jr.user_id
                   WHERE jr.chat_id = ?1 AND jr.user_id = ?2"#,
                params![chat_id.0, user_id.0 as i64],
                |r| {
                    Ok(ChatJoinRequestRecord {
                        request_id: r.get(0)?,
                        chat_id: r.get(1)?,
                        user_id: r.get::<_, i64>(2)? as u64,
                        username: r.get(3)?,
                        first_name: r.get(4)?,
                        last_name: r.get(5)?,
                        bio: r.get(6)?,
                        invite_id: r.get(7)?,
                        status: r.get(8)?,
                        decided_by: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                        created_at_ms: r.get(10)?,
                        decided_at_ms: r.get(11)?,
                    })
                },
            ).map_db()
        })
    }

    pub fn decline_chat_join_request(
        &self,
        chat_id: ChatId,
        user_id: UserId,
        decided_by: UserId,
    ) -> Result<ChatJoinRequestRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let n = tx.execute(
                    "UPDATE chat_join_requests SET status = 'declined', decided_by = ?1, decided_at_ms = ?2 WHERE chat_id = ?3 AND user_id = ?4 AND status = 'pending'",
                    params![decided_by.0 as i64, now_ms, chat_id.0, user_id.0 as i64],
                ).map_db()?;
            if n == 0 { return Err(TelegramError::NotFound("Pending join request not found".into())); }
            tx.query_row(
                r#"SELECT jr.request_id, jr.chat_id, jr.user_id, u.username, COALESCE(u.first_name, 'User'),
                          u.last_name, COALESCE(jr.bio, u.bio), jr.invite_id, jr.status, jr.decided_by,
                          jr.created_at_ms, jr.decided_at_ms
                   FROM chat_join_requests jr LEFT JOIN users u ON u.user_id = jr.user_id
                   WHERE jr.chat_id = ?1 AND jr.user_id = ?2"#,
                params![chat_id.0, user_id.0 as i64],
                |r| {
                    Ok(ChatJoinRequestRecord {
                        request_id: r.get(0)?,
                        chat_id: r.get(1)?,
                        user_id: r.get::<_, i64>(2)? as u64,
                        username: r.get(3)?,
                        first_name: r.get(4)?,
                        last_name: r.get(5)?,
                        bio: r.get(6)?,
                        invite_id: r.get(7)?,
                        status: r.get(8)?,
                        decided_by: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                        created_at_ms: r.get(10)?,
                        decided_at_ms: r.get(11)?,
                    })
                },
            ).map_db()
        })
    }

    // --- Area 4: Permissions, Slow Mode, Linked Discussion & Ownership Transfer ---

    pub fn get_chat_default_banned_rights(&self, chat_id: ChatId) -> Result<u32> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT COALESCE(default_banned_rights, 0) FROM chats WHERE chat_id = ?1",
                params![chat_id.0],
                |r| Ok(r.get::<_, i64>(0)? as u32),
            )
            .optional()
            .map_db()
            .map(|o| o.unwrap_or(0))
        })
    }

    pub fn set_chat_default_banned_rights(&self, chat_id: ChatId, rights: u32) -> Result<u32> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE chats SET default_banned_rights = ?1, updated_at_ms = ?2 WHERE chat_id = ?3",
                params![rights as i64, now_ms, chat_id.0],
            ).map_db()?;
            Ok(rights)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_chat_extended_info(
        &self,
        chat_id: ChatId,
        title: Option<&str>,
        about: Option<&str>,
        photo_file_id: Option<&str>,
        is_forum: Option<bool>,
        slowmode_seconds: Option<u32>,
        linked_chat_id: Option<Option<ChatId>>,
        no_forwards: Option<bool>,
        default_banned_rights: Option<u32>,
    ) -> Result<ChatRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let cur_flags: i64 = tx
                .query_row(
                    "SELECT flags FROM chats WHERE chat_id = ?1",
                    params![chat_id.0],
                    |r| r.get(0),
                )
                .optional()
                .map_db()?
                .ok_or_else(|| TelegramError::NotFound("Chat not found".into()))?;
            let mut new_flags = cur_flags as u32;
            let mut flags_dirty = false;
            if let Some(nf) = no_forwards {
                if nf {
                    new_flags |= ChatFlags::BIT_NO_FORWARDS;
                } else {
                    new_flags &= !ChatFlags::BIT_NO_FORWARDS;
                }
                flags_dirty = true;
            }
            if let Some(sm) = slowmode_seconds {
                if sm > 0 {
                    new_flags |= ChatFlags::BIT_SLOWMODE_ENABLED;
                } else {
                    new_flags &= !ChatFlags::BIT_SLOWMODE_ENABLED;
                }
                flags_dirty = true;
            }
            let mut sets = vec!["updated_at_ms = ?1".to_string()];
            let mut vals: Vec<rusqlite::types::Value> = vec![now_ms.into()];
            if let Some(t) = title {
                vals.push(t.to_string().into());
                sets.push(format!("title = ?{}", vals.len()));
            }
            if let Some(a) = about {
                vals.push(a.to_string().into());
                sets.push(format!("about = ?{}", vals.len()));
            }
            if let Some(p) = photo_file_id {
                vals.push(p.to_string().into());
                sets.push(format!("photo_file_id = ?{}", vals.len()));
            }
            if let Some(f) = is_forum {
                vals.push((f as i64).into());
                sets.push(format!("is_forum = ?{}", vals.len()));
            }
            if let Some(sm) = slowmode_seconds {
                vals.push((sm as i64).into());
                sets.push(format!("slowmode_seconds = ?{}", vals.len()));
            }
            if let Some(lc) = linked_chat_id {
                vals.push(
                    lc.map(|c| c.0.into())
                        .unwrap_or(rusqlite::types::Value::Null),
                );
                sets.push(format!("linked_chat_id = ?{}", vals.len()));
            }
            if flags_dirty {
                vals.push((new_flags as i64).into());
                sets.push(format!("flags = ?{}", vals.len()));
            }
            if let Some(dbr) = default_banned_rights {
                vals.push((dbr as i64).into());
                sets.push(format!("default_banned_rights = ?{}", vals.len()));
            }
            vals.push(chat_id.0.into());
            let sql = format!(
                "UPDATE chats SET {} WHERE chat_id = ?{}",
                sets.join(", "),
                vals.len()
            );
            tx.execute(&sql, rusqlite::params_from_iter(vals))
                .map_db()?;
            Ok(())
        })?;
        self.get_chat(chat_id)?
            .ok_or_else(|| TelegramError::NotFound("Chat not found".into()))
    }
}

impl ServerDatabase {
    pub fn get_last_message_date_for_sender(
        &self,
        chat_id: ChatId,
        sender_id: UserId,
    ) -> Result<Option<i64>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT MAX(date_ms) FROM messages WHERE chat_id = ?1 AND sender_id = ?2 AND deleted_at_ms IS NULL",
                params![chat_id.0, sender_id.0 as i64],
                |r| r.get::<_, Option<i64>>(0),
            ).map_db()
        })
    }

    pub fn clear_expired_member_restriction(&self, chat_id: ChatId, user_id: UserId) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE chat_members SET role = CASE WHEN LOWER(TRIM(role)) = 'restricted' THEN 'member' ELSE role END, banned_rights = 0, until_date_ms = NULL, updated_at_ms = ?1 WHERE chat_id = ?2 AND user_id = ?3",
                params![now_ms, chat_id.0, user_id.0 as i64],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn transfer_chat_ownership(
        &self,
        chat_id: ChatId,
        old_owner: UserId,
        new_owner: UserId,
    ) -> Result<ChatRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let all_rights: i64 = 0x000F_FFFF;
        self.pool.with_transaction(|tx| {
            tx.execute(
                "UPDATE chats SET creator_id = ?1, updated_at_ms = ?2 WHERE chat_id = ?3",
                params![new_owner.0 as i64, now_ms, chat_id.0],
            ).map_db()?;
            tx.execute(
                "UPDATE chat_members SET role = 'owner', admin_rights = ?1, banned_rights = 0, until_date_ms = NULL, updated_at_ms = ?2 WHERE chat_id = ?3 AND user_id = ?4",
                params![all_rights, now_ms, chat_id.0, new_owner.0 as i64],
            ).map_db()?;
            tx.execute(
                "UPDATE chat_members SET role = 'admin', admin_rights = ?1, updated_at_ms = ?2 WHERE chat_id = ?3 AND user_id = ?4",
                params![all_rights, now_ms, chat_id.0, old_owner.0 as i64],
            ).map_db()?;
            Ok(())
        })?;
        self.get_chat(chat_id)?
            .ok_or_else(|| TelegramError::NotFound("Chat not found".into()))
    }

    pub fn record_channel_discussion_mirror(
        &self,
        channel_chat_id: ChatId,
        channel_msg_id: MsgId,
        discussion_chat_id: ChatId,
        discussion_msg_id: MsgId,
    ) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO channel_discussion_mirrors (channel_chat_id, channel_msg_id, discussion_chat_id, discussion_msg_id, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![channel_chat_id.0, channel_msg_id.0, discussion_chat_id.0, discussion_msg_id.0, now_ms],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn get_channel_discussion_mirror(
        &self,
        channel_chat_id: ChatId,
        channel_msg_id: MsgId,
    ) -> Result<Option<(ChatId, MsgId)>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT discussion_chat_id, discussion_msg_id FROM channel_discussion_mirrors WHERE channel_chat_id = ?1 AND channel_msg_id = ?2",
                params![channel_chat_id.0, channel_msg_id.0],
                |r| Ok((ChatId(r.get(0)?), MsgId(r.get(1)?))),
            ).optional().map_db()
        })
    }

    pub fn count_discussion_comments(
        &self,
        discussion_chat_id: ChatId,
        discussion_msg_id: MsgId,
    ) -> Result<u32> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE chat_id = ?1 AND reply_to_id = ?2 AND deleted_at_ms IS NULL",
                params![discussion_chat_id.0, discussion_msg_id.0],
                |r| Ok(r.get::<_, i64>(0)?.max(0) as u32),
            ).map_db()
        })
    }

    pub fn list_discussion_comments(
        &self,
        discussion_chat_id: ChatId,
        discussion_msg_id: MsgId,
        viewer_id: UserId,
        limit: u32,
    ) -> Result<Vec<MessageRecord>> {
        let lim = limit.clamp(1, 100) as i64;
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {MESSAGE_SELECT_COLS} FROM messages m
                 WHERE m.chat_id = ?1 AND m.reply_to_id = ?2 AND m.deleted_at_ms IS NULL
                   AND NOT EXISTS(SELECT 1 FROM message_hidden_for_user h WHERE h.user_id = ?3 AND h.chat_id = m.chat_id AND h.message_id = m.message_id)
                 ORDER BY m.message_id ASC LIMIT ?4"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![discussion_chat_id.0, discussion_msg_id.0, viewer_id.0 as i64, lim], map_message_record_row)
                .map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn list_chat_admin_user_ids(&self, chat_id: ChatId) -> Result<Vec<UserId>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                    "SELECT user_id FROM chat_members WHERE chat_id = ?1 AND LOWER(TRIM(role)) IN ('owner', 'creator', 'admin', 'administrator')
                     UNION SELECT creator_id FROM chats WHERE chat_id = ?1",
                ).map_db()?;
            let rows = stmt.query_map(params![chat_id.0], |r| Ok(UserId(r.get::<_, i64>(0)? as u64))).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    // --- Area 5: Admin Event Log & Channel Boosts ---

    #[allow(clippy::too_many_arguments)]
    pub fn insert_admin_log_entry(
        &self,
        chat_id: ChatId,
        actor_user_id: UserId,
        action: &str,
        target_user_id: Option<UserId>,
        target_message_id: Option<MsgId>,
        before_json: Option<&str>,
        after_json: Option<&str>,
    ) -> Result<i64> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO chat_admin_log (chat_id, actor_user_id, action, target_user_id, target_message_id, before_json, after_json, created_at_ms)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"#,
                params![
                    chat_id.0,
                    actor_user_id.0 as i64,
                    action,
                    target_user_id.map(|u| u.0 as i64),
                    target_message_id.map(|m| m.0),
                    before_json,
                    after_json,
                    now_ms,
                ],
            ).map_db()?;
            Ok(conn.last_insert_rowid())
        })
    }

    pub fn query_admin_log(
        &self,
        chat_id: ChatId,
        actions: Option<&[String]>,
        admin_id: Option<UserId>,
        q: Option<&str>,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<(Vec<AdminLogEntryRecord>, i64, bool)> {
        let lim = limit.clamp(1, 100);
        let q_like = q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_lowercase()));
        self.pool.with_reader(|conn| {
            let mut where_parts = vec!["l.chat_id = ?1".to_string()];
            let mut vals: Vec<rusqlite::types::Value> = vec![chat_id.0.into()];
            if let Some(acts) = actions {
                if !acts.is_empty() {
                    let mut ph = Vec::with_capacity(acts.len());
                    for a in acts { vals.push(a.clone().into()); ph.push(format!("?{}", vals.len())); }
                    where_parts.push(format!("l.action IN ({})", ph.join(", ")));
                }
            }
            if let Some(adm) = admin_id {
                vals.push((adm.0 as i64).into());
                where_parts.push(format!("l.actor_user_id = ?{}", vals.len()));
            }
            if let Some(ref like) = q_like {
                vals.push(like.clone().into());
                let idx = vals.len();
                where_parts.push(format!("(LOWER(l.action) LIKE ?{idx} OR LOWER(COALESCE(l.before_json, '')) LIKE ?{idx} OR LOWER(COALESCE(l.after_json, '')) LIKE ?{idx})"));
            }
            let total_sql = format!("SELECT COUNT(*) FROM chat_admin_log l WHERE {}", where_parts.join(" AND "));
            let total: i64 = conn.query_row(&total_sql, rusqlite::params_from_iter(vals.clone()), |r| r.get(0)).map_db()?;

            if let Some(bid) = before_id {
                vals.push(bid.into());
                where_parts.push(format!("l.entry_id < ?{}", vals.len()));
            }
            vals.push(((lim + 1) as i64).into());
            let lim_idx = vals.len();
            let sql = format!(
                r#"SELECT l.entry_id, l.chat_id, l.actor_user_id,
                          TRIM(COALESCE(u.first_name, 'User') || ' ' || COALESCE(u.last_name, '')),
                          l.action, l.target_user_id, l.target_message_id, l.before_json, l.after_json, l.created_at_ms
                   FROM chat_admin_log l
                   LEFT JOIN users u ON u.user_id = l.actor_user_id
                   WHERE {}
                   ORDER BY l.entry_id DESC LIMIT ?{lim_idx}"#,
                where_parts.join(" AND ")
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt.query_map(rusqlite::params_from_iter(vals), |r| {
                    let b_raw: Option<String> = r.get(7)?;
                    let a_raw: Option<String> = r.get(8)?;
                    Ok(AdminLogEntryRecord {
                        entry_id: r.get(0)?,
                        chat_id: r.get(1)?,
                        actor_user_id: r.get::<_, i64>(2)? as u64,
                        actor_name: r.get(3)?,
                        action: r.get(4)?,
                        target_user_id: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                        target_message_id: r.get(6)?,
                        before: b_raw.and_then(|s| serde_json::from_str(&s).ok()),
                        after: a_raw.and_then(|s| serde_json::from_str(&s).ok()),
                        created_at_ms: r.get(9)?,
                    })
                }).map_db()?;
            let mut entries = rows.collect::<std::result::Result<Vec<_>, _>>().map_db()?;
            let has_more = entries.len() > lim;
            entries.truncate(lim);
            Ok((entries, total, has_more))
        })
    }

    pub fn create_chat_boost(
        &self,
        chat_id: ChatId,
        user_id: UserId,
        slot_id: u32,
        duration_days: u32,
    ) -> Result<ChatBoostRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let days = duration_days.clamp(1, 365) as i64;
        let expires_at_ms = now_ms + days * 86_400_000;
        let boost_id = format!("boost_{}", uuid::Uuid::new_v4().simple());
        let slot = slot_id.clamp(1, 4);
        self.pool.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_boosts (boost_id, chat_id, user_id, slot_id, multiplier, created_at_ms, expires_at_ms) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
                params![boost_id, chat_id.0, user_id.0 as i64, slot as i64, now_ms, expires_at_ms],
            ).map_db()?;
            Ok(ChatBoostRecord {
                boost_id,
                chat_id: chat_id.0,
                user_id: user_id.0,
                slot_id: slot,
                multiplier: 1,
                created_at_ms: now_ms,
                expires_at_ms,
            })
        })
    }

    pub fn list_active_chat_boosts(
        &self,
        chat_id: ChatId,
        now_ms: i64,
    ) -> Result<Vec<ChatBoostRecord>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                    "SELECT boost_id, chat_id, user_id, slot_id, multiplier, created_at_ms, expires_at_ms
                     FROM chat_boosts WHERE chat_id = ?1 AND expires_at_ms > ?2 ORDER BY created_at_ms DESC",
                ).map_db()?;
            let rows = stmt.query_map(params![chat_id.0, now_ms], |r| {
                    Ok(ChatBoostRecord {
                        boost_id: r.get(0)?,
                        chat_id: r.get(1)?,
                        user_id: r.get::<_, i64>(2)? as u64,
                        slot_id: r.get::<_, i64>(3)? as u32,
                        multiplier: r.get::<_, i64>(4)? as u32,
                        created_at_ms: r.get(5)?,
                        expires_at_ms: r.get(6)?,
                    })
                }).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }
}

impl ServerDatabase {
    // --- Area 6: Albums, ReplyMarkup, Todo Checklists, Poll Voters & Auto-Close ---

    pub fn count_messages_in_album(&self, chat_id: ChatId, grouped_id: i64) -> Result<i64> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE chat_id = ?1 AND grouped_id = ?2 AND deleted_at_ms IS NULL",
                params![chat_id.0, grouped_id],
                |r| r.get(0),
            ).map_db()
        })
    }

    pub fn update_message_reply_markup(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
        reply_markup_json: Option<&str>,
        inline_keyboard_json: Option<&str>,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE messages SET reply_markup_json = ?1, inline_keyboard_json = ?2 WHERE chat_id = ?3 AND message_id = ?4",
                params![reply_markup_json, inline_keyboard_json, chat_id.0, message_id.0],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn set_message_via_bot_id(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
        via_bot_id: i64,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE messages SET via_bot_id = ?1 WHERE chat_id = ?2 AND message_id = ?3",
                params![via_bot_id, chat_id.0, message_id.0],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn update_message_content_json(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
        content_json: &str,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE messages SET content_json = ?1 WHERE chat_id = ?2 AND message_id = ?3",
                params![content_json, chat_id.0, message_id.0],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn save_message_todo_meta(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
        creator_id: UserId,
        others_can_append: bool,
        others_can_complete: bool,
    ) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT OR REPLACE INTO message_todo_meta
                   (chat_id, message_id, creator_id, others_can_append, others_can_complete, item_completers_json)
                   VALUES (?1, ?2, ?3, ?4, ?5, '{}')"#,
                params![
                    chat_id.0,
                    message_id.0,
                    creator_id.0 as i64,
                    others_can_append as i64,
                    others_can_complete as i64,
                ],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn get_message_todo_meta(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
    ) -> Result<Option<TodoMetaRecord>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT chat_id, message_id, creator_id, others_can_append, others_can_complete, item_completers_json FROM message_todo_meta WHERE chat_id = ?1 AND message_id = ?2",
                params![chat_id.0, message_id.0],
                |r| {
                    let raw: String = r.get(5)?;
                    let completers: HashMap<String, u64> = serde_json::from_str(&raw).unwrap_or_default();
                    Ok(TodoMetaRecord {
                        chat_id: r.get(0)?,
                        message_id: r.get(1)?,
                        creator_id: r.get::<_, i64>(2)? as u64,
                        others_can_append: r.get::<_, i64>(3)? != 0,
                        others_can_complete: r.get::<_, i64>(4)? != 0,
                        item_completers: completers,
                    })
                },
            ).optional().map_db()
        })
    }

    pub fn toggle_todo_item_atomic(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
        actor_id: UserId,
        item_id: Option<&str>,
        index: Option<usize>,
    ) -> Result<(u64, TodoCard, HashMap<String, u64>)> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let row: Option<(i64, String)> = tx.query_row(
                    "SELECT sender_id, content_json FROM messages WHERE chat_id = ?1 AND message_id = ?2 AND deleted_at_ms IS NULL",
                    params![chat_id.0, message_id.0],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_db()?;
            let (sender_id_raw, content_json) =
                row.ok_or_else(|| TelegramError::NotFound("Message not found".into()))?;
            let content: MessageContent = serde_json::from_str(&content_json)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let MessageContent::Todo(mut todo) = content else {
                return Err(TelegramError::Validation("Message is not a todo checklist".into()));
            };
            let meta_row: Option<(i64, i64, i64, String)> = tx.query_row(
                    "SELECT creator_id, others_can_append, others_can_complete, item_completers_json FROM message_todo_meta WHERE chat_id = ?1 AND message_id = ?2",
                    params![chat_id.0, message_id.0],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                ).optional().map_db()?;
            let (creator_id_raw, can_append, can_complete, comp_raw) =
                meta_row.unwrap_or((sender_id_raw, 0, 0, "{}".into()));
            if actor_id.0 != creator_id_raw as u64 && actor_id.0 != sender_id_raw as u64 && can_complete == 0 {
                return Err(TelegramError::PermissionDenied("Only creator can complete items on this checklist".into()));
            }
            let target_idx = if let Some(iid) = item_id.filter(|s| !s.trim().is_empty()) {
                todo.items.iter().position(|it| it.id == iid)
            } else {
                index.filter(|&i| i < todo.items.len())
            }
            .ok_or_else(|| TelegramError::NotFound("Todo item not found".into()))?;

            let mut completers: HashMap<String, u64> = serde_json::from_str(&comp_raw).unwrap_or_default();
            let item = &mut todo.items[target_idx];
            item.completed = !item.completed;
            if item.completed {
                item.completed_at_ms = Some(now_ms);
                completers.insert(item.id.clone(), actor_id.0);
            } else {
                item.completed_at_ms = None;
                completers.remove(&item.id);
            }
            todo.recalculate_completed();
            let new_content_json = serde_json::to_string(&MessageContent::Todo(todo.clone()))
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let new_comp_json = serde_json::to_string(&completers).unwrap_or_else(|_| "{}".into());
            tx.execute(
                "UPDATE messages SET content_json = ?1 WHERE chat_id = ?2 AND message_id = ?3",
                params![new_content_json, chat_id.0, message_id.0],
            ).map_db()?;
            tx.execute(
                "INSERT INTO message_todo_meta (chat_id, message_id, creator_id, others_can_append, others_can_complete, item_completers_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(chat_id, message_id) DO UPDATE SET item_completers_json = excluded.item_completers_json",
                params![chat_id.0, message_id.0, creator_id_raw, can_append, can_complete, new_comp_json],
            ).map_db()?;
            let ev = UpdateEvent::TodoUpdated { chat_id, message_id: MessageId(message_id.0), todo: todo.clone() };
            let pts = next_pts_in_tx(tx, chat_id, &ev, now_ms)?;
            Ok((pts, todo, completers))
        })
    }

    pub fn append_todo_items_atomic(
        &self,
        chat_id: ChatId,
        message_id: MsgId,
        actor_id: UserId,
        new_items: Vec<(Option<String>, String)>,
    ) -> Result<(u64, TodoCard)> {
        if new_items.is_empty() {
            return Err(TelegramError::Validation(
                "At least one todo item is required".into(),
            ));
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let row: Option<(i64, String)> = tx.query_row(
                    "SELECT sender_id, content_json FROM messages WHERE chat_id = ?1 AND message_id = ?2 AND deleted_at_ms IS NULL",
                    params![chat_id.0, message_id.0],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_db()?;
            let (sender_id_raw, content_json) =
                row.ok_or_else(|| TelegramError::NotFound("Message not found".into()))?;
            let content: MessageContent = serde_json::from_str(&content_json)
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            let MessageContent::Todo(mut todo) = content else {
                return Err(TelegramError::Validation("Message is not a todo checklist".into()));
            };
            let meta_row: Option<(i64, i64)> = tx.query_row(
                    "SELECT creator_id, others_can_append FROM message_todo_meta WHERE chat_id = ?1 AND message_id = ?2",
                    params![chat_id.0, message_id.0],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_db()?;
            let (creator_id_raw, can_append) = meta_row.unwrap_or((sender_id_raw, 0));
            if actor_id.0 != creator_id_raw as u64 && actor_id.0 != sender_id_raw as u64 && can_append == 0 {
                return Err(TelegramError::PermissionDenied("Only creator can append items to this checklist".into()));
            }
            if todo.items.len() + new_items.len() > 32 {
                return Err(TelegramError::Validation("Checklist cannot exceed 32 items".into()));
            }
            for (opt_id, title) in new_items {
                let trimmed = title.trim();
                if trimmed.is_empty() {
                    return Err(TelegramError::Validation("Todo item title cannot be empty".into()));
                }
                let id = opt_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("item_{}", todo.items.len() + 1));
                todo.add_item(TodoItem::new(id, trimmed));
            }
            let new_content_json = serde_json::to_string(&MessageContent::Todo(todo.clone()))
                .map_err(|e| TelegramError::Serialization(e.to_string()))?;
            tx.execute(
                "UPDATE messages SET content_json = ?1 WHERE chat_id = ?2 AND message_id = ?3",
                params![new_content_json, chat_id.0, message_id.0],
            ).map_db()?;
            let ev = UpdateEvent::TodoUpdated { chat_id, message_id: MessageId(message_id.0), todo: todo.clone() };
            let pts = next_pts_in_tx(tx, chat_id, &ev, now_ms)?;
            Ok((pts, todo))
        })
    }
}

impl ServerDatabase {
    pub fn list_poll_voters(
        &self,
        poll_id: i64,
        option_id: Option<u8>,
        limit: usize,
        offset: usize,
    ) -> Result<(ChatId, bool, Vec<PollVoterRecord>, i64)> {
        let lim = limit.clamp(1, 100) as i64;
        let off = offset as i64;
        self.pool.with_reader(|conn| {
            let poll_meta: Option<(i64, i64)> = conn.query_row(
                    "SELECT chat_id, is_anonymous FROM polls WHERE poll_id = ?1",
                    params![poll_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_db()?;
            let (cid, is_anon) =
                poll_meta.ok_or_else(|| TelegramError::NotFound("Poll not found".into()))?;
            if is_anon != 0 { return Ok((ChatId(cid), true, Vec::new(), 0)); }
            let total: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM poll_votes WHERE poll_id = ?1 AND (?2 IS NULL OR option_id = ?2)",
                    params![poll_id, option_id.map(|v| v as i64)],
                    |r| r.get(0),
                ).map_db()?;
            let mut stmt = conn.prepare_cached(
                    r#"SELECT pv.option_id, pv.user_id, u.username, COALESCE(u.first_name, 'User'), u.last_name, pv.voted_at_ms
                       FROM poll_votes pv
                       LEFT JOIN users u ON u.user_id = pv.user_id
                       WHERE pv.poll_id = ?1 AND (?2 IS NULL OR pv.option_id = ?2)
                       ORDER BY pv.voted_at_ms DESC LIMIT ?3 OFFSET ?4"#,
                ).map_db()?;
            let rows = stmt.query_map(params![poll_id, option_id.map(|v| v as i64), lim, off], |r| {
                    Ok(PollVoterRecord {
                        option_id: r.get::<_, i64>(0)? as u8,
                        user_id: r.get::<_, i64>(1)? as u64,
                        username: r.get(2)?,
                        first_name: r.get(3)?,
                        last_name: r.get(4)?,
                        voted_at_ms: r.get(5)?,
                    })
                }).map_db()?;
            let voters = rows.collect::<std::result::Result<Vec<_>, _>>().map_db()?;
            Ok((ChatId(cid), false, voters, total))
        })
    }

    pub fn close_due_polls_atomic(
        &self,
        now_ms: i64,
    ) -> Result<Vec<(ChatId, MsgId, u64, PollCard)>> {
        self.pool.with_transaction(|tx| {
            let due: Vec<(i64, i64, i64, i64, String, i64, i64, i64, Option<i64>, Option<String>, Option<i64>, Option<i64>)> = {
                let mut stmt = tx.prepare_cached(
                        "SELECT poll_id, chat_id, message_id, creator_id, question, is_anonymous, multiple_choice, is_quiz, correct_option_id, solution, close_period, close_date
                         FROM polls WHERE is_closed = 0 AND close_date_ms IS NOT NULL AND close_date_ms <= ?1 LIMIT 50",
                    ).map_db()?;
                let rows = stmt.query_map(params![now_ms], |r| {
                        Ok((
                            r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                            r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                        ))
                    }).map_db()?;
                rows.collect::<std::result::Result<Vec<_>, _>>().map_db()?
            };
            let mut closed = Vec::with_capacity(due.len());
            for (pid, cid, mid, creator, q, anon, mult, quiz, corr, sol, cp, cd) in due {
                tx.execute("UPDATE polls SET is_closed = 1 WHERE poll_id = ?1", params![pid]).map_db()?;
                let card = Self::build_poll_card_tx(
                    tx, pid, UserId(creator as u64), q, anon != 0, mult != 0, quiz != 0,
                    corr.map(|v| v as u8), sol, true, cp.map(|v| v as u32), cd,
                )?;
                let content_json = serde_json::to_string(&MessageContent::Poll(card.clone())).unwrap_or_default();
                tx.execute(
                    "UPDATE messages SET content_json = ?1 WHERE chat_id = ?2 AND message_id = ?3",
                    params![content_json, cid, mid],
                ).map_db()?;
                let ev = UpdateEvent::PollUpdated { chat_id: ChatId(cid), message_id: MessageId(mid), poll: card.clone() };
                let pts = next_pts_in_tx(tx, ChatId(cid), &ev, now_ms)?;
                closed.push((ChatId(cid), MsgId(mid), pts, card));
            }
            Ok(closed)
        })
    }

    pub fn get_or_create_saved_chat_id(&self, user_id: UserId) -> Result<ChatId> {
        let existing: Option<i64> = self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT chat_id FROM chats WHERE chat_type = 5 AND creator_id = ?1 LIMIT 1",
                params![user_id.0 as i64],
                |r| r.get(0),
            )
            .optional()
            .map_db()
        })?;
        if let Some(cid) = existing {
            return Ok(ChatId(cid));
        }
        let cid = self.next_chat_id()?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rec = ChatRecord {
            chat_id: cid,
            chat_type: 5,
            peer_type: 1,
            title: "Saved Messages".into(),
            username: None,
            about: None,
            creator_id: user_id,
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
        let member = crate::db::schema::ChatMemberRecord {
            chat_id: cid,
            user_id,
            role: "owner".into(),
            permissions_bitmask: 0xFFFF,
            admin_title: None,
            admin_rights: 0x000F_FFFF,
            banned_rights: 0,
            until_date_ms: None,
            joined_at_ms: now_ms,
            invited_by: None,
            updated_at_ms: now_ms,
        };
        self.create_chat_with_members(&rec, &[member])?;
        Ok(cid)
    }

    pub fn list_saved_tags(
        &self,
        user_id: UserId,
        tag_filter: Option<&str>,
    ) -> Result<Vec<SavedTagSummary>> {
        self.pool.with_reader(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT tag, title, message_id FROM saved_message_tags
                     WHERE user_id = ?1 AND (?2 IS NULL OR tag = ?2)
                     ORDER BY created_at_ms DESC, message_id DESC",
                )
                .map_db()?;
            let rows = stmt
                .query_map(params![user_id.0 as i64, tag_filter], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .map_db()?;
            let mut order: Vec<String> = Vec::new();
            let mut map: HashMap<String, (Option<String>, Vec<i64>)> = HashMap::new();
            for row in rows {
                let (tag, title, mid) = row.map_db()?;
                if !map.contains_key(&tag) {
                    order.push(tag.clone());
                }
                let entry = map
                    .entry(tag)
                    .or_insert_with(|| (title.clone(), Vec::new()));
                if entry.0.is_none() && title.is_some() {
                    entry.0 = title;
                }
                if !entry.1.contains(&mid) {
                    entry.1.push(mid);
                }
            }
            Ok(order
                .into_iter()
                .filter_map(|tag| {
                    let (title, message_ids) = map.remove(&tag)?;
                    let count = message_ids.len();
                    let emoji = tag.clone();
                    Some(SavedTagSummary {
                        tag,
                        emoji,
                        title,
                        count,
                        message_ids,
                    })
                })
                .collect())
        })
    }

    pub fn list_messages_page_by_saved_tag(
        &self,
        user_id: UserId,
        chat_id: ChatId,
        saved_tag: &str,
        before_id: Option<i64>,
        after_id: Option<i64>,
        limit: u32,
    ) -> Result<(Vec<MessageRecord>, bool)> {
        let lim = limit.clamp(1, 100) as usize;
        let query_limit = (lim + 1) as i64;
        let cols_m = format!(
            "m.{}",
            MESSAGE_SELECT_COLS
                .replace(", ", ", m.")
                .replace("\n    ", "\n    m.")
        );
        self.pool.with_reader(|conn| {
            let mut rows_vec = if let Some(after) = after_id {
                let sql = format!(
                    "SELECT {cols_m} FROM messages m
                     INNER JOIN saved_message_tags st
                        ON st.user_id = ?1 AND st.chat_id = m.chat_id AND st.message_id = m.message_id AND st.tag = ?2
                     WHERE m.chat_id = ?3 AND m.message_id > ?4 AND m.deleted_at_ms IS NULL
                       AND NOT EXISTS(SELECT 1 FROM message_hidden_for_user h WHERE h.user_id = ?1 AND h.chat_id = m.chat_id AND h.message_id = m.message_id)
                     ORDER BY m.message_id ASC LIMIT ?5"
                );
                let mut stmt = conn.prepare(&sql).map_db()?;
                let mapped = stmt.query_map(
                        params![user_id.0 as i64, saved_tag, chat_id.0, after, query_limit],
                        map_message_record_row,
                    ).map_db()?;
                mapped.collect::<std::result::Result<Vec<_>, _>>().map_db()?
            } else {
                let sql = format!(
                    "SELECT {cols_m} FROM messages m
                     INNER JOIN saved_message_tags st
                        ON st.user_id = ?1 AND st.chat_id = m.chat_id AND st.message_id = m.message_id AND st.tag = ?2
                     WHERE m.chat_id = ?3 AND (?4 IS NULL OR m.message_id < ?4) AND m.deleted_at_ms IS NULL
                       AND NOT EXISTS(SELECT 1 FROM message_hidden_for_user h WHERE h.user_id = ?1 AND h.chat_id = m.chat_id AND h.message_id = m.message_id)
                     ORDER BY m.message_id DESC LIMIT ?5"
                );
                let mut stmt = conn.prepare(&sql).map_db()?;
                let mapped = stmt.query_map(
                        params![user_id.0 as i64, saved_tag, chat_id.0, before_id, query_limit],
                        map_message_record_row,
                    ).map_db()?;
                mapped.collect::<std::result::Result<Vec<_>, _>>().map_db()?
            };
            let has_more = rows_vec.len() > lim;
            rows_vec.truncate(lim);
            if after_id.is_none() { rows_vec.reverse(); }
            Ok((rows_vec, has_more))
        })
    }

    pub fn record_channel_message_views(
        &self,
        chat_id: ChatId,
        viewer_id: UserId,
        message_ids: &[MsgId],
    ) -> Result<()> {
        if message_ids.is_empty() {
            return Ok(());
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            for &mid in message_ids {
                let inserted = tx.execute(
                        "INSERT OR IGNORE INTO channel_message_views (chat_id, message_id, viewer_id, viewed_at_ms) VALUES (?1, ?2, ?3, ?4)",
                        params![chat_id.0, mid.0, viewer_id.0 as i64, now_ms],
                    ).map_db()?;
                if inserted > 0 {
                    tx.execute(
                        "UPDATE messages SET view_count = view_count + 1 WHERE chat_id = ?1 AND message_id = ?2",
                        params![chat_id.0, mid.0],
                    ).map_db()?;
                }
            }
            Ok(())
        })
    }

    pub fn upsert_saved_tag(
        &self,
        user_id: UserId,
        chat_id: ChatId,
        message_id: MsgId,
        tag: &str,
        title: Option<&str>,
    ) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM saved_message_tags WHERE user_id = ?1 AND chat_id = ?2 AND message_id = ?3 AND tag = ?4)",
                    params![user_id.0 as i64, chat_id.0, message_id.0, tag],
                    |r| r.get(0),
                ).map_db()?;
            if !exists {
                let cnt: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM saved_message_tags WHERE user_id = ?1 AND chat_id = ?2 AND message_id = ?3",
                        params![user_id.0 as i64, chat_id.0, message_id.0],
                        |r| r.get(0),
                    ).map_db()?;
                if cnt >= 20 {
                    return Err(TelegramError::Validation("Maximum 20 saved tags per message exceeded".into()));
                }
            }
            tx.execute(
                r#"INSERT INTO saved_message_tags (user_id, chat_id, message_id, tag, title, created_at_ms)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                   ON CONFLICT(user_id, chat_id, message_id, tag) DO UPDATE SET title = COALESCE(excluded.title, saved_message_tags.title)"#,
                params![user_id.0 as i64, chat_id.0, message_id.0, tag, title, now_ms],
            ).map_db()?;
            Ok(())
        })
    }

    pub fn delete_saved_tag(
        &self,
        user_id: UserId,
        chat_id: Option<ChatId>,
        message_id: Option<MsgId>,
        tag: &str,
    ) -> Result<usize> {
        self.pool.with_conn(|conn| {
            let n = conn.execute(
                    "DELETE FROM saved_message_tags WHERE user_id = ?1 AND tag = ?2 AND (?3 IS NULL OR chat_id = ?3) AND (?4 IS NULL OR message_id = ?4)",
                    params![user_id.0 as i64, tag, chat_id.map(|c| c.0), message_id.map(|m| m.0)],
                ).map_db()?;
            Ok(n)
        })
    }

    pub fn set_chat_marked_unread(
        &self,
        user_id: UserId,
        chat_id: ChatId,
        marked_unread: bool,
    ) -> Result<bool> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO user_chat_settings (user_id, chat_id, updated_at_ms) VALUES (?1, ?2, ?3)",
                params![user_id.0 as i64, chat_id.0, now_ms],
            ).map_db()?;
            tx.execute(
                "UPDATE user_chat_settings SET marked_unread = ?1, updated_at_ms = ?2 WHERE user_id = ?3 AND chat_id = ?4",
                params![marked_unread as i64, now_ms, user_id.0 as i64, chat_id.0],
            ).map_db()?;
            Ok(marked_unread)
        })
    }

    pub fn get_chat_marked_unread(&self, user_id: UserId, chat_id: ChatId) -> Result<bool> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT COALESCE(marked_unread, 0) FROM user_chat_settings WHERE user_id = ?1 AND chat_id = ?2",
                params![user_id.0 as i64, chat_id.0],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            ).optional().map_db().map(|o| o.unwrap_or(false))
        })
    }

    pub fn create_moderation_report(
        &self,
        reporter_user_id: UserId,
        target_type: &str,
        target_chat_id: Option<i64>,
        target_user_id: Option<u64>,
        target_message_id: Option<i64>,
        reason: &str,
        comment: Option<&str>,
    ) -> Result<(String, i64)> {
        let report_id = format!("rep_{}", uuid::Uuid::new_v4().simple());
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO moderation_reports
                   (report_id, reporter_user_id, target_type, target_chat_id, target_user_id, target_message_id, reason, comment, status, created_at_ms)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9)"#,
                params![
                    report_id,
                    reporter_user_id.0 as i64,
                    target_type,
                    target_chat_id,
                    target_user_id.map(|u| u as i64),
                    target_message_id,
                    reason,
                    comment,
                    now_ms,
                ],
            ).map_db()?;
            Ok((report_id, now_ms))
        })
    }
}

fn map_chat_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatRecord> {
    Ok(ChatRecord {
        chat_id: ChatId(row.get(0)?),
        chat_type: row.get::<_, i64>(1)? as u8,
        peer_type: row.get::<_, i64>(2)? as u8,
        title: row.get(3)?,
        username: row.get(4)?,
        about: row.get(5)?,
        creator_id: UserId(row.get::<_, i64>(6)? as u64),
        is_forum: row.get::<_, i64>(7)? != 0,
        flags: row.get::<_, i64>(8)? as u32,
        photo_file_id: row.get(9)?,
        slowmode_seconds: row.get::<_, i64>(10)? as u32,
        linked_chat_id: row.get::<_, Option<i64>>(11)?.map(ChatId),
        pinned_message_id: row.get::<_, Option<i64>>(12)?.map(MsgId),
        pts: row.get::<_, i64>(13)? as u64,
        last_message_id: MsgId(row.get(14)?),
        last_message_date_ms: row.get(15)?,
        unread_count: row.get::<_, i64>(16)? as u32,
        account_generation: row.get::<_, i64>(17)? as u64,
        created_at_ms: row.get(18)?,
        updated_at_ms: row.get(19)?,
    })
}

const CHAT_SELECT_COLS: &str = "chat_id, chat_type, peer_type, title, username, about, creator_id, is_forum, flags, photo_file_id, slowmode_seconds, linked_chat_id, pinned_message_id, pts, last_message_id, last_message_date_ms, unread_count, account_generation, created_at_ms, updated_at_ms";

impl ServerDatabase {
    // --- Area 8: Shared Media, Common Groups, Public Peer Discovery & Hashtags ---

    pub fn list_shared_media_page(
        &self,
        chat_id: ChatId,
        viewer_id: UserId,
        kind: &str,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<(Vec<MessageRecord>, bool, i64)> {
        let lim = limit.clamp(1, 100);
        let norm = kind.trim().to_ascii_lowercase();
        let (join_sql, filter_sql) = match norm.as_str() {
            "media" => (
                "",
                "(m.media_type IN ('photo', 'video', 'media') OR m.content_json LIKE '%\"type\":\"Photo\"%' OR m.content_json LIKE '%\"type\":\"Video\"%' OR m.content_json LIKE '%\"type\":\"Media\"%')",
            ),
            "photo" | "photos" => (
                "",
                "(m.media_type = 'photo' OR m.content_json LIKE '%\"type\":\"Photo\"%')",
            ),
            "video" | "videos" => (
                "",
                "(m.media_type = 'video' OR m.content_json LIKE '%\"type\":\"Video\"%')",
            ),
            "file" | "files" | "document" | "documents" => (
                "",
                "(m.media_type IN ('document', 'media') OR m.content_json LIKE '%\"type\":\"Document\"%' OR m.content_json LIKE '%\"type\":\"Media\"%')",
            ),
            "link" | "links" | "url" | "webpage" => (
                "",
                "(m.media_type = 'web_page' OR m.content_json LIKE '%\"type\":\"WebPage\"%' OR m.content_json LIKE '%http://%' OR m.content_json LIKE '%https://%')",
            ),
            "music" | "audio" => (
                "",
                "(m.media_type = 'audio' OR m.content_json LIKE '%\"type\":\"Audio\"%')",
            ),
            "voice" | "voices" => (
                "",
                "(m.media_type = 'voice' OR m.content_json LIKE '%\"type\":\"Voice\"%')",
            ),
            "gif" | "gifs" | "animation" | "animations" => (
                "",
                "(m.media_type = 'animation' OR m.content_json LIKE '%\"type\":\"Animation\"%')",
            ),
            "round_video" | "video_note" | "video_notes" => (
                "",
                "(m.media_type = 'video_note' OR m.content_json LIKE '%\"type\":\"VideoNote\"%')",
            ),
            "poll" | "polls" => (
                "",
                "(m.media_type = 'poll' OR m.content_json LIKE '%\"type\":\"Poll\"%')",
            ),
            "pinned" => (
                "INNER JOIN pinned_messages pm ON pm.chat_id = m.chat_id AND pm.message_id = m.message_id",
                "1 = 1",
            ),
            _ => ("", "1 = 1"),
        };
        let cols_prefixed = format!(
            "m.{}",
            MESSAGE_SELECT_COLS
                .replace(", ", ", m.")
                .replace("\n    ", "\n    m.")
        );
        self.pool.with_reader(|conn| {
            let count_sql = format!(
                "SELECT COUNT(*) FROM messages m {join_sql}
                 WHERE m.chat_id = ?1 AND m.deleted_at_ms IS NULL
                   AND m.content_json NOT LIKE '%\"type\":\"Encrypted\"%'
                   AND NOT EXISTS(SELECT 1 FROM message_hidden_for_user h WHERE h.user_id = ?2 AND h.chat_id = m.chat_id AND h.message_id = m.message_id)
                   AND {filter_sql}"
            );
            let total: i64 = conn.query_row(&count_sql, params![chat_id.0, viewer_id.0 as i64], |r| r.get(0)).map_db()?;
            let sql = format!(
                "SELECT {cols_prefixed} FROM messages m {join_sql}
                 WHERE m.chat_id = ?1 AND m.deleted_at_ms IS NULL
                   AND (?3 IS NULL OR m.message_id < ?3)
                   AND m.content_json NOT LIKE '%\"type\":\"Encrypted\"%'
                   AND NOT EXISTS(SELECT 1 FROM message_hidden_for_user h WHERE h.user_id = ?2 AND h.chat_id = m.chat_id AND h.message_id = m.message_id)
                   AND {filter_sql}
                 ORDER BY m.message_id DESC LIMIT ?4"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![chat_id.0, viewer_id.0 as i64, before_id, (lim + 1) as i64], map_message_record_row)
                .map_db()?;
            let mut items = rows.collect::<std::result::Result<Vec<_>, _>>().map_db()?;
            let has_more = items.len() > lim;
            items.truncate(lim);
            Ok((items, has_more, total))
        })
    }

    pub fn list_common_group_chats(
        &self,
        user_a: UserId,
        user_b: UserId,
        limit: usize,
    ) -> Result<Vec<ChatRecord>> {
        let lim = limit.clamp(1, 100) as i64;
        let cols_c = format!("c.{}", CHAT_SELECT_COLS.replace(", ", ", c."));
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {cols_c} FROM chats c
                 JOIN chat_members ma ON ma.chat_id = c.chat_id AND ma.user_id = ?1 AND LOWER(TRIM(ma.role)) NOT IN ('kicked', 'banned', 'left')
                 JOIN chat_members mb ON mb.chat_id = c.chat_id AND mb.user_id = ?2 AND LOWER(TRIM(mb.role)) NOT IN ('kicked', 'banned', 'left')
                 WHERE c.chat_type IN (1, 2)
                 ORDER BY c.updated_at_ms DESC LIMIT ?3"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt.query_map(params![user_a.0 as i64, user_b.0 as i64, lim], map_chat_row).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn search_public_chats(&self, query: &str, limit: usize) -> Result<Vec<ChatRecord>> {
        let lim = limit.clamp(1, 50) as i64;
        let clean = query.trim().trim_start_matches('@').to_lowercase();
        let like = format!("%{clean}%");
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {CHAT_SELECT_COLS} FROM chats
                 WHERE chat_type IN (1, 2, 3) AND username IS NOT NULL AND TRIM(username) != ''
                   AND (?1 = '%%' OR LOWER(username) LIKE ?1 OR LOWER(title) LIKE ?1 OR LOWER(COALESCE(about, '')) LIKE ?1)
                 ORDER BY updated_at_ms DESC LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt.query_map(params![like, lim], map_chat_row).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    pub fn search_public_users(&self, query: &str, limit: usize) -> Result<Vec<UserRecord>> {
        let lim = limit.clamp(1, 50) as i64;
        let clean = query.trim().trim_start_matches('@').to_lowercase();
        if clean.is_empty() {
            return Ok(Vec::new());
        }
        let like = format!("%{clean}%");
        self.pool.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                    r#"SELECT user_id, username, phone, first_name, last_name, bio,
                              password_hash, is_bot, is_verified, is_support, is_scam, is_fake,
                              profile_photo_file_id, account_generation, created_at_ms, updated_at_ms
                       FROM users
                       WHERE username IS NOT NULL AND TRIM(username) != ''
                         AND (LOWER(username) LIKE ?1 OR LOWER(first_name) LIKE ?1 OR LOWER(COALESCE(last_name, '')) LIKE ?1)
                       ORDER BY is_verified DESC, updated_at_ms DESC LIMIT ?2"#,
                ).map_db()?;
            let rows = stmt.query_map(params![like, lim], |row| {
                    Ok(UserRecord {
                        user_id: UserId(row.get::<_, i64>(0)? as u64),
                        username: row.get(1)?,
                        phone: row.get(2)?,
                        first_name: row.get(3)?,
                        last_name: row.get(4)?,
                        bio: row.get(5)?,
                        password_hash: row.get(6)?,
                        is_bot: row.get::<_, i64>(7)? != 0,
                        is_verified: row.get::<_, i64>(8)? != 0,
                        is_support: row.get::<_, i64>(9)? != 0,
                        is_scam: row.get::<_, i64>(10)? != 0,
                        is_fake: row.get::<_, i64>(11)? != 0,
                        profile_photo_file_id: row.get(12)?,
                        account_generation: row.get::<_, i64>(13)? as u64,
                        created_at_ms: row.get(14)?,
                        updated_at_ms: row.get(15)?,
                    })
                }).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_messages_filtered_db(
        &self,
        allowed_chats: &[i64],
        viewer_id: UserId,
        text_substring: Option<&str>,
        sender_id: Option<UserId>,
        media_type: Option<&str>,
        from_date_ms: Option<i64>,
        to_date_ms: Option<i64>,
        limit: usize,
    ) -> Result<Vec<MessageRecord>> {
        if allowed_chats.is_empty() {
            return Ok(Vec::new());
        }
        let lim = limit.clamp(1, 100) as i64;
        let cols_m = format!(
            "m.{}",
            MESSAGE_SELECT_COLS
                .replace(", ", ", m.")
                .replace("\n    ", "\n    m.")
        );
        self.pool.with_reader(|conn| {
            let mut vals: Vec<rusqlite::types::Value> = vec![(viewer_id.0 as i64).into()];
            let mut chat_ph = Vec::with_capacity(allowed_chats.len());
            for &cid in allowed_chats { vals.push(cid.into()); chat_ph.push(format!("?{}", vals.len())); }
            let mut conds = vec![
                format!("m.chat_id IN ({})", chat_ph.join(", ")),
                "m.deleted_at_ms IS NULL".to_string(),
                "m.content_json NOT LIKE '%\"type\":\"Encrypted\"%'".to_string(),
                "NOT EXISTS(SELECT 1 FROM message_hidden_for_user h WHERE h.user_id = ?1 AND h.chat_id = m.chat_id AND h.message_id = m.message_id)".to_string(),
            ];
            if let Some(sub) = text_substring.map(str::trim).filter(|s| !s.is_empty()) {
                vals.push(format!("%{}%", sub.to_lowercase()).into());
                conds.push(format!("LOWER(m.content_json) LIKE ?{}", vals.len()));
            }
            if let Some(sid) = sender_id {
                vals.push((sid.0 as i64).into());
                conds.push(format!("m.sender_id = ?{}", vals.len()));
            }
            if let Some(mt) = media_type.map(str::trim).filter(|s| !s.is_empty()) {
                vals.push(mt.to_ascii_lowercase().into());
                conds.push(format!("LOWER(COALESCE(m.media_type, '')) = ?{}", vals.len()));
            }
            if let Some(fd) = from_date_ms {
                vals.push(fd.into());
                conds.push(format!("m.date_ms >= ?{}", vals.len()));
            }
            if let Some(td) = to_date_ms {
                vals.push(td.into());
                conds.push(format!("m.date_ms <= ?{}", vals.len()));
            }
            vals.push(lim.into());
            let sql = format!(
                "SELECT {cols_m} FROM messages m WHERE {} ORDER BY m.date_ms DESC, m.message_id DESC LIMIT ?{}",
                conds.join(" AND "),
                vals.len()
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt.query_map(rusqlite::params_from_iter(vals), map_message_record_row).map_db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_db()
        })
    }
}

fn map_secret_chat_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SecretChatRecord> {
    Ok(SecretChatRecord {
        chat_id: r.get(0)?,
        initiator_user_id: r.get::<_, i64>(1)? as u64,
        recipient_user_id: r.get::<_, i64>(2)? as u64,
        initiator_device_id: r.get(3)?,
        recipient_device_id: r.get(4)?,
        state: r.get(5)?,
        initiator_public_key_b64: r.get(6)?,
        recipient_public_key_b64: r.get(7)?,
        key_fingerprint: r.get(8)?,
        rekey_generation: r.get::<_, i64>(9)? as u32,
        ttl_seconds: r.get::<_, i64>(10)? as u32,
        created_at_ms: r.get(11)?,
        updated_at_ms: r.get(12)?,
        destroyed_at_ms: r.get(13)?,
    })
}

const SECRET_CHAT_COLS: &str = "chat_id, initiator_user_id, recipient_user_id, initiator_device_id, recipient_device_id, state, initiator_public_key_b64, recipient_public_key_b64, key_fingerprint, rekey_generation, ttl_seconds, created_at_ms, updated_at_ms, destroyed_at_ms";

impl ServerDatabase {
    // --- Area 9: last_seen_ms, Contacts, Raw Privacy JSON, Stories Cleanup & Secret Chats ---

    pub fn update_user_last_seen(&self, user_id: UserId, last_seen_ms: i64) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE users SET last_seen_ms = ?1 WHERE user_id = ?2",
                params![last_seen_ms, user_id.0 as i64],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_user_last_seen_ms(&self, user_id: UserId) -> Result<Option<i64>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT last_seen_ms FROM users WHERE user_id = ?1",
                params![user_id.0 as i64],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()
            .map_db()
            .map(|o| o.flatten())
        })
    }

    pub fn is_user_contact(&self, owner: UserId, candidate: UserId) -> Result<bool> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM contacts WHERE owner_user_id = ?1 AND contact_user_id = ?2)",
                params![owner.0 as i64, candidate.0 as i64],
                |r| r.get(0),
            ).map_db()
        })
    }

    pub fn get_user_privacy_raw_json(&self, user_id: UserId) -> Result<Option<String>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT settings_json FROM user_privacy_settings WHERE user_id = ?1",
                params![user_id.0 as i64],
                |r| r.get(0),
            )
            .optional()
            .map_db()
        })
    }

    pub fn save_user_privacy_raw_json(&self, user_id: UserId, raw_json: &str) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO user_privacy_settings (user_id, settings_json, updated_at_ms)
                   VALUES (?1, ?2, ?3)
                   ON CONFLICT(user_id) DO UPDATE SET
                       settings_json = excluded.settings_json,
                       updated_at_ms = excluded.updated_at_ms"#,
                params![user_id.0 as i64, raw_json, now_ms],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_story_for_reply(
        &self,
        story_id: &str,
        viewer: UserId,
    ) -> Result<(UserId, String, Option<String>)> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_reader(|conn| {
            let row: Option<(i64, String, Option<String>)> = conn.query_row(
                    "SELECT user_id, privacy, caption FROM stories WHERE story_id = ?1 AND expires_at_ms > ?2",
                    params![story_id, now_ms],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).optional().map_db()?;
            let Some((author_raw, privacy_raw, caption)) = row else {
                return Err(TelegramError::NotFound("Story not found or expired".into()));
            };
            let author = UserId(author_raw as u64);
            if !Self::can_viewer_see_story_conn(conn, author, viewer, &privacy_raw)? {
                return Err(TelegramError::PermissionDenied("Story is not visible to viewer".into()));
            }
            Ok((author, privacy_raw, caption))
        })
    }

    pub fn cleanup_expired_stories(&self, now_ms: i64) -> Result<usize> {
        self.pool.with_conn(|conn| {
            let n = conn
                .execute(
                    "DELETE FROM stories WHERE expires_at_ms <= ?1",
                    params![now_ms],
                )
                .map_db()?;
            Ok(n)
        })
    }

    pub fn create_secret_chat(
        &self,
        initiator: UserId,
        recipient: UserId,
        initiator_device_id: &str,
        initiator_public_key_b64: &str,
        ttl_seconds: u32,
    ) -> Result<SecretChatRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let chat_id = self.next_chat_id()?;
        let peer_name = self
            .get_user(recipient)?
            .map(|u| u.first_name)
            .unwrap_or_else(|| format!("Secret Chat {}", recipient.0));
        let rec = ChatRecord {
            chat_id,
            chat_type: 0,
            peer_type: 1,
            title: peer_name,
            username: None,
            about: None,
            creator_id: initiator,
            is_forum: false,
            flags: ChatFlags::BIT_NO_FORWARDS,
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
                chat_id,
                user_id: initiator,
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
                chat_id,
                user_id: recipient,
                role: "member".into(),
                permissions_bitmask: 0xFFFF,
                admin_title: None,
                admin_rights: 0,
                banned_rights: 0,
                until_date_ms: None,
                joined_at_ms: now_ms,
                invited_by: Some(initiator),
                updated_at_ms: now_ms,
            },
        ];
        self.create_chat_with_members(&rec, &members)?;
        if ttl_seconds > 0 {
            let _ = self.set_chat_ttl(chat_id, ttl_seconds);
        }
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO secret_chats (
                    chat_id, initiator_user_id, recipient_user_id, initiator_device_id, recipient_device_id,
                    state, initiator_public_key_b64, recipient_public_key_b64, key_fingerprint,
                    rekey_generation, ttl_seconds, created_at_ms, updated_at_ms, destroyed_at_ms
                ) VALUES (?1, ?2, ?3, ?4, NULL, 'requested', ?5, NULL, NULL, 1, ?6, ?7, ?7, NULL)"#,
                params![
                    chat_id.0,
                    initiator.0 as i64,
                    recipient.0 as i64,
                    initiator_device_id,
                    initiator_public_key_b64,
                    ttl_seconds as i64,
                    now_ms,
                ],
            ).map_db()?;
            select_secret_chat_by_id(conn, chat_id.0).map_db()
        })
    }

    pub fn get_secret_chat(&self, chat_id: ChatId) -> Result<Option<SecretChatRecord>> {
        self.pool.with_reader(|conn| {
            select_secret_chat_by_id(conn, chat_id.0)
                .optional()
                .map_db()
        })
    }

    pub fn accept_secret_chat(
        &self,
        chat_id: ChatId,
        recipient_device_id: Option<&str>,
        recipient_public_key_b64: &str,
        key_fingerprint: &str,
    ) -> Result<SecretChatRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_conn(|conn| {
            conn.execute(
                "UPDATE secret_chats SET state = 'ready', recipient_device_id = COALESCE(?1, recipient_device_id), recipient_public_key_b64 = ?2, key_fingerprint = ?3, updated_at_ms = ?4 WHERE chat_id = ?5",
                params![recipient_device_id, recipient_public_key_b64, key_fingerprint, now_ms, chat_id.0],
            ).map_db()?;
            select_secret_chat_by_id(conn, chat_id.0).map_db()
        })
    }

    pub fn rekey_secret_chat(
        &self,
        chat_id: ChatId,
        actor: UserId,
        new_public_key_b64: &str,
        key_fingerprint: &str,
    ) -> Result<SecretChatRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            let sql = format!("SELECT {SECRET_CHAT_COLS} FROM secret_chats WHERE chat_id = ?1");
            let cur = tx.query_row(&sql, params![chat_id.0], map_secret_chat_row).map_db()?;
            if actor.0 == cur.initiator_user_id {
                tx.execute(
                    "UPDATE secret_chats SET initiator_public_key_b64 = ?1, key_fingerprint = ?2, rekey_generation = rekey_generation + 1, updated_at_ms = ?3 WHERE chat_id = ?4",
                    params![new_public_key_b64, key_fingerprint, now_ms, chat_id.0],
                ).map_db()?;
            } else {
                tx.execute(
                    "UPDATE secret_chats SET recipient_public_key_b64 = ?1, key_fingerprint = ?2, rekey_generation = rekey_generation + 1, updated_at_ms = ?3 WHERE chat_id = ?4",
                    params![new_public_key_b64, key_fingerprint, now_ms, chat_id.0],
                ).map_db()?;
            }
            tx.query_row(&sql, params![chat_id.0], map_secret_chat_row).map_db()
        })
    }

    pub fn destroy_secret_chat(&self, chat_id: ChatId) -> Result<SecretChatRecord> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.pool.with_transaction(|tx| {
            tx.execute("DELETE FROM messages WHERE chat_id = ?1", params![chat_id.0]).map_db()?;
            let _ = tx.execute("DELETE FROM message_reactions WHERE chat_id = ?1", params![chat_id.0]);
            let _ = tx.execute("DELETE FROM pinned_messages WHERE chat_id = ?1", params![chat_id.0]);
            tx.execute(
                "UPDATE chats SET last_message_id = 0, last_message_date_ms = 0, pinned_message_id = NULL, unread_count = 0, updated_at_ms = ?1 WHERE chat_id = ?2",
                params![now_ms, chat_id.0],
            ).map_db()?;
            tx.execute(
                "UPDATE secret_chats SET state = 'destroyed', destroyed_at_ms = ?1, updated_at_ms = ?1 WHERE chat_id = ?2",
                params![now_ms, chat_id.0],
            ).map_db()?;
            select_secret_chat_by_id(tx, chat_id.0).map_db()
        })
    }
}
