//! Durable SQLite repository (`FeedStore`) over [`crate::storage::FabushiStateDb`].

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::feed::types::{
    DEFAULT_FEED_BRIEF, FeedActionKind, FeedBrief, FeedEngagement, FeedEngagementKind, FeedError,
    FeedPost, FeedPreviewCard, FeedScheduleState, FeedSourceLink, FeedTasteProfile,
    FeedTriggerKind, RECENT_WINDOW_MS, UpdateFeedPostPatch,
};
use crate::storage::FabushiStateDb;

const SINGLETON_ID: &str = "default";

/// SQLite-backed persistence layer for the Fabushi Editorial Feed.
#[derive(Clone)]
pub struct FeedStore {
    db: Arc<FabushiStateDb>,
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

    pub fn insert_post(&self, post: &FeedPost) -> Result<(), FeedError> {
        let source_links_json = serde_json::to_string(&post.source_links)?;
        let preview_cards_json = serde_json::to_string(&post.preview_cards)?;
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO feed_posts (
                    id, title, body, icon, category, why_shown,
                    source_links_json, preview_cards_json,
                    action_kind, action_label, action_prompt, deadline_at_ms,
                    is_read, is_liked, manual_rank, author_name, trigger_kind,
                    created_at_ms, updated_at_ms, deleted_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8,
                    ?9, ?10, ?11, ?12,
                    ?13, ?14, ?15, ?16, ?17,
                    ?18, ?19, ?20
                 )",
            )?;
            stmt.execute(params![
                post.id,
                post.title,
                post.body,
                post.icon,
                post.category,
                post.why_shown,
                source_links_json,
                preview_cards_json,
                post.action_kind.as_str(),
                post.action_label,
                post.action_prompt,
                post.deadline_at_ms,
                i64::from(post.is_read),
                i64::from(post.is_liked),
                post.manual_rank,
                post.author_name,
                post.trigger_kind.as_str(),
                post.created_at_ms,
                post.updated_at_ms,
                post.deleted_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn get_post(&self, post_id: &str) -> Result<Option<FeedPost>, FeedError> {
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, title, body, icon, category, why_shown,
                        source_links_json, preview_cards_json,
                        action_kind, action_label, action_prompt, deadline_at_ms,
                        is_read, is_liked, manual_rank, author_name, trigger_kind,
                        created_at_ms, updated_at_ms, deleted_at_ms
                 FROM feed_posts
                 WHERE id = ?1 AND deleted_at_ms IS NULL",
            )?;
            let item = stmt.query_row(params![post_id], row_to_post).optional()?;
            Ok(item)
        })?;
        Ok(row)
    }

    pub fn list_active_posts(&self, limit: usize) -> Result<Vec<FeedPost>, FeedError> {
        let sql_limit = i64::try_from(limit.clamp(1, 500)).unwrap_or(200);
        let rows = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, title, body, icon, category, why_shown,
                        source_links_json, preview_cards_json,
                        action_kind, action_label, action_prompt, deadline_at_ms,
                        is_read, is_liked, manual_rank, author_name, trigger_kind,
                        created_at_ms, updated_at_ms, deleted_at_ms
                 FROM feed_posts
                 WHERE deleted_at_ms IS NULL
                 ORDER BY created_at_ms DESC
                 LIMIT ?1",
            )?;
            let mapped = stmt.query_map(params![sql_limit], row_to_post)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    pub fn min_recent_manual_rank(&self, now_ms: i64) -> Result<Option<i64>, FeedError> {
        let cutoff = now_ms.saturating_sub(RECENT_WINDOW_MS);
        let min_val = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT MIN(manual_rank)
                 FROM feed_posts
                 WHERE deleted_at_ms IS NULL
                   AND manual_rank IS NOT NULL
                   AND created_at_ms >= ?1",
            )?;
            let val: Option<i64> = stmt
                .query_row(params![cutoff], |r| r.get::<_, Option<i64>>(0))
                .optional()?
                .flatten();
            Ok(val)
        })?;
        Ok(min_val)
    }

    pub fn update_post(
        &self,
        post_id: &str,
        patch: &UpdateFeedPostPatch,
        now_ms: i64,
    ) -> Result<FeedPost, FeedError> {
        let mut post = self
            .get_post(post_id)?
            .ok_or_else(|| FeedError::NotFound(post_id.to_string()))?;

        if let Some(ref title) = patch.title {
            let clean = title.trim();
            if clean.is_empty() {
                return Err(FeedError::InvalidArgument(
                    "title cannot be empty".to_string(),
                ));
            }
            post.title = clean.to_string();
        }
        if let Some(ref body) = patch.body {
            let clean = body.trim();
            if clean.is_empty() {
                return Err(FeedError::InvalidArgument(
                    "body cannot be empty".to_string(),
                ));
            }
            post.body = clean.to_string();
        }
        if let Some(ref icon) = patch.icon {
            let clean = icon.trim();
            if !clean.is_empty() {
                post.icon = clean.to_string();
            }
        }
        if let Some(ref category) = patch.category {
            let clean = category.trim();
            if !clean.is_empty() {
                post.category = clean.to_string();
            }
        }
        if let Some(ref why) = patch.why_shown {
            post.why_shown = why.trim().to_string();
        }
        if let Some(ref links) = patch.source_links {
            post.source_links = links.clone();
        }
        if let Some(ref cards) = patch.preview_cards {
            post.preview_cards = cards.clone();
        }
        if let Some(kind) = patch.action_kind {
            post.action_kind = kind;
            if patch.action_label.is_none() {
                post.action_label = kind.default_label().to_string();
            }
        }
        if let Some(ref label) = patch.action_label {
            let clean = label.trim();
            if !clean.is_empty() {
                post.action_label = clean.to_string();
            }
        }
        if let Some(ref prompt_opt) = patch.action_prompt {
            post.action_prompt = prompt_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if let Some(deadline_opt) = patch.deadline_at_ms {
            post.deadline_at_ms = deadline_opt;
        }
        if let Some(is_read) = patch.is_read {
            post.is_read = is_read;
        }
        if let Some(is_liked) = patch.is_liked {
            post.is_liked = is_liked;
        }
        if let Some(rank_opt) = patch.manual_rank {
            post.manual_rank = rank_opt;
        }
        post.updated_at_ms = now_ms;

        let source_links_json = serde_json::to_string(&post.source_links)?;
        let preview_cards_json = serde_json::to_string(&post.preview_cards)?;
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE feed_posts SET
                    title = ?2, body = ?3, icon = ?4, category = ?5, why_shown = ?6,
                    source_links_json = ?7, preview_cards_json = ?8,
                    action_kind = ?9, action_label = ?10, action_prompt = ?11, deadline_at_ms = ?12,
                    is_read = ?13, is_liked = ?14, manual_rank = ?15, updated_at_ms = ?16
                 WHERE id = ?1 AND deleted_at_ms IS NULL",
            )?;
            stmt.execute(params![
                post.id,
                post.title,
                post.body,
                post.icon,
                post.category,
                post.why_shown,
                source_links_json,
                preview_cards_json,
                post.action_kind.as_str(),
                post.action_label,
                post.action_prompt,
                post.deadline_at_ms,
                i64::from(post.is_read),
                i64::from(post.is_liked),
                post.manual_rank,
                post.updated_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(post)
    }

    pub fn soft_delete_post(
        &self,
        post_id: &str,
        now_ms: i64,
    ) -> Result<Option<FeedPost>, FeedError> {
        let Some(mut post) = self.get_post(post_id)? else {
            return Ok(None);
        };
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE feed_posts
                 SET deleted_at_ms = ?2, updated_at_ms = ?2
                 WHERE id = ?1 AND deleted_at_ms IS NULL",
            )?;
            stmt.execute(params![post_id, now_ms])?;
            Ok(())
        })?;
        post.deleted_at_ms = Some(now_ms);
        post.updated_at_ms = now_ms;
        Ok(Some(post))
    }

    pub fn set_post_read(
        &self,
        post_id: &str,
        is_read: bool,
        now_ms: i64,
    ) -> Result<FeedPost, FeedError> {
        self.update_post(
            post_id,
            &UpdateFeedPostPatch {
                is_read: Some(is_read),
                ..Default::default()
            },
            now_ms,
        )
    }

    pub fn mark_all_read(&self, now_ms: i64) -> Result<usize, FeedError> {
        let count = self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE feed_posts
                 SET is_read = 1, updated_at_ms = ?1
                 WHERE deleted_at_ms IS NULL AND is_read = 0",
            )?;
            let updated = stmt.execute(params![now_ms])?;
            Ok(updated)
        })?;
        Ok(count)
    }

    pub fn toggle_like(&self, post_id: &str, now_ms: i64) -> Result<(FeedPost, bool), FeedError> {
        let current = self
            .get_post(post_id)?
            .ok_or_else(|| FeedError::NotFound(post_id.to_string()))?;
        let next_liked = !current.is_liked;
        let updated = self.update_post(
            post_id,
            &UpdateFeedPostPatch {
                is_liked: Some(next_liked),
                ..Default::default()
            },
            now_ms,
        )?;
        Ok((updated, next_liked))
    }

    /// Assigns sequential `manual_rank = 1, 2, ...` to `ordered_post_ids` and shifts any
    /// remaining previously-ranked posts sequentially below them so ranks never collide.
    pub fn reorder_posts(
        &self,
        ordered_post_ids: &[String],
        now_ms: i64,
    ) -> Result<usize, FeedError> {
        let mut deduped = Vec::new();
        let mut seen = HashSet::new();
        for raw in ordered_post_ids {
            let id = raw.trim();
            if !id.is_empty() && seen.insert(id.to_string()) {
                deduped.push(id.to_string());
            }
        }
        if deduped.is_empty() {
            return Err(FeedError::InvalidArgument(
                "ordered_post_ids must contain at least one post id".to_string(),
            ));
        }

        let updated = self.db.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut existing_ranked = Vec::new();
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT id FROM feed_posts
                     WHERE deleted_at_ms IS NULL AND manual_rank IS NOT NULL
                     ORDER BY manual_rank ASC, created_at_ms DESC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                for row in rows {
                    existing_ranked.push(row?);
                }
            }

            let mut rank = 1i64;
            let mut touched = 0usize;
            {
                let mut upd = tx.prepare_cached(
                    "UPDATE feed_posts
                     SET manual_rank = ?2, updated_at_ms = ?3
                     WHERE id = ?1 AND deleted_at_ms IS NULL",
                )?;
                for id in &deduped {
                    if upd.execute(params![id, rank, now_ms])? > 0 {
                        rank += 1;
                        touched += 1;
                    }
                }
                for id in existing_ranked {
                    if !seen.contains(&id) {
                        if upd.execute(params![id, rank, now_ms])? > 0 {
                            rank += 1;
                        }
                    }
                }
            }
            tx.commit()?;
            Ok(touched)
        })?;
        Ok(updated)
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
        Ok(row.unwrap_or(FeedTasteProfile {
            id: SINGLETON_ID.to_string(),
            summary_text: String::new(),
            preferred_topics: Vec::new(),
            avoid_topics: Vec::new(),
            reaction_signals: Vec::new(),
            main_chat_signals: Vec::new(),
            activity_score: 0.5,
            updated_at_ms: now_ms,
        }))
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

fn row_to_post(r: &Row<'_>) -> rusqlite::Result<FeedPost> {
    let links_raw: String = r.get(6)?;
    let cards_raw: String = r.get(7)?;
    let action_kind_raw: String = r.get(8)?;
    let is_read_int: i64 = r.get(12)?;
    let is_liked_int: i64 = r.get(13)?;
    let trigger_raw: String = r.get(16)?;

    Ok(FeedPost {
        id: r.get(0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        icon: r.get(3)?,
        category: r.get(4)?,
        why_shown: r.get(5)?,
        source_links: serde_json::from_str::<Vec<FeedSourceLink>>(&links_raw).unwrap_or_default(),
        preview_cards: serde_json::from_str::<Vec<FeedPreviewCard>>(&cards_raw).unwrap_or_default(),
        action_kind: FeedActionKind::parse(&action_kind_raw),
        action_label: r.get(9)?,
        action_prompt: r.get(10)?,
        deadline_at_ms: r.get(11)?,
        is_read: is_read_int != 0,
        is_liked: is_liked_int != 0,
        manual_rank: r.get(14)?,
        author_name: r.get(15)?,
        trigger_kind: FeedTriggerKind::parse(&trigger_raw),
        created_at_ms: r.get(17)?,
        updated_at_ms: r.get(18)?,
        deleted_at_ms: r.get(19)?,
    })
}

/// Collapses runs of whitespace so cosmetic whitespace edits do not falsely trigger generation.
pub(crate) fn normalize_brief_for_diff(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
