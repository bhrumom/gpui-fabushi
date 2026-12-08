//! Durable SQLite persistence for Social Moments (`feed_posts` unified v4..v8 44-column
//! schema, `feed_post_likes`, `feed_post_comments`, and `feed_profiles`) with zero-N+1
//! batch hydration on [`FeedStore`].

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::feed::cards::{FeedAttachmentCard, FeedIconKind, FeedSeverity, FeedSignalKind};
use crate::feed::moments_types::{
    AddMomentCommentInput, FeedAuthorKind, FeedMomentComment, FeedMomentLike, FeedMomentMedia,
    FeedPostOrigin, MomentActorIdentity, MomentsListFilter,
};
use crate::feed::store::FeedStore;
use crate::feed::types::{
    FeedActionKind, FeedError, FeedPost, FeedPreviewCard, FeedSourceLink, FeedTriggerKind,
};
use crate::storage::StorageError;

const HYDRATE_BATCH_SIZE: usize = 200;

/// Canonical 44-column projection for `feed_posts`
/// (indices `0..=43`: v4 `0..=19`, v6 `20..=30`, v7 `31..=38`, v8 `39..=43`).
pub(crate) const FEED_POST_SELECT_COLS: &str = "\
    id, title, body, icon, category, why_shown, \
    source_links_json, preview_cards_json, \
    action_kind, action_label, action_prompt, deadline_at_ms, \
    is_read, is_liked, manual_rank, author_name, trigger_kind, \
    created_at_ms, updated_at_ms, deleted_at_ms, \
    author_bot_id, author_agent_id, author_handle, \
    author_avatar_shape, author_avatar_color, author_avatar_url, \
    is_bookmarked, is_reposted, like_count, reply_count, repost_count, \
    signal_kind, severity, icon_kind, attachment_cards_json, \
    source_origin, dedup_key, dismissed, target_chat_hint, \
    author_id, author_kind, media_json, tags_json, moment_origin";

/// Maps a 44-column `feed_posts` row (matching [`FEED_POST_SELECT_COLS`]) into [`FeedPost`].
pub(crate) fn row_to_post(r: &Row<'_>) -> rusqlite::Result<FeedPost> {
    let icon: String = r.get(3)?;
    let links_raw: String = r.get(6)?;
    let cards_raw: String = r.get(7)?;
    let action_kind_raw: String = r.get(8)?;
    let is_read_int: i64 = r.get(12)?;
    let is_liked_int: i64 = r.get(13)?;
    let trigger_raw: String = r.get(16)?;
    let is_bookmarked_int: i64 = r.get(26)?;
    let is_reposted_int: i64 = r.get(27)?;
    let like_count_int: i64 = r.get(28)?;
    let reply_count_int: i64 = r.get(29)?;
    let repost_count_int: i64 = r.get(30)?;
    let signal_kind_raw: String = r.get(31)?;
    let severity_raw: String = r.get(32)?;
    let icon_kind_raw: String = r.get(33)?;
    let attachment_raw: String = r.get(34)?;
    let dismissed_int: i64 = r.get(37)?;
    let author_kind_raw: String = r.get(40)?;
    let media_raw: String = r.get(41)?;
    let tags_raw: String = r.get(42)?;
    let moment_origin_raw: String = r.get(43)?;

    let signal_kind = FeedSignalKind::from_str_lossy(&signal_kind_raw);
    let parsed_icon_kind = FeedIconKind::from_str_lossy(&icon_kind_raw);
    let icon_kind = if parsed_icon_kind == FeedIconKind::SparkleInsight {
        FeedIconKind::infer_from_legacy_icon_and_kind(&icon, signal_kind)
    } else {
        parsed_icon_kind
    };

    Ok(FeedPost {
        id: r.get(0)?,
        title: r.get(1)?,
        body: r.get(2)?,
        icon,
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
        is_bookmarked: is_bookmarked_int != 0,
        is_reposted: is_reposted_int != 0,
        like_count: like_count_int.max(0) as u32,
        reply_count: reply_count_int.max(0) as u32,
        repost_count: repost_count_int.max(0) as u32,
        manual_rank: r.get(14)?,
        author_id: r.get(39)?,
        author_kind: FeedAuthorKind::parse(&author_kind_raw),
        author_bot_id: r.get(20)?,
        author_agent_id: r.get(21)?,
        author_name: r.get(15)?,
        author_handle: r.get(22)?,
        author_avatar_shape: r.get(23)?,
        author_avatar_color: r.get(24)?,
        author_avatar_url: r.get(25)?,
        media: serde_json::from_str::<Vec<FeedMomentMedia>>(&media_raw).unwrap_or_default(),
        tags: serde_json::from_str::<Vec<String>>(&tags_raw).unwrap_or_default(),
        moment_origin: FeedPostOrigin::parse(&moment_origin_raw),
        likes: Vec::new(),
        comments: Vec::new(),
        trigger_kind: FeedTriggerKind::parse(&trigger_raw),
        created_at_ms: r.get(17)?,
        updated_at_ms: r.get(18)?,
        deleted_at_ms: r.get(19)?,
        signal_kind,
        severity: FeedSeverity::from_str_lossy(&severity_raw),
        icon_kind,
        attachment_cards: serde_json::from_str::<Vec<FeedAttachmentCard>>(&attachment_raw)
            .unwrap_or_default(),
        source_origin: r.get(35)?,
        dedup_key: r.get(36)?,
        dismissed: dismissed_int != 0,
        target_chat_hint: r.get(38)?,
    })
}

/// Batch-hydrates `likes` and `comments` onto `posts` in O(ceil(N / 200)) SQL queries (zero N+1).
pub(crate) fn hydrate_posts_social_conn(
    conn: &Connection,
    posts: &mut [FeedPost],
) -> Result<(), StorageError> {
    if posts.is_empty() {
        return Ok(());
    }

    let mut likes_by_post: HashMap<String, Vec<FeedMomentLike>> = HashMap::new();
    let mut comments_by_post: HashMap<String, Vec<FeedMomentComment>> = HashMap::new();

    for chunk in posts.chunks(HYDRATE_BATCH_SIZE) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let id_params: Vec<SqlValue> = chunk
            .iter()
            .map(|p| SqlValue::Text(p.id.clone()))
            .collect();

        let likes_sql = format!(
            "SELECT post_id, actor_id, actor_kind, actor_name,
                    actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms
             FROM feed_post_likes
             WHERE post_id IN ({placeholders})
             ORDER BY created_at_ms ASC"
        );
        {
            let mut stmt = conn.prepare(&likes_sql)?;
            let rows = stmt.query_map(params_from_iter(id_params.iter()), row_to_like)?;
            for row in rows {
                let like = row?;
                likes_by_post
                    .entry(like.post_id.clone())
                    .or_default()
                    .push(like);
            }
        }

        let comments_sql = format!(
            "SELECT id, post_id, author_id, author_kind, author_name,
                    author_avatar_shape, author_avatar_color, author_avatar_url,
                    reply_to_comment_id, reply_to_author_name, body, created_at_ms
             FROM feed_post_comments
             WHERE post_id IN ({placeholders}) AND deleted_at_ms IS NULL
             ORDER BY created_at_ms ASC"
        );
        {
            let mut stmt = conn.prepare(&comments_sql)?;
            let rows = stmt.query_map(params_from_iter(id_params.iter()), row_to_comment)?;
            for row in rows {
                let comment = row?;
                comments_by_post
                    .entry(comment.post_id.clone())
                    .or_default()
                    .push(comment);
            }
        }
    }

    for post in posts.iter_mut() {
        post.likes = likes_by_post.remove(&post.id).unwrap_or_default();
        post.comments = comments_by_post.remove(&post.id).unwrap_or_default();
    }
    Ok(())
}

fn row_to_like(r: &Row<'_>) -> rusqlite::Result<FeedMomentLike> {
    let kind_raw: String = r.get(2)?;
    Ok(FeedMomentLike {
        post_id: r.get(0)?,
        actor_id: r.get(1)?,
        actor_kind: FeedAuthorKind::parse(&kind_raw),
        actor_name: r.get(3)?,
        actor_avatar_shape: r.get(4)?,
        actor_avatar_color: r.get(5)?,
        actor_avatar_url: r.get(6)?,
        created_at_ms: r.get(7)?,
    })
}

fn row_to_comment(r: &Row<'_>) -> rusqlite::Result<FeedMomentComment> {
    let kind_raw: String = r.get(3)?;
    Ok(FeedMomentComment {
        id: r.get(0)?,
        post_id: r.get(1)?,
        author_id: r.get(2)?,
        author_kind: FeedAuthorKind::parse(&kind_raw),
        author_name: r.get(4)?,
        author_avatar_shape: r.get(5)?,
        author_avatar_color: r.get(6)?,
        author_avatar_url: r.get(7)?,
        reply_to_comment_id: r.get(8)?,
        reply_to_author_name: r.get(9)?,
        body: r.get(10)?,
        created_at_ms: r.get(11)?,
    })
}

pub(crate) fn insert_post_on_conn(conn: &Connection, post: &FeedPost) -> Result<(), StorageError> {
    let source_links_json = serde_json::to_string(&post.source_links)?;
    let preview_cards_json = serde_json::to_string(&post.preview_cards)?;
    let attachment_cards_json = serde_json::to_string(&post.attachment_cards)?;
    let media_json = serde_json::to_string(&post.media)?;
    let tags_json = serde_json::to_string(&post.tags)?;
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
            source_origin, dedup_key, dismissed, target_chat_hint,
            author_id, author_kind, media_json, tags_json, moment_origin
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
            ?36, ?37, ?38, ?39,
            ?40, ?41, ?42, ?43, ?44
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
        post.author_id,
        post.author_kind.as_str(),
        media_json,
        tags_json,
        post.moment_origin.as_str(),
    ])?;
    Ok(())
}

enum ToggleLikeTxOutcome {
    NotFound,
    Toggled(bool, Vec<FeedMomentLike>),
}

enum AddCommentTxOutcome {
    NotFound,
    Added(FeedMomentComment),
}

enum DeleteCommentTxOutcome {
    NotFound,
    Unauthorized,
    Deleted(String),
}

impl FeedStore {
    /// Lists Moments filtered by author/bot/editorial visibility with batch-hydrated likes & comments.
    pub fn list_moments(&self, filter: &MomentsListFilter) -> Result<Vec<FeedPost>, FeedError> {
        let raw_limit = if filter.limit == 0 { 50 } else { filter.limit };
        let sql_limit = i64::try_from(raw_limit.clamp(1, 500)).unwrap_or(50);

        let mut clauses = vec![
            "deleted_at_ms IS NULL".to_string(),
            "dismissed = 0".to_string(),
        ];
        let mut bound: Vec<SqlValue> = Vec::new();

        if let Some(aid) = filter
            .author_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            bound.push(SqlValue::Text(aid.to_string()));
            clauses.push(format!("author_id = ?{}", bound.len()));
        }
        if let Some(bot_id) = filter.author_bot_id {
            bound.push(SqlValue::Integer(bot_id));
            clauses.push(format!("author_bot_id = ?{}", bound.len()));
        }
        if !filter.include_editorial {
            clauses.push(
                "moment_origin != 'editorial_curated' AND author_kind != 'system_editorial'"
                    .to_string(),
            );
        }

        bound.push(SqlValue::Integer(sql_limit));
        let limit_idx = bound.len();
        let sql = format!(
            "SELECT {FEED_POST_SELECT_COLS}
             FROM feed_posts
             WHERE {}
             ORDER BY created_at_ms DESC
             LIMIT ?{limit_idx}",
            clauses.join(" AND ")
        );

        let posts = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let mapped = stmt.query_map(params_from_iter(bound.iter()), row_to_post)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            hydrate_posts_social_conn(conn, &mut out)?;
            Ok(out)
        })?;
        Ok(posts)
    }

    /// Finds an existing non-deleted `BotAutonomous` post by `author_id` within `since_ms`
    /// matching normalized `(title, body)` for idempotent deduplication.
    pub(crate) fn find_recent_bot_autonomous_duplicate(
        &self,
        author_id: &str,
        norm_title: &str,
        norm_body: &str,
        since_ms: i64,
    ) -> Result<Option<FeedPost>, FeedError> {
        let sql = format!(
            "SELECT {FEED_POST_SELECT_COLS}
             FROM feed_posts
             WHERE deleted_at_ms IS NULL
               AND author_id = ?1
               AND moment_origin = 'bot_autonomous'
               AND created_at_ms >= ?2
             ORDER BY created_at_ms DESC
             LIMIT 30"
        );
        let found = self.db().with_reader(|conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let mapped = stmt.query_map(params![author_id, since_ms], row_to_post)?;
            let mut candidate: Option<FeedPost> = None;
            for item in mapped {
                let post = item?;
                if normalize_dedup(&post.title) == norm_title
                    && normalize_dedup(&post.body) == norm_body
                {
                    candidate = Some(post);
                    break;
                }
            }
            if let Some(ref mut post) = candidate {
                hydrate_posts_social_conn(conn, std::slice::from_mut(post))?;
            }
            Ok(candidate)
        })?;
        Ok(found)
    }

    /// Toggles a multi-actor like atomically and syncs `feed_posts.is_liked` for Human actors.
    pub fn toggle_moment_like(
        &self,
        post_id: &str,
        actor: &MomentActorIdentity,
        now_ms: i64,
    ) -> Result<(bool, Vec<FeedMomentLike>), FeedError> {
        let outcome = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM feed_posts WHERE id = ?1 AND deleted_at_ms IS NULL)",
                params![post_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(ToggleLikeTxOutcome::NotFound);
            }

            let already_liked: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM feed_post_likes WHERE post_id = ?1 AND actor_id = ?2)",
                params![post_id, actor.actor_id],
                |r| r.get(0),
            )?;
            let now_liked = !already_liked;
            if now_liked {
                tx.execute(
                    "INSERT INTO feed_post_likes (
                        post_id, actor_id, actor_kind, actor_name,
                        actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        post_id,
                        actor.actor_id,
                        actor.actor_kind.as_str(),
                        actor.display_name,
                        actor.avatar_shape,
                        actor.avatar_color,
                        actor.avatar_url,
                        now_ms,
                    ],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM feed_post_likes WHERE post_id = ?1 AND actor_id = ?2",
                    params![post_id, actor.actor_id],
                )?;
            }

            let mut likes = Vec::new();
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT post_id, actor_id, actor_kind, actor_name,
                            actor_avatar_shape, actor_avatar_color, actor_avatar_url, created_at_ms
                     FROM feed_post_likes
                     WHERE post_id = ?1
                     ORDER BY created_at_ms ASC",
                )?;
                let rows = stmt.query_map(params![post_id], row_to_like)?;
                for row in rows {
                    likes.push(row?);
                }
            }

            let next_like_count = i64::try_from(likes.len()).unwrap_or(0);
            if actor.actor_kind == FeedAuthorKind::Human {
                tx.execute(
                    "UPDATE feed_posts
                     SET is_liked = ?2, like_count = ?3, updated_at_ms = ?4
                     WHERE id = ?1",
                    params![post_id, i64::from(now_liked), next_like_count, now_ms],
                )?;
            } else {
                tx.execute(
                    "UPDATE feed_posts
                     SET like_count = ?2, updated_at_ms = ?3
                     WHERE id = ?1",
                    params![post_id, next_like_count, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(ToggleLikeTxOutcome::Toggled(now_liked, likes))
        })?;

        match outcome {
            ToggleLikeTxOutcome::NotFound => Err(FeedError::NotFound(post_id.to_string())),
            ToggleLikeTxOutcome::Toggled(liked, likes) => Ok((liked, likes)),
        }
    }

    /// Inserts a validated comment/reply row on an active Moment post.
    pub fn add_moment_comment(
        &self,
        input: &AddMomentCommentInput,
        now_ms: i64,
    ) -> Result<FeedMomentComment, FeedError> {
        let comment_id = format!("fcmt_{}", Uuid::new_v4().simple());
        let outcome = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM feed_posts WHERE id = ?1 AND deleted_at_ms IS NULL)",
                params![input.post_id],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(AddCommentTxOutcome::NotFound);
            }

            let reply_to_comment_id = input
                .reply_to_comment_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut reply_to_author_name = input
                .reply_to_author_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if reply_to_author_name.is_none() {
                if let Some(ref rid) = reply_to_comment_id {
                    reply_to_author_name = tx
                        .query_row(
                            "SELECT author_name FROM feed_post_comments
                             WHERE id = ?1 AND post_id = ?2 AND deleted_at_ms IS NULL",
                            params![rid, input.post_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?;
                }
            }

            let comment = FeedMomentComment {
                id: comment_id,
                post_id: input.post_id.clone(),
                author_id: input.author.actor_id.clone(),
                author_kind: input.author.actor_kind,
                author_name: input.author.display_name.clone(),
                author_avatar_shape: input.author.avatar_shape.clone(),
                author_avatar_color: input.author.avatar_color.clone(),
                author_avatar_url: input.author.avatar_url.clone(),
                reply_to_comment_id,
                reply_to_author_name,
                body: input.body.clone(),
                created_at_ms: now_ms,
            };
            tx.execute(
                "INSERT INTO feed_post_comments (
                    id, post_id, author_id, author_kind, author_name,
                    author_avatar_shape, author_avatar_color, author_avatar_url,
                    reply_to_comment_id, reply_to_author_name, body, created_at_ms, deleted_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)",
                params![
                    comment.id,
                    comment.post_id,
                    comment.author_id,
                    comment.author_kind.as_str(),
                    comment.author_name,
                    comment.author_avatar_shape,
                    comment.author_avatar_color,
                    comment.author_avatar_url,
                    comment.reply_to_comment_id,
                    comment.reply_to_author_name,
                    comment.body,
                    comment.created_at_ms,
                ],
            )?;
            tx.execute(
                "UPDATE feed_posts
                 SET reply_count = MAX(
                         reply_count + 1,
                         (SELECT COUNT(*) FROM feed_post_comments WHERE post_id = ?1 AND deleted_at_ms IS NULL)
                     ),
                     updated_at_ms = ?2
                 WHERE id = ?1",
                params![comment.post_id, now_ms],
            )?;
            tx.commit()?;
            Ok(AddCommentTxOutcome::Added(comment))
        })?;

        match outcome {
            AddCommentTxOutcome::NotFound => Err(FeedError::NotFound(input.post_id.clone())),
            AddCommentTxOutcome::Added(comment) => Ok(comment),
        }
    }

    /// Soft-deletes a comment. If `requester_actor_id` is `Some`, permits deletion only by
    /// the comment author or the parent post's author. Returns `Some(post_id)` on deletion.
    pub fn delete_moment_comment(
        &self,
        comment_id: &str,
        requester_actor_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<String>, FeedError> {
        let req_id = requester_actor_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let outcome = self.db().with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, String, Option<String>)> = tx
                .query_row(
                    "SELECT c.post_id, c.author_id, p.author_id
                     FROM feed_post_comments c
                     LEFT JOIN feed_posts p ON p.id = c.post_id
                     WHERE c.id = ?1 AND c.deleted_at_ms IS NULL",
                    params![comment_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((post_id, author_id, post_author_id)) = row else {
                return Ok(DeleteCommentTxOutcome::NotFound);
            };
            if let Some(caller) = req_id {
                let is_comment_author = caller == author_id;
                let is_post_author = post_author_id.as_deref() == Some(caller);
                if !is_comment_author && !is_post_author {
                    return Ok(DeleteCommentTxOutcome::Unauthorized);
                }
            }
            let affected = tx.execute(
                "UPDATE feed_post_comments SET deleted_at_ms = ?2 WHERE id = ?1 AND deleted_at_ms IS NULL",
                params![comment_id, now_ms],
            )?;
            if affected > 0 {
                tx.execute(
                    "UPDATE feed_posts
                     SET reply_count = MAX(
                             CASE WHEN reply_count > 0 THEN reply_count - 1 ELSE 0 END,
                             (SELECT COUNT(*) FROM feed_post_comments WHERE post_id = ?1 AND deleted_at_ms IS NULL)
                         ),
                         updated_at_ms = ?2
                     WHERE id = ?1",
                    params![post_id, now_ms],
                )?;
            }
            tx.commit()?;
            Ok(DeleteCommentTxOutcome::Deleted(post_id))
        })?;

        match outcome {
            DeleteCommentTxOutcome::NotFound => Ok(None),
            DeleteCommentTxOutcome::Unauthorized => Err(FeedError::InvalidArgument(
                "not authorized to delete another actor's comment".to_string(),
            )),
            DeleteCommentTxOutcome::Deleted(post_id) => Ok(Some(post_id)),
        }
    }
}

pub(crate) fn normalize_dedup(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
