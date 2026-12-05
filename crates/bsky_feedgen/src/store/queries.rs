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
