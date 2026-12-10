//! SQLite WAL persistence layer for `bsky_feedgen`.

mod queries;

pub use queries::{FriendEngagement, ViewerInteractionSummary, ViewerProfileSnapshot};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use atproto_core::syntax::Did;

use crate::error::{FeedGenError, FeedGenResult};
use crate::math::{EMBEDDING_DIMS, decode_embedding_bytes, encode_embedding_bytes};

const MAX_WAL_READERS: usize = 4;

fn open_readonly_wal_connection(db_path: &Path) -> FeedGenResult<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -8000;
         PRAGMA temp_store = MEMORY;",
    )?;
    Ok(conn)
}

/// Materialized indexed post row used by Feed Generator ranking algorithms.
#[derive(Clone, Debug)]
pub struct IndexedPost {
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub text: String,
    pub tags: Vec<String>,
    pub langs: Vec<String>,
    pub has_media: bool,
    pub is_creation_ref: bool,
    pub reply_root_uri: Option<String>,
    pub reply_parent_uri: Option<String>,
    pub quote_uri: Option<String>,
    pub like_count: u64,
    pub repost_count: u64,
    pub reply_count: u64,
    pub quote_count: u64,
    pub created_at_ms: i64,
    pub indexed_at_ms: i64,
    pub embedding: [f32; EMBEDDING_DIMS],
}

/// Aggregated interaction stats for a `(viewer_did, item_uri)` pair.
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewerItemFeedback {
    pub net_delta: f64,
    pub seen_count: u64,
    pub negative_count: i64,
}

/// Thread-safe SQLite WAL store backing [`crate::FeedGenService`] with exclusive writer and lazy WAL readers.
#[derive(Clone)]
pub struct FeedGenStore {
    conn: Arc<Mutex<Connection>>,
    readers: Option<Arc<Mutex<Vec<Connection>>>>,
    db_path: Option<Arc<PathBuf>>,
}

impl FeedGenStore {
    /// Opens (or creates) a WAL-enabled SQLite database at `path` and initializes all tables.
    pub fn open(path: &Path) -> FeedGenResult<Self> {
        let is_memory = path.as_os_str() == ":memory:"
            || path.to_string_lossy().starts_with("file::memory:");
        if !is_memory
            && let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| FeedGenError::Internal(format!("create db dir failed: {e}")))?;
        }
        let conn = if is_memory {
            Connection::open_in_memory()?
        } else {
            Connection::open(path)?
        };
        Self::from_connection(conn, (!is_memory).then(|| path.to_path_buf()))
    }

    /// Opens an in-memory SQLite database initialized with all Feed Generator tables.
    pub fn open_in_memory() -> FeedGenResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn, None)
    }

    fn from_connection(conn: Connection, db_path: Option<PathBuf>) -> FeedGenResult<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA cache_size = -8000;
             PRAGMA temp_store = MEMORY;

             CREATE TABLE IF NOT EXISTS indexed_posts (
                 uri TEXT PRIMARY KEY,
                 cid TEXT NOT NULL,
                 author_did TEXT NOT NULL,
                 text TEXT NOT NULL,
                 tags_json TEXT NOT NULL DEFAULT '[]',
                 langs_json TEXT NOT NULL DEFAULT '[]',
                 has_media INTEGER NOT NULL DEFAULT 0,
                 is_creation_ref INTEGER NOT NULL DEFAULT 0,
                 reply_root_uri TEXT,
                 reply_parent_uri TEXT,
                 quote_uri TEXT,
                 like_count INTEGER NOT NULL DEFAULT 0,
                 repost_count INTEGER NOT NULL DEFAULT 0,
                 reply_count INTEGER NOT NULL DEFAULT 0,
                 quote_count INTEGER NOT NULL DEFAULT 0,
                 created_at_ms INTEGER NOT NULL,
                 indexed_at_ms INTEGER NOT NULL,
                 embedding BLOB NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_posts_indexed_cid ON indexed_posts(indexed_at_ms DESC, cid DESC);
             CREATE INDEX IF NOT EXISTS idx_posts_author_indexed ON indexed_posts(author_did, indexed_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_posts_quote ON indexed_posts(quote_uri);
             CREATE INDEX IF NOT EXISTS idx_posts_reply_parent ON indexed_posts(reply_parent_uri);
             CREATE INDEX IF NOT EXISTS idx_posts_reply_root ON indexed_posts(reply_root_uri);
             CREATE INDEX IF NOT EXISTS idx_posts_creation_indexed ON indexed_posts(is_creation_ref, indexed_at_ms DESC);

             CREATE TABLE IF NOT EXISTS post_likes (
                 like_uri TEXT PRIMARY KEY,
                 actor_did TEXT NOT NULL,
                 subject_uri TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_post_likes_actor ON post_likes(actor_did, created_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_post_likes_subject ON post_likes(subject_uri);

             CREATE TABLE IF NOT EXISTS post_reposts (
                 repost_uri TEXT PRIMARY KEY,
                 actor_did TEXT NOT NULL,
                 subject_uri TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_post_reposts_actor ON post_reposts(actor_did, created_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_post_reposts_subject ON post_reposts(subject_uri);

             CREATE TABLE IF NOT EXISTS actor_follows (
                 follow_uri TEXT PRIMARY KEY,
                 follower_did TEXT NOT NULL,
                 subject_did TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_follows_follower ON actor_follows(follower_did, subject_did);
             CREATE INDEX IF NOT EXISTS idx_follows_subject ON actor_follows(subject_did);

             CREATE TABLE IF NOT EXISTS bot_actors (
                 did TEXT PRIMARY KEY,
                 has_bot_label INTEGER NOT NULL DEFAULT 0,
                 has_declaration INTEGER NOT NULL DEFAULT 0,
                 bot_model TEXT,
                 updated_at_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS creation_items (
                 uri TEXT PRIMARY KEY,
                 author_did TEXT NOT NULL,
                 bot_did TEXT,
                 kind TEXT NOT NULL,
                 title TEXT NOT NULL,
                 tags_json TEXT NOT NULL DEFAULT '[]',
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_creation_items_author ON creation_items(author_did, created_at_ms DESC);
             CREATE INDEX IF NOT EXISTS idx_creation_items_bot ON creation_items(bot_did);

             CREATE TABLE IF NOT EXISTS custom_feeds (
                 uri TEXT PRIMARY KEY,
                 publisher_did TEXT NOT NULL,
                 rkey TEXT NOT NULL,
                 display_name TEXT NOT NULL,
                 description TEXT,
                 tags_json TEXT NOT NULL DEFAULT '[]',
                 authors_json TEXT NOT NULL DEFAULT '[]',
                 keywords_json TEXT NOT NULL DEFAULT '[]',
                 bot_filter TEXT NOT NULL DEFAULT 'all',
                 ranking_mode TEXT NOT NULL DEFAULT 'engagement_gravity',
                 accepts_interactions INTEGER NOT NULL DEFAULT 1,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_custom_feeds_pub_rkey ON custom_feeds(publisher_did, rkey);

             CREATE TABLE IF NOT EXISTS viewer_interactions (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 viewer_did TEXT NOT NULL,
                 item_uri TEXT NOT NULL,
                 event TEXT NOT NULL,
                 feed_context TEXT,
                 req_id TEXT,
                 delta REAL NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_interactions_viewer_item ON viewer_interactions(viewer_did, item_uri);
             CREATE INDEX IF NOT EXISTS idx_interactions_created ON viewer_interactions(created_at_ms);

             CREATE TABLE IF NOT EXISTS viewer_interest_vectors (
                 viewer_did TEXT PRIMARY KEY,
                 vector BLOB NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );",
        )?;
        let (readers, stored_path) = match db_path {
            Some(path) => (
                Some(Arc::new(Mutex::new(Vec::with_capacity(MAX_WAL_READERS)))),
                Some(Arc::new(path)),
            ),
            None => (None, None),
        };
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            readers,
            db_path: stored_path,
        })
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn with_reader<T>(
        &self,
        f: impl FnOnce(&Connection) -> FeedGenResult<T>,
    ) -> FeedGenResult<T> {
        let (Some(pool), Some(db_path)) = (&self.readers, &self.db_path) else {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            return f(&conn);
        };
        let reader = pool.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let conn = match reader {
            Some(c) => c,
            None => open_readonly_wal_connection(db_path)?,
        };
        let res = f(&conn);
        {
            let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < MAX_WAL_READERS {
                guard.push(conn);
            }
        }
        res
    }

    /// Upserts an indexed post and updates reply/quote materialized counters on parent/quoted posts.
    pub fn upsert_post(&self, post: &IndexedPost) -> FeedGenResult<()> {
        let tags_json = serde_json::to_string(&post.tags)?;
        let langs_json = serde_json::to_string(&post.langs)?;
        let emb_bytes = encode_embedding_bytes(&post.embedding);

        let mut conn = self.conn();
        let tx = conn.transaction()?;

        let existed: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM indexed_posts WHERE uri = ?1",
                params![post.uri],
                |r| r.get(0),
            )
            .optional()?;

        tx.execute(
            "INSERT INTO indexed_posts (
                uri, cid, author_did, text, tags_json, langs_json, has_media, is_creation_ref,
                reply_root_uri, reply_parent_uri, quote_uri, like_count, repost_count, reply_count,
                quote_count, created_at_ms, indexed_at_ms, embedding
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(uri) DO UPDATE SET
                cid = excluded.cid,
                text = excluded.text,
                tags_json = excluded.tags_json,
                langs_json = excluded.langs_json,
                has_media = excluded.has_media,
                is_creation_ref = excluded.is_creation_ref,
                reply_root_uri = excluded.reply_root_uri,
                reply_parent_uri = excluded.reply_parent_uri,
                quote_uri = excluded.quote_uri,
                indexed_at_ms = excluded.indexed_at_ms,
                embedding = excluded.embedding",
            params![
                post.uri,
                post.cid,
                post.author_did,
                post.text,
                tags_json,
                langs_json,
                i64::from(post.has_media),
                i64::from(post.is_creation_ref),
                post.reply_root_uri.as_deref(),
                post.reply_parent_uri.as_deref(),
                post.quote_uri.as_deref(),
                post.like_count as i64,
                post.repost_count as i64,
                post.reply_count as i64,
                post.quote_count as i64,
                post.created_at_ms,
                post.indexed_at_ms,
                emb_bytes.as_slice(),
            ],
        )?;

        if existed.is_none() {
            if let Some(parent) = &post.reply_parent_uri {
                tx.execute(
                    "UPDATE indexed_posts SET reply_count = reply_count + 1 WHERE uri = ?1",
                    params![parent],
                )?;
            }
            if let Some(quote) = &post.quote_uri {
                tx.execute(
                    "UPDATE indexed_posts SET quote_count = quote_count + 1 WHERE uri = ?1",
                    params![quote],
                )?;
            }
            // Reconcile any likes/reposts that arrived prior to the post record.
            tx.execute(
                "UPDATE indexed_posts
                 SET like_count = (SELECT COUNT(*) FROM post_likes WHERE subject_uri = ?1),
                     repost_count = (SELECT COUNT(*) FROM post_reposts WHERE subject_uri = ?1)
                 WHERE uri = ?1",
                params![post.uri],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// Deletes an indexed post and decrements parent/quoted counters without underflow.
    pub fn delete_post(&self, uri: &str) -> FeedGenResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT reply_parent_uri, quote_uri FROM indexed_posts WHERE uri = ?1",
                params![uri],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((parent, quote)) = row {
            tx.execute("DELETE FROM indexed_posts WHERE uri = ?1", params![uri])?;
            if let Some(p) = parent {
                tx.execute(
                    "UPDATE indexed_posts SET reply_count = MAX(0, reply_count - 1) WHERE uri = ?1",
                    params![p],
                )?;
            }
            if let Some(q) = quote {
                tx.execute(
                    "UPDATE indexed_posts SET quote_count = MAX(0, quote_count - 1) WHERE uri = ?1",
                    params![q],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Records a like (`app.bsky.feed.like`) and increments materialized `like_count`.
    pub fn upsert_like(
        &self,
        like_uri: &str,
        actor_did: &str,
        subject_uri: &str,
        created_at_ms: i64,
    ) -> FeedGenResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO post_likes (like_uri, actor_did, subject_uri, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![like_uri, actor_did, subject_uri, created_at_ms],
        )?;
        if inserted > 0 {
            tx.execute(
                "UPDATE indexed_posts SET like_count = like_count + 1 WHERE uri = ?1",
                params![subject_uri],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes a like and decrements `like_count` cleanly to 0 without underflow.
    pub fn delete_like(&self, like_uri: &str) -> FeedGenResult<()> {
        let _ = self.delete_like_returning_subject(like_uri)?;
        Ok(())
    }

    /// Deletes a like, decrements `like_count`, and returns the affected subject post URI if found.
    pub fn delete_like_returning_subject(&self, like_uri: &str) -> FeedGenResult<Option<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let subject: Option<String> = tx
            .query_row(
                "SELECT subject_uri FROM post_likes WHERE like_uri = ?1",
                params![like_uri],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ref subj) = subject {
            tx.execute("DELETE FROM post_likes WHERE like_uri = ?1", params![like_uri])?;
            tx.execute(
                "UPDATE indexed_posts SET like_count = MAX(0, like_count - 1) WHERE uri = ?1",
                params![subj],
            )?;
        }
        tx.commit()?;
        Ok(subject)
    }

    /// Records a repost (`app.bsky.feed.repost`) and increments materialized `repost_count`.
    pub fn upsert_repost(
        &self,
        repost_uri: &str,
        actor_did: &str,
        subject_uri: &str,
        created_at_ms: i64,
    ) -> FeedGenResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO post_reposts (repost_uri, actor_did, subject_uri, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![repost_uri, actor_did, subject_uri, created_at_ms],
        )?;
        if inserted > 0 {
            tx.execute(
                "UPDATE indexed_posts SET repost_count = repost_count + 1 WHERE uri = ?1",
                params![subject_uri],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes a repost and decrements `repost_count` cleanly without underflow.
    pub fn delete_repost(&self, repost_uri: &str) -> FeedGenResult<()> {
        let _ = self.delete_repost_returning_subject(repost_uri)?;
        Ok(())
    }

    /// Deletes a repost, decrements `repost_count`, and returns the affected subject post URI if found.
    pub fn delete_repost_returning_subject(
        &self,
        repost_uri: &str,
    ) -> FeedGenResult<Option<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let subject: Option<String> = tx
            .query_row(
                "SELECT subject_uri FROM post_reposts WHERE repost_uri = ?1",
                params![repost_uri],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ref subj) = subject {
            tx.execute(
                "DELETE FROM post_reposts WHERE repost_uri = ?1",
                params![repost_uri],
            )?;
            tx.execute(
                "UPDATE indexed_posts SET repost_count = MAX(0, repost_count - 1) WHERE uri = ?1",
                params![subj],
            )?;
        }
        tx.commit()?;
        Ok(subject)
    }

    /// Records a follow edge (`app.bsky.graph.follow`).
    pub fn upsert_follow(
        &self,
        follow_uri: &str,
        follower_did: &str,
        subject_did: &str,
        created_at_ms: i64,
    ) -> FeedGenResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO actor_follows (follow_uri, follower_did, subject_did, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![follow_uri, follower_did, subject_did, created_at_ms],
        )?;
        Ok(())
    }

    /// Deletes a follow edge by AT-URI.
    pub fn delete_follow(&self, follow_uri: &str) -> FeedGenResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM actor_follows WHERE follow_uri = ?1",
            params![follow_uri],
        )?;
        Ok(())
    }

    /// Marks or updates an actor's bot status (`"bot"` label and/or `app.fabushi.bot.declaration`).
    pub fn upsert_bot_actor(
        &self,
        did: &Did,
        has_bot_label: Option<bool>,
        has_declaration: Option<bool>,
        bot_model: Option<&str>,
        updated_at_ms: i64,
    ) -> FeedGenResult<()> {
        let conn = self.conn();
        let existing: Option<(i64, i64, Option<String>)> = conn
            .query_row(
                "SELECT has_bot_label, has_declaration, bot_model FROM bot_actors WHERE did = ?1",
                params![did.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (prev_lbl, prev_decl, prev_model) = existing.unwrap_or((0, 0, None));
        let lbl = has_bot_label.map(i64::from).unwrap_or(prev_lbl);
        let decl = has_declaration.map(i64::from).unwrap_or(prev_decl);
        let model = bot_model.map(ToOwned::to_owned).or(prev_model);
        conn.execute(
            "INSERT OR REPLACE INTO bot_actors (did, has_bot_label, has_declaration, bot_model, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![did.as_str(), lbl, decl, model.as_deref(), updated_at_ms],
        )?;
        Ok(())
    }

    /// Upserts an AI-bot or user creation item (`app.fabushi.creation.item`).
    pub fn upsert_creation_item(
        &self,
        uri: &str,
        author_did: &str,
        bot_did: Option<&str>,
        kind: &str,
        title: &str,
        tags: &[String],
        created_at_ms: i64,
    ) -> FeedGenResult<()> {
        let tags_json = serde_json::to_string(tags)?;
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO creation_items (uri, author_did, bot_did, kind, title, tags_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![uri, author_did, bot_did, kind, title, tags_json, created_at_ms],
        )?;
        Ok(())
    }

    /// Deletes a creation item by AT-URI.
    pub fn delete_creation_item(&self, uri: &str) -> FeedGenResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM creation_items WHERE uri = ?1", params![uri])?;
        Ok(())
    }

    /// Reads an indexed post's 64-dim embedding vector by AT-URI.
    pub fn get_post_embedding(&self, uri: &str) -> FeedGenResult<Option<[f32; EMBEDDING_DIMS]>> {
        self.with_reader(|conn| {
            let raw: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT embedding FROM indexed_posts WHERE uri = ?1",
                    params![uri],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(raw.map(|b| decode_embedding_bytes(&b)))
        })
    }
}

pub(crate) fn decode_post_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FeedGenResult<IndexedPost>> {
    let uri: String = row.get(0)?;
    let cid: String = row.get(1)?;
    let author_did: String = row.get(2)?;
    let text: String = row.get(3)?;
    let tags_json: String = row.get(4)?;
    let langs_json: String = row.get(5)?;
    let has_media: i64 = row.get(6)?;
    let is_creation_ref: i64 = row.get(7)?;
    let reply_root_uri: Option<String> = row.get(8)?;
    let reply_parent_uri: Option<String> = row.get(9)?;
    let quote_uri: Option<String> = row.get(10)?;
    let like_count: i64 = row.get(11)?;
    let repost_count: i64 = row.get(12)?;
    let reply_count: i64 = row.get(13)?;
    let quote_count: i64 = row.get(14)?;
    let created_at_ms: i64 = row.get(15)?;
    let indexed_at_ms: i64 = row.get(16)?;
    let emb_bytes: Vec<u8> = row.get(17)?;

    let parsed = (|| -> FeedGenResult<IndexedPost> {
        Ok(IndexedPost {
            uri,
            cid,
            author_did,
            text,
            tags: serde_json::from_str(&tags_json)?,
            langs: serde_json::from_str(&langs_json)?,
            has_media: has_media != 0,
            is_creation_ref: is_creation_ref != 0,
            reply_root_uri,
            reply_parent_uri,
            quote_uri,
            like_count: like_count.max(0) as u64,
            repost_count: repost_count.max(0) as u64,
            reply_count: reply_count.max(0) as u64,
            quote_count: quote_count.max(0) as u64,
            created_at_ms,
            indexed_at_ms,
            embedding: decode_embedding_bytes(&emb_bytes),
        })
    })();
    Ok(parsed)
}
