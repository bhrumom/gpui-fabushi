//! Cross-Surface Recommendation & User Profile Bridge for Fabushi Server.
//!
//! Unifies signals across:
//! - Per-user `fabushi_harness::FabushiFeedService` + `FabushiMemoryService`
//! - `gpui_telegram_community` (`community_actor_affinities`, `community_user_signals`, mutes)
//! - `bsky_feedgen` (`viewer_interactions`, `viewer_interest_vectors`, Jetstream likes/reposts)
//! - `atproto_pds` actor preferences (`InterestsPref`, `MutedWordsPref`, `HiddenPostsPref`)
//!
//! Also provides server-side autonomous value gating (`evaluate_server_autonomous_moment_gate`),
//! personalized MMR-diversified ranking (`rank_server_moments_for_viewer`), and real-time
//! signal forwarding from `/api/v1/community/signals` and `/api/v1/fabushi/moments/*`.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use atproto_core::lexicon::app_bsky::actor::Preferences;
use atproto_core::lexicon::app_bsky::feed::{Interaction, SendInteractionsInput};
use atproto_core::syntax::{AtUri, Did};
use chrono::Utc;
use fabushi_harness::feed::{
    AutonomousPostCandidate, AutonomousValueBreakdown, AutonomousValueDecision, MomentRankMode,
    UserContentSignal, UserContentSignalKind, UserInterestProfile, assess_internal_plumbing,
    evaluate_autonomous_value_gate, normalize_topic_key, rank_moments_for_user,
};
use fabushi_harness::{
    FabushiFeedService, FeedAuthorKind, FeedPost, FeedPostOrigin,
};
use gpui_telegram_community::human_actor_id_from_uid;
use gpui_telegram_community::store::ops as community_ops;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::community_contracts::{EngagementSignalKind, RecordSignalRequest};
use gpui_telegram_proto::fabushi_moments_contracts::{
    FabushiMomentAuthorKindDto, FabushiMomentCandidateHintsDto, FabushiMomentOriginDto,
    FabushiMomentPostDto, FabushiMomentProfileSummaryDto, FabushiMomentRankModeDto,
    FabushiMomentsListResponse,
};
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};

use crate::db::ServerDatabase;
use crate::db::moments_store::OFFICIAL_DEFAULT_BOT_USER_ID;
use crate::harness_service::FabushiUserWorkspace;
use crate::server::AppState;

const FOURTEEN_DAYS_MS: i64 = 14 * 24 * 60 * 60 * 1_000;

/// Tracks the last synced cross-surface fingerprint per `(workspace_data_dir, user_id)` so
/// repeated reads (`GET /api/v1/fabushi/moments`) never double-count identical signals.
fn sync_fingerprint_cache() -> &'static Mutex<HashMap<(String, u64), u64>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, u64), u64>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fnv1a_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn compute_signals_fingerprint(signals: &[UserContentSignal]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    h = fnv1a_extend(h, &(signals.len() as u64).to_le_bytes());
    for sig in signals {
        // Hash semantic identity + quantized weight (NOT wall-clock `occurred_at_ms` or
        // microsecond exponential-decay float jitter) so repeated syncs stay idempotent.
        if let Ok(kind_raw) = serde_json::to_vec(&sig.kind) {
            h = fnv1a_extend(h, &kind_raw);
        }
        h = fnv1a_extend(h, b"|");
        if let Some(ref pid) = sig.post_id {
            h = fnv1a_extend(h, pid.as_bytes());
        }
        h = fnv1a_extend(h, b"|");
        if let Some(ref aid) = sig.author_id {
            h = fnv1a_extend(h, aid.as_bytes());
        }
        h = fnv1a_extend(h, b"|");
        h = fnv1a_extend(h, sig.text.as_bytes());
        h = fnv1a_extend(h, b"|");
        for topic in &sig.topics {
            h = fnv1a_extend(h, topic.as_bytes());
            h = fnv1a_extend(h, b",");
        }
        let q_weight: i32 = sig
            .weight_override
            .map(|w| (w * 20.0).round() as i32)
            .unwrap_or(-1);
        h = fnv1a_extend(h, &q_weight.to_le_bytes());
        h = fnv1a_extend(h, &[u8::from(sig.is_autonomous_post)]);
    }
    h
}

/// Clears the cached cross-surface fingerprint for `user_id` so the next sync re-checks immediately.
pub fn invalidate_cross_surface_sync_cache(user_id: UserId) {
    let mut guard = sync_fingerprint_cache().lock();
    guard.retain(|(_, uid), _| *uid != user_id.0);
}

/// Resolves the per-user isolated [`FabushiUserWorkspace`] for `user_id` (best-effort).
pub fn resolve_user_workspace(
    state: &AppState,
    user_id: UserId,
) -> Option<Arc<FabushiUserWorkspace>> {
    if user_id.0 == 0 {
        return None;
    }
    let base_url = state.config.normalized_public_base_url();
    state
        .harness
        .try_workspace_for_user(user_id, base_url, None)
        .ok()
}

/// Resolves the per-user isolated [`FabushiFeedService`] for `user_id` (best-effort).
pub fn resolve_user_feed_service(
    state: &AppState,
    user_id: UserId,
) -> Option<Arc<FabushiFeedService>> {
    resolve_user_workspace(state, user_id).map(|ws| Arc::clone(&ws.feed))
}

/// Pulls fresh cross-surface user preference signals from Community, ATProto FeedGen, ATProto PDS
/// preferences, and Harness Memory, and idempotently ingests any changed batch into the user's
/// per-user [`FabushiFeedService`], returning the updated [`UserInterestProfile`].
pub fn sync_cross_surface_profile_signals(
    state: &AppState,
    user_id: UserId,
) -> Option<UserInterestProfile> {
    let ws = resolve_user_workspace(state, user_id)?;
    let now_ms = Utc::now().timestamp_millis();
    let mut collected: Vec<UserContentSignal> = Vec::new();

    // 1. Community SQLite affinity & signal snapshot (`u:<uid>`)
    if let Ok(community_actor_id) = human_actor_id_from_uid(user_id)
        && let Ok(snap) = state.db.pool().with_reader(|conn| {
            community_ops::export_viewer_interest_snapshot_conn(
                conn,
                &community_actor_id,
                now_ms,
                24,
            )
        })
    {
        for tag in snap.positive_tags.iter().take(12) {
            let weight = (tag.decayed_score as f32 / 8.0).clamp(0.15, 1.0);
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::CommunityAffinity,
                post_id: None,
                author_id: None,
                archetype: None,
                text: tag.key.clone(),
                topics: vec![tag.key.clone()],
                weight_override: Some(weight),
                is_autonomous_post: false,
                occurred_at_ms: tag.last_interacted_ms.max(1),
            });
        }
        for tag in snap.negative_tags.iter().take(12) {
            let weight = (tag.decayed_score.abs() as f32 / 8.0).clamp(0.20, 1.0);
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::NotInterested,
                post_id: None,
                author_id: None,
                archetype: None,
                text: tag.key.clone(),
                topics: vec![tag.key.clone()],
                weight_override: Some(weight),
                is_autonomous_post: false,
                occurred_at_ms: tag.last_interacted_ms.max(1),
            });
        }
        for comm in snap.positive_communities.iter().take(8) {
            let weight = (comm.decayed_score as f32 / 10.0).clamp(0.15, 0.85);
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::CommunityAffinity,
                post_id: None,
                author_id: None,
                archetype: None,
                text: comm.key.clone(),
                topics: vec![comm.key.clone()],
                weight_override: Some(weight),
                is_autonomous_post: false,
                occurred_at_ms: comm.last_interacted_ms.max(1),
            });
        }
        for author in snap.positive_authors.iter().take(8) {
            let weight = (author.decayed_score as f32 / 10.0).clamp(0.15, 0.85);
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::CommunityAffinity,
                post_id: None,
                author_id: Some(author.key.clone()),
                archetype: None,
                text: String::new(),
                topics: Vec::new(),
                weight_override: Some(weight),
                is_autonomous_post: false,
                occurred_at_ms: author.last_interacted_ms.max(1),
            });
        }
        for author in snap.negative_authors.iter().take(8) {
            let weight = (author.decayed_score.abs() as f32 / 10.0).clamp(0.20, 0.90);
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::NotInterested,
                post_id: None,
                author_id: Some(author.key.clone()),
                archetype: None,
                text: String::new(),
                topics: Vec::new(),
                weight_override: Some(weight),
                is_autonomous_post: false,
                occurred_at_ms: author.last_interacted_ms.max(1),
            });
        }
        for kw in snap.muted_keywords.iter().take(16) {
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::MuteTopic,
                post_id: None,
                author_id: None,
                archetype: None,
                text: kw.clone(),
                topics: vec![kw.clone()],
                weight_override: None,
                is_autonomous_post: false,
                occurred_at_ms: now_ms,
            });
        }
        for author_id in snap.muted_or_blocked_authors.iter().take(16) {
            collected.push(UserContentSignal {
                kind: UserContentSignalKind::MuteAuthor,
                post_id: None,
                author_id: Some(author_id.clone()),
                archetype: None,
                text: String::new(),
                topics: Vec::new(),
                weight_override: None,
                is_autonomous_post: false,
                occurred_at_ms: now_ms,
            });
        }
    }

    // 2. ATProto FeedGen + PDS Preferences (when user has an ATProto DID link)
    let viewer_did_opt = state
        .db
        .get_atproto_actor_link_by_user_id(user_id.0 as i64)
        .ok()
        .flatten()
        .and_then(|row| Did::parse(&row.did).ok());

    if let Some(ref viewer_did) = viewer_did_opt {
        if let Ok(fg_snap) = state
            .atproto
            .feedgen
            .get_viewer_profile_snapshot_with_limit(viewer_did, now_ms, 24)
        {
            for (tag, weight) in fg_snap.positive_tags.iter().take(12) {
                collected.push(UserContentSignal {
                    kind: UserContentSignalKind::CommunityAffinity,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: tag.clone(),
                    topics: vec![tag.clone()],
                    weight_override: Some((*weight as f32 / 6.0).clamp(0.15, 1.0)),
                    is_autonomous_post: false,
                    occurred_at_ms: fg_snap.interest_vector_updated_at_ms.unwrap_or(now_ms),
                });
            }
            for (tag, weight) in fg_snap.negative_tags.iter().take(12) {
                collected.push(UserContentSignal {
                    kind: UserContentSignalKind::NotInterested,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: tag.clone(),
                    topics: vec![tag.clone()],
                    weight_override: Some((weight.abs() as f32 / 6.0).clamp(0.20, 1.0)),
                    is_autonomous_post: false,
                    occurred_at_ms: fg_snap.interest_vector_updated_at_ms.unwrap_or(now_ms),
                });
            }
            for item in fg_snap.positive_interactions.iter().take(8) {
                if let Some(ref snippet) = item.text_snippet {
                    collected.push(UserContentSignal {
                        kind: UserContentSignalKind::Like,
                        post_id: Some(item.item_uri.clone()),
                        author_id: item.author_did.clone(),
                        archetype: None,
                        text: snippet.clone(),
                        topics: item.tags.clone(),
                        weight_override: Some((item.net_delta as f32 / 5.0).clamp(0.15, 0.85)),
                        is_autonomous_post: false,
                        occurred_at_ms: item.last_event_ms.max(1),
                    });
                }
            }
            for item in fg_snap.negative_interactions.iter().take(8) {
                if let Some(ref snippet) = item.text_snippet {
                    collected.push(UserContentSignal {
                        kind: UserContentSignalKind::NotInterested,
                        post_id: Some(item.item_uri.clone()),
                        author_id: item.author_did.clone(),
                        archetype: None,
                        text: snippet.clone(),
                        topics: item.tags.clone(),
                        weight_override: Some((item.net_delta.abs() as f32 / 5.0).clamp(0.25, 1.0)),
                        is_autonomous_post: false,
                        occurred_at_ms: item.last_event_ms.max(1),
                    });
                }
            }
        }

        if let Ok(prefs) = state.atproto.pds.store().get_preferences(viewer_did) {
            for pref in prefs {
                match pref {
                    Preferences::InterestsPref(p) => {
                        for tag in p.tags.iter().take(16) {
                            let clean = tag.trim().trim_start_matches('#').to_lowercase();
                            if !clean.is_empty() {
                                collected.push(UserContentSignal {
                                    kind: UserContentSignalKind::CommunityAffinity,
                                    post_id: None,
                                    author_id: None,
                                    archetype: None,
                                    text: clean.clone(),
                                    topics: vec![clean],
                                    weight_override: Some(0.55),
                                    is_autonomous_post: false,
                                    occurred_at_ms: now_ms,
                                });
                            }
                        }
                    }
                    Preferences::MutedWordsPref(p) => {
                        for item in p.items.iter().take(24) {
                            let word = item.value.trim().to_lowercase();
                            if !word.is_empty() {
                                collected.push(UserContentSignal {
                                    kind: UserContentSignalKind::MuteTopic,
                                    post_id: None,
                                    author_id: None,
                                    archetype: None,
                                    text: word.clone(),
                                    topics: vec![word],
                                    weight_override: None,
                                    is_autonomous_post: false,
                                    occurred_at_ms: now_ms,
                                });
                            }
                        }
                    }
                    Preferences::HiddenPostsPref(p) => {
                        for uri in p.items.iter().take(16) {
                            collected.push(UserContentSignal {
                                kind: UserContentSignalKind::Hide,
                                post_id: Some(uri.as_str().to_string()),
                                author_id: None,
                                archetype: None,
                                text: String::new(),
                                topics: Vec::new(),
                                weight_override: Some(0.45),
                                is_autonomous_post: false,
                                occurred_at_ms: now_ms,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. Per-user Harness Memory L1/L2 facts
    if let Ok(mem_signals) = ws.memory.export_profile_signals(24, now_ms) {
        collected.extend(mem_signals);
    }

    if !collected.is_empty() {
        let cache_key = (ws.data_dir.to_string_lossy().to_string(), user_id.0);
        let fp = compute_signals_fingerprint(&collected);
        let needs_ingest = {
            let mut guard = sync_fingerprint_cache().lock();
            if guard.len() > 512 {
                guard.clear();
            }
            if guard.get(&cache_key).copied() == Some(fp) {
                false
            } else {
                guard.insert(cache_key, fp);
                true
            }
        };
        if needs_ingest {
            if let Ok(updated) = ws.feed.ingest_profile_signals(&collected) {
                return Some(updated);
            }
        }
    }

    ws.feed.get_user_interest_profile().ok()
}

/// Evaluates the Layer-1 Autonomous Value Gate on the server for a `BotAutonomous` post candidate.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_server_autonomous_moment_gate(
    state_opt: Option<&AppState>,
    db: &ServerDatabase,
    owner_user_id: i64,
    author_id: &str,
    author_bot_id: Option<i64>,
    title: &str,
    body: &str,
    tags: &[String],
) -> AutonomousValueDecision {
    evaluate_server_autonomous_moment_gate_with_feed(
        state_opt,
        None,
        db,
        owner_user_id,
        author_id,
        author_bot_id,
        title,
        body,
        tags,
    )
}

/// Evaluates the Layer-1 Autonomous Value Gate using either the full server [`AppState`] (syncing
/// cross-surface signals) or a direct per-user [`FabushiFeedService`] handle so warm-profile
/// autonomous insights evaluated in server callbacks never drift against a cold-start profile.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_server_autonomous_moment_gate_with_feed(
    state_opt: Option<&AppState>,
    owner_feed_opt: Option<&FabushiFeedService>,
    db: &ServerDatabase,
    owner_user_id: i64,
    author_id: &str,
    author_bot_id: Option<i64>,
    title: &str,
    body: &str,
    tags: &[String],
) -> AutonomousValueDecision {
    let now_ms = Utc::now().timestamp_millis();
    let candidate = AutonomousPostCandidate {
        author_id: author_id.to_string(),
        bot_id: author_bot_id,
        title: title.to_string(),
        body: body.to_string(),
        tags: tags.to_vec(),
        archetype_hint: None,
        llm_value_score: None,
        llm_info_gain: None,
        llm_user_relevance: None,
    };

    let profile = match (
        state_opt,
        owner_feed_opt,
        u64::try_from(owner_user_id).ok().filter(|&u| u > 0),
    ) {
        (Some(state), _, Some(uid)) => sync_cross_surface_profile_signals(state, UserId(uid))
            .unwrap_or_else(|| UserInterestProfile::new(now_ms)),
        (None, Some(feed), _) => feed
            .get_user_interest_profile()
            .unwrap_or_else(|_| UserInterestProfile::new(now_ms)),
        _ => UserInterestProfile::new(now_ms),
    };

    let recent_posts = db
        .list_recent_owner_autonomous_moments(
            owner_user_id,
            now_ms.saturating_sub(FOURTEEN_DAYS_MS),
            80,
        )
        .unwrap_or_default();

    evaluate_autonomous_value_gate(&candidate, &profile, &recent_posts, now_ms)
}

/// Evaluates the server autonomous Moment gate while resolving the Desktop→Server double-gate
/// mismatch (Root Cause #3):
/// - When `owner_verified` is true AND either `candidate_hints.local_gate_verified` is true or
///   `butler_archetype` is present, honors the owner bot's verified local/butler signal without
///   failing against a cold-start server profile, while STILL strictly enforcing
///   `assess_internal_plumbing` and explicit user muted topics / muted authors.
/// - Otherwise delegates to the full Layer-1 `evaluate_autonomous_value_gate` enriched with any
///   optional `candidate_hints` metadata.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_server_autonomous_moment_gate_with_hints(
    state_opt: Option<&AppState>,
    owner_feed_opt: Option<&FabushiFeedService>,
    db: &ServerDatabase,
    owner_user_id: i64,
    author_id: &str,
    author_bot_id: Option<i64>,
    title: &str,
    body: &str,
    tags: &[String],
    butler_archetype: Option<&str>,
    candidate_hints: Option<&FabushiMomentCandidateHintsDto>,
    owner_verified: bool,
) -> AutonomousValueDecision {
    let now_ms = Utc::now().timestamp_millis();
    let archetype_clean = butler_archetype.map(str::trim).filter(|s| !s.is_empty());

    let mut merged_tags: Vec<String> = tags.to_vec();
    if let Some(hints) = candidate_hints {
        for tag in &hints.topic_tags {
            let clean = tag.trim();
            if !clean.is_empty()
                && !merged_tags.iter().any(|t| t.eq_ignore_ascii_case(clean))
            {
                merged_tags.push(clean.to_string());
            }
        }
    }

    let profile = match (
        state_opt,
        owner_feed_opt,
        u64::try_from(owner_user_id).ok().filter(|&u| u > 0),
    ) {
        (Some(state), _, Some(uid)) => sync_cross_surface_profile_signals(state, UserId(uid))
            .unwrap_or_else(|| UserInterestProfile::new(now_ms)),
        (None, Some(feed), _) => feed
            .get_user_interest_profile()
            .unwrap_or_else(|_| UserInterestProfile::new(now_ms)),
        _ => UserInterestProfile::new(now_ms),
    };

    let plumbing = assess_internal_plumbing(title, body, &merged_tags, archetype_clean);
    let trusted_local_or_butler = owner_verified
        && (candidate_hints.is_some_and(|h| h.local_gate_verified) || archetype_clean.is_some());

    if trusted_local_or_butler {
        let inferred_archetype = archetype_clean
            .map(str::to_string)
            .unwrap_or_else(|| plumbing.inferred_archetype.clone());
        let breakdown = AutonomousValueBreakdown {
            plumbing_penalty: plumbing.score,
            utility_score: candidate_hints
                .and_then(|h| h.user_relevance_score)
                .unwrap_or(0.85)
                .clamp(0.0, 1.0),
            inferred_archetype: inferred_archetype.clone(),
            plumbing_signals: plumbing.matched_signals.clone(),
            ..Default::default()
        };
        if plumbing.is_plumbing {
            return AutonomousValueDecision {
                accepted: false,
                expected_value: 0.0,
                threshold: 0.65,
                reject_reason: Some(format!(
                    "internal_operational_plumbing: {}",
                    plumbing.matched_signals.join(",")
                )),
                breakdown,
                matched_interests: Vec::new(),
                recommendation_reason: "Rejected internal operational plumbing".to_string(),
            };
        }
        if profile
            .muted_authors
            .iter()
            .any(|a| a.eq_ignore_ascii_case(author_id))
        {
            return AutonomousValueDecision {
                accepted: false,
                expected_value: 0.0,
                threshold: 0.50,
                reject_reason: Some(format!("muted_author:{author_id}")),
                breakdown,
                matched_interests: Vec::new(),
                recommendation_reason: "Author muted by user".to_string(),
            };
        }
        for tag in &merged_tags {
            if let Some(norm) = normalize_topic_key(tag) {
                if profile.muted_topics.iter().any(|m| m == &norm) {
                    return AutonomousValueDecision {
                        accepted: false,
                        expected_value: 0.0,
                        threshold: 0.50,
                        reject_reason: Some(format!("muted_topic:{norm}")),
                        breakdown,
                        matched_interests: Vec::new(),
                        recommendation_reason: format!("Topic '{norm}' muted by user"),
                    };
                }
            }
        }
        let expected_value = candidate_hints
            .and_then(|h| h.user_relevance_score)
            .unwrap_or(0.85)
            .clamp(0.55, 1.0);
        return AutonomousValueDecision {
            accepted: true,
            expected_value,
            threshold: 0.50,
            reject_reason: None,
            breakdown,
            matched_interests: merged_tags.into_iter().take(4).collect(),
            recommendation_reason: match archetype_clean {
                Some(arch) => format!("butler:{arch}"),
                None => "local_gate_verified".to_string(),
            },
        };
    }

    let candidate = AutonomousPostCandidate {
        author_id: author_id.to_string(),
        bot_id: author_bot_id,
        title: title.to_string(),
        body: body.to_string(),
        tags: merged_tags,
        archetype_hint: archetype_clean
            .map(str::to_string)
            .or_else(|| candidate_hints.and_then(|h| h.origin_kind.clone())),
        llm_value_score: candidate_hints.and_then(|h| h.anti_noise_score),
        llm_info_gain: None,
        llm_user_relevance: candidate_hints.and_then(|h| h.user_relevance_score),
    };

    let recent_posts = db
        .list_recent_owner_autonomous_moments(
            owner_user_id,
            now_ms.saturating_sub(FOURTEEN_DAYS_MS),
            80,
        )
        .unwrap_or_default();

    evaluate_autonomous_value_gate(&candidate, &profile, &recent_posts, now_ms)
}

/// Converts a server [`FabushiMomentPostDto`] into a Layer-1 [`FeedPost`] for personalized MMR ranking.
pub fn moment_dto_to_feed_post(dto: &FabushiMomentPostDto) -> FeedPost {
    let author_kind = match dto.author_kind {
        FabushiMomentAuthorKindDto::Human => FeedAuthorKind::Human,
        FabushiMomentAuthorKindDto::Bot => FeedAuthorKind::Bot,
        FabushiMomentAuthorKindDto::SystemEditorial => FeedAuthorKind::SystemEditorial,
    };
    let moment_origin = match dto.source_origin {
        FabushiMomentOriginDto::Manual => FeedPostOrigin::Manual,
        FabushiMomentOriginDto::BotAutonomous => FeedPostOrigin::BotAutonomous,
        FabushiMomentOriginDto::BotUserRequested => FeedPostOrigin::BotUserRequested,
        FabushiMomentOriginDto::EditorialCurated => FeedPostOrigin::EditorialCurated,
    };
    FeedPost {
        id: dto.id.clone(),
        title: dto.title.clone(),
        body: dto.body.clone(),
        icon: dto.icon.clone(),
        category: dto.category.clone(),
        why_shown: dto.why_shown.clone(),
        action_prompt: dto.action_prompt.clone(),
        is_read: dto.is_read,
        is_liked: dto.is_liked,
        is_bookmarked: dto.is_bookmarked,
        is_reposted: dto.is_reposted,
        like_count: dto.likes.len() as u32,
        reply_count: dto.comments.len() as u32,
        repost_count: u32::from(dto.is_reposted),
        manual_rank: dto.manual_rank,
        author_id: dto.author_id.clone(),
        author_kind,
        author_name: dto.author_name.clone(),
        author_bot_id: dto.author_bot_id,
        tags: dto.tags.clone(),
        moment_origin,
        dedup_key: dto.coalesce_key.clone(),
        dismissed: dto.dismissed,
        created_at_ms: dto.created_at_ms,
        updated_at_ms: dto.updated_at_ms,
        ..Default::default()
    }
}

/// Reorders `resp.posts` using the Layer-1 multi-objective + MMR Moments ranker when
/// `mode == FabushiMomentRankModeDto::Recommended`, populating `recommendation_score` and
/// `recommendation_reason` on every returned post.
pub fn rank_server_moments_for_viewer(
    state: &AppState,
    viewer_user_id: UserId,
    resp: &mut FabushiMomentsListResponse,
    mode: FabushiMomentRankModeDto,
    limit: usize,
) {
    let now_ms = Utc::now().timestamp_millis();
    let profile = sync_cross_surface_profile_signals(state, viewer_user_id)
        .unwrap_or_else(|| UserInterestProfile::new(now_ms));
    let harness_mode = match mode {
        FabushiMomentRankModeDto::Recommended => MomentRankMode::Recommended,
        FabushiMomentRankModeDto::Latest => MomentRankMode::Latest,
    };

    let mut by_id: HashMap<String, FabushiMomentPostDto> = resp
        .posts
        .drain(..)
        .map(|p| (p.id.clone(), p))
        .collect();
    let feed_posts: Vec<FeedPost> = by_id.values().map(moment_dto_to_feed_post).collect();
    let ranked = rank_moments_for_user(&feed_posts, &profile, harness_mode, now_ms);

    let mut ordered = Vec::with_capacity(ranked.len().min(limit));
    for item in ranked.into_iter().take(limit.max(1)) {
        if let Some(mut dto) = by_id.remove(&item.post.id) {
            dto.recommendation_score = Some(item.score);
            if !item.reason.label_zh.trim().is_empty() {
                dto.recommendation_reason = Some(item.reason.label_zh);
            }
            ordered.push(dto);
        }
    }
    resp.total = resp.total.min(ordered.len()).max(ordered.len());
    resp.posts = ordered;
}

/// Builds a transparent [`FabushiMomentProfileSummaryDto`] for `GET /api/v1/fabushi/moments/recommendation-profile`.
pub fn build_recommendation_profile_summary(
    state: &AppState,
    user_id: UserId,
) -> FabushiMomentProfileSummaryDto {
    let _ = sync_cross_surface_profile_signals(state, user_id);
    let Some(feed) = resolve_user_feed_service(state, user_id) else {
        return FabushiMomentProfileSummaryDto::default();
    };
    let brief = feed.get_recommendation_brief().unwrap_or_default();
    let audit = feed.list_autonomous_publish_audit(30).unwrap_or_default();
    let recent_reject_count = audit.iter().filter(|row| !row.accepted).count() as u32;

    let mut top_interests: Vec<String> = Vec::new();
    for (topic, _weight) in brief
        .short_term_focuses
        .into_iter()
        .chain(brief.long_term_interests.into_iter())
    {
        if !top_interests.iter().any(|t| t.eq_ignore_ascii_case(&topic)) {
            top_interests.push(topic);
        }
        if top_interests.len() >= 12 {
            break;
        }
    }

    let autonomous_enabled = state
        .harness
        .bot_policies()
        .get(OFFICIAL_DEFAULT_BOT_USER_ID as u64)
        .allow_autonomous_moments;

    FabushiMomentProfileSummaryDto {
        top_interests,
        avoid_topics: brief.avoid_topics.into_iter().map(|(t, _)| t).collect(),
        muted_topics: brief.muted_topics,
        autonomous_enabled,
        profile_warmth: brief.profile_warmth,
        recent_reject_count,
    }
}

/// Mirrors a server Moment engagement (`Like`, `Unlike`, `Comment`, `DeleteAutonomous`,
/// `UserAuthoredPost`, `NotInterested`, `Hide`, `ShowMore`, `Click`, `Dwell`, `Impression`,
/// `MuteTopic`, `MuteAuthor`) into the viewer's per-user [`FabushiFeedService`].
#[allow(clippy::too_many_arguments)]
pub fn record_moment_signal_to_harness(
    state: &AppState,
    viewer_user_id: UserId,
    post: Option<&FabushiMomentPostDto>,
    kind: UserContentSignalKind,
    topic_override: Option<&str>,
    author_override: Option<&str>,
    extra_text: Option<&str>,
) {
    let Some(feed) = resolve_user_feed_service(state, viewer_user_id) else {
        return;
    };
    let now_ms = Utc::now().timestamp_millis();

    let (post_id, author_id, is_auto, mut text, mut topics, archetype) = match post {
        Some(p) => {
            let plumbing = assess_internal_plumbing(&p.title, &p.body, &p.tags, None);
            (
                Some(p.id.clone()),
                author_override
                    .map(str::to_string)
                    .or_else(|| p.author_id.clone()),
                p.source_origin == FabushiMomentOriginDto::BotAutonomous,
                format!("{} {}", p.title, p.body),
                p.tags.clone(),
                Some(plumbing.inferred_archetype),
            )
        }
        None => (
            None,
            author_override.map(str::to_string),
            false,
            String::new(),
            Vec::new(),
            None,
        ),
    };

    if let Some(topic) = topic_override.map(str::trim).filter(|s| !s.is_empty()) {
        if !topics.iter().any(|t| t.eq_ignore_ascii_case(topic)) {
            topics.insert(0, topic.to_string());
        }
        if text.is_empty() {
            text = topic.to_string();
        }
    }
    if let Some(extra) = extra_text.map(str::trim).filter(|s| !s.is_empty()) {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(extra);
    }

    let sig = UserContentSignal {
        kind,
        post_id,
        author_id,
        archetype,
        text,
        topics,
        weight_override: None,
        is_autonomous_post: is_auto,
        occurred_at_ms: now_ms,
    };
    let _ = feed.ingest_profile_signals(&[sig]);
}

/// Forwards `/api/v1/community/signals` events to BOTH `state.atproto.feedgen`
/// (`send_interactions_direct`) AND the viewer's per-user `FabushiFeedService` (`UserInterestProfile`).
pub fn forward_community_signal_to_feedgen_and_harness(
    state: &AppState,
    user_id: UserId,
    actor_id: &str,
    req: &RecordSignalRequest,
) {
    invalidate_cross_surface_sync_cache(user_id);

    // 1. Forward to ATProto FeedGen when viewer DID & post AT-URI exist
    let bsky_event = match req.kind {
        EngagementSignalKind::ShowMore => Some("app.bsky.feed.defs#requestMore"),
        EngagementSignalKind::NotInterested
        | EngagementSignalKind::HidePost
        | EngagementSignalKind::Downvote
        | EngagementSignalKind::Report => Some("app.bsky.feed.defs#requestLess"),
        EngagementSignalKind::Impression => Some("app.bsky.feed.defs#interactionSeen"),
        EngagementSignalKind::Click | EngagementSignalKind::Dwell => {
            Some("app.bsky.feed.defs#interactionClickthroughItem")
        }
        EngagementSignalKind::Like | EngagementSignalKind::Upvote => {
            Some("app.bsky.feed.defs#interactionLike")
        }
        EngagementSignalKind::Repost => Some("app.bsky.feed.defs#interactionRepost"),
        EngagementSignalKind::Quote => Some("app.bsky.feed.defs#interactionQuote"),
        EngagementSignalKind::Reply => Some("app.bsky.feed.defs#interactionReply"),
        EngagementSignalKind::Bookmark | EngagementSignalKind::Share => {
            Some("app.bsky.feed.defs#interactionLike")
        }
    };

    if let Some(event_name) = bsky_event {
        let viewer_did_opt = state
            .db
            .get_atproto_actor_link_by_actor_id(actor_id)
            .ok()
            .flatten()
            .or_else(|| {
                state
                    .db
                    .get_atproto_actor_link_by_user_id(user_id.0 as i64)
                    .ok()
                    .flatten()
            })
            .and_then(|row| Did::parse(&row.did).ok());
        let post_uri_opt = state
            .db
            .get_atproto_record_link_by_entity("post", &req.post_id)
            .ok()
            .flatten()
            .and_then(|row| AtUri::parse(&row.at_uri).ok());

        if let (Some(viewer_did), Some(post_uri)) = (viewer_did_opt, post_uri_opt) {
            let input = SendInteractionsInput {
                interactions: vec![Interaction {
                    item: Some(post_uri),
                    event: Some(event_name.to_string()),
                    feed_context: Some("community_signal_bridge".to_string()),
                    req_id: None,
                }],
            };
            if let Err(err) = state
                .atproto
                .feedgen
                .send_interactions_direct(&viewer_did, &input)
            {
                tracing::debug!(
                    post_id = %req.post_id,
                    error = %err,
                    "Best-effort FeedGen interaction forward skipped"
                );
            }
        }
    }

    // 2. Forward to viewer's per-user FabushiFeedService UserInterestProfile
    let Some(feed) = resolve_user_feed_service(state, user_id) else {
        return;
    };
    let post_meta: Option<(Option<String>, String, String, String, Option<String>)> = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT p.title, p.body_markdown, p.hashtags_json, p.author_actor_id, c.slug
                 FROM community_posts p
                 LEFT JOIN communities c ON c.community_id = p.community_id
                 WHERE p.post_id = ?1",
                params![req.post_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| gpui_telegram_core::TelegramError::Database(e.to_string()))
        })
        .ok()
        .flatten();

    let (text, mut topics, author_id) = match post_meta {
        Some((title_opt, body_md, hashtags_json, author, comm_slug)) => {
            let mut tags = serde_json::from_str::<Vec<String>>(&hashtags_json).unwrap_or_default();
            if let Some(slug) = comm_slug.filter(|s| !s.trim().is_empty()) {
                tags.push(slug);
            }
            let combined = match title_opt {
                Some(t) if !t.trim().is_empty() => format!("{t} {body_md}"),
                _ => body_md,
            };
            (combined, tags, Some(author))
        }
        None => (
            req.reason.clone().unwrap_or_default(),
            req.community_slug.clone().into_iter().collect(),
            req.target_actor_id.clone(),
        ),
    };
    if let Some(ref slug) = req.community_slug {
        if !slug.trim().is_empty() && !topics.iter().any(|t| t.eq_ignore_ascii_case(slug)) {
            topics.push(slug.trim().to_string());
        }
    }

    let signal_kind = match req.kind {
        EngagementSignalKind::ShowMore => UserContentSignalKind::ShowMore,
        EngagementSignalKind::NotInterested | EngagementSignalKind::Downvote => {
            UserContentSignalKind::NotInterested
        }
        EngagementSignalKind::HidePost | EngagementSignalKind::Report => {
            UserContentSignalKind::Hide
        }
        EngagementSignalKind::Impression => UserContentSignalKind::Impression,
        EngagementSignalKind::Click => UserContentSignalKind::Click,
        EngagementSignalKind::Dwell => UserContentSignalKind::Dwell {
            dwell_ms: req.dwell_ms.unwrap_or(0),
        },
        EngagementSignalKind::Like | EngagementSignalKind::Upvote => UserContentSignalKind::Like,
        EngagementSignalKind::Bookmark => UserContentSignalKind::Bookmark,
        EngagementSignalKind::Repost | EngagementSignalKind::Quote => UserContentSignalKind::Repost,
        EngagementSignalKind::Reply => UserContentSignalKind::Comment,
        EngagementSignalKind::Share => UserContentSignalKind::Share,
    };

    let sig = UserContentSignal {
        kind: signal_kind,
        post_id: Some(req.post_id.clone()),
        author_id,
        archetype: None,
        text,
        topics,
        weight_override: None,
        is_autonomous_post: false,
        occurred_at_ms: Utc::now().timestamp_millis(),
    };
    let _ = feed.ingest_profile_signals(&[sig]);
}
