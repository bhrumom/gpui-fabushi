//! Durable SQLite repository (`FeedStore`) over [`crate::storage::FabushiStateDb`].
//!
//! Post CRUD, deduplicated upsert, dismissal, and reordering live in sibling `store_posts.rs`
//! so every module in `fabushi_harness` stays strictly well under the 800-line guardrail.

use std::sync::Arc;

use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::feed::taste::sanitize_taste_profile;
use crate::feed::types::{
    DEFAULT_FEED_BRIEF, FeedBrief, FeedEngagement, FeedEngagementKind, FeedError,
    FeedScheduleState, FeedTasteProfile,
};
use crate::storage::FabushiStateDb;

pub(crate) const SINGLETON_ID: &str = "default";

/// SQLite-backed persistence layer for the Fabushi Proactive Intelligence Feed.
#[derive(Clone)]
pub struct FeedStore {
    pub(crate) db: Arc<FabushiStateDb>,
}

impl FeedStore {
    pub fn new(db: Arc<FabushiStateDb>) -> Self {
        Self { db }
    }

    pub fn db(&self) -> &Arc<FabushiStateDb> {
        &self.db
    }

    pub fn get_brief(&self) -> Result<FeedBrief, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, brief_text, updated_at_ms, updated_by, revision
                 FROM feed_brief WHERE id = ?1",
            )?;
            let item = stmt
                .query_row(params![SINGLETON_ID], |r| {
                    Ok(FeedBrief {
                        id: r.get(0)?,
                        brief_text: r.get(1)?,
                        updated_at_ms: r.get(2)?,
                        updated_by: r.get(3)?,
                        revision: r.get(4)?,
                    })
                })
                .optional()?;
            Ok(item)
        })?;
        Ok(row.unwrap_or_else(|| FeedBrief {
            id: SINGLETON_ID.to_string(),
            brief_text: DEFAULT_FEED_BRIEF.to_string(),
            updated_at_ms: now_ms,
            updated_by: "system".to_string(),
            revision: 1,
        }))
    }

    /// Saves `brief_text` if meaningfully different from the persisted brief.
    /// Returns `(brief, changed)` where `changed == false` for whitespace-only edits.
    pub fn save_brief(
        &self,
        brief_text: &str,
        updated_by: &str,
        now_ms: i64,
    ) -> Result<(FeedBrief, bool), FeedError> {
        let trimmed = brief_text.trim();
        if trimmed.is_empty() {
            return Err(FeedError::InvalidArgument(
                "brief_text cannot be empty".to_string(),
            ));
        }
        let actor = if updated_by.trim().is_empty() {
            "user"
        } else {
            updated_by.trim()
        };

        let result = self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<FeedBrief> = tx
                .query_row(
                    "SELECT id, brief_text, updated_at_ms, updated_by, revision
                     FROM feed_brief WHERE id = ?1",
                    params![SINGLETON_ID],
                    |r| {
                        Ok(FeedBrief {
                            id: r.get(0)?,
                            brief_text: r.get(1)?,
                            updated_at_ms: r.get(2)?,
                            updated_by: r.get(3)?,
                            revision: r.get(4)?,
                        })
                    },
                )
                .optional()?;

            if let Some(current) = existing {
                if normalize_brief_for_diff(&current.brief_text)
                    == normalize_brief_for_diff(trimmed)
                {
                    return Ok((current, false));
                }
                let next_rev = current.revision.saturating_add(1);
                tx.execute(
                    "UPDATE feed_brief
                     SET brief_text = ?2, updated_at_ms = ?3, updated_by = ?4, revision = ?5
                     WHERE id = ?1",
                    params![SINGLETON_ID, trimmed, now_ms, actor, next_rev],
                )?;
                tx.commit()?;
                Ok((
                    FeedBrief {
                        id: SINGLETON_ID.to_string(),
                        brief_text: trimmed.to_string(),
                        updated_at_ms: now_ms,
                        updated_by: actor.to_string(),
                        revision: next_rev,
                    },
                    true,
                ))
            } else {
                tx.execute(
                    "INSERT INTO feed_brief (id, brief_text, updated_at_ms, updated_by, revision)
                     VALUES (?1, ?2, ?3, ?4, 1)",
                    params![SINGLETON_ID, trimmed, now_ms, actor],
                )?;
                tx.commit()?;
                Ok((
                    FeedBrief {
                        id: SINGLETON_ID.to_string(),
                        brief_text: trimmed.to_string(),
                        updated_at_ms: now_ms,
                        updated_by: actor.to_string(),
                        revision: 1,
                    },
                    true,
                ))
            }
        })?;
        Ok(result)
    }

    pub fn record_engagement(
        &self,
        post_id: &str,
        kind: FeedEngagementKind,
        note: Option<&str>,
        now_ms: i64,
    ) -> Result<FeedEngagement, FeedError> {
        let eng = FeedEngagement {
            id: format!("feng_{}", Uuid::new_v4().simple()),
            post_id: post_id.to_string(),
            kind,
            note: note
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(240).collect()),
            created_at_ms: now_ms,
        };
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO feed_engagements (id, post_id, kind, note, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            stmt.execute(params![
                eng.id,
                eng.post_id,
                eng.kind.as_str(),
                eng.note,
                eng.created_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(eng)
    }

    pub fn get_taste_profile(&self) -> Result<FeedTasteProfile, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, summary_text, preferred_topics_json, avoid_topics_json,
                        reaction_signals_json, main_chat_signals_json, activity_score, updated_at_ms
                 FROM feed_taste_profile WHERE id = ?1",
            )?;
            let item = stmt
                .query_row(params![SINGLETON_ID], |r| {
                    let pref_raw: String = r.get(2)?;
                    let avoid_raw: String = r.get(3)?;
                    let react_raw: String = r.get(4)?;
                    let main_raw: String = r.get(5)?;
                    Ok(FeedTasteProfile {
                        id: r.get(0)?,
                        summary_text: r.get(1)?,
                        preferred_topics: serde_json::from_str(&pref_raw).unwrap_or_default(),
                        avoid_topics: serde_json::from_str(&avoid_raw).unwrap_or_default(),
                        reaction_signals: serde_json::from_str(&react_raw).unwrap_or_default(),
                        main_chat_signals: serde_json::from_str(&main_raw).unwrap_or_default(),
                        activity_score: r.get(6)?,
                        updated_at_ms: r.get(7)?,
                    })
                })
                .optional()?;
            Ok(item)
        })?;
        let mut profile = row.unwrap_or(FeedTasteProfile {
            id: SINGLETON_ID.to_string(),
            summary_text: String::new(),
            preferred_topics: Vec::new(),
            avoid_topics: Vec::new(),
            reaction_signals: Vec::new(),
            main_chat_signals: Vec::new(),
            activity_score: 0.5,
            updated_at_ms: now_ms,
        });
        if sanitize_taste_profile(&mut profile) {
            let _ = self.save_taste_profile(&profile);
        }
        Ok(profile)
    }

    pub fn save_taste_profile(&self, profile: &FeedTasteProfile) -> Result<(), FeedError> {
        let pref_json = serde_json::to_string(&profile.preferred_topics)?;
        let avoid_json = serde_json::to_string(&profile.avoid_topics)?;
        let react_json = serde_json::to_string(&profile.reaction_signals)?;
        let main_json = serde_json::to_string(&profile.main_chat_signals)?;
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO feed_taste_profile (
                    id, summary_text, preferred_topics_json, avoid_topics_json,
                    reaction_signals_json, main_chat_signals_json, activity_score, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                    summary_text = excluded.summary_text,
                    preferred_topics_json = excluded.preferred_topics_json,
                    avoid_topics_json = excluded.avoid_topics_json,
                    reaction_signals_json = excluded.reaction_signals_json,
                    main_chat_signals_json = excluded.main_chat_signals_json,
                    activity_score = excluded.activity_score,
                    updated_at_ms = excluded.updated_at_ms",
            )?;
            stmt.execute(params![
                SINGLETON_ID,
                profile.summary_text,
                pref_json,
                avoid_json,
                react_json,
                main_json,
                profile.activity_score,
                profile.updated_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn get_schedule_state(&self) -> Result<FeedScheduleState, FeedError> {
        let now_ms = Utc::now().timestamp_millis();
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, last_run_at_ms, next_run_at_ms, last_window, last_status,
                        last_error, consecutive_empty, activity_score, runs_today, updated_at_ms
                 FROM feed_schedule_state WHERE id = ?1",
            )?;
            let item = stmt
                .query_row(params![SINGLETON_ID], |r| {
                    Ok(FeedScheduleState {
                        id: r.get(0)?,
                        last_run_at_ms: r.get(1)?,
                        next_run_at_ms: r.get(2)?,
                        last_window: r.get(3)?,
                        last_status: r.get(4)?,
                        last_error: r.get(5)?,
                        consecutive_empty: r.get(6)?,
                        activity_score: r.get(7)?,
                        runs_today: r.get(8)?,
                        updated_at_ms: r.get(9)?,
                    })
                })
                .optional()?;
            Ok(item)
        })?;
        Ok(row.unwrap_or(FeedScheduleState {
            id: SINGLETON_ID.to_string(),
            last_run_at_ms: None,
            next_run_at_ms: None,
            last_window: "none".to_string(),
            last_status: "idle".to_string(),
            last_error: None,
            consecutive_empty: 0,
            activity_score: 0.5,
            runs_today: 0,
            updated_at_ms: now_ms,
        }))
    }

    pub fn save_schedule_state(&self, state: &FeedScheduleState) -> Result<(), FeedError> {
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO feed_schedule_state (
                    id, last_run_at_ms, next_run_at_ms, last_window, last_status,
                    last_error, consecutive_empty, activity_score, runs_today, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    last_run_at_ms = excluded.last_run_at_ms,
                    next_run_at_ms = excluded.next_run_at_ms,
                    last_window = excluded.last_window,
                    last_status = excluded.last_status,
                    last_error = excluded.last_error,
                    consecutive_empty = excluded.consecutive_empty,
                    activity_score = excluded.activity_score,
                    runs_today = excluded.runs_today,
                    updated_at_ms = excluded.updated_at_ms",
            )?;
            stmt.execute(params![
                SINGLETON_ID,
                state.last_run_at_ms,
                state.next_run_at_ms,
                state.last_window,
                state.last_status,
                state.last_error,
                state.consecutive_empty,
                state.activity_score,
                state.runs_today,
                state.updated_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(())
    }
}

/// Collapses runs of whitespace so cosmetic whitespace edits do not falsely trigger generation.
pub(crate) fn normalize_brief_for_diff(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
