//! SQLite `feed_posts` CRUD, v6 bot-author/engagement + v7 proactive intelligence column
//! persistence, dismissal, and dedup-key upsert methods on [`FeedStore`].

use std::collections::HashSet;

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::feed::author::{
    apply_update_patch_to_post, increment_reply_count_in_db, row_to_post,
    sync_author_bot_identity_in_db,
};
use crate::feed::store::FeedStore;
use crate::feed::types::{
    FeedAuthorIdentity, FeedError, FeedPost, RECENT_WINDOW_MS, UpdateFeedPostPatch,
};

const POST_SELECT_COLUMNS: &str = "
    id, title, body, icon, category, why_shown,
    source_links_json, preview_cards_json,
    action_kind, action_label, action_prompt, deadline_at_ms,
    is_read, is_liked, manual_rank, author_name, trigger_kind,
    created_at_ms, updated_at_ms, deleted_at_ms,
    author_bot_id, author_agent_id, author_handle,
    author_avatar_shape, author_avatar_color, author_avatar_url,
    is_bookmarked, is_reposted, like_count, reply_count, repost_count,
    signal_kind, severity, icon_kind, attachment_cards_json,
    source_origin, dedup_key, dismissed, target_chat_hint
";

/// Outcome of [`FeedStore::upsert_by_dedup_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsertPostOutcome {
    Created(FeedPost),
    Updated(FeedPost),
    SkippedDismissed,
    SkippedUnchanged,
}

impl FeedStore {
    pub fn insert_post(&self, post: &FeedPost) -> Result<(), FeedError> {
        let source_links_json = serde_json::to_string(&post.source_links)?;
        let preview_cards_json = serde_json::to_string(&post.preview_cards)?;
        let attachment_cards_json = serde_json::to_string(&post.attachment_cards)?;
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO feed_posts (
                    id, title, body, icon, category, why_shown,
                    source_links_json, preview_cards_json,
                    action_kind, action_label, action_prompt, deadline_at_ms,
                    is_read, is_liked, manual_rank, author_name, trigger_kind,
                    created_at_ms, updated_at_ms, deleted_at_ms,
                    author_bot_id, author_agent_id, author_handle,
                    author_avatar_shape, author_avatar_color, author_avatar_url,
                    is_bookmarked, is_reposted, like_count, reply_count, repost_count,
                    signal_kind, severity, icon_kind, attachment_cards_json,
                    source_origin, dedup_key, dismissed, target_chat_hint
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8,
                    ?9, ?10, ?11, ?12,
                    ?13, ?14, ?15, ?16, ?17,
                    ?18, ?19, ?20,
                    ?21, ?22, ?23,
                    ?24, ?25, ?26,
                    ?27, ?28, ?29, ?30, ?31,
                    ?32, ?33, ?34, ?35,
                    ?36, ?37, ?38, ?39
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
                post.author_bot_id,
                post.author_agent_id,
                post.author_handle,
                post.author_avatar_shape,
                post.author_avatar_color,
                post.author_avatar_url,
                i64::from(post.is_bookmarked),
                i64::from(post.is_reposted),
                i64::from(post.like_count),
                i64::from(post.reply_count),
                i64::from(post.repost_count),
                post.signal_kind.as_str(),
                post.severity.as_str(),
                post.icon_kind.as_str(),
                attachment_cards_json,
                post.source_origin,
                post.dedup_key,
                i64::from(post.dismissed),
                post.target_chat_hint,
            ])?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn get_post(&self, post_id: &str) -> Result<Option<FeedPost>, FeedError> {
        let sql = format!(
            "SELECT {POST_SELECT_COLUMNS}
             FROM feed_posts
             WHERE id = ?1 AND deleted_at_ms IS NULL"
        );
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let item = stmt.query_row(params![post_id], row_to_post).optional()?;
            Ok(item)
        })?;
        Ok(row)
    }

    /// Lists visible active posts (excluding both soft-deleted and user-dismissed posts).
    pub fn list_active_posts(&self, limit: usize) -> Result<Vec<FeedPost>, FeedError> {
        let sql_limit = i64::try_from(limit.clamp(1, 500)).unwrap_or(200);
        let sql = format!(
            "SELECT {POST_SELECT_COLUMNS}
             FROM feed_posts
             WHERE deleted_at_ms IS NULL AND dismissed = 0
             ORDER BY created_at_ms DESC
             LIMIT ?1"
        );
        let rows = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let mapped = stmt.query_map(params![sql_limit], row_to_post)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    /// Lists recent non-deleted posts INCLUDING dismissed items so generators never resurrect
    /// a topic or alert the user already dismissed.
    pub fn list_recent_for_dedup(&self, limit: usize) -> Result<Vec<FeedPost>, FeedError> {
        let sql_limit = i64::try_from(limit.clamp(1, 200)).unwrap_or(50);
        let sql = format!(
            "SELECT {POST_SELECT_COLUMNS}
             FROM feed_posts
             WHERE deleted_at_ms IS NULL
             ORDER BY created_at_ms DESC
             LIMIT ?1"
        );
        let rows = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let mapped = stmt.query_map(params![sql_limit], row_to_post)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    /// Finds the newest non-deleted post matching `dedup_key` (including dismissed rows).
    pub fn find_by_dedup_key(&self, dedup_key: &str) -> Result<Option<FeedPost>, FeedError> {
        let key = dedup_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {POST_SELECT_COLUMNS}
             FROM feed_posts
             WHERE deleted_at_ms IS NULL AND dedup_key = ?1
             ORDER BY updated_at_ms DESC
             LIMIT 1"
        );
        let row = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let item = stmt.query_row(params![key], row_to_post).optional()?;
            Ok(item)
        })?;
        Ok(row)
    }

    /// Atomically upserts an operational alert by `dedup_key`, strictly respecting user dismissals
    /// and avoiding no-op updates when the alert's content and severity have not changed.
    pub fn upsert_by_dedup_key(
        &self,
        candidate: &FeedPost,
        now_ms: i64,
    ) -> Result<UpsertPostOutcome, FeedError> {
        let Some(key) = candidate
            .dedup_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            self.insert_post(candidate)?;
            return Ok(UpsertPostOutcome::Created(candidate.clone()));
        };

        if let Some(existing) = self.find_by_dedup_key(key)? {
            if existing.dismissed {
                return Ok(UpsertPostOutcome::SkippedDismissed);
            }
            let unchanged = existing.title == candidate.title
                && existing.body == candidate.body
                && existing.severity == candidate.severity
                && existing.signal_kind == candidate.signal_kind
                && existing.deadline_at_ms == candidate.deadline_at_ms
                && existing.attachment_cards == candidate.attachment_cards
                && existing.source_links == candidate.source_links;
            if unchanged {
                return Ok(UpsertPostOutcome::SkippedUnchanged);
            }
            let escalated = candidate.severity > existing.severity;
            let patch = UpdateFeedPostPatch {
                title: Some(candidate.title.clone()),
                body: Some(candidate.body.clone()),
                icon: Some(candidate.icon.clone()),
                category: Some(candidate.category.clone()),
                why_shown: Some(candidate.why_shown.clone()),
                source_links: Some(candidate.source_links.clone()),
                preview_cards: Some(candidate.preview_cards.clone()),
                action_kind: Some(candidate.action_kind),
                action_label: Some(candidate.action_label.clone()),
                action_prompt: Some(candidate.action_prompt.clone()),
                deadline_at_ms: Some(candidate.deadline_at_ms),
                is_read: escalated.then_some(false),
                is_liked: None,
                is_bookmarked: None,
                is_reposted: None,
                manual_rank: None,
                signal_kind: Some(candidate.signal_kind),
                severity: Some(candidate.severity),
                icon_kind: Some(candidate.icon_kind),
                attachment_cards: Some(candidate.attachment_cards.clone()),
                source_origin: Some(candidate.source_origin.clone()),
                dedup_key: Some(Some(key.to_string())),
                dismissed: None,
                target_chat_hint: Some(candidate.target_chat_hint.clone()),
            };
            let updated = self.update_post(&existing.id, &patch, now_ms)?;
            return Ok(UpsertPostOutcome::Updated(updated));
        }

        self.insert_post(candidate)?;
        Ok(UpsertPostOutcome::Created(candidate.clone()))
    }

    pub fn min_recent_manual_rank(&self, now_ms: i64) -> Result<Option<i64>, FeedError> {
        let cutoff = now_ms.saturating_sub(RECENT_WINDOW_MS);
        let min_val = self.db.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT MIN(manual_rank)
                 FROM feed_posts
                 WHERE deleted_at_ms IS NULL
                   AND dismissed = 0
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

        apply_update_patch_to_post(&mut post, patch, now_ms)?;

        let source_links_json = serde_json::to_string(&post.source_links)?;
        let preview_cards_json = serde_json::to_string(&post.preview_cards)?;
        let attachment_cards_json = serde_json::to_string(&post.attachment_cards)?;
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE feed_posts SET
                    title = ?2, body = ?3, icon = ?4, category = ?5, why_shown = ?6,
                    source_links_json = ?7, preview_cards_json = ?8,
                    action_kind = ?9, action_label = ?10, action_prompt = ?11, deadline_at_ms = ?12,
                    is_read = ?13, is_liked = ?14, is_bookmarked = ?15, is_reposted = ?16,
                    like_count = ?17, repost_count = ?18, manual_rank = ?19, updated_at_ms = ?20,
                    signal_kind = ?21, severity = ?22, icon_kind = ?23, attachment_cards_json = ?24,
                    source_origin = ?25, dedup_key = ?26, dismissed = ?27, target_chat_hint = ?28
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
                i64::from(post.is_bookmarked),
                i64::from(post.is_reposted),
                i64::from(post.like_count),
                i64::from(post.repost_count),
                post.manual_rank,
                post.updated_at_ms,
                post.signal_kind.as_str(),
                post.severity.as_str(),
                post.icon_kind.as_str(),
                attachment_cards_json,
                post.source_origin,
                post.dedup_key,
                i64::from(post.dismissed),
                post.target_chat_hint,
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

    /// Marks `post_id` as dismissed (`dismissed = 1`, `is_read = 1`) without soft-deleting so
    /// `dedup_key` guards continue preventing resurrection.
    pub fn dismiss_post(&self, post_id: &str, now_ms: i64) -> Result<Option<FeedPost>, FeedError> {
        let Some(mut post) = self.get_post(post_id)? else {
            return Ok(None);
        };
        self.db.with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "UPDATE feed_posts
                 SET dismissed = 1, is_read = 1, updated_at_ms = ?2
                 WHERE id = ?1 AND deleted_at_ms IS NULL",
            )?;
            stmt.execute(params![post_id, now_ms])?;
            Ok(())
        })?;
        post.dismissed = true;
        post.is_read = true;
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
                 WHERE deleted_at_ms IS NULL AND dismissed = 0 AND is_read = 0",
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

    pub fn toggle_bookmark(
        &self,
        post_id: &str,
        now_ms: i64,
    ) -> Result<(FeedPost, bool), FeedError> {
        let current = self
            .get_post(post_id)?
            .ok_or_else(|| FeedError::NotFound(post_id.to_string()))?;
        let next = !current.is_bookmarked;
        let updated = self.update_post(
            post_id,
            &UpdateFeedPostPatch {
                is_bookmarked: Some(next),
                ..Default::default()
            },
            now_ms,
        )?;
        Ok((updated, next))
    }

    pub fn toggle_repost(&self, post_id: &str, now_ms: i64) -> Result<(FeedPost, bool), FeedError> {
        let current = self
            .get_post(post_id)?
            .ok_or_else(|| FeedError::NotFound(post_id.to_string()))?;
        let next = !current.is_reposted;
        let updated = self.update_post(
            post_id,
            &UpdateFeedPostPatch {
                is_reposted: Some(next),
                ..Default::default()
            },
            now_ms,
        )?;
        Ok((updated, next))
    }

    pub fn increment_reply_count(&self, post_id: &str, now_ms: i64) -> Result<FeedPost, FeedError> {
        if !increment_reply_count_in_db(&self.db, post_id, now_ms)? {
            return Err(FeedError::NotFound(post_id.to_string()));
        }
        self.get_post(post_id)?
            .ok_or_else(|| FeedError::NotFound(post_id.to_string()))
    }

    pub fn sync_author_bot_identity(
        &self,
        identity: &FeedAuthorIdentity,
        claim_unattributed_official: bool,
        now_ms: i64,
    ) -> Result<usize, FeedError> {
        sync_author_bot_identity_in_db(&self.db, identity, claim_unattributed_official, now_ms)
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
                     WHERE deleted_at_ms IS NULL AND dismissed = 0 AND manual_rank IS NOT NULL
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
                    if !seen.contains(&id) && upd.execute(params![id, rank, now_ms])? > 0 {
                        rank += 1;
                    }
                }
            }
            tx.commit()?;
            Ok(touched)
        })?;
        Ok(updated)
    }
}
