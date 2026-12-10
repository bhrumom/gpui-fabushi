//! Query helpers for custom feeds, interactions, viewer interest vectors, and candidate selection.

use std::collections::{HashMap, HashSet};

use rusqlite::{OptionalExtension, params};

use atproto_core::syntax::{AtUri, Did};

use crate::algos::{BotFilterMode, CustomFeedSpec, FeedRankingMode};
use crate::error::FeedGenResult;
use crate::math::{EMBEDDING_DIMS, decode_embedding_bytes, encode_embedding_bytes};
use crate::store::{FeedGenStore, IndexedPost, ViewerItemFeedback, decode_post_row};

/// Engagement evidence from a viewer's 1-hop followed accounts on a candidate post.
#[derive(Clone, Debug)]
pub struct FriendEngagement {
    pub post: IndexedPost,
    pub friend_actors: HashSet<String>,
    pub latest_activity_ms: i64,
    pub repost_uri: Option<String>,
}

impl FeedGenStore {
    /// Registers or updates a dynamic custom feed specification in SQLite.
    pub fn upsert_custom_feed(&self, spec: &CustomFeedSpec) -> FeedGenResult<()> {
        let tags_json = serde_json::to_string(&spec.tags)?;
        let authors_json = serde_json::to_string(&spec.authors)?;
        let keywords_json = serde_json::to_string(&spec.keywords)?;
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO custom_feeds (
                uri, publisher_did, rkey, display_name, description, tags_json, authors_json,
                keywords_json, bot_filter, ranking_mode, accepts_interactions, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                spec.uri.as_str(),
                spec.publisher_did.as_str(),
                spec.rkey,
                spec.display_name,
                spec.description.as_deref(),
                tags_json,
                authors_json,
                keywords_json,
                spec.bot_filter.as_str(),
                spec.ranking_mode.as_str(),
                i64::from(spec.accepts_interactions),
                spec.created_at_ms,
            ],
        )?;
        Ok(())
    }

    /// Removes a dynamic custom feed by AT-URI. Returns `true` if a row existed.
    pub fn delete_custom_feed(&self, uri: &AtUri) -> FeedGenResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM custom_feeds WHERE uri = ?1",
            params![uri.as_str()],
        )?;
        Ok(changed > 0)
    }

    /// Fetches a dynamic custom feed specification by exact AT-URI.
    pub fn get_custom_feed(&self, uri: &AtUri) -> FeedGenResult<Option<CustomFeedSpec>> {
        self.with_reader(|conn| {
            let row = conn
                .query_row(
                    "SELECT uri, publisher_did, rkey, display_name, description, tags_json,
                            authors_json, keywords_json, bot_filter, ranking_mode,
                            accepts_interactions, created_at_ms
                     FROM custom_feeds WHERE uri = ?1",
                    params![uri.as_str()],
                    decode_custom_feed_row,
                )
                .optional()?;
            match row {
                Some(parsed) => Ok(Some(parsed?)),
                None => Ok(None),
            }
        })
    }

    /// Lists all dynamically registered custom feeds ordered deterministically by `uri ASC`.
    pub fn list_custom_feeds(&self) -> FeedGenResult<Vec<CustomFeedSpec>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT uri, publisher_did, rkey, display_name, description, tags_json,
                        authors_json, keywords_json, bot_filter, ranking_mode,
                        accepts_interactions, created_at_ms
                 FROM custom_feeds ORDER BY uri ASC",
            )?;
            let rows = stmt.query_map([], decode_custom_feed_row)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row??);
            }
            Ok(out)
        })
    }

    /// Loads up to `limit` most recently indexed posts ordered by `(indexed_at_ms DESC, cid DESC)`.
    pub fn load_recent_posts(&self, limit: usize) -> FeedGenResult<Vec<IndexedPost>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT uri, cid, author_did, text, tags_json, langs_json, has_media, is_creation_ref,
                        reply_root_uri, reply_parent_uri, quote_uri, like_count, repost_count,
                        reply_count, quote_count, created_at_ms, indexed_at_ms, embedding
                 FROM indexed_posts
                 ORDER BY indexed_at_ms DESC, cid DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], decode_post_row)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row??);
            }
            Ok(out)
        })
    }

    /// Loads all DIDs identified as first-class AI bots (`"bot"` label or `app.fabushi.bot.declaration`).
    pub fn load_bot_actor_dids(&self) -> FeedGenResult<HashSet<String>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT did FROM bot_actors WHERE has_bot_label = 1 OR has_declaration = 1",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = HashSet::new();
            for row in rows {
                out.insert(row?);
            }
            Ok(out)
        })
    }

    /// Loads all creation item URIs and associated bot/author DIDs for `bot-showcase`.
    pub fn load_creation_authors_and_uris(&self) -> FeedGenResult<(HashSet<String>, HashSet<String>)> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached("SELECT uri, author_did, bot_did FROM creation_items")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            let mut uris = HashSet::new();
            let mut bot_dids = HashSet::new();
            for row in rows {
                let (u, _author, bot_did) = row?;
                uris.insert(u);
                if let Some(b) = bot_did {
                    bot_dids.insert(b);
                }
            }
            Ok((uris, bot_dids))
        })
    }

    /// Returns the set of DIDs followed by `follower_did`.
    pub fn get_followed_dids(&self, follower_did: &Did) -> FeedGenResult<HashSet<String>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT subject_did FROM actor_follows WHERE follower_did = ?1",
            )?;
            let rows = stmt.query_map(params![follower_did.as_str()], |r| r.get::<_, String>(0))?;
            let mut out = HashSet::new();
            for row in rows {
                out.insert(row?);
            }
            Ok(out)
        })
    }

    /// Aggregates posts liked, reposted, quoted, or authored by `followed_dids` since `cutoff_ms`.
    pub fn load_friend_engaged_posts(
        &self,
        followed_dids: &HashSet<String>,
        cutoff_ms: i64,
    ) -> FeedGenResult<Vec<FriendEngagement>> {
        if followed_dids.is_empty() {
            return Ok(Vec::new());
        }
        let posts = self.load_recent_posts(1_000)?;
        let post_map: HashMap<String, IndexedPost> = posts
            .iter()
            .cloned()
            .map(|p| (p.uri.clone(), p))
            .collect();

        let mut agg: HashMap<String, FriendEngagement> = HashMap::new();

        // 1. Posts authored or quoted by followed accounts within trailing window.
        for post in &posts {
            if followed_dids.contains(&post.author_did) && post.indexed_at_ms >= cutoff_ms {
                let entry = agg
                    .entry(post.uri.clone())
                    .or_insert_with(|| FriendEngagement {
                        post: post.clone(),
                        friend_actors: HashSet::new(),
                        latest_activity_ms: post.indexed_at_ms,
                        repost_uri: None,
                    });
                entry.friend_actors.insert(post.author_did.clone());
                entry.latest_activity_ms = entry.latest_activity_ms.max(post.indexed_at_ms);

                if let Some(quoted_uri) = &post.quote_uri
                    && let Some(quoted_post) = post_map.get(quoted_uri)
                {
                    let q_entry =
                        agg.entry(quoted_uri.clone())
                            .or_insert_with(|| FriendEngagement {
                                post: quoted_post.clone(),
                                friend_actors: HashSet::new(),
                                latest_activity_ms: post.indexed_at_ms,
                                repost_uri: None,
                            });
                    q_entry.friend_actors.insert(post.author_did.clone());
                    q_entry.latest_activity_ms = q_entry.latest_activity_ms.max(post.indexed_at_ms);
                }
            }
        }

        // 2. Likes and reposts by followed accounts within trailing window (pooled WAL reader).
        self.with_reader(|conn| {
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT actor_did, subject_uri, created_at_ms FROM post_likes WHERE created_at_ms >= ?1",
                )?;
                let rows = stmt.query_map(params![cutoff_ms], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (actor, subj, ts) = row?;
                    if !followed_dids.contains(&actor) {
                        continue;
                    }
                    if let Some(post) = post_map.get(&subj) {
                        let entry = agg.entry(subj).or_insert_with(|| FriendEngagement {
                            post: post.clone(),
                            friend_actors: HashSet::new(),
                            latest_activity_ms: ts,
                            repost_uri: None,
                        });
                        entry.friend_actors.insert(actor);
                        entry.latest_activity_ms = entry.latest_activity_ms.max(ts);
                    }
                }
            }
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT repost_uri, actor_did, subject_uri, created_at_ms FROM post_reposts WHERE created_at_ms >= ?1",
                )?;
                let rows = stmt.query_map(params![cutoff_ms], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?;
                for row in rows {
                    let (repost_uri, actor, subj, ts) = row?;
                    if !followed_dids.contains(&actor) {
                        continue;
                    }
                    if let Some(post) = post_map.get(&subj) {
                        let entry = agg.entry(subj).or_insert_with(|| FriendEngagement {
                            post: post.clone(),
                            friend_actors: HashSet::new(),
                            latest_activity_ms: ts,
                            repost_uri: Some(repost_uri.clone()),
                        });
                        entry.friend_actors.insert(actor);
                        if ts >= entry.latest_activity_ms {
                            entry.latest_activity_ms = ts;
                            entry.repost_uri = Some(repost_uri);
                        }
                    }
                }
            }
            Ok(())
        })?;

        Ok(agg.into_values().collect())
    }

    /// Persists a viewer interaction event from `app.bsky.feed.sendInteractions`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_interaction(
        &self,
        viewer_did: &Did,
        item_uri: &str,
        event: &str,
        feed_context: Option<&str>,
        req_id: Option<&str>,
        delta: f64,
        created_at_ms: i64,
    ) -> FeedGenResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO viewer_interactions (
                viewer_did, item_uri, event, feed_context, req_id, delta, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                viewer_did.as_str(),
                item_uri,
                event,
                feed_context,
                req_id,
                delta,
                created_at_ms,
            ],
        )?;
        Ok(())
    }

    /// Loads per-item aggregated feedback deltas and seen counts for `viewer_did`.
    pub fn load_viewer_feedback(
        &self,
        viewer_did: &Did,
    ) -> FeedGenResult<HashMap<String, ViewerItemFeedback>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT item_uri, event, delta FROM viewer_interactions WHERE viewer_did = ?1",
            )?;
            let rows = stmt.query_map(params![viewer_did.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                ))
            })?;
            let mut map: HashMap<String, ViewerItemFeedback> = HashMap::new();
            for row in rows {
                let (uri, event, delta) = row?;
                let entry = map.entry(uri).or_default();
                entry.net_delta += delta;
                if event.ends_with("#interactionSeen") || event == "interactionSeen" {
                    entry.seen_count += 1;
                }
                if delta < 0.0 {
                    entry.negative_count += 1;
                }
            }
            Ok(map)
        })
    }

    /// Reads a viewer's 64-dim EMA interest vector (returns zero vector if absent).
    pub fn get_viewer_interest_vector(&self, viewer_did: &Did) -> FeedGenResult<[f32; EMBEDDING_DIMS]> {
        self.with_reader(|conn| {
            let raw: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT vector FROM viewer_interest_vectors WHERE viewer_did = ?1",
                    params![viewer_did.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(raw
                .map(|b| decode_embedding_bytes(&b))
                .unwrap_or([0.0_f32; EMBEDDING_DIMS]))
        })
    }

    /// Persists an updated 64-dim EMA interest vector for `viewer_did`.
    pub fn save_viewer_interest_vector(
        &self,
        viewer_did: &Did,
        vector: &[f32; EMBEDDING_DIMS],
        updated_at_ms: i64,
    ) -> FeedGenResult<()> {
        let bytes = encode_embedding_bytes(vector);
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO viewer_interest_vectors (viewer_did, vector, updated_at_ms)
             VALUES (?1, ?2, ?3)",
            params![viewer_did.as_str(), bytes.as_slice(), updated_at_ms],
        )?;
        Ok(())
    }

    /// Exports a viewer's ATProto/FeedGen profile snapshot (recent positive/negative interactions,
    /// decayed tag/author weights, followed DIDs, and interest-vector status) for cross-surface bridging.
    pub fn get_viewer_profile_snapshot(
        &self,
        viewer_did: &Did,
        now_ms: i64,
        limit: usize,
    ) -> FeedGenResult<ViewerProfileSnapshot> {
        let cap = limit.clamp(1, 100);
        let did_str = viewer_did.as_str();
        self.with_reader(|conn| {
            let vec_row: Option<(Vec<u8>, i64)> = conn
                .query_row(
                    "SELECT vector, updated_at_ms FROM viewer_interest_vectors WHERE viewer_did = ?1",
                    params![did_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (has_interest_vector, interest_vector_updated_at_ms) = match vec_row {
                Some((bytes, updated_at)) => {
                    let decoded = decode_embedding_bytes(&bytes);
                    let non_zero = decoded.iter().any(|v| v.is_finite() && v.abs() > 1e-6);
                    (non_zero, Some(updated_at))
                }
                None => (false, None),
            };

            let mut agg: HashMap<String, ViewerInteractionSummary> = HashMap::new();
            let mut total_interactions: u64 = 0;

            let decay_weight = |raw: f64, ts_ms: i64| -> f64 {
                if !raw.is_finite() {
                    return 0.0;
                }
                let age_days = (now_ms.saturating_sub(ts_ms).max(0) as f64) / 86_400_000.0;
                raw * (-std::f64::consts::LN_2 * age_days / 14.0).exp()
            };

            // 1. Explicit sendInteractions rows
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT vi.item_uri, vi.event, vi.delta, vi.created_at_ms,
                            p.author_did, p.tags_json, p.text
                     FROM viewer_interactions vi
                     LEFT JOIN indexed_posts p ON p.uri = vi.item_uri
                     WHERE vi.viewer_did = ?1
                     ORDER BY vi.created_at_ms DESC, vi.id DESC
                     LIMIT 500",
                )?;
                let rows = stmt.query_map(params![did_str], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, f64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                })?;
                for row in rows {
                    let (uri, event, delta, ts_ms, author_did, tags_json, text_opt) = row?;
                    total_interactions = total_interactions.saturating_add(1);
                    let tags: Vec<String> = tags_json
                        .as_deref()
                        .and_then(|j| serde_json::from_str::<Vec<String>>(j).ok())
                        .unwrap_or_default();
                    let snippet = text_opt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(120).collect::<String>());
                    let entry = agg.entry(uri.clone()).or_insert_with(|| {
                        ViewerInteractionSummary {
                            item_uri: uri,
                            author_did: author_did.clone(),
                            tags: tags.clone(),
                            text_snippet: snippet.clone(),
                            net_delta: 0.0,
                            seen_count: 0,
                            negative_count: 0,
                            last_event_ms: ts_ms,
                        }
                    });
                    if entry.author_did.is_none() {
                        entry.author_did = author_did;
                    }
                    if entry.tags.is_empty() && !tags.is_empty() {
                        entry.tags = tags;
                    }
                    if entry.text_snippet.is_none() {
                        entry.text_snippet = snippet;
                    }
                    entry.net_delta += decay_weight(delta, ts_ms);
                    if event.ends_with("#interactionSeen") || event == "interactionSeen" {
                        entry.seen_count = entry.seen_count.saturating_add(1);
                    }
                    if delta < 0.0 {
                        entry.negative_count = entry.negative_count.saturating_add(1);
                    }
                    entry.last_event_ms = entry.last_event_ms.max(ts_ms);
                }
            }

            // 2. Jetstream likes & reposts authored by viewer_did
            for (sql, weight) in [
                (
                    "SELECT pl.subject_uri, pl.created_at_ms, p.author_did, p.tags_json, p.text
                     FROM post_likes pl
                     LEFT JOIN indexed_posts p ON p.uri = pl.subject_uri
                     WHERE pl.actor_did = ?1
                     ORDER BY pl.created_at_ms DESC
                     LIMIT 200",
                    1.0_f64,
                ),
                (
                    "SELECT pr.subject_uri, pr.created_at_ms, p.author_did, p.tags_json, p.text
                     FROM post_reposts pr
                     LEFT JOIN indexed_posts p ON p.uri = pr.subject_uri
                     WHERE pr.actor_did = ?1
                     ORDER BY pr.created_at_ms DESC
                     LIMIT 200",
                    2.5_f64,
                ),
            ] {
                let mut stmt = conn.prepare_cached(sql)?;
                let rows = stmt.query_map(params![did_str], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?;
                for row in rows {
                    let (uri, ts_ms, author_did, tags_json, text_opt) = row?;
                    total_interactions = total_interactions.saturating_add(1);
                    let tags: Vec<String> = tags_json
                        .as_deref()
                        .and_then(|j| serde_json::from_str::<Vec<String>>(j).ok())
                        .unwrap_or_default();
                    let snippet = text_opt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(120).collect::<String>());
                    let entry = agg.entry(uri.clone()).or_insert_with(|| {
                        ViewerInteractionSummary {
                            item_uri: uri,
                            author_did: author_did.clone(),
                            tags: tags.clone(),
                            text_snippet: snippet.clone(),
                            net_delta: 0.0,
                            seen_count: 0,
                            negative_count: 0,
                            last_event_ms: ts_ms,
                        }
                    });
                    if entry.author_did.is_none() {
                        entry.author_did = author_did;
                    }
                    if entry.tags.is_empty() && !tags.is_empty() {
                        entry.tags = tags;
                    }
                    if entry.text_snippet.is_none() {
                        entry.text_snippet = snippet;
                    }
                    entry.net_delta += decay_weight(weight, ts_ms);
                    entry.last_event_ms = entry.last_event_ms.max(ts_ms);
                }
            }

            let mut positive_interactions = Vec::new();
            let mut negative_interactions = Vec::new();
            let mut tag_weights: HashMap<String, f64> = HashMap::new();
            let mut author_weights: HashMap<String, f64> = HashMap::new();

            for item in agg.into_values() {
                if item.net_delta.abs() > 1e-6 {
                    if let Some(ref author) = item.author_did {
                        if author != did_str {
                            *author_weights.entry(author.clone()).or_insert(0.0) += item.net_delta;
                        }
                    }
                    for tag in &item.tags {
                        let norm = tag.trim().trim_start_matches('#').to_ascii_lowercase();
                        if !norm.is_empty() {
                            *tag_weights.entry(norm).or_insert(0.0) += item.net_delta;
                        }
                    }
                }
                if item.net_delta > 1e-6 {
                    positive_interactions.push(item);
                } else if item.net_delta < -1e-6 {
                    negative_interactions.push(item);
                }
            }

            positive_interactions.sort_by(|a, b| {
                b.net_delta
                    .total_cmp(&a.net_delta)
                    .then_with(|| b.last_event_ms.cmp(&a.last_event_ms))
                    .then_with(|| a.item_uri.cmp(&b.item_uri))
            });
            positive_interactions.truncate(cap);

            negative_interactions.sort_by(|a, b| {
                a.net_delta
                    .total_cmp(&b.net_delta)
                    .then_with(|| b.last_event_ms.cmp(&a.last_event_ms))
                    .then_with(|| a.item_uri.cmp(&b.item_uri))
            });
            negative_interactions.truncate(cap);

            let split_weights = |map: HashMap<String, f64>| -> (Vec<(String, f64)>, Vec<(String, f64)>) {
                let mut pos = Vec::new();
                let mut neg = Vec::new();
                for (k, w) in map {
                    if w > 1e-6 {
                        pos.push((k, w));
                    } else if w < -1e-6 {
                        neg.push((k, w));
                    }
                }
                pos.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                neg.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                pos.truncate(cap);
                neg.truncate(cap);
                (pos, neg)
            };

            let (positive_tags, negative_tags) = split_weights(tag_weights);
            let (positive_authors, negative_authors) = split_weights(author_weights);

            let mut followed_dids: Vec<String> = Vec::new();
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT subject_did FROM actor_follows WHERE follower_did = ?1
                     ORDER BY created_at_ms DESC LIMIT 200",
                )?;
                let rows = stmt.query_map(params![did_str], |r| r.get::<_, String>(0))?;
                for row in rows {
                    followed_dids.push(row?);
                }
            }

            Ok(ViewerProfileSnapshot {
                viewer_did: did_str.to_owned(),
                has_interest_vector,
                interest_vector_updated_at_ms,
                positive_interactions,
                negative_interactions,
                positive_tags,
                negative_tags,
                positive_authors,
                negative_authors,
                followed_dids,
                total_interactions,
            })
        })
    }
}

/// Aggregated per-item interaction evidence exported by [`FeedGenStore::get_viewer_profile_snapshot`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ViewerInteractionSummary {
    pub item_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_did: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_snippet: Option<String>,
    pub net_delta: f64,
    pub seen_count: u64,
    pub negative_count: i64,
    pub last_event_ms: i64,
}

/// Exportable summary of a viewer's ATProto/FeedGen interests and negative feedback.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ViewerProfileSnapshot {
    pub viewer_did: String,
    pub has_interest_vector: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interest_vector_updated_at_ms: Option<i64>,
    #[serde(default)]
    pub positive_interactions: Vec<ViewerInteractionSummary>,
    #[serde(default)]
    pub negative_interactions: Vec<ViewerInteractionSummary>,
    #[serde(default)]
    pub positive_tags: Vec<(String, f64)>,
    #[serde(default)]
    pub negative_tags: Vec<(String, f64)>,
    #[serde(default)]
    pub positive_authors: Vec<(String, f64)>,
    #[serde(default)]
    pub negative_authors: Vec<(String, f64)>,
    #[serde(default)]
    pub followed_dids: Vec<String>,
    pub total_interactions: u64,
}

fn decode_custom_feed_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<FeedGenResult<CustomFeedSpec>> {
    let uri_s: String = row.get(0)?;
    let pub_s: String = row.get(1)?;
    let rkey: String = row.get(2)?;
    let display_name: String = row.get(3)?;
    let description: Option<String> = row.get(4)?;
    let tags_json: String = row.get(5)?;
    let authors_json: String = row.get(6)?;
    let keywords_json: String = row.get(7)?;
    let bot_filter_s: String = row.get(8)?;
    let ranking_mode_s: String = row.get(9)?;
    let accepts_i: i64 = row.get(10)?;
    let created_at_ms: i64 = row.get(11)?;

    let parsed = (|| -> FeedGenResult<CustomFeedSpec> {
        Ok(CustomFeedSpec {
            uri: AtUri::parse(&uri_s)?,
            publisher_did: Did::parse(&pub_s)?,
            rkey,
            display_name,
            description,
            tags: serde_json::from_str(&tags_json)?,
            authors: serde_json::from_str(&authors_json)?,
            keywords: serde_json::from_str(&keywords_json)?,
            bot_filter: BotFilterMode::from_str_lossy(&bot_filter_s),
            ranking_mode: FeedRankingMode::from_str_lossy(&ranking_mode_s),
            accepts_interactions: accepts_i != 0,
            created_at_ms,
        })
    })();
    Ok(parsed)
}
