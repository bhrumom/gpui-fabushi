//! Built-in and dynamic custom feed ranking algorithms (`discover`, `popular-with-friends`,
//! `bot-showcase`, `topic-<slug>`, and user/AI-bot custom feeds).

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use atproto_core::lexicon::app_bsky::feed::{
    GeneratorRecord, GetFeedSkeletonOutput, SkeletonFeedPost, SkeletonReason,
};
use atproto_core::syntax::{AtUri, Did};

use crate::error::{FeedGenError, FeedGenResult};
use crate::math::{
    EMBEDDING_DIMS, MmrCandidate, MmrConfig, cosine_similarity_64, discover_engagement_gravity,
    exponential_recency, fnv1a_64, rerank_with_mmr, splitmix64_unit, wilson_lower_bound,
};
use crate::store::{FeedGenStore, IndexedPost, ViewerItemFeedback};

/// Built-in Bluesky & AI-Bot feed generator keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuiltInFeedKind {
    Discover,
    PopularWithFriends,
    BotShowcase,
    Topic(String),
}

impl BuiltInFeedKind {
    /// Parses a feed `rkey` into a built-in feed kind if recognized.
    pub fn from_rkey(rkey: &str) -> Option<Self> {
        match rkey {
            "discover" => Some(Self::Discover),
            "popular-with-friends" => Some(Self::PopularWithFriends),
            "bot-showcase" => Some(Self::BotShowcase),
            other => other
                .strip_prefix("topic-")
                .filter(|slug| !slug.is_empty())
                .map(|slug| Self::Topic(slug.to_ascii_lowercase())),
        }
    }
}

/// Ranking strategy applied by a custom feed specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedRankingMode {
    Discover,
    ReverseChronological,
    EngagementGravity,
    PopularWithFriends,
    BotShowcase,
}

impl FeedRankingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::ReverseChronological => "reverse_chronological",
            Self::EngagementGravity => "engagement_gravity",
            Self::PopularWithFriends => "popular_with_friends",
            Self::BotShowcase => "bot_showcase",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "discover" => Self::Discover,
            "reverse_chronological" => Self::ReverseChronological,
            "popular_with_friends" => Self::PopularWithFriends,
            "bot_showcase" => Self::BotShowcase,
            _ => Self::EngagementGravity,
        }
    }
}

/// Author filter applied to human vs. AI-bot accounts in custom feeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotFilterMode {
    All,
    BotsOnly,
    HumansOnly,
}

impl BotFilterMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::BotsOnly => "bots_only",
            Self::HumansOnly => "humans_only",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "bots_only" => Self::BotsOnly,
            "humans_only" => Self::HumansOnly,
            _ => Self::All,
        }
    }
}

/// Declarative specification for a dynamically registered human or AI-bot custom feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomFeedSpec {
    pub uri: AtUri,
    pub publisher_did: Did,
    pub rkey: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub authors: Vec<Did>,
    #[serde(default)]
    pub keywords: Vec<String>,
    pub bot_filter: BotFilterMode,
    pub ranking_mode: FeedRankingMode,
    pub accepts_interactions: bool,
    pub created_at_ms: i64,
}

/// Infers a runnable [`CustomFeedSpec`] from an `app.bsky.feed.generator` record's `rkey`,
/// `displayName`, and `description`.
pub fn infer_custom_feed_spec(
    uri: AtUri,
    publisher_did: Did,
    rkey: &str,
    rec: &GeneratorRecord,
    created_at_ms: i64,
) -> CustomFeedSpec {
    let lower_rkey = rkey.to_ascii_lowercase();
    let mut tags = Vec::new();
    let mut keywords = Vec::new();
    let mut bot_filter = BotFilterMode::All;
    let mut ranking_mode = FeedRankingMode::EngagementGravity;

    if let Some(slug) = lower_rkey.strip_prefix("topic-").filter(|s| !s.is_empty()) {
        tags.push(slug.to_owned());
        keywords.push(slug.to_owned());
        ranking_mode = FeedRankingMode::ReverseChronological;
    } else if let Some(slug) = lower_rkey.strip_prefix("algo-").filter(|s| !s.is_empty()) {
        tags.push(slug.to_owned());
        keywords.push(slug.to_owned());
        ranking_mode = FeedRankingMode::EngagementGravity;
    } else if let Some(slug) = lower_rkey.strip_prefix("bot-").filter(|s| !s.is_empty()) {
        bot_filter = BotFilterMode::BotsOnly;
        ranking_mode = FeedRankingMode::BotShowcase;
        if !matches!(slug, "showcase" | "all" | "feed" | "bots") {
            tags.push(slug.to_owned());
            keywords.push(slug.to_owned());
        }
    } else if let Some(slug) = lower_rkey
        .strip_prefix("curated-")
        .or_else(|| lower_rkey.strip_prefix("feed-"))
        .filter(|s| !s.is_empty())
    {
        tags.push(slug.to_owned());
        keywords.push(slug.to_owned());
        ranking_mode = FeedRankingMode::EngagementGravity;
    }

    // Extract any explicit `#tag` tokens from displayName and description.
    for text in [Some(rec.display_name.as_str()), rec.description.as_deref()]
        .into_iter()
        .flatten()
    {
        for raw_tok in text.split_whitespace() {
            if let Some(tag) = raw_tok.strip_prefix('#') {
                let clean = tag
                    .trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                    .to_ascii_lowercase();
                if !clean.is_empty() && !tags.iter().any(|t| t == &clean) {
                    tags.push(clean.clone());
                    if !keywords.iter().any(|k| k == &clean) {
                        keywords.push(clean);
                    }
                }
            }
        }
    }

    CustomFeedSpec {
        uri,
        publisher_did,
        rkey: rkey.to_owned(),
        display_name: rec.display_name.clone(),
        description: rec.description.clone(),
        tags,
        authors: Vec::new(),
        keywords,
        bot_filter,
        ranking_mode,
        accepts_interactions: rec.accepts_interactions.unwrap_or(true),
        created_at_ms,
    }
}

/// Parses a `<indexed_at_ms>::<cid>` cursor strictly, rejecting malformed values with `400`.
pub fn parse_time_cid_cursor(cursor: &str) -> FeedGenResult<(i64, String)> {
    let Some((ts_str, cid)) = cursor.split_once("::") else {
        return Err(FeedGenError::InvalidRequest(format!(
            "malformed feed cursor '{cursor}'"
        )));
    };
    if cid.is_empty() || cid.contains("::") {
        return Err(FeedGenError::InvalidRequest(format!(
            "malformed feed cursor CID in '{cursor}'"
        )));
    }
    let ts = ts_str.parse::<i64>().map_err(|_| {
        FeedGenError::InvalidRequest(format!("malformed feed cursor timestamp in '{cursor}'"))
    })?;
    Ok((ts, cid.to_owned()))
}

/// Parses a scored feed cursor `s::<offset>::<seed_hex>` strictly, rejecting corrupt values with `400`.
pub fn parse_scored_cursor(cursor: &str) -> FeedGenResult<(usize, u64)> {
    let mut parts = cursor.split("::");
    let (Some("s"), Some(off_s), Some(seed_s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(FeedGenError::InvalidRequest(format!(
            "malformed scored feed cursor '{cursor}'"
        )));
    };
    let offset = off_s.parse::<usize>().map_err(|_| {
        FeedGenError::InvalidRequest(format!("invalid cursor offset in '{cursor}'"))
    })?;
    let seed = u64::from_str_radix(seed_s, 16).map_err(|_| {
        FeedGenError::InvalidRequest(format!("invalid cursor seed in '{cursor}'"))
    })?;
    Ok((offset, seed))
}

fn format_scored_cursor(offset: usize, seed: u64) -> String {
    format!("s::{offset}::{seed:016x}")
}

/// Evaluates the built-in `discover` algorithm (Wilson + engagement gravity + 64-dim cosine affinity
/// + `sendInteractions` feedback/fatigue + prefix-consistent MMR diversity reranking).
pub fn run_discover(
    store: &FeedGenStore,
    viewer: Option<&Did>,
    limit: usize,
    cursor: Option<&str>,
) -> FeedGenResult<GetFeedSkeletonOutput> {
    let now_ms = Utc::now().timestamp_millis();
    let default_seed = viewer_seed_for(viewer, "discover");
    let (offset, seed) = match cursor {
        Some(raw) if !raw.is_empty() => parse_scored_cursor(raw)?,
        _ => (0, default_seed),
    };

    let posts = store.load_recent_posts(600)?;
    let bots = store.load_bot_actor_dids()?;
    let (viewer_vec, feedback_map, followed) = load_viewer_context(store, viewer)?;
    let candidates = build_discover_candidates(
        posts,
        &bots,
        &followed,
        &viewer_vec,
        &feedback_map,
        now_ms,
        seed,
    );

    let total_candidates = candidates.len();
    let needed = (offset + limit + 1).min(total_candidates);
    let ranked = rerank_with_mmr(candidates, needed, seed, &MmrConfig::default());

    let has_more = ranked.len() > offset + limit;
    let page_slice = if offset < ranked.len() {
        let end = (offset + limit).min(ranked.len());
        &ranked[offset..end]
    } else {
        &[]
    };

    let mut feed = Vec::with_capacity(page_slice.len());
    for item in page_slice {
        feed.push(SkeletonFeedPost {
            post: AtUri::parse(&item.uri)?,
            reason: None,
            feed_context: item.feed_context.clone(),
        });
    }
    let next_cursor = if has_more && !feed.is_empty() {
        Some(format_scored_cursor(offset + feed.len(), seed))
    } else {
        None
    };

    Ok(GetFeedSkeletonOutput {
        cursor: next_cursor,
        feed,
        req_id: Some(format!("discover-{seed:016x}")),
    })
}

/// Evaluates `popular-with-friends` (requires authenticated viewer DID; aggregates 1-hop follows).
pub fn run_popular_with_friends(
    store: &FeedGenStore,
    viewer: Option<&Did>,
    limit: usize,
    cursor: Option<&str>,
) -> FeedGenResult<GetFeedSkeletonOutput> {
    let viewer_did = viewer.ok_or_else(|| {
        FeedGenError::AuthRequired(
            "popular-with-friends requires an authenticated viewer Bearer token".to_owned(),
        )
    })?;

    let now_ms = Utc::now().timestamp_millis();
    let default_seed = viewer_seed_for(Some(viewer_did), "popular-with-friends");
    let (offset, seed) = match cursor {
        Some(raw) if !raw.is_empty() => parse_scored_cursor(raw)?,
        _ => (0, default_seed),
    };

    let followed = store.get_followed_dids(viewer_did)?;
    let cutoff_24h = now_ms - 86_400_000;
    let mut engagements = store.load_friend_engaged_posts(&followed, cutoff_24h)?;

    engagements.sort_by(|a, b| {
        let score_a = friend_engagement_score(a.friend_actors.len(), a.latest_activity_ms, now_ms);
        let score_b = friend_engagement_score(b.friend_actors.len(), b.latest_activity_ms, now_ms);
        score_b
            .total_cmp(&score_a)
            .then_with(|| b.latest_activity_ms.cmp(&a.latest_activity_ms))
            .then_with(|| a.post.uri.cmp(&b.post.uri))
    });

    let has_more = engagements.len() > offset + limit;
    let page = if offset < engagements.len() {
        let end = (offset + limit).min(engagements.len());
        &engagements[offset..end]
    } else {
        &[]
    };

    let mut feed = Vec::with_capacity(page.len());
    for item in page {
        let reason = match &item.repost_uri {
            Some(rep) => AtUri::parse(rep)
                .ok()
                .map(|repost| SkeletonReason::Repost { repost }),
            None => None,
        };
        feed.push(SkeletonFeedPost {
            post: AtUri::parse(&item.post.uri)?,
            reason,
            feed_context: Some(format!("friends:{}", item.friend_actors.len())),
        });
    }

    let next_cursor = if has_more && !feed.is_empty() {
        Some(format_scored_cursor(offset + feed.len(), seed))
    } else {
        None
    };

    Ok(GetFeedSkeletonOutput {
        cursor: next_cursor,
        feed,
        req_id: Some(format!("pwf-{seed:016x}")),
    })
}

/// Evaluates `bot-showcase` (posts authored by `"bot"`-labeled or `app.fabushi.bot.declaration`
/// accounts, or posts featuring/referencing AI-bot creations).
pub fn run_bot_showcase(
    store: &FeedGenStore,
    viewer: Option<&Did>,
    limit: usize,
    cursor: Option<&str>,
) -> FeedGenResult<GetFeedSkeletonOutput> {
    let now_ms = Utc::now().timestamp_millis();
    let default_seed = viewer_seed_for(viewer, "bot-showcase");
    let (offset, seed) = match cursor {
        Some(raw) if !raw.is_empty() => parse_scored_cursor(raw)?,
        _ => (0, default_seed),
    };

    let posts = store.load_recent_posts(600)?;
    let bots = store.load_bot_actor_dids()?;
    let (creation_uris, creation_bots) = store.load_creation_authors_and_uris()?;

    let filtered: Vec<IndexedPost> = posts
        .into_iter()
        .filter(|p| {
            bots.contains(&p.author_did)
                || creation_bots.contains(&p.author_did)
                || p.is_creation_ref
                || p.quote_uri
                    .as_deref()
                    .is_some_and(|q| creation_uris.contains(q))
        })
        .collect();

    let (viewer_vec, feedback_map, followed) = load_viewer_context(store, viewer)?;
    let candidates = build_discover_candidates(
        filtered,
        &bots,
        &followed,
        &viewer_vec,
        &feedback_map,
        now_ms,
        seed,
    );

    let needed = (offset + limit + 1).min(candidates.len());
    let mmr_cfg = MmrConfig {
        target_bot_ratio: 1.0,
        ..Default::default()
    };
    let ranked = rerank_with_mmr(candidates, needed, seed, &mmr_cfg);

    let has_more = ranked.len() > offset + limit;
    let page = if offset < ranked.len() {
        let end = (offset + limit).min(ranked.len());
        &ranked[offset..end]
    } else {
        &[]
    };

    let mut feed = Vec::with_capacity(page.len());
    for item in page {
        feed.push(SkeletonFeedPost {
            post: AtUri::parse(&item.uri)?,
            reason: None,
            feed_context: Some("bot-showcase".to_owned()),
        });
    }
    let next_cursor = if has_more && !feed.is_empty() {
        Some(format_scored_cursor(offset + feed.len(), seed))
    } else {
        None
    };

    Ok(GetFeedSkeletonOutput {
        cursor: next_cursor,
        feed,
        req_id: Some(format!("bot-showcase-{seed:016x}")),
    })
}

/// Evaluates a built-in `topic-<slug>` feed using deterministic `<indexedAt_ms>::<cid>` pagination.
pub fn run_topic_feed(
    store: &FeedGenStore,
    slug: &str,
    limit: usize,
    cursor: Option<&str>,
) -> FeedGenResult<GetFeedSkeletonOutput> {
    let cursor_pair = match cursor {
        Some(raw) if !raw.is_empty() => Some(parse_time_cid_cursor(raw)?),
        _ => None,
    };
    let needle = slug.trim().to_ascii_lowercase();
    let posts = store.load_recent_posts(1_000)?;
    let matching: Vec<IndexedPost> = posts
        .into_iter()
        .filter(|p| post_matches_tag_or_keyword(p, &needle))
        .collect();

    paginate_chronological(matching, limit, cursor_pair, Some(format!("topic:{needle}")))
}

/// Evaluates a dynamically registered [`CustomFeedSpec`].
pub fn run_custom_feed(
    store: &FeedGenStore,
    spec: &CustomFeedSpec,
    viewer: Option<&Did>,
    limit: usize,
    cursor: Option<&str>,
) -> FeedGenResult<GetFeedSkeletonOutput> {
    if spec.ranking_mode == FeedRankingMode::PopularWithFriends {
        return run_popular_with_friends(store, viewer, limit, cursor);
    }

    let bots = store.load_bot_actor_dids()?;
    let (creation_uris, creation_bots) = store.load_creation_authors_and_uris()?;
    let posts = store.load_recent_posts(800)?;
    let author_filter: Option<HashSet<&str>> = if spec.authors.is_empty() {
        None
    } else {
        Some(spec.authors.iter().map(Did::as_str).collect())
    };

    let filtered: Vec<IndexedPost> = posts
        .into_iter()
        .filter(|p| {
            let is_bot_post = bots.contains(&p.author_did)
                || creation_bots.contains(&p.author_did)
                || p.is_creation_ref
                || p.quote_uri
                    .as_deref()
                    .is_some_and(|q| creation_uris.contains(q));
            match spec.bot_filter {
                BotFilterMode::BotsOnly if !is_bot_post => return false,
                BotFilterMode::HumansOnly if is_bot_post => return false,
                _ => {}
            }
            if let Some(allowed) = &author_filter
                && !allowed.contains(p.author_did.as_str())
            {
                return false;
            }
            if !spec.tags.is_empty() || !spec.keywords.is_empty() {
                let tag_hit = spec
                    .tags
                    .iter()
                    .any(|t| post_matches_tag_or_keyword(p, t));
                let kw_hit = spec
                    .keywords
                    .iter()
                    .any(|k| post_matches_tag_or_keyword(p, k));
                if !tag_hit && !kw_hit {
                    return false;
                }
            }
            true
        })
        .collect();

    if spec.ranking_mode == FeedRankingMode::ReverseChronological {
        let cursor_pair = match cursor {
            Some(raw) if !raw.is_empty() => Some(parse_time_cid_cursor(raw)?),
            _ => None,
        };
        return paginate_chronological(
            filtered,
            limit,
            cursor_pair,
            Some(format!("custom:{}", spec.rkey)),
        );
    }

    let now_ms = Utc::now().timestamp_millis();
    let default_seed = viewer_seed_for(viewer, spec.uri.as_str());
    let (offset, seed) = match cursor {
        Some(raw) if !raw.is_empty() => parse_scored_cursor(raw)?,
        _ => (0, default_seed),
    };
    let (viewer_vec, feedback_map, followed) = load_viewer_context(store, viewer)?;
    let candidates = build_discover_candidates(
        filtered,
        &bots,
        &followed,
        &viewer_vec,
        &feedback_map,
        now_ms,
        seed,
    );
    let needed = (offset + limit + 1).min(candidates.len());
    let ranked = rerank_with_mmr(candidates, needed, seed, &MmrConfig::default());

    let has_more = ranked.len() > offset + limit;
    let page = if offset < ranked.len() {
        let end = (offset + limit).min(ranked.len());
        &ranked[offset..end]
    } else {
        &[]
    };
    let mut feed = Vec::with_capacity(page.len());
    for item in page {
        feed.push(SkeletonFeedPost {
            post: AtUri::parse(&item.uri)?,
            reason: None,
            feed_context: Some(format!("custom:{}", spec.rkey)),
        });
    }
    let next_cursor = if has_more && !feed.is_empty() {
        Some(format_scored_cursor(offset + feed.len(), seed))
    } else {
        None
    };

    Ok(GetFeedSkeletonOutput {
        cursor: next_cursor,
        feed,
        req_id: Some(format!("custom-{seed:016x}")),
    })
}

fn paginate_chronological(
    posts: Vec<IndexedPost>,
    limit: usize,
    cursor_pair: Option<(i64, String)>,
    feed_context: Option<String>,
) -> FeedGenResult<GetFeedSkeletonOutput> {
    let mut page = Vec::new();
    let mut has_more = false;
    for post in posts {
        if let Some((cur_ts, cur_cid)) = &cursor_pair {
            let after = post.indexed_at_ms < *cur_ts
                || (post.indexed_at_ms == *cur_ts && post.cid.as_str() < cur_cid.as_str());
            if !after {
                continue;
            }
        }
        if page.len() == limit {
            has_more = true;
            break;
        }
        page.push(post);
    }

    let next_cursor = if has_more {
        page.last()
            .map(|p| format!("{}::{}", p.indexed_at_ms, p.cid))
    } else {
        None
    };
    let mut feed = Vec::with_capacity(page.len());
    for post in page {
        feed.push(SkeletonFeedPost {
            post: AtUri::parse(&post.uri)?,
            reason: None,
            feed_context: feed_context.clone(),
        });
    }
    Ok(GetFeedSkeletonOutput {
        cursor: next_cursor,
        feed,
        req_id: None,
    })
}

fn post_matches_tag_or_keyword(post: &IndexedPost, needle: &str) -> bool {
    let n = needle.trim().trim_start_matches('#').to_ascii_lowercase();
    if n.is_empty() {
        return true;
    }
    if post
        .tags
        .iter()
        .any(|t| t.trim_start_matches('#').eq_ignore_ascii_case(&n))
    {
        return true;
    }
    let lower_text = post.text.to_lowercase();
    lower_text.contains(&format!("#{n}")) || lower_text.contains(&n)
}

fn viewer_seed_for(viewer: Option<&Did>, feed_key: &str) -> u64 {
    let key = format!(
        "{}:{feed_key}",
        viewer.map(|d| d.as_str()).unwrap_or("anon")
    );
    fnv1a_64(key.as_bytes())
}

fn load_viewer_context(
    store: &FeedGenStore,
    viewer: Option<&Did>,
) -> FeedGenResult<(
    [f32; EMBEDDING_DIMS],
    HashMap<String, ViewerItemFeedback>,
    HashSet<String>,
)> {
    match viewer {
        Some(v) => Ok((
            store.get_viewer_interest_vector(v)?,
            store.load_viewer_feedback(v)?,
            store.get_followed_dids(v)?,
        )),
        None => Ok(([0.0_f32; EMBEDDING_DIMS], HashMap::new(), HashSet::new())),
    }
}

fn build_discover_candidates(
    posts: Vec<IndexedPost>,
    bots: &HashSet<String>,
    followed: &HashSet<String>,
    viewer_vec: &[f32; EMBEDDING_DIMS],
    feedback_map: &HashMap<String, ViewerItemFeedback>,
    now_ms: i64,
    seed: u64,
) -> Vec<MmrCandidate> {
    let mut out = Vec::with_capacity(posts.len());
    for post in posts {
        let age_hours = ((now_ms.saturating_sub(post.created_at_ms)).max(0) as f64) / 3_600_000.0;
        let gravity = discover_engagement_gravity(
            post.like_count,
            post.repost_count,
            post.reply_count,
            post.quote_count,
            age_hours,
        );
        let eng_norm = ((1.0 + gravity).ln() / 7.0).clamp(0.0, 1.0);
        let fb = feedback_map
            .get(&post.uri)
            .copied()
            .unwrap_or_default();
        let positive =
            (post.like_count + 2 * post.repost_count + post.reply_count + 2 * post.quote_count)
                as i64;
        let wilson = wilson_lower_bound(positive, fb.negative_count, 1.96);
        let recency = exponential_recency(age_hours, 20.0);
        let affinity = cosine_similarity_64(viewer_vec, &post.embedding)
            .max(0.0)
            .clamp(0.0, 1.0);
        let fatigue = 1.0 / (1.0 + 0.45 * fb.seen_count as f64);
        let feedback_adj = (fb.net_delta * 0.25).clamp(-1.5, 1.5);
        let jitter = splitmix64_unit(fnv1a_64(post.uri.as_bytes()) ^ seed) * 0.005;

        let base_score =
            (0.35 * eng_norm + 0.25 * wilson + 0.25 * recency + 0.15 * affinity) * fatigue
                + feedback_adj
                + jitter;
        let topic_key = post.tags.first().cloned().unwrap_or_default();

        out.push(MmrCandidate {
            uri: post.uri,
            cid: post.cid,
            is_bot: bots.contains(&post.author_did) || post.is_creation_ref,
            is_out_of_network: !followed.contains(&post.author_did),
            author_did: post.author_did,
            topic_key,
            base_score,
            created_at_ms: post.created_at_ms,
            embedding: post.embedding,
            feed_context: Some(format!("discover:v1:{:.3}", base_score)),
        });
    }
    out
}

fn friend_engagement_score(friend_count: usize, latest_ms: i64, now_ms: i64) -> f64 {
    let age_hours = ((now_ms.saturating_sub(latest_ms)).max(0) as f64) / 3_600_000.0;
    (friend_count as f64) * 2.0 + exponential_recency(age_hours, 12.0)
}
