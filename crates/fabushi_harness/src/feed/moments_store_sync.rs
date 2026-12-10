//! SQLite profile CRUD, idempotent remote Moments sync merge, and recent bot activity checks
//! on [`FeedStore`].

use std::collections::HashSet;

use chrono::Utc;
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::feed::moments_store::insert_post_on_conn;
use crate::feed::moments_types::{DEFAULT_COVER_PRESET, FeedAuthorKind, FeedMomentProfile};
use crate::feed::store::FeedStore;
use crate::feed::types::{FeedError, FeedPost};

fn row_to_profile(r: &Row<'_>) -> rusqlite::Result<FeedMomentProfile> {
    let kind_raw: String = r.get(1)?;
    let cover_preset_raw: String = r.get(5)?;
    Ok(FeedMomentProfile {
        actor_id: r.get(0)?,
        actor_kind: FeedAuthorKind::parse(&kind_raw),
        display_name: r.get(2)?,
        bio: r.get(3)?,
        cover_image_url: r.get(4)?,
        cover_preset: if cover_preset_raw.trim().is_empty() {
            DEFAULT_COVER_PRESET.to_string()
        } else {
            cover_preset_raw
        },
        avatar_shape: r.get(6)?,
        avatar_color: r.get(7)?,
        avatar_url: r.get(8)?,
        bot_id: r.get(9)?,
        updated_at_ms: r.get(10)?,
    })
}

impl FeedStore {
    pub fn get_moment_profile(
        &self,
        actor_id: &str,
    ) -> Result<Option<FeedMomentProfile>, FeedError> {
        let row = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT actor_id, actor_kind, display_name, bio, cover_image_url, cover_preset,
                        avatar_shape, avatar_color, avatar_url, bot_id, updated_at_ms
                 FROM feed_profiles
                 WHERE actor_id = ?1",
            )?;
            let item = stmt
                .query_row(params![actor_id], row_to_profile)
                .optional()?;
            Ok(item)
        })?;
        Ok(row)
    }

    pub fn list_moment_profiles(&self) -> Result<Vec<FeedMomentProfile>, FeedError> {
        let rows = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT actor_id, actor_kind, display_name, bio, cover_image_url, cover_preset,
                        avatar_shape, avatar_color, avatar_url, bot_id, updated_at_ms
                 FROM feed_profiles
                 ORDER BY updated_at_ms DESC",
            )?;
            let mapped = stmt.query_map([], row_to_profile)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(rows)
    }

    pub fn upsert_moment_profile(
        &self,
        profile: &FeedMomentProfile,
    ) -> Result<FeedMomentProfile, FeedError> {
        self.db().with_conn_mut(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO feed_profiles (
                    actor_id, actor_kind, display_name, bio, cover_image_url, cover_preset,
                    avatar_shape, avatar_color, avatar_url, bot_id, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(actor_id) DO UPDATE SET
                    actor_kind = excluded.actor_kind,
                    display_name = excluded.display_name,
                    bio = excluded.bio,
                    cover_image_url = excluded.cover_image_url,
                    cover_preset = excluded.cover_preset,
                    avatar_shape = excluded.avatar_shape,
                    avatar_color = excluded.avatar_color,
                    avatar_url = excluded.avatar_url,
                    bot_id = excluded.bot_id,
                    updated_at_ms = excluded.updated_at_ms",
            )?;
            stmt.execute(params![
                profile.actor_id,
                profile.actor_kind.as_str(),
                profile.display_name,
                profile.bio,
                profile.cover_image_url,
                profile.cover_preset,
                profile.avatar_shape,
                profile.avatar_color,
                profile.avatar_url,
                profile.bot_id,
                profile.updated_at_ms,
            ])?;
            Ok(())
        })?;
        Ok(profile.clone())
    }

    /// Idempotently merges remote posts and reconciles their authoritative likes and active
    /// comments (both additions and remote removals) inside one `IMMEDIATE` transaction.
    /// Returns the number of inserted, updated, or removed post/like/comment records.
    pub fn upsert_remote_moments(&self, posts: &[FeedPost]) -> Result<usize, FeedError> {
        if posts.is_empty() {
            return Ok(0);
        }
        let now_ms = Utc::now().timestamp_millis();
        let changed = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut total_changed = 0usize;

            for post in posts {
                let existing: Option<(i64, Option<i64>, i64, i64, i64, i64)> = tx
                    .query_row(
                        "SELECT updated_at_ms, deleted_at_ms, is_liked, dismissed, is_bookmarked, is_reposted FROM feed_posts WHERE id = ?1",
                        params![post.id],
                        |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        },
                    )
                    .optional()?;

                match existing {
                    None => {
                        insert_post_on_conn(&tx, post)?;
                        total_changed += 1;
                    }
                    Some((
                        local_updated,
                        local_deleted,
                        local_is_liked,
                        local_dismissed,
                        local_is_bookmarked,
                        local_is_reposted,
                    )) => {
                        let newly_deleted =
                            local_deleted.is_none() && post.deleted_at_ms.is_some();
                        let merged_dismissed = (local_dismissed != 0) || post.dismissed;
                        let merged_bookmarked = (local_is_bookmarked != 0) || post.is_bookmarked;
                        let merged_reposted = (local_is_reposted != 0) || post.is_reposted;
                        let flags_changed = (local_is_liked != 0) != post.is_liked
                            || (local_dismissed != 0) != merged_dismissed
                            || (local_is_bookmarked != 0) != merged_bookmarked
                            || (local_is_reposted != 0) != merged_reposted;
                        if post.updated_at_ms > local_updated || newly_deleted {
                            let links_json = serde_json::to_string(&post.source_links)?;
                            let cards_json = serde_json::to_string(&post.preview_cards)?;
                            let media_json = serde_json::to_string(&post.media)?;
                            let tags_json = serde_json::to_string(&post.tags)?;
                            tx.execute(
                                "UPDATE feed_posts SET
                                    title = ?2, body = ?3, icon = ?4, category = ?5, why_shown = ?6,
                                    source_links_json = ?7, preview_cards_json = ?8,
                                    author_id = ?9, author_name = ?10, author_kind = ?11,
                                    author_bot_id = ?12,
                                    author_agent_id = COALESCE(?13, author_agent_id),
                                    author_handle = COALESCE(?14, author_handle),
                                    author_avatar_shape = ?15,
                                    author_avatar_color = ?16, author_avatar_url = ?17,
                                    media_json = ?18, tags_json = ?19, moment_origin = ?20,
                                    is_liked = ?21, is_bookmarked = ?22, is_reposted = ?23,
                                    dismissed = ?24, updated_at_ms = ?25, deleted_at_ms = ?26
                                 WHERE id = ?1",
                                params![
                                    post.id,
                                    post.title,
                                    post.body,
                                    post.icon,
                                    post.category,
                                    post.why_shown,
                                    links_json,
                                    cards_json,
                                    post.author_id,
                                    post.author_name,
                                    post.author_kind.as_str(),
                                    post.author_bot_id,
                                    post.author_agent_id,
                                    post.author_handle,
                                    post.author_avatar_shape,
                                    post.author_avatar_color,
                                    post.author_avatar_url,
                                    media_json,
                                    tags_json,
                                    post.moment_origin.as_str(),
                                    i64::from(post.is_liked),
                                    i64::from(merged_bookmarked),
                                    i64::from(merged_reposted),
                                    i64::from(merged_dismissed),
                                    post.updated_at_ms,
                                    post.deleted_at_ms.or(local_deleted),
                                ],
                            )?;
                            total_changed += 1;
                        } else if flags_changed {
                            tx.execute(
                                "UPDATE feed_posts
                                 SET is_liked = ?2, is_bookmarked = ?3, is_reposted = ?4, dismissed = ?5
                                 WHERE id = ?1",
                                params![
                                    post.id,
                                    i64::from(post.is_liked),
                                    i64::from(merged_bookmarked),
                                    i64::from(merged_reposted),
                                    i64::from(merged_dismissed),
                                ],
                            )?;
                            total_changed += 1;
                        }
                    }
                }

                // Reconcile likes downward (remove stale local likes absent from remote snapshot).
                let remote_like_actors: HashSet<&str> = post
                    .likes
                    .iter()
                    .map(|l| l.actor_id.trim())
                    .filter(|aid| !aid.is_empty())
                    .collect();
                let local_like_actors: Vec<String> = {
                    let mut stmt = tx.prepare_cached(
                        "SELECT actor_id FROM feed_post_likes WHERE post_id = ?1",
                    )?;
                    let rows = stmt.query_map(params![post.id], |r| r.get::<_, String>(0))?;
                    let mut out = Vec::new();
                    for row in rows {
                        out.push(row?);
                    }
                    out
                };
                for local_aid in local_like_actors {
                    if !remote_like_actors.contains(local_aid.as_str()) {
                        let removed = tx.execute(
                            "DELETE FROM feed_post_likes WHERE post_id = ?1 AND actor_id = ?2",
                            params![post.id, local_aid],
                        )?;
                        total_changed += removed;
                    }
                }

                // Reconcile likes upward.
                for like in &post.likes {
                    let actor_id = like.actor_id.trim();
                    if actor_id.is_empty() {
                        continue;
                    }
                    let inserted = tx.execute(
                        "INSERT OR IGNORE INTO feed_post_likes (
                            post_id, actor_id, actor_kind, actor_name,
                            actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            post.id,
                            actor_id,
                            like.actor_kind.as_str(),
                            like.actor_name,
                            like.actor_avatar_shape,
                            like.actor_avatar_color,
                            like.actor_avatar_url,
                            like.created_at_ms,
                        ],
                    )?;
                    total_changed += inserted;
                }

                // Reconcile active comments downward (soft-delete local comments removed remotely).
                let remote_comment_ids: HashSet<&str> = post
                    .comments
                    .iter()
                    .filter(|c| !c.id.trim().is_empty() && !c.body.trim().is_empty())
                    .map(|c| c.id.trim())
                    .collect();
                let local_active_comment_ids: Vec<String> = {
                    let mut stmt = tx.prepare_cached(
                        "SELECT id FROM feed_post_comments
                         WHERE post_id = ?1 AND deleted_at_ms IS NULL",
                    )?;
                    let rows = stmt.query_map(params![post.id], |r| r.get::<_, String>(0))?;
                    let mut out = Vec::new();
                    for row in rows {
                        out.push(row?);
                    }
                    out
                };
                for local_cid in local_active_comment_ids {
                    if !remote_comment_ids.contains(local_cid.as_str()) {
                        let removed = tx.execute(
                            "UPDATE feed_post_comments
                             SET deleted_at_ms = ?2
                             WHERE id = ?1 AND post_id = ?3 AND deleted_at_ms IS NULL",
                            params![local_cid, now_ms, post.id],
                        )?;
                        total_changed += removed;
                    }
                }

                // Reconcile active comments upward (and restore if previously soft-deleted locally).
                for comment in &post.comments {
                    let comment_id = comment.id.trim();
                    let body = comment.body.trim();
                    if comment_id.is_empty() || body.is_empty() {
                        continue;
                    }
                    let upserted = tx.execute(
                        "INSERT INTO feed_post_comments (
                            id, post_id, author_id, author_kind, author_name,
                            author_avatar_shape, author_avatar_color, author_avatar_url,
                            reply_to_comment_id, reply_to_author_name, body, created_at_ms, deleted_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)
                         ON CONFLICT(id) DO UPDATE SET
                            author_id = excluded.author_id,
                            author_kind = excluded.author_kind,
                            author_name = excluded.author_name,
                            author_avatar_shape = excluded.author_avatar_shape,
                            author_avatar_color = excluded.author_avatar_color,
                            author_avatar_url = excluded.author_avatar_url,
                            reply_to_comment_id = excluded.reply_to_comment_id,
                            reply_to_author_name = excluded.reply_to_author_name,
                            body = excluded.body,
                            created_at_ms = excluded.created_at_ms,
                            deleted_at_ms = NULL
                         WHERE feed_post_comments.post_id = excluded.post_id
                           AND feed_post_comments.deleted_at_ms IS NOT NULL",
                        params![
                            comment_id,
                            post.id,
                            comment.author_id.trim(),
                            comment.author_kind.as_str(),
                            comment.author_name,
                            comment.author_avatar_shape,
                            comment.author_avatar_color,
                            comment.author_avatar_url,
                            comment.reply_to_comment_id,
                            comment.reply_to_author_name,
                            body,
                            comment.created_at_ms,
                        ],
                    )?;
                    total_changed += upserted;
                }

                // Keep v6 denormalized like_count / reply_count counters synchronized with
                // reconciled likes & active comments without disturbing idempotency counts.
                let synced_like_count = if remote_like_actors.is_empty() && post.is_liked {
                    i64::from(post.like_count.max(1))
                } else {
                    i64::try_from(remote_like_actors.len()).unwrap_or(0)
                };
                let synced_reply_count = i64::try_from(remote_comment_ids.len()).unwrap_or(0);
                tx.execute(
                    "UPDATE feed_posts
                     SET like_count = ?2, reply_count = ?3
                     WHERE id = ?1 AND (like_count != ?2 OR reply_count != ?3)",
                    params![post.id, synced_like_count, synced_reply_count],
                )?;
            }

            tx.commit()?;
            Ok(total_changed)
        })?;
        Ok(changed)
    }

    /// Returns `true` if `bot_id` published any active Moment within `within_ms` before `now_ms`.
    pub fn has_recent_bot_moment_at(
        &self,
        bot_id: i64,
        within_ms: i64,
        now_ms: i64,
    ) -> Result<bool, FeedError> {
        let cutoff = now_ms.saturating_sub(within_ms.max(0));
        let found = self.db().with_reader(|conn| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM feed_posts
                    WHERE author_bot_id = ?1
                      AND deleted_at_ms IS NULL
                      AND created_at_ms >= ?2
                )",
                params![bot_id, cutoff],
                |r| r.get(0),
            )?;
            Ok(exists)
        })?;
        Ok(found)
    }

    /// Lists active `BotAutonomous` posts created at or after `since_ms` (newest first).
    pub fn list_recent_autonomous_moments_since(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> Result<Vec<FeedPost>, FeedError> {
        let sql_limit = i64::try_from(limit.clamp(1, 200)).unwrap_or(40);
        let sql = format!(
            "SELECT {}
             FROM feed_posts
             WHERE deleted_at_ms IS NULL
               AND dismissed = 0
               AND moment_origin = 'bot_autonomous'
               AND created_at_ms >= ?1
             ORDER BY created_at_ms DESC
             LIMIT ?2",
            crate::feed::moments_store::FEED_POST_SELECT_COLS
        );
        let posts = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let mapped =
                stmt.query_map(params![since_ms, sql_limit], crate::feed::moments_store::row_to_post)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;
        Ok(posts)
    }

    /// Computes per-bot and global autonomous Moment timestamps & rolling 24-hour counts at `now_ms`.
    pub fn autonomous_pacing_stats_at(
        &self,
        author_id: &str,
        bot_id: Option<i64>,
        now_ms: i64,
    ) -> Result<crate::feed::moments_quality::AutonomousPacingStats, FeedError> {
        let day_cutoff = now_ms.saturating_sub(24 * 60 * 60 * 1_000);
        let stats = self.db().with_reader(|conn| {
            let (last_bot_autonomous_at_ms, bot_count): (Option<i64>, i64) =
                if let Some(bid) = bot_id {
                    conn.query_row(
                        "SELECT MAX(created_at_ms),
                                COALESCE(SUM(CASE WHEN created_at_ms >= ?3 THEN 1 ELSE 0 END), 0)
                         FROM feed_posts
                         WHERE deleted_at_ms IS NULL
                           AND moment_origin = 'bot_autonomous'
                           AND (author_bot_id = ?1 OR author_id = ?2)",
                        params![bid, author_id, day_cutoff],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?
                } else {
                    conn.query_row(
                        "SELECT MAX(created_at_ms),
                                COALESCE(SUM(CASE WHEN created_at_ms >= ?2 THEN 1 ELSE 0 END), 0)
                         FROM feed_posts
                         WHERE deleted_at_ms IS NULL
                           AND moment_origin = 'bot_autonomous'
                           AND author_id = ?1",
                        params![author_id, day_cutoff],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?
                };
            let (last_global_autonomous_at_ms, global_count): (Option<i64>, i64) = conn.query_row(
                "SELECT MAX(created_at_ms),
                        COALESCE(SUM(CASE WHEN created_at_ms >= ?1 THEN 1 ELSE 0 END), 0)
                 FROM feed_posts
                 WHERE deleted_at_ms IS NULL
                   AND moment_origin = 'bot_autonomous'",
                params![day_cutoff],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(crate::feed::moments_quality::AutonomousPacingStats {
                last_bot_autonomous_at_ms,
                bot_autonomous_count_24h: usize::try_from(bot_count.max(0)).unwrap_or(0),
                last_global_autonomous_at_ms,
                global_autonomous_count_24h: usize::try_from(global_count.max(0)).unwrap_or(0),
            })
        })?;
        Ok(stats)
    }
}
