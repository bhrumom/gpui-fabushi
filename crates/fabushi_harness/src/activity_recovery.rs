//! Boot crash recovery, active-topic finalization, and live runtime reconciliation for
//! [`BotActivityStore`].
//!
//! Ensures persisted `bot_activity_topics` and `bot_activity_events` never remain stranded
//! in `running` (`正在跟踪`) after active-sleep watches trigger/cancel/timeout, turns are
//! stopped or superseded, workflows finish, or the host process restarts.

use std::collections::HashSet;

use rusqlite::{Connection, TransactionBehavior, params};

use crate::activity::{BotActivityStatus, BotActivityStore, trim_and_cap};
use crate::activity_topics::{
    MAX_TOPIC_SUMMARY_CHARS, MAX_TOPIC_TITLE_CHARS, cap_with_ellipsis, contains_cjk,
};
use crate::storage::StorageError;

/// Strips live background-watch status prefixes (`后台监听中 · `, `Watching in background · `)
/// and cleans raw `tool_call` labels when transitioning a topic out of `Running`.
pub fn sanitize_settled_activity_summary(summary: &str) -> String {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    for (prefix, fallback) in [
        ("后台监听中 · ", "后台监听已结束"),
        ("后台监听中·", "后台监听已结束"),
        ("Watching in background · ", "Background watch finished"),
        ("Watching in background·", "Background watch finished"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let clean = rest.trim();
            return if clean.is_empty() {
                fallback.to_string()
            } else {
                clean.to_string()
            };
        }
    }

    if trimmed == "后台监听中" {
        return "后台监听已结束".to_string();
    }
    if trimmed.eq_ignore_ascii_case("watching in background") {
        return "Background watch finished".to_string();
    }

    if let Some(rest) = trimmed.strip_prefix("已执行 tool_call · ") {
        let clean = rest.trim();
        if !clean.is_empty() {
            return format!("已执行工具 · {clean}");
        }
        return "已执行工具".to_string();
    }
    if trimmed == "已执行 tool_call" {
        return "已执行工具".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("Ran tool_call · ") {
        let clean = rest.trim();
        if !clean.is_empty() {
            return format!("Executed tool · {clean}");
        }
        return "Executed tool".to_string();
    }

    trimmed.to_string()
}

/// Replaces leaked raw internal prompt titles (such as `[REACTIVE_WAKEUP]`) with a concise
/// human-readable title derived from the sanitized topic summary.
pub fn repair_raw_wakeup_topic_title(title: &str, cleaned_summary: &str) -> String {
    let trimmed = title.trim();
    if !trimmed.is_empty() && !trimmed.to_ascii_uppercase().starts_with("[REACTIVE_WAKEUP]") {
        return trimmed.to_string();
    }

    let candidate_raw = cleaned_summary
        .trim()
        .strip_prefix("已执行工具 · ")
        .or_else(|| cleaned_summary.trim().strip_prefix("已执行 tool_call · "))
        .or_else(|| cleaned_summary.trim().strip_prefix("Executed tool · "))
        .or_else(|| cleaned_summary.trim().strip_prefix("Ran tool_call · "))
        .unwrap_or(cleaned_summary.trim())
        .trim();

    if candidate_raw.is_empty()
        || candidate_raw == "后台监听已结束"
        || candidate_raw == "已执行工具"
    {
        return "后台任务跟进".to_string();
    }
    if candidate_raw.eq_ignore_ascii_case("background watch finished")
        || candidate_raw.eq_ignore_ascii_case("executed tool")
    {
        return "Background task follow-up".to_string();
    }

    if let Some(url_part) = candidate_raw
        .strip_prefix("URL:")
        .or_else(|| candidate_raw.strip_prefix("url:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(host) = extract_host_from_url(url_part) {
            return format!("网页任务跟进 · {host}");
        }
        return "网页任务跟进".to_string();
    }
    if candidate_raw.starts_with("http://") || candidate_raw.starts_with("https://") {
        if let Some(host) = extract_host_from_url(candidate_raw) {
            return format!("网页任务跟进 · {host}");
        }
        return "网页任务跟进".to_string();
    }

    let max_chars = if contains_cjk(candidate_raw) { 30 } else { 54 };
    cap_with_ellipsis(candidate_raw, max_chars)
}

fn extract_host_from_url(raw: &str) -> Option<String> {
    let after_scheme = raw
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))?;
    let host_port = after_scheme.split(['/', '?', '#']).next()?.trim();
    let host = host_port
        .rsplit('@')
        .next()
        .unwrap_or(host_port)
        .split(':')
        .next()
        .unwrap_or("")
        .trim();
    (!host.is_empty()).then(|| host.to_string())
}

fn resolve_settled_status_for_topic(
    conn: &Connection,
    topic_id: &str,
    current_status: &str,
) -> &'static str {
    if current_status != "running" {
        if current_status == "paused" && topic_id.starts_with("turn:") {
            return "completed";
        }
        return match current_status {
            "failed" => "failed",
            "paused" => "paused",
            _ => "completed",
        };
    }

    if let Some(run_id) = topic_id.strip_prefix("wfrun:").filter(|s| !s.trim().is_empty()) {
        if let Ok(run_status) = conn.query_row(
            "SELECT status FROM workflow_runs WHERE run_id = ?1",
            params![run_id],
            |r| r.get::<_, String>(0),
        ) {
            let low = run_status.trim().to_ascii_lowercase();
            if matches!(low.as_str(), "failed" | "error" | "interrupted_recovered" | "timeout") {
                return "failed";
            }
            if low.starts_with("paused") {
                return "paused";
            }
        }
    }

    "completed"
}

impl BotActivityStore {
    /// Recovers stale `running` (and orphaned in-memory `turn:*` `paused`) activity topics and
    /// `running` step events left behind by a previous process or unclean shutdown, while also
    /// repairing leaked `[REACTIVE_WAKEUP]` titles and `后台监听中 · ` summaries.
    ///
    /// Preserves original `updated_at_ms` timestamps so historical topics remain in their original
    /// date buckets, and preserves durable `wfrun:*` `paused` checkpoints.
    pub fn recover_stale_on_boot(&self) -> Result<usize, StorageError> {
        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let candidates: Vec<(String, String, String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT topic_id, bot_id, title, summary, status
                     FROM bot_activity_topics
                     WHERE status = 'running'
                        OR (status = 'paused' AND topic_id LIKE 'turn:%')
                        OR upper(title) LIKE '[REACTIVE_WAKEUP]%'
                        OR summary LIKE '已执行 tool_call%'",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?;
                rows.collect::<Result<Vec<_>, _>>()?
            };

            let mut updated_count = 0usize;
            {
                let mut update_topic = tx.prepare_cached(
                    "UPDATE bot_activity_topics
                     SET title = ?1, summary = ?2, status = ?3
                     WHERE topic_id = ?4 AND bot_id = ?5",
                )?;
                let mut update_steps = tx.prepare_cached(
                    "UPDATE bot_activity_events
                     SET status = ?1
                     WHERE bot_id = ?2 AND topic_id = ?3 AND status = 'running'",
                )?;

                for (topic_id, bot_id, title, summary, status) in candidates {
                    let next_status = resolve_settled_status_for_topic(&tx, &topic_id, &status);
                    let next_summary = trim_and_cap(
                        &sanitize_settled_activity_summary(&summary),
                        MAX_TOPIC_SUMMARY_CHARS,
                    );
                    let next_title = trim_and_cap(
                        &repair_raw_wakeup_topic_title(&title, &next_summary),
                        MAX_TOPIC_TITLE_CHARS,
                    );
                    if next_status != status || next_summary != summary || next_title != title {
                        updated_count += update_topic.execute(params![
                            next_title,
                            next_summary,
                            next_status,
                            topic_id,
                            bot_id,
                        ])?;
                    }
                    if status == "running" {
                        let step_status = if next_status == "failed" {
                            "failed"
                        } else {
                            "completed"
                        };
                        updated_count += update_steps.execute(params![step_status, bot_id, topic_id])?;
                    }
                }
            }

            let recovered_events = tx.execute(
                "UPDATE bot_activity_events
                 SET status = 'completed'
                 WHERE status = 'running'",
                [],
            )?;
            tx.commit()?;
            Ok(updated_count + recovered_events)
        })
    }

    /// Transitions a topic from `Running` or `Paused` into `final_status` without clobbering
    /// topics that already reached a terminal state (`Completed` / `Failed`).
    ///
    /// Automatically strips stale `后台监听中 · ` summary prefixes if `summary_override` is `None`
    /// and settles any dangling `running` step events belonging to `(bot_id, topic_id)`.
    pub fn finalize_topic_if_active(
        &self,
        bot_id: &str,
        topic_id: &str,
        final_status: BotActivityStatus,
        summary_override: Option<&str>,
        updated_at_ms: i64,
    ) -> Result<bool, StorageError> {
        let bot_id = bot_id.trim();
        let topic_id = topic_id.trim();
        if bot_id.is_empty() || topic_id.is_empty() {
            return Ok(false);
        }

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<(String, String, String)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT title, summary, status
                     FROM bot_activity_topics
                     WHERE bot_id = ?1 AND topic_id = ?2",
                )?;
                match stmt.query_row(params![bot_id, topic_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                }) {
                    Ok(row) => Some(row),
                    Err(rusqlite::Error::QueryReturnedNoRows) => None,
                    Err(err) => return Err(err.into()),
                }
            };

            let Some((title, summary, status)) = existing else {
                tx.commit()?;
                return Ok(false);
            };
            if status != "running" && status != "paused" {
                tx.commit()?;
                return Ok(false);
            }

            let next_summary = match summary_override.map(str::trim).filter(|s| !s.is_empty()) {
                Some(custom) => trim_and_cap(custom, MAX_TOPIC_SUMMARY_CHARS),
                None => trim_and_cap(
                    &sanitize_settled_activity_summary(&summary),
                    MAX_TOPIC_SUMMARY_CHARS,
                ),
            };
            let next_title = trim_and_cap(
                &repair_raw_wakeup_topic_title(&title, &next_summary),
                MAX_TOPIC_TITLE_CHARS,
            );
            let next_status = final_status.as_str();

            tx.execute(
                "UPDATE bot_activity_topics
                 SET title = ?1,
                     summary = ?2,
                     status = ?3,
                     updated_at_ms = MAX(updated_at_ms, ?4)
                 WHERE bot_id = ?5 AND topic_id = ?6",
                params![
                    next_title,
                    next_summary,
                    next_status,
                    updated_at_ms,
                    bot_id,
                    topic_id,
                ],
            )?;

            let step_status = if final_status == BotActivityStatus::Failed {
                "failed"
            } else {
                "completed"
            };
            tx.execute(
                "UPDATE bot_activity_events
                 SET status = ?1
                 WHERE bot_id = ?2 AND topic_id = ?3 AND status = 'running'",
                params![step_status, bot_id, topic_id],
            )?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Reconciles persisted `running` activity topics for `bot_id` against the authoritative set of
    /// live in-process topic IDs (`live_topic_ids`: active chat turns + active background watches +
    /// active workflow runs).
    ///
    /// Uses a read-only fast path so steady-state UI refreshes incur zero SQLite write contention.
    pub fn reconcile_bot_running_topics(
        &self,
        bot_id: &str,
        live_topic_ids: &HashSet<String>,
    ) -> Result<usize, StorageError> {
        let bot_id = bot_id.trim();
        if bot_id.is_empty() {
            return Ok(0);
        }

        let stale_ids: Vec<String> = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT topic_id
                 FROM bot_activity_topics
                 WHERE bot_id = ?1 AND status = 'running'",
            )?;
            let rows = stmt.query_map(params![bot_id], |r| r.get::<_, String>(0))?;
            let mut stale = Vec::new();
            for row in rows {
                let tid = row?;
                if !live_topic_ids.contains(&tid) {
                    stale.push(tid);
                }
            }
            Ok(stale)
        })?;

        if stale_ids.is_empty() {
            return Ok(0);
        }

        self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut reconciled = 0usize;
            {
                let mut select_topic = tx.prepare_cached(
                    "SELECT title, summary, status
                     FROM bot_activity_topics
                     WHERE bot_id = ?1 AND topic_id = ?2",
                )?;
                let mut update_topic = tx.prepare_cached(
                    "UPDATE bot_activity_topics
                     SET title = ?1, summary = ?2, status = ?3
                     WHERE bot_id = ?4 AND topic_id = ?5",
                )?;
                let mut update_steps = tx.prepare_cached(
                    "UPDATE bot_activity_events
                     SET status = ?1
                     WHERE bot_id = ?2 AND topic_id = ?3 AND status = 'running'",
                )?;

                for tid in &stale_ids {
                    if live_topic_ids.contains(tid) {
                        continue;
                    }
                    let row = match select_topic.query_row(params![bot_id, tid], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    }) {
                        Ok(r) => r,
                        Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                        Err(err) => return Err(err.into()),
                    };
                    let (title, summary, status) = row;
                    if status != "running" {
                        continue;
                    }
                    let next_status = resolve_settled_status_for_topic(&tx, tid, &status);
                    let next_summary = trim_and_cap(
                        &sanitize_settled_activity_summary(&summary),
                        MAX_TOPIC_SUMMARY_CHARS,
                    );
                    let next_title = trim_and_cap(
                        &repair_raw_wakeup_topic_title(&title, &next_summary),
                        MAX_TOPIC_TITLE_CHARS,
                    );
                    reconciled += update_topic.execute(params![
                        next_title,
                        next_summary,
                        next_status,
                        bot_id,
                        tid,
                    ])?;
                    let step_status = if next_status == "failed" {
                        "failed"
                    } else {
                        "completed"
                    };
                    let _ = update_steps.execute(params![step_status, bot_id, tid])?;
                }
            }
            tx.commit()?;
            Ok(reconciled)
        })
    }
}
