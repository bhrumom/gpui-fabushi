use gpui_telegram_core::types::{ChatId, MsgId, UserId};
use parking_lot::RwLock;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, oneshot, watch, Notify};

pub const DEFAULT_BOT_LOOP_MAX_HOPS: u32 = 6;
const CALLBACK_QUERY_TTL_MS: i64 = 300_000;
const INLINE_QUERY_TTL_MS: i64 = 60_000;
const BOT_HOP_WINDOW_MS: i64 = 30_000;

pub struct BotChannel {
    pub notify: Arc<Notify>,
    pub tx: broadcast::Sender<Value>,
    pub disconnect_tx: watch::Sender<u64>,
}

#[derive(Debug, Clone)]
pub struct PendingCallbackQuery {
    pub query_id: String,
    pub bot_user_id: i64,
    pub chat_id: ChatId,
    pub message_id: MsgId,
    pub from_user_id: UserId,
    pub created_at_ms: i64,
    pub answered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackResolveError {
    NotFound,
    WrongBot,
    AlreadyAnswered,
}

#[derive(Debug, Clone)]
pub struct InlineQueryAnswerPayload {
    pub results: Vec<Value>,
    pub cache_time: i64,
    pub is_personal: bool,
    pub next_offset: Option<String>,
    pub switch_pm_text: Option<String>,
    pub switch_pm_parameter: Option<String>,
    pub button: Option<Value>,
}

pub struct PendingInlineQuery {
    pub query_id: String,
    pub bot_user_id: i64,
    pub from_user_id: UserId,
    pub query: String,
    pub offset: String,
    pub responder: Option<oneshot::Sender<InlineQueryAnswerPayload>>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineResolveError {
    NotFound,
    WrongBot,
}

pub struct BotEventHub {
    channels: RwLock<HashMap<i64, Arc<BotChannel>>>,
    pending_callbacks: RwLock<HashMap<String, PendingCallbackQuery>>,
    pending_inline_queries: RwLock<HashMap<String, PendingInlineQuery>>,
    inline_cache: RwLock<HashMap<(i64, String, String, u64), (i64, InlineQueryAnswerPayload)>>,
    chat_bot_hops: RwLock<HashMap<ChatId, (u32, i64)>>,
    active_drafts: RwLock<HashMap<(i64, ChatId, i64), (String, i64)>>,
}

impl Default for BotEventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl BotEventHub {
    pub fn new() -> Self {
        Self {
            channels: RwLock::new(HashMap::new()),
            pending_callbacks: RwLock::new(HashMap::new()),
            pending_inline_queries: RwLock::new(HashMap::new()),
            inline_cache: RwLock::new(HashMap::new()),
            chat_bot_hops: RwLock::new(HashMap::new()),
            active_drafts: RwLock::new(HashMap::new()),
        }
    }

    pub fn channel_for(&self, bot_user_id: i64) -> Arc<BotChannel> {
        if let Some(existing) = self.channels.read().get(&bot_user_id).cloned() {
            return existing;
        }
        let mut guard = self.channels.write();
        guard
            .entry(bot_user_id)
            .or_insert_with(|| {
                let (tx, _) = broadcast::channel(256);
                let (disconnect_tx, _) = watch::channel(0u64);
                Arc::new(BotChannel {
                    notify: Arc::new(Notify::new()),
                    tx,
                    disconnect_tx,
                })
            })
            .clone()
    }

    pub fn publish_update(&self, bot_user_id: i64, full_update: Value) {
        let ch = self.channel_for(bot_user_id);
        ch.notify.notify_waiters();
        let _ = ch.tx.send(full_update);
    }

    pub fn disconnect_bot_ws(&self, bot_user_id: i64) {
        let ch = self.channel_for(bot_user_id);
        ch.disconnect_tx.send_modify(|v| *v = v.wrapping_add(1));
        ch.notify.notify_waiters();
    }

    pub fn shutdown_all(&self) {
        let channels: Vec<Arc<BotChannel>> = self.channels.read().values().cloned().collect();
        for ch in channels {
            ch.disconnect_tx.send_modify(|v| *v = v.wrapping_add(1));
            ch.notify.notify_waiters();
        }
        self.pending_inline_queries.write().clear();
    }

    pub fn register_callback_query(&self, pending: PendingCallbackQuery) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut map = self.pending_callbacks.write();
        if map.len() >= 1024 {
            map.retain(|_, v| now_ms.saturating_sub(v.created_at_ms) <= CALLBACK_QUERY_TTL_MS);
        }
        map.insert(pending.query_id.clone(), pending);
    }

    pub fn resolve_callback_query(
        &self,
        query_id: &str,
        bot_user_id: i64,
    ) -> Result<PendingCallbackQuery, CallbackResolveError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut map = self.pending_callbacks.write();
        map.retain(|_, v| now_ms.saturating_sub(v.created_at_ms) <= CALLBACK_QUERY_TTL_MS);
        let Some(entry) = map.get_mut(query_id) else {
            return Err(CallbackResolveError::NotFound);
        };
        if entry.bot_user_id != bot_user_id {
            return Err(CallbackResolveError::WrongBot);
        }
        if entry.answered {
            return Err(CallbackResolveError::AlreadyAnswered);
        }
        entry.answered = true;
        Ok(entry.clone())
    }

    pub fn register_inline_query(
        &self,
        query_id: String,
        bot_user_id: i64,
        from_user_id: UserId,
        query: String,
        offset: String,
    ) -> oneshot::Receiver<InlineQueryAnswerPayload> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (tx, rx) = oneshot::channel();
        let mut map = self.pending_inline_queries.write();
        if map.len() >= 1024 {
            map.retain(|_, v| now_ms.saturating_sub(v.created_at_ms) <= INLINE_QUERY_TTL_MS);
        }
        map.insert(
            query_id.clone(),
            PendingInlineQuery {
                query_id,
                bot_user_id,
                from_user_id,
                query,
                offset,
                responder: Some(tx),
                created_at_ms: now_ms,
            },
        );
        rx
    }

    pub fn register_passive_inline_query(
        &self,
        query_id: String,
        bot_user_id: i64,
        from_user_id: UserId,
    ) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut map = self.pending_inline_queries.write();
        if map.len() >= 1024 {
            map.retain(|_, v| now_ms.saturating_sub(v.created_at_ms) <= INLINE_QUERY_TTL_MS);
        }
        map.insert(
            query_id.clone(),
            PendingInlineQuery {
                query_id,
                bot_user_id,
                from_user_id,
                query: String::new(),
                offset: String::new(),
                responder: None,
                created_at_ms: now_ms,
            },
        );
    }

    pub fn remove_pending_inline_query(&self, query_id: &str) {
        self.pending_inline_queries.write().remove(query_id);
    }

    pub fn resolve_inline_query(
        &self,
        query_id: &str,
        bot_user_id: i64,
        answer: InlineQueryAnswerPayload,
    ) -> Result<(), InlineResolveError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut map = self.pending_inline_queries.write();
        map.retain(|_, v| now_ms.saturating_sub(v.created_at_ms) <= INLINE_QUERY_TTL_MS);
        let Some(existing_bot) = map.get(query_id).map(|p| p.bot_user_id) else {
            return Err(InlineResolveError::NotFound);
        };
        if existing_bot != bot_user_id {
            return Err(InlineResolveError::WrongBot);
        }
        let Some(pending) = map.remove(query_id) else {
            return Err(InlineResolveError::NotFound);
        };
        drop(map);

        if answer.cache_time > 0 && (!pending.query.is_empty() || !pending.offset.is_empty()) {
            let scope_uid = if answer.is_personal {
                pending.from_user_id.0
            } else {
                0
            };
            let expires_ms = now_ms.saturating_add(answer.cache_time.saturating_mul(1000));
            let mut cache = self.inline_cache.write();
            if cache.len() >= 1024 {
                cache.retain(|_, (exp, _)| *exp > now_ms);
            }
            cache.insert(
                (bot_user_id, pending.query, pending.offset, scope_uid),
                (expires_ms, answer.clone()),
            );
        }

        if let Some(tx) = pending.responder {
            let _ = tx.send(answer);
        }
        Ok(())
    }

    pub fn get_cached_inline_answer(
        &self,
        bot_user_id: i64,
        query: &str,
        offset: &str,
        user_id: u64,
    ) -> Option<InlineQueryAnswerPayload> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let cache = self.inline_cache.read();
        if let Some((exp, payload)) = cache.get(&(
            bot_user_id,
            query.to_string(),
            offset.to_string(),
            user_id,
        )) {
            if *exp > now_ms {
                return Some(payload.clone());
            }
        }
        if let Some((exp, payload)) = cache.get(&(
            bot_user_id,
            query.to_string(),
            offset.to_string(),
            0,
        )) {
            if *exp > now_ms {
                return Some(payload.clone());
            }
        }
        None
    }

    pub fn record_bot_group_hop(&self, chat_id: ChatId, max_hops: u32) -> Result<u32, u32> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut hops = self.chat_bot_hops.write();
        let entry = hops.entry(chat_id).or_insert((0, now_ms));
        if now_ms.saturating_sub(entry.1) > BOT_HOP_WINDOW_MS {
            entry.0 = 0;
        }
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now_ms;
        if entry.0 > max_hops {
            Err(entry.0)
        } else {
            Ok(entry.0)
        }
    }

    pub fn reset_chat_hops(&self, chat_id: ChatId) {
        self.chat_bot_hops.write().remove(&chat_id);
    }

    pub fn upsert_streaming_draft(
        &self,
        bot_user_id: i64,
        chat_id: ChatId,
        draft_id: i64,
        text: String,
    ) -> i64 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut drafts = self.active_drafts.write();
        if drafts.len() >= 2048 {
            drafts.retain(|_, (_, ts)| now_ms.saturating_sub(*ts) <= 300_000);
        }
        drafts.insert((bot_user_id, chat_id, draft_id), (text, now_ms));
        now_ms
    }

    pub fn clear_bot_drafts(&self, bot_user_id: i64, chat_id: ChatId) {
        self.active_drafts
            .write()
            .retain(|(b, c, _), _| *b != bot_user_id || *c != chat_id);
    }
}
