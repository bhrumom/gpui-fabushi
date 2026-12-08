//! SQLite schema v8 migration extending v7 `feed_posts` with Social Moments metadata
//! (`author_id`, `author_kind`, `media_json`, `tags_json`, `moment_origin`) and adding
//! `feed_post_likes`, `feed_post_comments`, and `feed_profiles`.

use std::collections::HashSet;

use rusqlite::Transaction;

use crate::storage::StorageError;

/// Non-overlapping Social Moments columns added on top of schema v7 `feed_posts`
/// (preserving v6's `author_bot_id`, `author_avatar_*`, `like_count`, `reply_count`
/// and v7's `source_origin` signal provenance column untouched).
const FEED_POSTS_V8_COLUMNS: &[(&str, &str)] = &[
    ("author_id", "TEXT"),
    ("author_kind", "TEXT NOT NULL DEFAULT 'system_editorial'"),
    ("media_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("tags_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("moment_origin", "TEXT NOT NULL DEFAULT 'editorial_curated'"),
];

/// DDL for schema v8 tables and indexes persisted inside [`crate::storage::FabushiStateDb`].
pub const MOMENTS_SCHEMA_V8_TABLES_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_feed_posts_author_id
    ON feed_posts(author_id, deleted_at_ms, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_feed_posts_author_bot
    ON feed_posts(author_bot_id, deleted_at_ms, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_feed_posts_origin
    ON feed_posts(moment_origin, deleted_at_ms, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS feed_post_likes (
    post_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL DEFAULT 'human',
    actor_name TEXT NOT NULL,
    actor_avatar_shape TEXT,
    actor_avatar_color TEXT,
    actor_avatar_url TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (post_id, actor_id),
    FOREIGN KEY(post_id) REFERENCES feed_posts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_feed_post_likes_post_time
    ON feed_post_likes(post_id, created_at_ms ASC);

CREATE TABLE IF NOT EXISTS feed_post_comments (
    id TEXT PRIMARY KEY,
    post_id TEXT NOT NULL,
    author_id TEXT NOT NULL,
    author_kind TEXT NOT NULL DEFAULT 'human',
    author_name TEXT NOT NULL,
    author_avatar_shape TEXT,
    author_avatar_color TEXT,
    author_avatar_url TEXT,
    reply_to_comment_id TEXT,
    reply_to_author_name TEXT,
    body TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER,
    FOREIGN KEY(post_id) REFERENCES feed_posts(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_feed_post_comments_post_time
    ON feed_post_comments(post_id, deleted_at_ms, created_at_ms ASC);

CREATE TABLE IF NOT EXISTS feed_profiles (
    actor_id TEXT PRIMARY KEY,
    actor_kind TEXT NOT NULL DEFAULT 'human',
    display_name TEXT NOT NULL,
    bio TEXT NOT NULL DEFAULT '',
    cover_image_url TEXT,
    cover_preset TEXT NOT NULL DEFAULT 'cosmic_nebula',
    avatar_shape TEXT,
    avatar_color TEXT,
    avatar_url TEXT,
    bot_id INTEGER,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feed_profiles_bot_id
    ON feed_profiles(bot_id);
";

/// Applies the v7 -> v8 Social Moments migration atomically inside an `IMMEDIATE` transaction.
/// Uses `PRAGMA table_info(feed_posts)` so `ALTER TABLE` stays strictly idempotent.
pub(crate) fn migrate_v8(tx: &Transaction<'_>) -> Result<(), StorageError> {
    let mut existing_cols = HashSet::new();
    {
        let mut stmt = tx.prepare("PRAGMA table_info(feed_posts)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for col in rows {
            existing_cols.insert(col?);
        }
    }

    for (col_name, col_def) in FEED_POSTS_V8_COLUMNS {
        if !existing_cols.contains(*col_name) {
            let alter_sql = format!("ALTER TABLE feed_posts ADD COLUMN {col_name} {col_def}");
            tx.execute(&alter_sql, [])?;
        }
    }

    tx.execute_batch(MOMENTS_SCHEMA_V8_TABLES_SQL)?;
    Ok(())
}
