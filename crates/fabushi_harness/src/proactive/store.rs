//! Durable SQLite repository (`ProactiveStore`) for `proactive_commitments`.
//!
//! Surfaced-log dedup/feedback, daily budget ledger, check-run telemetry, and TTL pruning
//! live in sibling [`crate::proactive::store_ledger`].

use std::sync::Arc;

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::proactive::schema::recover_stale_evaluating_on_conn;
use crate::proactive::types::{
    CommitmentKind, CommitmentStatus, OccurrenceKind, ProactiveCommitment, ProactiveError,
    Tier0ProbeKind, Tier0ProbeSpec,
};
use crate::storage::FabushiStateDb;

const COMMITMENT_COLS: &str = "\
    id, bot_id, chat_id, title, goal, kind, occurrence, status, priority, \
    probe_kind, probe_target, probe_expected_pattern, probe_interval_secs, \
    next_check_at_ms, expires_at_ms, last_checked_at_ms, last_seen_fingerprint, \
    last_summary, scratch_json, evidence_refs_json, coalesce_key, \
    check_count, max_checks, backoff_step, consecutive_failures, \
    created_at_ms, updated_at_ms";

/// Raw per-bot daily ledger row persisted in `proactive_budget_ledger`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BudgetLedgerRow {
    pub bot_id: String,
    pub day_key: String,
    pub tokens_used: u64,
    pub chat_nudges_used: u32,
    pub moments_used: u32,
    pub tier0_checks: u32,
    pub tier2_llm_wakes: u32,
    pub last_chat_nudge_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

/// Thread-safe SQLite repository backed by the single [`FabushiStateDb`].
#[derive(Clone)]
pub struct ProactiveStore {
    db: Arc<FabushiStateDb>,
}

impl ProactiveStore {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self { db }
    }

    pub fn db(&self) -> &Arc<FabushiStateDb> {
        &self.db
    }

    /// Inserts a new [`ProactiveCommitment`] row atomically.
    pub fn create_commitment(
        &self,
        commitment: &ProactiveCommitment,
    ) -> Result<ProactiveCommitment, ProactiveError> {
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO proactive_commitments (
                    id, bot_id, chat_id, title, goal, kind, occurrence, status, priority,
                    probe_kind, probe_target, probe_expected_pattern, probe_interval_secs,
                    next_check_at_ms, expires_at_ms, last_checked_at_ms, last_seen_fingerprint,
                    last_summary, scratch_json, evidence_refs_json, coalesce_key,
                    check_count, max_checks, backoff_step, consecutive_failures,
                    created_at_ms, updated_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17,
                    ?18, ?19, ?20, ?21,
                    ?22, ?23, ?24, ?25,
                    ?26, ?27
                 )",
            )?;
            stmt.execute(params![
                commitment.id,
                commitment.bot_id,
                commitment.chat_id,
                commitment.title,
                commitment.goal,
                commitment.kind.as_str(),
                commitment.occurrence.as_str(),
                commitment.status.as_str(),
                i64::from(commitment.priority),
                commitment.probe.kind.as_str(),
                commitment.probe.target,
                commitment.probe.expected_pattern,
                i64::try_from(commitment.probe.interval_secs).unwrap_or(300),
                commitment.next_check_at_ms,
                commitment.expires_at_ms,
                commitment.last_checked_at_ms,
                commitment.last_seen_fingerprint,
                commitment.last_summary,
                commitment.scratch_json,
                commitment.evidence_refs_json,
                commitment.coalesce_key,
                i64::from(commitment.check_count),
                i64::from(commitment.max_checks),
                i64::from(commitment.backoff_step),
                i64::from(commitment.consecutive_failures),
                commitment.created_at_ms,
                commitment.updated_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(commitment.clone())
    }

    /// Loads a single commitment by `id`.
    pub fn get_commitment(&self, id: &str) -> Result<Option<ProactiveCommitment>, ProactiveError> {
        let sql = format!("SELECT {COMMITMENT_COLS} FROM proactive_commitments WHERE id = ?1");
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let item = stmt.query_row(params![id], row_to_commitment).optional()?;
            Ok(item)
        })?;
        Ok(row)
    }

    /// Lists commitments optionally filtered by `bot_id`, with optional terminal rows included.
    pub fn list_commitments(
        &self,
        bot_id: Option<&str>,
        include_closed: bool,
        limit: usize,
    ) -> Result<Vec<ProactiveCommitment>, ProactiveError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit.min(200)).unwrap_or(200);
        let status_clause = if include_closed {
            "1 = 1"
        } else {
            "status IN ('scheduled', 'watching', 'evaluating', 'waiting_user', 'snoozed')"
        };
        let bot_filter = bot_id.map(str::trim).filter(|s| !s.is_empty());
        let rows = self.db.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(bid) = bot_filter {
                let sql = format!(
                    "SELECT {COMMITMENT_COLS}
                     FROM proactive_commitments
                     WHERE bot_id = ?1 AND {status_clause}
                     ORDER BY priority DESC, next_check_at_ms ASC
                     LIMIT ?2"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mapped = stmt.query_map(params![bid, lim], row_to_commitment)?;
                for item in mapped {
                    out.push(item?);
                }
            } else {
                let sql = format!(
                    "SELECT {COMMITMENT_COLS}
                     FROM proactive_commitments
                     WHERE {status_clause}
                     ORDER BY priority DESC, next_check_at_ms ASC
                     LIMIT ?1"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mapped = stmt.query_map(params![lim], row_to_commitment)?;
                for item in mapped {
                    out.push(item?);
                }
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    /// Returns `(active_commitments, waiting_user_commitments)` for `bot_id`.
    pub fn count_active_commitments(&self, bot_id: &str) -> Result<(u32, u32), ProactiveError> {
        let counts = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT
                    COALESCE(SUM(CASE WHEN status IN ('scheduled', 'watching', 'evaluating', 'waiting_user', 'snoozed') THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'waiting_user' THEN 1 ELSE 0 END), 0)
                 FROM proactive_commitments
                 WHERE bot_id = ?1",
            )?;
            let (active, waiting): (i64, i64) = stmt.query_row(params![bot_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?;
            Ok((active.max(0) as u32, waiting.max(0) as u32))
        })?;
        Ok(counts)
    }

    /// Lists due commitments (`scheduled`, `watching`, or `snoozed` with `next_check_at_ms <= now_ms`).
    pub fn list_due_commitments(
        &self,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<ProactiveCommitment>, ProactiveError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit.min(64)).unwrap_or(64);
        let sql = format!(
            "SELECT {COMMITMENT_COLS}
             FROM proactive_commitments
             WHERE status IN ('scheduled', 'watching', 'snoozed')
               AND next_check_at_ms <= ?1
             ORDER BY priority DESC, next_check_at_ms ASC
             LIMIT ?2"
        );
        let rows = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let mapped = stmt.query_map(params![now_ms, lim], row_to_commitment)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    /// Returns the earliest `next_check_at_ms` across all schedulable commitments.
    pub fn earliest_next_check_ms(&self) -> Result<Option<i64>, ProactiveError> {
        let next = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT MIN(next_check_at_ms)
                 FROM proactive_commitments
                 WHERE status IN ('scheduled', 'watching', 'snoozed')",
            )?;
            let val: Option<i64> = stmt
                .query_row([], |r| r.get::<_, Option<i64>>(0))
                .optional()?
                .flatten();
            Ok(val)
        })?;
        Ok(next)
    }

    /// Persists updated mutable fields on an existing commitment (preserving immutable `goal`).
    pub fn update_commitment(
        &self,
        commitment: &ProactiveCommitment,
    ) -> Result<ProactiveCommitment, ProactiveError> {
        let affected = self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE proactive_commitments SET
                    chat_id = ?2, title = ?3, status = ?4, priority = ?5,
                    probe_kind = ?6, probe_target = ?7, probe_expected_pattern = ?8,
                    probe_interval_secs = ?9, next_check_at_ms = ?10, expires_at_ms = ?11,
                    last_checked_at_ms = ?12, last_seen_fingerprint = ?13, last_summary = ?14,
                    scratch_json = ?15, evidence_refs_json = ?16, coalesce_key = ?17,
                    check_count = ?18, max_checks = ?19, backoff_step = ?20,
                    consecutive_failures = ?21, updated_at_ms = ?22
                 WHERE id = ?1",
            )?;
            let n = stmt.execute(params![
                commitment.id,
                commitment.chat_id,
                commitment.title,
                commitment.status.as_str(),
                i64::from(commitment.priority),
                commitment.probe.kind.as_str(),
                commitment.probe.target,
                commitment.probe.expected_pattern,
                i64::try_from(commitment.probe.interval_secs).unwrap_or(300),
                commitment.next_check_at_ms,
                commitment.expires_at_ms,
                commitment.last_checked_at_ms,
                commitment.last_seen_fingerprint,
                commitment.last_summary,
                commitment.scratch_json,
                commitment.evidence_refs_json,
                commitment.coalesce_key,
                i64::from(commitment.check_count),
                i64::from(commitment.max_checks),
                i64::from(commitment.backoff_step),
                i64::from(commitment.consecutive_failures),
                commitment.updated_at_ms,
            ])?;
            Ok(n)
        })?;
        if affected == 0 {
            return Err(ProactiveError::NotFound(commitment.id.clone()));
        }
        Ok(commitment.clone())
    }

    /// Transitions a commitment's status with optional optimistic `expected_from` guard.
    pub fn transition_status(
        &self,
        id: &str,
        expected_from: Option<CommitmentStatus>,
        next_status: CommitmentStatus,
        now_ms: i64,
    ) -> Result<bool, ProactiveError> {
        let affected = self.db.with_conn_mut(|conn| {
            let n = if let Some(expected) = expected_from {
                let mut stmt = conn.prepare_cached(
                    "UPDATE proactive_commitments
                     SET status = ?2, updated_at_ms = ?3
                     WHERE id = ?1 AND status = ?4",
                )?;
                stmt.execute(params![id, next_status.as_str(), now_ms, expected.as_str()])?
            } else {
                let mut stmt = conn.prepare_cached(
                    "UPDATE proactive_commitments
                     SET status = ?2, updated_at_ms = ?3
                     WHERE id = ?1",
                )?;
                stmt.execute(params![id, next_status.as_str(), now_ms])?
            };
            Ok(n)
        })?;
        Ok(affected > 0)
    }

    /// Pro-Memory atomic one-shot retirement: transitions an active `once` commitment to `resolved`
    /// inside an `IMMEDIATE` transaction and returns `true` strictly once.
    pub fn atomic_retire_once(&self, id: &str, now_ms: i64) -> Result<bool, ProactiveError> {
        let affected = self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let n = tx.execute(
                "UPDATE proactive_commitments
                 SET status = 'resolved', updated_at_ms = ?2
                 WHERE id = ?1
                   AND occurrence = 'once'
                   AND status NOT IN ('resolved', 'auto_expired', 'cancelled', 'failed')",
                params![id, now_ms],
            )?;
            tx.commit()?;
            Ok(n)
        })?;
        Ok(affected == 1)
    }

    /// Snoozes an active commitment by `duration_secs` (minimum 60s) and returns the updated row.
    pub fn snooze_commitment(
        &self,
        id: &str,
        duration_secs: u64,
        now_ms: i64,
    ) -> Result<Option<ProactiveCommitment>, ProactiveError> {
        let delta_ms = i64::try_from(duration_secs.max(60))
            .unwrap_or(3_600)
            .saturating_mul(1_000);
        let next_ms = now_ms.saturating_add(delta_ms);
        let affected = self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE proactive_commitments
                 SET status = 'snoozed', next_check_at_ms = ?2, backoff_step = 0, updated_at_ms = ?3
                 WHERE id = ?1
                   AND status IN ('scheduled', 'watching', 'waiting_user', 'snoozed')",
            )?;
            let n = stmt.execute(params![id, next_ms, now_ms])?;
            Ok(n)
        })?;
        if affected == 0 {
            return Ok(None);
        }
        self.get_commitment(id)
    }

    /// Cancels a commitment cleanly and returns the updated row.
    pub fn cancel_commitment(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<Option<ProactiveCommitment>, ProactiveError> {
        let affected = self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE proactive_commitments
                 SET status = 'cancelled', updated_at_ms = ?2
                 WHERE id = ?1 AND status != 'cancelled'",
            )?;
            let n = stmt.execute(params![id, now_ms])?;
            Ok(n)
        })?;
        if affected == 0 {
            return self.get_commitment(id);
        }
        self.get_commitment(id)
    }

    /// Recovers stale `evaluating` commitments back to `scheduled` (startup crash recovery).
    pub fn recover_stale_evaluating(&self, now_ms: i64) -> Result<usize, ProactiveError> {
        let count = self
            .db
            .with_conn_mut(|conn| recover_stale_evaluating_on_conn(conn, now_ms))?;
        Ok(count)
    }

    /// Lists commitments resolved since `since_ms` (used by sleep-time dreaming consolidation).
    pub fn list_recently_resolved_commitments(
        &self,
        bot_id: Option<&str>,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<ProactiveCommitment>, ProactiveError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit.min(50)).unwrap_or(50);
        let bot_filter = bot_id.map(str::trim).filter(|s| !s.is_empty());
        let rows = self.db.with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(bid) = bot_filter {
                let sql = format!(
                    "SELECT {COMMITMENT_COLS}
                     FROM proactive_commitments
                     WHERE bot_id = ?1 AND status = 'resolved' AND updated_at_ms >= ?2
                     ORDER BY updated_at_ms DESC
                     LIMIT ?3"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mapped = stmt.query_map(params![bid, since_ms, lim], row_to_commitment)?;
                for item in mapped {
                    out.push(item?);
                }
            } else {
                let sql = format!(
                    "SELECT {COMMITMENT_COLS}
                     FROM proactive_commitments
                     WHERE status = 'resolved' AND updated_at_ms >= ?1
                     ORDER BY updated_at_ms DESC
                     LIMIT ?2"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mapped = stmt.query_map(params![since_ms, lim], row_to_commitment)?;
                for item in mapped {
                    out.push(item?);
                }
            }
            Ok(out)
        })?;
        Ok(rows)
    }
}

fn row_to_commitment(r: &Row<'_>) -> rusqlite::Result<ProactiveCommitment> {
    let kind_raw: String = r.get(5)?;
    let occ_raw: String = r.get(6)?;
    let status_raw: String = r.get(7)?;
    let priority_int: i64 = r.get(8)?;
    let probe_kind_raw: String = r.get(9)?;
    let interval_int: i64 = r.get(12)?;
    let check_count_int: i64 = r.get(21)?;
    let max_checks_int: i64 = r.get(22)?;
    let backoff_int: i64 = r.get(23)?;
    let failures_int: i64 = r.get(24)?;

    Ok(ProactiveCommitment {
        id: r.get(0)?,
        bot_id: r.get(1)?,
        chat_id: r.get(2)?,
        title: r.get(3)?,
        goal: r.get(4)?,
        kind: CommitmentKind::parse(&kind_raw),
        occurrence: OccurrenceKind::parse(&occ_raw),
        status: CommitmentStatus::parse(&status_raw),
        priority: priority_int.clamp(1, 5) as u8,
        probe: Tier0ProbeSpec {
            kind: Tier0ProbeKind::parse(&probe_kind_raw),
            target: r.get(10)?,
            expected_pattern: r.get(11)?,
            interval_secs: interval_int.max(0) as u64,
        },
        next_check_at_ms: r.get(13)?,
        expires_at_ms: r.get(14)?,
        last_checked_at_ms: r.get(15)?,
        last_seen_fingerprint: r.get(16)?,
        last_summary: r.get(17)?,
        scratch_json: r.get(18)?,
        evidence_refs_json: r.get(19)?,
        coalesce_key: r.get(20)?,
        check_count: check_count_int.max(0) as u32,
        max_checks: max_checks_int.max(1) as u32,
        backoff_step: backoff_int.max(0) as u32,
        consecutive_failures: failures_int.max(0) as u32,
        created_at_ms: r.get(25)?,
        updated_at_ms: r.get(26)?,
    })
}
