//! SQLite V47 ATProto/Bluesky bridge schema and CRUD operations on [`ServerDatabase`].
//!
//! Stores 1:1 actor-to-DID links, bidirectional record-to-entity links, durable AI bot
//! Jetstream runtime cursors & 5-hop loop counters, and Creator Studio ATProto cross-posts.

use crate::db::{ServerDatabase, SqliteResultExt};
use gpui_telegram_core::error::Result;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// V47 idempotent STRICT SQLite bridge schema (zero seed rows).
pub const MIGRATION_V47_BLUESKY_ATPROTO_BRIDGE: &str = r#"
CREATE TABLE IF NOT EXISTS atproto_actor_links (
    actor_id TEXT PRIMARY KEY,
    did TEXT NOT NULL UNIQUE,
    atproto_handle TEXT NOT NULL UNIQUE COLLATE NOCASE,
    user_id INTEGER,
    owner_user_id INTEGER,
    owner_did TEXT,
    actor_kind TEXT NOT NULL DEFAULT 'human' CHECK (actor_kind IN ('human', 'bot', 'hybrid_agent')),
    signing_key_multikey TEXT NOT NULL DEFAULT '',
    declaration_uri TEXT,
    profile_uri TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_atproto_actor_links_did
    ON atproto_actor_links(did);
CREATE INDEX IF NOT EXISTS idx_atproto_actor_links_user
    ON atproto_actor_links(user_id);
CREATE INDEX IF NOT EXISTS idx_atproto_actor_links_owner
    ON atproto_actor_links(owner_user_id);

CREATE TABLE IF NOT EXISTS atproto_record_links (
    at_uri TEXT PRIMARY KEY,
    cid TEXT NOT NULL,
    did TEXT NOT NULL,
    collection TEXT NOT NULL,
    rkey TEXT NOT NULL,
    entity_kind TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    root_at_uri TEXT,
    root_cid TEXT,
    parent_at_uri TEXT,
    parent_cid TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_atproto_record_links_entity
    ON atproto_record_links(entity_kind, entity_id);
CREATE INDEX IF NOT EXISTS idx_atproto_record_links_collection_did
    ON atproto_record_links(collection, did);
CREATE INDEX IF NOT EXISTS idx_atproto_record_links_root
    ON atproto_record_links(root_at_uri);

CREATE TABLE IF NOT EXISTS atproto_bot_runtime_state (
    bot_actor_id TEXT PRIMARY KEY,
    bot_did TEXT NOT NULL UNIQUE,
    last_jetstream_time_us INTEGER NOT NULL DEFAULT 0,
    last_reply_at_ms INTEGER NOT NULL DEFAULT 0,
    hourly_window_start_ms INTEGER NOT NULL DEFAULT 0,
    hourly_reply_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS atproto_bot_thread_hops (
    root_at_uri TEXT NOT NULL,
    bot_did TEXT NOT NULL,
    hop_count INTEGER NOT NULL DEFAULT 0,
    last_reply_text TEXT NOT NULL DEFAULT '',
    last_reply_at_ms INTEGER NOT NULL,
    PRIMARY KEY (root_at_uri, bot_did)
) STRICT;

CREATE TABLE IF NOT EXISTS atproto_creation_crossposts (
    creation_id TEXT PRIMARY KEY,
    author_did TEXT NOT NULL,
    creation_at_uri TEXT NOT NULL UNIQUE,
    creation_cid TEXT NOT NULL,
    bsky_post_uri TEXT,
    bsky_post_cid TEXT,
    ozone_label_val TEXT,
    updated_at_ms INTEGER NOT NULL
) STRICT;
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtprotoActorLinkRow {
    pub actor_id: String,
    pub did: String,
    pub atproto_handle: String,
    pub user_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub owner_did: Option<String>,
    pub actor_kind: String,
    pub signing_key_multikey: String,
    pub declaration_uri: Option<String>,
    pub profile_uri: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtprotoRecordLinkRow {
    pub at_uri: String,
    pub cid: String,
    pub did: String,
    pub collection: String,
    pub rkey: String,
    pub entity_kind: String,
    pub entity_id: String,
    pub root_at_uri: Option<String>,
    pub root_cid: Option<String>,
    pub parent_at_uri: Option<String>,
    pub parent_cid: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtprotoBotRuntimeStateRow {
    pub bot_actor_id: String,
    pub bot_did: String,
    pub last_jetstream_time_us: i64,
    pub last_reply_at_ms: i64,
    pub hourly_window_start_ms: i64,
    pub hourly_reply_count: i64,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtprotoBotThreadHopRow {
    pub root_at_uri: String,
    pub bot_did: String,
    pub hop_count: i64,
    pub last_reply_text: String,
    pub last_reply_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtprotoCreationCrosspostRow {
    pub creation_id: String,
    pub author_did: String,
    pub creation_at_uri: String,
    pub creation_cid: String,
    pub bsky_post_uri: Option<String>,
    pub bsky_post_cid: Option<String>,
    pub ozone_label_val: Option<String>,
    pub updated_at_ms: i64,
}

fn map_actor_link(row: &Row<'_>) -> rusqlite::Result<AtprotoActorLinkRow> {
    Ok(AtprotoActorLinkRow {
        actor_id: row.get(0)?,
        did: row.get(1)?,
        atproto_handle: row.get(2)?,
        user_id: row.get(3)?,
        owner_user_id: row.get(4)?,
        owner_did: row.get(5)?,
        actor_kind: row.get(6)?,
        signing_key_multikey: row.get(7)?,
        declaration_uri: row.get(8)?,
        profile_uri: row.get(9)?,
        created_at_ms: row.get(10)?,
        updated_at_ms: row.get(11)?,
    })
}

fn map_record_link(row: &Row<'_>) -> rusqlite::Result<AtprotoRecordLinkRow> {
    Ok(AtprotoRecordLinkRow {
        at_uri: row.get(0)?,
        cid: row.get(1)?,
        did: row.get(2)?,
        collection: row.get(3)?,
        rkey: row.get(4)?,
        entity_kind: row.get(5)?,
        entity_id: row.get(6)?,
        root_at_uri: row.get(7)?,
        root_cid: row.get(8)?,
        parent_at_uri: row.get(9)?,
        parent_cid: row.get(10)?,
        created_at_ms: row.get(11)?,
        updated_at_ms: row.get(12)?,
    })
}

const ACTOR_LINK_COLS: &str = "actor_id, did, atproto_handle, user_id, owner_user_id, owner_did, \
    actor_kind, signing_key_multikey, declaration_uri, profile_uri, created_at_ms, updated_at_ms";

const RECORD_LINK_COLS: &str = "at_uri, cid, did, collection, rkey, entity_kind, entity_id, \
    root_at_uri, root_cid, parent_at_uri, parent_cid, created_at_ms, updated_at_ms";

impl ServerDatabase {
    // --- atproto_actor_links ---

    pub fn upsert_atproto_actor_link(&self, row: &AtprotoActorLinkRow) -> Result<()> {
        self.pool.with_transaction(|tx| {
            tx.execute(
                r#"INSERT INTO atproto_actor_links (
                       actor_id, did, atproto_handle, user_id, owner_user_id, owner_did,
                       actor_kind, signing_key_multikey, declaration_uri, profile_uri,
                       created_at_ms, updated_at_ms
                   ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                   ON CONFLICT(actor_id) DO UPDATE SET
                       did = excluded.did,
                       atproto_handle = excluded.atproto_handle,
                       user_id = COALESCE(excluded.user_id, atproto_actor_links.user_id),
                       owner_user_id = COALESCE(excluded.owner_user_id, atproto_actor_links.owner_user_id),
                       owner_did = COALESCE(excluded.owner_did, atproto_actor_links.owner_did),
                       actor_kind = excluded.actor_kind,
                       signing_key_multikey = CASE
                           WHEN excluded.signing_key_multikey != '' THEN excluded.signing_key_multikey
                           ELSE atproto_actor_links.signing_key_multikey
                       END,
                       declaration_uri = COALESCE(excluded.declaration_uri, atproto_actor_links.declaration_uri),
                       profile_uri = COALESCE(excluded.profile_uri, atproto_actor_links.profile_uri),
                       updated_at_ms = excluded.updated_at_ms"#,
                params![
                    row.actor_id,
                    row.did,
                    row.atproto_handle,
                    row.user_id,
                    row.owner_user_id,
                    row.owner_did,
                    row.actor_kind,
                    row.signing_key_multikey,
                    row.declaration_uri,
                    row.profile_uri,
                    row.created_at_ms,
                    row.updated_at_ms,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_atproto_actor_link_by_actor_id(
        &self,
        actor_id: &str,
    ) -> Result<Option<AtprotoActorLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {ACTOR_LINK_COLS} FROM atproto_actor_links WHERE actor_id = ?1"
            );
            conn.query_row(&sql, params![actor_id], map_actor_link)
                .optional()
                .map_db()
        })
    }

    pub fn get_atproto_actor_link_by_did(&self, did: &str) -> Result<Option<AtprotoActorLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!("SELECT {ACTOR_LINK_COLS} FROM atproto_actor_links WHERE did = ?1");
            conn.query_row(&sql, params![did], map_actor_link)
                .optional()
                .map_db()
        })
    }

    pub fn get_atproto_actor_link_by_handle(
        &self,
        handle: &str,
    ) -> Result<Option<AtprotoActorLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {ACTOR_LINK_COLS} FROM atproto_actor_links WHERE atproto_handle = ?1 COLLATE NOCASE"
            );
            conn.query_row(&sql, params![handle.trim()], map_actor_link)
                .optional()
                .map_db()
        })
    }

    pub fn get_atproto_actor_link_by_user_id(
        &self,
        user_id: i64,
    ) -> Result<Option<AtprotoActorLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {ACTOR_LINK_COLS} FROM atproto_actor_links \
                 WHERE user_id = ?1 ORDER BY CASE WHEN actor_kind = 'human' THEN 0 ELSE 1 END, created_at_ms ASC LIMIT 1"
            );
            conn.query_row(&sql, params![user_id], map_actor_link)
                .optional()
                .map_db()
        })
    }

    pub fn list_atproto_bot_links(&self) -> Result<Vec<AtprotoActorLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {ACTOR_LINK_COLS} FROM atproto_actor_links \
                 WHERE actor_kind IN ('bot', 'hybrid_agent') ORDER BY created_at_ms ASC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map([], map_actor_link)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        })
    }

    // --- atproto_record_links ---

    pub fn upsert_atproto_record_link(&self, row: &AtprotoRecordLinkRow) -> Result<()> {
        self.pool.with_transaction(|tx| {
            tx.execute(
                "DELETE FROM atproto_record_links WHERE entity_kind = ?1 AND entity_id = ?2 AND at_uri != ?3",
                params![row.entity_kind, row.entity_id, row.at_uri],
            )
            .map_db()?;
            tx.execute(
                r#"INSERT INTO atproto_record_links (
                       at_uri, cid, did, collection, rkey, entity_kind, entity_id,
                       root_at_uri, root_cid, parent_at_uri, parent_cid,
                       created_at_ms, updated_at_ms
                   ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                   ON CONFLICT(at_uri) DO UPDATE SET
                       cid = excluded.cid,
                       did = excluded.did,
                       collection = excluded.collection,
                       rkey = excluded.rkey,
                       entity_kind = excluded.entity_kind,
                       entity_id = excluded.entity_id,
                       root_at_uri = COALESCE(excluded.root_at_uri, atproto_record_links.root_at_uri),
                       root_cid = COALESCE(excluded.root_cid, atproto_record_links.root_cid),
                       parent_at_uri = COALESCE(excluded.parent_at_uri, atproto_record_links.parent_at_uri),
                       parent_cid = COALESCE(excluded.parent_cid, atproto_record_links.parent_cid),
                       updated_at_ms = excluded.updated_at_ms"#,
                params![
                    row.at_uri,
                    row.cid,
                    row.did,
                    row.collection,
                    row.rkey,
                    row.entity_kind,
                    row.entity_id,
                    row.root_at_uri,
                    row.root_cid,
                    row.parent_at_uri,
                    row.parent_cid,
                    row.created_at_ms,
                    row.updated_at_ms,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_atproto_record_link_by_uri(
        &self,
        at_uri: &str,
    ) -> Result<Option<AtprotoRecordLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql =
                format!("SELECT {RECORD_LINK_COLS} FROM atproto_record_links WHERE at_uri = ?1");
            conn.query_row(&sql, params![at_uri], map_record_link)
                .optional()
                .map_db()
        })
    }

    pub fn get_atproto_record_link_by_entity(
        &self,
        entity_kind: &str,
        entity_id: &str,
    ) -> Result<Option<AtprotoRecordLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {RECORD_LINK_COLS} FROM atproto_record_links \
                 WHERE entity_kind = ?1 AND entity_id = ?2"
            );
            conn.query_row(&sql, params![entity_kind, entity_id], map_record_link)
                .optional()
                .map_db()
        })
    }

    pub fn delete_atproto_record_link_by_uri(&self, at_uri: &str) -> Result<bool> {
        self.pool.with_conn(|conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM atproto_record_links WHERE at_uri = ?1",
                    params![at_uri],
                )
                .map_db()?;
            Ok(deleted > 0)
        })
    }

    pub fn delete_atproto_record_link_by_entity(
        &self,
        entity_kind: &str,
        entity_id: &str,
    ) -> Result<bool> {
        self.pool.with_conn(|conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM atproto_record_links WHERE entity_kind = ?1 AND entity_id = ?2",
                    params![entity_kind, entity_id],
                )
                .map_db()?;
            Ok(deleted > 0)
        })
    }

    pub fn list_atproto_record_links_by_root(
        &self,
        root_at_uri: &str,
    ) -> Result<Vec<AtprotoRecordLinkRow>> {
        self.pool.with_reader(|conn| {
            let sql = format!(
                "SELECT {RECORD_LINK_COLS} FROM atproto_record_links \
                 WHERE root_at_uri = ?1 ORDER BY created_at_ms ASC"
            );
            let mut stmt = conn.prepare(&sql).map_db()?;
            let rows = stmt
                .query_map(params![root_at_uri], map_record_link)
                .map_db()?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_db()?;
            Ok(rows)
        })
    }
}

impl ServerDatabase {
    // --- atproto_bot_runtime_state ---

    pub fn upsert_atproto_bot_runtime_state(&self, row: &AtprotoBotRuntimeStateRow) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO atproto_bot_runtime_state (
                       bot_actor_id, bot_did, last_jetstream_time_us, last_reply_at_ms,
                       hourly_window_start_ms, hourly_reply_count, last_error, updated_at_ms
                   ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                   ON CONFLICT(bot_actor_id) DO UPDATE SET
                       bot_did = excluded.bot_did,
                       last_jetstream_time_us = excluded.last_jetstream_time_us,
                       last_reply_at_ms = excluded.last_reply_at_ms,
                       hourly_window_start_ms = excluded.hourly_window_start_ms,
                       hourly_reply_count = excluded.hourly_reply_count,
                       last_error = excluded.last_error,
                       updated_at_ms = excluded.updated_at_ms"#,
                params![
                    row.bot_actor_id,
                    row.bot_did,
                    row.last_jetstream_time_us,
                    row.last_reply_at_ms,
                    row.hourly_window_start_ms,
                    row.hourly_reply_count,
                    row.last_error,
                    row.updated_at_ms,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_atproto_bot_runtime_state(
        &self,
        bot_actor_id: &str,
    ) -> Result<Option<AtprotoBotRuntimeStateRow>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT bot_actor_id, bot_did, last_jetstream_time_us, last_reply_at_ms,
                        hourly_window_start_ms, hourly_reply_count, last_error, updated_at_ms
                 FROM atproto_bot_runtime_state WHERE bot_actor_id = ?1",
                params![bot_actor_id],
                |row| {
                    Ok(AtprotoBotRuntimeStateRow {
                        bot_actor_id: row.get(0)?,
                        bot_did: row.get(1)?,
                        last_jetstream_time_us: row.get(2)?,
                        last_reply_at_ms: row.get(3)?,
                        hourly_window_start_ms: row.get(4)?,
                        hourly_reply_count: row.get(5)?,
                        last_error: row.get(6)?,
                        updated_at_ms: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_db()
        })
    }

    // --- atproto_bot_thread_hops ---

    pub fn get_atproto_bot_thread_hops(
        &self,
        root_at_uri: &str,
        bot_did: &str,
    ) -> Result<Option<AtprotoBotThreadHopRow>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT root_at_uri, bot_did, hop_count, last_reply_text, last_reply_at_ms
                 FROM atproto_bot_thread_hops WHERE root_at_uri = ?1 AND bot_did = ?2",
                params![root_at_uri, bot_did],
                |row| {
                    Ok(AtprotoBotThreadHopRow {
                        root_at_uri: row.get(0)?,
                        bot_did: row.get(1)?,
                        hop_count: row.get(2)?,
                        last_reply_text: row.get(3)?,
                        last_reply_at_ms: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_db()
        })
    }

    pub fn record_atproto_bot_thread_hop(
        &self,
        root_at_uri: &str,
        bot_did: &str,
        reply_text: &str,
        now_ms: i64,
    ) -> Result<AtprotoBotThreadHopRow> {
        self.pool.with_transaction(|tx| {
            tx.execute(
                r#"INSERT INTO atproto_bot_thread_hops (
                       root_at_uri, bot_did, hop_count, last_reply_text, last_reply_at_ms
                   ) VALUES (?1, ?2, 1, ?3, ?4)
                   ON CONFLICT(root_at_uri, bot_did) DO UPDATE SET
                       hop_count = atproto_bot_thread_hops.hop_count + 1,
                       last_reply_text = excluded.last_reply_text,
                       last_reply_at_ms = excluded.last_reply_at_ms"#,
                params![root_at_uri, bot_did, reply_text, now_ms],
            )
            .map_db()?;
            tx.query_row(
                "SELECT root_at_uri, bot_did, hop_count, last_reply_text, last_reply_at_ms
                 FROM atproto_bot_thread_hops WHERE root_at_uri = ?1 AND bot_did = ?2",
                params![root_at_uri, bot_did],
                |row| {
                    Ok(AtprotoBotThreadHopRow {
                        root_at_uri: row.get(0)?,
                        bot_did: row.get(1)?,
                        hop_count: row.get(2)?,
                        last_reply_text: row.get(3)?,
                        last_reply_at_ms: row.get(4)?,
                    })
                },
            )
            .map_db()
        })
    }

    pub fn reset_atproto_bot_thread_hops(&self, root_at_uri: &str) -> Result<usize> {
        self.pool.with_conn(|conn| {
            let cleared = conn
                .execute(
                    "DELETE FROM atproto_bot_thread_hops WHERE root_at_uri = ?1",
                    params![root_at_uri],
                )
                .map_db()?;
            Ok(cleared)
        })
    }

    // --- atproto_creation_crossposts ---

    pub fn upsert_atproto_creation_crosspost(&self, row: &AtprotoCreationCrosspostRow) -> Result<()> {
        self.pool.with_conn(|conn| {
            conn.execute(
                r#"INSERT INTO atproto_creation_crossposts (
                       creation_id, author_did, creation_at_uri, creation_cid,
                       bsky_post_uri, bsky_post_cid, ozone_label_val, updated_at_ms
                   ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                   ON CONFLICT(creation_id) DO UPDATE SET
                       author_did = excluded.author_did,
                       creation_at_uri = excluded.creation_at_uri,
                       creation_cid = excluded.creation_cid,
                       bsky_post_uri = COALESCE(excluded.bsky_post_uri, atproto_creation_crossposts.bsky_post_uri),
                       bsky_post_cid = COALESCE(excluded.bsky_post_cid, atproto_creation_crossposts.bsky_post_cid),
                       ozone_label_val = COALESCE(excluded.ozone_label_val, atproto_creation_crossposts.ozone_label_val),
                       updated_at_ms = excluded.updated_at_ms"#,
                params![
                    row.creation_id,
                    row.author_did,
                    row.creation_at_uri,
                    row.creation_cid,
                    row.bsky_post_uri,
                    row.bsky_post_cid,
                    row.ozone_label_val,
                    row.updated_at_ms,
                ],
            )
            .map_db()?;
            Ok(())
        })
    }

    pub fn get_atproto_creation_crosspost(
        &self,
        creation_id: &str,
    ) -> Result<Option<AtprotoCreationCrosspostRow>> {
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT creation_id, author_did, creation_at_uri, creation_cid,
                        bsky_post_uri, bsky_post_cid, ozone_label_val, updated_at_ms
                 FROM atproto_creation_crossposts WHERE creation_id = ?1",
                params![creation_id],
                |row| {
                    Ok(AtprotoCreationCrosspostRow {
                        creation_id: row.get(0)?,
                        author_did: row.get(1)?,
                        creation_at_uri: row.get(2)?,
                        creation_cid: row.get(3)?,
                        bsky_post_uri: row.get(4)?,
                        bsky_post_cid: row.get(5)?,
                        ozone_label_val: row.get(6)?,
                        updated_at_ms: row.get(7)?,
                    })
                },
            )
            .optional()
            .map_db()
        })
    }

    pub fn delete_atproto_creation_crosspost(&self, creation_id: &str) -> Result<bool> {
        self.pool.with_conn(|conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM atproto_creation_crossposts WHERE creation_id = ?1",
                    params![creation_id],
                )
                .map_db()?;
            Ok(deleted > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations::run_migrations;

    #[test]
    fn atproto_v47_migration_idempotent_zero_seeds_and_crud_roundtrip() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        // Verify V47 recorded and re-running migrations is 100% idempotent
        db.pool()
            .with_conn(|conn| run_migrations(conn))
            .expect("idempotent re-run of migrations");

        let v47_applied: bool = db
            .pool()
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 47)",
                    [],
                    |r| r.get(0),
                )
                .map_db()
            })
            .expect("check v47 migration");
        assert!(v47_applied, "V47 migration must be recorded");

        // Zero fake seed rows across all 5 STRICT bridge tables
        for tbl in [
            "atproto_actor_links",
            "atproto_record_links",
            "atproto_bot_runtime_state",
            "atproto_bot_thread_hops",
            "atproto_creation_crossposts",
        ] {
            let count: i64 = db
                .pool()
                .with_reader(|conn| {
                    conn.query_row(&format!("SELECT COUNT(*) FROM {tbl}"), [], |r| r.get(0))
                        .map_db()
                })
                .expect("count rows");
            assert_eq!(count, 0, "table {tbl} must start with 0 seed rows");
        }

        // Actor links CRUD
        let human = AtprotoActorLinkRow {
            actor_id: "u:101".to_owned(),
            did: "did:plc:human101abcdefghijklmnop".to_owned(),
            atproto_handle: "alice.localhost".to_owned(),
            user_id: Some(101),
            owner_user_id: None,
            owner_did: None,
            actor_kind: "human".to_owned(),
            signing_key_multikey: "zQ3shHumanKey".to_owned(),
            declaration_uri: None,
            profile_uri: Some("at://did:plc:human101abcdefghijklmnop/app.bsky.actor.profile/self".to_owned()),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        };
        db.upsert_atproto_actor_link(&human).expect("upsert human");
        assert_eq!(db.get_atproto_actor_link_by_actor_id("u:101").unwrap(), Some(human.clone()));
        assert_eq!(db.get_atproto_actor_link_by_did(&human.did).unwrap(), Some(human.clone()));
        assert_eq!(db.get_atproto_actor_link_by_handle("ALICE.LOCALHOST").unwrap(), Some(human.clone()));
        assert_eq!(db.get_atproto_actor_link_by_user_id(101).unwrap(), Some(human.clone()));

        let bot = AtprotoActorLinkRow {
            actor_id: "b:600001".to_owned(),
            did: "did:plc:bot600001abcdefghijklmno".to_owned(),
            atproto_handle: "helperbot.localhost".to_owned(),
            user_id: Some(600001),
            owner_user_id: Some(101),
            owner_did: Some(human.did.clone()),
            actor_kind: "bot".to_owned(),
            signing_key_multikey: "zQ3shBotKey".to_owned(),
            declaration_uri: Some("at://did:plc:bot600001abcdefghijklmno/app.fabushi.bot.declaration/self".to_owned()),
            profile_uri: None,
            created_at_ms: 1_700_000_001_000,
            updated_at_ms: 1_700_000_001_000,
        };
        db.upsert_atproto_actor_link(&bot).expect("upsert bot");
        let bots = db.list_atproto_bot_links().expect("list bots");
        assert_eq!(bots, vec![bot.clone()]);

        // Record links CRUD
        let rec = AtprotoRecordLinkRow {
            at_uri: "at://did:plc:human101abcdefghijklmnop/app.bsky.feed.post/3k2abc".to_owned(),
            cid: "bafyreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku".to_owned(),
            did: human.did.clone(),
            collection: "app.bsky.feed.post".to_owned(),
            rkey: "3k2abc".to_owned(),
            entity_kind: "post".to_owned(),
            entity_id: "post_1".to_owned(),
            root_at_uri: Some("at://did:plc:human101abcdefghijklmnop/app.bsky.feed.post/3k2root".to_owned()),
            root_cid: None,
            parent_at_uri: None,
            parent_cid: None,
            created_at_ms: 1_700_000_002_000,
            updated_at_ms: 1_700_000_002_000,
        };
        db.upsert_atproto_record_link(&rec).expect("upsert rec");
        assert_eq!(db.get_atproto_record_link_by_uri(&rec.at_uri).unwrap(), Some(rec.clone()));
        assert_eq!(db.get_atproto_record_link_by_entity("post", "post_1").unwrap(), Some(rec.clone()));
        assert_eq!(
            db.list_atproto_record_links_by_root(rec.root_at_uri.as_deref().unwrap()).unwrap(),
            vec![rec.clone()]
        );
        assert!(db.delete_atproto_record_link_by_entity("post", "post_1").unwrap());
        assert!(db.get_atproto_record_link_by_uri(&rec.at_uri).unwrap().is_none());

        // Bot runtime state & thread hops CRUD
        let rt = AtprotoBotRuntimeStateRow {
            bot_actor_id: bot.actor_id.clone(),
            bot_did: bot.did.clone(),
            last_jetstream_time_us: 1_700_000_005_000_000,
            last_reply_at_ms: 1_700_000_005_000,
            hourly_window_start_ms: 1_700_000_000_000,
            hourly_reply_count: 2,
            last_error: None,
            updated_at_ms: 1_700_000_005_000,
        };
        db.upsert_atproto_bot_runtime_state(&rt).expect("upsert rt");
        assert_eq!(db.get_atproto_bot_runtime_state(&bot.actor_id).unwrap(), Some(rt));

        let root_uri = "at://did:plc:human101abcdefghijklmnop/app.bsky.feed.post/3k2thread";
        let h1 = db.record_atproto_bot_thread_hop(root_uri, &bot.did, "first reply", 100).unwrap();
        let h2 = db.record_atproto_bot_thread_hop(root_uri, &bot.did, "second reply", 200).unwrap();
        assert_eq!(h1.hop_count, 1);
        assert_eq!(h2.hop_count, 2);
        assert_eq!(db.get_atproto_bot_thread_hops(root_uri, &bot.did).unwrap(), Some(h2));
        assert_eq!(db.reset_atproto_bot_thread_hops(root_uri).unwrap(), 1);
        assert!(db.get_atproto_bot_thread_hops(root_uri, &bot.did).unwrap().is_none());

        // Creation crossposts CRUD
        let cp = AtprotoCreationCrosspostRow {
            creation_id: "cr_42".to_owned(),
            author_did: human.did.clone(),
            creation_at_uri: "at://did:plc:human101abcdefghijklmnop/app.fabushi.creation.item/cr42".to_owned(),
            creation_cid: "bafyreiabc".to_owned(),
            bsky_post_uri: Some("at://did:plc:bot600001abcdefghijklmno/app.bsky.feed.post/3k2cp".to_owned()),
            bsky_post_cid: Some("bafyreidef".to_owned()),
            ozone_label_val: Some("creation-approved".to_owned()),
            updated_at_ms: 300,
        };
        db.upsert_atproto_creation_crosspost(&cp).expect("upsert crosspost");
        assert_eq!(db.get_atproto_creation_crosspost("cr_42").unwrap(), Some(cp));
        assert!(db.delete_atproto_creation_crosspost("cr_42").unwrap());
        assert!(db.get_atproto_creation_crosspost("cr_42").unwrap().is_none());
    }
}
