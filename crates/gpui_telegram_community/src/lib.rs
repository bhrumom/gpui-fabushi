//! GPUI-Telegram Fused Reddit + X (Twitter) Community Core Engine.
//!
//! Pure-Rust default build provides identity, models, nested comment trees, 5-stage recommender,
//! real-time trending, AutoMod moderation, deterministic bot runtime, and rich deterministic seeding.
//! Optional features:
//! - `sqlite`: SQLite STRICT WAL V42 schema & `CommunityStore`
//! - `search`: Tantivy BM25 `CommunitySearchIndexer`
//! - `storage`: enables both `sqlite` and `search`

pub mod atproto_compat;
pub mod bot_runtime;
pub mod identity;
pub mod model;
pub mod moderation;
pub mod recommender;
pub mod seed;
pub mod thread;

#[cfg(feature = "sqlite")]
pub mod store;

#[cfg(feature = "search")]
pub mod search;

// Canonical crate-root re-exports matching PROJECT.md § Interface Contracts #2
pub use atproto_compat::{
    MAX_ATPROTO_HANDLE_LABEL_BYTES, MAX_ATPROTO_RKEY_BYTES, canonical_bot_thread_key,
    derive_atproto_handle_label, extract_atproto_mention_handles, extract_atproto_mention_spans,
    format_atproto_handle, normalize_atproto_rkey_from_id,
};
pub use bot_runtime::{
    BotGuardRejection, BotLoopGuard, BotWakeSelector, DEFAULT_BOT_COOLDOWN_MS,
    DEFAULT_BOT_DUPLICATE_THRESHOLD, DEFAULT_BOT_MAX_LOOP_HOPS, DeterministicBotResponder,
};
pub use identity::{
    ActorGraph, KarmaKind, apply_karma_delta, bot_actor_id, can_user_act_as, compute_trust_score,
    human_actor_id, human_actor_id_from_uid, new_bot_actor, new_human_actor, normalize_handle,
    user_id_from_i64, validate_act_as,
};
pub use model::{
    ExtractedEntities, ParsedSearchQuery, apply_poll_vote, extract_entities,
    normalize_community_slug, parse_search_operators, validate_create_comment_request,
    validate_create_post_request,
};
pub use moderation::{
    AutoModDecision, AutoModEngine, ModPermissionValidator, trigram_jaccard_similarity,
};
pub use recommender::{
    AFFINITY_HALF_LIFE_DAYS, CandidateSource, CommunityRecommender, DiversityConfig,
    EMBEDDING_DIMS, PostCandidate, RecentSignalSnapshot, ScoredCandidate, TrendingEngine,
    ViewerContext, ViewerInterestSnapshot, WeightedAffinityEntry, blend_interest_vector,
    cosine_similarity_64, decay_affinity_score, default_prefs_for_preset, embed_text_64, fnv1a_64,
    reddit_controversial, reddit_hot, reddit_rising, rerank_with_mmr, score_for_you,
    signal_affinity_delta, splitmix64_unit, time_window_cutoff_ms, wilson_lower_bound,
};
pub use seed::{SeedDataset, SeedMembership, SeedPollVote, build_starter_dataset};
pub use thread::{
    CommentTreeBuilder, CommentTreeOptions, ThreadAssembler, comment_depth_from_path,
    make_comment_path,
};

#[cfg(feature = "sqlite")]
pub use store::{
    CommunityStore, MIGRATION_V42_COMMUNITY_SQL, TelegramBotSyncInput, TelegramHumanSyncInput,
};

#[cfg(feature = "search")]
pub use search::{CommunityIndexDoc, CommunitySearchIndexer, ParsedCommunityQuery};

/// Generates a 32-character lowercase hexadecimal RFC 4122 v4-formatted unique identifier
/// using OS-seeded `RandomState` entropy, nanosecond clock, PID, and an atomic counter mixed via SHA-256.
pub(crate) fn new_simple_id() -> String {
    use sha2::{Digest, Sha256};
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(1);
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let r1 = RandomState::new().build_hasher().finish();
    let r2 = RandomState::new().build_hasher().finish();

    let mut hasher = Sha256::new();
    hasher.update(seq.to_le_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    hasher.update(r1.to_le_bytes());
    hasher.update(r2.to_le_bytes());
    let digest = hasher.finalize();

    let mut raw = [0u8; 16];
    raw.copy_from_slice(&digest[..16]);
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;

    let mut out = String::with_capacity(32);
    for b in raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
