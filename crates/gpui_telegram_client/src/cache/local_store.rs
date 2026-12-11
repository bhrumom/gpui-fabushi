use crate::cache::sqlite_cache::{
    CachedChatHistorySnapshot, CachedMediaEntry, META_CREATIONS_LAST_REVISION,
    PersistedLocalChatMessage, PersistedPendingBotArchive, PersistedSideChatMessage,
    PersistedSideChatThread, SqliteClientCache, sort_public_catalog_items,
    sort_user_creation_states, sort_user_creations,
};
use crate::net::hermes_client::{HermesRichChatDto, HermesRichMessageDto};
use crate::net::http_client::{ChatSummary, HistoricalMessage};
use gpui_telegram_core::error::Result;
use gpui_telegram_core::types::{ChatId, MessageId, UserId};
use gpui_telegram_proto::automation_apps::{AutomationAppDetail, InstalledAutomationApp};
use gpui_telegram_proto::contracts::auth::ContactDto;
use gpui_telegram_proto::contracts::{ChatDetailDto, ChatFolderDto, DraftDto};
use gpui_telegram_proto::creations::{
    CreationKind, CreationReviewStatus, PublicCatalogItemDto, UserCreationDto, UserCreationStateDto,
};
use gpui_telegram_proto::message::{MessageContent, MessageItem, ReactionCount};
use gpui_telegram_proto::{PollCard, TodoCard};
use parking_lot::RwLock;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_CACHED_HISTORY_MESSAGES_PER_CHAT: usize = 100;
const MAX_LOCAL_CHAT_MESSAGES_PER_CHAT: usize = 200;
const META_KEY_LAST_ACTIVE_CHAT_ID: &str = "last_active_chat_id";
const META_KEY_USER_DISPLAY_NAME: &str = "cached_user_display_name";

#[inline]
fn message_sort_key(msg: &MessageItem) -> (i64, i64) {
    (msg.date.timestamp_millis(), msg.id.0)
}

#[inline]
fn explicit_msg_expiry_ms(msg: &MessageItem) -> Option<i64> {
    msg.expires_at_ms.or_else(|| {
        msg.ttl_seconds.filter(|&ttl| ttl > 0).map(|ttl| {
            msg.date
                .timestamp_millis()
                .saturating_add(ttl as i64 * 1000)
        })
    })
}

/// Per-chat ordered message store providing O(log M) upsert/delete/lookup and O(1) nonce dedup.
#[derive(Debug, Default)]
struct ChatMessageIndex {
    ordered: BTreeMap<(i64, i64), MessageItem>,
    by_id: HashMap<MessageId, (i64, i64)>,
    by_nonce: HashMap<u64, MessageId>,
}

impl ChatMessageIndex {
    fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    fn get(&self, id: MessageId) -> Option<&MessageItem> {
        let key = self.by_id.get(&id)?;
        self.ordered.get(key)
    }

    fn get_mut(&mut self, id: MessageId) -> Option<&mut MessageItem> {
        let key = *self.by_id.get(&id)?;
        self.ordered.get_mut(&key)
    }

    fn insert(&mut self, msg: MessageItem) -> (Option<MessageItem>, Option<MessageItem>) {
        // 1. Remove any prior message sharing the same MessageId in O(log M).
        let replaced_same_id = self.remove_by_id(msg.id);

        // 2. Remove any optimistic message sharing the same client_nonce with a different ID in O(log M).
        let removed_stale_nonce = msg.client_nonce.and_then(|nonce| {
            let existing_id = *self.by_nonce.get(&nonce)?;
            if existing_id != msg.id {
                self.remove_by_id(existing_id)
            } else {
                None
            }
        });

        let sort_key = message_sort_key(&msg);
        let id = msg.id;
        if let Some(nonce) = msg.client_nonce {
            self.by_nonce.insert(nonce, id);
        }
        self.by_id.insert(id, sort_key);
        self.ordered.insert(sort_key, msg);
        (replaced_same_id, removed_stale_nonce)
    }

    fn remove_by_id(&mut self, id: MessageId) -> Option<MessageItem> {
        let key = self.by_id.remove(&id)?;
        let removed = self.ordered.remove(&key)?;
        if let Some(nonce) = removed.client_nonce {
            if self.by_nonce.get(&nonce).copied() == Some(id) {
                self.by_nonce.remove(&nonce);
            }
        }
        Some(removed)
    }

    fn ack_nonce(&mut self, client_nonce: u64, assigned_id: MessageId) -> Option<(MessageId, MessageItem)> {
        let old_id = *self.by_nonce.get(&client_nonce)?;
        let old_key = self.by_id.remove(&old_id)?;
        let mut item = self.ordered.remove(&old_key)?;
        item.id = assigned_id;
        // If another message already held assigned_id, replace it cleanly.
        if old_id != assigned_id {
            let _ = self.remove_by_id(assigned_id);
        }
        let new_key = message_sort_key(&item);
        self.by_id.insert(assigned_id, new_key);
        self.by_nonce.insert(client_nonce, assigned_id);
        let cloned = item.clone();
        self.ordered.insert(new_key, item);
        Some((old_id, cloned))
    }

    fn values(&self) -> impl Iterator<Item = &MessageItem> {
        self.ordered.values()
    }

    fn to_vec(&self) -> Vec<MessageItem> {
        self.ordered.values().cloned().collect()
    }
}

#[derive(Debug, Clone)]
struct DialogSummarySlot {
    summary: Option<ChatSummary>,
    prev: Option<usize>,
    next: Option<usize>,
}

/// O(1) indexed arena doubly-linked dialog summary list: performs a single `HashMap` lookup
/// followed by direct `Vec` slot-index pointer splices (zero O(D) shifts and zero multi-hash walks).
#[derive(Debug, Default)]
struct IndexedDialogSummaries {
    slots: Vec<DialogSummarySlot>,
    chat_to_slot: HashMap<u64, usize>,
    free_slots: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl IndexedDialogSummaries {
    fn from_slice(chats: &[ChatSummary]) -> Self {
        let mut out = Self {
            slots: Vec::with_capacity(chats.len()),
            chat_to_slot: HashMap::with_capacity(chats.len()),
            free_slots: Vec::new(),
            head: None,
            tail: None,
        };
        for chat in chats {
            out.push_back_or_update(chat.clone());
        }
        out
    }

    fn push_back_or_update(&mut self, summary: ChatSummary) {
        let cid = summary.chat_id;
        if let Some(&idx) = self.chat_to_slot.get(&cid) {
            self.slots[idx].summary = Some(summary);
            return;
        }
        let prev = self.tail;
        let idx = if let Some(reused) = self.free_slots.pop() {
            self.slots[reused] = DialogSummarySlot {
                summary: Some(summary),
                prev,
                next: None,
            };
            reused
        } else {
            let idx = self.slots.len();
            self.slots.push(DialogSummarySlot {
                summary: Some(summary),
                prev,
                next: None,
            });
            idx
        };
        self.chat_to_slot.insert(cid, idx);
        if let Some(old_tail) = prev {
            self.slots[old_tail].next = Some(idx);
        } else {
            self.head = Some(idx);
        }
        self.tail = Some(idx);
    }

    fn is_empty(&self) -> bool {
        self.chat_to_slot.is_empty()
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.chat_to_slot.clear();
        self.free_slots.clear();
        self.head = None;
        self.tail = None;
    }

    fn to_vec(&self) -> Vec<ChatSummary> {
        let mut out = Vec::with_capacity(self.chat_to_slot.len());
        let mut cur = self.head;
        while let Some(idx) = cur {
            let slot = &self.slots[idx];
            if let Some(ref s) = slot.summary {
                out.push(s.clone());
            }
            cur = slot.next;
        }
        out
    }

    fn remove(&mut self, chat_id: u64) -> bool {
        let Some(idx) = self.chat_to_slot.remove(&chat_id) else {
            return false;
        };
        let prev = self.slots[idx].prev;
        let next = self.slots[idx].next;
        if let Some(p) = prev {
            self.slots[p].next = next;
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            self.slots[n].prev = prev;
        } else {
            self.tail = prev;
        }
        self.slots[idx].summary = None;
        self.slots[idx].prev = None;
        self.slots[idx].next = None;
        self.free_slots.push(idx);
        true
    }

    fn set_unread_count(
        &mut self,
        chat_id: u64,
        unread_count: u32,
        return_clone: bool,
    ) -> Option<ChatSummary> {
        let &idx = self.chat_to_slot.get(&chat_id)?;
        let summary = self.slots[idx].summary.as_mut()?;
        summary.unread_count = unread_count;
        return_clone.then(|| summary.clone())
    }

    fn set_title(
        &mut self,
        chat_id: u64,
        title: String,
        return_clone: bool,
    ) -> Option<ChatSummary> {
        let &idx = self.chat_to_slot.get(&chat_id)?;
        let summary = self.slots[idx].summary.as_mut()?;
        if summary.title == title {
            return None;
        }
        summary.title = title;
        return_clone.then(|| summary.clone())
    }

    fn update_preview_move_to_front(
        &mut self,
        chat_id: u64,
        last_message: String,
        updated_at_ms: i64,
        unread_delta: Option<i32>,
        return_clone: bool,
    ) -> Option<ChatSummary> {
        let &idx = self.chat_to_slot.get(&chat_id)?;
        let (prev, next, updated_summary) = {
            let slot = &mut self.slots[idx];
            let summary = slot.summary.as_mut()?;
            summary.last_message = Some(last_message);
            summary.updated_at = Some(updated_at_ms);
            if let Some(delta) = unread_delta {
                if delta > 0 {
                    summary.unread_count = summary.unread_count.saturating_add(delta as u32);
                } else if delta == 0 {
                    summary.unread_count = 0;
                }
            }
            (slot.prev, slot.next, return_clone.then(|| summary.clone()))
        };

        if self.head != Some(idx) {
            // Unlink in O(1) via direct arena index
            if let Some(p) = prev {
                self.slots[p].next = next;
            }
            if let Some(n) = next {
                self.slots[n].prev = prev;
            } else {
                self.tail = prev;
            }

            // Splice at head in O(1) via direct arena index
            let old_head = self.head;
            self.slots[idx].prev = None;
            self.slots[idx].next = old_head;
            if let Some(oh) = old_head {
                self.slots[oh].prev = Some(idx);
            } else {
                self.tail = Some(idx);
            }
            self.head = Some(idx);
        }

        updated_summary
    }
}

#[derive(Debug, Default)]
struct LocalCacheState {
    owner_scope: Option<(String, u64)>,
    messages: HashMap<ChatId, ChatMessageIndex>,
    /// O(1) global secondary index: `MessageId` -> `ChatId` (for `cid.0 > 0 && mid.0 > 0`).
    msg_to_chat: HashMap<MessageId, ChatId>,
    /// O(1) global secondary index for reaction-only records: `MessageId` -> `ChatId`.
    reaction_msg_to_chat: HashMap<MessageId, ChatId>,
    /// O(R_chat) reverse index of message IDs having reactions per chat.
    chat_reaction_ids: HashMap<ChatId, HashSet<MessageId>>,
    /// O(1) global optimistic nonce -> `(ChatId, MessageId)` lookup for `ack_client_nonce`.
    nonce_to_chat: HashMap<u64, (ChatId, MessageId)>,
    /// Per-message explicit TTL expirations `(ChatId, MessageId) -> expires_at_ms`.
    explicit_ttl_msgs: HashMap<(ChatId, MessageId), i64>,
    message_reactions: HashMap<(ChatId, MessageId), Vec<ReactionCount>>,
    chats: HashMap<ChatId, ChatDetailDto>,
    drafts: HashMap<ChatId, DraftDto>,
    folders: Vec<ChatFolderDto>,
    chat_ttls: HashMap<ChatId, u32>,
    pinned_ids: HashMap<ChatId, Vec<MessageId>>,
    read_inbox_max: HashMap<ChatId, MessageId>,
    read_outbox_max: HashMap<ChatId, MessageId>,
    media_entries: HashMap<String, CachedMediaEntry>,
    mem_media_bytes: HashMap<String, Vec<u8>>,
    user_creations: HashMap<String, UserCreationDto>,
    creations_last_revision: i64,
    user_creation_states: HashMap<String, UserCreationStateDto>,
    public_catalog: HashMap<String, (PublicCatalogItemDto, i64)>,
    cache_meta: HashMap<String, String>,
    installed_automation_apps: HashMap<String, InstalledAutomationApp>,
    cached_automation_apps: HashMap<String, AutomationAppDetail>,
    cached_dialog_summaries: IndexedDialogSummaries,
    cached_rich_chats: HashMap<u64, HermesRichChatDto>,
    cached_chat_histories: HashMap<u64, CachedChatHistorySnapshot>,
    local_chat_messages: HashMap<u64, Vec<PersistedLocalChatMessage>>,
    side_chat_threads: HashMap<u64, Vec<PersistedSideChatThread>>,
    side_chat_messages: HashMap<(u64, String), Vec<PersistedSideChatMessage>>,
    pending_local_bot_archives: HashMap<u64, Vec<PersistedPendingBotArchive>>,
    cached_contacts: Vec<ContactDto>,
    last_active_chat_id: Option<u64>,
    cached_user_display_name: Option<String>,
    local_aead_key: Option<[u8; 32]>,
}

impl LocalCacheState {
    fn set_reaction_entry(&mut self, chat_id: ChatId, message_id: MessageId, reactions: Vec<ReactionCount>) {
        if reactions.is_empty() {
            self.remove_reaction_entry(chat_id, message_id);
        } else {
            self.message_reactions.insert((chat_id, message_id), reactions);
            self.chat_reaction_ids
                .entry(chat_id)
                .or_default()
                .insert(message_id);
            if chat_id.0 > 0 && message_id.0 > 0 {
                self.reaction_msg_to_chat.insert(message_id, chat_id);
            }
        }
    }

    fn remove_reaction_entry(
        &mut self,
        chat_id: ChatId,
        message_id: MessageId,
    ) -> Option<Vec<ReactionCount>> {
        let prev = self.message_reactions.remove(&(chat_id, message_id));
        if let Some(set) = self.chat_reaction_ids.get_mut(&chat_id) {
            set.remove(&message_id);
            if set.is_empty() {
                self.chat_reaction_ids.remove(&chat_id);
            }
        }
        if self.reaction_msg_to_chat.get(&message_id).copied() == Some(chat_id) {
            self.reaction_msg_to_chat.remove(&message_id);
        }
        prev
    }

    fn index_message_metadata(&mut self, chat_id: ChatId, msg: &MessageItem) {
        if chat_id.0 > 0 && msg.id.0 > 0 {
            self.msg_to_chat.insert(msg.id, chat_id);
        }
        if let Some(nonce) = msg.client_nonce {
            self.nonce_to_chat.insert(nonce, (chat_id, msg.id));
        }
        if let Some(exp) = explicit_msg_expiry_ms(msg) {
            self.explicit_ttl_msgs.insert((chat_id, msg.id), exp);
        } else {
            self.explicit_ttl_msgs.remove(&(chat_id, msg.id));
        }
    }

    fn unindex_message_metadata(&mut self, chat_id: ChatId, removed: &MessageItem) {
        if self.msg_to_chat.get(&removed.id).copied() == Some(chat_id) {
            self.msg_to_chat.remove(&removed.id);
        }
        if let Some(nonce) = removed.client_nonce {
            if self.nonce_to_chat.get(&nonce).copied() == Some((chat_id, removed.id)) {
                self.nonce_to_chat.remove(&nonce);
            }
        }
        self.explicit_ttl_msgs.remove(&(chat_id, removed.id));
    }
}

#[derive(Default, Clone)]
struct ClearHookList(Arc<parking_lot::Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>>);

impl std::fmt::Debug for ClearHookList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.0.lock().len();
        f.debug_tuple("ClearHookList").field(&len).finish()
    }
}

#[derive(Debug, Default, Clone)]
pub struct LocalStore {
    state: Arc<RwLock<LocalCacheState>>,
    sqlite: Option<Arc<SqliteClientCache>>,
    clear_hooks: ClearHookList,
}

impl LocalStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_with_dir(base_dir: impl AsRef<Path>) -> Result<Self> {
        let db = Arc::new(SqliteClientCache::open(base_dir.as_ref())?);
        let owner_scope = db.load_owner_scope();
        let raw_messages = db.load_messages()?;
        let mut message_reactions = db.load_message_reactions()?;
        let mut messages: HashMap<ChatId, ChatMessageIndex> =
            HashMap::with_capacity(raw_messages.len());
        let mut msg_to_chat = HashMap::new();
        let mut nonce_to_chat = HashMap::new();
        let mut explicit_ttl_msgs = HashMap::new();

        for (cid, list) in raw_messages {
            let mut bucket = ChatMessageIndex::default();
            for mut m in list {
                if let Some(rx) = message_reactions.get(&(cid, m.id)) {
                    m.reactions = rx.clone();
                } else if !m.reactions.is_empty() {
                    message_reactions.insert((cid, m.id), m.reactions.clone());
                }
                if cid.0 > 0 && m.id.0 > 0 {
                    msg_to_chat.insert(m.id, cid);
                }
                if let Some(nonce) = m.client_nonce {
                    nonce_to_chat.insert(nonce, (cid, m.id));
                }
                if let Some(exp) = explicit_msg_expiry_ms(&m) {
                    explicit_ttl_msgs.insert((cid, m.id), exp);
                }
                bucket.insert(m);
            }
            if !bucket.is_empty() {
                messages.insert(cid, bucket);
            }
        }

        let mut reaction_msg_to_chat = HashMap::with_capacity(message_reactions.len());
        let mut chat_reaction_ids: HashMap<ChatId, HashSet<MessageId>> = HashMap::new();
        for &(cid, mid) in message_reactions.keys() {
            chat_reaction_ids.entry(cid).or_default().insert(mid);
            if cid.0 > 0 && mid.0 > 0 {
                reaction_msg_to_chat.insert(mid, cid);
            }
        }

        let chats = db.load_chats()?;
        let drafts = db.load_drafts()?;
        let folders = db.load_folders()?;
        let chat_ttls = db.load_chat_ttls()?;
        let (read_inbox_max, read_outbox_max) = db.load_read_states()?;
        let media_entries = db.load_media_index()?;
        let user_creations = db.load_all_user_creations()?;
        let creations_last_revision = db.load_creations_last_revision()?;
        let user_creation_states = db.load_user_creation_states_map()?;
        let public_catalog = db.load_public_catalog_entries()?;
        let mut cache_meta = HashMap::new();
        if let Ok(Some(raw_rev)) = db.get_meta(META_CREATIONS_LAST_REVISION) {
            cache_meta.insert(META_CREATIONS_LAST_REVISION.to_string(), raw_rev);
        }
        let installed_automation_apps = db.load_installed_automation_apps()?;
        let cached_automation_apps = db.load_cached_automation_apps()?;
        let raw_dialog_summaries = db.load_cached_dialog_summaries().unwrap_or_default();
        let cached_dialog_summaries = IndexedDialogSummaries::from_slice(&raw_dialog_summaries);
        let cached_rich_chats = db.load_cached_rich_chats().unwrap_or_default();
        let cached_chat_histories = db.load_cached_chat_histories().unwrap_or_default();
        let local_chat_messages = db.load_local_chat_messages().unwrap_or_default();
        let side_chat_threads = db.load_side_chat_threads().unwrap_or_default();
        let side_chat_messages = db.load_side_chat_messages().unwrap_or_default();
        let pending_local_bot_archives = db.load_pending_local_bot_archives().unwrap_or_default();
        let cached_contacts = db.load_cached_contacts().unwrap_or_default();
        let last_active_chat_id = db
            .load_meta_value(META_KEY_LAST_ACTIVE_CHAT_ID)
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&id| id > 0);
        let cached_user_display_name = db
            .load_meta_value(META_KEY_USER_DISPLAY_NAME)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let state = LocalCacheState {
            owner_scope,
            messages,
            msg_to_chat,
            reaction_msg_to_chat,
            chat_reaction_ids,
            nonce_to_chat,
            explicit_ttl_msgs,
            message_reactions,
            chats,
            drafts,
            folders,
            chat_ttls,
            pinned_ids: HashMap::new(),
            read_inbox_max,
            read_outbox_max,
            media_entries,
            mem_media_bytes: HashMap::new(),
            user_creations,
            creations_last_revision,
            user_creation_states,
            public_catalog,
            cache_meta,
            installed_automation_apps,
            cached_automation_apps,
            cached_dialog_summaries,
            cached_rich_chats,
            cached_chat_histories,
            local_chat_messages,
            side_chat_threads,
            side_chat_messages,
            pending_local_bot_archives,
            cached_contacts,
            last_active_chat_id,
            cached_user_display_name,
            local_aead_key: None,
        };
        Ok(Self {
            state: Arc::new(RwLock::new(state)),
            sqlite: Some(db),
            clear_hooks: ClearHookList::default(),
        })
    }

    pub(crate) fn register_clear_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.clear_hooks.0.lock().push(hook);
    }

    pub(crate) fn sqlite_cache(&self) -> Option<Arc<SqliteClientCache>> {
        self.sqlite.clone()
    }

    /// Synchronously checkpoints the SQLite WAL journal to `client_cache.db` before process exit
    /// or self-update relaunch so all committed messages survive abrupt termination.
    pub fn flush_and_checkpoint(&self) {
        if let Some(db) = &self.sqlite {
            db.checkpoint_wal();
        }
    }

    pub fn max_outbox_nonce(&self) -> u64 {
        self.sqlite
            .as_ref()
            .map(|db| db.max_outbox_nonce())
            .unwrap_or(0)
    }

    pub fn cache_dir(&self) -> Option<PathBuf> {
        self.sqlite.as_ref().map(|db| db.base_dir().to_path_buf())
    }

    pub fn owner_scope(&self) -> Option<(String, u64)> {
        self.state.read().owner_scope.clone()
    }

    pub fn has_any_cached_data(&self) -> bool {
        let g = self.state.read();
        !g.messages.is_empty()
            || !g.message_reactions.is_empty()
            || !g.chats.is_empty()
            || !g.drafts.is_empty()
            || !g.folders.is_empty()
            || !g.chat_ttls.is_empty()
            || !g.pinned_ids.is_empty()
            || !g.read_inbox_max.is_empty()
            || !g.read_outbox_max.is_empty()
            || !g.media_entries.is_empty()
            || !g.mem_media_bytes.is_empty()
            || !g.user_creations.is_empty()
            || !g.user_creation_states.is_empty()
            || !g.installed_automation_apps.is_empty()
            || !g.cached_dialog_summaries.is_empty()
            || !g.cached_rich_chats.is_empty()
            || !g.cached_chat_histories.is_empty()
            || !g.local_chat_messages.is_empty()
            || !g.side_chat_threads.is_empty()
            || !g.side_chat_messages.is_empty()
            || !g.pending_local_bot_archives.is_empty()
            || !g.cached_contacts.is_empty()
            || g.last_active_chat_id.is_some()
            || g.cached_user_display_name.is_some()
    }

    /// Binds `(server_url, user_id)` as the owner of this cache, automatically clearing any
    /// prior account's (or unscoped legacy) private messages, `is_chosen_by_me` reactions,
    /// chats, drafts, media index, and read cursors if a different account or server previously
    /// owned or populated the SQLite store.
    pub fn bind_account_scope(&self, server_url: &str, user_id: u64) {
        if user_id == 0 {
            return;
        }
        let norm_srv = server_url.trim().trim_end_matches('/').to_string();
        let should_clear = {
            let guard = self.state.read();
            match &guard.owner_scope {
                Some((prev_srv, prev_uid)) => {
                    *prev_uid != user_id
                        || (!norm_srv.is_empty() && !prev_srv.is_empty() && *prev_srv != norm_srv)
                }
                None => {
                    // Never adopt pre-existing unscoped rows into a newly authenticated account.
                    !guard.messages.is_empty()
                        || !guard.message_reactions.is_empty()
                        || !guard.chats.is_empty()
                        || !guard.drafts.is_empty()
                        || !guard.folders.is_empty()
                        || !guard.media_entries.is_empty()
                        || !guard.mem_media_bytes.is_empty()
                        || !guard.user_creations.is_empty()
                        || !guard.user_creation_states.is_empty()
                        || !guard.installed_automation_apps.is_empty()
                        || !guard.cached_dialog_summaries.is_empty()
                        || !guard.cached_rich_chats.is_empty()
                        || !guard.cached_chat_histories.is_empty()
                        || !guard.local_chat_messages.is_empty()
                        || !guard.side_chat_threads.is_empty()
                        || !guard.side_chat_messages.is_empty()
                        || !guard.pending_local_bot_archives.is_empty()
                        || !guard.cached_contacts.is_empty()
                        || guard.last_active_chat_id.is_some()
                        || guard.cached_user_display_name.is_some()
                }
            }
        };
        if should_clear {
            self.clear_all();
        }
        self.state.write().owner_scope = Some((norm_srv.clone(), user_id));
        if let Some(db) = &self.sqlite {
            db.save_owner_scope(&norm_srv, user_id);
        }
    }

    /// O(1) lookup of owning `ChatId` for a message via global secondary indexes
    /// (`msg_to_chat` + `reaction_msg_to_chat`), eliminating O(TotalMsgs) full scans.
    pub fn find_chat_id_for_message(&self, msg_id: MessageId) -> Option<ChatId> {
        if msg_id.0 <= 0 {
            return None;
        }
        let guard = self.state.read();
        guard
            .msg_to_chat
            .get(&msg_id)
            .or_else(|| guard.reaction_msg_to_chat.get(&msg_id))
            .copied()
    }

    pub fn clear_all(&self) {
        {
            let mut guard = self.state.write();
            guard.owner_scope = None;
            guard.messages.clear();
            guard.msg_to_chat.clear();
            guard.reaction_msg_to_chat.clear();
            guard.chat_reaction_ids.clear();
            guard.nonce_to_chat.clear();
            guard.explicit_ttl_msgs.clear();
            guard.message_reactions.clear();
            guard.chats.clear();
            guard.drafts.clear();
            guard.folders.clear();
            guard.chat_ttls.clear();
            guard.pinned_ids.clear();
            guard.read_inbox_max.clear();
            guard.read_outbox_max.clear();
            guard.media_entries.clear();
            guard.user_creations.clear();
            guard.creations_last_revision = 0;
            guard.user_creation_states.clear();
            guard.public_catalog.clear();
            guard.cache_meta.clear();
            guard.installed_automation_apps.clear();
            guard.cached_automation_apps.clear();
            guard.mem_media_bytes.clear();
            guard.cached_dialog_summaries.clear();
            guard.cached_rich_chats.clear();
            guard.cached_chat_histories.clear();
            guard.local_chat_messages.clear();
            guard.side_chat_threads.clear();
            guard.side_chat_messages.clear();
            guard.pending_local_bot_archives.clear();
            guard.cached_contacts.clear();
            guard.last_active_chat_id = None;
            guard.cached_user_display_name = None;
            guard.local_aead_key = None;
        }
        if let Some(db) = &self.sqlite {
            let key_path = db.base_dir().join(".e2ee_cache.key");
            let _ = std::fs::remove_file(key_path);
            db.clear_all();
        }
        let hooks = self.clear_hooks.0.lock().clone();
        for hook in hooks {
            hook();
        }
    }

    /// Inserts or updates a message in O(log M) using `ChatMessageIndex` (`BTreeMap` + `HashMap`
    /// secondary indexes), replacing the prior O(M) `retain` + `sort_by_key` per message.
    pub fn insert_message(&self, mut message: MessageItem) {
        let mut stale_ids = Vec::new();
        let synced_reactions: Option<Vec<ReactionCount>>;
        {
            let mut guard = self.state.write();
            let chat_id = message.chat_id;
            let msg_id = message.id;

            if !message.reactions.is_empty() {
                guard.set_reaction_entry(chat_id, msg_id, message.reactions.clone());
                synced_reactions = Some(message.reactions.clone());
            } else if let Some(cached_rx) = guard
                .message_reactions
                .get(&(chat_id, msg_id))
                .cloned()
            {
                message.reactions = cached_rx;
                synced_reactions = None;
            } else {
                synced_reactions = None;
            }

            let (replaced_same, removed_stale) = guard
                .messages
                .entry(chat_id)
                .or_default()
                .insert(message.clone());

            if let Some(old_same) = replaced_same {
                guard.unindex_message_metadata(chat_id, &old_same);
            }
            if let Some(old_stale) = removed_stale {
                let old_id = old_stale.id;
                guard.unindex_message_metadata(chat_id, &old_stale);
                stale_ids.push(old_id);
                if let Some(prev_rx) = guard.remove_reaction_entry(chat_id, old_id) {
                    if message.reactions.is_empty() {
                        message.reactions = prev_rx.clone();
                        guard.set_reaction_entry(chat_id, msg_id, prev_rx);
                        if let Some(stored) = guard
                            .messages
                            .get_mut(&chat_id)
                            .and_then(|b| b.get_mut(msg_id))
                        {
                            stored.reactions = message.reactions.clone();
                        }
                    }
                }
            }
            guard.index_message_metadata(chat_id, &message);
        }
        if let Some(db) = &self.sqlite {
            for old_id in stale_ids {
                db.delete_message(message.chat_id, old_id);
            }
            db.upsert_message(&message);
            if let Some(rx) = synced_reactions {
                db.upsert_message_reactions(message.chat_id, message.id, &rx);
            } else if !message.reactions.is_empty() {
                db.upsert_message_reactions(message.chat_id, message.id, &message.reactions);
            }
        }
    }

    pub fn upsert_messages(&self, items: Vec<MessageItem>) {
        for item in items {
            self.insert_message(item);
        }
    }

    /// Acknowledges an optimistic `client_nonce` in O(log M) via `nonce_to_chat` + `ChatMessageIndex`
    /// instead of scanning all messages across all chats.
    pub fn ack_client_nonce(&self, client_nonce: u64, assigned_id: MessageId) {
        if client_nonce == 0 || assigned_id.0 <= 0 {
            return;
        }
        let mut updated: Option<(ChatId, MessageId, MessageItem)> = None;
        {
            let mut guard = self.state.write();
            if let Some((chat_id, _indexed_old_id)) = guard.nonce_to_chat.get(&client_nonce).copied() {
                let acked = guard
                    .messages
                    .get_mut(&chat_id)
                    .and_then(|b| b.ack_nonce(client_nonce, assigned_id));
                if let Some((old_id, msg)) = acked {
                    if old_id != assigned_id {
                        if guard.msg_to_chat.get(&old_id).copied() == Some(chat_id) {
                            guard.msg_to_chat.remove(&old_id);
                        }
                        if let Some(exp) = guard.explicit_ttl_msgs.remove(&(chat_id, old_id)) {
                            guard.explicit_ttl_msgs.insert((chat_id, assigned_id), exp);
                        }
                        let prev = guard.remove_reaction_entry(chat_id, old_id);
                        let next_rx = prev.unwrap_or_else(|| msg.reactions.clone());
                        if !next_rx.is_empty() {
                            guard.set_reaction_entry(chat_id, assigned_id, next_rx);
                        }
                    }
                    guard.index_message_metadata(chat_id, &msg);
                    updated = Some((chat_id, old_id, msg));
                }
            }
        }
        if let (Some(db), Some((chat_id, old_id, msg))) = (&self.sqlite, updated) {
            if old_id != msg.id {
                db.delete_message(chat_id, old_id);
            }
            db.upsert_message(&msg);
            if !msg.reactions.is_empty() {
                db.upsert_message_reactions(chat_id, msg.id, &msg.reactions);
            }
        }
    }

    pub fn edit_message(&self, edited: MessageItem) {
        self.insert_message(edited);
    }

    pub fn delete_messages(&self, chat_id: ChatId, message_ids: &[MessageId]) {
        if message_ids.is_empty() {
            return;
        }
        {
            let mut guard = self.state.write();
            let mut removed_items = Vec::with_capacity(message_ids.len());
            if let Some(bucket) = guard.messages.get_mut(&chat_id) {
                for &id in message_ids {
                    if let Some(removed) = bucket.remove_by_id(id) {
                        removed_items.push(removed);
                    }
                }
                if bucket.is_empty() {
                    guard.messages.remove(&chat_id);
                }
            }
            for removed in &removed_items {
                guard.unindex_message_metadata(chat_id, removed);
            }
            if let Some(pins) = guard.pinned_ids.get_mut(&chat_id) {
                if message_ids.len() > 8 {
                    let id_set: HashSet<MessageId> = message_ids.iter().copied().collect();
                    pins.retain(|id| !id_set.contains(id));
                } else {
                    pins.retain(|id| !message_ids.contains(id));
                }
            }
            for &id in message_ids {
                guard.remove_reaction_entry(chat_id, id);
            }
        }
        if let Some(db) = &self.sqlite {
            for &id in message_ids {
                db.delete_message(chat_id, id);
            }
        }
    }

    pub fn clear_chat_messages(&self, chat_id: ChatId) {
        let cid_u64 = u64::try_from(chat_id.0).ok().filter(|&id| id > 0);
        let ids: Vec<MessageId> = {
            let mut guard = self.state.write();
            guard.pinned_ids.remove(&chat_id);
            if let Some(rx_ids) = guard.chat_reaction_ids.remove(&chat_id) {
                for mid in rx_ids {
                    guard.message_reactions.remove(&(chat_id, mid));
                    if guard.reaction_msg_to_chat.get(&mid).copied() == Some(chat_id) {
                        guard.reaction_msg_to_chat.remove(&mid);
                    }
                }
            }
            if let Some(cid) = cid_u64 {
                guard.cached_chat_histories.remove(&cid);
                guard.local_chat_messages.remove(&cid);
                guard.pending_local_bot_archives.remove(&cid);
            }
            let removed_msgs: Vec<MessageItem> = guard
                .messages
                .remove(&chat_id)
                .map(|b| b.ordered.into_values().collect())
                .unwrap_or_default();
            for m in &removed_msgs {
                guard.unindex_message_metadata(chat_id, m);
            }
            removed_msgs.into_iter().map(|m| m.id).collect()
        };
        if let Some(db) = &self.sqlite {
            for id in ids {
                db.delete_message(chat_id, id);
            }
            db.clear_chat_reactions(chat_id);
            if let Some(cid) = cid_u64 {
                db.delete_cached_chat_history(cid);
                db.clear_local_chat_messages(cid);
                db.clear_pending_local_bot_archives(cid);
            }
        }
    }

    pub fn remove_chat(&self, chat_id: ChatId) {
        self.clear_chat_messages(chat_id);
        let cid_u64 = u64::try_from(chat_id.0).ok().filter(|&id| id > 0);
        let clear_last_active = {
            let mut guard = self.state.write();
            guard.chats.remove(&chat_id);
            guard.drafts.remove(&chat_id);
            if let Some(cid) = cid_u64 {
                guard.cached_dialog_summaries.remove(cid);
                guard.cached_rich_chats.remove(&cid);
                guard.side_chat_threads.remove(&cid);
                guard.side_chat_messages.retain(|(c, _), _| *c != cid);
                if guard.last_active_chat_id == Some(cid) {
                    guard.last_active_chat_id = None;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if let Some(db) = &self.sqlite {
            db.set_draft(chat_id, None);
            if let Some(cid) = cid_u64 {
                db.delete_cached_dialog_summary(cid);
                db.delete_cached_rich_chat(cid);
                db.clear_side_chats_for_chat(cid);
                if clear_last_active {
                    db.save_meta_value(META_KEY_LAST_ACTIVE_CHAT_ID, None);
                }
            }
        }
    }

    pub fn get_reactions(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
    ) -> Option<Vec<ReactionCount>> {
        let guard = self.state.read();
        if let Some(rx) = guard.message_reactions.get(&(chat_id, message_id)) {
            return Some(rx.clone());
        }
        guard
            .messages
            .get(&chat_id)
            .and_then(|b| b.get(message_id))
            .filter(|m| !m.reactions.is_empty())
            .map(|m| m.reactions.clone())
    }

    pub fn apply_viewer_reaction_mutation(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        emoji: &str,
        action: Option<&str>,
    ) -> Vec<ReactionCount> {
        let mut current = self.get_reactions(chat_id, message_id).unwrap_or_default();
        let mode = action.unwrap_or("toggle");
        match mode {
            "add" => {
                if let Some(existing) = current.iter_mut().find(|r| r.emoji == emoji) {
                    if !existing.is_chosen_by_me {
                        existing.count = existing.count.saturating_add(1);
                        existing.is_chosen_by_me = true;
                    }
                } else {
                    current.push(ReactionCount::new(emoji.to_string(), 1, true));
                }
            }
            "remove" => {
                if let Some(pos) = current.iter().position(|r| r.emoji == emoji) {
                    if current[pos].is_chosen_by_me {
                        current[pos].count = current[pos].count.saturating_sub(1);
                        current[pos].is_chosen_by_me = false;
                        if current[pos].count == 0 {
                            current.remove(pos);
                        }
                    }
                }
            }
            _ => {
                if let Some(pos) = current.iter().position(|r| r.emoji == emoji) {
                    if current[pos].is_chosen_by_me {
                        current[pos].count = current[pos].count.saturating_sub(1);
                        current[pos].is_chosen_by_me = false;
                        if current[pos].count == 0 {
                            current.remove(pos);
                        }
                    } else {
                        current[pos].count = current[pos].count.saturating_add(1);
                        current[pos].is_chosen_by_me = true;
                    }
                } else {
                    current.push(ReactionCount::new(emoji.to_string(), 1, true));
                }
            }
        }
        self.update_reactions(chat_id, message_id, current.clone());
        current
    }

    pub fn update_reactions(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        reactions: Vec<ReactionCount>,
    ) {
        let updated = {
            let mut guard = self.state.write();
            guard.set_reaction_entry(chat_id, message_id, reactions.clone());
            guard
                .messages
                .get_mut(&chat_id)
                .and_then(|b| b.get_mut(message_id))
                .map(|m| {
                    m.reactions = reactions.clone();
                    m.clone()
                })
        };
        if let Some(db) = &self.sqlite {
            db.upsert_message_reactions(chat_id, message_id, &reactions);
            if let Some(msg) = updated {
                db.upsert_message(&msg);
            }
        }
    }

    pub fn update_reactions_for_actor(
        &self,
        chat_id: ChatId,
        message_id: MessageId,
        actor_user_id: UserId,
        viewer_user_id: Option<UserId>,
        reactions: Vec<ReactionCount>,
    ) {
        let is_other_actor = match viewer_user_id {
            Some(viewer) => actor_user_id.0 != 0 && actor_user_id != viewer,
            None => false,
        };
        if !is_other_actor {
            self.update_reactions(chat_id, message_id, reactions);
            return;
        }
        let (merged_reactions, updated_msg) = {
            let mut guard = self.state.write();
            let my_chosen: HashSet<String> = guard
                .message_reactions
                .get(&(chat_id, message_id))
                .cloned()
                .or_else(|| {
                    guard
                        .messages
                        .get(&chat_id)
                        .and_then(|b| b.get(message_id))
                        .map(|m| m.reactions.clone())
                })
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.is_chosen_by_me)
                .map(|r| r.emoji)
                .collect();
            let merged: Vec<ReactionCount> = reactions
                .into_iter()
                .map(|mut r| {
                    r.is_chosen_by_me = my_chosen.contains(&r.emoji);
                    r
                })
                .collect();
            guard.set_reaction_entry(chat_id, message_id, merged.clone());
            let msg_opt = guard
                .messages
                .get_mut(&chat_id)
                .and_then(|b| b.get_mut(message_id))
                .map(|m| {
                    m.reactions = merged.clone();
                    m.clone()
                });
            (merged, msg_opt)
        };
        if let Some(db) = &self.sqlite {
            db.upsert_message_reactions(chat_id, message_id, &merged_reactions);
            if let Some(msg) = updated_msg {
                db.upsert_message(&msg);
            }
        }
    }

    pub fn update_poll(&self, chat_id: ChatId, message_id: MessageId, poll: PollCard) {
        let updated = {
            let mut guard = self.state.write();
            guard
                .messages
                .get_mut(&chat_id)
                .and_then(|b| b.get_mut(message_id))
                .map(|m| {
                    m.content = MessageContent::Poll(poll);
                    m.clone()
                })
        };
        if let (Some(db), Some(msg)) = (&self.sqlite, updated) {
            db.upsert_message(&msg);
        }
    }

    pub fn update_todo(&self, chat_id: ChatId, message_id: MessageId, todo: TodoCard) {
        let updated = {
            let mut guard = self.state.write();
            guard
                .messages
                .get_mut(&chat_id)
                .and_then(|b| b.get_mut(message_id))
                .map(|m| {
                    m.content = MessageContent::Todo(todo);
                    m.clone()
                })
        };
        if let (Some(db), Some(msg)) = (&self.sqlite, updated) {
            db.upsert_message(&msg);
        }
    }

    pub fn get_messages(&self, chat_id: ChatId) -> Result<Vec<MessageItem>> {
        Ok(self
            .state
            .read()
            .messages
            .get(&chat_id)
            .map(ChatMessageIndex::to_vec)
            .unwrap_or_default())
    }

    pub fn upsert_chat(&self, chat: ChatDetailDto) {
        let cid = ChatId(chat.chat_id);
        self.state.write().chats.insert(cid, chat.clone());
        if let Some(db) = &self.sqlite {
            db.upsert_chat(&chat);
        }
    }

    pub fn get_chat(&self, chat_id: ChatId) -> Option<ChatDetailDto> {
        self.state.read().chats.get(&chat_id).cloned()
    }

    pub fn set_draft(&self, chat_id: ChatId, draft: Option<DraftDto>) {
        {
            let mut guard = self.state.write();
            if let Some(ref d) = draft {
                guard.drafts.insert(chat_id, d.clone());
            } else {
                guard.drafts.remove(&chat_id);
            }
        }
        if let Some(db) = &self.sqlite {
            db.set_draft(chat_id, draft.as_ref());
        }
    }

    pub fn get_draft(&self, chat_id: ChatId) -> Option<DraftDto> {
        self.state.read().drafts.get(&chat_id).cloned()
    }

    pub fn set_folders(&self, folders: Vec<ChatFolderDto>) {
        self.state.write().folders = folders.clone();
        if let Some(db) = &self.sqlite {
            db.replace_folders(&folders);
        }
    }

    pub fn get_folders(&self) -> Vec<ChatFolderDto> {
        self.state.read().folders.clone()
    }

    pub fn upsert_folder(&self, folder: ChatFolderDto) {
        if folder.title.trim().is_empty() {
            self.remove_folder(folder.id);
            return;
        }
        {
            let mut guard = self.state.write();
            if let Some(existing) = guard.folders.iter_mut().find(|f| f.id == folder.id) {
                *existing = folder.clone();
            } else {
                guard.folders.push(folder.clone());
            }
        }
        if let Some(db) = &self.sqlite {
            db.upsert_folder(&folder);
        }
    }

    pub fn remove_folder(&self, folder_id: i64) {
        self.state.write().folders.retain(|f| f.id != folder_id);
        if let Some(db) = &self.sqlite {
            db.delete_folder(folder_id);
        }
    }

    pub fn set_chat_ttl(&self, chat_id: ChatId, ttl_seconds: u32) {
        {
            let mut guard = self.state.write();
            if ttl_seconds == 0 {
                guard.chat_ttls.remove(&chat_id);
            } else {
                guard.chat_ttls.insert(chat_id, ttl_seconds);
            }
        }
        if let Some(db) = &self.sqlite {
            db.upsert_chat_ttl(chat_id, ttl_seconds);
        }
    }

    pub fn get_chat_ttl(&self, chat_id: ChatId) -> u32 {
        self.state
            .read()
            .chat_ttls
            .get(&chat_id)
            .copied()
            .unwrap_or(0)
    }

    /// Returns the earliest expiration timestamp (ms) across cached messages, or `None` when no
    /// self-destructing TTL messages are present (O(1) fast path when no TTLs are active).
    pub fn earliest_ttl_expiry_ms(&self) -> Option<i64> {
        let guard = self.state.read();
        if guard.explicit_ttl_msgs.is_empty() && guard.chat_ttls.is_empty() {
            return None;
        }
        let mut earliest: Option<i64> = guard.explicit_ttl_msgs.values().copied().min();
        for (&chat_id, &chat_ttl_secs) in &guard.chat_ttls {
            if chat_ttl_secs == 0 {
                continue;
            }
            if let Some(bucket) = guard.messages.get(&chat_id) {
                // Messages without explicit expiry inherit `chat_ttl_secs`; since `ordered` is
                // sorted by `date.timestamp_millis()`, the earliest non-explicit message gives
                // the minimum chat-TTL expiry immediately.
                for msg in bucket.values() {
                    if explicit_msg_expiry_ms(msg).is_none() {
                        let exp = msg
                            .date
                            .timestamp_millis()
                            .saturating_add(chat_ttl_secs as i64 * 1000);
                        earliest = Some(earliest.map_or(exp, |cur| cur.min(exp)));
                        break;
                    }
                }
            }
        }
        earliest
    }

    pub fn purge_expired_messages(&self, now_ms: i64) -> Vec<(ChatId, Vec<MessageId>)> {
        let mut purged: Vec<(ChatId, Vec<MessageId>)> = Vec::new();
        {
            let mut guard = self.state.write();
            if guard.explicit_ttl_msgs.is_empty() && guard.chat_ttls.is_empty() {
                return purged;
            }

            let mut expired_by_chat: HashMap<ChatId, Vec<MessageId>> = HashMap::new();
            for (&(cid, mid), &exp) in &guard.explicit_ttl_msgs {
                if exp <= now_ms {
                    expired_by_chat.entry(cid).or_default().push(mid);
                }
            }
            for (&cid, &chat_ttl_secs) in &guard.chat_ttls {
                if chat_ttl_secs == 0 {
                    continue;
                }
                if let Some(bucket) = guard.messages.get(&cid) {
                    let cutoff_ms = now_ms.saturating_sub(chat_ttl_secs as i64 * 1000);
                    for msg in bucket.values() {
                        if msg.date.timestamp_millis() > cutoff_ms {
                            break;
                        }
                        if explicit_msg_expiry_ms(msg).is_none() {
                            expired_by_chat.entry(cid).or_default().push(msg.id);
                        }
                    }
                }
            }

            for (chat_id, mut expired_ids) in expired_by_chat {
                expired_ids.sort_by_key(|m| m.0);
                expired_ids.dedup();
                let mut actually_removed = Vec::with_capacity(expired_ids.len());
                if let Some(bucket) = guard.messages.get_mut(&chat_id) {
                    for &mid in &expired_ids {
                        if let Some(removed) = bucket.remove_by_id(mid) {
                            actually_removed.push(removed);
                        }
                    }
                    if bucket.is_empty() {
                        guard.messages.remove(&chat_id);
                    }
                }
                let mut removed_ids = Vec::with_capacity(actually_removed.len());
                for removed in &actually_removed {
                    guard.unindex_message_metadata(chat_id, removed);
                    guard.remove_reaction_entry(chat_id, removed.id);
                    removed_ids.push(removed.id);
                }
                if !removed_ids.is_empty() {
                    purged.push((chat_id, removed_ids));
                }
            }
        }
        if let Some(db) = &self.sqlite {
            for (chat_id, ids) in &purged {
                for &mid in ids {
                    db.delete_message(*chat_id, mid);
                }
            }
        }
        purged
    }

    pub fn set_pinned_messages(&self, chat_id: ChatId, pinned_ids: Vec<MessageId>) {
        self.state.write().pinned_ids.insert(chat_id, pinned_ids);
    }

    pub fn mark_read_inbox(&self, chat_id: ChatId, max_id: MessageId, unread_count: Option<u32>) {
        let (inbox, outbox, chat_opt) = {
            let mut guard = self.state.write();
            let entry = guard.read_inbox_max.entry(chat_id).or_insert(max_id);
            if max_id.0 > entry.0 {
                *entry = max_id;
            }
            let inbox = entry.0;
            let outbox = guard
                .read_outbox_max
                .get(&chat_id)
                .map(|m| m.0)
                .unwrap_or(0);
            let chat_opt = guard.chats.get_mut(&chat_id).map(|c| {
                c.read_inbox_max_id = c.read_inbox_max_id.max(max_id.0);
                if let Some(u) = unread_count {
                    c.unread_count = u;
                }
                c.clone()
            });
            (inbox, outbox, chat_opt)
        };
        if let Some(db) = &self.sqlite {
            db.upsert_read_state(chat_id, inbox, outbox);
            if let Some(c) = chat_opt {
                db.upsert_chat(&c);
            }
        }
    }

    pub fn mark_read_outbox(&self, chat_id: ChatId, max_id: MessageId) {
        let (inbox, outbox, chat_opt) = {
            let mut guard = self.state.write();
            let entry = guard.read_outbox_max.entry(chat_id).or_insert(max_id);
            if max_id.0 > entry.0 {
                *entry = max_id;
            }
            let outbox = entry.0;
            let inbox = guard.read_inbox_max.get(&chat_id).map(|m| m.0).unwrap_or(0);
            let chat_opt = guard.chats.get_mut(&chat_id).map(|c| {
                c.read_outbox_max_id = c.read_outbox_max_id.max(max_id.0);
                c.clone()
            });
            (inbox, outbox, chat_opt)
        };
        if let Some(db) = &self.sqlite {
            db.upsert_read_state(chat_id, inbox, outbox);
            if let Some(c) = chat_opt {
                db.upsert_chat(&c);
            }
        }
    }

    pub fn read_inbox_max_id(&self, chat_id: ChatId) -> Option<MessageId> {
        self.state.read().read_inbox_max.get(&chat_id).copied()
    }

    pub fn read_outbox_max_id(&self, chat_id: ChatId) -> Option<MessageId> {
        self.state.read().read_outbox_max.get(&chat_id).copied()
    }

    pub fn set_chat_unread_count(&self, chat_id: ChatId, unread_count: u32) {
        let cid_u64 = u64::try_from(chat_id.0).ok().filter(|&id| id > 0);
        let (chat_opt, updated_summary) = {
            let mut guard = self.state.write();
            let chat_opt = guard.chats.get_mut(&chat_id).map(|c| {
                c.unread_count = unread_count;
                c.clone()
            });
            let need_clone = self.sqlite.is_some();
            let updated_summary = cid_u64.and_then(|cid| {
                guard
                    .cached_dialog_summaries
                    .set_unread_count(cid, unread_count, need_clone)
            });
            (chat_opt, updated_summary)
        };
        if let Some(db) = &self.sqlite {
            if let Some(c) = chat_opt {
                db.upsert_chat(&c);
            }
            if let Some(summary) = updated_summary {
                db.update_cached_dialog_summary_in_place(&summary);
            }
        }
    }

    pub fn media_cas_path(&self, file_id: &str) -> Option<PathBuf> {
        self.state
            .read()
            .media_entries
            .get(file_id)
            .map(|e| e.local_path.clone())
            .filter(|p| p.exists())
    }

    pub fn put_media_cas(
        &self,
        file_id: &str,
        bytes: &[u8],
        mime_type: Option<&str>,
    ) -> Result<Option<PathBuf>> {
        if let Some(db) = &self.sqlite {
            let entry = db.write_media_cas(file_id, bytes, mime_type)?;
            let path = entry.local_path.clone();
            self.state
                .write()
                .media_entries
                .insert(file_id.to_string(), entry);
            return Ok(Some(path));
        }
        self.state
            .write()
            .mem_media_bytes
            .insert(file_id.to_string(), bytes.to_vec());
        Ok(None)
    }

    pub fn get_media_cas(&self, file_id: &str) -> Option<Vec<u8>> {
        if let Some(path) = self.media_cas_path(file_id) {
            if let Ok(bytes) = std::fs::read(&path) {
                return Some(bytes);
            }
        }
        self.state.read().mem_media_bytes.get(file_id).cloned()
    }

    pub fn replace_installed_automation_apps(&self, apps: Vec<InstalledAutomationApp>) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        {
            let mut guard = self.state.write();
            guard.installed_automation_apps.clear();
            for app in &apps {
                guard
                    .installed_automation_apps
                    .insert(app.app_id.clone(), app.clone());
            }
        }
        if let Some(db) = &self.sqlite {
            db.replace_installed_automation_apps(&apps, now_ms);
        }
    }

    pub fn upsert_installed_automation_app(&self, entry: InstalledAutomationApp) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.state
            .write()
            .installed_automation_apps
            .insert(entry.app_id.clone(), entry.clone());
        if let Some(db) = &self.sqlite {
            db.upsert_installed_automation_app(&entry, now_ms);
        }
    }

    pub fn remove_installed_automation_app(&self, app_id: &str) {
        self.state.write().installed_automation_apps.remove(app_id);
        if let Some(db) = &self.sqlite {
            db.delete_installed_automation_app(app_id);
        }
    }

    pub fn list_installed_automation_apps(&self) -> Vec<InstalledAutomationApp> {
        let mut items: Vec<InstalledAutomationApp> = self
            .state
            .read()
            .installed_automation_apps
            .values()
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            b.installed_at_ms
                .cmp(&a.installed_at_ms)
                .then_with(|| a.app_id.cmp(&b.app_id))
        });
        items
    }

    pub fn mark_automation_app_run(&self, app_id: &str, run_at_ms: i64) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let updated = {
            let mut guard = self.state.write();
            if let Some(entry) = guard.installed_automation_apps.get_mut(app_id) {
                entry.last_run_at_ms = Some(run_at_ms);
                entry.local_run_count = entry.local_run_count.saturating_add(1);
                Some(entry.clone())
            } else {
                None
            }
        };
        if let (Some(db), Some(entry)) = (&self.sqlite, updated) {
            db.upsert_installed_automation_app(&entry, now_ms);
        }
    }

    pub fn upsert_cached_automation_app(&self, detail: AutomationAppDetail) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let updated_installed = {
            let mut guard = self.state.write();
            guard
                .cached_automation_apps
                .insert(detail.app_id.clone(), detail.clone());
            if let Some(installed) = guard.installed_automation_apps.get_mut(&detail.app_id) {
                installed.latest_version = detail.latest_version.clone();
                Some(installed.clone())
            } else {
                None
            }
        };
        if let Some(db) = &self.sqlite {
            db.upsert_cached_automation_app(&detail, now_ms);
            if let Some(entry) = updated_installed {
                db.upsert_installed_automation_app(&entry, now_ms);
            }
        }
    }

    pub fn get_cached_automation_app(&self, app_id: &str) -> Option<AutomationAppDetail> {
        self.state
            .read()
            .cached_automation_apps
            .get(app_id)
            .cloned()
    }

    pub fn replace_cached_dialog_summaries(&self, chats: &[ChatSummary]) {
        {
            let mut guard = self.state.write();
            guard.cached_dialog_summaries = IndexedDialogSummaries::from_slice(chats);
        }
        if let Some(db) = &self.sqlite {
            db.replace_cached_dialog_summaries(chats);
        }
    }

    pub fn get_cached_dialog_summaries(&self) -> Vec<ChatSummary> {
        self.state.read().cached_dialog_summaries.to_vec()
    }

    /// Updates a dialog preview and splices it to the front in O(1) via `IndexedDialogSummaries`
    /// (and persists a single row in SQLite instead of rewriting all D summaries).
    pub fn update_cached_dialog_preview(
        &self,
        chat_id: u64,
        last_message: String,
        updated_at_ms: i64,
        unread_delta: Option<i32>,
    ) {
        let need_clone = self.sqlite.is_some();
        let updated_summary = self
            .state
            .write()
            .cached_dialog_summaries
            .update_preview_move_to_front(
                chat_id,
                last_message,
                updated_at_ms,
                unread_delta,
                need_clone,
            );
        if let (Some(db), Some(summary)) = (&self.sqlite, updated_summary) {
            db.move_cached_dialog_summary_to_front(&summary);
        }
    }

    /// Updates a cached dialog's title in-place in O(1) (both in memory and SQLite) without
    /// reordering the dialog list, so bot/group renames survive immediate app restarts.
    pub fn update_cached_dialog_title(&self, chat_id: u64, title: String) {
        let trimmed = title.trim();
        if chat_id == 0 || trimmed.is_empty() {
            return;
        }
        let next_title = trimmed.to_string();
        let need_clone = self.sqlite.is_some();
        let (chat_opt, updated_summary) = {
            let mut guard = self.state.write();
            let chat_opt = guard
                .chats
                .get_mut(&ChatId(chat_id as i64))
                .and_then(|c| {
                    if c.title == next_title {
                        None
                    } else {
                        c.title = next_title.clone();
                        Some(c.clone())
                    }
                });
            let updated_summary = guard.cached_dialog_summaries.set_title(
                chat_id,
                next_title,
                need_clone,
            );
            (chat_opt, updated_summary)
        };
        if let Some(db) = &self.sqlite {
            if let Some(c) = chat_opt {
                db.upsert_chat(&c);
            }
            if let Some(summary) = updated_summary {
                db.update_cached_dialog_summary_in_place(&summary);
            }
        }
    }

    pub fn replace_cached_rich_chats(&self, chats: &[HermesRichChatDto]) {
        {
            let mut guard = self.state.write();
            guard.cached_rich_chats.clear();
            for rc in chats {
                if rc.chat_id > 0 {
                    guard
                        .cached_rich_chats
                        .insert(rc.chat_id as u64, rc.clone());
                }
            }
        }
        if let Some(db) = &self.sqlite {
            db.replace_cached_rich_chats(chats);
        }
    }

    pub fn upsert_cached_rich_chat(&self, rc: HermesRichChatDto) {
        if rc.chat_id <= 0 {
            return;
        }
        self.state
            .write()
            .cached_rich_chats
            .insert(rc.chat_id as u64, rc.clone());
        if let Some(db) = &self.sqlite {
            db.upsert_cached_rich_chat(&rc);
        }
    }

    pub fn get_cached_rich_chats(&self) -> HashMap<u64, HermesRichChatDto> {
        self.state.read().cached_rich_chats.clone()
    }

    pub fn replace_cached_chat_history(
        &self,
        chat_id: u64,
        messages: &[HistoricalMessage],
        rich_messages: &[HermesRichMessageDto],
    ) {
        if chat_id == 0 {
            return;
        }
        let capped_msgs: Vec<HistoricalMessage> =
            if messages.len() > MAX_CACHED_HISTORY_MESSAGES_PER_CHAT {
                messages[messages.len() - MAX_CACHED_HISTORY_MESSAGES_PER_CHAT..].to_vec()
            } else {
                messages.to_vec()
            };
        let keep_ids: std::collections::HashSet<i64> =
            capped_msgs.iter().map(|m| m.message_id as i64).collect();
        let capped_rich: Vec<HermesRichMessageDto> = rich_messages
            .iter()
            .filter(|r| keep_ids.contains(&r.message_id))
            .cloned()
            .collect();
        let snap = CachedChatHistorySnapshot {
            messages: capped_msgs,
            rich_messages: capped_rich,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        self.state
            .write()
            .cached_chat_histories
            .insert(chat_id, snap.clone());
        if let Some(db) = &self.sqlite {
            db.upsert_cached_chat_history(chat_id, &snap);
        }
    }

    pub fn upsert_cached_historical_message(&self, chat_id: u64, msg: HistoricalMessage) {
        if chat_id == 0 || msg.message_id == 0 {
            return;
        }
        let updated_snap = {
            let mut guard = self.state.write();
            let entry = guard.cached_chat_histories.entry(chat_id).or_default();
            if let Some(existing) = entry
                .messages
                .iter_mut()
                .find(|m| m.message_id == msg.message_id)
            {
                *existing = msg;
            } else {
                let insert_pos = entry
                    .messages
                    .iter()
                    .position(|m| m.message_id > msg.message_id)
                    .unwrap_or(entry.messages.len());
                entry.messages.insert(insert_pos, msg);
                if entry.messages.len() > MAX_CACHED_HISTORY_MESSAGES_PER_CHAT {
                    let drop_n = entry.messages.len() - MAX_CACHED_HISTORY_MESSAGES_PER_CHAT;
                    entry.messages.drain(0..drop_n);
                }
            }
            entry.updated_at_ms = chrono::Utc::now().timestamp_millis();
            entry.clone()
        };
        if let Some(db) = &self.sqlite {
            db.upsert_cached_chat_history(chat_id, &updated_snap);
        }
    }

    pub fn update_cached_historical_message_text(
        &self,
        chat_id: u64,
        message_id: u64,
        new_text: String,
    ) {
        if chat_id == 0 || message_id == 0 {
            return;
        }
        let updated_snap = {
            let mut guard = self.state.write();
            guard
                .cached_chat_histories
                .get_mut(&chat_id)
                .and_then(|snap| {
                    let target = snap
                        .messages
                        .iter_mut()
                        .find(|m| m.message_id == message_id)?;
                    target.text = new_text;
                    snap.updated_at_ms = chrono::Utc::now().timestamp_millis();
                    Some(snap.clone())
                })
        };
        if let (Some(db), Some(snap)) = (&self.sqlite, updated_snap) {
            db.upsert_cached_chat_history(chat_id, &snap);
        }
    }

    pub fn delete_cached_historical_messages(&self, chat_id: u64, message_ids: &[u64]) {
        if chat_id == 0 || message_ids.is_empty() {
            return;
        }
        let updated_snap = {
            let mut guard = self.state.write();
            guard
                .cached_chat_histories
                .get_mut(&chat_id)
                .and_then(|snap| {
                    let before = snap.messages.len();
                    snap.messages
                        .retain(|m| !message_ids.contains(&m.message_id));
                    snap.rich_messages.retain(|r| {
                        u64::try_from(r.message_id).map_or(true, |id| !message_ids.contains(&id))
                    });
                    if snap.messages.len() != before {
                        snap.updated_at_ms = chrono::Utc::now().timestamp_millis();
                        Some(snap.clone())
                    } else {
                        None
                    }
                })
        };
        if let (Some(db), Some(snap)) = (&self.sqlite, updated_snap) {
            db.upsert_cached_chat_history(chat_id, &snap);
        }
    }

    pub fn get_cached_chat_history(&self, chat_id: u64) -> Option<CachedChatHistorySnapshot> {
        self.state
            .read()
            .cached_chat_histories
            .get(&chat_id)
            .cloned()
    }

    pub fn list_cached_chat_histories(&self) -> HashMap<u64, CachedChatHistorySnapshot> {
        self.state.read().cached_chat_histories.clone()
    }

    pub fn upsert_local_chat_message(&self, mut entry: PersistedLocalChatMessage) {
        if entry.chat_id == 0 || entry.local_msg_id == 0 || entry.payload_json.is_empty() {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        if entry.created_at_ms <= 0 {
            entry.created_at_ms = now_ms;
        }
        if entry.updated_at_ms <= 0 {
            entry.updated_at_ms = now_ms;
        }
        let chat_id = entry.chat_id;
        let (final_entry, pruned_ids) = {
            let mut guard = self.state.write();
            let list = guard.local_chat_messages.entry(chat_id).or_default();
            if let Some(existing) = list
                .iter_mut()
                .find(|m| m.local_msg_id == entry.local_msg_id)
            {
                if existing.created_at_ms > 0 {
                    entry.created_at_ms = existing.created_at_ms;
                }
                if existing.anchor_remote_msg_id > 0 {
                    entry.anchor_remote_msg_id = existing.anchor_remote_msg_id;
                }
                *existing = entry.clone();
                (entry, Vec::new())
            } else {
                list.push(entry.clone());
                list.sort_by_key(|m| (m.created_at_ms, m.local_msg_id));
                let mut pruned = Vec::new();
                if list.len() > MAX_LOCAL_CHAT_MESSAGES_PER_CHAT {
                    let drop_n = list.len() - MAX_LOCAL_CHAT_MESSAGES_PER_CHAT;
                    for old in list.drain(0..drop_n) {
                        pruned.push(old.local_msg_id);
                    }
                }
                (entry, pruned)
            }
        };
        if let Some(db) = &self.sqlite {
            db.upsert_local_chat_message(&final_entry);
            if !pruned_ids.is_empty() {
                db.delete_local_chat_messages_by_ids(chat_id, &pruned_ids);
            }
        }
    }

    pub fn get_local_chat_messages(&self, chat_id: u64) -> Vec<PersistedLocalChatMessage> {
        self.state
            .read()
            .local_chat_messages
            .get(&chat_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn list_all_local_chat_messages(&self) -> HashMap<u64, Vec<PersistedLocalChatMessage>> {
        self.state.read().local_chat_messages.clone()
    }

    pub fn max_local_chat_message_id(&self) -> Option<u64> {
        self.state
            .read()
            .local_chat_messages
            .values()
            .flat_map(|v| v.iter().map(|m| m.local_msg_id))
            .max()
    }

    pub fn delete_local_chat_message(&self, chat_id: u64, local_msg_id: u64) {
        if chat_id == 0 || local_msg_id == 0 {
            return;
        }
        {
            let mut guard = self.state.write();
            if let Some(list) = guard.local_chat_messages.get_mut(&chat_id) {
                list.retain(|m| m.local_msg_id != local_msg_id);
                if list.is_empty() {
                    guard.local_chat_messages.remove(&chat_id);
                }
            }
        }
        if let Some(db) = &self.sqlite {
            db.delete_local_chat_message(chat_id, local_msg_id);
        }
    }

    pub fn delete_local_chat_messages(&self, chat_id: u64, local_msg_ids: &[u64]) {
        if chat_id == 0 || local_msg_ids.is_empty() {
            return;
        }
        let changed = {
            let mut guard = self.state.write();
            if let Some(list) = guard.local_chat_messages.get_mut(&chat_id) {
                let before = list.len();
                list.retain(|m| !local_msg_ids.contains(&m.local_msg_id));
                let empty = list.is_empty();
                let diff = list.len() != before;
                if empty {
                    guard.local_chat_messages.remove(&chat_id);
                }
                diff
            } else {
                false
            }
        };
        if changed {
            if let Some(db) = &self.sqlite {
                db.delete_local_chat_messages_by_ids(chat_id, local_msg_ids);
            }
        }
    }

    pub fn clear_local_chat_messages(&self, chat_id: u64) {
        if chat_id == 0 {
            return;
        }
        self.state.write().local_chat_messages.remove(&chat_id);
        if let Some(db) = &self.sqlite {
            db.clear_local_chat_messages(chat_id);
        }
    }

    pub fn remap_local_message_anchor(&self, chat_id: u64, old_remote_id: u64, new_remote_id: u64) {
        if chat_id == 0
            || old_remote_id == 0
            || new_remote_id == 0
            || old_remote_id == new_remote_id
        {
            return;
        }
        let changed = {
            let mut guard = self.state.write();
            if let Some(list) = guard.local_chat_messages.get_mut(&chat_id) {
                let mut any = false;
                for m in list.iter_mut() {
                    if m.anchor_remote_msg_id == old_remote_id {
                        m.anchor_remote_msg_id = new_remote_id;
                        any = true;
                    }
                }
                any
            } else {
                false
            }
        };
        if changed {
            if let Some(db) = &self.sqlite {
                db.remap_local_message_anchor(chat_id, old_remote_id, new_remote_id);
            }
        }
    }

    pub fn get_side_chat_threads(&self, chat_id: u64) -> Vec<PersistedSideChatThread> {
        self.state
            .read()
            .side_chat_threads
            .get(&chat_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn replace_side_chat_threads(&self, chat_id: u64, mut threads: Vec<PersistedSideChatThread>) {
        if chat_id == 0 {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        for (idx, t) in threads.iter_mut().enumerate() {
            t.chat_id = chat_id;
            t.sort_order = idx as i64;
            if t.created_at_ms <= 0 {
                t.created_at_ms = now_ms;
            }
            if t.updated_at_ms <= 0 {
                t.updated_at_ms = now_ms;
            }
        }
        {
            let mut guard = self.state.write();
            if threads.is_empty() {
                guard.side_chat_threads.remove(&chat_id);
            } else {
                guard.side_chat_threads.insert(chat_id, threads.clone());
            }
        }
        if let Some(db) = &self.sqlite {
            db.replace_side_chat_threads(chat_id, &threads);
        }
    }

    pub fn set_active_side_chat_thread(&self, chat_id: u64, active_thread_id: Option<&str>) {
        if chat_id == 0 {
            return;
        }
        let target = active_thread_id.map(str::trim).filter(|s| !s.is_empty());
        {
            let mut guard = self.state.write();
            if let Some(list) = guard.side_chat_threads.get_mut(&chat_id) {
                for t in list.iter_mut() {
                    t.is_active = target.is_some_and(|tid| t.thread_id == tid);
                }
            }
        }
        if let Some(db) = &self.sqlite {
            db.set_active_side_chat_thread(chat_id, target);
        }
    }

    pub fn get_side_chat_messages(
        &self,
        chat_id: u64,
        thread_id: &str,
    ) -> Vec<PersistedSideChatMessage> {
        let tid = thread_id.trim();
        if chat_id == 0 || tid.is_empty() {
            return Vec::new();
        }
        self.state
            .read()
            .side_chat_messages
            .get(&(chat_id, tid.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    pub fn get_all_side_chat_messages_for_chat(
        &self,
        chat_id: u64,
    ) -> HashMap<String, Vec<PersistedSideChatMessage>> {
        if chat_id == 0 {
            return HashMap::new();
        }
        self.state
            .read()
            .side_chat_messages
            .iter()
            .filter_map(|((cid, tid), msgs)| (*cid == chat_id).then(|| (tid.clone(), msgs.clone())))
            .collect()
    }

    pub fn replace_side_chat_messages(
        &self,
        chat_id: u64,
        thread_id: &str,
        mut messages: Vec<PersistedSideChatMessage>,
    ) {
        let tid = thread_id.trim();
        if chat_id == 0 || tid.is_empty() {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        for (idx, m) in messages.iter_mut().enumerate() {
            m.chat_id = chat_id;
            m.thread_id = tid.to_string();
            m.sort_seq = idx as i64;
            if m.created_at_ms <= 0 {
                m.created_at_ms = now_ms;
            }
            if m.updated_at_ms <= 0 {
                m.updated_at_ms = now_ms;
            }
        }
        {
            let mut guard = self.state.write();
            let key = (chat_id, tid.to_string());
            if messages.is_empty() {
                guard.side_chat_messages.remove(&key);
            } else {
                guard.side_chat_messages.insert(key, messages.clone());
            }
        }
        if let Some(db) = &self.sqlite {
            db.replace_side_chat_messages(chat_id, tid, &messages);
        }
    }

    pub fn delete_side_chat_thread(&self, chat_id: u64, thread_id: &str) {
        let tid = thread_id.trim();
        if chat_id == 0 || tid.is_empty() {
            return;
        }
        {
            let mut guard = self.state.write();
            guard.side_chat_messages.remove(&(chat_id, tid.to_string()));
            if let Some(list) = guard.side_chat_threads.get_mut(&chat_id) {
                list.retain(|t| t.thread_id != tid);
                if list.is_empty() {
                    guard.side_chat_threads.remove(&chat_id);
                }
            }
        }
        if let Some(db) = &self.sqlite {
            db.delete_side_chat_thread(chat_id, tid);
        }
    }

    pub fn clear_side_chats_for_chat(&self, chat_id: u64) {
        if chat_id == 0 {
            return;
        }
        {
            let mut guard = self.state.write();
            guard.side_chat_threads.remove(&chat_id);
            guard.side_chat_messages.retain(|(cid, _), _| *cid != chat_id);
        }
        if let Some(db) = &self.sqlite {
            db.clear_side_chats_for_chat(chat_id);
        }
    }

    pub fn list_all_side_chat_threads(&self) -> HashMap<u64, Vec<PersistedSideChatThread>> {
        self.state.read().side_chat_threads.clone()
    }

    pub fn list_all_side_chat_messages(
        &self,
    ) -> HashMap<(u64, String), Vec<PersistedSideChatMessage>> {
        self.state.read().side_chat_messages.clone()
    }

    /// Returns the highest persisted local-only message ID (`>= local_base`) across BOTH
    /// `local_chat_messages` (Main Chat) and `side_chat_messages` (Side Chats) so restart
    /// allocations never collide with and overwrite existing persisted cards/messages.
    pub fn max_any_local_message_id(&self, local_base: u64) -> Option<u64> {
        let guard = self.state.read();
        let main_max = guard
            .local_chat_messages
            .values()
            .flat_map(|v| v.iter().map(|m| m.local_msg_id))
            .filter(|&id| id >= local_base)
            .max();
        let side_max = guard
            .side_chat_messages
            .values()
            .flat_map(|v| v.iter().map(|m| m.msg_id))
            .filter(|&id| id >= local_base)
            .max();
        match (main_max, side_max) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Returns the highest persisted non-local-card `msg_id` (`< upper_exclusive`) in
    /// `side_chat_messages` so client nonce seeding remains strictly monotonic across restarts
    /// even if the host wall clock jumps backward.
    pub fn max_side_chat_message_id_below(&self, upper_exclusive: u64) -> u64 {
        self.state
            .read()
            .side_chat_messages
            .values()
            .flat_map(|v| v.iter().map(|m| m.msg_id))
            .filter(|&id| id < upper_exclusive)
            .max()
            .unwrap_or(0)
    }

    pub fn max_pending_bot_archive_nonce(&self) -> u64 {
        self.state
            .read()
            .pending_local_bot_archives
            .values()
            .flat_map(|v| v.iter().map(|e| e.client_nonce))
            .max()
            .unwrap_or(0)
    }

    pub fn upsert_pending_local_bot_archive(&self, mut entry: PersistedPendingBotArchive) {
        if entry.chat_id == 0 || entry.client_nonce == 0 || entry.text.trim().is_empty() {
            return;
        }
        if entry.created_at_ms <= 0 {
            entry.created_at_ms = chrono::Utc::now().timestamp_millis();
        }
        let chat_id = entry.chat_id;
        {
            let mut guard = self.state.write();
            let list = guard.pending_local_bot_archives.entry(chat_id).or_default();
            if let Some(existing) = list
                .iter_mut()
                .find(|e| e.client_nonce == entry.client_nonce)
            {
                if existing.created_at_ms > 0 {
                    entry.created_at_ms = existing.created_at_ms;
                }
                *existing = entry.clone();
            } else {
                list.push(entry.clone());
                list.sort_by_key(|e| (e.created_at_ms, e.client_nonce));
            }
        }
        if let Some(db) = &self.sqlite {
            db.upsert_pending_local_bot_archive(&entry);
        }
    }

    pub fn delete_pending_local_bot_archive(&self, chat_id: u64, client_nonce: u64) {
        if chat_id == 0 || client_nonce == 0 {
            return;
        }
        {
            let mut guard = self.state.write();
            if let Some(list) = guard.pending_local_bot_archives.get_mut(&chat_id) {
                list.retain(|e| e.client_nonce != client_nonce);
                if list.is_empty() {
                    guard.pending_local_bot_archives.remove(&chat_id);
                }
            }
        }
        if let Some(db) = &self.sqlite {
            db.delete_pending_local_bot_archive(chat_id, client_nonce);
        }
    }

    pub fn get_pending_local_bot_archives(&self, chat_id: u64) -> Vec<PersistedPendingBotArchive> {
        self.state
            .read()
            .pending_local_bot_archives
            .get(&chat_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn list_all_pending_local_bot_archives(
        &self,
    ) -> HashMap<u64, Vec<PersistedPendingBotArchive>> {
        self.state.read().pending_local_bot_archives.clone()
    }

    pub fn clear_pending_local_bot_archives(&self, chat_id: u64) {
        if chat_id == 0 {
            return;
        }
        self.state
            .write()
            .pending_local_bot_archives
            .remove(&chat_id);
        if let Some(db) = &self.sqlite {
            db.clear_pending_local_bot_archives(chat_id);
        }
    }

    pub fn replace_cached_contacts(&self, contacts: &[ContactDto]) {
        {
            let mut guard = self.state.write();
            guard.cached_contacts = contacts.to_vec();
        }
        if let Some(db) = &self.sqlite {
            db.replace_cached_contacts(contacts);
        }
    }

    pub fn get_cached_contacts(&self) -> Vec<ContactDto> {
        self.state.read().cached_contacts.clone()
    }

    pub fn set_last_active_chat_id(&self, chat_id: Option<u64>) {
        let normalized = chat_id.filter(|&id| id > 0);
        self.state.write().last_active_chat_id = normalized;
        if let Some(db) = &self.sqlite {
            let val = normalized.map(|id| id.to_string());
            db.save_meta_value(META_KEY_LAST_ACTIVE_CHAT_ID, val.as_deref());
        }
    }

    pub fn get_last_active_chat_id(&self) -> Option<u64> {
        self.state.read().last_active_chat_id
    }

    pub fn set_cached_user_display_name(&self, name: Option<String>) {
        let normalized = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self.state.write().cached_user_display_name = normalized.clone();
        if let Some(db) = &self.sqlite {
            db.save_meta_value(META_KEY_USER_DISPLAY_NAME, normalized.as_deref());
        }
    }

    pub fn get_cached_user_display_name(&self) -> Option<String> {
        self.state.read().cached_user_display_name.clone()
    }
}

fn should_apply_creation_update(
    existing: Option<&UserCreationDto>,
    incoming: &UserCreationDto,
) -> bool {
    match existing {
        None => true,
        Some(prev) => {
            incoming.cloud_revision > prev.cloud_revision
                || (incoming.cloud_revision == prev.cloud_revision
                    && (prev.deleted_at_ms.is_none() || incoming.deleted_at_ms.is_some()))
        }
    }
}

impl LocalStore {
    pub fn get_cache_meta(&self, key: &str) -> Option<String> {
        if let Some(db) = &self.sqlite {
            if let Ok(val) = db.get_meta(key) {
                return val;
            }
        }
        self.state.read().cache_meta.get(key).cloned()
    }

    pub fn set_cache_meta(&self, key: &str, value: &str) {
        {
            let mut guard = self.state.write();
            guard.cache_meta.insert(key.to_string(), value.to_string());
            if key == META_CREATIONS_LAST_REVISION {
                guard.creations_last_revision = value.trim().parse::<i64>().unwrap_or(0).max(0);
            }
        }
        if let Some(db) = &self.sqlite {
            let _ = db.set_meta(key, value);
        }
    }

    pub fn delete_cache_meta(&self, key: &str) {
        {
            let mut guard = self.state.write();
            guard.cache_meta.remove(key);
            if key == META_CREATIONS_LAST_REVISION {
                guard.creations_last_revision = 0;
            }
        }
        if let Some(db) = &self.sqlite {
            let _ = db.delete_meta(key);
        }
    }

    fn ensure_local_aead_key(&self) -> Option<[u8; 32]> {
        if let Some(k) = self.state.read().local_aead_key {
            return Some(k);
        }
        let mut key_opt = None;
        if let Some(db) = &self.sqlite {
            let key_path = db.base_dir().join(".e2ee_cache.key");
            if let Ok(bytes) = std::fs::read(&key_path) {
                if bytes.len() == 32 {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&bytes);
                    key_opt = Some(arr);
                }
            }
            if key_opt.is_none() {
                if let Ok(generated) = crate::e2ee::keys::random_32() {
                    if let Some(parent) = key_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let wrote = {
                        #[cfg(unix)]
                        {
                            use std::io::Write;
                            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                            std::fs::OpenOptions::new()
                                .create(true)
                                .write(true)
                                .truncate(true)
                                .mode(0o600)
                                .open(&key_path)
                                .and_then(|mut f| {
                                    let _ = f.set_permissions(std::fs::Permissions::from_mode(
                                        0o600,
                                    ));
                                    f.write_all(&generated)
                                })
                                .is_ok()
                        }
                        #[cfg(not(unix))]
                        {
                            std::fs::write(&key_path, generated).is_ok()
                        }
                    };
                    if wrote {
                        key_opt = Some(generated);
                    }
                }
            }
        } else {
            key_opt = crate::e2ee::keys::random_32().ok();
        }
        if let Some(k) = key_opt {
            self.state.write().local_aead_key = Some(k);
        }
        key_opt
    }

    /// Stores a ChaCha20-Poly1305 AEAD-encrypted value in `cache_meta` so cleartext never reaches SQLite.
    pub fn set_encrypted_cache_meta(&self, key: &str, plaintext: &str) -> bool {
        let Some(aead_key) = self.ensure_local_aead_key() else {
            return false;
        };
        let Ok(sealed) = crate::e2ee::keys::seal_local_cache_blob(
            &aead_key,
            key.as_bytes(),
            plaintext.as_bytes(),
        ) else {
            return false;
        };
        self.set_cache_meta(key, &sealed);
        true
    }

    /// Reads and authenticates an AEAD-encrypted value from `cache_meta`.
    /// Rejects unencrypted cleartext or tampered ciphertext.
    pub fn get_encrypted_cache_meta(&self, key: &str) -> Option<String> {
        let raw = self.get_cache_meta(key)?;
        let aead_key = self.ensure_local_aead_key()?;
        let pt = crate::e2ee::keys::open_local_cache_blob(&aead_key, key.as_bytes(), &raw).ok()?;
        String::from_utf8(pt).ok()
    }

    pub fn creations_last_revision(&self) -> i64 {
        if let Some(db) = &self.sqlite {
            if let Ok(rev) = db.creations_last_revision() {
                return rev;
            }
        }
        self.state.read().creations_last_revision
    }

    pub fn save_creations_last_revision(&self, revision: i64) {
        let clamped = revision.max(0);
        let next_rev = {
            let mut guard = self.state.write();
            guard.creations_last_revision = guard.creations_last_revision.max(clamped);
            let next = guard.creations_last_revision;
            guard
                .cache_meta
                .insert(META_CREATIONS_LAST_REVISION.to_string(), next.to_string());
            next
        };
        if let Some(db) = &self.sqlite {
            let _ = db.save_creations_last_revision(next_rev);
            if let Ok(db_rev) = db.creations_last_revision() {
                let mut guard = self.state.write();
                guard.creations_last_revision = guard.creations_last_revision.max(db_rev);
                let synced = guard.creations_last_revision;
                guard
                    .cache_meta
                    .insert(META_CREATIONS_LAST_REVISION.to_string(), synced.to_string());
            }
        }
    }

    pub fn upsert_user_creations(&self, items: &[UserCreationDto]) {
        if items.is_empty() {
            return;
        }
        {
            let mut guard = self.state.write();
            for item in items {
                let existing = guard.user_creations.get(&item.creation_id);
                if should_apply_creation_update(existing, item) {
                    guard
                        .user_creations
                        .insert(item.creation_id.clone(), item.clone());
                }
            }
        }
        if let Some(db) = &self.sqlite {
            let _ = db.upsert_user_creations(items);
        }
    }

    pub fn apply_creations_sync_delta(
        &self,
        latest_revision: i64,
        items: &[UserCreationDto],
    ) -> i64 {
        let mut next_rev = {
            let mut guard = self.state.write();
            let mut max_item_rev: i64 = 0;
            for item in items {
                max_item_rev = max_item_rev.max(item.cloud_revision.max(0));
                let existing = guard.user_creations.get(&item.creation_id);
                if should_apply_creation_update(existing, item) {
                    guard
                        .user_creations
                        .insert(item.creation_id.clone(), item.clone());
                }
            }
            let updated_rev = guard
                .creations_last_revision
                .max(latest_revision.max(0))
                .max(max_item_rev);
            guard.creations_last_revision = updated_rev;
            guard.cache_meta.insert(
                META_CREATIONS_LAST_REVISION.to_string(),
                updated_rev.to_string(),
            );
            updated_rev
        };
        if let Some(db) = &self.sqlite {
            if let Ok(db_rev) = db.apply_creations_sync_delta(latest_revision, items) {
                next_rev = next_rev.max(db_rev);
                let mut guard = self.state.write();
                guard.creations_last_revision = guard.creations_last_revision.max(next_rev);
                let synced = guard.creations_last_revision;
                guard
                    .cache_meta
                    .insert(META_CREATIONS_LAST_REVISION.to_string(), synced.to_string());
            }
        }
        next_rev
    }

    pub fn load_user_creations(
        &self,
        kind: Option<CreationKind>,
        status: Option<CreationReviewStatus>,
    ) -> Vec<UserCreationDto> {
        if let Some(db) = &self.sqlite {
            if let Ok(items) = db.load_user_creations(kind, status) {
                return items;
            }
        }
        let guard = self.state.read();
        let mut items: Vec<UserCreationDto> = guard
            .user_creations
            .values()
            .filter(|item| item.deleted_at_ms.is_none())
            .filter(|item| kind.map_or(true, |k| item.kind == k))
            .filter(|item| status.map_or(true, |s| item.review_status == s))
            .cloned()
            .collect();
        sort_user_creations(&mut items);
        items
    }

    pub fn get_user_creation(&self, creation_id: &str) -> Option<UserCreationDto> {
        if let Some(db) = &self.sqlite {
            if let Ok(found) = db.get_user_creation(creation_id) {
                return found;
            }
        }
        self.state
            .read()
            .user_creations
            .get(creation_id)
            .filter(|item| item.deleted_at_ms.is_none())
            .cloned()
    }

    pub fn upsert_user_creation_state(&self, state: UserCreationStateDto) {
        {
            let mut guard = self.state.write();
            let should_apply = guard
                .user_creation_states
                .get(&state.creation_id)
                .map_or(true, |prev| state.updated_at_ms >= prev.updated_at_ms);
            if should_apply {
                guard
                    .user_creation_states
                    .insert(state.creation_id.clone(), state.clone());
            }
        }
        if let Some(db) = &self.sqlite {
            let _ = db.upsert_user_creation_state(&state);
        }
    }

    pub fn upsert_user_creation_states(&self, states: &[UserCreationStateDto]) {
        if states.is_empty() {
            return;
        }
        {
            let mut guard = self.state.write();
            for state in states {
                let should_apply = guard
                    .user_creation_states
                    .get(&state.creation_id)
                    .map_or(true, |prev| state.updated_at_ms >= prev.updated_at_ms);
                if should_apply {
                    guard
                        .user_creation_states
                        .insert(state.creation_id.clone(), state.clone());
                }
            }
        }
        if let Some(db) = &self.sqlite {
            let _ = db.upsert_user_creation_states(states);
        }
    }

    pub fn load_user_creation_states(&self) -> Vec<UserCreationStateDto> {
        if let Some(db) = &self.sqlite {
            if let Ok(items) = db.load_user_creation_states() {
                return items;
            }
        }
        let mut items: Vec<UserCreationStateDto> = self
            .state
            .read()
            .user_creation_states
            .values()
            .cloned()
            .collect();
        sort_user_creation_states(&mut items);
        items
    }

    pub fn get_user_creation_state(&self, creation_id: &str) -> Option<UserCreationStateDto> {
        if let Some(db) = &self.sqlite {
            if let Ok(found) = db.get_user_creation_state(creation_id) {
                return found;
            }
        }
        self.state
            .read()
            .user_creation_states
            .get(creation_id)
            .cloned()
    }

    pub fn upsert_public_catalog_items(&self, items: &[PublicCatalogItemDto]) {
        if items.is_empty() {
            return;
        }
        let cached_at_ms = chrono::Utc::now().timestamp_millis();
        {
            let mut guard = self.state.write();
            for item in items {
                guard
                    .public_catalog
                    .insert(item.creation_id.clone(), (item.clone(), cached_at_ms));
            }
        }
        if let Some(db) = &self.sqlite {
            let _ = db.upsert_public_catalog_items(items, cached_at_ms);
        }
    }

    pub fn remove_public_catalog_item(&self, creation_id: &str) -> bool {
        let mut removed = {
            let mut guard = self.state.write();
            guard.public_catalog.remove(creation_id).is_some()
        };
        if let Some(db) = &self.sqlite {
            if let Ok(db_removed) = db.remove_public_catalog_item(creation_id) {
                removed = removed || db_removed;
            }
        }
        removed
    }

    pub fn load_public_catalog_items(
        &self,
        kind: Option<CreationKind>,
    ) -> Vec<PublicCatalogItemDto> {
        if let Some(db) = &self.sqlite {
            if let Ok(items) = db.load_public_catalog_items(kind) {
                return items;
            }
        }
        let guard = self.state.read();
        let mut items: Vec<PublicCatalogItemDto> = guard
            .public_catalog
            .values()
            .map(|(item, _)| item)
            .filter(|item| kind.map_or(true, |k| item.kind == k))
            .cloned()
            .collect();
        sort_public_catalog_items(&mut items);
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use gpui_telegram_core::types::PeerId;
    use std::time::Instant;
    use tempfile::TempDir;

    fn make_msg(chat_id: i64, msg_id: i64, ts_ms: i64, text: &str) -> MessageItem {
        let mut m = MessageItem::new(
            MessageId(msg_id),
            ChatId(chat_id),
            UserId(1),
            PeerId::Chat(ChatId(chat_id)),
            MessageContent::Text {
                text: text.to_string(),
                entities: Vec::new(),
            },
        );
        m.date = chrono::Utc.timestamp_millis_opt(ts_ms).unwrap();
        m
    }

    fn make_summary(chat_id: u64, title: &str) -> ChatSummary {
        ChatSummary {
            chat_id,
            title: title.to_string(),
            chat_type: 1,
            unread_count: 0,
            last_message: Some("init".to_string()),
            is_group: Some(false),
            is_bot: Some(false),
            avatar_color: None,
            updated_at: Some(1_000),
        }
    }

    #[test]
    fn test_local_store_secondary_index_lifecycle_and_sqlite_reload_parity() {
        let dir = TempDir::new().unwrap();
        let store = LocalStore::open_with_dir(dir.path()).unwrap();

        // 1. Out-of-order message insertion & canonical sorting
        let cid = ChatId(10);
        store.insert_message(make_msg(10, 3, 3_000, "third"));
        store.insert_message(make_msg(10, 1, 1_000, "first"));
        store.insert_message(make_msg(10, 2, 2_000, "second"));
        let msgs = store.get_messages(cid).unwrap();
        let ids: Vec<i64> = msgs.iter().map(|m| m.id.0).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(store.find_chat_id_for_message(MessageId(2)), Some(cid));

        // 2. Reaction-only message lookup & cleanup
        store.update_reactions(
            ChatId(20),
            MessageId(999),
            vec![ReactionCount::new("🔥", 1, true)],
        );
        assert_eq!(store.find_chat_id_for_message(MessageId(999)), Some(ChatId(20)));
        store.clear_chat_messages(ChatId(20));
        assert_eq!(store.find_chat_id_for_message(MessageId(999)), None);

        // 3. Optimistic client_nonce ack updates id + secondary indexes + reactions
        let mut opt = make_msg(10, -50, 4_000, "pending").with_client_nonce(777);
        opt.reactions = vec![ReactionCount::new("👍", 1, true)];
        store.insert_message(opt);
        store.ack_client_nonce(777, MessageId(4));
        assert_eq!(store.find_chat_id_for_message(MessageId(4)), Some(cid));
        assert_eq!(
            store.get_reactions(cid, MessageId(4)).unwrap()[0].emoji,
            "👍"
        );

        // 4. Delete updates msg_to_chat
        store.delete_messages(cid, &[MessageId(2)]);
        assert_eq!(store.find_chat_id_for_message(MessageId(2)), None);

        // 5. TTL expiry tracking & purge
        assert_eq!(store.earliest_ttl_expiry_ms(), None);
        let mut expiring = make_msg(10, 5, 5_000, "ephemeral");
        expiring.expires_at_ms = Some(6_500);
        store.insert_message(expiring);
        assert_eq!(store.earliest_ttl_expiry_ms(), Some(6_500));
        let purged = store.purge_expired_messages(7_000);
        assert_eq!(purged, vec![(cid, vec![MessageId(5)])]);
        assert_eq!(store.find_chat_id_for_message(MessageId(5)), None);
        assert_eq!(store.earliest_ttl_expiry_ms(), None);

        // 6. IndexedDialogSummaries move-to-front + unread update + SQLite reload order
        let summaries = vec![
            make_summary(101, "Alpha"),
            make_summary(102, "Bravo"),
            make_summary(103, "Charlie"),
            make_summary(104, "Delta"),
        ];
        store.replace_cached_dialog_summaries(&summaries);
        store.update_cached_dialog_preview(103, "hello charlie".into(), 9_000, Some(2));
        store.update_cached_dialog_preview(104, "hello delta".into(), 9_500, Some(1));
        store.set_chat_unread_count(ChatId(102), 7);

        let in_mem: Vec<u64> = store
            .get_cached_dialog_summaries()
            .iter()
            .map(|c| c.chat_id)
            .collect();
        assert_eq!(in_mem, vec![104, 103, 101, 102]);
        assert_eq!(store.get_cached_dialog_summaries()[0].unread_count, 1);
        assert_eq!(store.get_cached_dialog_summaries()[1].unread_count, 2);
        assert_eq!(store.get_cached_dialog_summaries()[3].unread_count, 7);

        // Reopen from SQLite and verify identical persisted order & counts
        let reloaded = LocalStore::open_with_dir(dir.path()).unwrap();
        let reloaded_ids: Vec<u64> = reloaded
            .get_cached_dialog_summaries()
            .iter()
            .map(|c| c.chat_id)
            .collect();
        assert_eq!(reloaded_ids, vec![104, 103, 101, 102]);
        assert_eq!(reloaded.get_cached_dialog_summaries()[3].unread_count, 7);
        assert_eq!(reloaded.find_chat_id_for_message(MessageId(4)), Some(cid));
    }

    #[test]
    fn test_local_store_algorithmic_speedup_proofs() {
        // --- Proof 1: find_chat_id_for_message O(1) vs O(TotalMsgs) full scan ---
        const CHATS: i64 = 200;
        const MSGS_PER_CHAT: i64 = 100; // 20,000 total messages
        const LOOKUPS: usize = 500;

        let store = LocalStore::new();
        let mut legacy_msgs: HashMap<ChatId, Vec<MessageItem>> = HashMap::new();
        let mut target_ids = Vec::with_capacity(LOOKUPS);
        let mut next_id = 1i64;
        for c in 1..=CHATS {
            let mut vec = Vec::with_capacity(MSGS_PER_CHAT as usize);
            for m in 0..MSGS_PER_CHAT {
                let item = make_msg(c, next_id, 1_700_000_000_000 + m * 10, "msg");
                if (next_id as usize) % ((CHATS * MSGS_PER_CHAT) as usize / LOOKUPS) == 0
                    && target_ids.len() < LOOKUPS
                {
                    target_ids.push((MessageId(next_id), ChatId(c)));
                }
                store.insert_message(item.clone());
                vec.push(item);
                next_id += 1;
            }
            legacy_msgs.insert(ChatId(c), vec);
        }

        let t_fast = Instant::now();
        for &(mid, expected_cid) in &target_ids {
            assert_eq!(store.find_chat_id_for_message(mid), Some(expected_cid));
        }
        let fast_find = t_fast.elapsed();

        let t_legacy = Instant::now();
        for &(mid, expected_cid) in &target_ids {
            let mut found = None;
            for (&cid, list) in &legacy_msgs {
                if cid.0 > 0 && list.iter().any(|m| m.id == mid) {
                    found = Some(cid);
                    break;
                }
            }
            assert_eq!(found, Some(expected_cid));
        }
        let legacy_find = t_legacy.elapsed();
        let find_speedup = legacy_find.as_secs_f64() / fast_find.as_secs_f64().max(1e-9);
        eprintln!(
            "[PERF PROOF] LocalStore::find_chat_id_for_message (20,000 msgs x {LOOKUPS} lookups): legacy={legacy_find:?} -> indexed={fast_find:?} ({find_speedup:.1}x faster)"
        );
        assert!(
            find_speedup >= 100.0,
            "Expected >=100x find_chat_id_for_message speedup, got {find_speedup:.1}x (fast={fast_find:?}, legacy={legacy_find:?})"
        );

        // --- Proof 2: update_cached_dialog_preview O(1) vs O(D) Vec shift ---
        const DIALOGS: u64 = 10_000;
        let summaries: Vec<ChatSummary> = (1..=DIALOGS)
            .map(|id| make_summary(id, &format!("Chat {id}")))
            .collect();
        let updates_fast: Vec<(u64, String, i64)> = (1..=DIALOGS)
            .rev()
            .map(|id| (id, format!("hi {id}"), 2_000 + id as i64))
            .collect();
        let updates_legacy = updates_fast.clone();

        let d_store = LocalStore::new();
        d_store.replace_cached_dialog_summaries(&summaries);

        let t_fast_d = Instant::now();
        for (id, msg, ts) in updates_fast {
            d_store.update_cached_dialog_preview(id, msg, ts, Some(1));
        }
        let fast_dialog = t_fast_d.elapsed();

        let mut legacy_dialogs = summaries.clone();
        let t_legacy_d = Instant::now();
        for (id, msg, ts) in updates_legacy {
            if let Some(pos) = legacy_dialogs.iter().position(|c| c.chat_id == id) {
                let mut item = legacy_dialogs.remove(pos);
                item.last_message = Some(msg);
                item.updated_at = Some(ts);
                item.unread_count = item.unread_count.saturating_add(1);
                legacy_dialogs.insert(0, item);
            }
        }
        let legacy_dialog = t_legacy_d.elapsed();

        // Exact order parity
        let got_order: Vec<u64> = d_store
            .get_cached_dialog_summaries()
            .iter()
            .map(|c| c.chat_id)
            .collect();
        let exp_order: Vec<u64> = legacy_dialogs.iter().map(|c| c.chat_id).collect();
        assert_eq!(got_order, exp_order);

        let dialog_speedup = legacy_dialog.as_secs_f64() / fast_dialog.as_secs_f64().max(1e-9);
        eprintln!(
            "[PERF PROOF] LocalStore::update_cached_dialog_preview (D={DIALOGS} dialogs x {DIALOGS} moves): legacy={legacy_dialog:?} -> indexed={fast_dialog:?} ({dialog_speedup:.1}x faster)"
        );
        assert!(
            dialog_speedup >= 100.0,
            "Expected >=100x dialog preview speedup on D={DIALOGS}, got {dialog_speedup:.1}x (fast={fast_dialog:?}, legacy={legacy_dialog:?})"
        );

        // --- Proof 3: insert_message O(log M) BTreeMap vs legacy O(M) retain+sort ---
        const BACKFILL_MSGS: i64 = 3_000;
        let items_fast: Vec<MessageItem> = (0..BACKFILL_MSGS)
            .map(|i| {
                // Reverse-chronological backfill (worst case for Vec::sort_by_key + retain)
                let id = BACKFILL_MSGS - i;
                make_msg(55, id, 1_700_000_000_000 + id * 100, "backfill")
            })
            .collect();
        let items_legacy = items_fast.clone();

        let m_store = LocalStore::new();
        let t_fast_m = Instant::now();
        for item in items_fast {
            m_store.insert_message(item);
        }
        let fast_insert = t_fast_m.elapsed();

        let mut legacy_vec: Vec<MessageItem> = Vec::new();
        let t_legacy_m = Instant::now();
        for item in items_legacy {
            legacy_vec.retain(|e| e.id != item.id);
            legacy_vec.push(item);
            legacy_vec.sort_by_key(|m| (m.date.timestamp_millis(), m.id.0));
        }
        let legacy_insert = t_legacy_m.elapsed();

        let got_ids: Vec<i64> = m_store
            .get_messages(ChatId(55))
            .unwrap()
            .iter()
            .map(|m| m.id.0)
            .collect();
        let exp_ids: Vec<i64> = legacy_vec.iter().map(|m| m.id.0).collect();
        assert_eq!(got_ids, exp_ids);

        let insert_speedup = legacy_insert.as_secs_f64() / fast_insert.as_secs_f64().max(1e-9);
        eprintln!(
            "[PERF PROOF] LocalStore::insert_message (M={BACKFILL_MSGS} reverse backfill): legacy={legacy_insert:?} -> indexed={fast_insert:?} ({insert_speedup:.1}x faster)"
        );
        assert!(
            insert_speedup >= 15.0,
            "Expected strong O(M log M) vs O(M^2) insert speedup on M={BACKFILL_MSGS}, got {insert_speedup:.1}x (fast={fast_insert:?}, legacy={legacy_insert:?})"
        );
    }

    #[test]
    fn test_update_cached_dialog_title_persists_in_place_without_reordering() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = LocalStore::open_with_dir(dir.path()).expect("open sqlite store");
        let summaries = vec![
            make_summary(101, "Alpha"),
            make_summary(102, "全球法布施 cli"),
            make_summary(103, "Gamma"),
        ];
        store.replace_cached_dialog_summaries(&summaries);

        store.update_cached_dialog_title(102, "宝典".to_string());

        let updated = store.get_cached_dialog_summaries();
        assert_eq!(
            updated
                .iter()
                .map(|c| (c.chat_id, c.title.as_str()))
                .collect::<Vec<_>>(),
            vec![(101, "Alpha"), (102, "宝典"), (103, "Gamma")]
        );
        drop(store);

        let reopened = LocalStore::open_with_dir(dir.path()).expect("reopen sqlite store");
        let persisted = reopened.get_cached_dialog_summaries();
        assert_eq!(
            persisted
                .iter()
                .map(|c| (c.chat_id, c.title.as_str()))
                .collect::<Vec<_>>(),
            vec![(101, "Alpha"), (102, "宝典"), (103, "Gamma")]
        );
    }

    #[test]
    fn upsert_cached_historical_message_maintains_ascending_message_id_order() {
        let store = LocalStore::new();
        for (mid, txt) in [(102u64, "final"), (100u64, "user"), (101u64, "commentary")] {
            store.upsert_cached_historical_message(
                42,
                crate::net::HistoricalMessage {
                    message_id: mid,
                    sender_id: 1,
                    text: txt.to_string(),
                    ..Default::default()
                },
            );
        }
        let snap = store.get_cached_chat_history(42).expect("cached history");
        let ids: Vec<u64> = snap.messages.iter().map(|m| m.message_id).collect();
        assert_eq!(ids, vec![100, 101, 102]);
    }

    #[test]
    fn side_chat_threads_and_messages_persist_and_isolate_across_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = LocalStore::open_with_dir(dir.path()).expect("open sqlite store");

        // Main Chat cached history must stay completely independent from Side Chats.
        store.upsert_cached_historical_message(
            42,
            crate::net::HistoricalMessage {
                message_id: 1,
                sender_id: 2,
                text: "Main chat welcome".to_string(),
                ..Default::default()
            },
        );
        store.replace_side_chat_threads(
            42,
            vec![
                super::PersistedSideChatThread {
                    chat_id: 42,
                    thread_id: "thread-1".to_string(),
                    title: "你可以操控电脑吗".to_string(),
                    sort_order: 0,
                    is_active: false,
                    created_at_ms: 1000,
                    updated_at_ms: 1000,
                },
                super::PersistedSideChatThread {
                    chat_id: 42,
                    thread_id: "thread-2".to_string(),
                    title: "回复微信消息".to_string(),
                    sort_order: 1,
                    is_active: true,
                    created_at_ms: 2000,
                    updated_at_ms: 2000,
                },
            ],
        );
        store.replace_side_chat_messages(
            42,
            "thread-1",
            vec![
                super::PersistedSideChatMessage {
                    chat_id: 42,
                    thread_id: "thread-1".to_string(),
                    msg_id: 9001,
                    sort_seq: 0,
                    created_at_ms: 1001,
                    updated_at_ms: 1001,
                    payload_json: r#"{"id":9001,"text":"你可以操控电脑吗"}"#.to_string(),
                },
                super::PersistedSideChatMessage {
                    chat_id: 42,
                    thread_id: "thread-1".to_string(),
                    msg_id: 9002,
                    sort_seq: 1,
                    created_at_ms: 1002,
                    updated_at_ms: 1002,
                    payload_json: r#"{"id":9002,"text":"可以"}"#.to_string(),
                },
            ],
        );
        store.replace_side_chat_messages(
            42,
            "thread-2",
            vec![super::PersistedSideChatMessage {
                chat_id: 42,
                thread_id: "thread-2".to_string(),
                msg_id: 9100,
                sort_seq: 0,
                created_at_ms: 2001,
                updated_at_ms: 2001,
                payload_json: r#"{"id":9100,"text":"回复微信"}"#.to_string(),
            }],
        );
        drop(store);

        // Reopen from SQLite and verify exact round-trip of threads, active flag, and messages.
        let reopened = LocalStore::open_with_dir(dir.path()).expect("reopen sqlite store");
        let threads = reopened.get_side_chat_threads(42);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].thread_id, "thread-1");
        assert!(!threads[0].is_active);
        assert_eq!(threads[1].thread_id, "thread-2");
        assert!(threads[1].is_active);

        let t1_msgs = reopened.get_side_chat_messages(42, "thread-1");
        assert_eq!(t1_msgs.len(), 2);
        assert_eq!(t1_msgs[0].msg_id, 9001);
        assert_eq!(t1_msgs[1].msg_id, 9002);
        let t2_msgs = reopened.get_side_chat_messages(42, "thread-2");
        assert_eq!(t2_msgs.len(), 1);
        assert_eq!(t2_msgs[0].msg_id, 9100);

        // Switching active thread back to Main Chat clears is_active across all side chats.
        reopened.set_active_side_chat_thread(42, None);
        drop(reopened);
        let reopened2 = LocalStore::open_with_dir(dir.path()).expect("reopen2 sqlite store");
        assert!(
            reopened2
                .get_side_chat_threads(42)
                .iter()
                .all(|t| !t.is_active)
        );

        // Deleting one side chat deletes only its thread + messages; others & Main Chat stay intact.
        reopened2.delete_side_chat_thread(42, "thread-1");
        drop(reopened2);
        let reopened3 = LocalStore::open_with_dir(dir.path()).expect("reopen3 sqlite store");
        let remaining = reopened3.get_side_chat_threads(42);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].thread_id, "thread-2");
        assert!(reopened3.get_side_chat_messages(42, "thread-1").is_empty());
        assert_eq!(reopened3.get_side_chat_messages(42, "thread-2").len(), 1);
        assert_eq!(
            reopened3
                .get_cached_chat_history(42)
                .expect("main history intact")
                .messages
                .len(),
            1
        );

        // Clearing side chats for chat 42 removes remaining side chats while leaving Main Chat untouched.
        reopened3.clear_side_chats_for_chat(42);
        assert!(reopened3.get_side_chat_threads(42).is_empty());
        assert!(reopened3.get_all_side_chat_messages_for_chat(42).is_empty());
        assert_eq!(
            reopened3
                .get_cached_chat_history(42)
                .expect("main history still intact")
                .messages
                .len(),
            1
        );
    }

    #[test]
    fn pending_local_bot_archives_persist_across_reopen_and_delete_idempotently() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = LocalStore::open_with_dir(dir.path()).expect("open sqlite store");
        let nonce_1 = 1_733_555_000_101u64;
        let nonce_2 = 1_733_555_000_202u64;
        let nonce_3 = 1_733_555_000_303u64;

        store.upsert_pending_local_bot_archive(super::PersistedPendingBotArchive {
            chat_id: 42,
            client_nonce: nonce_1,
            bot_user_id: 777_000,
            sender_name: "全球法布施".to_string(),
            text: "已排查小程序崩溃原因：缺少启动配置文件。".to_string(),
            anchor_remote_msg_id: 10,
            created_at_ms: 1000,
        });
        store.upsert_pending_local_bot_archive(super::PersistedPendingBotArchive {
            chat_id: 42,
            client_nonce: nonce_2,
            bot_user_id: 777_000,
            sender_name: "全球法布施".to_string(),
            text: "第二条待归档回复".to_string(),
            anchor_remote_msg_id: 10,
            created_at_ms: 2000,
        });
        store.upsert_pending_local_bot_archive(super::PersistedPendingBotArchive {
            chat_id: 99,
            client_nonce: nonce_3,
            bot_user_id: 777_001,
            sender_name: "其他助手".to_string(),
            text: "其他会话待归档回复".to_string(),
            anchor_remote_msg_id: 0,
            created_at_ms: 3000,
        });
        assert_eq!(store.max_pending_bot_archive_nonce(), nonce_3);
        store.flush_and_checkpoint();
        drop(store);

        let reopened = LocalStore::open_with_dir(dir.path()).expect("reopen sqlite store");
        assert!(reopened.has_any_cached_data());
        assert_eq!(reopened.max_pending_bot_archive_nonce(), nonce_3);
        let chat42 = reopened.get_pending_local_bot_archives(42);
        assert_eq!(chat42.len(), 2);
        assert_eq!(chat42[0].client_nonce, nonce_1);
        assert_eq!(chat42[1].client_nonce, nonce_2);
        assert_eq!(reopened.list_all_pending_local_bot_archives().len(), 2);

        reopened.delete_pending_local_bot_archive(42, nonce_1);
        reopened.flush_and_checkpoint();
        drop(reopened);

        let reopened2 = LocalStore::open_with_dir(dir.path()).expect("reopen2 sqlite store");
        let chat42_after = reopened2.get_pending_local_bot_archives(42);
        assert_eq!(chat42_after.len(), 1);
        assert_eq!(chat42_after[0].client_nonce, nonce_2);

        reopened2.clear_pending_local_bot_archives(42);
        assert!(reopened2.get_pending_local_bot_archives(42).is_empty());
        assert_eq!(reopened2.get_pending_local_bot_archives(99).len(), 1);
    }

    #[test]
    fn restart_watermarks_and_outbox_listing_cover_side_chats_and_pending_sends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = LocalStore::open_with_dir(dir.path()).expect("open sqlite store");
        let local_base = 0x7FFF_0000_0000_0000u64;

        store.upsert_local_chat_message(super::PersistedLocalChatMessage {
            chat_id: 42,
            local_msg_id: local_base + 5,
            anchor_remote_msg_id: 1,
            created_at_ms: 1000,
            updated_at_ms: 1000,
            payload_json: "{}".to_string(),
        });
        store.replace_side_chat_threads(
            42,
            vec![super::PersistedSideChatThread {
                chat_id: 42,
                thread_id: "thread-1".to_string(),
                title: "下载金光明最胜王经全速循环发送".to_string(),
                sort_order: 0,
                is_active: true,
                created_at_ms: 1000,
                updated_at_ms: 1000,
            }],
        );
        store.replace_side_chat_messages(
            42,
            "thread-1",
            vec![
                super::PersistedSideChatMessage {
                    chat_id: 42,
                    thread_id: "thread-1".to_string(),
                    msg_id: 1_733_555_000_050,
                    sort_seq: 0,
                    created_at_ms: 1001,
                    updated_at_ms: 1001,
                    payload_json: r#"{"id":1733555000050}"#.to_string(),
                },
                super::PersistedSideChatMessage {
                    chat_id: 42,
                    thread_id: "thread-1".to_string(),
                    msg_id: local_base + 42,
                    sort_seq: 1,
                    created_at_ms: 1002,
                    updated_at_ms: 1002,
                    payload_json: format!(r#"{{"id":{}}}"#, local_base + 42),
                },
            ],
        );

        let outbox = crate::outbox::OutboxStore::open(dir.path()).expect("outbox store");
        let req_pending = crate::net::RichSendMessageRequest {
            chat_id: 42,
            text: Some("待重发消息".to_string()),
            ..Default::default()
        };
        outbox
            .enqueue(&req_pending, 1_733_555_000_060, 1000)
            .expect("enqueue pending");
        let req_inflight = crate::net::RichSendMessageRequest {
            chat_id: 42,
            text: Some("发送中消息".to_string()),
            ..Default::default()
        };
        outbox
            .enqueue_in_flight(&req_inflight, 1_733_555_000_061, 1001)
            .expect("enqueue in_flight");
        let req_delivered = crate::net::RichSendMessageRequest {
            chat_id: 42,
            text: Some("已送达消息".to_string()),
            ..Default::default()
        };
        outbox
            .enqueue_in_flight(&req_delivered, 1_733_555_000_062, 1002)
            .expect("enqueue delivered");
        outbox
            .mark_delivered(1_733_555_000_062, 500, 1003)
            .expect("mark delivered");
        drop(outbox);

        store.flush_and_checkpoint();
        drop(store);

        let reopened = LocalStore::open_with_dir(dir.path()).expect("reopen sqlite store");
        assert_eq!(reopened.max_any_local_message_id(local_base), Some(local_base + 42));
        assert_eq!(
            reopened.max_side_chat_message_id_below(local_base),
            1_733_555_000_050
        );
        assert_eq!(reopened.list_all_side_chat_threads().len(), 1);
        assert_eq!(reopened.list_all_side_chat_messages().len(), 1);

        let reopened_outbox = crate::outbox::OutboxStore::open(dir.path()).expect("reopened outbox");
        let active = reopened_outbox
            .list_pending_or_in_flight()
            .expect("list_pending_or_in_flight");
        let nonces: Vec<u64> = active.iter().map(|r| r.client_nonce).collect();
        assert_eq!(nonces, vec![1_733_555_000_060, 1_733_555_000_061]);
    }
}
