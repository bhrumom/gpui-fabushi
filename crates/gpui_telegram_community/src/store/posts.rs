//! SQLite operations for Posts, Multi-Post Threads, Edit History, Votes, Likes, Reposts, Bookmarks, Polls, Awards, and Schedulers.

use super::actors::{
    bump_affinity_conn, bump_post_tags_affinity_conn, extract_normalized_post_tags, get_actor_conn,
    insert_notification_conn,
};
use super::communities::{enqueue_mod_item_tx, get_community_conn, get_member_role_conn};
use super::{CommunityStore, db_err};
use crate::model::{apply_poll_vote, extract_entities, validate_create_post_request};
use crate::moderation::AutoModEngine;
use crate::recommender::scoring::{reddit_hot, wilson_lower_bound};
use gpui_telegram_core::{Result, TelegramError};
use gpui_telegram_proto::community_contracts::{
    ActorKind, AutoModActionKind, BookmarkResponse, CommunityMemberRole, CommunityNotificationKind,
    CommunityPollOptionDto, CommunityPostDto, CreatePostRequest, CreatePostResponse,
    EmbeddedPostSummaryDto, GiveAwardRequest, LinkPreviewDto, PollDto, PostAwardDto,
    PostEditRevisionDto, PostFormat, PostMediaAttachmentDto, PostStatus, RepostResponse,
    ToggleActionResponse, UpdatePostRequest, VerifiedTier, VoteResponse,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::HashMap;

pub(crate) fn load_poll_for_post_conn(
    conn: &Connection,
    post_id: &str,
    poll_json: Option<&str>,
    poll_is_closed: bool,
    viewer_actor_id: Option<&str>,
) -> Result<Option<PollDto>> {
    let Some(raw) = poll_json.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let mut poll: PollDto = serde_json::from_str(raw)?;
    poll.is_closed = poll.is_closed || poll_is_closed;

    // Reset counts and aggregate live from community_poll_votes for exact Human vs Bot accuracy.
    for opt in &mut poll.options {
        opt.all_votes = 0;
        opt.human_votes = 0;
        opt.bot_votes = 0;
    }
    let mut stmt = conn
        .prepare(
            "SELECT option_id, actor_kind, COUNT(*) FROM community_poll_votes
             WHERE post_id = ?1 GROUP BY option_id, actor_kind",
        )
        .map_err(|e| db_err("prepare poll tally", e))?;
    let rows = stmt
        .query_map(params![post_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?.max(0) as u64,
            ))
        })
        .map_err(|e| db_err("query poll tally", e))?;
    for r in rows {
        let (opt_id, kind_str, cnt) = r.map_err(|e| db_err("read poll tally", e))?;
        if let Some(opt) = poll.options.iter_mut().find(|o| o.option_id == opt_id) {
            opt.all_votes = opt.all_votes.saturating_add(cnt);
            if kind_str == "human" {
                opt.human_votes = opt.human_votes.saturating_add(cnt);
            } else {
                opt.bot_votes = opt.bot_votes.saturating_add(cnt);
            }
        }
    }
    poll.total_votes = poll
        .options
        .iter()
        .fold(0u64, |acc, o| acc.saturating_add(o.all_votes));
    poll.total_human_votes = poll
        .options
        .iter()
        .fold(0u64, |acc, o| acc.saturating_add(o.human_votes));
    poll.total_bot_votes = poll
        .options
        .iter()
        .fold(0u64, |acc, o| acc.saturating_add(o.bot_votes));

    poll.viewer_voted_option_ids.clear();
    if let Some(vid) = viewer_actor_id {
        let mut vstmt = conn
            .prepare(
                "SELECT option_id FROM community_poll_votes WHERE post_id = ?1 AND actor_id = ?2",
            )
            .map_err(|e| db_err("prepare viewer poll votes", e))?;
        let vrows = vstmt
            .query_map(params![post_id, vid], |r| r.get::<_, String>(0))
            .map_err(|e| db_err("query viewer poll votes", e))?;
        for vr in vrows {
            poll.viewer_voted_option_ids
                .push(vr.map_err(|e| db_err("read viewer poll vote", e))?);
        }
    }
    Ok(Some(poll))
}

pub(crate) fn load_awards_conn(
    conn: &Connection,
    target_kind: &str,
    target_id: &str,
) -> Result<Vec<PostAwardDto>> {
    let mut stmt = conn
        .prepare(
            "SELECT aw.award_id, aw.award_kind, aw.icon_emoji, aw.giver_actor_id, a.handle, aw.message, aw.created_at_ms
             FROM community_awards aw
             JOIN community_actors a ON a.actor_id = aw.giver_actor_id
             WHERE aw.target_kind = ?1 AND aw.target_id = ?2
             ORDER BY aw.created_at_ms ASC",
        )
        .map_err(|e| db_err("prepare awards", e))?;
    let rows = stmt
        .query_map(params![target_kind, target_id], |r| {
            let msg: String = r.get(5)?;
            Ok(PostAwardDto {
                award_id: r.get(0)?,
                award_kind: r.get(1)?,
                icon_emoji: r.get(2)?,
                giver_actor_id: r.get(3)?,
                giver_handle: r.get(4)?,
                message: (!msg.is_empty()).then_some(msg),
                created_at_ms: r.get(6)?,
            })
        })
        .map_err(|e| db_err("query awards", e))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| db_err("read award", e))?);
    }
    Ok(out)
}

fn load_embedded_summary_conn(
    conn: &Connection,
    post_id: &str,
) -> Result<Option<EmbeddedPostSummaryDto>> {
    conn.query_row(
        "SELECT p.post_id, c.slug, p.author_actor_id, a.handle, a.display_name, a.actor_kind,
                a.avatar_shape, a.avatar_color, p.title, p.body_markdown, p.post_format,
                p.score, p.comments_count, p.created_at_ms
         FROM community_posts p
         JOIN community_actors a ON a.actor_id = p.author_actor_id
         LEFT JOIN communities c ON c.community_id = p.community_id
         WHERE p.post_id = ?1",
        params![post_id],
        |r| {
            let kind_str: String = r.get(5)?;
            let body: String = r.get(9)?;
            let fmt_str: String = r.get(10)?;
            Ok(EmbeddedPostSummaryDto {
                post_id: r.get(0)?,
                community_slug: r.get(1)?,
                author_actor_id: r.get(2)?,
                author_handle: r.get(3)?,
                author_display_name: r.get(4)?,
                author_kind: ActorKind::parse(&kind_str).unwrap_or(ActorKind::Human),
                author_avatar_shape: r.get(6)?,
                author_avatar_color: r.get(7)?,
                title: r.get(8)?,
                body_preview: body.chars().take(200).collect(),
                format: PostFormat::parse(&fmt_str).unwrap_or(PostFormat::Micro),
                score: r.get(11)?,
                comments_count: r.get::<_, i64>(12)?.max(0) as u64,
                created_at_ms: r.get(13)?,
            })
        },
    )
    .optional()
    .map_err(|e| db_err("load embedded post summary", e))
}

pub fn list_post_edits_conn(conn: &Connection, post_id: &str) -> Result<Vec<PostEditRevisionDto>> {
    let mut stmt = conn
        .prepare(
            "SELECT revision, previous_title, previous_body_markdown, edited_at_ms
             FROM community_post_edits WHERE post_id = ?1 ORDER BY revision ASC",
        )
        .map_err(|e| db_err("prepare post edits", e))?;
    let rows = stmt
        .query_map(params![post_id], |r| {
            Ok(PostEditRevisionDto {
                revision: r.get::<_, i64>(0)?.max(1) as u32,
                title: r.get(1)?,
                body: r.get(2)?,
                edited_at_ms: r.get(3)?,
            })
        })
        .map_err(|e| db_err("query post edits", e))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| db_err("read post edit", e))?);
    }
    Ok(out)
}

const HYDRATE_POST_SELECT_COLS: &str = "
    p.post_id, p.community_id, c.slug, p.author_actor_id,
    a.handle, a.display_name, a.actor_kind, a.verified_tier, a.bot_badge,
    a.avatar_media_id, a.avatar_shape, a.avatar_color,
    p.co_author_actor_id, p.post_format, p.status, p.title, p.body_markdown, p.flair_text,
    p.hashtags_json, p.mentions_json, p.media_json, p.link_preview_json, p.poll_json,
    p.poll_is_closed, p.quote_post_id, p.repost_of_post_id, p.crosspost_of_post_id,
    p.thread_root_id, p.parent_post_id, p.thread_index, p.thread_total,
    p.is_nsfw, p.is_spoiler, p.is_pinned, p.is_locked, p.is_removed, p.is_distinguished_mod,
    p.upvotes, p.downvotes, p.score, p.likes_count, p.reposts_count, p.quotes_count,
    p.comments_count, p.bookmarks_count, p.views_count, p.scheduled_at_ms,
    p.created_at_ms, p.updated_at_ms,
    p.visibility, p.moderation_status, p.moderation_summary";

fn row_to_raw_post(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<(CommunityPostDto, Option<String>, bool)> {
    let kind_str: String = r.get(6)?;
    let tier_str: String = r.get(7)?;
    let fmt_str: String = r.get(13)?;
    let st_str: String = r.get(14)?;
    let tags_json: String = r.get(18)?;
    let mentions_json: String = r.get(19)?;
    let media_json: String = r.get(20)?;
    let lp_json: Option<String> = r.get(21)?;
    let poll_json: Option<String> = r.get(22)?;
    let poll_closed: bool = r.get::<_, i64>(23)? != 0;
    let vis_str: String = r.get(49)?;
    let mod_status: Option<String> = r.get(50)?;
    let mod_summary: Option<String> = r.get(51)?;
    let link_preview: Option<LinkPreviewDto> = lp_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let media: Vec<PostMediaAttachmentDto> = serde_json::from_str(&media_json).unwrap_or_default();
    let post = CommunityPostDto {
        post_id: r.get(0)?,
        community_id: r.get(1)?,
        community_slug: r.get(2)?,
        author_actor_id: r.get(3)?,
        author_handle: r.get(4)?,
        author_display_name: r.get(5)?,
        author_kind: ActorKind::parse(&kind_str).unwrap_or(ActorKind::Human),
        author_verified_tier: VerifiedTier::parse(&tier_str).unwrap_or(VerifiedTier::None),
        author_bot_badge: r.get(8)?,
        author_avatar_media_id: r.get(9)?,
        author_avatar_shape: r.get(10)?,
        author_avatar_color: r.get(11)?,
        co_author_actor_id: r.get(12)?,
        format: PostFormat::parse(&fmt_str).unwrap_or(PostFormat::Micro),
        status: PostStatus::parse(&st_str).unwrap_or(PostStatus::Published),
        title: r.get(15)?,
        body: r.get(16)?,
        flair: r.get(17)?,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        mentions: serde_json::from_str(&mentions_json).unwrap_or_default(),
        media,
        link_preview,
        poll: None,
        quoted_post_id: r.get(24)?,
        quoted_post: None,
        reposted_post_id: r.get(25)?,
        reposted_post: None,
        crosspost_of_id: r.get(26)?,
        crosspost_origin: None,
        thread_root_id: r.get(27)?,
        parent_post_id: r.get(28)?,
        thread_index: r.get::<_, i64>(29)?.max(0) as u32,
        thread_total: r.get::<_, i64>(30)?.max(1) as u32,
        is_nsfw: r.get::<_, i64>(31)? != 0,
        is_spoiler: r.get::<_, i64>(32)? != 0,
        is_pinned: r.get::<_, i64>(33)? != 0,
        is_locked: r.get::<_, i64>(34)? != 0,
        is_removed: r.get::<_, i64>(35)? != 0,
        is_mod_distinguished: r.get::<_, i64>(36)? != 0,
        upvotes: r.get(37)?,
        downvotes: r.get(38)?,
        score: r.get(39)?,
        likes_count: r.get::<_, i64>(40)?.max(0) as u64,
        reposts_count: r.get::<_, i64>(41)?.max(0) as u64,
        quotes_count: r.get::<_, i64>(42)?.max(0) as u64,
        comments_count: r.get::<_, i64>(43)?.max(0) as u64,
        bookmarks_count: r.get::<_, i64>(44)?.max(0) as u64,
        views_count: r.get::<_, i64>(45)?.max(0) as u64,
        awards: Vec::new(),
        viewer_vote: 0,
        viewer_liked: false,
        viewer_reposted: false,
        viewer_bookmarked: false,
        viewer_bookmark_folder: None,
        edit_history: Vec::new(),
        scheduled_at_ms: r.get(46)?,
        created_at_ms: r.get(47)?,
        updated_at_ms: r.get(48)?,
        visibility: gpui_telegram_proto::ContentVisibility::parse(&vis_str)
            .unwrap_or(gpui_telegram_proto::ContentVisibility::Public),
        moderation_status: mod_status,
        moderation_summary: mod_summary,
    };
    Ok((post, poll_json, poll_closed))
}

fn sql_in_placeholders(start_idx: usize, count: usize) -> String {
    let mut out = String::with_capacity(count * 4);
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        out.push('?');
        out.push_str(&(start_idx + i).to_string());
    }
    out
}

pub(crate) fn hydrate_post_row_conn(
    conn: &Connection,
    post_id: &str,
    viewer_actor_id: Option<&str>,
) -> Result<Option<CommunityPostDto>> {
    let raw = conn
        .query_row(
            &format!(
                "SELECT {HYDRATE_POST_SELECT_COLS}
                 FROM community_posts p
                 JOIN community_actors a ON a.actor_id = p.author_actor_id
                 LEFT JOIN communities c ON c.community_id = p.community_id
                 WHERE p.post_id = ?1"
            ),
            params![post_id],
            row_to_raw_post,
        )
        .optional()
        .map_err(|e| db_err("query post", e))?;

    let Some((mut post, poll_json, poll_closed)) = raw else {
        return Ok(None);
    };

    post.poll = load_poll_for_post_conn(
        conn,
        &post.post_id,
        poll_json.as_deref(),
        poll_closed,
        viewer_actor_id,
    )?;
    post.awards = load_awards_conn(conn, "post", &post.post_id)?;
    post.edit_history = list_post_edits_conn(conn, &post.post_id)?;

    if let Some(qid) = post.quoted_post_id.as_deref() {
        post.quoted_post = load_embedded_summary_conn(conn, qid)?.map(Box::new);
    }
    if let Some(rid) = post.reposted_post_id.as_deref() {
        post.reposted_post = load_embedded_summary_conn(conn, rid)?.map(Box::new);
    }
    if let Some(xid) = post.crosspost_of_id.as_deref() {
        post.crosspost_origin = load_embedded_summary_conn(conn, xid)?.map(Box::new);
    }

    if let Some(vid) = viewer_actor_id {
        if let Some(dir) = conn
            .query_row(
                "SELECT direction FROM community_votes WHERE target_kind = 'post' AND target_id = ?1 AND actor_id = ?2",
                params![post.post_id, vid],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| db_err("viewer post vote", e))?
        {
            post.viewer_vote = dir.clamp(-1, 1) as i8;
        }
        let liked: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM community_likes WHERE target_kind = 'post' AND target_id = ?1 AND actor_id = ?2",
                params![post.post_id, vid],
                |r| r.get(0),
            )
            .map_err(|e| db_err("viewer post like", e))?;
        post.viewer_liked = liked > 0;
        let reposted: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM community_reposts WHERE original_post_id = ?1 AND actor_id = ?2",
                params![post.post_id, vid],
                |r| r.get(0),
            )
            .map_err(|e| db_err("viewer post repost", e))?;
        post.viewer_reposted = reposted > 0;
        let folder: Option<String> = conn
            .query_row(
                "SELECT folder_name FROM community_bookmarks WHERE post_id = ?1 AND actor_id = ?2",
                params![post.post_id, vid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| db_err("viewer post bookmark", e))?;
        if let Some(f) = folder {
            post.viewer_bookmarked = true;
            post.viewer_bookmark_folder = Some(f);
        }
    }

    Ok(Some(post))
}

/// Batched post hydration using chunked `IN (...)` queries so feed, trending, search, and
/// thread loads execute a constant number of queries (~4-8 per 200-post batch) instead of
/// 10-13 sequential queries per post.
pub(crate) fn hydrate_post_rows_conn(
    conn: &Connection,
    post_ids: &[String],
    viewer_actor_id: Option<&str>,
) -> Result<Vec<CommunityPostDto>> {
    if post_ids.is_empty() {
        return Ok(Vec::new());
    }

    const HYDRATE_BATCH_SIZE: usize = 200;

    let mut ordered_unique: Vec<&str> = Vec::with_capacity(post_ids.len());
    let mut seen_ids = std::collections::HashSet::with_capacity(post_ids.len());
    for id in post_ids {
        if seen_ids.insert(id.as_str()) {
            ordered_unique.push(id.as_str());
        }
    }

    let mut hydrated_map: HashMap<String, CommunityPostDto> =
        HashMap::with_capacity(ordered_unique.len());

    for chunk in ordered_unique.chunks(HYDRATE_BATCH_SIZE) {
        let ph = sql_in_placeholders(1, chunk.len());

        // 1. Batch-load base posts + authors + communities
        let mut raw_posts: HashMap<String, (CommunityPostDto, Option<String>, bool)> =
            HashMap::with_capacity(chunk.len());
        {
            let sql = format!(
                "SELECT {HYDRATE_POST_SELECT_COLS}
                 FROM community_posts p
                 JOIN community_actors a ON a.actor_id = p.author_actor_id
                 LEFT JOIN communities c ON c.community_id = p.community_id
                 WHERE p.post_id IN ({ph})"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| db_err("prepare batch posts", e))?;
            let rows = stmt
                .query_map(
                    rusqlite::params_from_iter(chunk.iter().copied()),
                    row_to_raw_post,
                )
                .map_err(|e| db_err("query batch posts", e))?;
            for r in rows {
                let (post, poll_json, poll_closed) = r.map_err(|e| db_err("read batch post", e))?;
                raw_posts.insert(post.post_id.clone(), (post, poll_json, poll_closed));
            }
        }
        if raw_posts.is_empty() {
            continue;
        }

        let present_ids: Vec<&str> = chunk
            .iter()
            .copied()
            .filter(|id| raw_posts.contains_key(*id))
            .collect();
        let present_ph = sql_in_placeholders(1, present_ids.len());

        // 2. Batch-load poll tallies & viewer poll votes (only for posts that actually have polls)
        let poll_post_ids: Vec<&str> = present_ids
            .iter()
            .copied()
            .filter(|id| {
                raw_posts
                    .get(*id)
                    .and_then(|(_, pj, _)| pj.as_deref())
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .collect();
        if !poll_post_ids.is_empty() {
            let poll_ph = sql_in_placeholders(1, poll_post_ids.len());
            let mut tallies: HashMap<String, Vec<(String, String, u64)>> = HashMap::new();
            {
                let sql = format!(
                    "SELECT post_id, option_id, actor_kind, COUNT(*)
                     FROM community_poll_votes
                     WHERE post_id IN ({poll_ph})
                     GROUP BY post_id, option_id, actor_kind"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch poll tallies", e))?;
                let rows = stmt
                    .query_map(
                        rusqlite::params_from_iter(poll_post_ids.iter().copied()),
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, i64>(3)?.max(0) as u64,
                            ))
                        },
                    )
                    .map_err(|e| db_err("query batch poll tallies", e))?;
                for r in rows {
                    let (pid, opt_id, kind_str, cnt) =
                        r.map_err(|e| db_err("read batch poll tally", e))?;
                    tallies
                        .entry(pid)
                        .or_default()
                        .push((opt_id, kind_str, cnt));
                }
            }

            let mut viewer_poll_votes: HashMap<String, Vec<String>> = HashMap::new();
            if let Some(vid) = viewer_actor_id {
                let v_ph = sql_in_placeholders(2, poll_post_ids.len());
                let sql = format!(
                    "SELECT post_id, option_id
                     FROM community_poll_votes
                     WHERE actor_id = ?1 AND post_id IN ({v_ph})"
                );
                let mut bind: Vec<&str> = Vec::with_capacity(1 + poll_post_ids.len());
                bind.push(vid);
                bind.extend(poll_post_ids.iter().copied());
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch viewer poll votes", e))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(bind), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .map_err(|e| db_err("query batch viewer poll votes", e))?;
                for r in rows {
                    let (pid, opt_id) = r.map_err(|e| db_err("read batch viewer poll vote", e))?;
                    viewer_poll_votes.entry(pid).or_default().push(opt_id);
                }
            }

            for pid in poll_post_ids {
                if let Some((post, poll_json, poll_closed)) = raw_posts.get_mut(pid) {
                    if let Some(raw) = poll_json.as_deref().filter(|s| !s.trim().is_empty()) {
                        let mut poll: PollDto = serde_json::from_str(raw)?;
                        poll.is_closed = poll.is_closed || *poll_closed;
                        for opt in &mut poll.options {
                            opt.all_votes = 0;
                            opt.human_votes = 0;
                            opt.bot_votes = 0;
                        }
                        if let Some(post_tallies) = tallies.get(pid) {
                            for (opt_id, kind_str, cnt) in post_tallies {
                                if let Some(opt) =
                                    poll.options.iter_mut().find(|o| &o.option_id == opt_id)
                                {
                                    opt.all_votes = opt.all_votes.saturating_add(*cnt);
                                    if kind_str == "human" {
                                        opt.human_votes = opt.human_votes.saturating_add(*cnt);
                                    } else {
                                        opt.bot_votes = opt.bot_votes.saturating_add(*cnt);
                                    }
                                }
                            }
                        }
                        poll.total_votes = poll
                            .options
                            .iter()
                            .fold(0u64, |acc, o| acc.saturating_add(o.all_votes));
                        poll.total_human_votes = poll
                            .options
                            .iter()
                            .fold(0u64, |acc, o| acc.saturating_add(o.human_votes));
                        poll.total_bot_votes = poll
                            .options
                            .iter()
                            .fold(0u64, |acc, o| acc.saturating_add(o.bot_votes));
                        poll.viewer_voted_option_ids =
                            viewer_poll_votes.remove(pid).unwrap_or_default();
                        post.poll = Some(poll);
                    }
                }
            }
        }

        // 3. Batch-load awards for all posts in batch
        {
            let sql = format!(
                "SELECT aw.target_id, aw.award_id, aw.award_kind, aw.icon_emoji,
                        aw.giver_actor_id, a.handle, aw.message, aw.created_at_ms
                 FROM community_awards aw
                 JOIN community_actors a ON a.actor_id = aw.giver_actor_id
                 WHERE aw.target_kind = 'post' AND aw.target_id IN ({present_ph})
                 ORDER BY aw.created_at_ms ASC"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| db_err("prepare batch awards", e))?;
            let rows = stmt
                .query_map(
                    rusqlite::params_from_iter(present_ids.iter().copied()),
                    |r| {
                        let target_id: String = r.get(0)?;
                        let msg: String = r.get(6)?;
                        Ok((
                            target_id,
                            PostAwardDto {
                                award_id: r.get(1)?,
                                award_kind: r.get(2)?,
                                icon_emoji: r.get(3)?,
                                giver_actor_id: r.get(4)?,
                                giver_handle: r.get(5)?,
                                message: (!msg.is_empty()).then_some(msg),
                                created_at_ms: r.get(7)?,
                            },
                        ))
                    },
                )
                .map_err(|e| db_err("query batch awards", e))?;
            for r in rows {
                let (tid, award) = r.map_err(|e| db_err("read batch award", e))?;
                if let Some((post, _, _)) = raw_posts.get_mut(&tid) {
                    post.awards.push(award);
                }
            }
        }

        // 4. Batch-load edit histories for all posts in batch
        {
            let sql = format!(
                "SELECT post_id, revision, previous_title, previous_body_markdown, edited_at_ms
                 FROM community_post_edits
                 WHERE post_id IN ({present_ph})
                 ORDER BY revision ASC"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| db_err("prepare batch post edits", e))?;
            let rows = stmt
                .query_map(
                    rusqlite::params_from_iter(present_ids.iter().copied()),
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            PostEditRevisionDto {
                                revision: r.get::<_, i64>(1)?.max(1) as u32,
                                title: r.get(2)?,
                                body: r.get(3)?,
                                edited_at_ms: r.get(4)?,
                            },
                        ))
                    },
                )
                .map_err(|e| db_err("query batch post edits", e))?;
            for r in rows {
                let (pid, rev) = r.map_err(|e| db_err("read batch post edit", e))?;
                if let Some((post, _, _)) = raw_posts.get_mut(&pid) {
                    post.edit_history.push(rev);
                }
            }
        }

        // 5. Batch-load embedded quote/repost/crosspost summaries (only when present)
        let mut embedded_ids: Vec<String> = Vec::new();
        {
            let mut seen_emb = std::collections::HashSet::new();
            for (post, _, _) in raw_posts.values() {
                for opt_id in [
                    post.quoted_post_id.as_deref(),
                    post.reposted_post_id.as_deref(),
                    post.crosspost_of_id.as_deref(),
                ] {
                    if let Some(eid) = opt_id {
                        if seen_emb.insert(eid.to_string()) {
                            embedded_ids.push(eid.to_string());
                        }
                    }
                }
            }
        }
        if !embedded_ids.is_empty() {
            let mut summaries: HashMap<String, EmbeddedPostSummaryDto> =
                HashMap::with_capacity(embedded_ids.len());
            for emb_chunk in embedded_ids.chunks(HYDRATE_BATCH_SIZE) {
                let emb_ph = sql_in_placeholders(1, emb_chunk.len());
                let sql = format!(
                    "SELECT p.post_id, c.slug, p.author_actor_id, a.handle, a.display_name, a.actor_kind,
                            a.avatar_shape, a.avatar_color, p.title, p.body_markdown, p.post_format,
                            p.score, p.comments_count, p.created_at_ms
                     FROM community_posts p
                     JOIN community_actors a ON a.actor_id = p.author_actor_id
                     LEFT JOIN communities c ON c.community_id = p.community_id
                     WHERE p.post_id IN ({emb_ph})"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch embedded summaries", e))?;
                let rows = stmt
                    .query_map(
                        rusqlite::params_from_iter(emb_chunk.iter().map(String::as_str)),
                        |r| {
                            let kind_str: String = r.get(5)?;
                            let body: String = r.get(9)?;
                            let fmt_str: String = r.get(10)?;
                            Ok(EmbeddedPostSummaryDto {
                                post_id: r.get(0)?,
                                community_slug: r.get(1)?,
                                author_actor_id: r.get(2)?,
                                author_handle: r.get(3)?,
                                author_display_name: r.get(4)?,
                                author_kind: ActorKind::parse(&kind_str)
                                    .unwrap_or(ActorKind::Human),
                                author_avatar_shape: r.get(6)?,
                                author_avatar_color: r.get(7)?,
                                title: r.get(8)?,
                                body_preview: body.chars().take(200).collect(),
                                format: PostFormat::parse(&fmt_str).unwrap_or(PostFormat::Micro),
                                score: r.get(11)?,
                                comments_count: r.get::<_, i64>(12)?.max(0) as u64,
                                created_at_ms: r.get(13)?,
                            })
                        },
                    )
                    .map_err(|e| db_err("query batch embedded summaries", e))?;
                for r in rows {
                    let summary = r.map_err(|e| db_err("read batch embedded summary", e))?;
                    summaries.insert(summary.post_id.clone(), summary);
                }
            }
            for (post, _, _) in raw_posts.values_mut() {
                if let Some(qid) = post.quoted_post_id.as_deref() {
                    post.quoted_post = summaries.get(qid).cloned().map(Box::new);
                }
                if let Some(rid) = post.reposted_post_id.as_deref() {
                    post.reposted_post = summaries.get(rid).cloned().map(Box::new);
                }
                if let Some(xid) = post.crosspost_of_id.as_deref() {
                    post.crosspost_origin = summaries.get(xid).cloned().map(Box::new);
                }
            }
        }

        // 6. Batch-load viewer interaction state (votes, likes, reposts, bookmarks)
        if let Some(vid) = viewer_actor_id {
            let v_ph = sql_in_placeholders(2, present_ids.len());
            let mut bind: Vec<&str> = Vec::with_capacity(1 + present_ids.len());
            bind.push(vid);
            bind.extend(present_ids.iter().copied());

            {
                let sql = format!(
                    "SELECT target_id, direction
                     FROM community_votes
                     WHERE target_kind = 'post' AND actor_id = ?1 AND target_id IN ({v_ph})"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch viewer votes", e))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(bind.iter().copied()), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })
                    .map_err(|e| db_err("query batch viewer votes", e))?;
                for r in rows {
                    let (tid, dir) = r.map_err(|e| db_err("read batch viewer vote", e))?;
                    if let Some((post, _, _)) = raw_posts.get_mut(&tid) {
                        post.viewer_vote = dir.clamp(-1, 1) as i8;
                    }
                }
            }
            {
                let sql = format!(
                    "SELECT target_id
                     FROM community_likes
                     WHERE target_kind = 'post' AND actor_id = ?1 AND target_id IN ({v_ph})"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch viewer likes", e))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(bind.iter().copied()), |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(|e| db_err("query batch viewer likes", e))?;
                for r in rows {
                    let tid = r.map_err(|e| db_err("read batch viewer like", e))?;
                    if let Some((post, _, _)) = raw_posts.get_mut(&tid) {
                        post.viewer_liked = true;
                    }
                }
            }
            {
                let sql = format!(
                    "SELECT original_post_id
                     FROM community_reposts
                     WHERE actor_id = ?1 AND original_post_id IN ({v_ph})"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch viewer reposts", e))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(bind.iter().copied()), |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(|e| db_err("query batch viewer reposts", e))?;
                for r in rows {
                    let pid = r.map_err(|e| db_err("read batch viewer repost", e))?;
                    if let Some((post, _, _)) = raw_posts.get_mut(&pid) {
                        post.viewer_reposted = true;
                    }
                }
            }
            {
                let sql = format!(
                    "SELECT post_id, folder_name
                     FROM community_bookmarks
                     WHERE actor_id = ?1 AND post_id IN ({v_ph})"
                );
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| db_err("prepare batch viewer bookmarks", e))?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(bind.iter().copied()), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .map_err(|e| db_err("query batch viewer bookmarks", e))?;
                for r in rows {
                    let (pid, folder) = r.map_err(|e| db_err("read batch viewer bookmark", e))?;
                    if let Some((post, _, _)) = raw_posts.get_mut(&pid) {
                        post.viewer_bookmarked = true;
                        post.viewer_bookmark_folder = Some(folder);
                    }
                }
            }
        }

        for (pid, (post, _, _)) in raw_posts {
            hydrated_map.insert(pid, post);
        }
    }

    let mut out = Vec::with_capacity(ordered_unique.len());
    for id in ordered_unique {
        if let Some(post) = hydrated_map.remove(id) {
            out.push(post);
        }
    }
    Ok(out)
}

pub fn get_post_conn(
    conn: &Connection,
    post_id: &str,
    viewer_actor_id: Option<&str>,
) -> Result<Option<CommunityPostDto>> {
    hydrate_post_row_conn(conn, post_id, viewer_actor_id)
}

pub fn create_post_tx(
    tx: &Transaction<'_>,
    author_actor_id: &str,
    req: &CreatePostRequest,
    now_ms: i64,
) -> Result<CreatePostResponse> {
    validate_create_post_request(req, now_ms)?;
    let author = get_actor_conn(tx, author_actor_id, None)?.ok_or_else(|| {
        TelegramError::NotFound(format!("author actor '{author_actor_id}' not found"))
    })?;

    let community = if let Some(slug) = req
        .community_slug
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let comm = get_community_conn(tx, slug, Some(author_actor_id))?
            .ok_or_else(|| TelegramError::NotFound(format!("community '{slug}' not found")))?;
        if author.actor_kind.is_bot_like() && !comm.allow_bots {
            return Err(TelegramError::PermissionDenied(format!(
                "community c/{} does not allow bot posts",
                comm.slug
            )));
        }
        if matches!(
            get_member_role_conn(tx, &comm.community_id, author_actor_id)?,
            Some(CommunityMemberRole::Banned | CommunityMemberRole::Muted)
        ) {
            return Err(TelegramError::PermissionDenied(format!(
                "actor '{}' is muted or banned in c/{}",
                author.handle, comm.slug
            )));
        }
        Some(comm)
    } else {
        None
    };

    // Fetch recent bodies for duplicate spam guard
    let recent_bodies: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT body_markdown FROM community_posts WHERE author_actor_id = ?1 ORDER BY created_at_ms DESC LIMIT 5")
            .map_err(|e| db_err("prepare recent bodies", e))?;
        let rows = stmt
            .query_map(params![author_actor_id], |r| r.get::<_, String>(0))
            .map_err(|e| db_err("query recent bodies", e))?;
        let mut v = Vec::new();
        for r in rows {
            v.push(r.map_err(|e| db_err("read recent body", e))?);
        }
        v
    };
    let recent_refs: Vec<&str> = recent_bodies.iter().map(String::as_str).collect();

    let automod_decision = if let Some(ref comm) = community {
        let mut combined_automod_body = req.body.clone();
        for part in &req.thread_parts {
            if !part.body.trim().is_empty() {
                if !combined_automod_body.is_empty() {
                    combined_automod_body.push_str("\n\n");
                }
                combined_automod_body.push_str(&part.body);
            }
        }
        AutoModEngine::evaluate_with_context(
            &comm.automod_rules,
            &author,
            req.title.as_deref(),
            &combined_automod_body,
            now_ms,
            &recent_refs,
            Some(&comm.slug),
        )
    } else {
        Default::default()
    };

    let root_post_id = format!("post_{}", crate::new_simple_id());
    let thread_total = (1 + req.thread_parts.len()) as u32;
    let thread_root_id = (thread_total > 1).then(|| root_post_id.clone());

    let effective_flair = req
        .flair
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| automod_decision.assigned_flair.clone());
    let is_removed = automod_decision.action == AutoModActionKind::Remove;
    let removed_reason = is_removed.then(|| automod_decision.reasons.join("; "));

    let poll_dto = req.poll.as_ref().map(|pi| {
        let dur = if pi.duration_secs == 0 {
            86_400
        } else {
            pi.duration_secs
        };
        PollDto {
            poll_id: format!("poll_{}", crate::new_simple_id()),
            question: pi.question.trim().to_string(),
            options: pi
                .options
                .iter()
                .enumerate()
                .map(|(i, text)| CommunityPollOptionDto {
                    option_id: format!("opt_{i}"),
                    text: text.trim().to_string(),
                    all_votes: 0,
                    human_votes: 0,
                    bot_votes: 0,
                })
                .collect(),
            multi_select: pi.multi_select,
            expires_at_ms: now_ms.saturating_add(dur.saturating_mul(1000)),
            is_closed: false,
            total_votes: 0,
            total_human_votes: 0,
            total_bot_votes: 0,
            viewer_voted_option_ids: Vec::new(),
        }
    });

    let combined = format!("{} {}", req.title.as_deref().unwrap_or(""), req.body);
    let entities = extract_entities(&combined);
    let mut tags: Vec<String> = req
        .tags
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    for htag in entities.hashtags {
        if !tags.contains(&htag) {
            tags.push(htag);
        }
    }

    let hot = reddit_hot(1, 0, now_ms);
    let wilson = wilson_lower_bound(1, 0, 1.96);
    let link_url = req
        .link_preview
        .as_ref()
        .map(|lp| lp.url.clone())
        .or_else(|| entities.urls.first().cloned());

    let effective_visibility = req.visibility;
    let initial_mod_status = if effective_visibility == gpui_telegram_proto::ContentVisibility::Private
        || req.status != PostStatus::Published
    {
        "private_exempt"
    } else {
        "approved"
    };

    tx.execute(
        "INSERT INTO community_posts (
            post_id, community_id, author_actor_id, co_author_actor_id, post_format,
            title, body_markdown, link_url, link_preview_json, media_json, flair_text,
            thread_root_id, parent_post_id, thread_index, thread_total,
            quote_post_id, repost_of_post_id, crosspost_of_post_id,
            poll_json, poll_closes_at_ms, poll_is_closed,
            hashtags_json, mentions_json,
            is_spoiler, is_nsfw, is_removed, removed_reason,
            scheduled_at_ms, status, visibility, moderation_status,
            upvotes, downvotes, score, hot_score, wilson_score,
            created_at_ms, updated_at_ms
         ) VALUES (
            ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,NULL,0,?13,?14,?15,?16,
            ?17,?18,0,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,1,0,1,?29,?30,?31,?31
         )",
        params![
            root_post_id,
            community.as_ref().map(|c| c.community_id.as_str()),
            author_actor_id,
            req.co_author_actor_id,
            req.format.as_str(),
            req.title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            req.body,
            link_url,
            req.link_preview
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            serde_json::to_string(&req.media)?,
            effective_flair,
            thread_root_id,
            i64::from(thread_total),
            req.quoted_post_id,
            req.reposted_post_id,
            req.crosspost_of_id,
            poll_dto.as_ref().map(serde_json::to_string).transpose()?,
            poll_dto.as_ref().map(|p| p.expires_at_ms),
            serde_json::to_string(&tags)?,
            serde_json::to_string(&entities.mentions)?,
            req.is_spoiler as i64,
            req.is_nsfw as i64,
            is_removed as i64,
            removed_reason,
            req.scheduled_at_ms,
            req.status.as_str(),
            effective_visibility.as_str(),
            initial_mod_status,
            hot,
            wilson,
            now_ms,
        ],
    )
    .map_err(|e| db_err("insert post", e))?;

    // Author initial self-upvote (does not grant self-karma)
    tx.execute(
        "INSERT OR IGNORE INTO community_votes (target_kind, target_id, actor_id, direction, updated_at_ms)
         VALUES ('post', ?1, ?2, 1, ?3)",
        params![root_post_id, author_actor_id, now_ms],
    )
    .map_err(|e| db_err("insert initial post vote", e))?;

    if req.status == PostStatus::Published
        && !is_removed
        && effective_visibility == gpui_telegram_proto::ContentVisibility::Public
    {
        tx.execute(
            "UPDATE community_actors SET posts_count = posts_count + 1, updated_at_ms = ?2 WHERE actor_id = ?1",
            params![author_actor_id, now_ms],
        )
        .map_err(|e| db_err("inc actor posts_count", e))?;
        if let Some(ref comm) = community {
            tx.execute(
                "UPDATE communities SET posts_count = posts_count + 1, updated_at_ms = ?2 WHERE community_id = ?1",
                params![comm.community_id, now_ms],
            )
            .map_err(|e| db_err("inc community posts_count", e))?;
        }
        if let Some(qid) = req.quoted_post_id.as_deref() {
            tx.execute(
                "UPDATE community_posts SET quotes_count = quotes_count + 1, updated_at_ms = ?2 WHERE post_id = ?1",
                params![qid, now_ms],
            )
            .map_err(|e| db_err("inc quotes_count", e))?;
            if let Some(orig_author) = tx
                .query_row(
                    "SELECT author_actor_id FROM community_posts WHERE post_id = ?1",
                    params![qid],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(|e| db_err("lookup quoted author", e))?
            {
                insert_notification_conn(
                    tx,
                    &orig_author,
                    author_actor_id,
                    CommunityNotificationKind::Quote,
                    Some(&root_post_id),
                    None,
                    &format!("@{} quoted your post.", author.handle),
                    now_ms,
                )?;
            }
        }
        for mention in &entities.mentions {
            if let Some(mentioned) = get_actor_conn(tx, mention, None)? {
                insert_notification_conn(
                    tx,
                    &mentioned.actor_id,
                    author_actor_id,
                    CommunityNotificationKind::Mention,
                    Some(&root_post_id),
                    None,
                    &format!("@{} mentioned you in a post.", author.handle),
                    now_ms,
                )?;
            }
        }
    }

    if let Some(ref comm) = community {
        if matches!(
            automod_decision.action,
            AutoModActionKind::FlagForReview | AutoModActionKind::Remove
        ) {
            enqueue_mod_item_tx(
                tx,
                &comm.community_id,
                "post",
                &root_post_id,
                None,
                "automod",
                &automod_decision.reasons.join("; "),
                automod_decision
                    .matched_rule_names
                    .first()
                    .map(String::as_str),
                now_ms,
            )?;
        }
    }

    // Create additional X thread parts (2/N .. N/N)
    let mut thread_posts = Vec::with_capacity(req.thread_parts.len());
    let mut prev_id = root_post_id.clone();
    for (idx, part) in req.thread_parts.iter().enumerate() {
        let part_id = format!("post_{}", crate::new_simple_id());
        let part_ts = now_ms.saturating_add((idx + 1) as i64);
        let p_ent = extract_entities(&part.body);
        tx.execute(
            "INSERT INTO community_posts (
                post_id, community_id, author_actor_id, post_format, body_markdown,
                link_preview_json, media_json, thread_root_id, parent_post_id,
                thread_index, thread_total, hashtags_json, mentions_json,
                is_spoiler, is_nsfw, is_removed, removed_reason, scheduled_at_ms,
                status, visibility, moderation_status,
                upvotes, downvotes, score, hot_score, wilson_score,
                created_at_ms, updated_at_ms
             ) VALUES (?1,?2,?3,'micro',?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,1,0,1,?21,?22,?23,?23)",
            params![
                part_id,
                community.as_ref().map(|c| c.community_id.as_str()),
                author_actor_id,
                part.body,
                part.link_preview.as_ref().map(serde_json::to_string).transpose()?,
                serde_json::to_string(&part.media)?,
                root_post_id,
                prev_id,
                (idx + 1) as i64,
                i64::from(thread_total),
                serde_json::to_string(&p_ent.hashtags)?,
                serde_json::to_string(&p_ent.mentions)?,
                req.is_spoiler as i64,
                req.is_nsfw as i64,
                is_removed as i64,
                removed_reason,
                req.scheduled_at_ms,
                req.status.as_str(),
                effective_visibility.as_str(),
                initial_mod_status,
                reddit_hot(1, 0, part_ts),
                wilson_lower_bound(1, 0, 1.96),
                part_ts,
            ],
        )
        .map_err(|e| db_err("insert thread part", e))?;
        // Author initial self-upvote for each thread part (prevents self double-upvoting 1 -> 2)
        tx.execute(
            "INSERT OR IGNORE INTO community_votes (target_kind, target_id, actor_id, direction, updated_at_ms)
             VALUES ('post', ?1, ?2, 1, ?3)",
            params![part_id, author_actor_id, part_ts],
        )
        .map_err(|e| db_err("insert initial thread part vote", e))?;
        if let Some(tp) = hydrate_post_row_conn(tx, &part_id, Some(author_actor_id))? {
            thread_posts.push(tp);
        }
        prev_id = part_id;
    }

    let post = hydrate_post_row_conn(tx, &root_post_id, Some(author_actor_id))?
        .ok_or_else(|| TelegramError::Internal("created post missing".to_string()))?;

    Ok(CreatePostResponse {
        post,
        thread_posts,
        automod_action: automod_decision.action,
        automod_note: (!automod_decision.reasons.is_empty())
            .then(|| automod_decision.reasons.join("; ")),
    })
}

pub fn update_post_tx(
    tx: &Transaction<'_>,
    post_id: &str,
    editor_actor_id: &str,
    patch: &UpdatePostRequest,
    now_ms: i64,
) -> Result<CommunityPostDto> {
    let existing = hydrate_post_row_conn(tx, post_id, Some(editor_actor_id))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;
    let is_author = existing.author_actor_id == editor_actor_id;
    let is_mod = match existing.community_id.as_deref() {
        Some(cid) => get_member_role_conn(tx, cid, editor_actor_id)?
            .is_some_and(CommunityMemberRole::is_moderator),
        None => false,
    };
    if !is_author && !is_mod {
        return Err(TelegramError::PermissionDenied(
            "only the post author or a community moderator may edit this post".to_string(),
        ));
    }
    if existing.status == PostStatus::Deleted {
        return Err(TelegramError::Validation(
            "cannot edit a deleted post".to_string(),
        ));
    }

    let new_title = patch.title.clone().or_else(|| existing.title.clone());
    let new_body = patch.body.clone().unwrap_or_else(|| existing.body.clone());
    let new_flair = patch.flair.clone().or_else(|| existing.flair.clone());
    let new_nsfw = patch.is_nsfw.unwrap_or(existing.is_nsfw);
    let new_spoiler = patch.is_spoiler.unwrap_or(existing.is_spoiler);
    let new_status = patch.status.unwrap_or(existing.status);
    let new_visibility = patch.visibility.unwrap_or(existing.visibility);
    let new_sched = patch.scheduled_at_ms.or(existing.scheduled_at_ms);

    if new_status == PostStatus::Deleted {
        return Err(TelegramError::Validation(
            "use delete_post to delete a post".to_string(),
        ));
    }
    if new_status == PostStatus::Scheduled && new_sched.is_none() {
        return Err(TelegramError::Validation(
            "scheduled posts must specify scheduled_at_ms".to_string(),
        ));
    }
    if new_title
        .as_deref()
        .is_some_and(|t| t.trim().chars().count() > 300)
    {
        return Err(TelegramError::Validation(
            "post title must be <= 300 characters".to_string(),
        ));
    }
    if new_body.trim().chars().count() > crate::model::MAX_ARTICLE_BODY_CHARS {
        return Err(TelegramError::Validation(format!(
            "post body exceeds {} characters",
            crate::model::MAX_ARTICLE_BODY_CHARS
        )));
    }

    let next_rev: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) + 1 FROM community_post_edits WHERE post_id = ?1",
            params![post_id],
            |r| r.get(0),
        )
        .map_err(|e| db_err("next post revision", e))?;
    tx.execute(
        "INSERT INTO community_post_edits (edit_id, post_id, revision, editor_actor_id, previous_title, previous_body_markdown, edit_reason, edited_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7)",
        params![
            format!("edit_{}", crate::new_simple_id()),
            post_id,
            next_rev,
            editor_actor_id,
            existing.title,
            existing.body,
            now_ms,
        ],
    )
    .map_err(|e| db_err("record post edit snapshot", e))?;

    let ent = extract_entities(&format!(
        "{} {}",
        new_title.as_deref().unwrap_or(""),
        new_body
    ));

    let next_mod_status = if new_visibility == gpui_telegram_proto::ContentVisibility::Private
        || new_status != PostStatus::Published
    {
        "private_exempt"
    } else {
        "approved"
    };

    tx.execute(
        "UPDATE community_posts SET
            title=?2, body_markdown=?3, flair_text=?4, is_nsfw=?5, is_spoiler=?6,
            status=?7, visibility=?8, moderation_status=?9, scheduled_at_ms=?10,
            hashtags_json=?11, mentions_json=?12,
            edited_at_ms=?13, updated_at_ms=?13
         WHERE post_id=?1",
        params![
            post_id,
            new_title,
            new_body,
            new_flair,
            new_nsfw as i64,
            new_spoiler as i64,
            new_status.as_str(),
            new_visibility.as_str(),
            next_mod_status,
            new_sched,
            serde_json::to_string(&ent.hashtags)?,
            serde_json::to_string(&ent.mentions)?,
            now_ms,
        ],
    )
    .map_err(|e| db_err("update post", e))?;

    // Maintain accurate posts_count on Draft/Scheduled/Private <-> Public Published transitions
    let was_public_live = existing.status == PostStatus::Published
        && !existing.is_removed
        && existing.visibility == gpui_telegram_proto::ContentVisibility::Public;
    let now_public_live = new_status == PostStatus::Published
        && !existing.is_removed
        && new_visibility == gpui_telegram_proto::ContentVisibility::Public;
    if !was_public_live && now_public_live {
        tx.execute(
            "UPDATE community_actors SET posts_count = posts_count + 1, updated_at_ms = ?2 WHERE actor_id = ?1",
            params![existing.author_actor_id, now_ms],
        )
        .map_err(|e| db_err("inc actor posts_count on publish", e))?;
        if let Some(cid) = existing.community_id.as_deref() {
            tx.execute(
                "UPDATE communities SET posts_count = posts_count + 1, updated_at_ms = ?2 WHERE community_id = ?1",
                params![cid, now_ms],
            )
            .map_err(|e| db_err("inc community posts_count on publish", e))?;
        }
    } else if was_public_live && !now_public_live {
        tx.execute(
            "UPDATE community_actors SET posts_count = MAX(0, posts_count - 1), updated_at_ms = ?2 WHERE actor_id = ?1",
            params![existing.author_actor_id, now_ms],
        )
        .map_err(|e| db_err("dec actor posts_count on unpublish", e))?;
        if let Some(cid) = existing.community_id.as_deref() {
            tx.execute(
                "UPDATE communities SET posts_count = MAX(0, posts_count - 1), updated_at_ms = ?2 WHERE community_id = ?1",
                params![cid, now_ms],
            )
            .map_err(|e| db_err("dec community posts_count on unpublish", e))?;
        }
    }

    hydrate_post_row_conn(tx, post_id, Some(editor_actor_id))?
        .ok_or_else(|| TelegramError::Internal("updated post missing".to_string()))
}

pub fn delete_post_tx(
    tx: &Transaction<'_>,
    post_id: &str,
    actor_id: &str,
    now_ms: i64,
) -> Result<bool> {
    let existing = hydrate_post_row_conn(tx, post_id, Some(actor_id))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;
    let is_author = existing.author_actor_id == actor_id;
    let is_mod = match existing.community_id.as_deref() {
        Some(cid) => {
            get_member_role_conn(tx, cid, actor_id)?.is_some_and(CommunityMemberRole::is_moderator)
        }
        None => false,
    };
    if !is_author && !is_mod {
        return Err(TelegramError::PermissionDenied(
            "only the post author or a moderator may delete this post".to_string(),
        ));
    }
    if existing.status == PostStatus::Deleted {
        return Ok(false);
    }
    tx.execute(
        "UPDATE community_posts SET status = 'deleted', is_removed = 1, updated_at_ms = ?2 WHERE post_id = ?1",
        params![post_id, now_ms],
    )
    .map_err(|e| db_err("soft delete post", e))?;

    if existing.status == PostStatus::Published && !existing.is_removed {
        tx.execute(
            "UPDATE community_actors SET posts_count = MAX(0, posts_count - 1) WHERE actor_id = ?1",
            params![existing.author_actor_id],
        )
        .map_err(|e| db_err("dec actor posts_count", e))?;
        if let Some(cid) = existing.community_id.as_deref() {
            tx.execute(
                "UPDATE communities SET posts_count = MAX(0, posts_count - 1) WHERE community_id = ?1",
                params![cid],
            )
            .map_err(|e| db_err("dec community posts_count", e))?;
        }
    }
    Ok(true)
}

pub fn vote_post_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    post_id: &str,
    direction: i8,
    now_ms: i64,
) -> Result<VoteResponse> {
    if !matches!(direction, -1 | 0 | 1) {
        return Err(TelegramError::Validation(
            "vote direction must be -1, 0, or 1".to_string(),
        ));
    }
    let (author_id, comm_slug, mut up, mut down, created_at_ms, hashtags_json, title_opt, body_md): (
        String,
        Option<String>,
        i64,
        i64,
        i64,
        String,
        Option<String>,
        String,
    ) = tx
        .query_row(
            "SELECT p.author_actor_id, c.slug, p.upvotes, p.downvotes, p.created_at_ms, p.hashtags_json, p.title, p.body_markdown
             FROM community_posts p
             LEFT JOIN communities c ON c.community_id = p.community_id
             WHERE p.post_id = ?1",
            params![post_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()
        .map_err(|e| db_err("lookup post for vote", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;

    let prev_dir: i8 = tx
        .query_row(
            "SELECT direction FROM community_votes WHERE target_kind = 'post' AND target_id = ?1 AND actor_id = ?2",
            params![post_id, actor_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| db_err("lookup prior post vote", e))?
        .unwrap_or(0) as i8;

    let d_up = i64::from(direction == 1) - i64::from(prev_dir == 1);
    let d_down = i64::from(direction == -1) - i64::from(prev_dir == -1);
    let d_score = i64::from(direction) - i64::from(prev_dir);

    if direction == 0 {
        tx.execute(
            "DELETE FROM community_votes WHERE target_kind = 'post' AND target_id = ?1 AND actor_id = ?2",
            params![post_id, actor_id],
        )
        .map_err(|e| db_err("delete post vote", e))?;
    } else {
        tx.execute(
            "INSERT INTO community_votes (target_kind, target_id, actor_id, direction, updated_at_ms)
             VALUES ('post', ?1, ?2, ?3, ?4)
             ON CONFLICT(target_kind, target_id, actor_id) DO UPDATE SET direction = excluded.direction, updated_at_ms = excluded.updated_at_ms",
            params![post_id, actor_id, i64::from(direction), now_ms],
        )
        .map_err(|e| db_err("upsert post vote", e))?;
    }

    up = (up + d_up).max(0);
    down = (down + d_down).max(0);
    let score = up - down;
    let hot = reddit_hot(up, down, created_at_ms);
    let wilson = wilson_lower_bound(up, down, 1.96);

    tx.execute(
        "UPDATE community_posts SET upvotes=?2, downvotes=?3, score=?4, hot_score=?5, wilson_score=?6, updated_at_ms=?7 WHERE post_id=?1",
        params![post_id, up, down, score, hot, wilson, now_ms],
    )
    .map_err(|e| db_err("update post vote counts", e))?;

    // Self-votes NEVER grant or remove karma
    if author_id != actor_id && d_score != 0 {
        tx.execute(
            "UPDATE community_actors SET post_karma = post_karma + ?2, updated_at_ms = ?3 WHERE actor_id = ?1",
            params![author_id, d_score, now_ms],
        )
        .map_err(|e| db_err("update post_karma", e))?;
        let aff_delta = if direction == 1 {
            1.5
        } else if direction == -1 {
            -1.5
        } else {
            0.0
        };
        bump_affinity_conn(tx, actor_id, "author", &author_id, aff_delta, now_ms)?;
        if let Some(slug) = comm_slug.as_deref() {
            bump_affinity_conn(tx, actor_id, "community", slug, aff_delta * 0.7, now_ms)?;
        }
        let tags = extract_normalized_post_tags(&hashtags_json, title_opt.as_deref(), &body_md);
        bump_post_tags_affinity_conn(tx, actor_id, &tags, aff_delta * 0.65, now_ms)?;
    }

    Ok(VoteResponse {
        target_id: post_id.to_string(),
        direction,
        upvotes: up,
        downvotes: down,
        score,
    })
}

pub fn toggle_like_post_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    post_id: &str,
    now_ms: i64,
) -> Result<ToggleActionResponse> {
    let (author_id, comm_slug, hashtags_json, title_opt, body_md): (
        String,
        Option<String>,
        String,
        Option<String>,
        String,
    ) = tx
        .query_row(
            "SELECT p.author_actor_id, c.slug, p.hashtags_json, p.title, p.body_markdown
             FROM community_posts p
             LEFT JOIN communities c ON c.community_id = p.community_id
             WHERE p.post_id = ?1",
            params![post_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|e| db_err("lookup post for like", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;

    let deleted = tx
        .execute(
            "DELETE FROM community_likes WHERE target_kind = 'post' AND target_id = ?1 AND actor_id = ?2",
            params![post_id, actor_id],
        )
        .map_err(|e| db_err("delete post like", e))?;
    let active = if deleted == 1 {
        tx.execute(
            "UPDATE community_posts SET likes_count = MAX(0, likes_count - 1) WHERE post_id = ?1",
            params![post_id],
        )
        .map_err(|e| db_err("dec post likes", e))?;
        false
    } else {
        tx.execute(
            "INSERT INTO community_likes (target_kind, target_id, actor_id, created_at_ms) VALUES ('post', ?1, ?2, ?3)",
            params![post_id, actor_id, now_ms],
        )
        .map_err(|e| db_err("insert post like", e))?;
        tx.execute(
            "UPDATE community_posts SET likes_count = likes_count + 1 WHERE post_id = ?1",
            params![post_id],
        )
        .map_err(|e| db_err("inc post likes", e))?;
        if author_id != actor_id {
            bump_affinity_conn(tx, actor_id, "author", &author_id, 1.0, now_ms)?;
        }
        if let Some(slug) = comm_slug.as_deref() {
            bump_affinity_conn(tx, actor_id, "community", slug, 0.7, now_ms)?;
        }
        let tags = extract_normalized_post_tags(&hashtags_json, title_opt.as_deref(), &body_md);
        bump_post_tags_affinity_conn(tx, actor_id, &tags, 0.65, now_ms)?;
        true
    };
    let count: i64 = tx
        .query_row(
            "SELECT likes_count FROM community_posts WHERE post_id = ?1",
            params![post_id],
            |r| r.get(0),
        )
        .map_err(|e| db_err("read post likes_count", e))?;
    Ok(ToggleActionResponse {
        target_id: post_id.to_string(),
        active,
        count: count.max(0) as u64,
    })
}

pub fn toggle_repost_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    post_id: &str,
    now_ms: i64,
) -> Result<RepostResponse> {
    let (author_id, comm_slug, hashtags_json, title_opt, body_md): (
        String,
        Option<String>,
        String,
        Option<String>,
        String,
    ) = tx
        .query_row(
            "SELECT p.author_actor_id, c.slug, p.hashtags_json, p.title, p.body_markdown
             FROM community_posts p
             LEFT JOIN communities c ON c.community_id = p.community_id
             WHERE p.post_id = ?1",
            params![post_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|e| db_err("lookup post for repost", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;
    let actor = get_actor_conn(tx, actor_id, None)?
        .ok_or_else(|| TelegramError::NotFound(format!("actor '{actor_id}' not found")))?;

    let deleted = tx
        .execute(
            "DELETE FROM community_reposts WHERE actor_id = ?1 AND original_post_id = ?2",
            params![actor_id, post_id],
        )
        .map_err(|e| db_err("delete repost", e))?;
    let reposted = if deleted == 1 {
        tx.execute("UPDATE community_posts SET reposts_count = MAX(0, reposts_count - 1) WHERE post_id = ?1", params![post_id])
            .map_err(|e| db_err("dec reposts_count", e))?;
        false
    } else {
        tx.execute(
            "INSERT INTO community_reposts (actor_id, original_post_id, repost_post_id, created_at_ms) VALUES (?1, ?2, NULL, ?3)",
            params![actor_id, post_id, now_ms],
        )
        .map_err(|e| db_err("insert repost", e))?;
        tx.execute(
            "UPDATE community_posts SET reposts_count = reposts_count + 1 WHERE post_id = ?1",
            params![post_id],
        )
        .map_err(|e| db_err("inc reposts_count", e))?;
        if author_id != actor_id {
            bump_affinity_conn(tx, actor_id, "author", &author_id, 2.5, now_ms)?;
        }
        if let Some(slug) = comm_slug.as_deref() {
            bump_affinity_conn(tx, actor_id, "community", slug, 1.75, now_ms)?;
        }
        let tags = extract_normalized_post_tags(&hashtags_json, title_opt.as_deref(), &body_md);
        bump_post_tags_affinity_conn(tx, actor_id, &tags, 1.5, now_ms)?;
        insert_notification_conn(
            tx,
            &author_id,
            actor_id,
            CommunityNotificationKind::Repost,
            Some(post_id),
            None,
            &format!("@{} reposted your post.", actor.handle),
            now_ms,
        )?;
        true
    };
    let count: i64 = tx
        .query_row(
            "SELECT reposts_count FROM community_posts WHERE post_id = ?1",
            params![post_id],
            |r| r.get(0),
        )
        .map_err(|e| db_err("read reposts_count", e))?;
    Ok(RepostResponse {
        post_id: post_id.to_string(),
        reposted,
        reposts_count: count.max(0) as u64,
        repost_post_id: None,
    })
}

pub fn toggle_bookmark_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    post_id: &str,
    folder_name: Option<&str>,
    force_remove: Option<bool>,
    now_ms: i64,
) -> Result<BookmarkResponse> {
    let (author_id, comm_slug, hashtags_json, title_opt, body_md): (
        String,
        Option<String>,
        String,
        Option<String>,
        String,
    ) = tx
        .query_row(
            "SELECT p.author_actor_id, c.slug, p.hashtags_json, p.title, p.body_markdown
             FROM community_posts p
             LEFT JOIN communities c ON c.community_id = p.community_id
             WHERE p.post_id = ?1",
            params![post_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|e| db_err("lookup post for bookmark", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;
    let folder = folder_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("All")
        .to_string();

    let exists: Option<String> = tx
        .query_row(
            "SELECT folder_name FROM community_bookmarks WHERE actor_id = ?1 AND post_id = ?2",
            params![actor_id, post_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| db_err("check bookmark", e))?;

    let should_remove = force_remove.unwrap_or_else(|| exists.is_some() && folder_name.is_none());
    let bookmarked = if should_remove {
        let del = tx
            .execute(
                "DELETE FROM community_bookmarks WHERE actor_id = ?1 AND post_id = ?2",
                params![actor_id, post_id],
            )
            .map_err(|e| db_err("delete bookmark", e))?;
        if del == 1 {
            tx.execute("UPDATE community_posts SET bookmarks_count = MAX(0, bookmarks_count - 1) WHERE post_id = ?1", params![post_id])
                .map_err(|e| db_err("dec bookmarks_count", e))?;
        }
        false
    } else {
        tx.execute(
            "INSERT INTO community_bookmarks (actor_id, post_id, folder_name, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(actor_id, post_id) DO UPDATE SET folder_name = excluded.folder_name",
            params![actor_id, post_id, folder, now_ms],
        )
        .map_err(|e| db_err("upsert bookmark", e))?;
        if exists.is_none() {
            tx.execute("UPDATE community_posts SET bookmarks_count = bookmarks_count + 1 WHERE post_id = ?1", params![post_id])
                .map_err(|e| db_err("inc bookmarks_count", e))?;
            if author_id != actor_id {
                bump_affinity_conn(tx, actor_id, "author", &author_id, 2.0, now_ms)?;
            }
            if let Some(slug) = comm_slug.as_deref() {
                bump_affinity_conn(tx, actor_id, "community", slug, 1.4, now_ms)?;
            }
            let tags = extract_normalized_post_tags(&hashtags_json, title_opt.as_deref(), &body_md);
            bump_post_tags_affinity_conn(tx, actor_id, &tags, 1.3, now_ms)?;
        }
        true
    };
    let count: i64 = tx
        .query_row(
            "SELECT bookmarks_count FROM community_posts WHERE post_id = ?1",
            params![post_id],
            |r| r.get(0),
        )
        .map_err(|e| db_err("read bookmarks_count", e))?;
    Ok(BookmarkResponse {
        post_id: post_id.to_string(),
        bookmarked,
        folder,
        bookmarks_count: count.max(0) as u64,
    })
}

pub fn vote_poll_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    post_id: &str,
    option_ids: &[String],
    now_ms: i64,
) -> Result<PollDto> {
    let voter = get_actor_conn(tx, actor_id, None)?
        .ok_or_else(|| TelegramError::NotFound(format!("actor '{actor_id}' not found")))?;
    let (poll_json, poll_closed): (Option<String>, bool) = tx
        .query_row(
            "SELECT poll_json, poll_is_closed FROM community_posts WHERE post_id = ?1",
            params![post_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()
        .map_err(|e| db_err("lookup post poll", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("post '{post_id}' not found")))?;

    let mut poll = load_poll_for_post_conn(
        tx,
        post_id,
        poll_json.as_deref(),
        poll_closed,
        Some(actor_id),
    )?
    .ok_or_else(|| {
        TelegramError::Validation(format!("post '{post_id}' does not contain a poll"))
    })?;
    let prev = poll.viewer_voted_option_ids.clone();

    apply_poll_vote(&mut poll, voter.actor_kind, option_ids, &prev, now_ms)?;

    tx.execute(
        "DELETE FROM community_poll_votes WHERE post_id = ?1 AND actor_id = ?2",
        params![post_id, actor_id],
    )
    .map_err(|e| db_err("clear prior poll votes", e))?;
    for opt_id in &poll.viewer_voted_option_ids {
        tx.execute(
            "INSERT INTO community_poll_votes (post_id, actor_id, option_id, actor_kind, voted_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![post_id, actor_id, opt_id, voter.actor_kind.as_str(), now_ms],
        )
        .map_err(|e| db_err("insert poll vote", e))?;
    }

    tx.execute(
        "UPDATE community_posts SET poll_json = ?2, updated_at_ms = ?3 WHERE post_id = ?1",
        params![post_id, serde_json::to_string(&poll)?, now_ms],
    )
    .map_err(|e| db_err("persist poll json", e))?;

    Ok(poll)
}

pub fn give_award_tx(
    tx: &Transaction<'_>,
    giver_actor_id: &str,
    target_kind: &str,
    target_id: &str,
    req: &GiveAwardRequest,
    now_ms: i64,
) -> Result<Vec<PostAwardDto>> {
    if !matches!(target_kind, "post" | "comment") {
        return Err(TelegramError::Validation(
            "target_kind must be 'post' or 'comment'".to_string(),
        ));
    }
    let giver = get_actor_conn(tx, giver_actor_id, None)?
        .ok_or_else(|| TelegramError::NotFound(format!("giver '{giver_actor_id}' not found")))?;
    let (recipient_actor_id, post_id_for_notif): (String, String) = if target_kind == "post" {
        let a: String = tx
            .query_row(
                "SELECT author_actor_id FROM community_posts WHERE post_id = ?1",
                params![target_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| db_err("lookup post author for award", e))?
            .ok_or_else(|| TelegramError::NotFound(format!("post '{target_id}' not found")))?;
        (a, target_id.to_string())
    } else {
        tx.query_row(
            "SELECT author_actor_id, post_id FROM community_comments WHERE comment_id = ?1",
            params![target_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| db_err("lookup comment author for award", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("comment '{target_id}' not found")))?
    };

    let kind = req.award_kind.trim().to_lowercase();
    let (icon_emoji, karma_bonus) = match kind.as_str() {
        "gold" => ("🏆", 25_i64),
        "silver" => ("🥈", 10_i64),
        "spark" | "insightful" => ("💡", 15_i64),
        "rocket" | "boost" => ("🚀", 20_i64),
        _ => ("🌟", 10_i64),
    };
    let award_id = format!("aw_{}", crate::new_simple_id());
    tx.execute(
        "INSERT INTO community_awards (award_id, target_kind, target_id, giver_actor_id, recipient_actor_id, award_kind, icon_emoji, message, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            award_id,
            target_kind,
            target_id,
            giver_actor_id,
            recipient_actor_id,
            if kind.is_empty() { "gold" } else { kind.as_str() },
            icon_emoji,
            req.message.as_deref().unwrap_or(""),
            now_ms,
        ],
    )
    .map_err(|e| db_err("insert award", e))?;

    if target_kind == "post" {
        tx.execute(
            "UPDATE community_posts SET awards_count = awards_count + 1 WHERE post_id = ?1",
            params![target_id],
        )
        .map_err(|e| db_err("inc post awards_count", e))?;
    } else {
        tx.execute(
            "UPDATE community_comments SET awards_count = awards_count + 1 WHERE comment_id = ?1",
            params![target_id],
        )
        .map_err(|e| db_err("inc comment awards_count", e))?;
    }
    if recipient_actor_id != giver_actor_id {
        tx.execute(
            "UPDATE community_actors SET awardee_karma = awardee_karma + ?2, updated_at_ms = ?3 WHERE actor_id = ?1",
            params![recipient_actor_id, karma_bonus, now_ms],
        )
        .map_err(|e| db_err("inc awardee_karma", e))?;
        insert_notification_conn(
            tx,
            &recipient_actor_id,
            giver_actor_id,
            CommunityNotificationKind::Award,
            Some(&post_id_for_notif),
            (target_kind == "comment").then_some(target_id),
            &format!("@{} gave you a {icon_emoji} award!", giver.handle),
            now_ms,
        )?;
    }

    load_awards_conn(tx, target_kind, target_id)
}

pub fn publish_due_scheduled_posts_tx(
    tx: &Transaction<'_>,
    now_ms: i64,
) -> Result<Vec<CommunityPostDto>> {
    let mut stmt = tx
        .prepare(
            "SELECT post_id, author_actor_id, community_id, upvotes, downvotes, is_removed, thread_index
             FROM community_posts
             WHERE status = 'scheduled' AND scheduled_at_ms IS NOT NULL AND scheduled_at_ms <= ?1
             ORDER BY scheduled_at_ms ASC, thread_index ASC",
        )
        .map_err(|e| db_err("prepare due scheduled posts", e))?;
    let due: Vec<(String, String, Option<String>, i64, i64, i64, i64)> = stmt
        .query_map(params![now_ms], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(|e| db_err("query due scheduled posts", e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| db_err("collect due scheduled posts", e))?;
    drop(stmt);

    let mut published = Vec::with_capacity(due.len());
    for (post_id, author_id, comm_id, up, down, is_removed, thread_index) in due {
        let publish_ts = now_ms.saturating_add(thread_index.max(0));
        let hot = reddit_hot(up, down, publish_ts);
        tx.execute(
            "UPDATE community_posts SET status = 'published', hot_score = ?2, created_at_ms = ?3, updated_at_ms = ?3 WHERE post_id = ?1",
            params![post_id, hot, publish_ts],
        )
        .map_err(|e| db_err("publish scheduled post", e))?;
        if is_removed == 0 && thread_index == 0 {
            tx.execute(
                "UPDATE community_actors SET posts_count = posts_count + 1, updated_at_ms = ?2 WHERE actor_id = ?1",
                params![author_id, publish_ts],
            )
            .map_err(|e| db_err("inc actor posts on publish", e))?;
            if let Some(cid) = comm_id {
                tx.execute(
                    "UPDATE communities SET posts_count = posts_count + 1, updated_at_ms = ?2 WHERE community_id = ?1",
                    params![cid, publish_ts],
                )
                .map_err(|e| db_err("inc community posts on publish", e))?;
            }
        }
        if let Some(p) = hydrate_post_row_conn(tx, &post_id, None)? {
            published.push(p);
        }
    }
    Ok(published)
}

pub fn close_expired_polls_tx(tx: &Transaction<'_>, now_ms: i64) -> Result<Vec<String>> {
    let mut stmt = tx
        .prepare(
            "SELECT post_id FROM community_posts
             WHERE poll_is_closed = 0 AND poll_closes_at_ms IS NOT NULL AND poll_closes_at_ms <= ?1",
        )
        .map_err(|e| db_err("prepare expired polls", e))?;
    let ids: Vec<String> = stmt
        .query_map(params![now_ms], |r| r.get::<_, String>(0))
        .map_err(|e| db_err("query expired polls", e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| db_err("collect expired polls", e))?;
    drop(stmt);

    for pid in &ids {
        tx.execute(
            "UPDATE community_posts SET poll_is_closed = 1, updated_at_ms = ?2 WHERE post_id = ?1",
            params![pid, now_ms],
        )
        .map_err(|e| db_err("close expired poll", e))?;
    }
    Ok(ids)
}

/// Checks whether `media_id` is referenced by any public published post, comment, actor avatar/banner,
/// or community icon/banner (M2 public media access) in O(log N) via partial indexes and `comm_media_ref_index`.
pub fn is_media_referenced_publicly_conn(conn: &Connection, media_id: &str) -> Result<bool> {
    let trimmed = media_id.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }

    let actor_avatar_hit: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM community_actors WHERE avatar_media_id = ?1 LIMIT 1)",
            params![trimmed],
            |r| r.get(0),
        )
        .map_err(|e| db_err("check actor avatar media ref", e))?;
    if actor_avatar_hit != 0 {
        return Ok(true);
    }

    let actor_banner_hit: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM community_actors WHERE banner_media_id = ?1 LIMIT 1)",
            params![trimmed],
            |r| r.get(0),
        )
        .map_err(|e| db_err("check actor banner media ref", e))?;
    if actor_banner_hit != 0 {
        return Ok(true);
    }

    let comm_icon_hit: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM communities WHERE icon_media_id = ?1 LIMIT 1)",
            params![trimmed],
            |r| r.get(0),
        )
        .map_err(|e| db_err("check community icon media ref", e))?;
    if comm_icon_hit != 0 {
        return Ok(true);
    }

    let comm_banner_hit: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM communities WHERE banner_media_id = ?1 LIMIT 1)",
            params![trimmed],
            |r| r.get(0),
        )
        .map_err(|e| db_err("check community banner media ref", e))?;
    if comm_banner_hit != 0 {
        return Ok(true);
    }

    // Use CROSS JOIN to force SQLite to drive from `comm_media_ref_index(media_id, source_kind)`
    // instead of scanning all published posts via `idx_community_posts_feed_new` when un-analyzed.
    let post_hit: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1
                FROM comm_media_ref_index r
                CROSS JOIN community_posts p ON p.post_id = r.source_id
                WHERE r.media_id = ?1
                  AND r.source_kind = 'post'
                  AND p.status = 'published'
                  AND p.is_removed = 0
                  AND p.visibility != 'private'
                LIMIT 1
            )",
            params![trimmed],
            |r| r.get(0),
        )
        .map_err(|e| db_err("check post media ref", e))?;
    if post_hit != 0 {
        return Ok(true);
    }

    let comment_hit: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1
                FROM comm_media_ref_index r
                CROSS JOIN community_comments c ON c.comment_id = r.source_id
                CROSS JOIN community_posts p ON p.post_id = c.post_id
                WHERE r.media_id = ?1
                  AND r.source_kind = 'comment'
                  AND c.is_removed = 0
                  AND c.is_deleted = 0
                  AND p.status = 'published'
                  AND p.is_removed = 0
                LIMIT 1
            )",
            params![trimmed],
            |r| r.get(0),
        )
        .map_err(|e| db_err("check comment media ref", e))?;

    Ok(comment_hit != 0)
}

impl CommunityStore {
    pub fn create_post(
        &self,
        author_actor_id: &str,
        req: &CreatePostRequest,
        now_ms: i64,
    ) -> Result<CreatePostResponse> {
        self.with_transaction(|tx| create_post_tx(tx, author_actor_id, req, now_ms))
    }

    pub fn get_post(
        &self,
        post_id: &str,
        viewer_actor_id: Option<&str>,
    ) -> Result<Option<CommunityPostDto>> {
        self.with_conn(|conn| get_post_conn(conn, post_id, viewer_actor_id))
    }

    pub fn update_post(
        &self,
        post_id: &str,
        editor_actor_id: &str,
        patch: &UpdatePostRequest,
        now_ms: i64,
    ) -> Result<CommunityPostDto> {
        self.with_transaction(|tx| update_post_tx(tx, post_id, editor_actor_id, patch, now_ms))
    }

    pub fn list_post_edits(&self, post_id: &str) -> Result<Vec<PostEditRevisionDto>> {
        self.with_conn(|conn| list_post_edits_conn(conn, post_id))
    }

    pub fn delete_post(&self, post_id: &str, actor_id: &str, now_ms: i64) -> Result<bool> {
        self.with_transaction(|tx| delete_post_tx(tx, post_id, actor_id, now_ms))
    }

    pub fn vote_post(
        &self,
        actor_id: &str,
        post_id: &str,
        direction: i8,
        now_ms: i64,
    ) -> Result<VoteResponse> {
        self.with_transaction(|tx| vote_post_tx(tx, actor_id, post_id, direction, now_ms))
    }

    pub fn toggle_like_post(
        &self,
        actor_id: &str,
        post_id: &str,
        now_ms: i64,
    ) -> Result<ToggleActionResponse> {
        self.with_transaction(|tx| toggle_like_post_tx(tx, actor_id, post_id, now_ms))
    }

    pub fn toggle_repost(
        &self,
        actor_id: &str,
        post_id: &str,
        now_ms: i64,
    ) -> Result<RepostResponse> {
        self.with_transaction(|tx| toggle_repost_tx(tx, actor_id, post_id, now_ms))
    }

    pub fn toggle_bookmark(
        &self,
        actor_id: &str,
        post_id: &str,
        folder_name: Option<&str>,
        force_remove: Option<bool>,
        now_ms: i64,
    ) -> Result<BookmarkResponse> {
        self.with_transaction(|tx| {
            toggle_bookmark_tx(tx, actor_id, post_id, folder_name, force_remove, now_ms)
        })
    }

    pub fn vote_poll(
        &self,
        actor_id: &str,
        post_id: &str,
        option_ids: &[String],
        now_ms: i64,
    ) -> Result<PollDto> {
        self.with_transaction(|tx| vote_poll_tx(tx, actor_id, post_id, option_ids, now_ms))
    }

    pub fn give_award(
        &self,
        giver_actor_id: &str,
        target_kind: &str,
        target_id: &str,
        req: &GiveAwardRequest,
        now_ms: i64,
    ) -> Result<Vec<PostAwardDto>> {
        self.with_transaction(|tx| {
            give_award_tx(tx, giver_actor_id, target_kind, target_id, req, now_ms)
        })
    }

    pub fn publish_due_scheduled_posts(&self, now_ms: i64) -> Result<Vec<CommunityPostDto>> {
        self.with_transaction(|tx| publish_due_scheduled_posts_tx(tx, now_ms))
    }

    pub fn close_expired_polls(&self, now_ms: i64) -> Result<Vec<String>> {
        self.with_transaction(|tx| close_expired_polls_tx(tx, now_ms))
    }

    pub fn is_media_referenced_publicly(&self, media_id: &str) -> Result<bool> {
        self.with_conn(|conn| is_media_referenced_publicly_conn(conn, media_id))
    }

    /// Loads thread posts sharing the same `thread_root_id` (plus quote chain ancestors) for a post.
    pub fn list_thread_and_quote_pool(
        &self,
        post: &CommunityPostDto,
        viewer_actor_id: Option<&str>,
    ) -> Result<Vec<CommunityPostDto>> {
        self.with_conn(|conn| {
            let mut ids = Vec::new();
            let root_id = post.thread_root_id.as_deref().unwrap_or(&post.post_id);
            let mut stmt = conn
                .prepare("SELECT post_id FROM community_posts WHERE post_id = ?1 OR thread_root_id = ?1 ORDER BY thread_index ASC")
                .map_err(|e| db_err("prepare thread pool", e))?;
            let rows = stmt
                .query_map(params![root_id], |r| r.get::<_, String>(0))
                .map_err(|e| db_err("query thread pool", e))?;
            for r in rows {
                ids.push(r.map_err(|e| db_err("read thread id", e))?);
            }
            let mut cur_q = post.quoted_post_id.clone();
            let mut seen = HashMap::<String, bool>::new();
            for _ in 0..8 {
                let Some(qid) = cur_q else { break };
                if seen.insert(qid.clone(), true).is_some() {
                    break;
                }
                ids.push(qid.clone());
                cur_q = conn
                    .query_row("SELECT quote_post_id FROM community_posts WHERE post_id = ?1", params![qid], |r| r.get::<_, Option<String>>(0))
                    .optional()
                    .map_err(|e| db_err("walk quote chain", e))?
                    .flatten();
            }
            hydrate_post_rows_conn(conn, &ids, viewer_actor_id)
        })
    }
}

#[cfg(test)]
mod perf_proof_tests {
    use super::*;
    use crate::store::social::get_feed_conn;
    use gpui_telegram_proto::community_contracts::{
        CreatePostRequest, FeedRequestDto, FeedSort, FeedTab, GiveAwardRequest, PostFormat,
    };
    use std::time::Instant;

    #[test]
    fn batched_feed_and_sql_search_200_posts_sub_50ms_perf_proof() {
        let now = 1_760_200_000_000_i64;
        let store = CommunityStore::open_in_memory().expect("open in-memory community store");
        store.seed_if_empty(now).expect("seed starter dataset");

        let authors = ["u:900001", "u:900002", "b:910001", "b:910002"];
        let communities: Vec<String> = store
            .list_communities(Some("u:900001"), None, 16)
            .expect("list seeded communities")
            .into_iter()
            .map(|c| c.slug)
            .collect();
        assert!(
            !communities.is_empty(),
            "starter dataset must seed communities"
        );

        for i in 0..200_usize {
            let author = authors[i % authors.len()];
            let community = &communities[i % communities.len()];
            let ts = now + (i as i64) * 1_000;
            let created = store
                .create_post(
                    author,
                    &CreatePostRequest {
                        community_slug: Some(community.clone()),
                        format: PostFormat::Micro,
                        title: Some(format!("Batched hydration benchmark post #{i}")),
                        body: format!(
                            "Fabushi Wave 1 batched SQLite hydration perf proof #{i} #perfbench"
                        ),
                        ..Default::default()
                    },
                    ts,
                )
                .expect("seed benchmark post");
            let pid = &created.post.post_id;
            if i % 2 == 0 {
                store
                    .vote_post("u:900001", pid, 1, ts + 10)
                    .expect("seed viewer vote");
            }
            if i % 5 == 0 {
                store
                    .give_award(
                        "b:910002",
                        "post",
                        pid,
                        &GiveAwardRequest {
                            award_kind: "gold".to_string(),
                            message: None,
                        },
                        ts + 20,
                    )
                    .expect("seed award");
            }
        }

        let feed_req = FeedRequestDto {
            tab: FeedTab::All,
            sort: FeedSort::New,
            limit: 100,
            ..Default::default()
        };
        let eval_now = now + 500_000;

        // Measure Wave 1 batched `get_feed_conn` hydration over 200+ posts.
        let t_feed = Instant::now();
        let feed = store
            .with_conn(|conn| get_feed_conn(conn, "u:900001", &feed_req, eval_now))
            .expect("get_feed_conn");
        let feed_ms = t_feed.elapsed().as_secs_f64() * 1_000.0;

        // Measure Wave 1 SQL-pushed + batched `search_posts_sql` over 200 matching posts.
        let t_search = Instant::now();
        let found = store
            .search_posts_sql("#perfbench", Some("u:900001"), 100)
            .expect("search_posts_sql");
        let search_ms = t_search.elapsed().as_secs_f64() * 1_000.0;

        eprintln!(
            "[community perf proof] 200-post batched get_feed_conn ({} items): {:.2} ms | search_posts_sql ({} items): {:.2} ms",
            feed.items.len(),
            feed_ms,
            found.len(),
            search_ms,
        );

        assert!(
            feed.items.len() >= 50,
            "expected hydrated feed items, got {}",
            feed.items.len()
        );
        assert_eq!(
            found.len(),
            100,
            "search_posts_sql should return clamped 100 matches"
        );
        assert!(
            found
                .iter()
                .all(|p| !p.author_handle.is_empty() && p.community_slug.is_some()),
            "all hydrated posts must carry author & community metadata"
        );
        assert!(
            found.iter().any(|p| !p.awards.is_empty()) && found.iter().any(|p| p.viewer_vote == 1),
            "batched hydration must populate awards and viewer votes"
        );
        assert!(
            feed_ms < 50.0,
            "batched get_feed_conn over 200 posts took {feed_ms:.2} ms (expected < 50ms)"
        );
        assert!(
            search_ms < 50.0,
            "batched search_posts_sql over 200 posts took {search_ms:.2} ms (expected < 50ms)"
        );
    }

    #[test]
    fn perf_proof_is_media_referenced_publicly_100x() {
        use crate::store::CommunityStore;
        use std::time::Instant;

        fn naive_is_media_referenced_publicly(conn: &Connection, media_id: &str) -> Result<bool> {
            let trimmed = media_id.trim();
            if trimmed.is_empty() {
                return Ok(false);
            }
            let actor_hit: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM community_actors WHERE avatar_media_id = ?1 OR banner_media_id = ?1",
                    params![trimmed],
                    |r| r.get(0),
                )
                .map_err(|e| db_err("naive actor", e))?;
            if actor_hit > 0 {
                return Ok(true);
            }
            let comm_hit: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM communities WHERE icon_media_id = ?1 OR banner_media_id = ?1",
                    params![trimmed],
                    |r| r.get(0),
                )
                .map_err(|e| db_err("naive comm", e))?;
            if comm_hit > 0 {
                return Ok(true);
            }
            let mut stmt = conn
                .prepare("SELECT media_json FROM community_posts WHERE status = 'published' AND is_removed = 0 AND media_json != '[]'")
                .map_err(|e| db_err("naive post", e))?;
            for r in stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| db_err("naive post q", e))? {
                let json = r.map_err(|e| db_err("naive post row", e))?;
                if let Ok(items) = serde_json::from_str::<Vec<PostMediaAttachmentDto>>(&json)
                    && items.iter().any(|m| m.media_id == trimmed)
                {
                    return Ok(true);
                }
            }
            let mut cstmt = conn
                .prepare(
                    "SELECT c.media_json
                     FROM community_comments c
                     JOIN community_posts p ON p.post_id = c.post_id
                     WHERE c.is_removed = 0 AND c.is_deleted = 0
                       AND p.status = 'published' AND p.is_removed = 0
                       AND c.media_json != '[]'",
                )
                .map_err(|e| db_err("naive cmt", e))?;
            for r in cstmt.query_map([], |r| r.get::<_, String>(0)).map_err(|e| db_err("naive cmt q", e))? {
                let json = r.map_err(|e| db_err("naive cmt row", e))?;
                if let Ok(items) = serde_json::from_str::<Vec<PostMediaAttachmentDto>>(&json)
                    && items.iter().any(|m| m.media_id == trimmed)
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }

        let now = 1_760_200_000_000_i64;
        let store = CommunityStore::open_in_memory().expect("open store");
        store.seed_if_empty(now).expect("seed");

        const NUM_POSTS: usize = 6_000;
        const NUM_COMMENTS: usize = 2_000;
        let draft_post_idx = NUM_POSTS - 2;
        let removed_post_idx = NUM_POSTS - 1;
        let published_tail_post_idx = NUM_POSTS - 3;
        let removed_parent_cmt_idx = NUM_COMMENTS - 2;
        let deleted_cmt_idx = NUM_COMMENTS - 1;
        let visible_tail_cmt_idx = NUM_COMMENTS - 3;
        let removed_post_id = format!("bench_post_{removed_post_idx:05}");

        // Populate 6,000 posts + 2,000 comments (2 media attachments each = 16,000 indexed refs) in one transaction.
        store
            .with_transaction(|tx| {
                tx.execute(
                    "UPDATE community_actors SET banner_media_id = 'media_actor_banner_1' WHERE actor_id = 'u:900001'",
                    [],
                )
                .map_err(|e| db_err("set actor banner", e))?;
                tx.execute(
                    "UPDATE communities SET icon_media_id = 'media_comm_icon_1' WHERE community_id = 'seed_comm_rust'",
                    [],
                )
                .map_err(|e| db_err("set comm icon", e))?;

                let mut post_stmt = tx
                    .prepare(
                        "INSERT INTO community_posts (
                            post_id, community_id, author_actor_id, post_format, title, body_markdown,
                            media_json, status, is_removed, created_at_ms, updated_at_ms
                        ) VALUES (?1, 'seed_comm_rust', 'u:900001', 'article', 'bench', 'body', ?2, ?3, ?4, ?5, ?5)",
                    )
                    .map_err(|e| db_err("prep bulk post", e))?;
                for i in 0..NUM_POSTS {
                    let status = if i == draft_post_idx { "draft" } else { "published" };
                    let is_removed: i64 = if i == removed_post_idx { 1 } else { 0 };
                    let media_json = format!(
                        r#"[{{"media_id":"media_post_{i:05}","mime_type":"image/png","alt_text":"img {i}"}},{{"media_id":"media_post_{i:05}_thumb","mime_type":"image/webp","alt_text":"thumb {i}"}}]"#
                    );
                    post_stmt
                        .execute(params![
                            format!("bench_post_{i:05}"),
                            media_json,
                            status,
                            is_removed,
                            now + i as i64
                        ])
                        .map_err(|e| db_err("ins bulk post", e))?;
                }

                let mut cmt_stmt = tx
                    .prepare(
                        "INSERT INTO community_comments (
                            comment_id, post_id, author_actor_id, body_markdown, media_json,
                            path, is_removed, is_deleted, created_at_ms, updated_at_ms
                        ) VALUES (?1, ?2, 'u:900001', 'reply', ?3, ?1, ?4, ?5, ?6, ?6)",
                    )
                    .map_err(|e| db_err("prep bulk cmt", e))?;
                for i in 0..NUM_COMMENTS {
                    let post_id = if i == removed_parent_cmt_idx {
                        removed_post_id.as_str() // removed parent post
                    } else {
                        "bench_post_00000"
                    };
                    let is_deleted: i64 = if i == deleted_cmt_idx { 1 } else { 0 };
                    let media_json = format!(
                        r#"[{{"media_id":"media_cmt_{i:05}","mime_type":"image/jpeg"}},{{"media_id":"media_cmt_{i:05}_thumb","mime_type":"image/webp"}}]"#
                    );
                    cmt_stmt
                        .execute(params![
                            format!("bench_cmt_{i:05}"),
                            post_id,
                            media_json,
                            0_i64,
                            is_deleted,
                            now + i as i64
                        ])
                        .map_err(|e| db_err("ins bulk cmt", e))?;
                }
                Ok(())
            })
            .expect("bulk seed");

        // Verify trigger UPDATE & DELETE synchronization on direct SQL mutations.
        store
            .with_transaction(|tx| {
                tx.execute(
                    "UPDATE community_posts SET media_json = ?1 WHERE post_id = 'bench_post_00001'",
                    params![r#"[{"media_id":"media_post_updated_1","mime_type":"image/png"}]"#],
                )
                .map_err(|e| db_err("update post media", e))?;
                tx.execute(
                    "DELETE FROM community_posts WHERE post_id = 'bench_post_00002'",
                    [],
                )
                .map_err(|e| db_err("delete post", e))?;
                Ok(())
            })
            .expect("trigger mutations");

        // Verify EXPLAIN QUERY PLAN uses index/PK SEARCH with zero table SCAN on all 6 lookups.
        store
            .with_conn(|conn| {
                let queries = [
                    ("SELECT 1 FROM community_actors WHERE avatar_media_id = 'x' LIMIT 1", false),
                    ("SELECT 1 FROM community_actors WHERE banner_media_id = 'x' LIMIT 1", false),
                    ("SELECT 1 FROM communities WHERE icon_media_id = 'x' LIMIT 1", false),
                    ("SELECT 1 FROM communities WHERE banner_media_id = 'x' LIMIT 1", false),
                    ("SELECT 1 FROM comm_media_ref_index r CROSS JOIN community_posts p ON p.post_id = r.source_id WHERE r.media_id = 'x' AND r.source_kind = 'post' AND p.status = 'published' AND p.is_removed = 0 AND p.visibility != 'private' LIMIT 1", true),
                    ("SELECT 1 FROM comm_media_ref_index r CROSS JOIN community_comments c ON c.comment_id = r.source_id CROSS JOIN community_posts p ON p.post_id = c.post_id WHERE r.media_id = 'x' AND r.source_kind = 'comment' AND c.is_removed = 0 AND c.is_deleted = 0 AND p.status = 'published' AND p.is_removed = 0 LIMIT 1", true),
                ];
                for (sql, expect_media_ref_outer) in queries {
                    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
                    let plans: Vec<String> = stmt
                        .query_map([], |r| r.get::<_, String>(3))
                        .unwrap()
                        .map(|r| r.unwrap())
                        .collect();
                    assert!(
                        plans.iter().all(|p| !p.starts_with("SCAN ")),
                        "query plan unexpectedly performed full table SCAN for `{sql}`: {plans:?}"
                    );
                    if expect_media_ref_outer {
                        assert!(
                            plans
                                .first()
                                .is_some_and(|p| p.starts_with("SEARCH r USING COVERING INDEX")),
                            "join outer loop must drive from comm_media_ref_index `r` for `{sql}`: {plans:?}"
                        );
                    }
                }
                Ok(())
            })
            .expect("explain query plan");

        let published_tail_post_media = format!("media_post_{published_tail_post_idx:05}");
        let draft_post_media = format!("media_post_{draft_post_idx:05}");
        let removed_post_media = format!("media_post_{removed_post_idx:05}");
        let visible_tail_cmt_media = format!("media_cmt_{visible_tail_cmt_idx:05}");
        let removed_parent_cmt_media = format!("media_cmt_{removed_parent_cmt_idx:05}");
        let deleted_cmt_media = format!("media_cmt_{deleted_cmt_idx:05}");
        let probe_cases: [(&str, bool); 11] = [
            ("media_actor_banner_1", true),
            ("media_comm_icon_1", true),
            (published_tail_post_media.as_str(), true),
            (draft_post_media.as_str(), false), // draft post
            (removed_post_media.as_str(), false), // removed post
            ("media_post_00001", false), // replaced via UPDATE trigger
            ("media_post_updated_1", true), // inserted via UPDATE trigger
            ("media_post_00002", false), // removed via DELETE trigger
            (visible_tail_cmt_media.as_str(), true),
            (removed_parent_cmt_media.as_str(), false), // comment on removed post
            (deleted_cmt_media.as_str(), false), // deleted comment
        ];

        store
            .with_conn(|conn| {
                for (mid, expected) in probe_cases {
                    let fast = is_media_referenced_publicly_conn(conn, mid)?;
                    let naive = naive_is_media_referenced_publicly(conn, mid)?;
                    assert_eq!(fast, expected, "fast mismatch for {mid}");
                    assert_eq!(naive, expected, "naive mismatch for {mid}");
                }

                // Benchmark 12 unreferenced / tail-comment lookups (worst-case full scan for naive).
                let bench_probes: Vec<String> = (0..6)
                    .map(|i| format!("media_nonexistent_{i:04}"))
                    .chain(
                        ((visible_tail_cmt_idx - 5)..=visible_tail_cmt_idx)
                            .map(|i| format!("media_cmt_{i:05}")),
                    )
                    .collect();

                let t_naive = Instant::now();
                let mut naive_hits = 0usize;
                for mid in &bench_probes {
                    if naive_is_media_referenced_publicly(conn, mid)? {
                        naive_hits += 1;
                    }
                }
                let naive_ns = t_naive.elapsed().as_nanos().max(1);

                // Average across 5 fresh, uncached passes so a single OS scheduling tick
                // cannot perturb a ~2.5ms indexed lookup batch under parallel test runs.
                const FAST_ITERS: u32 = 5;
                let t_fast = Instant::now();
                let mut fast_hits = 0usize;
                for _ in 0..FAST_ITERS {
                    let mut iter_hits = 0usize;
                    for mid in &bench_probes {
                        if is_media_referenced_publicly_conn(conn, std::hint::black_box(mid))? {
                            iter_hits += 1;
                        }
                    }
                    fast_hits = iter_hits;
                }
                let fast_total_ns = t_fast.elapsed().as_nanos().max(1);
                let fast_avg_ns = (fast_total_ns as f64) / f64::from(FAST_ITERS);

                assert_eq!(fast_hits, naive_hits);
                assert_eq!(fast_hits, 6);

                let speedup = (naive_ns as f64) / fast_avg_ns;
                eprintln!(
                    "[community perf proof] is_media_referenced_publicly_conn (12 lookups over 8k rows / 16k refs): naive={:.2}ms vs indexed_avg={:.2}ms (total_{FAST_ITERS}x={:.2}ms) -> {:.1}x speedup",
                    naive_ns as f64 / 1e6,
                    fast_avg_ns / 1e6,
                    fast_total_ns as f64 / 1e6,
                    speedup,
                );
                assert!(
                    speedup >= 100.0,
                    "expected >=100x speedup on is_media_referenced_publicly_conn, got {speedup:.1}x (naive={:.2}ms, fast_avg={:.2}ms)",
                    naive_ns as f64 / 1e6,
                    fast_avg_ns / 1e6,
                );
                Ok(())
            })
            .expect("perf proof");
    }
}
