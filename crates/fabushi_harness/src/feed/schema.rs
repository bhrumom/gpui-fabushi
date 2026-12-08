//! SQLite schema v4, v6, and v7 migrations for the Fabushi Proactive Intelligence Feed.
//! Extended in schema v8 by [`crate::feed::moments_schema::migrate_v8`] for Social Moments.

use std::collections::HashSet;

use chrono::Utc;
use rusqlite::{Transaction, params};

use crate::feed::types::{DEFAULT_FEED_BRIEF, LEGACY_DEFAULT_FEED_BRIEF};
use crate::storage::StorageError;

/// DDL for schema v4 tables persisted inside [`crate::storage::FabushiStateDb`].
pub const FEED_SCHEMA_V4_SQL: &str = "
CREATE TABLE IF NOT EXISTS feed_brief (
    id TEXT PRIMARY KEY,
    brief_text TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS feed_posts (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    icon TEXT NOT NULL,
    category TEXT NOT NULL,
    why_shown TEXT NOT NULL,
    source_links_json TEXT NOT NULL DEFAULT '[]',
    preview_cards_json TEXT NOT NULL DEFAULT '[]',
    action_kind TEXT NOT NULL DEFAULT 'discuss',
    action_label TEXT NOT NULL DEFAULT '讨论',
    action_prompt TEXT,
    deadline_at_ms INTEGER,
    is_read INTEGER NOT NULL DEFAULT 0,
    is_liked INTEGER NOT NULL DEFAULT 0,
    manual_rank INTEGER,
    author_name TEXT NOT NULL DEFAULT 'Fabushi',
    trigger_kind TEXT NOT NULL DEFAULT 'on_demand',
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_feed_posts_created_at
    ON feed_posts(created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_feed_posts_manual_rank
    ON feed_posts(manual_rank);
CREATE INDEX IF NOT EXISTS idx_feed_posts_active_created
    ON feed_posts(deleted_at_ms, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS feed_engagements (
    id TEXT PRIMARY KEY,
    post_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    note TEXT,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feed_engagements_post_time
    ON feed_engagements(post_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS feed_taste_profile (
    id TEXT PRIMARY KEY,
    summary_text TEXT NOT NULL,
    preferred_topics_json TEXT NOT NULL DEFAULT '[]',
    avoid_topics_json TEXT NOT NULL DEFAULT '[]',
    reaction_signals_json TEXT NOT NULL DEFAULT '[]',
    main_chat_signals_json TEXT NOT NULL DEFAULT '[]',
    activity_score REAL NOT NULL DEFAULT 0.5,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS feed_schedule_state (
    id TEXT PRIMARY KEY,
    last_run_at_ms INTEGER,
    next_run_at_ms INTEGER,
    last_window TEXT NOT NULL DEFAULT 'none',
    last_status TEXT NOT NULL DEFAULT 'idle',
    last_error TEXT,
    consecutive_empty INTEGER NOT NULL DEFAULT 0,
    activity_score REAL NOT NULL DEFAULT 0.5,
    runs_today INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);
";

/// Additive DDL for schema v6 extending `feed_posts` with authoritative Bot identity
/// and minimalist Twitter/X-style engagement attributes (`is_bookmarked`, `is_reposted`,
/// `like_count`, `reply_count`, `repost_count`).
pub const FEED_SCHEMA_V6_SQL: &str = "
ALTER TABLE feed_posts ADD COLUMN author_bot_id INTEGER;
ALTER TABLE feed_posts ADD COLUMN author_agent_id TEXT;
ALTER TABLE feed_posts ADD COLUMN author_handle TEXT;
ALTER TABLE feed_posts ADD COLUMN author_avatar_shape TEXT;
ALTER TABLE feed_posts ADD COLUMN author_avatar_color TEXT;
ALTER TABLE feed_posts ADD COLUMN author_avatar_url TEXT;
ALTER TABLE feed_posts ADD COLUMN is_bookmarked INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feed_posts ADD COLUMN is_reposted INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feed_posts ADD COLUMN like_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feed_posts ADD COLUMN reply_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE feed_posts ADD COLUMN repost_count INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_feed_posts_author_bot_id
    ON feed_posts(author_bot_id);

UPDATE feed_posts
   SET like_count = 1
 WHERE is_liked != 0 AND like_count = 0;

UPDATE feed_posts
   SET reply_count = (
       SELECT COUNT(*)
         FROM feed_engagements e
        WHERE e.post_id = feed_posts.id
          AND e.kind IN ('discuss', 'act')
   )
 WHERE reply_count = 0;
";

const V7_FEED_POST_COLUMNS: &[(&str, &str)] = &[
    (
        "signal_kind",
        "ALTER TABLE feed_posts ADD COLUMN signal_kind TEXT NOT NULL DEFAULT 'digest_briefing'",
    ),
    (
        "severity",
        "ALTER TABLE feed_posts ADD COLUMN severity TEXT NOT NULL DEFAULT 'normal'",
    ),
    (
        "icon_kind",
        "ALTER TABLE feed_posts ADD COLUMN icon_kind TEXT NOT NULL DEFAULT 'sparkle_insight'",
    ),
    (
        "attachment_cards_json",
        "ALTER TABLE feed_posts ADD COLUMN attachment_cards_json TEXT NOT NULL DEFAULT '[]'",
    ),
    (
        "source_origin",
        "ALTER TABLE feed_posts ADD COLUMN source_origin TEXT",
    ),
    ("dedup_key", "ALTER TABLE feed_posts ADD COLUMN dedup_key TEXT"),
    (
        "dismissed",
        "ALTER TABLE feed_posts ADD COLUMN dismissed INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "target_chat_hint",
        "ALTER TABLE feed_posts ADD COLUMN target_chat_hint TEXT",
    ),
];

const V7_FEED_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_feed_posts_dedup_key
    ON feed_posts(dedup_key)
    WHERE dedup_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_feed_posts_visible_created
    ON feed_posts(deleted_at_ms, dismissed, created_at_ms DESC);
";

/// Applies the v3 -> v4 editorial feed migration atomically inside an `IMMEDIATE` transaction
/// and seeds default singleton rows (`id = 'default'`).
pub(crate) fn migrate_v4(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute_batch(FEED_SCHEMA_V4_SQL)?;
    let now_ms = Utc::now().timestamp_millis();
    tx.execute(
        "INSERT OR IGNORE INTO feed_brief (id, brief_text, updated_at_ms, updated_by, revision)
         VALUES ('default', ?1, ?2, 'system', 1)",
        params![DEFAULT_FEED_BRIEF, now_ms],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO feed_taste_profile
         (id, summary_text, preferred_topics_json, avoid_topics_json, reaction_signals_json, main_chat_signals_json, activity_score, updated_at_ms)
         VALUES ('default', '', '[]', '[]', '[]', '[]', 0.5, ?1)",
        params![now_ms],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO feed_schedule_state
         (id, last_run_at_ms, next_run_at_ms, last_window, last_status, last_error, consecutive_empty, activity_score, runs_today, updated_at_ms)
         VALUES ('default', NULL, NULL, 'none', 'idle', NULL, 0, 0.5, 0, ?1)",
        params![now_ms],
    )?;
    Ok(())
}

/// Applies the v5 -> v6 editorial feed bot-author & engagement attribute migration atomically.
pub(crate) fn migrate_v6(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute_batch(FEED_SCHEMA_V6_SQL)?;
    Ok(())
}

/// Applies the backward-compatible v6 -> v7 proactive intelligence feed schema upgrade.
///
/// Adds structured signal, severity, vector icon, attachment card, dedup, dismissal, and
/// thread-routing columns to `feed_posts` while preserving all existing v4/v5/v6 rows.
pub(crate) fn migrate_v7(tx: &Transaction<'_>) -> Result<(), StorageError> {
    let mut existing_cols = HashSet::new();
    {
        let mut stmt = tx.prepare("PRAGMA table_info(feed_posts)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for col in rows {
            existing_cols.insert(col?);
        }
    }
    for (col_name, alter_sql) in V7_FEED_POST_COLUMNS {
        if !existing_cols.contains(*col_name) {
            tx.execute_batch(alter_sql)?;
        }
    }
    tx.execute_batch(V7_FEED_INDEXES_SQL)?;

    // Non-destructively upgrade untouched system default brief to v2 guidance.
    let now_ms = Utc::now().timestamp_millis();
    tx.execute(
        "UPDATE feed_brief
         SET brief_text = ?1, updated_at_ms = ?2
         WHERE id = 'default'
           AND updated_by = 'system'
           AND brief_text = ?3",
        params![DEFAULT_FEED_BRIEF, now_ms, LEGACY_DEFAULT_FEED_BRIEF],
    )?;
    Ok(())
}
