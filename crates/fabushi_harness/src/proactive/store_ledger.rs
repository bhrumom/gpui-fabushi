//! Surfaced-log deduplication/feedback, daily budget ledger, check-run telemetry, and TTL pruning
//! methods on [`crate::proactive::store::ProactiveStore`].

use rusqlite::{Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::proactive::store::{BudgetLedgerRow, ProactiveStore};
use crate::proactive::types::{
    DeliveryChannel, ProactiveCheckRun, ProactiveError, ProactiveFeedbackKind,
};

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const MAX_CHECK_RUNS_PER_BOT: i64 = 300;
const DEFAULT_SUPPRESS_DAYS: u32 = 7;

impl ProactiveStore {
    /// Returns `true` if `dedup_hash` was already surfaced for `bot_id` since `since_ms`.
    pub fn has_active_surfaced_hash(
        &self,
        bot_id: &str,
        dedup_hash: &str,
        since_ms: i64,
    ) -> Result<bool, ProactiveError> {
        let exists = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT EXISTS(
                    SELECT 1 FROM proactive_surfaced_log
                    WHERE bot_id = ?1 AND dedup_hash = ?2 AND surfaced_at_ms >= ?3
                 )",
            )?;
            let found: bool = stmt.query_row(params![bot_id, dedup_hash, since_ms], |r| r.get(0))?;
            Ok(found)
        })?;
        Ok(exists)
    }

    /// Returns `true` if `category_key` has an unexpired negative-feedback suppression for `bot_id`.
    pub fn is_category_suppressed(
        &self,
        bot_id: &str,
        category_key: &str,
        now_ms: i64,
    ) -> Result<bool, ProactiveError> {
        let key = category_key.trim();
        if key.is_empty() {
            return Ok(false);
        }
        let suppressed = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT EXISTS(
                    SELECT 1 FROM proactive_surfaced_log
                    WHERE bot_id = ?1
                      AND category_key = ?2
                      AND suppression_expires_at_ms IS NOT NULL
                      AND suppression_expires_at_ms > ?3
                 )",
            )?;
            let found: bool = stmt.query_row(params![bot_id, key, now_ms], |r| r.get(0))?;
            Ok(found)
        })?;
        Ok(suppressed)
    }

    /// Records a newly surfaced proactive update into `proactive_surfaced_log`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_surfaced(
        &self,
        bot_id: &str,
        commitment_id: Option<&str>,
        category_key: &str,
        dedup_hash: &str,
        channel: DeliveryChannel,
        summary: &str,
        now_ms: i64,
    ) -> Result<String, ProactiveError> {
        let id = format!("psurf_{}", Uuid::new_v4().simple());
        let trimmed_summary: String = summary.trim().chars().take(400).collect();
        self.db().with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO proactive_surfaced_log (
                    id, bot_id, commitment_id, category_key, dedup_hash,
                    channel, summary, user_feedback, surfaced_at_ms, suppression_expires_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, NULL)",
            )?;
            stmt.execute(params![
                id,
                bot_id,
                commitment_id,
                category_key.trim(),
                dedup_hash,
                channel.as_str(),
                trimmed_summary,
                now_ms,
            ])?;
            Ok(())
        })?;
        Ok(id)
    }

    /// Records explicit user feedback on a surfaced item and installs an **expiring** category
    /// suppression window (default 7 days, broken on urgency 5) when dismissed or muted.
    #[allow(clippy::too_many_arguments)]
    pub fn record_user_feedback(
        &self,
        bot_id: &str,
        commitment_id: Option<&str>,
        dedup_hash: Option<&str>,
        category_key: Option<&str>,
        feedback: ProactiveFeedbackKind,
        suppress_days: Option<u32>,
        now_ms: i64,
    ) -> Result<usize, ProactiveError> {
        let suppression_expires_at_ms = match feedback {
            ProactiveFeedbackKind::Dismissed | ProactiveFeedbackKind::MutedTopic => {
                let days = i64::from(suppress_days.unwrap_or(DEFAULT_SUPPRESS_DAYS).clamp(1, 30));
                Some(now_ms.saturating_add(days.saturating_mul(DAY_MS)))
            }
            ProactiveFeedbackKind::Accepted | ProactiveFeedbackKind::Snoozed => None,
        };
        let affected = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut updated = 0usize;
            if let Some(hash) = dedup_hash.map(str::trim).filter(|s| !s.is_empty()) {
                updated += tx.execute(
                    "UPDATE proactive_surfaced_log
                     SET user_feedback = ?3, suppression_expires_at_ms = ?4
                     WHERE bot_id = ?1 AND dedup_hash = ?2",
                    params![bot_id, hash, feedback.as_str(), suppression_expires_at_ms],
                )?;
            } else if let Some(cid) = commitment_id.map(str::trim).filter(|s| !s.is_empty()) {
                updated += tx.execute(
                    "UPDATE proactive_surfaced_log
                     SET user_feedback = ?3, suppression_expires_at_ms = ?4
                     WHERE bot_id = ?1 AND commitment_id = ?2",
                    params![bot_id, cid, feedback.as_str(), suppression_expires_at_ms],
                )?;
            }
            if updated == 0 {
                let cat = category_key.map(str::trim).unwrap_or_default();
                let id = format!("psurf_{}", Uuid::new_v4().simple());
                let synthetic_hash = dedup_hash
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("fb:{}:{cat}:{now_ms}", feedback.as_str()));
                tx.execute(
                    "INSERT INTO proactive_surfaced_log (
                        id, bot_id, commitment_id, category_key, dedup_hash,
                        channel, summary, user_feedback, surfaced_at_ms, suppression_expires_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'silent', 'user_feedback', ?6, ?7, ?8)",
                    params![
                        id,
                        bot_id,
                        commitment_id,
                        cat,
                        synthetic_hash,
                        feedback.as_str(),
                        now_ms,
                        suppression_expires_at_ms,
                    ],
                )?;
                updated = 1;
            }
            tx.commit()?;
            Ok(updated)
        })?;
        Ok(affected)
    }

    /// Reads (or lazily initializes) the daily budget row for `(bot_id, day_key)`.
    pub fn get_or_init_budget(
        &self,
        bot_id: &str,
        day_key: &str,
        now_ms: i64,
    ) -> Result<BudgetLedgerRow, ProactiveError> {
        let row = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT OR IGNORE INTO proactive_budget_ledger (bot_id, day_key, updated_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![bot_id, day_key, now_ms],
            )?;
            let loaded = tx.query_row(
                "SELECT bot_id, day_key, tokens_used, chat_nudges_used, moments_used,
                        tier0_checks, tier2_llm_wakes, last_chat_nudge_at_ms, updated_at_ms
                 FROM proactive_budget_ledger
                 WHERE bot_id = ?1 AND day_key = ?2",
                params![bot_id, day_key],
                row_to_budget,
            )?;
            tx.commit()?;
            Ok(loaded)
        })?;
        Ok(row)
    }

    /// Increments the deterministic zero-token Tier-0 check counter for `(bot_id, day_key)`.
    pub fn record_tier0_check(
        &self,
        bot_id: &str,
        day_key: &str,
        now_ms: i64,
    ) -> Result<(), ProactiveError> {
        self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO proactive_budget_ledger (bot_id, day_key, tier0_checks, updated_at_ms)
                 VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(bot_id, day_key) DO UPDATE SET
                    tier0_checks = tier0_checks + 1,
                    updated_at_ms = excluded.updated_at_ms",
                params![bot_id, day_key, now_ms],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(())
    }

    /// Atomically verifies caps and increments `(tokens, chat_nudges, moments, tier2_wakes)`.
    #[allow(clippy::too_many_arguments)]
    pub fn try_consume_budget(
        &self,
        bot_id: &str,
        day_key: &str,
        tokens_delta: u64,
        tokens_cap: u64,
        chat_delta: u32,
        chat_cap: u32,
        moments_delta: u32,
        moments_cap: u32,
        tier2_delta: u32,
        now_ms: i64,
    ) -> Result<bool, ProactiveError> {
        let ok = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT OR IGNORE INTO proactive_budget_ledger (bot_id, day_key, updated_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![bot_id, day_key, now_ms],
            )?;
            let current = tx.query_row(
                "SELECT bot_id, day_key, tokens_used, chat_nudges_used, moments_used,
                        tier0_checks, tier2_llm_wakes, last_chat_nudge_at_ms, updated_at_ms
                 FROM proactive_budget_ledger
                 WHERE bot_id = ?1 AND day_key = ?2",
                params![bot_id, day_key],
                row_to_budget,
            )?;
            if (tokens_delta > 0 && current.tokens_used.saturating_add(tokens_delta) > tokens_cap)
                || (chat_delta > 0 && current.chat_nudges_used.saturating_add(chat_delta) > chat_cap)
                || (moments_delta > 0 && current.moments_used.saturating_add(moments_delta) > moments_cap)
            {
                return Ok(false);
            }
            let next_tokens = current.tokens_used.saturating_add(tokens_delta);
            let next_chat = current.chat_nudges_used.saturating_add(chat_delta);
            let next_moments = current.moments_used.saturating_add(moments_delta);
            let next_tier2 = current.tier2_llm_wakes.saturating_add(tier2_delta);
            let next_last_chat = if chat_delta > 0 {
                Some(now_ms)
            } else {
                current.last_chat_nudge_at_ms
            };
            tx.execute(
                "UPDATE proactive_budget_ledger
                 SET tokens_used = ?3,
                     chat_nudges_used = ?4,
                     moments_used = ?5,
                     tier2_llm_wakes = ?6,
                     last_chat_nudge_at_ms = ?7,
                     updated_at_ms = ?8
                 WHERE bot_id = ?1 AND day_key = ?2",
                params![
                    bot_id,
                    day_key,
                    i64::try_from(next_tokens).unwrap_or(i64::MAX),
                    i64::from(next_chat),
                    i64::from(next_moments),
                    i64::from(next_tier2),
                    next_last_chat,
                    now_ms,
                ],
            )?;
            tx.commit()?;
            Ok(true)
        })?;
        Ok(ok)
    }

    /// Accounts actual tokens spent by a completed Tier-2 turn and returns total `tokens_used`.
    pub fn record_tier2_tokens(
        &self,
        bot_id: &str,
        day_key: &str,
        tokens_spent: u64,
        now_ms: i64,
    ) -> Result<u64, ProactiveError> {
        let total = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let spent_i64 = i64::try_from(tokens_spent).unwrap_or(i64::MAX);
            tx.execute(
                "INSERT INTO proactive_budget_ledger (
                    bot_id, day_key, tokens_used, tier2_llm_wakes, updated_at_ms
                 ) VALUES (?1, ?2, ?3, 1, ?4)
                 ON CONFLICT(bot_id, day_key) DO UPDATE SET
                    tokens_used = tokens_used + excluded.tokens_used,
                    tier2_llm_wakes = tier2_llm_wakes + 1,
                    updated_at_ms = excluded.updated_at_ms",
                params![bot_id, day_key, spent_i64, now_ms],
            )?;
            let used: i64 = tx.query_row(
                "SELECT tokens_used FROM proactive_budget_ledger WHERE bot_id = ?1 AND day_key = ?2",
                params![bot_id, day_key],
                |r| r.get(0),
            )?;
            tx.commit()?;
            Ok(used.max(0) as u64)
        })?;
        Ok(total)
    }

    /// Persists a check run telemetry row and retains the newest 300 rows per bot.
    pub fn record_check_run(&self, run: &ProactiveCheckRun) -> Result<(), ProactiveError> {
        self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO proactive_check_runs (
                    id, commitment_id, bot_id, tier_reached, outcome_kind,
                    delivery_channel, tokens_used, duration_ms, detail, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    run.id,
                    run.commitment_id,
                    run.bot_id,
                    i64::from(run.tier_reached),
                    run.outcome_kind,
                    run.delivery_channel.as_str(),
                    i64::try_from(run.tokens_used).unwrap_or(i64::MAX),
                    i64::try_from(run.duration_ms).unwrap_or(i64::MAX),
                    run.detail,
                    run.created_at_ms,
                ],
            )?;
            tx.execute(
                "DELETE FROM proactive_check_runs
                 WHERE bot_id = ?1
                   AND rowid NOT IN (
                       SELECT rowid FROM proactive_check_runs
                       WHERE bot_id = ?1
                       ORDER BY created_at_ms DESC, rowid DESC
                       LIMIT ?2
                   )",
                params![run.bot_id, MAX_CHECK_RUNS_PER_BOT],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(())
    }

    /// Lists newest check runs, optionally filtered by `bot_id`.
    pub fn list_recent_check_runs(
        &self,
        bot_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ProactiveCheckRun>, ProactiveError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lim = i64::try_from(limit.min(200)).unwrap_or(200);
        let bot_filter = bot_id.map(str::trim).filter(|s| !s.is_empty());
        let rows = self.db().with_reader(|conn| {
            let mut out = Vec::new();
            if let Some(bid) = bot_filter {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, commitment_id, bot_id, tier_reached, outcome_kind,
                            delivery_channel, tokens_used, duration_ms, detail, created_at_ms
                     FROM proactive_check_runs
                     WHERE bot_id = ?1
                     ORDER BY created_at_ms DESC, rowid DESC
                     LIMIT ?2",
                )?;
                let mapped = stmt.query_map(params![bid, lim], row_to_check_run)?;
                for item in mapped {
                    out.push(item?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, commitment_id, bot_id, tier_reached, outcome_kind,
                            delivery_channel, tokens_used, duration_ms, detail, created_at_ms
                     FROM proactive_check_runs
                     ORDER BY created_at_ms DESC, rowid DESC
                     LIMIT ?1",
                )?;
                let mapped = stmt.query_map(params![lim], row_to_check_run)?;
                for item in mapped {
                    out.push(item?);
                }
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    /// Expires overdue active commitments (`AutoExpired`) and purges stale surfaced log entries.
    pub fn prune_expired(
        &self,
        now_ms: i64,
        log_retention_days: i64,
    ) -> Result<(u32, u32), ProactiveError> {
        let cutoff_ms = now_ms.saturating_sub(log_retention_days.max(1).saturating_mul(DAY_MS));
        let res = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let expired = tx.execute(
                "UPDATE proactive_commitments
                 SET status = 'auto_expired', updated_at_ms = ?1
                 WHERE status IN ('scheduled', 'watching', 'waiting_user', 'snoozed')
                   AND expires_at_ms IS NOT NULL
                   AND expires_at_ms <= ?1",
                params![now_ms],
            )?;
            let pruned = tx.execute(
                "DELETE FROM proactive_surfaced_log
                 WHERE surfaced_at_ms < ?1
                   AND (suppression_expires_at_ms IS NULL OR suppression_expires_at_ms <= ?2)",
                params![cutoff_ms, now_ms],
            )?;
            tx.commit()?;
            Ok((expired as u32, pruned as u32))
        })?;
        Ok(res)
    }
}

fn row_to_budget(r: &Row<'_>) -> rusqlite::Result<BudgetLedgerRow> {
    Ok(BudgetLedgerRow {
        bot_id: r.get(0)?,
        day_key: r.get(1)?,
        tokens_used: r.get::<_, i64>(2)?.max(0) as u64,
        chat_nudges_used: r.get::<_, i64>(3)?.max(0) as u32,
        moments_used: r.get::<_, i64>(4)?.max(0) as u32,
        tier0_checks: r.get::<_, i64>(5)?.max(0) as u32,
        tier2_llm_wakes: r.get::<_, i64>(6)?.max(0) as u32,
        last_chat_nudge_at_ms: r.get(7)?,
        updated_at_ms: r.get(8)?,
    })
}

fn row_to_check_run(r: &Row<'_>) -> rusqlite::Result<ProactiveCheckRun> {
    let channel_raw: String = r.get(5)?;
    Ok(ProactiveCheckRun {
        id: r.get(0)?,
        commitment_id: r.get(1)?,
        bot_id: r.get(2)?,
        tier_reached: r.get::<_, i64>(3)?.clamp(0, 2) as u8,
        outcome_kind: r.get(4)?,
        delivery_channel: DeliveryChannel::parse(&channel_raw),
        tokens_used: r.get::<_, i64>(6)?.max(0) as u64,
        duration_ms: r.get::<_, i64>(7)?.max(0) as u64,
        detail: r.get(8)?,
        created_at_ms: r.get(9)?,
    })
}
