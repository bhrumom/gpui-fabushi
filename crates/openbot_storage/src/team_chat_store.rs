//! `TeamChatStore` — Member-to-member direct messaging (`dm-<32hex>`, `projection_direct_threads`,
//! `projection_direct_messages`, `projection_direct_reads`).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openbot_contracts::limits::{INPUT_LIMITS, is_identifier, utf16_len};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::agent_store::{hex_lower, now_iso};
use crate::database::{OpenBotDatabase, OrchestrationEventInput};
use crate::error::{StorageError, StorageResult};

pub const DIRECT_PAGE_LIMIT: usize = 100;

/// Deterministic sorted pair `(min, max)` and 35-char `"dm-<32hex>"` SHA-256 thread ID
/// (`team-chat-store.ts:L379-L383`, `L437-L439`).
pub fn sorted_member_ids<'a>(left: &'a str, right: &'a str) -> (&'a str, &'a str) {
    if left <= right {
        (left, right)
    } else {
        (right, left)
    }
}

pub fn direct_thread_id(left_member_id: &str, right_member_id: &str) -> String {
    let (a, b) = sorted_member_ids(left_member_id, right_member_id);
    let mut hasher = Sha256::new();
    hasher.update(format!("{a}\0{b}").as_bytes());
    let digest = hasher.finalize();
    format!("dm-{}", hex_lower(&digest[..16]))
}

fn validate_direct_identifier(value: &str, field: &str) -> StorageResult<()> {
    if value.trim().is_empty() || value.trim() != value || !is_identifier(value) {
        return Err(StorageError::Validation(format!(
            "{field} must be a non-empty identifier without leading/trailing whitespace and at most {} characters.",
            INPUT_LIMITS.identifier
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectMessage {
    pub id: String,
    pub thread_id: String,
    pub sender_member_id: String,
    pub recipient_member_id: String,
    pub text: String,
    pub created_at: String,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectThreadSummary {
    pub thread_id: String,
    pub other_member_id: String,
    pub last_message: DirectMessage,
    pub unread_count: u64,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectConversationReadState {
    pub unread_count: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub first_unread_message_id: Option<String>,
    pub through_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectConversationSnapshot {
    pub thread_id: String,
    pub other_member_id: String,
    pub messages: Vec<DirectMessage>,
    pub revision: u64,
    pub read_state: DirectConversationReadState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DirectConversationPageAnchor {
    Latest,
    Before {
        cursor: String,
    },
    Around {
        #[serde(rename = "messageId")]
        message_id: String,
    },
}

impl Default for DirectConversationPageAnchor {
    fn default() -> Self {
        Self::Latest
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectConversationPageInfo {
    pub has_older: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub older_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectConversationPage {
    pub thread_id: String,
    pub other_member_id: String,
    pub messages: Vec<DirectMessage>,
    pub revision: u64,
    pub page_info: DirectConversationPageInfo,
    pub read_state: DirectConversationReadState,
}

#[derive(Debug, Clone)]
pub struct SendDirectMessageInput {
    pub client_message_id: String,
    pub sender_member_id: String,
    pub recipient_member_id: String,
    pub text: String,
    pub created_at: Option<String>,
}

pub fn encode_direct_cursor(sequence: u64) -> StorageResult<String> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(
        &serde_json::json!({ "version": 1, "sequence": sequence }),
    )?))
}

pub fn decode_direct_cursor(value: &str) -> StorageResult<u64> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value.trim_end_matches('='))
        .map_err(|_| StorageError::Validation("The direct-message page cursor is invalid.".to_string()))?;
    let parsed: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| StorageError::Validation("The direct-message page cursor is invalid.".to_string()))?;
    if parsed.get("version").and_then(|v| v.as_u64()) != Some(1) {
        return Err(StorageError::Validation(
            "The direct-message page cursor is invalid.".to_string(),
        ));
    }
    parsed
        .get("sequence")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| StorageError::Validation("The direct-message page cursor is invalid.".to_string()))
}

/// `TeamChatStore` over `projection_direct_threads`, `projection_direct_messages`, and
/// `projection_direct_reads` (`src/backend/team-chat-store.ts`).
#[derive(Clone)]
pub struct TeamChatStore {
    database: OpenBotDatabase,
}

impl TeamChatStore {
    pub fn new(database: OpenBotDatabase) -> Self {
        Self { database }
    }

    pub fn database(&self) -> &OpenBotDatabase {
        &self.database
    }

    pub fn list_threads(&self, member_id: &str) -> StorageResult<Vec<DirectThreadSummary>> {
        self.database.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT
                   thread.thread_id,
                   thread.member_a_id,
                   thread.member_b_id,
                   thread.updated_at,
                   message.message_json,
                   (
                     SELECT COUNT(*)
                     FROM projection_direct_messages unread
                     WHERE unread.thread_id = thread.thread_id
                       AND unread.sender_member_id != ?1
                       AND unread.last_event_sequence > COALESCE(read_state.last_read_sequence, 0)
                   ) AS unread_count
                 FROM projection_direct_threads thread
                 JOIN projection_direct_messages message
                   ON message.message_id = thread.last_message_id
                 LEFT JOIN projection_direct_reads read_state
                   ON read_state.thread_id = thread.thread_id AND read_state.member_id = ?1
                 WHERE thread.member_a_id = ?1 OR thread.member_b_id = ?1
                 ORDER BY thread.updated_at DESC, thread.last_event_sequence DESC",
            )?;
            let rows = stmt.query_map(params![member_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?;
            let mut summaries = Vec::new();
            for row in rows {
                let (tid, ma, mb, updated_at, msg_json, unread) = row?;
                let other = if ma == member_id { mb } else { ma };
                let last_message: DirectMessage = serde_json::from_str(&msg_json)?;
                summaries.push(DirectThreadSummary {
                    thread_id: tid,
                    other_member_id: other,
                    last_message,
                    unread_count: unread.max(0) as u64,
                    updated_at,
                });
            }
            Ok(summaries)
        })
    }

    pub fn read_conversation(
        &self,
        member_id: &str,
        other_member_id: &str,
    ) -> StorageResult<DirectConversationSnapshot> {
        let thread_id = direct_thread_id(member_id, other_member_id);
        self.database.with_conn(|conn| {
            let rev_opt: Option<i64> = conn
                .prepare_cached(
                    "SELECT last_event_sequence FROM projection_direct_threads
                     WHERE thread_id = ?1 AND (member_a_id = ?2 OR member_b_id = ?2)",
                )?
                .query_row(params![thread_id, member_id], |r| r.get(0))
                .optional()?;
            let mut stmt = conn.prepare_cached(
                "SELECT message_json FROM projection_direct_messages
                 WHERE thread_id = ?1 ORDER BY last_event_sequence, message_id",
            )?;
            let rows = stmt.query_map(params![thread_id], |r| r.get::<_, String>(0))?;
            let mut messages = Vec::new();
            for raw in rows {
                messages.push(serde_json::from_str::<DirectMessage>(&raw?)?);
            }
            let through: i64 = conn
                .prepare_cached(
                    "SELECT last_read_sequence FROM projection_direct_reads
                     WHERE thread_id = ?1 AND member_id = ?2",
                )?
                .query_row(params![thread_id, member_id], |r| r.get(0))
                .optional()?
                .unwrap_or(0);
            let through_u64 = through.max(0) as u64;
            let unread: Vec<&DirectMessage> = messages
                .iter()
                .filter(|m| m.sender_member_id != member_id && m.sequence > through_u64)
                .collect();
            Ok(DirectConversationSnapshot {
                thread_id,
                other_member_id: other_member_id.to_string(),
                revision: rev_opt.unwrap_or(0).max(0) as u64,
                read_state: DirectConversationReadState {
                    unread_count: unread.len() as u64,
                    first_unread_message_id: unread.first().map(|m| m.id.clone()),
                    through_sequence: through_u64,
                },
                messages,
            })
        })
    }

    pub fn read_conversation_page(
        &self,
        member_id: &str,
        other_member_id: &str,
        anchor: &DirectConversationPageAnchor,
        requested_limit: usize,
    ) -> StorageResult<DirectConversationPage> {
        if requested_limit == 0 {
            return Err(StorageError::Validation(
                "The direct-message page limit is invalid.".to_string(),
            ));
        }
        let limit = requested_limit.min(DIRECT_PAGE_LIMIT);
        let thread_id = direct_thread_id(member_id, other_member_id);
        self.database.with_conn(|conn| {
            let rev_opt: Option<i64> = conn
                .prepare_cached(
                    "SELECT last_event_sequence FROM projection_direct_threads
                     WHERE thread_id = ?1 AND (member_a_id = ?2 OR member_b_id = ?2)",
                )?
                .query_row(params![thread_id, member_id], |r| r.get(0))
                .optional()?;

            let rows: Vec<(String, i64)> = match anchor {
                DirectConversationPageAnchor::Latest => {
                    let mut v = conn
                        .prepare_cached(
                            "SELECT message_json, last_event_sequence FROM projection_direct_messages
                             WHERE thread_id = ?1 ORDER BY last_event_sequence DESC, message_id DESC LIMIT ?2",
                        )?
                        .query_map(params![thread_id, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?;
                    v.reverse();
                    v
                }
                DirectConversationPageAnchor::Before { cursor } => {
                    let seq = decode_direct_cursor(cursor)? as i64;
                    let mut v = conn
                        .prepare_cached(
                            "SELECT message_json, last_event_sequence FROM projection_direct_messages
                             WHERE thread_id = ?1 AND last_event_sequence < ?2
                             ORDER BY last_event_sequence DESC, message_id DESC LIMIT ?3",
                        )?
                        .query_map(params![thread_id, seq, limit as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    v.reverse();
                    v
                }
                DirectConversationPageAnchor::Around { message_id } => {
                    let anchor_seq: Option<i64> = conn
                        .prepare_cached(
                            "SELECT last_event_sequence FROM projection_direct_messages
                             WHERE thread_id = ?1 AND message_id = ?2",
                        )?
                        .query_row(params![thread_id, message_id], |r| r.get(0))
                        .optional()?;
                    match anchor_seq {
                        None => Vec::new(),
                        Some(seq) => {
                            let older_lim = (limit / 2) + 1;
                            let mut older = conn
                                .prepare_cached(
                                    "SELECT message_json, last_event_sequence FROM projection_direct_messages
                                     WHERE thread_id = ?1 AND last_event_sequence <= ?2
                                     ORDER BY last_event_sequence DESC, message_id DESC LIMIT ?3",
                                )?
                                .query_map(params![thread_id, seq, older_lim as i64], |r| {
                                    Ok((r.get(0)?, r.get(1)?))
                                })?
                                .collect::<Result<Vec<_>, _>>()?;
                            older.reverse();
                            let newer_lim = limit.saturating_sub(older.len());
                            let newer = conn
                                .prepare_cached(
                                    "SELECT message_json, last_event_sequence FROM projection_direct_messages
                                     WHERE thread_id = ?1 AND last_event_sequence > ?2
                                     ORDER BY last_event_sequence, message_id LIMIT ?3",
                                )?
                                .query_map(params![thread_id, seq, newer_lim as i64], |r| {
                                    Ok((r.get(0)?, r.get(1)?))
                                })?
                                .collect::<Result<Vec<_>, _>>()?;
                            older.extend(newer);
                            older
                        }
                    }
                }
            };

            let first_seq = rows.first().map(|(_, s)| *s).unwrap_or(0);
            let mut messages = Vec::with_capacity(rows.len());
            for (mj, _) in rows {
                messages.push(serde_json::from_str::<DirectMessage>(&mj)?);
            }
            let (older_count, oldest_at) = if first_seq > 0 {
                let (cnt, oa): (i64, Option<String>) = conn
                    .prepare_cached(
                        "SELECT COUNT(*),
                           (SELECT created_at FROM projection_direct_messages
                            WHERE thread_id = ?1 ORDER BY last_event_sequence LIMIT 1)
                         FROM projection_direct_messages
                         WHERE thread_id = ?1 AND last_event_sequence < ?2",
                    )?
                    .query_row(params![thread_id, first_seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
                (cnt.max(0) as u64, oa)
            } else {
                (0, None)
            };
            let has_older = older_count > 0;
            let read_state = read_direct_state_from_db(conn, member_id, &thread_id)?;
            Ok(DirectConversationPage {
                thread_id,
                other_member_id: other_member_id.to_string(),
                messages,
                revision: rev_opt.unwrap_or(0).max(0) as u64,
                page_info: DirectConversationPageInfo {
                    has_older,
                    older_cursor: has_older
                        .then(|| encode_direct_cursor(first_seq as u64))
                        .transpose()?,
                    older_count: has_older.then_some(older_count),
                    oldest_at,
                },
                read_state,
            })
        })
    }

    pub fn send_message(&self, input: &SendDirectMessageInput) -> StorageResult<DirectMessage> {
        validate_direct_identifier(&input.sender_member_id, "senderMemberId")?;
        validate_direct_identifier(&input.recipient_member_id, "recipientMemberId")?;
        validate_direct_identifier(&input.client_message_id, "clientMessageId")?;
        let text = input.text.trim();
        if text.is_empty() {
            return Err(StorageError::Validation(
                "Direct message text is required.".to_string(),
            ));
        }
        if utf16_len(text) > INPUT_LIMITS.direct_message_text {
            return Err(StorageError::LimitExceeded(format!(
                "Direct message exceeds {} characters.",
                INPUT_LIMITS.direct_message_text
            )));
        }
        if input.sender_member_id == input.recipient_member_id {
            return Err(StorageError::Validation(
                "A member cannot send a direct message to themselves.".to_string(),
            ));
        }
        let (member_a, member_b) =
            sorted_member_ids(&input.sender_member_id, &input.recipient_member_id);
        let thread_id = direct_thread_id(member_a, member_b);
        let created_at = input.created_at.clone().unwrap_or_else(now_iso);
        let draft = DirectMessage {
            id: input.client_message_id.clone(),
            thread_id: thread_id.clone(),
            sender_member_id: input.sender_member_id.clone(),
            recipient_member_id: input.recipient_member_id.clone(),
            text: text.to_string(),
            created_at: created_at.clone(),
            sequence: 0,
        };
        let command_id = format!("direct-message:{}:{}", draft.sender_member_id, draft.id);
        let events = [OrchestrationEventInput {
            event_id: Uuid::new_v4().to_string(),
            aggregate_type: "direct-thread".to_string(),
            aggregate_id: thread_id.clone(),
            event_type: "direct-message.sent".to_string(),
            occurred_at: created_at.clone(),
            payload: serde_json::to_value(&draft)?,
        }];
        let receipt = self.database.dispatch_with_projection(
            &command_id,
            None,
            &events,
            |conn, sequences| {
                let seq = sequences.first().copied().unwrap_or(0);
                let mut stored = draft.clone();
                stored.sequence = seq.max(0) as u64;
                conn.execute(
                    "INSERT INTO projection_direct_threads (
                       thread_id, member_a_id, member_b_id, created_at, updated_at,
                       last_message_id, last_event_sequence
                     ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)
                     ON CONFLICT(thread_id) DO UPDATE SET
                       updated_at = excluded.updated_at,
                       last_message_id = excluded.last_message_id,
                       last_event_sequence = excluded.last_event_sequence",
                    params![thread_id, member_a, member_b, created_at, stored.id, seq],
                )?;
                conn.execute(
                    "INSERT INTO projection_direct_messages (
                       message_id, thread_id, sender_member_id, recipient_member_id, text,
                       created_at, message_json, last_event_sequence
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        stored.id,
                        stored.thread_id,
                        stored.sender_member_id,
                        stored.recipient_member_id,
                        stored.text,
                        stored.created_at,
                        serde_json::to_string(&stored)?,
                        seq
                    ],
                )?;
                Ok(stored)
            },
        )?;
        Ok(receipt.result)
    }

    pub fn mark_read(
        &self,
        member_id: &str,
        other_member_id: &str,
        through_sequence: u64,
    ) -> StorageResult<DirectConversationReadState> {
        let thread_id = direct_thread_id(member_id, other_member_id);
        let state_opt: Option<(i64, Option<i64>)> = self.database.with_conn(|conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT thread.last_event_sequence, read_state.last_read_sequence
                     FROM projection_direct_threads thread
                     LEFT JOIN projection_direct_reads read_state
                       ON read_state.thread_id = thread.thread_id AND read_state.member_id = ?1
                     WHERE thread.thread_id = ?2 AND (thread.member_a_id = ?1 OR thread.member_b_id = ?1)",
                )?
                .query_row(params![member_id, thread_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?)
        })?;
        let Some((last_event_seq, last_read_opt)) = state_opt else {
            return Ok(DirectConversationReadState {
                unread_count: 0,
                first_unread_message_id: None,
                through_sequence: 0,
            });
        };
        let last_event_u64 = last_event_seq.max(0) as u64;
        let last_read_u64 = last_read_opt.unwrap_or(0).max(0) as u64;
        let next_seq = last_read_u64.max(through_sequence.min(last_event_u64));
        if last_read_u64 >= next_seq {
            return self
                .database
                .with_conn(|c| read_direct_state_from_db(c, member_id, &thread_id));
        }
        let updated_at = now_iso();
        let command_id = format!("direct-read:{thread_id}:{member_id}:{next_seq}");
        let events = [OrchestrationEventInput {
            event_id: Uuid::new_v4().to_string(),
            aggregate_type: "direct-thread".to_string(),
            aggregate_id: thread_id.clone(),
            event_type: "direct-thread.read".to_string(),
            occurred_at: updated_at.clone(),
            payload: serde_json::json!({
                "memberId": member_id,
                "throughSequence": next_seq,
            }),
        }];
        let _ = self.database.dispatch_with_projection(
            &command_id,
            None,
            &events,
            |conn, _seq| {
                conn.execute(
                    "INSERT INTO projection_direct_reads
                       (thread_id, member_id, last_read_sequence, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(thread_id, member_id) DO UPDATE SET
                       last_read_sequence = MAX(last_read_sequence, excluded.last_read_sequence),
                       updated_at = excluded.updated_at",
                    params![thread_id, member_id, next_seq as i64, updated_at],
                )?;
                Ok(serde_json::Value::Null)
            },
        )?;
        self.database
            .with_conn(|c| read_direct_state_from_db(c, member_id, &thread_id))
    }
}

fn read_direct_state_from_db(
    conn: &rusqlite::Connection,
    member_id: &str,
    thread_id: &str,
) -> StorageResult<DirectConversationReadState> {
    let through: i64 = conn
        .prepare_cached(
            "SELECT last_read_sequence FROM projection_direct_reads
             WHERE thread_id = ?1 AND member_id = ?2",
        )?
        .query_row(params![thread_id, member_id], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    let unread_count: i64 = conn
        .prepare_cached(
            "SELECT COUNT(*) FROM projection_direct_messages
             WHERE thread_id = ?1 AND sender_member_id != ?2 AND last_event_sequence > ?3",
        )?
        .query_row(params![thread_id, member_id, through], |r| r.get(0))?;
    let first_unread_message_id: Option<String> = conn
        .prepare_cached(
            "SELECT message_id FROM projection_direct_messages
             WHERE thread_id = ?1 AND sender_member_id != ?2 AND last_event_sequence > ?3
             ORDER BY last_event_sequence, message_id LIMIT 1",
        )?
        .query_row(params![thread_id, member_id, through], |r| r.get(0))
        .optional()?;
    Ok(DirectConversationReadState {
        unread_count: unread_count.max(0) as u64,
        first_unread_message_id,
        through_sequence: through.max(0) as u64,
    })
}
