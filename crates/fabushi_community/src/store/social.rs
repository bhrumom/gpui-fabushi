//! SQLite operations for Lists, Signals/Affinities, Algo Prefs, Notifications, Trending, Feed Execution, and Bot Cooldowns.

use super::actors::{
    bump_affinity_conn, bump_post_tags_affinity_conn, extract_normalized_post_tags, get_actor_conn,
};
use super::communities::enqueue_mod_item_tx;
use super::posts::hydrate_post_rows_conn;
use super::{CommunityStore, db_err};
use crate::identity::ActorGraph;
use crate::model::{extract_entities, parse_search_operators};
use crate::recommender::scoring::default_prefs_for_preset;
use crate::recommender::signals::{
    AFFINITY_HALF_LIFE_DAYS, EMBEDDING_DIMS, PostCandidate, RecentSignalSnapshot, ViewerContext,
    ViewerInterestSnapshot, WeightedAffinityEntry, blend_interest_vector, decay_affinity_score,
    embed_text_64, signal_affinity_delta,
};
use crate::recommender::{CommunityRecommender, TrendingEngine};
use fabushi_core::{Result, TelegramError};
use fabushi_proto::community_contracts::{
    ActorFilter, ActorKind, AlgoPreferencesDto, AlgoPreset, CommunityListDto, CommunityListKind,
    CommunityNotificationDto, CommunityNotificationKind, CommunityPostDto,
    CreateCommunityListRequest, EngagementSignalKind, FeedRequestDto, FeedResponseDto, FeedTab,
    NotificationsListResponse, PostFormat, RecordSignalRequest, RecordSignalResponse,
    TrendingTopicDto, UpdateCommunityListRequest,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use std::collections::HashMap;
use crate::new_simple_id;

fn normalize_slug_key(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower
        .strip_prefix("c/")
        .or_else(|| lower.strip_prefix("r/"))
        .unwrap_or(&lower)
        .to_string()
}

fn row_to_list(r: &Row<'_>) -> rusqlite::Result<CommunityListDto> {
    let kind_str: String = r.get(4)?;
    let members_json: String = r.get(7)?;
    let comms_json: String = r.get(8)?;
    Ok(CommunityListDto {
        list_id: r.get(0)?,
        owner_actor_id: r.get(1)?,
        name: r.get(2)?,
        description: r.get(3)?,
        kind: CommunityListKind::parse(&kind_str).unwrap_or(CommunityListKind::Mixed),
        is_private: r.get::<_, i64>(5)? != 0,
        is_pinned: r.get::<_, i64>(6)? != 0,
        member_actor_ids: serde_json::from_str(&members_json).unwrap_or_default(),
        community_slugs: serde_json::from_str(&comms_json).unwrap_or_default(),
        created_at_ms: r.get(9)?,
        updated_at_ms: r.get(10)?,
    })
}

pub fn list_lists_conn(conn: &Connection, owner_actor_id: &str) -> Result<Vec<CommunityListDto>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT list_id, owner_actor_id, name, description, kind, is_private, is_pinned, members_json, communities_json, created_at_ms, updated_at_ms
             FROM community_lists WHERE owner_actor_id = ?1 OR is_private = 0
             ORDER BY is_pinned DESC, updated_at_ms DESC",
        )
        .map_err(|e| db_err("prepare lists", e))?;
    let rows = stmt
        .query_map(params![owner_actor_id], row_to_list)
        .map_err(|e| db_err("query lists", e))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| db_err("read list", e))?);
    }
    Ok(out)
}

pub fn create_list_tx(
    tx: &Transaction<'_>,
    owner_actor_id: &str,
    req: &CreateCommunityListRequest,
    now_ms: i64,
) -> Result<CommunityListDto> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(TelegramError::Validation("list name must be 1..=80 characters".to_string()));
    }
    let list_id = format!("list_{}", new_simple_id());
    let slugs: Vec<String> = req
        .community_slugs
        .iter()
        .map(|s| normalize_slug_key(s))
        .filter(|s| !s.is_empty())
        .collect();
    tx.execute(
        "INSERT INTO community_lists (list_id, owner_actor_id, name, description, kind, is_private, is_pinned, members_json, communities_json, created_at_ms, updated_at_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)",
        params![
            list_id,
            owner_actor_id,
            name,
            req.description.trim(),
            req.kind.as_str(),
            req.is_private as i64,
            req.is_pinned as i64,
            serde_json::to_string(&req.member_actor_ids)?,
            serde_json::to_string(&slugs)?,
            now_ms,
        ],
    )
    .map_err(|e| db_err("insert list", e))?;
    Ok(CommunityListDto {
        list_id,
        owner_actor_id: owner_actor_id.to_string(),
        name: name.to_string(),
        description: req.description.trim().to_string(),
        kind: req.kind,
        is_private: req.is_private,
        is_pinned: req.is_pinned,
        member_actor_ids: req.member_actor_ids.clone(),
        community_slugs: slugs,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    })
}

pub fn update_list_tx(
    tx: &Transaction<'_>,
    list_id: &str,
    actor_id: &str,
    patch: &UpdateCommunityListRequest,
    now_ms: i64,
) -> Result<CommunityListDto> {
    let mut list = tx
        .query_row(
            "SELECT list_id, owner_actor_id, name, description, kind, is_private, is_pinned, members_json, communities_json, created_at_ms, updated_at_ms
             FROM community_lists WHERE list_id = ?1",
            params![list_id],
            row_to_list,
        )
        .optional()
        .map_err(|e| db_err("lookup list", e))?
        .ok_or_else(|| TelegramError::NotFound(format!("list '{list_id}' not found")))?;
    if list.owner_actor_id != actor_id {
        return Err(TelegramError::PermissionDenied("only the list owner may update this list".to_string()));
    }
    if let Some(name) = patch.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        list.name = name.to_string();
    }
    if let Some(desc) = patch.description.as_deref() {
        list.description = desc.trim().to_string();
    }
    if let Some(k) = patch.kind {
        list.kind = k;
    }
    if let Some(priv_) = patch.is_private {
        list.is_private = priv_;
    }
    if let Some(pin) = patch.is_pinned {
        list.is_pinned = pin;
    }
    if let Some(members) = patch.member_actor_ids.as_ref() {
        list.member_actor_ids = members.clone();
    }
    if let Some(slugs) = patch.community_slugs.as_ref() {
        list.community_slugs = slugs
            .iter()
            .map(|s| normalize_slug_key(s))
            .filter(|s| !s.is_empty())
            .collect();
    }
    list.updated_at_ms = now_ms;
    tx.execute(
        "UPDATE community_lists SET name=?2, description=?3, kind=?4, is_private=?5, is_pinned=?6, members_json=?7, communities_json=?8, updated_at_ms=?9 WHERE list_id=?1",
        params![
            list.list_id,
            list.name,
            list.description,
            list.kind.as_str(),
            list.is_private as i64,
            list.is_pinned as i64,
            serde_json::to_string(&list.member_actor_ids)?,
            serde_json::to_string(&list.community_slugs)?,
            now_ms,
        ],
    )
    .map_err(|e| db_err("update list", e))?;
    Ok(list)
}

pub fn delete_list_tx(tx: &Transaction<'_>, list_id: &str, actor_id: &str) -> Result<bool> {
    let owner: Option<String> = tx
        .query_row("SELECT owner_actor_id FROM community_lists WHERE list_id = ?1", params![list_id], |r| r.get(0))
        .optional()
        .map_err(|e| db_err("lookup list owner", e))?;
    let Some(owner_id) = owner else {
        return Ok(false);
    };
    if owner_id != actor_id {
        return Err(TelegramError::PermissionDenied("only the list owner may delete this list".to_string()));
    }
    let changed = tx
        .execute("DELETE FROM community_lists WHERE list_id = ?1", params![list_id])
        .map_err(|e| db_err("delete list", e))?;
    Ok(changed > 0)
}

pub fn record_signal_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    req: &RecordSignalRequest,
    now_ms: i64,
) -> Result<RecordSignalResponse> {
    let post_meta: Option<(String, Option<String>, Option<String>, String, Option<String>, String)> =
        tx.query_row(
            "SELECT p.author_actor_id, p.community_id, c.slug, p.hashtags_json, p.title, p.body_markdown
             FROM community_posts p
             LEFT JOIN communities c ON c.community_id = p.community_id
             WHERE p.post_id = ?1",
            params![req.post_id],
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
        .optional()
        .map_err(|e| db_err("lookup post for signal", e))?;

    let target_actor_id = req
        .target_actor_id
        .clone()
        .or_else(|| post_meta.as_ref().map(|(a, _, _, _, _, _)| a.clone()));
    let community_slug = req
        .community_slug
        .as_deref()
        .map(normalize_slug_key)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            post_meta
                .as_ref()
                .and_then(|(_, _, slug, _, _, _)| slug.as_deref().map(normalize_slug_key))
                .filter(|s| !s.is_empty())
        });
    let community_id = match post_meta.as_ref().and_then(|(_, cid, _, _, _, _)| cid.clone()) {
        Some(cid) => Some(cid),
        None => match community_slug.as_deref() {
            Some(slug) => tx
                .query_row(
                    "SELECT community_id FROM communities WHERE slug = ?1",
                    params![slug],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(|e| db_err("lookup community_id by slug for signal", e))?,
            None => None,
        },
    };

    let value = req.dwell_ms.map(|ms| ms as f64).unwrap_or(1.0);
    tx.execute(
        "INSERT INTO community_user_signals (actor_id, signal_kind, post_id, community_id, target_actor_id, value, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            actor_id,
            req.kind.as_str(),
            req.post_id,
            community_id,
            target_actor_id,
            value,
            now_ms,
        ],
    )
    .map_err(|e| db_err("insert user signal", e))?;
    let signal_id = tx.last_insert_rowid().to_string();

    if req.kind == EngagementSignalKind::Impression {
        tx.execute(
            "UPDATE community_posts SET views_count = views_count + 1 WHERE post_id = ?1",
            params![req.post_id],
        )
        .map_err(|e| db_err("inc views_count", e))?;
    }

    let delta = signal_affinity_delta(req.kind, req.dwell_ms);
    if delta.abs() > 1e-9 {
        if let Some(ref ta) = target_actor_id {
            if ta != actor_id {
                bump_affinity_conn(tx, actor_id, "author", ta, delta, now_ms)?;
            }
        }
        if let Some(ref slug) = community_slug {
            bump_affinity_conn(tx, actor_id, "community", slug, delta * 0.75, now_ms)?;
        }
        if let Some((_, _, _, ref hashtags_json, ref title_opt, ref body_md)) = post_meta {
            let tags = extract_normalized_post_tags(hashtags_json, title_opt.as_deref(), body_md);
            bump_post_tags_affinity_conn(tx, actor_id, &tags, delta * 0.65, now_ms)?;
        }
    }

    if req.kind == EngagementSignalKind::Report {
        if let Some(ref cid) = community_id {
            enqueue_mod_item_tx(
                tx,
                cid,
                "post",
                &req.post_id,
                Some(actor_id),
                "report",
                req.reason.as_deref().unwrap_or("Reported by user"),
                None,
                now_ms,
            )?;
        }
    }

    Ok(RecordSignalResponse {
        recorded: true,
        signal_id,
    })
}

pub fn get_algo_prefs_conn(conn: &Connection, actor_id: &str) -> Result<AlgoPreferencesDto> {
    let row = conn
        .query_row(
            "SELECT preset, recency_weight, affinity_weight, quality_weight, discovery_ratio, bot_content_ratio, show_explanations, allow_nsfw
             FROM community_algo_prefs WHERE actor_id = ?1",
            params![actor_id],
            |r| {
                let preset_str: String = r.get(0)?;
                Ok(AlgoPreferencesDto {
                    preset: AlgoPreset::parse(&preset_str).unwrap_or(AlgoPreset::Balanced),
                    recency_weight: r.get(1)?,
                    affinity_weight: r.get(2)?,
                    quality_weight: r.get(3)?,
                    discovery_ratio: r.get(4)?,
                    bot_content_ratio: r.get(5)?,
                    show_explanations: r.get::<_, i64>(6)? != 0,
                    allow_nsfw: r.get::<_, i64>(7)? != 0,
                })
            },
        )
        .optional()
        .map_err(|e| db_err("get algo prefs", e))?;
    Ok(row.unwrap_or_else(|| default_prefs_for_preset(AlgoPreset::Balanced)))
}

pub fn put_algo_prefs_tx(
    tx: &Transaction<'_>,
    actor_id: &str,
    prefs: &AlgoPreferencesDto,
    now_ms: i64,
) -> Result<AlgoPreferencesDto> {
    let defaults = default_prefs_for_preset(prefs.preset);
    let sanitize_f64 = |v: f64, lo: f64, hi: f64, fallback: f64| -> f64 {
        if v.is_finite() { v.clamp(lo, hi) } else { fallback }
    };
    let sanitized = AlgoPreferencesDto {
        preset: prefs.preset,
        recency_weight: sanitize_f64(prefs.recency_weight, 0.0, 1.0, defaults.recency_weight),
        affinity_weight: sanitize_f64(prefs.affinity_weight, 0.0, 1.0, defaults.affinity_weight),
        quality_weight: sanitize_f64(prefs.quality_weight, 0.0, 1.0, defaults.quality_weight),
        discovery_ratio: sanitize_f64(prefs.discovery_ratio, 0.0, 0.5, defaults.discovery_ratio),
        bot_content_ratio: sanitize_f64(prefs.bot_content_ratio, 0.0, 1.0, defaults.bot_content_ratio),
        show_explanations: prefs.show_explanations,
        allow_nsfw: prefs.allow_nsfw,
    };
    tx.execute(
        "INSERT INTO community_algo_prefs (
            actor_id, preset, recency_weight, affinity_weight, quality_weight,
            discovery_ratio, bot_content_ratio, show_explanations, allow_nsfw, updated_at_ms
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(actor_id) DO UPDATE SET
            preset=excluded.preset,
            recency_weight=excluded.recency_weight,
            affinity_weight=excluded.affinity_weight,
            quality_weight=excluded.quality_weight,
            discovery_ratio=excluded.discovery_ratio,
            bot_content_ratio=excluded.bot_content_ratio,
            show_explanations=excluded.show_explanations,
            allow_nsfw=excluded.allow_nsfw,
            updated_at_ms=excluded.updated_at_ms",
        params![
            actor_id,
            sanitized.preset.as_str(),
            sanitized.recency_weight,
            sanitized.affinity_weight,
            sanitized.quality_weight,
            sanitized.discovery_ratio,
            sanitized.bot_content_ratio,
            sanitized.show_explanations as i64,
            sanitized.allow_nsfw as i64,
            now_ms,
        ],
    )
    .map_err(|e| db_err("upsert algo prefs", e))?;
    Ok(sanitized)
}

pub fn list_notifications_conn(
    conn: &Connection,
    recipient_actor_id: &str,
    kind_filter: Option<CommunityNotificationKind>,
    limit: usize,
) -> Result<NotificationsListResponse> {
    let unread_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM community_notifications WHERE recipient_actor_id = ?1 AND is_read = 0",
            params![recipient_actor_id],
            |r| r.get(0),
        )
        .map_err(|e| db_err("count unread notifications", e))?;

    let limit = limit.clamp(1, 200) as i64;
    let map_row = |r: &Row<'_>| -> rusqlite::Result<CommunityNotificationDto> {
        let ak: String = r.get(5)?;
        let nk: String = r.get(6)?;
        Ok(CommunityNotificationDto {
            notif_id: r.get(0)?,
            recipient_actor_id: r.get(1)?,
            actor_id: r.get(2)?,
            actor_handle: r.get(3)?,
            actor_display_name: r.get(4)?,
            actor_kind: ActorKind::parse(&ak).unwrap_or(ActorKind::Human),
            kind: CommunityNotificationKind::parse(&nk).unwrap_or(CommunityNotificationKind::System),
            target_post_id: r.get(7)?,
            target_comment_id: r.get(8)?,
            preview_text: r.get(9)?,
            is_read: r.get::<_, i64>(10)? != 0,
            created_at_ms: r.get(11)?,
        })
    };

    let mut notifications = Vec::new();
    if let Some(kind) = kind_filter {
        let mut stmt = conn
            .prepare_cached(
                "SELECT n.notif_id, n.recipient_actor_id, n.actor_id, a.handle, a.display_name, a.actor_kind,
                        n.kind, n.target_post_id, n.target_comment_id, n.preview_text, n.is_read, n.created_at_ms
                 FROM community_notifications n
                 JOIN community_actors a ON a.actor_id = n.actor_id
                 WHERE n.recipient_actor_id = ?1 AND n.kind = ?2
                 ORDER BY n.created_at_ms DESC LIMIT ?3",
            )
            .map_err(|e| db_err("prepare filtered notifications", e))?;
        let rows = stmt
            .query_map(params![recipient_actor_id, kind.as_str(), limit], map_row)
            .map_err(|e| db_err("query filtered notifications", e))?;
        for r in rows {
            notifications.push(r.map_err(|e| db_err("read notification", e))?);
        }
    } else {
        let mut stmt = conn
            .prepare_cached(
                "SELECT n.notif_id, n.recipient_actor_id, n.actor_id, a.handle, a.display_name, a.actor_kind,
                        n.kind, n.target_post_id, n.target_comment_id, n.preview_text, n.is_read, n.created_at_ms
                 FROM community_notifications n
                 JOIN community_actors a ON a.actor_id = n.actor_id
                 WHERE n.recipient_actor_id = ?1
                 ORDER BY n.created_at_ms DESC LIMIT ?2",
            )
            .map_err(|e| db_err("prepare notifications", e))?;
        let rows = stmt
            .query_map(params![recipient_actor_id, limit], map_row)
            .map_err(|e| db_err("query notifications", e))?;
        for r in rows {
            notifications.push(r.map_err(|e| db_err("read notification", e))?);
        }
    }

    Ok(NotificationsListResponse {
        notifications,
        unread_count: unread_count.max(0) as u64,
    })
}

pub fn mark_notifications_read_tx(
    tx: &Transaction<'_>,
    recipient_actor_id: &str,
    notif_ids: Option<&[String]>,
) -> Result<u64> {
    let mut marked: u64 = 0;
    if let Some(ids) = notif_ids {
        for nid in ids {
            let changed = tx
                .execute(
                    "UPDATE community_notifications SET is_read = 1 WHERE recipient_actor_id = ?1 AND notif_id = ?2 AND is_read = 0",
                    params![recipient_actor_id, nid],
                )
                .map_err(|e| db_err("mark notif read by id", e))?;
            marked += changed as u64;
        }
    } else {
        let changed = tx
            .execute(
                "UPDATE community_notifications SET is_read = 1 WHERE recipient_actor_id = ?1 AND is_read = 0",
                params![recipient_actor_id],
            )
            .map_err(|e| db_err("mark all notifs read", e))?;
        marked = changed as u64;
    }
    Ok(marked)
}

pub fn get_trending_conn(conn: &Connection, now_ms: i64, limit: usize) -> Result<Vec<TrendingTopicDto>> {
    let cutoff = now_ms.saturating_sub(72 * 3_600_000_i64);
    let mut stmt = conn
        .prepare_cached(
            "SELECT post_id FROM community_posts
             WHERE status = 'published' AND is_removed = 0 AND visibility != 'private' AND created_at_ms >= ?1
             ORDER BY created_at_ms DESC LIMIT 500",
        )
        .map_err(|e| db_err("prepare trending posts", e))?;
    let ids: Vec<String> = stmt
        .query_map(params![cutoff], |r| r.get::<_, String>(0))
        .map_err(|e| db_err("query trending posts", e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| db_err("collect trending posts", e))?;
    let posts = hydrate_post_rows_conn(conn, &ids, None)?;
    Ok(TrendingEngine::compute(&posts, now_ms, limit))
}

pub fn check_and_record_bot_cooldown_tx(
    tx: &Transaction<'_>,
    bot_actor_id: &str,
    scope_key: &str,
    min_cooldown_ms: i64,
    max_per_hour: i64,
    now_ms: i64,
) -> Result<bool> {
    if max_per_hour <= 0 {
        return Ok(false);
    }
    let min_cooldown_ms = min_cooldown_ms.max(0);
    let existing: Option<(i64, i64, i64)> = tx
        .query_row(
            "SELECT last_replied_at_ms, hourly_window_start_ms, hourly_count
             FROM community_bot_cooldowns WHERE bot_actor_id = ?1 AND scope_key = ?2",
            params![bot_actor_id, scope_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| db_err("check bot cooldown", e))?;

    let (window_start, next_count) = match existing {
        Some((last_ts, win_start, count)) => {
            if min_cooldown_ms > 0 && (now_ms < last_ts || now_ms.saturating_sub(last_ts) < min_cooldown_ms) {
                return Ok(false);
            }
            if now_ms >= win_start && now_ms.saturating_sub(win_start) < 3_600_000 {
                if count >= max_per_hour {
                    return Ok(false);
                }
                (win_start, count.saturating_add(1))
            } else {
                (now_ms, 1)
            }
        }
        None => (now_ms, 1),
    };

    tx.execute(
        "INSERT INTO community_bot_cooldowns (bot_actor_id, scope_key, last_replied_at_ms, hourly_window_start_ms, hourly_count)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(bot_actor_id, scope_key) DO UPDATE SET
            last_replied_at_ms = excluded.last_replied_at_ms,
            hourly_window_start_ms = excluded.hourly_window_start_ms,
            hourly_count = excluded.hourly_count",
        params![bot_actor_id, scope_key, now_ms, window_start, next_count],
    )
    .map_err(|e| db_err("record bot cooldown", e))?;

    Ok(true)
}

pub fn get_feed_conn(
    conn: &Connection,
    viewer_actor_id: &str,
    req: &FeedRequestDto,
    now_ms: i64,
) -> Result<FeedResponseDto> {
    let effective_now = req.now_ms.unwrap_or(now_ms);
    let viewer_actor = get_actor_conn(conn, viewer_actor_id, None)?;
    let algo_prefs = get_algo_prefs_conn(conn, viewer_actor_id)?;

    // Build follow graph for 1-hop & 2-hop social signals
    let mut graph = ActorGraph::new();
    {
        let mut stmt = conn
            .prepare_cached("SELECT follower_actor_id, target_actor_id FROM community_follows")
            .map_err(|e| db_err("load follows for feed", e))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| db_err("query follows", e))?;
        for r in rows {
            let (f, t) = r.map_err(|e| db_err("read follow", e))?;
            graph.follow(&f, &t);
        }
    }

    let mut viewer = ViewerContext {
        actor_id: viewer_actor_id.to_string(),
        actor_kind: viewer_actor.as_ref().map(|a| a.actor_kind).unwrap_or(ActorKind::Human),
        following_actor_ids: graph.following_of(viewer_actor_id),
        second_hop_weights: graph.second_hop_weights(viewer_actor_id),
        algo_prefs,
        now_ms: effective_now,
        ..Default::default()
    };

    // Joined communities
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT c.slug FROM community_memberships m
                 JOIN communities c ON c.community_id = m.community_id
                 WHERE m.actor_id = ?1 AND m.role != 'banned'",
            )
            .map_err(|e| db_err("load joined communities", e))?;
        let rows = stmt
            .query_map(params![viewer_actor_id], |r| r.get::<_, String>(0))
            .map_err(|e| db_err("query joined communities", e))?;
        for r in rows {
            viewer.joined_communities.insert(r.map_err(|e| db_err("read slug", e))?.to_ascii_lowercase());
        }
    }

    // Mutes & blocks
    {
        let mut stmt = conn
            .prepare_cached("SELECT target_kind, target_value, action FROM community_mutes_blocks WHERE owner_actor_id = ?1")
            .map_err(|e| db_err("load mutes/blocks", e))?;
        let rows = stmt
            .query_map(params![viewer_actor_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .map_err(|e| db_err("query mutes/blocks", e))?;
        for r in rows {
            let (tk, val, act) = r.map_err(|e| db_err("read mute/block", e))?;
            match (tk.as_str(), act.as_str()) {
                ("actor", "block") => { viewer.blocked_actor_ids.insert(val); }
                ("actor", "mute") => { viewer.muted_actor_ids.insert(val); }
                ("community", _) => { viewer.muted_communities.insert(normalize_slug_key(&val)); }
                ("keyword", _) => { viewer.muted_keywords.push(val); }
                _ => {}
            }
        }
    }

    // Affinities (14-day exponential half-life decay across author, community, and tag targets)
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT target_kind, target_key, score, last_interacted_ms
                 FROM community_actor_affinities WHERE viewer_actor_id = ?1",
            )
            .map_err(|e| db_err("load affinities", e))?;
        let rows = stmt
            .query_map(params![viewer_actor_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| db_err("query affinities", e))?;
        for r in rows {
            let (tk, key, raw_score, last_ms) = r.map_err(|e| db_err("read affinity", e))?;
            let score =
                decay_affinity_score(raw_score, last_ms, effective_now, AFFINITY_HALF_LIFE_DAYS);
            if score.abs() < 1e-9 {
                continue;
            }
            match tk.as_str() {
                "author" => {
                    viewer.author_affinities.insert(key, score);
                }
                "community" => {
                    let norm = normalize_slug_key(&key);
                    if !norm.is_empty() {
                        *viewer.community_affinities.entry(norm).or_insert(0.0) += score;
                    }
                }
                "tag" => {
                    let norm = key.trim().trim_start_matches('#').to_lowercase();
                    if !norm.is_empty() {
                        *viewer.tag_affinities.entry(norm).or_insert(0.0) += score;
                    }
                }
                _ => {}
            }
        }
    }

    // Saved bookmarks & hidden posts & impression counts
    {
        let mut stmt = conn
            .prepare_cached("SELECT post_id FROM community_bookmarks WHERE actor_id = ?1")
            .map_err(|e| db_err("load saved posts", e))?;
        for r in stmt.query_map(params![viewer_actor_id], |r| r.get::<_, String>(0)).map_err(|e| db_err("query saved", e))? {
            viewer.saved_post_ids.insert(r.map_err(|e| db_err("read saved", e))?);
        }
        let mut hstmt = conn
            .prepare_cached(
                "SELECT post_id FROM community_user_signals
                 WHERE actor_id = ?1 AND signal_kind IN ('hide_post', 'not_interested') AND post_id IS NOT NULL",
            )
            .map_err(|e| db_err("load hidden posts", e))?;
        for r in hstmt.query_map(params![viewer_actor_id], |r| r.get::<_, String>(0)).map_err(|e| db_err("query hidden", e))? {
            viewer.hidden_post_ids.insert(r.map_err(|e| db_err("read hidden", e))?);
        }
        let mut istmt = conn
            .prepare_cached(
                "SELECT post_id, COUNT(*) FROM community_user_signals
                 WHERE actor_id = ?1 AND signal_kind = 'impression' AND post_id IS NOT NULL
                 GROUP BY post_id",
            )
            .map_err(|e| db_err("load impressions", e))?;
        for r in istmt.query_map(params![viewer_actor_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(|e| db_err("query impressions", e))? {
            let (pid, cnt) = r.map_err(|e| db_err("read impression", e))?;
            viewer.seen_impressions.insert(pid, cnt.max(0) as u32);
        }
    }

    // Hydrate list definition when FeedTab::List(list_id) is requested (strict privacy enforcement!)
    if let FeedTab::List(ref list_id) = req.tab {
        if let Some(list) = conn
            .query_row(
                "SELECT list_id, owner_actor_id, name, description, kind, is_private, is_pinned, members_json, communities_json, created_at_ms, updated_at_ms
                 FROM community_lists
                 WHERE list_id = ?1 AND (is_private = 0 OR owner_actor_id = ?2)",
                params![list_id, viewer_actor_id],
                row_to_list,
            )
            .optional()
            .map_err(|e| db_err("load list for feed", e))?
        {
            viewer.list_member_actors = list.member_actor_ids.into_iter().collect();
            viewer.list_community_slugs = list
                .community_slugs
                .into_iter()
                .map(|s| normalize_slug_key(&s))
                .collect();
        }
    }

    // Build viewer interest embedding oldest -> newest across votes, likes, reposts,
    // bookmarks, comments, and explicit signals (with signed-EMA negative repulsion).
    viewer.interest_embedding =
        build_viewer_interest_embedding_conn(conn, viewer_actor_id, effective_now)?;

    // Fetch participant kinds per post so ActorFilter::HumanBotDebates is 100% accurate
    let mut participants: HashMap<String, (bool, bool)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT c.post_id, a.actor_kind
                 FROM community_comments c
                 JOIN community_actors a ON a.actor_id = c.author_actor_id
                 WHERE c.is_removed = 0 AND c.is_deleted = 0
                 GROUP BY c.post_id, a.actor_kind",
            )
            .map_err(|e| db_err("load comment participant kinds", e))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| db_err("query participant kinds", e))?;
        for r in rows {
            let (pid, k) = r.map_err(|e| db_err("read participant kind", e))?;
            let entry = participants.entry(pid).or_insert((false, false));
            if k == "human" {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
        }
    }

    // Load trust scores map
    let mut trust_map: HashMap<String, f64> = HashMap::new();
    {
        let mut stmt = conn
            .prepare_cached("SELECT actor_id, trust_score FROM community_actors")
            .map_err(|e| db_err("load actor trust", e))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
            .map_err(|e| db_err("query actor trust", e))?;
        for r in rows {
            let (aid, t) = r.map_err(|e| db_err("read actor trust", e))?;
            trust_map.insert(aid, t);
        }
    }

    // Gather candidate posts with SQL WHERE pushdown before batch hydration
    let mut sql = String::from(
        "SELECT p.post_id FROM community_posts p
         JOIN community_actors a ON a.actor_id = p.author_actor_id
         LEFT JOIN communities c ON c.community_id = p.community_id
         WHERE p.status != 'deleted' AND p.is_removed = 0",
    );
    let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
    let mut push_text = |s: String| -> usize {
        bind_params.push(rusqlite::types::Value::Text(s));
        bind_params.len()
    };
    {
        let v_idx = push_text(viewer_actor_id.to_string());
        sql.push_str(&format!(
            " AND (p.visibility != 'private' OR p.author_actor_id = ?{v_idx})"
        ));
    }

    match &req.tab {
        FeedTab::Community(slug) => {
            let target_slug = normalize_slug_key(slug);
            let idx = push_text(target_slug);
            sql.push_str(&format!(" AND LOWER(c.slug) = ?{idx}"));
        }
        FeedTab::Saved => {
            let idx = push_text(viewer_actor_id.to_string());
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM community_bookmarks bm WHERE bm.post_id = p.post_id AND bm.actor_id = ?{idx})"
            ));
        }
        FeedTab::ActorPosts(handle_or_id) => {
            let target = handle_or_id.trim();
            let target_handle = target.trim_start_matches('@').trim();
            if target.is_empty() {
                sql.push_str(" AND 1 = 0");
            } else {
                let i1 = push_text(target.to_string());
                if target_handle.is_empty() {
                    sql.push_str(&format!(" AND LOWER(p.author_actor_id) = LOWER(?{i1})"));
                } else {
                    let i2 = push_text(target_handle.to_string());
                    sql.push_str(&format!(
                        " AND (LOWER(p.author_actor_id) = LOWER(?{i1}) OR LOWER(a.handle) = LOWER(?{i2}))"
                    ));
                }
            }
        }
        _ => {}
    }

    if let Some(req_flair) = req.flair.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        let idx = push_text(req_flair.to_string());
        sql.push_str(&format!(
            " AND LOWER(COALESCE(p.flair_text, '')) = LOWER(?{idx})"
        ));
    }

    match req.actor_filter {
        ActorFilter::AllCitizens | ActorFilter::HumanBotDebates => {}
        ActorFilter::HumansOnly => {
            sql.push_str(" AND a.actor_kind = 'human'");
        }
        ActorFilter::BotsOnly => {
            sql.push_str(" AND a.actor_kind IN ('bot', 'hybrid_agent')");
        }
    }

    sql.push_str(" ORDER BY p.created_at_ms DESC LIMIT 400");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| db_err("load candidate post ids", e))?;
    let post_ids: Vec<String> = stmt
        .query_map(rusqlite::params_from_iter(bind_params), |r| {
            r.get::<_, String>(0)
        })
        .map_err(|e| db_err("query candidate post ids", e))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| db_err("collect candidate post ids", e))?;

    let hydrated_posts = hydrate_post_rows_conn(conn, &post_ids, Some(viewer_actor_id))?;
    let mut candidates = Vec::with_capacity(hydrated_posts.len());
    for post in hydrated_posts {
        let mut cand = PostCandidate::from_post(post);
        if let Some(&trust) = trust_map.get(&cand.post.author_actor_id) {
            cand.author_trust_score = trust;
        }
        if let Some(&(has_h, has_b)) = participants.get(&cand.post.post_id) {
            cand.has_human_participants = cand.has_human_participants || has_h;
            cand.has_bot_participants = cand.has_bot_participants || has_b;
        }
        candidates.push(cand);
    }

    let mut req_with_now = req.clone();
    if req_with_now.now_ms.is_none() {
        req_with_now.now_ms = Some(effective_now);
    }
    Ok(CommunityRecommender::rank_feed(&viewer, candidates, &req_with_now))
}

/// Builds a viewer's 64-dim interest embedding by replaying up to 32 recent positive and negative
/// post interactions strictly oldest -> newest with signed-EMA repulsion.
pub(crate) fn build_viewer_interest_embedding_conn(
    conn: &Connection,
    viewer_actor_id: &str,
    now_ms: i64,
) -> Result<[f32; EMBEDDING_DIMS]> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT ev.post_id, ev.event_ts, ev.alpha,
                    COALESCE(c.slug, '') || ' ' || COALESCE(p.title, '') || ' ' || p.body_markdown || ' ' || p.hashtags_json
             FROM (
                 SELECT target_id AS post_id,
                        updated_at_ms AS event_ts,
                        CASE WHEN direction > 0 THEN 0.22 ELSE -0.26 END AS alpha
                 FROM community_votes
                 WHERE target_kind = 'post' AND actor_id = ?1 AND direction != 0
                 UNION ALL
                 SELECT target_id AS post_id, created_at_ms AS event_ts, 0.18 AS alpha
                 FROM community_likes
                 WHERE target_kind = 'post' AND actor_id = ?1
                 UNION ALL
                 SELECT original_post_id AS post_id, created_at_ms AS event_ts, 0.28 AS alpha
                 FROM community_reposts
                 WHERE actor_id = ?1
                 UNION ALL
                 SELECT post_id, created_at_ms AS event_ts, 0.26 AS alpha
                 FROM community_bookmarks
                 WHERE actor_id = ?1
                 UNION ALL
                 SELECT post_id, created_at_ms AS event_ts, 0.24 AS alpha
                 FROM community_comments
                 WHERE author_actor_id = ?1 AND is_removed = 0 AND is_deleted = 0
                 UNION ALL
                 SELECT post_id,
                        created_at_ms AS event_ts,
                        CASE signal_kind
                            WHEN 'show_more' THEN 0.30
                            WHEN 'share' THEN 0.20
                            WHEN 'bookmark' THEN 0.24
                            WHEN 'repost' THEN 0.26
                            WHEN 'quote' THEN 0.26
                            WHEN 'reply' THEN 0.24
                            WHEN 'upvote' THEN 0.22
                            WHEN 'like' THEN 0.18
                            WHEN 'click' THEN 0.08
                            WHEN 'dwell' THEN CASE WHEN value >= 8000.0 THEN 0.14 ELSE 0.05 END
                            WHEN 'downvote' THEN -0.26
                            WHEN 'not_interested' THEN -0.32
                            WHEN 'hide_post' THEN -0.35
                            WHEN 'report' THEN -0.35
                            ELSE 0.0
                        END AS alpha
                 FROM community_user_signals
                 WHERE actor_id = ?1 AND post_id IS NOT NULL
                   AND signal_kind IN (
                       'show_more', 'share', 'bookmark', 'repost', 'quote', 'reply',
                       'upvote', 'like', 'click', 'dwell', 'downvote',
                       'not_interested', 'hide_post', 'report'
                   )
             ) ev
             JOIN community_posts p ON p.post_id = ev.post_id
             LEFT JOIN communities c ON c.community_id = p.community_id
             WHERE ABS(ev.alpha) > 1e-6
             ORDER BY ev.event_ts DESC, ev.post_id ASC
             LIMIT 32",
        )
        .map_err(|e| db_err("prepare viewer interest embedding query", e))?;

    let rows = stmt
        .query_map(params![viewer_actor_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| db_err("query viewer interest embedding events", e))?;

    let mut events: Vec<(String, i64, f64, String)> = Vec::new();
    for r in rows {
        events.push(r.map_err(|e| db_err("read viewer interest embedding event", e))?);
    }
    // Replay strictly oldest -> newest so the most recent interactions carry the highest EMA weight.
    events.reverse();

    let mut interest_vec = [0.0_f32; EMBEDDING_DIMS];
    for (_post_id, event_ts, base_alpha, text) in events {
        let emb = embed_text_64(&text);
        let decayed =
            decay_affinity_score(base_alpha, event_ts, now_ms, AFFINITY_HALF_LIFE_DAYS);
        // Preserve a bounded floor so older interactions still contribute while recent ones dominate.
        let eff_alpha = if base_alpha > 0.0 {
            decayed.max(base_alpha * 0.15)
        } else {
            decayed.min(base_alpha * 0.15)
        };
        interest_vec = blend_interest_vector(&interest_vec, &emb, eff_alpha as f32);
    }
    Ok(interest_vec)
}

/// Exports a time-decayed summary of a viewer's Community interests, negative preferences,
/// mutes/blocks, recent signals, and signed-EMA interest vector for cross-surface bridging.
pub fn export_viewer_interest_snapshot_conn(
    conn: &Connection,
    viewer_actor_id: &str,
    now_ms: i64,
    limit: usize,
) -> Result<ViewerInterestSnapshot> {
    let cap = limit.clamp(1, 100);
    let mut pos_tags: Vec<WeightedAffinityEntry> = Vec::new();
    let mut neg_tags: Vec<WeightedAffinityEntry> = Vec::new();
    let mut pos_authors: Vec<WeightedAffinityEntry> = Vec::new();
    let mut neg_authors: Vec<WeightedAffinityEntry> = Vec::new();
    let mut pos_comms: Vec<WeightedAffinityEntry> = Vec::new();
    let mut neg_comms: Vec<WeightedAffinityEntry> = Vec::new();

    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT target_kind, target_key, score, interaction_count, last_interacted_ms
                 FROM community_actor_affinities
                 WHERE viewer_actor_id = ?1",
            )
            .map_err(|e| db_err("prepare export viewer affinities", e))?;
        let rows = stmt
            .query_map(params![viewer_actor_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| db_err("query export viewer affinities", e))?;

        let mut merged_comms: HashMap<String, WeightedAffinityEntry> = HashMap::new();
        let mut merged_tags: HashMap<String, WeightedAffinityEntry> = HashMap::new();
        for r in rows {
            let (kind, key, raw_score, interaction_count, last_interacted_ms) =
                r.map_err(|e| db_err("read export viewer affinity", e))?;
            let decayed =
                decay_affinity_score(raw_score, last_interacted_ms, now_ms, AFFINITY_HALF_LIFE_DAYS);
            if decayed.abs() < 1e-6 {
                continue;
            }
            match kind.as_str() {
                "author" => {
                    let entry = WeightedAffinityEntry {
                        key,
                        decayed_score: decayed,
                        raw_score,
                        interaction_count,
                        last_interacted_ms,
                    };
                    if decayed > 0.0 {
                        pos_authors.push(entry);
                    } else {
                        neg_authors.push(entry);
                    }
                }
                "community" => {
                    let norm = normalize_slug_key(&key);
                    if norm.is_empty() {
                        continue;
                    }
                    merged_comms
                        .entry(norm.clone())
                        .and_modify(|e| {
                            e.decayed_score += decayed;
                            e.raw_score += raw_score;
                            e.interaction_count =
                                e.interaction_count.saturating_add(interaction_count);
                            e.last_interacted_ms = e.last_interacted_ms.max(last_interacted_ms);
                        })
                        .or_insert(WeightedAffinityEntry {
                            key: norm,
                            decayed_score: decayed,
                            raw_score,
                            interaction_count,
                            last_interacted_ms,
                        });
                }
                "tag" => {
                    let norm = key.trim().trim_start_matches('#').to_lowercase();
                    if norm.is_empty() {
                        continue;
                    }
                    merged_tags
                        .entry(norm.clone())
                        .and_modify(|e| {
                            e.decayed_score += decayed;
                            e.raw_score += raw_score;
                            e.interaction_count =
                                e.interaction_count.saturating_add(interaction_count);
                            e.last_interacted_ms = e.last_interacted_ms.max(last_interacted_ms);
                        })
                        .or_insert(WeightedAffinityEntry {
                            key: norm,
                            decayed_score: decayed,
                            raw_score,
                            interaction_count,
                            last_interacted_ms,
                        });
                }
                _ => {}
            }
        }
        for entry in merged_comms.into_values() {
            if entry.decayed_score > 1e-6 {
                pos_comms.push(entry);
            } else if entry.decayed_score < -1e-6 {
                neg_comms.push(entry);
            }
        }
        for entry in merged_tags.into_values() {
            if entry.decayed_score > 1e-6 {
                pos_tags.push(entry);
            } else if entry.decayed_score < -1e-6 {
                neg_tags.push(entry);
            }
        }
    }

    let sort_pos = |list: &mut Vec<WeightedAffinityEntry>| {
        list.sort_by(|a, b| {
            b.decayed_score
                .total_cmp(&a.decayed_score)
                .then_with(|| b.last_interacted_ms.cmp(&a.last_interacted_ms))
                .then_with(|| a.key.cmp(&b.key))
        });
        list.truncate(cap);
    };
    let sort_neg = |list: &mut Vec<WeightedAffinityEntry>| {
        list.sort_by(|a, b| {
            a.decayed_score
                .total_cmp(&b.decayed_score)
                .then_with(|| b.last_interacted_ms.cmp(&a.last_interacted_ms))
                .then_with(|| a.key.cmp(&b.key))
        });
        list.truncate(cap);
    };

    sort_pos(&mut pos_tags);
    sort_neg(&mut neg_tags);
    sort_pos(&mut pos_authors);
    sort_neg(&mut neg_authors);
    sort_pos(&mut pos_comms);
    sort_neg(&mut neg_comms);

    let mut muted_keywords: Vec<String> = Vec::new();
    let mut muted_or_blocked_authors: Vec<String> = Vec::new();
    let mut muted_communities: Vec<String> = Vec::new();
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT target_kind, target_value
                 FROM community_mutes_blocks
                 WHERE owner_actor_id = ?1
                 ORDER BY created_at_ms DESC",
            )
            .map_err(|e| db_err("prepare export mutes/blocks", e))?;
        let rows = stmt
            .query_map(params![viewer_actor_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| db_err("query export mutes/blocks", e))?;
        for r in rows {
            let (tk, val) = r.map_err(|e| db_err("read export mute/block", e))?;
            match tk.as_str() {
                "keyword" => {
                    let clean = val.trim().to_lowercase();
                    if !clean.is_empty() && !muted_keywords.contains(&clean) {
                        muted_keywords.push(clean);
                    }
                }
                "actor" => {
                    let clean = val.trim().to_string();
                    if !clean.is_empty() && !muted_or_blocked_authors.contains(&clean) {
                        muted_or_blocked_authors.push(clean);
                    }
                }
                "community" => {
                    let clean = normalize_slug_key(&val);
                    if !clean.is_empty() && !muted_communities.contains(&clean) {
                        muted_communities.push(clean);
                    }
                }
                _ => {}
            }
        }
    }

    let mut recent_signals: Vec<RecentSignalSnapshot> = Vec::new();
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT s.signal_kind, s.post_id, s.target_actor_id, c.slug,
                        p.hashtags_json, p.title, p.body_markdown, s.value, s.created_at_ms
                 FROM community_user_signals s
                 LEFT JOIN community_posts p ON p.post_id = s.post_id
                 LEFT JOIN communities c ON c.community_id = COALESCE(s.community_id, p.community_id)
                 WHERE s.actor_id = ?1
                 ORDER BY s.created_at_ms DESC, s.signal_id DESC
                 LIMIT ?2",
            )
            .map_err(|e| db_err("prepare export recent signals", e))?;
        let rows = stmt
            .query_map(params![viewer_actor_id, cap as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, f64>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })
            .map_err(|e| db_err("query export recent signals", e))?;
        for r in rows {
            let (
                signal_kind,
                post_id,
                target_actor_id,
                comm_slug,
                hashtags_opt,
                title_opt,
                body_opt,
                value,
                created_at_ms,
            ) = r.map_err(|e| db_err("read export recent signal", e))?;
            let tags = match (&hashtags_opt, &body_opt) {
                (Some(hj), Some(body)) => {
                    extract_normalized_post_tags(hj, title_opt.as_deref(), body)
                }
                _ => Vec::new(),
            };
            let title_snippet = title_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| body_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                .map(|s| s.chars().take(120).collect::<String>());
            recent_signals.push(RecentSignalSnapshot {
                signal_kind,
                post_id,
                target_actor_id,
                community_slug: comm_slug
                    .as_deref()
                    .map(normalize_slug_key)
                    .filter(|s| !s.is_empty()),
                tags,
                title_snippet,
                value,
                created_at_ms,
            });
        }
    }

    let interest_embedding =
        build_viewer_interest_embedding_conn(conn, viewer_actor_id, now_ms)?.to_vec();

    Ok(ViewerInterestSnapshot {
        viewer_actor_id: viewer_actor_id.to_string(),
        generated_at_ms: now_ms,
        positive_tags: pos_tags,
        negative_tags: neg_tags,
        positive_authors: pos_authors,
        negative_authors: neg_authors,
        positive_communities: pos_comms,
        negative_communities: neg_comms,
        muted_keywords,
        muted_or_blocked_authors,
        muted_communities,
        recent_signals,
        interest_embedding,
    })
}

fn current_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl CommunityStore {
    pub fn list_lists(&self, owner_actor_id: &str) -> Result<Vec<CommunityListDto>> {
        self.with_conn(|conn| list_lists_conn(conn, owner_actor_id))
    }
    pub fn create_list(&self, owner_actor_id: &str, req: &CreateCommunityListRequest, now_ms: i64) -> Result<CommunityListDto> {
        self.with_transaction(|tx| create_list_tx(tx, owner_actor_id, req, now_ms))
    }
    pub fn update_list(&self, list_id: &str, actor_id: &str, patch: &UpdateCommunityListRequest, now_ms: i64) -> Result<CommunityListDto> {
        self.with_transaction(|tx| update_list_tx(tx, list_id, actor_id, patch, now_ms))
    }
    pub fn delete_list(&self, list_id: &str, actor_id: &str) -> Result<bool> {
        self.with_transaction(|tx| delete_list_tx(tx, list_id, actor_id))
    }
    pub fn record_signal(&self, actor_id: &str, req: &RecordSignalRequest, now_ms: i64) -> Result<RecordSignalResponse> {
        self.with_transaction(|tx| record_signal_tx(tx, actor_id, req, now_ms))
    }
    pub fn get_algo_prefs(&self, actor_id: &str) -> Result<AlgoPreferencesDto> {
        self.with_conn(|conn| get_algo_prefs_conn(conn, actor_id))
    }
    pub fn put_algo_prefs(&self, actor_id: &str, prefs: &AlgoPreferencesDto, now_ms: i64) -> Result<AlgoPreferencesDto> {
        self.with_transaction(|tx| put_algo_prefs_tx(tx, actor_id, prefs, now_ms))
    }
    pub fn list_notifications(&self, recipient_actor_id: &str, kind_filter: Option<CommunityNotificationKind>, limit: usize) -> Result<NotificationsListResponse> {
        self.with_conn(|conn| list_notifications_conn(conn, recipient_actor_id, kind_filter, limit))
    }
    pub fn mark_notifications_read(&self, recipient_actor_id: &str, notif_ids: Option<&[String]>) -> Result<u64> {
        self.with_transaction(|tx| mark_notifications_read_tx(tx, recipient_actor_id, notif_ids))
    }
    pub fn get_trending(&self, now_ms: i64, limit: usize) -> Result<Vec<TrendingTopicDto>> {
        self.with_conn(|conn| get_trending_conn(conn, now_ms, limit))
    }
    pub fn get_feed(&self, viewer_actor_id: &str, req: &FeedRequestDto, now_ms: i64) -> Result<FeedResponseDto> {
        self.with_conn(|conn| get_feed_conn(conn, viewer_actor_id, req, now_ms))
    }
    pub fn export_viewer_interest_snapshot(&self, viewer_actor_id: &str, limit: usize) -> Result<ViewerInterestSnapshot> {
        self.export_viewer_interest_snapshot_at(viewer_actor_id, current_epoch_ms(), limit)
    }
    pub fn export_viewer_interest_snapshot_at(&self, viewer_actor_id: &str, now_ms: i64, limit: usize) -> Result<ViewerInterestSnapshot> {
        self.with_conn(|conn| export_viewer_interest_snapshot_conn(conn, viewer_actor_id, now_ms, limit))
    }
    pub fn check_and_record_bot_cooldown(&self, bot_actor_id: &str, scope_key: &str, min_cooldown_ms: i64, max_per_hour: i64, now_ms: i64) -> Result<bool> {
        self.with_transaction(|tx| check_and_record_bot_cooldown_tx(tx, bot_actor_id, scope_key, min_cooldown_ms, max_per_hour, now_ms))
    }
    /// Pure-SQL search fallback (used by offline client builds where Tantivy `search` feature is not enabled).
    pub fn search_posts_sql(&self, query: &str, viewer_actor_id: Option<&str>, limit: usize) -> Result<Vec<CommunityPostDto>> {
        let parsed = parse_search_operators(query);
        let free_lower = parsed.free_text.to_lowercase();
        let terms: Vec<&str> = free_lower.split_whitespace().collect();
        let seen_empty_query = terms.is_empty()
            && parsed.community.is_none()
            && parsed.author.is_none()
            && parsed.flair.is_none()
            && parsed.actor_kind.is_none()
            && parsed.has_media.is_none()
            && parsed.has_poll.is_none()
            && parsed.has_link.is_none();
        if seen_empty_query {
            return Ok(Vec::new());
        }

        let max_out = limit.clamp(1, 100);
        self.with_conn(|conn| {
            let mut sql = String::from(
                "SELECT p.post_id
                 FROM community_posts p
                 JOIN community_actors a ON a.actor_id = p.author_actor_id
                 LEFT JOIN communities c ON c.community_id = p.community_id
                 WHERE p.status = 'published' AND p.is_removed = 0 AND p.visibility != 'private'",
            );
            let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
            let mut push_text = |s: String| -> usize {
                bind_params.push(rusqlite::types::Value::Text(s));
                bind_params.len()
            };

            if let Some(ref comm) = parsed.community {
                let idx = push_text(comm.clone());
                sql.push_str(&format!(" AND LOWER(c.slug) = LOWER(?{idx})"));
            }
            if let Some(ref author) = parsed.author {
                let idx = push_text(author.clone());
                sql.push_str(&format!(" AND LOWER(a.handle) = LOWER(?{idx})"));
            }
            if let Some(ref flair) = parsed.flair {
                let idx = push_text(flair.clone());
                sql.push_str(&format!(
                    " AND LOWER(COALESCE(p.flair_text, '')) = LOWER(?{idx})"
                ));
            }
            if let Some(k) = parsed.actor_kind {
                match k {
                    ActorKind::Bot => {
                        sql.push_str(" AND a.actor_kind IN ('bot', 'hybrid_agent')");
                    }
                    ActorKind::Human => {
                        sql.push_str(" AND a.actor_kind = 'human'");
                    }
                    ActorKind::HybridAgent => {
                        sql.push_str(" AND a.actor_kind = 'hybrid_agent'");
                    }
                }
            }
            if parsed.has_media == Some(true) {
                sql.push_str(" AND p.media_json != '[]' AND LENGTH(TRIM(p.media_json)) > 2");
            }
            if parsed.has_poll == Some(true) {
                sql.push_str(" AND p.poll_json IS NOT NULL AND LENGTH(TRIM(p.poll_json)) > 0");
            }
            if parsed.has_link == Some(true) {
                sql.push_str(
                    " AND (p.post_format = 'link' OR p.link_preview_json IS NOT NULL \
                     OR INSTR(p.body_markdown, 'http://') > 0 OR INSTR(p.body_markdown, 'https://') > 0)",
                );
            }
            let mut has_non_ascii_term = false;
            for t in &terms {
                if t.is_ascii() {
                    let idx = push_text((*t).to_string());
                    sql.push_str(&format!(
                        " AND INSTR(LOWER(COALESCE(p.title, '') || ' ' || p.body_markdown || ' ' || p.hashtags_json || ' ' || a.handle), ?{idx}) > 0"
                    ));
                } else {
                    has_non_ascii_term = true;
                }
            }

            let sql_limit = if has_non_ascii_term || parsed.has_link == Some(true) {
                400_i64
            } else {
                (max_out as i64).saturating_mul(2).min(400)
            };
            bind_params.push(rusqlite::types::Value::Integer(sql_limit));
            let lim_idx = bind_params.len();
            sql.push_str(&format!(" ORDER BY p.hot_score DESC LIMIT ?{lim_idx}"));

            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| db_err("prepare sql search", e))?;
            let ids: Vec<String> = stmt
                .query_map(rusqlite::params_from_iter(bind_params), |r| {
                    r.get::<_, String>(0)
                })
                .map_err(|e| db_err("query sql search", e))?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| db_err("collect sql search", e))?;

            let hydrated = hydrate_post_rows_conn(conn, &ids, viewer_actor_id)?;
            let mut out = Vec::with_capacity(max_out.min(hydrated.len()));
            for p in hydrated {
                if parsed.has_media == Some(true) && p.media.is_empty() {
                    continue;
                }
                if parsed.has_poll == Some(true) && p.poll.is_none() {
                    continue;
                }
                if parsed.has_link == Some(true) {
                    let has_link = p.format == PostFormat::Link
                        || p.link_preview.is_some()
                        || !extract_entities(&p.body).urls.is_empty();
                    if !has_link {
                        continue;
                    }
                }
                if !terms.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        p.title.as_deref().unwrap_or(""),
                        p.body,
                        p.tags.join(" "),
                        p.author_handle
                    )
                    .to_lowercase();
                    if !terms.iter().all(|t| hay.contains(t)) {
                        continue;
                    }
                }
                out.push(p);
                if out.len() >= max_out {
                    break;
                }
            }
            Ok(out)
        })
    }
}
