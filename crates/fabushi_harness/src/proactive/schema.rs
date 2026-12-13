//! SQLite Schema v12 migration and startup crash recovery for the Fabushi Proactive Butler Engine.

use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use crate::storage::StorageError;

/// Idempotent SQLite v12 DDL creating the 4 proactive butler tables and their covering indexes.
pub const PROACTIVE_SCHEMA_V12_SQL: &str = "
CREATE TABLE IF NOT EXISTS proactive_commitments (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    chat_id TEXT,
    title TEXT NOT NULL,
    goal TEXT NOT NULL,
    kind TEXT NOT NULL,
    occurrence TEXT NOT NULL,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 3,
    probe_kind TEXT NOT NULL DEFAULT 'none',
    probe_target TEXT NOT NULL DEFAULT '',
    probe_expected_pattern TEXT,
    probe_interval_secs INTEGER NOT NULL DEFAULT 300,
    next_check_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    last_checked_at_ms INTEGER,
    last_seen_fingerprint TEXT,
    last_summary TEXT,
    scratch_json TEXT NOT NULL DEFAULT '{}',
    evidence_refs_json TEXT NOT NULL DEFAULT '[]',
    coalesce_key TEXT,
    check_count INTEGER NOT NULL DEFAULT 0,
    max_checks INTEGER NOT NULL DEFAULT 24,
    backoff_step INTEGER NOT NULL DEFAULT 0,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_proactive_commitments_due
    ON proactive_commitments(status, next_check_at_ms);
CREATE INDEX IF NOT EXISTS idx_proactive_commitments_bot
    ON proactive_commitments(bot_id, status);

CREATE TABLE IF NOT EXISTS proactive_surfaced_log (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL,
    commitment_id TEXT,
    category_key TEXT NOT NULL DEFAULT '',
    dedup_hash TEXT NOT NULL,
    channel TEXT NOT NULL,
    summary TEXT NOT NULL,
    user_feedback TEXT,
    surfaced_at_ms INTEGER NOT NULL,
    suppression_expires_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_proactive_surfaced_dedup
    ON proactive_surfaced_log(bot_id, dedup_hash);
CREATE INDEX IF NOT EXISTS idx_proactive_surfaced_suppression
    ON proactive_surfaced_log(bot_id, suppression_expires_at_ms);

CREATE TABLE IF NOT EXISTS proactive_budget_ledger (
    bot_id TEXT NOT NULL,
    day_key TEXT NOT NULL,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    chat_nudges_used INTEGER NOT NULL DEFAULT 0,
    moments_used INTEGER NOT NULL DEFAULT 0,
    tier0_checks INTEGER NOT NULL DEFAULT 0,
    tier2_llm_wakes INTEGER NOT NULL DEFAULT 0,
    last_chat_nudge_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (bot_id, day_key)
);

CREATE TABLE IF NOT EXISTS proactive_check_runs (
    id TEXT PRIMARY KEY,
    commitment_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    tier_reached INTEGER NOT NULL DEFAULT 0,
    outcome_kind TEXT NOT NULL,
    delivery_channel TEXT NOT NULL,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    detail TEXT,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_proactive_check_runs_bot_time
    ON proactive_check_runs(bot_id, created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_proactive_check_runs_commitment
    ON proactive_check_runs(commitment_id, created_at_ms DESC);
";

/// Idempotent v11 -> v12 migration creating all proactive butler tables.
pub(crate) fn migrate_v12(tx: &Transaction<'_>) -> Result<(), StorageError> {
    tx.execute_batch(PROACTIVE_SCHEMA_V12_SQL)?;
    Ok(())
}

/// Recovers any commitments left stranded in `evaluating` after an unclean shutdown back to
/// `scheduled` so the reactive scheduler can safely re-evaluate them on next boot.
pub(crate) fn recover_stale_evaluating_on_conn(
    conn: &mut Connection,
    now_ms: i64,
) -> Result<usize, StorageError> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'proactive_commitments')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let recovered = tx.execute(
        "UPDATE proactive_commitments
         SET status = 'scheduled', updated_at_ms = ?1
         WHERE status = 'evaluating'",
        params![now_ms],
    )?;
    tx.commit()?;
    Ok(recovered)
}
