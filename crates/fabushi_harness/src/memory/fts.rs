//! Indexed rowid-mapped SQLite FTS5 + CJK bigram helpers for [`super::service::FabushiMemoryService`].
//!
//! Eliminates `O(N^2)` full FTS5 table scans on `UNINDEXED` columns by pairing `memory_fts` and
//! `transcript_fts` with B-tree indexed rowid lookup tables (`memory_fact_rowids`,
//! `transcript_turn_rowids`), enabling `O(log N)` deletes/upserts via `WHERE rowid = ?1`.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::service::MemoryError;
use crate::atomic_io::harden_sqlite_permissions;

pub(crate) fn open_search_cache_conn(path: &Path) -> Result<Connection, MemoryError> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "busy_timeout", 5_000i64)?;
    conn.pragma_update(None, "cache_size", -8_000i64)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
            fact_id UNINDEXED,
            scope UNINDEXED,
            content UNINDEXED,
            tags_json UNINDEXED,
            search_tokens
        );
        CREATE TABLE IF NOT EXISTS memory_fact_rowids (
            fact_id TEXT PRIMARY KEY,
            fts_rowid INTEGER NOT NULL
        );
        CREATE VIRTUAL TABLE IF NOT EXISTS transcript_fts USING fts5(
            session_id UNINDEXED,
            turn_index UNINDEXED,
            role UNINDEXED,
            content UNINDEXED,
            timestamp_ms UNINDEXED,
            search_tokens
        );
        CREATE TABLE IF NOT EXISTS transcript_turn_rowids (
            session_id TEXT NOT NULL,
            turn_index INTEGER NOT NULL,
            fts_rowid INTEGER NOT NULL,
            PRIMARY KEY (session_id, turn_index)
        );",
    )?;
    harden_sqlite_permissions(path).map_err(MemoryError::PermissionHardening)?;
    Ok(conn)
}

/// Deletes a single fact from `memory_fts` in `O(log N)` via indexed `memory_fact_rowids`.
pub(crate) fn delete_fact_from_fts(conn: &Connection, fact_id: &str) -> Result<(), MemoryError> {
    let existing_rowid: Option<i64> = {
        let mut stmt =
            conn.prepare_cached("SELECT fts_rowid FROM memory_fact_rowids WHERE fact_id = ?1")?;
        stmt.query_row(params![fact_id], |r| r.get(0)).optional()?
    };
    if let Some(rowid) = existing_rowid {
        let mut del_fts = conn.prepare_cached("DELETE FROM memory_fts WHERE rowid = ?1")?;
        del_fts.execute(params![rowid])?;
        let mut del_map =
            conn.prepare_cached("DELETE FROM memory_fact_rowids WHERE fact_id = ?1")?;
        del_map.execute(params![fact_id])?;
    }
    Ok(())
}

/// Deletes a batch of facts from `memory_fts` and `memory_fact_rowids` in a single transaction.
pub(crate) fn delete_facts_from_fts_batch(
    conn: &mut Connection,
    fact_ids: &[String],
) -> Result<(), MemoryError> {
    if fact_ids.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for fact_id in fact_ids {
        delete_fact_from_fts(&tx, fact_id)?;
    }
    tx.commit()?;
    Ok(())
}

/// Inserts (or replaces) a fact in `memory_fts` and records its rowid in `memory_fact_rowids`
/// inside a single immediate transaction.
pub(crate) fn index_fact_into_fts_tx(
    conn: &mut Connection,
    fact_id: &str,
    scope: &str,
    content: &str,
    tags: &[String],
    skip_prior_delete: bool,
) -> Result<(), MemoryError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    index_fact_into_fts(&tx, fact_id, scope, content, tags, skip_prior_delete)?;
    tx.commit()?;
    Ok(())
}

/// Inserts (or replaces) a fact in `memory_fts` and records its rowid in `memory_fact_rowids`.
///
/// Pass `skip_prior_delete = true` during fresh inserts or full rebuilds to avoid redundant lookups.
pub(crate) fn index_fact_into_fts(
    conn: &Connection,
    fact_id: &str,
    scope: &str,
    content: &str,
    tags: &[String],
    skip_prior_delete: bool,
) -> Result<(), MemoryError> {
    let cap = content.len().saturating_mul(2) + tags.iter().map(|t| t.len() + 2).sum::<usize>();
    let mut search_tokens = String::with_capacity(cap);
    tokenize_into_fts(content, &mut search_tokens);
    for tag in tags {
        tokenize_into_fts(tag, &mut search_tokens);
    }
    let tags_json = serde_json::to_string(tags)?;

    if !skip_prior_delete {
        delete_fact_from_fts(conn, fact_id)?;
    }

    let mut ins = conn.prepare_cached(
        "INSERT INTO memory_fts (fact_id, scope, content, tags_json, search_tokens)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    ins.execute(params![fact_id, scope, content, tags_json, search_tokens])?;
    let rowid = conn.last_insert_rowid();

    let mut map_ins = conn.prepare_cached(
        "INSERT INTO memory_fact_rowids (fact_id, fts_rowid)
         VALUES (?1, ?2)
         ON CONFLICT(fact_id) DO UPDATE SET fts_rowid = excluded.fts_rowid",
    )?;
    map_ins.execute(params![fact_id, rowid])?;
    Ok(())
}

/// Upserts a transcript turn in `transcript_fts` in `O(log N)` using `transcript_turn_rowids`
/// inside a single immediate transaction.
pub(crate) fn upsert_transcript_turn_fts(
    conn: &mut Connection,
    session_id: &str,
    turn_index: i64,
    role: &str,
    content: &str,
    timestamp_ms: i64,
) -> Result<(), MemoryError> {
    let mut search_tokens = String::with_capacity(content.len().saturating_mul(2));
    tokenize_into_fts(content, &mut search_tokens);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing_rowid: Option<i64> = {
        let mut stmt = tx.prepare_cached(
            "SELECT fts_rowid FROM transcript_turn_rowids
             WHERE session_id = ?1 AND turn_index = ?2",
        )?;
        stmt.query_row(params![session_id, turn_index], |r| r.get(0))
            .optional()?
    };
    if let Some(rowid) = existing_rowid {
        let mut del_fts = tx.prepare_cached("DELETE FROM transcript_fts WHERE rowid = ?1")?;
        del_fts.execute(params![rowid])?;
    }

    {
        let mut ins = tx.prepare_cached(
            "INSERT INTO transcript_fts (session_id, turn_index, role, content, timestamp_ms, search_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        ins.execute(params![
            session_id,
            turn_index,
            role,
            content,
            timestamp_ms,
            search_tokens
        ])?;
    }
    let rowid = tx.last_insert_rowid();

    {
        let mut map_ins = tx.prepare_cached(
            "INSERT INTO transcript_turn_rowids (session_id, turn_index, fts_rowid)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id, turn_index) DO UPDATE SET fts_rowid = excluded.fts_rowid",
        )?;
        map_ins.execute(params![session_id, turn_index, rowid])?;
    }
    tx.commit()?;
    Ok(())
}

/// Appends lowercased ASCII words and CJK unigrams/bigrams directly into `out`,
/// eliminating per-token `String`/`Vec<String>` allocations.
pub(crate) fn tokenize_into_fts(text: &str, out: &mut String) {
    let mut in_ascii = false;
    let mut cjk: Vec<char> = Vec::new();

    let flush_cjk = |run: &mut Vec<char>, dst: &mut String| {
        if run.is_empty() {
            return;
        }
        for &c in run.iter() {
            if !dst.is_empty() {
                dst.push(' ');
            }
            dst.push(c);
        }
        for pair in run.windows(2) {
            if !dst.is_empty() {
                dst.push(' ');
            }
            dst.push(pair[0]);
            dst.push(pair[1]);
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if !cjk.is_empty() {
                flush_cjk(&mut cjk, out);
            }
            if !in_ascii {
                if !out.is_empty() {
                    out.push(' ');
                }
                in_ascii = true;
            }
            out.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            in_ascii = false;
            cjk.push(ch);
        } else {
            in_ascii = false;
            if !cjk.is_empty() {
                flush_cjk(&mut cjk, out);
            }
        }
    }
    if !cjk.is_empty() {
        flush_cjk(&mut cjk, out);
    }
}

pub(crate) fn build_fts5_query(query: &str) -> String {
    let mut tokens = String::with_capacity(query.len().saturating_mul(2));
    tokenize_into_fts(query, &mut tokens);
    if tokens.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(tokens.len().saturating_mul(2));
    for tok in tokens.split_whitespace() {
        if tok.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(" OR ");
        }
        out.push('"');
        for ch in tok.chars() {
            if ch != '"' {
                out.push(ch);
            }
        }
        out.push('"');
    }
    out
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}
