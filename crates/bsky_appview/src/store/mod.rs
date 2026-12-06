//! Embedded SQLite WAL 21-collection indexer store for `bsky_appview` (`BSKY-F11`).

pub mod indexer;
pub mod private_state;
pub mod queries;

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, params};

use atproto_core::syntax::{AtIdentifier, Datetime, Did, Handle, Tid};

use crate::error::{AppViewError, AppViewResult};

/// All 21 ATProto & Fabushi collections indexed natively by `bsky_appview` collection plugins.
pub const INDEXED_COLLECTIONS: [&str; 21] = [
    "app.bsky.feed.post",
    "app.bsky.feed.repost",
    "app.bsky.feed.like",
    "app.bsky.feed.generator",
    "app.bsky.feed.threadgate",
    "app.bsky.feed.postgate",
    "app.bsky.actor.profile",
    "app.bsky.actor.status",
    "app.bsky.graph.follow",
    "app.bsky.graph.block",
    "app.bsky.graph.list",
    "app.bsky.graph.listitem",
    "app.bsky.graph.listblock",
    "app.bsky.graph.starterpack",
    "app.bsky.graph.verification",
    "app.bsky.labeler.service",
    "app.bsky.notification.declaration",
    "chat.bsky.actor.declaration",
    "app.fabushi.bot.declaration",
    "app.fabushi.creation.item",
    "app.bsky.actor.link",
];

/// Materialized actor row stored in SQLite.
#[derive(Clone, Debug)]
pub struct ActorRow {
    pub did: String,
    pub handle: String,
    pub active: bool,
    pub status: Option<String>,
    pub latest_rev: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub pronouns: Option<String>,
    pub website: Option<String>,
    pub avatar_cid: Option<String>,
    pub banner_cid: Option<String>,
    pub pinned_post_uri: Option<String>,
    pub pinned_post_cid: Option<String>,
    pub joined_via_starter_pack_uri: Option<String>,
    pub joined_via_starter_pack_cid: Option<String>,
    pub self_labels_json: Option<String>,
    pub profile_created_at: Option<String>,
    pub profile_indexed_at: Option<String>,
    pub followers_count: i64,
    pub follows_count: i64,
    pub posts_count: i64,
    pub lists_count: i64,
    pub feedgens_count: i64,
    pub starter_packs_count: i64,
    pub is_labeler: bool,
    pub chat_allow_incoming: Option<String>,
    pub notif_allow_subscriptions: Option<String>,
    pub is_bot: bool,
    pub indexed_at: String,
}

/// Materialized post row stored in SQLite.
#[derive(Clone, Debug)]
pub struct PostRow {
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub rkey: String,
    pub text: String,
    pub record_json: String,
    pub reply_root_uri: Option<String>,
    pub reply_root_cid: Option<String>,
    pub reply_parent_uri: Option<String>,
    pub reply_parent_cid: Option<String>,
    pub quote_uri: Option<String>,
    pub quote_cid: Option<String>,
    pub has_media: bool,
    pub has_video: bool,
    pub langs_json: Option<String>,
    pub tags_json: Option<String>,
    pub mentions_json: Option<String>,
    pub self_labels_json: Option<String>,
    pub created_at: String,
    pub created_at_ms: i64,
    pub indexed_at: String,
    pub indexed_at_ms: i64,
    pub reply_count: i64,
    pub repost_count: i64,
    pub like_count: i64,
    pub quote_count: i64,
    pub bookmark_count: i64,
}

/// Materialized feed generator row.
#[derive(Clone, Debug)]
pub struct FeedGenRow {
    pub uri: String,
    pub cid: String,
    pub creator_did: String,
    pub rkey: String,
    pub service_did: String,
    pub display_name: String,
    pub description: Option<String>,
    pub description_facets_json: Option<String>,
    pub avatar_cid: Option<String>,
    pub accepts_interactions: bool,
    pub content_mode: Option<String>,
    pub self_labels_json: Option<String>,
    pub record_json: String,
    pub like_count: i64,
    pub created_at: String,
    pub indexed_at: String,
    pub indexed_at_ms: i64,
}

/// Materialized threadgate row (`rkey`-bound to `post_uri`).
#[derive(Clone, Debug)]
pub struct ThreadgateRow {
    pub post_uri: String,
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub rkey: String,
    pub record_json: String,
    pub created_at: String,
    pub indexed_at: String,
}

/// Materialized postgate row (`rkey`-bound to `post_uri`).
#[derive(Clone, Debug)]
pub struct PostgateRow {
    pub post_uri: String,
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub rkey: String,
    pub record_json: String,
    pub created_at: String,
    pub indexed_at: String,
}

/// Materialized graph list row.
#[derive(Clone, Debug)]
pub struct ListRow {
    pub uri: String,
    pub cid: String,
    pub creator_did: String,
    pub rkey: String,
    pub purpose: String,
    pub name: String,
    pub description: Option<String>,
    pub description_facets_json: Option<String>,
    pub avatar_cid: Option<String>,
    pub self_labels_json: Option<String>,
    pub record_json: String,
    pub list_item_count: i64,
    pub created_at: String,
    pub indexed_at: String,
    pub indexed_at_ms: i64,
}

/// Materialized list item membership row.
#[derive(Clone, Debug)]
pub struct ListItemRow {
    pub uri: String,
    pub list_uri: String,
    pub subject_did: String,
    pub indexed_at_ms: i64,
}

/// Materialized starter pack row.
#[derive(Clone, Debug)]
pub struct StarterPackRow {
    pub uri: String,
    pub cid: String,
    pub creator_did: String,
    pub rkey: String,
    pub name: String,
    pub description: Option<String>,
    pub list_uri: String,
    pub feeds_json: Option<String>,
    pub record_json: String,
    pub joined_all_time_count: i64,
    pub created_at: String,
    pub indexed_at: String,
    pub indexed_at_ms: i64,
}

/// Materialized labeler service row.
#[derive(Clone, Debug)]
pub struct LabelerServiceRow {
    pub did: String,
    pub uri: String,
    pub cid: String,
    pub policies_json: String,
    pub self_labels_json: Option<String>,
    pub reason_types_json: Option<String>,
    pub subject_types_json: Option<String>,
    pub subject_collections_json: Option<String>,
    pub record_json: String,
    pub like_count: i64,
    pub created_at: String,
    pub indexed_at: String,
}

/// Materialized actor status row (`app.bsky.actor.status`).
#[derive(Clone, Debug)]
pub struct ActorStatusRow {
    pub did: String,
    pub status: String,
    pub record_json: String,
    pub duration_minutes: Option<u32>,
    pub created_at: String,
    pub indexed_at: String,
}

/// Materialized verification row (`app.bsky.graph.verification`).
#[derive(Clone, Debug)]
pub struct VerificationRow {
    pub uri: String,
    pub issuer_did: String,
    pub subject_did: String,
    pub handle: String,
    pub display_name: String,
    pub created_at: String,
}

/// Materialized `app.fabushi.bot.declaration` row.
#[derive(Clone, Debug)]
pub struct BotDeclarationRow {
    pub did: String,
    pub uri: String,
    pub cid: String,
    pub record_json: String,
    pub created_at: String,
    pub indexed_at: String,
}

/// Materialized notification row.
#[derive(Clone, Debug)]
pub struct NotificationRow {
    pub id: i64,
    pub recipient_did: String,
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub reason: String,
    pub reason_subject: Option<String>,
    pub record_json: String,
    pub indexed_at: String,
    pub indexed_at_ms: i64,
}

/// Private per-viewer actor mute entry.
#[derive(Clone, Debug)]
pub struct MuteActorRow {
    pub viewer_did: String,
    pub target_did: String,
    pub only_reposts: bool,
    pub only_quoteposts: bool,
    pub created_at: String,
}

/// Private per-viewer bookmark entry.
#[derive(Clone, Debug)]
pub struct BookmarkRow {
    pub viewer_did: String,
    pub post_uri: String,
    pub post_cid: String,
    pub created_at: String,
    pub created_at_ms: i64,
}

/// Private per-viewer draft entry.
#[derive(Clone, Debug)]
pub struct DraftRow {
    pub id: String,
    pub viewer_did: String,
    pub draft_json: String,
    pub created_at: String,
    pub updated_at: String,
    pub updated_at_ms: i64,
}

/// Video upload job entry.
#[derive(Clone, Debug)]
pub struct VideoJobRow {
    pub job_id: String,
    pub viewer_did: String,
    pub state: String,
    pub progress: u32,
    pub blob_json: Option<String>,
    pub error: Option<String>,
    pub message: Option<String>,
    pub size_bytes: i64,
    pub created_at: String,
    pub created_at_ms: i64,
}

/// Timeline / author-feed candidate row combining original posts and reposts.
#[derive(Clone, Debug)]
pub struct FeedItemCandidate {
    pub post_uri: String,
    pub sort_ts_ms: i64,
    pub sort_key: String,
    pub repost_uri: Option<String>,
    pub repost_cid: Option<String>,
    pub repost_by_did: Option<String>,
    pub repost_indexed_at: Option<String>,
    pub is_pin: bool,
}

/// Thread-safe SQLite WAL AppView store.
#[derive(Clone)]
pub struct AppViewStore {
    conn: Arc<Mutex<Connection>>,
}

impl AppViewStore {
    /// Opens or initializes the SQLite WAL database at `db_path`.
    pub fn open(db_path: &Path) -> AppViewResult<Self> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub(crate) fn with_conn<F, T>(&self, f: F) -> AppViewResult<T>
    where
        F: FnOnce(&mut Connection) -> AppViewResult<T>,
    {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Ensures an actor stub row exists in `actors`, updating handle/rev if provided.
    pub fn ensure_actor(
        &self,
        did: &Did,
        handle: Option<&Handle>,
        rev: Option<&Tid>,
    ) -> AppViewResult<()> {
        let now = Datetime::now().to_string();
        let default_handle = handle
            .map(|h| h.normalized_str())
            .unwrap_or_else(|| "handle.invalid".to_owned());
        self.with_conn(|conn| {
            ensure_actor_tx(conn, did.as_str(), handle.map(|h| h.normalized_str()).as_deref(), rev.map(|r| r.as_str()), &default_handle, &now)
        })
    }

    /// Updates handle/identity metadata from a Jetstream `identity` event.
    pub fn update_actor_identity(
        &self,
        did: &Did,
        handle: Option<&Handle>,
        time: &Datetime,
    ) -> AppViewResult<()> {
        let h = handle
            .map(|h| h.normalized_str())
            .unwrap_or_else(|| "handle.invalid".to_owned());
        self.with_conn(|conn| {
            ensure_actor_tx(conn, did.as_str(), Some(&h), None, &h, time.as_str())?;
            conn.execute(
                "UPDATE actors SET handle = ?1, indexed_at = ?2 WHERE did = ?3",
                params![h, time.as_str(), did.as_str()],
            )?;
            Ok(())
        })
    }

    /// Updates active/status metadata from a Jetstream `account` event.
    pub fn update_actor_account(
        &self,
        did: &Did,
        active: bool,
        status: Option<&str>,
        time: &Datetime,
    ) -> AppViewResult<()> {
        self.with_conn(|conn| {
            ensure_actor_tx(conn, did.as_str(), None, None, "handle.invalid", time.as_str())?;
            conn.execute(
                "UPDATE actors SET active = ?1, status = ?2, indexed_at = ?3 WHERE did = ?4",
                params![if active { 1i64 } else { 0i64 }, status, time.as_str(), did.as_str()],
            )?;
            Ok(())
        })
    }

    /// Resolves an `AtIdentifier` (DID or handle) to a known actor's DID.
    pub fn resolve_actor_did(&self, ident: &AtIdentifier) -> AppViewResult<Option<Did>> {
        match ident {
            AtIdentifier::Did(did) => Ok(Some(did.clone())),
            AtIdentifier::Handle(handle) => {
                let norm = handle.normalized_str();
                self.with_conn(|conn| {
                    let found: Option<String> = conn
                        .query_row(
                            "SELECT did FROM actors WHERE LOWER(handle) = LOWER(?1) LIMIT 1",
                            params![norm],
                            |row| row.get(0),
                        )
                        .optional()?;
                    found
                        .map(|d| Did::parse(&d).map_err(AppViewError::from))
                        .transpose()
                })
            }
        }
    }

    /// Returns the latest indexed repo revision (`Tid`) for an actor, if any.
    pub fn latest_rev_for(&self, did: &Did) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            let rev: Option<String> = conn
                .query_row(
                    "SELECT latest_rev FROM actors WHERE did = ?1",
                    params![did.as_str()],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            Ok(rev)
        })
    }

    /// Returns the lexicographically greatest repo revision (`Tid`) indexed across all actors.
    pub fn global_latest_rev(&self) -> AppViewResult<Option<String>> {
        self.with_conn(|conn| {
            let rev: Option<String> = conn
                .query_row(
                    "SELECT MAX(latest_rev) FROM actors WHERE latest_rev IS NOT NULL",
                    [],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            Ok(rev)
        })
    }
}

pub(crate) fn ensure_actor_tx(
    conn: &Connection,
    did: &str,
    handle_opt: Option<&str>,
    rev_opt: Option<&str>,
    default_handle: &str,
    now_iso: &str,
) -> AppViewResult<()> {
    conn.execute(
        "INSERT INTO actors (did, handle, latest_rev, indexed_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(did) DO UPDATE SET
           handle = CASE WHEN ?5 IS NOT NULL AND ?5 != 'handle.invalid' THEN ?5 ELSE actors.handle END,
           latest_rev = CASE
             WHEN ?3 IS NOT NULL AND (actors.latest_rev IS NULL OR ?3 > actors.latest_rev) THEN ?3
             ELSE actors.latest_rev
           END",
        params![did, default_handle, rev_opt, now_iso, handle_opt],
    )?;
    Ok(())
}

/// Parses a cursor of the form `"<epoch_ms>::<tie_key>"`.
pub fn parse_time_cursor(cursor: Option<&str>) -> AppViewResult<Option<(i64, String)>> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some((ts_str, key)) = raw.split_once("::") else {
        return Err(AppViewError::BadQueryString(format!(
            "malformed cursor '{raw}'"
        )));
    };
    let ts = ts_str.parse::<i64>().map_err(|_| {
        AppViewError::BadQueryString(format!("malformed cursor timestamp in '{raw}'"))
    })?;
    if key.is_empty() {
        return Err(AppViewError::BadQueryString(format!(
            "malformed cursor key in '{raw}'"
        )));
    }
    Ok(Some((ts, key.to_owned())))
}

/// Formats a time-based cursor `"<epoch_ms>::<tie_key>"`.
pub fn format_time_cursor(ts_ms: i64, key: &str) -> String {
    format!("{ts_ms}::{key}")
}

/// Parses a non-negative integer offset cursor.
pub fn parse_offset_cursor(cursor: Option<&str>) -> AppViewResult<usize> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    raw.parse::<usize>()
        .map_err(|_| AppViewError::BadQueryString(format!("malformed numeric cursor '{raw}'")))
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS actors (
    did TEXT PRIMARY KEY,
    handle TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    status TEXT,
    latest_rev TEXT,
    display_name TEXT,
    description TEXT,
    pronouns TEXT,
    website TEXT,
    avatar_cid TEXT,
    banner_cid TEXT,
    pinned_post_uri TEXT,
    pinned_post_cid TEXT,
    joined_via_starter_pack_uri TEXT,
    joined_via_starter_pack_cid TEXT,
    self_labels_json TEXT,
    profile_created_at TEXT,
    profile_indexed_at TEXT,
    followers_count INTEGER NOT NULL DEFAULT 0,
    follows_count INTEGER NOT NULL DEFAULT 0,
    posts_count INTEGER NOT NULL DEFAULT 0,
    lists_count INTEGER NOT NULL DEFAULT 0,
    feedgens_count INTEGER NOT NULL DEFAULT 0,
    starter_packs_count INTEGER NOT NULL DEFAULT 0,
    is_labeler INTEGER NOT NULL DEFAULT 0,
    chat_allow_incoming TEXT,
    notif_allow_subscriptions TEXT,
    is_bot INTEGER NOT NULL DEFAULT 0,
    indexed_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_actors_handle ON actors(LOWER(handle));
CREATE INDEX IF NOT EXISTS idx_actors_active_pop ON actors(active, followers_count DESC, posts_count DESC, did ASC);

CREATE TABLE IF NOT EXISTS actor_statuses (
    did TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    record_json TEXT NOT NULL,
    duration_minutes INTEGER,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS actor_links (
    uri TEXT PRIMARY KEY,
    did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    cid TEXT NOT NULL,
    record_json TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS posts (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    text TEXT NOT NULL,
    record_json TEXT NOT NULL,
    reply_root_uri TEXT,
    reply_root_cid TEXT,
    reply_parent_uri TEXT,
    reply_parent_cid TEXT,
    quote_uri TEXT,
    quote_cid TEXT,
    has_media INTEGER NOT NULL DEFAULT 0,
    has_video INTEGER NOT NULL DEFAULT 0,
    langs_json TEXT,
    tags_json TEXT,
    mentions_json TEXT,
    self_labels_json TEXT,
    created_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL,
    reply_count INTEGER NOT NULL DEFAULT 0,
    repost_count INTEGER NOT NULL DEFAULT 0,
    like_count INTEGER NOT NULL DEFAULT 0,
    quote_count INTEGER NOT NULL DEFAULT 0,
    bookmark_count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_posts_author_ts ON posts(author_did, created_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_posts_parent ON posts(reply_parent_uri, created_at_ms ASC);
CREATE INDEX IF NOT EXISTS idx_posts_root ON posts(reply_root_uri);
CREATE INDEX IF NOT EXISTS idx_posts_quote ON posts(quote_uri, created_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_posts_created ON posts(created_at_ms DESC, uri DESC);

CREATE TABLE IF NOT EXISTS likes (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    subject_uri TEXT NOT NULL,
    subject_cid TEXT NOT NULL,
    via_uri TEXT,
    via_cid TEXT,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_likes_subject ON likes(subject_uri, indexed_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_likes_author_subject ON likes(author_did, subject_uri);
CREATE INDEX IF NOT EXISTS idx_likes_author_ts ON likes(author_did, indexed_at_ms DESC, uri DESC);

CREATE TABLE IF NOT EXISTS reposts (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    subject_uri TEXT NOT NULL,
    subject_cid TEXT NOT NULL,
    via_uri TEXT,
    via_cid TEXT,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_reposts_subject ON reposts(subject_uri, indexed_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_reposts_author_subject ON reposts(author_did, subject_uri);
CREATE INDEX IF NOT EXISTS idx_reposts_author_ts ON reposts(author_did, indexed_at_ms DESC, uri DESC);

CREATE TABLE IF NOT EXISTS feed_generators (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    creator_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    service_did TEXT NOT NULL,
    display_name TEXT NOT NULL,
    description TEXT,
    description_facets_json TEXT,
    avatar_cid TEXT,
    accepts_interactions INTEGER NOT NULL DEFAULT 0,
    content_mode TEXT,
    self_labels_json TEXT,
    record_json TEXT NOT NULL,
    like_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feedgens_creator ON feed_generators(creator_did, indexed_at_ms DESC);

CREATE TABLE IF NOT EXISTS threadgates (
    post_uri TEXT PRIMARY KEY,
    uri TEXT NOT NULL UNIQUE,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    record_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS postgates (
    post_uri TEXT PRIMARY KEY,
    uri TEXT NOT NULL UNIQUE,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    record_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS follows (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    subject_did TEXT NOT NULL,
    via_uri TEXT,
    via_cid TEXT,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_follows_author ON follows(author_did, indexed_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_follows_subject ON follows(subject_did, indexed_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_follows_pair ON follows(author_did, subject_did);

CREATE TABLE IF NOT EXISTS blocks (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    subject_did TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_blocks_pair ON blocks(author_did, subject_did);
CREATE INDEX IF NOT EXISTS idx_blocks_author ON blocks(author_did, indexed_at_ms DESC, uri DESC);

CREATE TABLE IF NOT EXISTS lists (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    creator_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    purpose TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT,
    description_facets_json TEXT,
    avatar_cid TEXT,
    self_labels_json TEXT,
    record_json TEXT NOT NULL,
    list_item_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_lists_creator ON lists(creator_did, indexed_at_ms DESC, uri DESC);

CREATE TABLE IF NOT EXISTS list_items (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    creator_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    list_uri TEXT NOT NULL,
    subject_did TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_list_items_list ON list_items(list_uri, indexed_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_list_items_subject ON list_items(subject_did, list_uri);

CREATE TABLE IF NOT EXISTS list_blocks (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    list_uri TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_list_blocks_author ON list_blocks(author_did, indexed_at_ms DESC, uri DESC);
CREATE INDEX IF NOT EXISTS idx_list_blocks_pair ON list_blocks(author_did, list_uri);

CREATE TABLE IF NOT EXISTS starter_packs (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    creator_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT,
    list_uri TEXT NOT NULL,
    feeds_json TEXT,
    record_json TEXT NOT NULL,
    joined_all_time_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_starter_packs_creator ON starter_packs(creator_did, indexed_at_ms DESC, uri DESC);

CREATE TABLE IF NOT EXISTS verifications (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    issuer_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    subject_did TEXT NOT NULL,
    handle TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_verifications_subject ON verifications(subject_did);

CREATE TABLE IF NOT EXISTS labeler_services (
    did TEXT PRIMARY KEY,
    uri TEXT NOT NULL UNIQUE,
    cid TEXT NOT NULL,
    policies_json TEXT NOT NULL,
    self_labels_json TEXT,
    reason_types_json TEXT,
    subject_types_json TEXT,
    subject_collections_json TEXT,
    record_json TEXT NOT NULL,
    like_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bot_declarations (
    did TEXT PRIMARY KEY,
    uri TEXT NOT NULL UNIQUE,
    cid TEXT NOT NULL,
    record_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS creation_items (
    uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    review_status TEXT NOT NULL,
    record_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS extra_records (
    uri TEXT PRIMARY KEY,
    collection TEXT NOT NULL,
    did TEXT NOT NULL,
    rkey TEXT NOT NULL,
    cid TEXT NOT NULL,
    record_json TEXT NOT NULL,
    indexed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    recipient_did TEXT NOT NULL,
    uri TEXT NOT NULL,
    cid TEXT NOT NULL,
    author_did TEXT NOT NULL,
    reason TEXT NOT NULL,
    reason_subject TEXT,
    record_json TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    indexed_at_ms INTEGER NOT NULL,
    UNIQUE(recipient_did, uri, reason)
);
CREATE INDEX IF NOT EXISTS idx_notifs_recipient ON notifications(recipient_did, indexed_at_ms DESC, id DESC);

CREATE TABLE IF NOT EXISTS notification_seen (
    viewer_did TEXT PRIMARY KEY,
    seen_at TEXT NOT NULL,
    seen_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS mutes_actor (
    viewer_did TEXT NOT NULL,
    target_did TEXT NOT NULL,
    only_reposts INTEGER NOT NULL DEFAULT 0,
    only_quoteposts INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    PRIMARY KEY (viewer_did, target_did)
);

CREATE TABLE IF NOT EXISTS mutes_list (
    viewer_did TEXT NOT NULL,
    list_uri TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (viewer_did, list_uri)
);

CREATE TABLE IF NOT EXISTS mutes_thread (
    viewer_did TEXT NOT NULL,
    root_uri TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (viewer_did, root_uri)
);

CREATE TABLE IF NOT EXISTS bookmarks (
    viewer_did TEXT NOT NULL,
    post_uri TEXT NOT NULL,
    post_cid TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (viewer_did, post_uri)
);
CREATE INDEX IF NOT EXISTS idx_bookmarks_viewer ON bookmarks(viewer_did, created_at_ms DESC, post_uri DESC);

CREATE TABLE IF NOT EXISTS drafts (
    id TEXT PRIMARY KEY,
    viewer_did TEXT NOT NULL,
    draft_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drafts_viewer ON drafts(viewer_did, updated_at_ms DESC, id DESC);

CREATE TABLE IF NOT EXISTS video_jobs (
    job_id TEXT PRIMARY KEY,
    viewer_did TEXT NOT NULL,
    state TEXT NOT NULL,
    progress INTEGER NOT NULL,
    blob_json TEXT,
    error TEXT,
    message TEXT,
    size_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_video_jobs_viewer ON video_jobs(viewer_did, created_at_ms DESC);
"#;
