//! Pure-Rust Bluesky Custom Algorithmic Feed Generator (`BSKY-F14`).
//!
//! Serves `/.well-known/did.json` (`#bsky_fg`), `app.bsky.feed.describeFeedGenerator`,
//! `app.bsky.feed.getFeedSkeleton` (with ES256K/ES256 service auth JWT & HS256 PDS JWT support),
//! and `app.bsky.feed.sendInteractions` across built-in (`discover`, `popular-with-friends`,
//! `bot-showcase`, `topic-<slug>`) and dynamically registered user/AI-bot custom feeds.

pub mod algos;
pub mod auth;
pub mod config;
pub mod error;
pub mod http;
pub mod math;
pub mod service;
pub mod store;

pub use algos::{
    BotFilterMode, BuiltInFeedKind, CustomFeedSpec, FeedRankingMode, infer_custom_feed_spec,
    parse_scored_cursor, parse_time_cid_cursor,
};
pub use auth::{FeedGenAuthRegistry, FeedGenKeyResolver, SessionValidator};
pub use config::FeedGenConfig;
pub use error::{FeedGenError, FeedGenResult};
pub use math::{
    CAP_WINDOW, EMBEDDING_DIMS, MmrCandidate, MmrConfig, blend_interest_vector,
    cosine_similarity_64, decode_embedding_bytes, discover_engagement_gravity, embed_text_64,
    encode_embedding_bytes, exponential_recency, fnv1a_64, interaction_affinity_delta,
    is_cjk_char, rerank_with_mmr, splitmix64_unit, wilson_lower_bound,
};
pub use service::{CreationApprovalVerifier, FeedGenService};
pub use store::{
    FeedGenStore, IndexedPost, ViewerInteractionSummary, ViewerItemFeedback, ViewerProfileSnapshot,
};
