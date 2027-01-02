use crate::net::hermes_client::{HermesRichChatDto, HermesRichMessageDto};
use crate::net::http_client::{ChatSummary, HistoricalMessage};
use fabushi_core::error::{Result, TelegramError};
use fabushi_core::types::{ChatId, MessageId};
use fabushi_proto::automation_apps::{AutomationAppDetail, InstalledAutomationApp};
use fabushi_proto::contracts::auth::ContactDto;
use fabushi_proto::contracts::{ChatDetailDto, ChatFolderDto, DraftDto};
use fabushi_proto::creations::{
    CreationKind, CreationReviewStatus, PublicCatalogItemDto, UserCreationDto, UserCreationStateDto,
};
use fabushi_proto::message::{MessageItem, ReactionCount};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub(crate) const META_CREATIONS_LAST_REVISION: &str = "creations_last_revision";

#[derive(Debug, Clone)]
pub struct CachedMediaEntry {
    pub file_id: String,
    pub sha256: String,
    pub mime_type: Option<String>,
    pub size_bytes: u64,
    pub local_path: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CachedChatHistorySnapshot {
    pub messages: Vec<HistoricalMessage>,
    #[serde(default)]
    pub rich_messages: Vec<HermesRichMessageDto>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Strictly-local desktop timeline entry (AI error cards, browser takeover / QR / captcha /
/// vault / connector assist cards, agent plan cards, compaction markers, local dividers)
/// persisted per account and chat in SQLite so they never vanish on reload or app restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedLocalChatMessage {
    pub chat_id: u64,
    pub local_msg_id: u64,
    #[serde(default)]
    pub anchor_remote_msg_id: u64,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    pub payload_json: String,
}

/// Persisted per-chat Side Chat (`旁聊`) thread metadata so side chats and active thread
/// selection survive chat switches and application restarts without mixing with Main Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSideChatThread {
    pub chat_id: u64,
    pub thread_id: String,
    pub title: String,
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Persisted message inside a specific Side Chat (`(chat_id, thread_id)`), isolated from
/// Main Chat server history and `local_chat_messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSideChatMessage {
    pub chat_id: u64,
    pub thread_id: String,
    pub msg_id: u64,
    #[serde(default)]
    pub sort_seq: i64,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    pub payload_json: String,
}

/// Durable local backup for a Main Chat local Fabushi Bot reply bubble whose server archive
/// (`POST /api/v1/chats/{chat_id}/bot-replies/archive`) is in-flight or transiently failed,
/// ensuring zero message loss across updates, restarts, or offline periods.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPendingBotArchive {
    pub chat_id: u64,
    pub client_nonce: u64,
    pub bot_user_id: i64,
    pub sender_name: String,
    pub text: String,
    #[serde(default)]
    pub anchor_remote_msg_id: u64,
    #[serde(default)]
    pub created_at_ms: i64,
}

pub(crate) struct SqliteClientCache {
    pub(crate) conn: Mutex<Connection>,
    base_dir: PathBuf,
    media_dir: PathBuf,
}

impl std::fmt::Debug for SqliteClientCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteClientCache")
            .field("media_dir", &self.media_dir)
            .finish()
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

pub(crate) fn db_err(err: rusqlite::Error) -> TelegramError {
    TelegramError::Database(err.to_string())
}

const CLIENT_SCHEMA_SQL: &str = "
    PRAGMA busy_timeout=5000;
    PRAGMA journal_mode=WAL;
    PRAGMA synchronous=NORMAL;
    PRAGMA temp_store=MEMORY;
    PRAGMA cache_size=-32768;
    PRAGMA mmap_size=268435456;
    CREATE TABLE IF NOT EXISTS messages (
        chat_id INTEGER NOT NULL,
        msg_id INTEGER NOT NULL,
        date_ms INTEGER NOT NULL,
        payload_json TEXT NOT NULL,
        PRIMARY KEY (chat_id, msg_id)
    );
    CREATE INDEX IF NOT EXISTS idx_messages_chat_date ON messages(chat_id, date_ms, msg_id);
    CREATE TABLE IF NOT EXISTS chats (chat_id INTEGER PRIMARY KEY, payload_json TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS drafts (chat_id INTEGER PRIMARY KEY, payload_json TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS read_states (
        chat_id INTEGER PRIMARY KEY,
        read_inbox_max INTEGER NOT NULL DEFAULT 0,
        read_outbox_max INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS media_cas (
        file_id TEXT PRIMARY KEY,
        sha256 TEXT NOT NULL,
        mime_type TEXT,
        size_bytes INTEGER NOT NULL,
        local_path TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS message_reactions (
        chat_id INTEGER NOT NULL,
        msg_id INTEGER NOT NULL,
        payload_json TEXT NOT NULL,
        PRIMARY KEY (chat_id, msg_id)
    );
    CREATE TABLE IF NOT EXISTS cache_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS outbox_messages (
        client_nonce INTEGER PRIMARY KEY,
        chat_id INTEGER NOT NULL,
        payload_json TEXT NOT NULL,
        text_preview TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL,
        retry_count INTEGER NOT NULL DEFAULT 0,
        next_retry_at_ms INTEGER NOT NULL DEFAULT 0,
        last_error TEXT,
        server_message_id INTEGER,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_outbox_status_retry
        ON outbox_messages(status, next_retry_at_ms, client_nonce);
    CREATE TABLE IF NOT EXISTS file_transfers (
        transfer_id TEXT PRIMARY KEY,
        upload_id TEXT,
        direction TEXT NOT NULL DEFAULT 'upload',
        file_path TEXT NOT NULL,
        filename TEXT NOT NULL,
        mime_type TEXT NOT NULL,
        total_size INTEGER NOT NULL,
        part_size INTEGER NOT NULL,
        total_parts INTEGER NOT NULL,
        file_sha256 TEXT NOT NULL,
        chunk_hashes_json TEXT NOT NULL,
        uploaded_parts_json TEXT NOT NULL,
        status TEXT NOT NULL,
        server_file_id TEXT,
        last_error TEXT,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_file_transfers_status
        ON file_transfers(status, updated_at_ms);
    CREATE TABLE IF NOT EXISTS folders (folder_id INTEGER PRIMARY KEY, payload_json TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS chat_ttls (chat_id INTEGER PRIMARY KEY, ttl_seconds INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS e2ee_identity (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        x25519_sec BLOB NOT NULL,
        x25519_pub BLOB NOT NULL,
        ed25519_sec BLOB NOT NULL,
        ed25519_pub BLOB NOT NULL,
        next_spk_id INTEGER NOT NULL,
        next_otpk_id INTEGER NOT NULL,
        created_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS e2ee_signed_prekeys (
        key_id INTEGER PRIMARY KEY,
        secret BLOB NOT NULL,
        public BLOB NOT NULL,
        signature BLOB NOT NULL,
        created_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS e2ee_one_time_prekeys (
        key_id INTEGER PRIMARY KEY,
        secret BLOB NOT NULL,
        public BLOB NOT NULL,
        consumed INTEGER NOT NULL DEFAULT 0,
        created_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS e2ee_sessions (
        peer_user_id INTEGER NOT NULL,
        peer_device_id TEXT NOT NULL,
        state_json TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (peer_user_id, peer_device_id)
    );
    CREATE TABLE IF NOT EXISTS e2ee_sender_keys (
        chat_id INTEGER NOT NULL,
        sender_user_id INTEGER NOT NULL,
        sender_device_id TEXT NOT NULL,
        state_json TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_id, sender_user_id, sender_device_id)
    );
    CREATE TABLE IF NOT EXISTS e2ee_sender_key_history (
        chat_id INTEGER NOT NULL,
        sender_user_id INTEGER NOT NULL,
        sender_device_id TEXT NOT NULL,
        chain_id INTEGER NOT NULL,
        state_json TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_id, sender_user_id, sender_device_id, chain_id)
    );
    CREATE TABLE IF NOT EXISTS e2ee_distributed_keys (
        chat_id INTEGER NOT NULL,
        chain_id INTEGER NOT NULL,
        peer_user_id INTEGER NOT NULL,
        peer_device_id TEXT NOT NULL,
        distributed_at_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_id, chain_id, peer_user_id, peer_device_id)
    );
    CREATE TABLE IF NOT EXISTS user_creations_cache (
        creation_id TEXT PRIMARY KEY,
        cloud_revision INTEGER NOT NULL,
        kind TEXT NOT NULL,
        review_status TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        deleted_at_ms INTEGER,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_user_creations_cache_kind_updated
        ON user_creations_cache(kind, updated_at_ms DESC);
    CREATE TABLE IF NOT EXISTS user_creation_states_cache (
        creation_id TEXT PRIMARY KEY,
        state_json TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS public_catalog_cache (
        creation_id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        cached_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_public_catalog_cache_kind_cached
        ON public_catalog_cache(kind, cached_at_ms DESC);
    CREATE TABLE IF NOT EXISTS installed_automation_apps (
        app_id TEXT PRIMARY KEY,
        slug TEXT NOT NULL,
        name TEXT NOT NULL,
        installed_version TEXT NOT NULL,
        installed_at_ms INTEGER NOT NULL,
        last_run_at_ms INTEGER,
        payload_json TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_installed_automation_apps_updated
        ON installed_automation_apps(updated_at_ms DESC, app_id);
    CREATE TABLE IF NOT EXISTS automation_app_cache (
        app_id TEXT PRIMARY KEY,
        slug TEXT NOT NULL,
        latest_version TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        cached_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS cached_dialog_summaries (
        chat_id INTEGER PRIMARY KEY,
        sort_order INTEGER NOT NULL,
        payload_json TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_cached_dialog_summaries_order
        ON cached_dialog_summaries(sort_order ASC, chat_id ASC);
    CREATE TABLE IF NOT EXISTS cached_rich_chats (chat_id INTEGER PRIMARY KEY, payload_json TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS cached_chat_histories (
        chat_id INTEGER PRIMARY KEY,
        payload_json TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS local_chat_messages (
        chat_id INTEGER NOT NULL,
        local_msg_id INTEGER NOT NULL,
        anchor_remote_msg_id INTEGER NOT NULL DEFAULT 0,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        payload_json TEXT NOT NULL,
        PRIMARY KEY (chat_id, local_msg_id)
    );
    CREATE INDEX IF NOT EXISTS idx_local_chat_messages_chat_order
        ON local_chat_messages(chat_id, created_at_ms ASC, local_msg_id ASC);
    CREATE TABLE IF NOT EXISTS cached_contacts (
        user_id INTEGER PRIMARY KEY,
        sort_order INTEGER NOT NULL,
        payload_json TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_cached_contacts_order
        ON cached_contacts(sort_order ASC, user_id ASC);
    CREATE TABLE IF NOT EXISTS side_chat_threads (
        chat_id INTEGER NOT NULL,
        thread_id TEXT NOT NULL,
        title TEXT NOT NULL,
        sort_order INTEGER NOT NULL DEFAULT 0,
        is_active INTEGER NOT NULL DEFAULT 0,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_id, thread_id)
    );
    CREATE INDEX IF NOT EXISTS idx_side_chat_threads_chat_order
        ON side_chat_threads(chat_id, sort_order ASC, created_at_ms ASC);
    CREATE TABLE IF NOT EXISTS side_chat_messages (
        chat_id INTEGER NOT NULL,
        thread_id TEXT NOT NULL,
        msg_id INTEGER NOT NULL,
        sort_seq INTEGER NOT NULL DEFAULT 0,
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        payload_json TEXT NOT NULL,
        PRIMARY KEY (chat_id, thread_id, msg_id)
    );
    CREATE INDEX IF NOT EXISTS idx_side_chat_messages_order
        ON side_chat_messages(chat_id, thread_id, sort_seq ASC, created_at_ms ASC, msg_id ASC);
    CREATE TABLE IF NOT EXISTS pending_local_bot_archives (
        chat_id INTEGER NOT NULL,
        client_nonce INTEGER NOT NULL,
        bot_user_id INTEGER NOT NULL,
        sender_name TEXT NOT NULL DEFAULT '',
        text TEXT NOT NULL,
        anchor_remote_msg_id INTEGER NOT NULL DEFAULT 0,
        created_at_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_id, client_nonce)
    );
    CREATE INDEX IF NOT EXISTS idx_pending_local_bot_archives_order
        ON pending_local_bot_archives(chat_id, created_at_ms ASC, client_nonce ASC);
";

impl SqliteClientCache {
    pub(crate) fn open(base_dir: &Path) -> Result<Self> {
        let media_dir = base_dir.join("media");
        std::fs::create_dir_all(&media_dir)?;
        let db_path = base_dir.join("client_cache.db");
        let conn = Connection::open(&db_path).map_err(db_err)?;
        conn.execute_batch(CLIENT_SCHEMA_SQL).map_err(db_err)?;
        Ok(Self {
            conn: Mutex::new(conn),
            base_dir: base_dir.to_path_buf(),
            media_dir,
        })
    }

    pub(crate) fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        conn.execute_batch(CLIENT_SCHEMA_SQL).map_err(db_err)?;
        Ok(Self {
            conn: Mutex::new(conn),
            base_dir: PathBuf::new(),
            media_dir: PathBuf::new(),
        })
    }

    pub(crate) fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub(crate) fn load_owner_scope(&self) -> Option<(String, u64)> {
        let conn = self.conn.lock();
        let uid_str: Option<String> = conn
            .query_row(
                "SELECT value FROM cache_meta WHERE key = 'owner_user_id'",
                [],
                |r| r.get(0),
            )
            .ok();
        let uid = uid_str
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&id| id > 0)?;
        let srv: String = conn
            .query_row(
                "SELECT value FROM cache_meta WHERE key = 'owner_server_url'",
                [],
                |r| r.get(0),
            )
            .unwrap_or_default();
        Some((srv, uid))
    }

    pub(crate) fn save_owner_scope(&self, server_url: &str, user_id: u64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES ('owner_user_id', ?1)",
            params![user_id.to_string()],
        );
        let _ = conn.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES ('owner_server_url', ?1)",
            params![server_url],
        );
    }

    pub(crate) fn load_message_reactions(
        &self,
    ) -> Result<HashMap<(ChatId, MessageId), Vec<ReactionCount>>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT chat_id, msg_id, payload_json FROM message_reactions")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (cid, mid, json) = row.map_err(db_err)?;
            if let Ok(reactions) = serde_json::from_str::<Vec<ReactionCount>>(&json) {
                if !reactions.is_empty() {
                    out.insert((ChatId(cid), MessageId(mid)), reactions);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn upsert_message_reactions(
        &self,
        chat_id: ChatId,
        msg_id: MessageId,
        reactions: &[ReactionCount],
    ) {
        let conn = self.conn.lock();
        if reactions.is_empty() {
            let _ = conn.execute(
                "DELETE FROM message_reactions WHERE chat_id = ?1 AND msg_id = ?2",
                params![chat_id.0, msg_id.0],
            );
        } else if let Ok(json) = serde_json::to_string(reactions) {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO message_reactions (chat_id, msg_id, payload_json) VALUES (?1, ?2, ?3)",
                params![chat_id.0, msg_id.0, json],
            );
        }
    }

    pub(crate) fn clear_chat_reactions(&self, chat_id: ChatId) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM message_reactions WHERE chat_id = ?1",
            params![chat_id.0],
        );
    }

    pub(crate) fn clear_all(&self) {
        {
            let mut conn = self.conn.lock();
            if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                const TABLES: &[&str] = &[
                    "messages",
                    "message_reactions",
                    "chats",
                    "drafts",
                    "read_states",
                    "cache_meta",
                    "media_cas",
                    "outbox_messages",
                    "file_transfers",
                    "folders",
                    "chat_ttls",
                    "e2ee_identity",
                    "e2ee_signed_prekeys",
                    "e2ee_one_time_prekeys",
                    "e2ee_sessions",
                    "e2ee_sender_keys",
                    "e2ee_sender_key_history",
                    "e2ee_distributed_keys",
                    "user_creations_cache",
                    "user_creation_states_cache",
                    "public_catalog_cache",
                    "installed_automation_apps",
                    "automation_app_cache",
                    "cached_dialog_summaries",
                    "cached_rich_chats",
                    "cached_chat_histories",
                    "local_chat_messages",
                    "cached_contacts",
                    "side_chat_threads",
                    "side_chat_messages",
                    "pending_local_bot_archives",
                ];
                for table in TABLES {
                    let sql = format!("DELETE FROM {table}");
                    let _ = tx.execute(&sql, []);
                }
                let _ = tx.commit();
            }
        }
        let media_dir = self.base_dir.join("media");
        if let Ok(entries) = std::fs::read_dir(&media_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let _ = std::fs::remove_file(&path);
                } else if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }
    }

    /// Synchronously flushes the SQLite WAL journal into the main `client_cache.db` file
    /// before application exit or self-update relaunch so zero committed chat rows remain
    /// uncheckpointed on disk.
    pub(crate) fn checkpoint_wal(&self) {
        let conn = self.conn.lock();
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    pub(crate) fn max_outbox_nonce(&self) -> u64 {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT COALESCE(MAX(client_nonce), 0) FROM outbox_messages",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as u64
    }

    pub(crate) fn load_folders(&self) -> Result<Vec<ChatFolderDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM folders ORDER BY folder_id ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(folder) = serde_json::from_str::<ChatFolderDto>(&json) {
                out.push(folder);
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_folders(&self, folders: &[ChatFolderDto]) {
        let conn = self.conn.lock();
        let _ = conn.execute("DELETE FROM folders", []);
        for f in folders {
            if let Ok(json) = serde_json::to_string(f) {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO folders (folder_id, payload_json) VALUES (?1, ?2)",
                    params![f.id, json],
                );
            }
        }
    }

    pub(crate) fn upsert_folder(&self, folder: &ChatFolderDto) {
        if let Ok(json) = serde_json::to_string(folder) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO folders (folder_id, payload_json) VALUES (?1, ?2)",
                params![folder.id, json],
            );
        }
    }

    pub(crate) fn delete_folder(&self, folder_id: i64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM folders WHERE folder_id = ?1",
            params![folder_id],
        );
    }

    pub(crate) fn load_chat_ttls(&self) -> Result<HashMap<ChatId, u32>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT chat_id, ttl_seconds FROM chat_ttls")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (cid, ttl) = row.map_err(db_err)?;
            if ttl > 0 {
                out.insert(ChatId(cid), ttl as u32);
            }
        }
        Ok(out)
    }

    pub(crate) fn upsert_chat_ttl(&self, chat_id: ChatId, ttl_seconds: u32) {
        let conn = self.conn.lock();
        if ttl_seconds == 0 {
            let _ = conn.execute(
                "DELETE FROM chat_ttls WHERE chat_id = ?1",
                params![chat_id.0],
            );
        } else {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO chat_ttls (chat_id, ttl_seconds) VALUES (?1, ?2)",
                params![chat_id.0, ttl_seconds as i64],
            );
        }
    }

    pub(crate) fn load_messages(&self) -> Result<HashMap<ChatId, Vec<MessageItem>>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM messages ORDER BY date_ms ASC, msg_id ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out: HashMap<ChatId, Vec<MessageItem>> = HashMap::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(item) = serde_json::from_str::<MessageItem>(&json) {
                out.entry(item.chat_id).or_default().push(item);
            }
        }
        Ok(out)
    }

    pub(crate) fn load_chats(&self) -> Result<HashMap<ChatId, ChatDetailDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM chats")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(chat) = serde_json::from_str::<ChatDetailDto>(&json) {
                out.insert(ChatId(chat.chat_id), chat);
            }
        }
        Ok(out)
    }

    pub(crate) fn load_drafts(&self) -> Result<HashMap<ChatId, DraftDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM drafts")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(draft) = serde_json::from_str::<DraftDto>(&json) {
                out.insert(ChatId(draft.chat_id), draft);
            }
        }
        Ok(out)
    }

    pub(crate) fn load_read_states(
        &self,
    ) -> Result<(HashMap<ChatId, MessageId>, HashMap<ChatId, MessageId>)> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT chat_id, read_inbox_max, read_outbox_max FROM read_states")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(db_err)?;
        let (mut inbox, mut outbox) = (HashMap::new(), HashMap::new());
        for row in rows {
            let (cid, r_in, r_out) = row.map_err(db_err)?;
            if r_in > 0 {
                inbox.insert(ChatId(cid), MessageId(r_in));
            }
            if r_out > 0 {
                outbox.insert(ChatId(cid), MessageId(r_out));
            }
        }
        Ok((inbox, outbox))
    }

    pub(crate) fn load_media_index(&self) -> Result<HashMap<String, CachedMediaEntry>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT file_id, sha256, mime_type, size_bytes, local_path FROM media_cas")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CachedMediaEntry {
                    file_id: r.get(0)?,
                    sha256: r.get(1)?,
                    mime_type: r.get(2)?,
                    size_bytes: r.get::<_, i64>(3)?.max(0) as u64,
                    local_path: PathBuf::from(r.get::<_, String>(4)?),
                })
            })
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let entry = row.map_err(db_err)?;
            out.insert(entry.file_id.clone(), entry);
        }
        Ok(out)
    }

    pub(crate) fn upsert_message(&self, msg: &MessageItem) {
        if let Ok(json) = serde_json::to_string(msg) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO messages (chat_id, msg_id, date_ms, payload_json) VALUES (?1, ?2, ?3, ?4)",
                params![msg.chat_id.0, msg.id.0, msg.date.timestamp_millis(), json],
            );
        }
    }

    pub(crate) fn delete_message(&self, chat_id: ChatId, msg_id: MessageId) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM messages WHERE chat_id = ?1 AND msg_id = ?2",
            params![chat_id.0, msg_id.0],
        );
        let _ = conn.execute(
            "DELETE FROM message_reactions WHERE chat_id = ?1 AND msg_id = ?2",
            params![chat_id.0, msg_id.0],
        );
    }

    pub(crate) fn upsert_chat(&self, chat: &ChatDetailDto) {
        if let Ok(json) = serde_json::to_string(chat) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO chats (chat_id, payload_json) VALUES (?1, ?2)",
                params![chat.chat_id, json],
            );
        }
    }

    pub(crate) fn set_draft(&self, chat_id: ChatId, draft: Option<&DraftDto>) {
        let conn = self.conn.lock();
        if let Some(d) = draft {
            if let Ok(json) = serde_json::to_string(d) {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO drafts (chat_id, payload_json) VALUES (?1, ?2)",
                    params![chat_id.0, json],
                );
            }
        } else {
            let _ = conn.execute("DELETE FROM drafts WHERE chat_id = ?1", params![chat_id.0]);
        }
    }

    pub(crate) fn upsert_read_state(&self, chat_id: ChatId, inbox: i64, outbox: i64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO read_states (chat_id, read_inbox_max, read_outbox_max) VALUES (?1, ?2, ?3)",
            params![chat_id.0, inbox, outbox],
        );
    }

    pub(crate) fn write_media_cas(
        &self,
        file_id: &str,
        bytes: &[u8],
        mime_type: Option<&str>,
    ) -> Result<CachedMediaEntry> {
        let sha = sha256_hex(bytes);
        let final_path = self.media_dir.join(format!("{}.bin", sha));
        if !final_path.exists() {
            let tmp_path = self
                .media_dir
                .join(format!(".tmp-{}-{}", sha, std::process::id()));
            std::fs::write(&tmp_path, bytes)?;
            if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err.into());
            }
        }
        let entry = CachedMediaEntry {
            file_id: file_id.to_string(),
            sha256: sha.clone(),
            mime_type: mime_type.map(|m| m.to_string()),
            size_bytes: bytes.len() as u64,
            local_path: final_path.clone(),
        };
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO media_cas (file_id, sha256, mime_type, size_bytes, local_path) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                entry.file_id,
                entry.sha256,
                entry.mime_type,
                entry.size_bytes as i64,
                final_path.to_string_lossy().as_ref()
            ],
        ).map_err(db_err)?;
        Ok(entry)
    }

    pub(crate) fn load_installed_automation_apps(
        &self,
    ) -> Result<HashMap<String, InstalledAutomationApp>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
                "SELECT payload_json, last_run_at_ms FROM installed_automation_apps ORDER BY installed_at_ms DESC, app_id ASC",
            ).map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
            })
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (json, last_run_col) = row.map_err(db_err)?;
            if let Ok(mut entry) = serde_json::from_str::<InstalledAutomationApp>(&json) {
                if entry.last_run_at_ms.is_none() {
                    entry.last_run_at_ms = last_run_col;
                }
                out.insert(entry.app_id.clone(), entry);
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_installed_automation_apps(
        &self,
        apps: &[InstalledAutomationApp],
        now_ms: i64,
    ) {
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction() {
            let _ = tx.execute("DELETE FROM installed_automation_apps", []);
            for entry in apps {
                if let Ok(json) = serde_json::to_string(entry) {
                    let _ = tx.execute(
                        r#"
                        INSERT OR REPLACE INTO installed_automation_apps (
                            app_id, slug, name, installed_version, installed_at_ms,
                            last_run_at_ms, payload_json, updated_at_ms
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                        "#,
                        params![
                            entry.app_id,
                            entry.slug,
                            entry.name,
                            entry.installed_version,
                            entry.installed_at_ms,
                            entry.last_run_at_ms,
                            json,
                            now_ms,
                        ],
                    );
                }
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn upsert_installed_automation_app(
        &self,
        entry: &InstalledAutomationApp,
        now_ms: i64,
    ) {
        if let Ok(json) = serde_json::to_string(entry) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                r#"
                INSERT OR REPLACE INTO installed_automation_apps (
                    app_id, slug, name, installed_version, installed_at_ms,
                    last_run_at_ms, payload_json, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                "#,
                params![
                    entry.app_id,
                    entry.slug,
                    entry.name,
                    entry.installed_version,
                    entry.installed_at_ms,
                    entry.last_run_at_ms,
                    json,
                    now_ms,
                ],
            );
        }
    }

    pub(crate) fn delete_installed_automation_app(&self, app_id: &str) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM installed_automation_apps WHERE app_id = ?1",
            params![app_id],
        );
    }

    pub(crate) fn load_cached_automation_apps(
        &self,
    ) -> Result<HashMap<String, AutomationAppDetail>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM automation_app_cache")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(detail) = serde_json::from_str::<AutomationAppDetail>(&json) {
                out.insert(detail.app_id.clone(), detail);
            }
        }
        Ok(out)
    }

    pub(crate) fn upsert_cached_automation_app(
        &self,
        detail: &AutomationAppDetail,
        cached_at_ms: i64,
    ) {
        if let Ok(json) = serde_json::to_string(detail) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                r#"
                INSERT OR REPLACE INTO automation_app_cache (
                    app_id, slug, latest_version, payload_json, cached_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5)
                "#,
                params![
                    detail.app_id,
                    detail.slug,
                    detail.latest_version,
                    json,
                    cached_at_ms
                ],
            );
        }
    }

    pub(crate) fn load_meta_value(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT value FROM cache_meta WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .ok()
    }

    pub(crate) fn save_meta_value(&self, key: &str, value: Option<&str>) {
        let conn = self.conn.lock();
        match value {
            Some(v) => {
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO cache_meta (key, value) VALUES (?1, ?2)",
                    params![key, v],
                );
            }
            None => {
                let _ = conn.execute("DELETE FROM cache_meta WHERE key = ?1", params![key]);
            }
        }
    }

    pub(crate) fn load_cached_dialog_summaries(&self) -> Result<Vec<ChatSummary>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM cached_dialog_summaries ORDER BY sort_order ASC, chat_id ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(chat) = serde_json::from_str::<ChatSummary>(&json) {
                out.push(chat);
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_cached_dialog_summaries(&self, chats: &[ChatSummary]) {
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction() {
            let _ = tx.execute("DELETE FROM cached_dialog_summaries", []);
            for (idx, chat) in chats.iter().enumerate() {
                if let Ok(json) = serde_json::to_string(chat) {
                    let _ = tx.execute(
                        "INSERT OR REPLACE INTO cached_dialog_summaries (chat_id, sort_order, payload_json) VALUES (?1, ?2, ?3)",
                        params![chat.chat_id as i64, idx as i64, json],
                    );
                }
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn update_cached_dialog_summary_in_place(&self, chat: &ChatSummary) {
        if let Ok(json) = serde_json::to_string(chat) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "UPDATE cached_dialog_summaries SET payload_json = ?2 WHERE chat_id = ?1",
                params![chat.chat_id as i64, json],
            );
        }
    }

    pub(crate) fn move_cached_dialog_summary_to_front(&self, chat: &ChatSummary) {
        if let Ok(json) = serde_json::to_string(chat) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO cached_dialog_summaries (chat_id, sort_order, payload_json)
                 VALUES (?1, COALESCE((SELECT MIN(sort_order) - 1 FROM cached_dialog_summaries), 0), ?2)",
                params![chat.chat_id as i64, json],
            );
        }
    }

    pub(crate) fn delete_cached_dialog_summary(&self, chat_id: u64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM cached_dialog_summaries WHERE chat_id = ?1",
            params![chat_id as i64],
        );
    }

    pub(crate) fn load_cached_rich_chats(&self) -> Result<HashMap<u64, HermesRichChatDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT chat_id, payload_json FROM cached_rich_chats")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (cid, json) = row.map_err(db_err)?;
            if cid > 0 {
                if let Ok(rc) = serde_json::from_str::<HermesRichChatDto>(&json) {
                    out.insert(cid as u64, rc);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_cached_rich_chats(&self, chats: &[HermesRichChatDto]) {
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction() {
            let _ = tx.execute("DELETE FROM cached_rich_chats", []);
            for rc in chats {
                if rc.chat_id > 0 {
                    if let Ok(json) = serde_json::to_string(rc) {
                        let _ = tx.execute(
                            "INSERT OR REPLACE INTO cached_rich_chats (chat_id, payload_json) VALUES (?1, ?2)",
                            params![rc.chat_id, json],
                        );
                    }
                }
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn upsert_cached_rich_chat(&self, rc: &HermesRichChatDto) {
        if rc.chat_id <= 0 {
            return;
        }
        if let Ok(json) = serde_json::to_string(rc) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO cached_rich_chats (chat_id, payload_json) VALUES (?1, ?2)",
                params![rc.chat_id, json],
            );
        }
    }

    pub(crate) fn delete_cached_rich_chat(&self, chat_id: u64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM cached_rich_chats WHERE chat_id = ?1",
            params![chat_id as i64],
        );
    }

    pub(crate) fn load_cached_chat_histories(
        &self,
    ) -> Result<HashMap<u64, CachedChatHistorySnapshot>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT chat_id, payload_json FROM cached_chat_histories")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (cid, json) = row.map_err(db_err)?;
            if cid > 0 {
                if let Ok(snap) = serde_json::from_str::<CachedChatHistorySnapshot>(&json) {
                    out.insert(cid as u64, snap);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn upsert_cached_chat_history(
        &self,
        chat_id: u64,
        snap: &CachedChatHistorySnapshot,
    ) {
        if chat_id == 0 {
            return;
        }
        if let Ok(json) = serde_json::to_string(snap) {
            let conn = self.conn.lock();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO cached_chat_histories (chat_id, payload_json, updated_at_ms) VALUES (?1, ?2, ?3)",
                params![chat_id as i64, json, snap.updated_at_ms],
            );
        }
    }

    pub(crate) fn delete_cached_chat_history(&self, chat_id: u64) {
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM cached_chat_histories WHERE chat_id = ?1",
            params![chat_id as i64],
        );
    }

    pub(crate) fn load_local_chat_messages(
        &self,
    ) -> Result<HashMap<u64, Vec<PersistedLocalChatMessage>>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
                "SELECT chat_id, local_msg_id, anchor_remote_msg_id, created_at_ms, updated_at_ms, payload_json
                 FROM local_chat_messages
                 ORDER BY chat_id ASC, created_at_ms ASC, local_msg_id ASC",
            ).map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(db_err)?;
        let mut out: HashMap<u64, Vec<PersistedLocalChatMessage>> = HashMap::new();
        for row in rows {
            let (cid, local_id, anchor_id, created_at_ms, updated_at_ms, payload_json) =
                row.map_err(db_err)?;
            if cid > 0 && local_id != 0 && !payload_json.is_empty() {
                let chat_id = cid as u64;
                out.entry(chat_id)
                    .or_default()
                    .push(PersistedLocalChatMessage {
                        chat_id,
                        local_msg_id: local_id as u64,
                        anchor_remote_msg_id: anchor_id.max(0) as u64,
                        created_at_ms,
                        updated_at_ms,
                        payload_json,
                    });
            }
        }
        Ok(out)
    }

    pub(crate) fn upsert_local_chat_message(&self, entry: &PersistedLocalChatMessage) {
        if entry.chat_id == 0 || entry.local_msg_id == 0 || entry.payload_json.is_empty() {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO local_chat_messages
                (chat_id, local_msg_id, anchor_remote_msg_id, created_at_ms, updated_at_ms, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                entry.chat_id as i64,
                entry.local_msg_id as i64,
                entry.anchor_remote_msg_id as i64,
                entry.created_at_ms,
                entry.updated_at_ms,
                entry.payload_json,
            ],
        );
    }

    pub(crate) fn delete_local_chat_message(&self, chat_id: u64, local_msg_id: u64) {
        if chat_id == 0 || local_msg_id == 0 {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM local_chat_messages WHERE chat_id = ?1 AND local_msg_id = ?2",
            params![chat_id as i64, local_msg_id as i64],
        );
    }

    pub(crate) fn delete_local_chat_messages_by_ids(&self, chat_id: u64, local_msg_ids: &[u64]) {
        if chat_id == 0 || local_msg_ids.is_empty() {
            return;
        }
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            for &local_msg_id in local_msg_ids {
                if local_msg_id != 0 {
                    let _ = tx.execute(
                        "DELETE FROM local_chat_messages WHERE chat_id = ?1 AND local_msg_id = ?2",
                        params![chat_id as i64, local_msg_id as i64],
                    );
                }
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn clear_local_chat_messages(&self, chat_id: u64) {
        if chat_id == 0 {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM local_chat_messages WHERE chat_id = ?1",
            params![chat_id as i64],
        );
    }

    pub(crate) fn remap_local_message_anchor(
        &self,
        chat_id: u64,
        old_remote_id: u64,
        new_remote_id: u64,
    ) {
        if chat_id == 0
            || old_remote_id == 0
            || new_remote_id == 0
            || old_remote_id == new_remote_id
        {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "UPDATE local_chat_messages
             SET anchor_remote_msg_id = ?1
             WHERE chat_id = ?2 AND anchor_remote_msg_id = ?3",
            params![new_remote_id as i64, chat_id as i64, old_remote_id as i64],
        );
    }

    pub(crate) fn load_side_chat_threads(
        &self,
    ) -> Result<HashMap<u64, Vec<PersistedSideChatThread>>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT chat_id, thread_id, title, sort_order, is_active, created_at_ms, updated_at_ms
                 FROM side_chat_threads
                 ORDER BY chat_id ASC, sort_order ASC, created_at_ms ASC, thread_id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .map_err(db_err)?;
        let mut out: HashMap<u64, Vec<PersistedSideChatThread>> = HashMap::new();
        for row in rows {
            let (cid, thread_id, title, sort_order, is_active, created_at_ms, updated_at_ms) =
                row.map_err(db_err)?;
            if cid > 0 && !thread_id.trim().is_empty() {
                let chat_id = cid as u64;
                out.entry(chat_id)
                    .or_default()
                    .push(PersistedSideChatThread {
                        chat_id,
                        thread_id,
                        title,
                        sort_order,
                        is_active: is_active != 0,
                        created_at_ms,
                        updated_at_ms,
                    });
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_side_chat_threads(
        &self,
        chat_id: u64,
        threads: &[PersistedSideChatThread],
    ) {
        if chat_id == 0 {
            return;
        }
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            let _ = tx.execute(
                "DELETE FROM side_chat_threads WHERE chat_id = ?1",
                params![chat_id as i64],
            );
            for (idx, t) in threads.iter().enumerate() {
                if t.thread_id.trim().is_empty() {
                    continue;
                }
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO side_chat_threads
                        (chat_id, thread_id, title, sort_order, is_active, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        chat_id as i64,
                        t.thread_id,
                        t.title,
                        if t.sort_order != 0 {
                            t.sort_order
                        } else {
                            idx as i64
                        },
                        if t.is_active { 1i64 } else { 0i64 },
                        t.created_at_ms,
                        t.updated_at_ms,
                    ],
                );
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn set_active_side_chat_thread(&self, chat_id: u64, active_thread_id: Option<&str>) {
        if chat_id == 0 {
            return;
        }
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            let _ = tx.execute(
                "UPDATE side_chat_threads SET is_active = 0 WHERE chat_id = ?1",
                params![chat_id as i64],
            );
            if let Some(tid) = active_thread_id.map(str::trim).filter(|s| !s.is_empty()) {
                let _ = tx.execute(
                    "UPDATE side_chat_threads SET is_active = 1 WHERE chat_id = ?1 AND thread_id = ?2",
                    params![chat_id as i64, tid],
                );
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn load_side_chat_messages(
        &self,
    ) -> Result<HashMap<(u64, String), Vec<PersistedSideChatMessage>>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT chat_id, thread_id, msg_id, sort_seq, created_at_ms, updated_at_ms, payload_json
                 FROM side_chat_messages
                 ORDER BY chat_id ASC, thread_id ASC, sort_seq ASC, created_at_ms ASC, msg_id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(db_err)?;
        let mut out: HashMap<(u64, String), Vec<PersistedSideChatMessage>> = HashMap::new();
        for row in rows {
            let (cid, thread_id, msg_id, sort_seq, created_at_ms, updated_at_ms, payload_json) =
                row.map_err(db_err)?;
            if cid > 0 && !thread_id.trim().is_empty() && msg_id != 0 && !payload_json.is_empty() {
                let chat_id = cid as u64;
                out.entry((chat_id, thread_id.clone()))
                    .or_default()
                    .push(PersistedSideChatMessage {
                        chat_id,
                        thread_id,
                        msg_id: msg_id as u64,
                        sort_seq,
                        created_at_ms,
                        updated_at_ms,
                        payload_json,
                    });
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_side_chat_messages(
        &self,
        chat_id: u64,
        thread_id: &str,
        messages: &[PersistedSideChatMessage],
    ) {
        let tid = thread_id.trim();
        if chat_id == 0 || tid.is_empty() {
            return;
        }
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            let _ = tx.execute(
                "DELETE FROM side_chat_messages WHERE chat_id = ?1 AND thread_id = ?2",
                params![chat_id as i64, tid],
            );
            for (idx, m) in messages.iter().enumerate() {
                if m.msg_id == 0 || m.payload_json.is_empty() {
                    continue;
                }
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO side_chat_messages
                        (chat_id, thread_id, msg_id, sort_seq, created_at_ms, updated_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        chat_id as i64,
                        tid,
                        m.msg_id as i64,
                        if m.sort_seq != 0 { m.sort_seq } else { idx as i64 },
                        m.created_at_ms,
                        m.updated_at_ms,
                        m.payload_json,
                    ],
                );
            }
            let _ = tx.commit();
        }
    }

    pub(crate) fn delete_side_chat_thread(&self, chat_id: u64, thread_id: &str) {
        let tid = thread_id.trim();
        if chat_id == 0 || tid.is_empty() {
            return;
        }
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            let _ = tx.execute(
                "DELETE FROM side_chat_messages WHERE chat_id = ?1 AND thread_id = ?2",
                params![chat_id as i64, tid],
            );
            let _ = tx.execute(
                "DELETE FROM side_chat_threads WHERE chat_id = ?1 AND thread_id = ?2",
                params![chat_id as i64, tid],
            );
            let _ = tx.commit();
        }
    }

    pub(crate) fn clear_side_chats_for_chat(&self, chat_id: u64) {
        if chat_id == 0 {
            return;
        }
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
            let _ = tx.execute(
                "DELETE FROM side_chat_messages WHERE chat_id = ?1",
                params![chat_id as i64],
            );
            let _ = tx.execute(
                "DELETE FROM side_chat_threads WHERE chat_id = ?1",
                params![chat_id as i64],
            );
            let _ = tx.commit();
        }
    }

    pub(crate) fn load_pending_local_bot_archives(
        &self,
    ) -> Result<HashMap<u64, Vec<PersistedPendingBotArchive>>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT chat_id, client_nonce, bot_user_id, sender_name, text, anchor_remote_msg_id, created_at_ms
                 FROM pending_local_bot_archives
                 ORDER BY chat_id ASC, created_at_ms ASC, client_nonce ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .map_err(db_err)?;
        let mut out: HashMap<u64, Vec<PersistedPendingBotArchive>> = HashMap::new();
        for row in rows {
            let (cid, nonce, bot_uid, sender_name, text, anchor, created_at_ms) =
                row.map_err(db_err)?;
            if cid > 0 && nonce > 0 && !text.trim().is_empty() {
                let chat_id = cid as u64;
                out.entry(chat_id)
                    .or_default()
                    .push(PersistedPendingBotArchive {
                        chat_id,
                        client_nonce: nonce as u64,
                        bot_user_id: bot_uid,
                        sender_name,
                        text,
                        anchor_remote_msg_id: anchor.max(0) as u64,
                        created_at_ms,
                    });
            }
        }
        Ok(out)
    }

    pub(crate) fn upsert_pending_local_bot_archive(&self, entry: &PersistedPendingBotArchive) {
        if entry.chat_id == 0 || entry.client_nonce == 0 || entry.text.trim().is_empty() {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO pending_local_bot_archives
                (chat_id, client_nonce, bot_user_id, sender_name, text, anchor_remote_msg_id, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                entry.chat_id as i64,
                entry.client_nonce as i64,
                entry.bot_user_id,
                entry.sender_name,
                entry.text,
                entry.anchor_remote_msg_id as i64,
                entry.created_at_ms,
            ],
        );
    }

    pub(crate) fn delete_pending_local_bot_archive(&self, chat_id: u64, client_nonce: u64) {
        if chat_id == 0 || client_nonce == 0 {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM pending_local_bot_archives WHERE chat_id = ?1 AND client_nonce = ?2",
            params![chat_id as i64, client_nonce as i64],
        );
    }

    pub(crate) fn clear_pending_local_bot_archives(&self, chat_id: u64) {
        if chat_id == 0 {
            return;
        }
        let conn = self.conn.lock();
        let _ = conn.execute(
            "DELETE FROM pending_local_bot_archives WHERE chat_id = ?1",
            params![chat_id as i64],
        );
    }

    pub(crate) fn load_cached_contacts(&self) -> Result<Vec<ContactDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT payload_json FROM cached_contacts ORDER BY sort_order ASC, user_id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(contact) = serde_json::from_str::<ContactDto>(&json) {
                out.push(contact);
            }
        }
        Ok(out)
    }

    pub(crate) fn replace_cached_contacts(&self, contacts: &[ContactDto]) {
        let mut conn = self.conn.lock();
        if let Ok(tx) = conn.transaction() {
            let _ = tx.execute("DELETE FROM cached_contacts", []);
            for (idx, c) in contacts.iter().enumerate() {
                if let Ok(json) = serde_json::to_string(c) {
                    let _ = tx.execute(
                        "INSERT OR REPLACE INTO cached_contacts (user_id, sort_order, payload_json) VALUES (?1, ?2, ?3)",
                        params![c.user_id as i64, idx as i64, json],
                    );
                }
            }
            let _ = tx.commit();
        }
    }
}

fn json_cache_err(err: serde_json::Error) -> TelegramError {
    TelegramError::Database(format!("cache serialization error: {err}"))
}

pub(crate) fn sort_user_creations(items: &mut [UserCreationDto]) {
    items.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.creation_id.cmp(&b.creation_id))
    });
}

pub(crate) fn sort_user_creation_states(items: &mut [UserCreationStateDto]) {
    items.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.creation_id.cmp(&b.creation_id))
    });
}

pub(crate) fn sort_public_catalog_items(items: &mut [PublicCatalogItemDto]) {
    items.sort_by(|a, b| {
        let a_rank = a.featured_rank.unwrap_or(u32::MAX);
        let b_rank = b.featured_rank.unwrap_or(u32::MAX);
        a_rank
            .cmp(&b_rank)
            .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
            .then_with(|| a.creation_id.cmp(&b.creation_id))
    });
}

const UPSERT_USER_CREATION_SQL: &str = "
    INSERT INTO user_creations_cache (
        creation_id,
        cloud_revision,
        kind,
        review_status,
        payload_json,
        deleted_at_ms,
        updated_at_ms
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(creation_id) DO UPDATE SET
        cloud_revision = excluded.cloud_revision,
        kind = excluded.kind,
        review_status = excluded.review_status,
        payload_json = excluded.payload_json,
        deleted_at_ms = excluded.deleted_at_ms,
        updated_at_ms = excluded.updated_at_ms
    WHERE excluded.cloud_revision > user_creations_cache.cloud_revision
       OR (
            excluded.cloud_revision = user_creations_cache.cloud_revision
            AND (user_creations_cache.deleted_at_ms IS NULL OR excluded.deleted_at_ms IS NOT NULL)
          )
";

impl SqliteClientCache {
    pub(crate) fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT value FROM cache_meta WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(db_err)
    }

    pub(crate) fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES (?1, ?2)",
            params![key, value],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn delete_meta(&self, key: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM cache_meta WHERE key = ?1", params![key])
            .map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn load_creations_last_revision(&self) -> Result<i64> {
        let raw = self.get_meta(META_CREATIONS_LAST_REVISION)?;
        Ok(raw
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0)
            .max(0))
    }

    pub(crate) fn save_creations_last_revision(&self, revision: i64) -> Result<()> {
        let clamped = revision.max(0);
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let prev_rev: i64 = tx
            .query_row(
                "SELECT value FROM cache_meta WHERE key = ?1",
                params![META_CREATIONS_LAST_REVISION],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        let next_rev = prev_rev.max(clamped);
        tx.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES (?1, ?2)",
            params![META_CREATIONS_LAST_REVISION, next_rev.to_string()],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn creations_last_revision(&self) -> Result<i64> {
        self.load_creations_last_revision()
    }

    pub(crate) fn upsert_user_creations(&self, items: &[UserCreationDto]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        {
            let mut stmt = tx.prepare(UPSERT_USER_CREATION_SQL).map_err(db_err)?;
            for item in items {
                let json = serde_json::to_string(item).map_err(json_cache_err)?;
                stmt.execute(params![
                    item.creation_id,
                    item.cloud_revision,
                    item.kind.as_str(),
                    item.review_status.as_str(),
                    json,
                    item.deleted_at_ms,
                    item.updated_at_ms
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn apply_creations_sync_delta(
        &self,
        latest_revision: i64,
        items: &[UserCreationDto],
    ) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let mut max_item_rev: i64 = 0;
        {
            let mut stmt = tx.prepare(UPSERT_USER_CREATION_SQL).map_err(db_err)?;
            for item in items {
                max_item_rev = max_item_rev.max(item.cloud_revision.max(0));
                let json = serde_json::to_string(item).map_err(json_cache_err)?;
                stmt.execute(params![
                    item.creation_id,
                    item.cloud_revision,
                    item.kind.as_str(),
                    item.review_status.as_str(),
                    json,
                    item.deleted_at_ms,
                    item.updated_at_ms
                ])
                .map_err(db_err)?;
            }
        }
        let prev_rev: i64 = tx
            .query_row(
                "SELECT value FROM cache_meta WHERE key = ?1",
                params![META_CREATIONS_LAST_REVISION],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        let next_rev = prev_rev.max(latest_revision.max(0)).max(max_item_rev);
        tx.execute(
            "INSERT OR REPLACE INTO cache_meta (key, value) VALUES (?1, ?2)",
            params![META_CREATIONS_LAST_REVISION, next_rev.to_string()],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(next_rev)
    }

    pub(crate) fn load_all_user_creations(&self) -> Result<HashMap<String, UserCreationDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json FROM user_creations_cache")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(item) = serde_json::from_str::<UserCreationDto>(&json) {
                out.insert(item.creation_id.clone(), item);
            }
        }
        Ok(out)
    }

    pub(crate) fn load_user_creations(
        &self,
        kind: Option<CreationKind>,
        status: Option<CreationReviewStatus>,
    ) -> Result<Vec<UserCreationDto>> {
        let conn = self.conn.lock();
        let kind_str = kind.map(CreationKind::as_str);
        let status_str = status.map(CreationReviewStatus::as_str);
        let mut stmt = conn
            .prepare_cached(
                "SELECT payload_json
                 FROM user_creations_cache
                 WHERE deleted_at_ms IS NULL
                   AND (?1 IS NULL OR kind = ?1)
                   AND (?2 IS NULL OR review_status = ?2)
                 ORDER BY updated_at_ms DESC, creation_id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![kind_str, status_str], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(item) = serde_json::from_str::<UserCreationDto>(&json) {
                if item.deleted_at_ms.is_none() {
                    out.push(item);
                }
            }
        }
        sort_user_creations(&mut out);
        Ok(out)
    }

    pub(crate) fn get_user_creation(&self, creation_id: &str) -> Result<Option<UserCreationDto>> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn.query_row(
                "SELECT payload_json FROM user_creations_cache WHERE creation_id = ?1 AND deleted_at_ms IS NULL",
                params![creation_id],
                |r| r.get::<_, String>(0),
            ).optional().map_err(db_err)?;
        Ok(raw
            .and_then(|json| serde_json::from_str::<UserCreationDto>(&json).ok())
            .filter(|item| item.deleted_at_ms.is_none()))
    }

    pub(crate) fn upsert_user_creation_state(&self, state: &UserCreationStateDto) -> Result<()> {
        let json = serde_json::to_string(state).map_err(json_cache_err)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO user_creation_states_cache (creation_id, state_json, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(creation_id) DO UPDATE SET
                state_json = excluded.state_json,
                updated_at_ms = excluded.updated_at_ms
             WHERE excluded.updated_at_ms >= user_creation_states_cache.updated_at_ms",
            params![state.creation_id, json, state.updated_at_ms],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn upsert_user_creation_states(
        &self,
        states: &[UserCreationStateDto],
    ) -> Result<()> {
        if states.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        {
            let mut stmt = tx.prepare_cached(
                    "INSERT INTO user_creation_states_cache (creation_id, state_json, updated_at_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(creation_id) DO UPDATE SET
                        state_json = excluded.state_json,
                        updated_at_ms = excluded.updated_at_ms
                     WHERE excluded.updated_at_ms >= user_creation_states_cache.updated_at_ms",
                ).map_err(db_err)?;
            for state in states {
                let json = serde_json::to_string(state).map_err(json_cache_err)?;
                stmt.execute(params![state.creation_id, json, state.updated_at_ms])
                    .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn load_user_creation_states_map(
        &self,
    ) -> Result<HashMap<String, UserCreationStateDto>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT state_json FROM user_creation_states_cache")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(state) = serde_json::from_str::<UserCreationStateDto>(&json) {
                out.insert(state.creation_id.clone(), state);
            }
        }
        Ok(out)
    }

    pub(crate) fn load_user_creation_states(&self) -> Result<Vec<UserCreationStateDto>> {
        let mut items: Vec<UserCreationStateDto> = self
            .load_user_creation_states_map()?
            .into_values()
            .collect();
        sort_user_creation_states(&mut items);
        Ok(items)
    }

    pub(crate) fn get_user_creation_state(
        &self,
        creation_id: &str,
    ) -> Result<Option<UserCreationStateDto>> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT state_json FROM user_creation_states_cache WHERE creation_id = ?1",
                params![creation_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(raw.and_then(|json| serde_json::from_str::<UserCreationStateDto>(&json).ok()))
    }

    pub(crate) fn upsert_public_catalog_items(
        &self,
        items: &[PublicCatalogItemDto],
        cached_at_ms: i64,
    ) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        {
            let mut stmt = tx.prepare_cached(
                    "INSERT OR REPLACE INTO public_catalog_cache (creation_id, kind, payload_json, cached_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                ).map_err(db_err)?;
            for item in items {
                let json = serde_json::to_string(item).map_err(json_cache_err)?;
                stmt.execute(params![
                    item.creation_id,
                    item.kind.as_str(),
                    json,
                    cached_at_ms
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub(crate) fn remove_public_catalog_item(&self, creation_id: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let deleted = conn
            .execute(
                "DELETE FROM public_catalog_cache WHERE creation_id = ?1",
                params![creation_id],
            )
            .map_err(db_err)?;
        Ok(deleted > 0)
    }

    pub(crate) fn load_public_catalog_entries(
        &self,
    ) -> Result<HashMap<String, (PublicCatalogItemDto, i64)>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT payload_json, cached_at_ms FROM public_catalog_cache")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(db_err)?;
        let mut out = HashMap::new();
        for row in rows {
            let (json, cached_at_ms) = row.map_err(db_err)?;
            if let Ok(item) = serde_json::from_str::<PublicCatalogItemDto>(&json) {
                out.insert(item.creation_id.clone(), (item, cached_at_ms));
            }
        }
        Ok(out)
    }

    pub(crate) fn load_public_catalog_items(
        &self,
        kind: Option<CreationKind>,
    ) -> Result<Vec<PublicCatalogItemDto>> {
        let conn = self.conn.lock();
        let kind_str = kind.map(CreationKind::as_str);
        let mut stmt = conn
            .prepare_cached(
                "SELECT payload_json
                 FROM public_catalog_cache
                 WHERE (?1 IS NULL OR kind = ?1)
                 ORDER BY cached_at_ms DESC, creation_id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![kind_str], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(db_err)?;
            if let Ok(item) = serde_json::from_str::<PublicCatalogItemDto>(&json) {
                out.push(item);
            }
        }
        sort_public_catalog_items(&mut out);
        Ok(out)
    }
}
