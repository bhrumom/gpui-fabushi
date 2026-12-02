//! `bsky_appview` — Pure-Rust Bluesky AppView service (`BSKY-F11`, `BSKY-F12`, `BSKY-F13`).
//!
//! Provides:
//! - Embedded SQLite WAL 21-collection indexer (`INDEXED_COLLECTIONS`) with zero-underflow counters
//! - Embedded Tantivy 0.22 BM25 full-text search index with CJK bigrams & injection hardening
//! - Embedded `image 0.25` thumbnail proxy (`/img/{preset}/{did}/{cid}`)
//! - Complete `app.bsky.*` & `app.fabushi.bot.*` XRPC hydration engine
//! - All 5 Bluesky safety gates (Threadgate, Postgate, Blocks/ModLists, Mutes, RFC-9651 Labelers)

pub mod auth;
pub mod config;
pub mod error;
pub mod http;
pub mod hydration;
pub mod labelers;
pub mod media_proxy;
pub mod safety;
pub mod search;
pub mod service;
pub mod store;
pub mod trending;
pub mod types;

pub use auth::{AppViewAuthRegistry, BearerAuthHook, SessionValidator, VerifyingKeyResolver};
pub use config::AppViewConfig;
pub use error::{AppViewError, AppViewResult};
pub use labelers::{
    AcceptedLabeler, MAX_ACCEPTED_LABELERS, NO_SELF_LABELS, extract_sanitized_self_label_vals,
    format_content_labelers_header, is_no_self_label, is_redacting_label_val,
    parse_accept_labelers_header, sanitize_self_labels,
};
pub use media_proxy::{
    BlobProvider, HttpPdsBlobProvider, ImagePreset, MemoryBlobProvider, PdsBlobProvider,
    build_image_url, fit_dimensions_downscale_only, parse_image_route_params, process_image_preset,
};
pub use safety::{
    BlockStatus, LabelContext, MuteStatus, can_reply_under_threadgate,
    is_embedding_disabled_by_postgate, is_quote_detached_by_postgate,
    is_reply_hidden_by_threadgate, resolve_block_status, resolve_mute_status,
};
pub use search::{
    AppViewSearchIndex, ParsedSearchOperators, PostSearchFilter, PostSearchSort, SearchActorDoc,
    SearchFeedGenDoc, SearchPostDoc, SearchStarterPackDoc, augment_cjk_bigrams,
    parse_inline_search_operators, sanitize_free_text_terms,
};
pub use service::AppViewService;
pub use service::feed_ops::SearchPostsParams;
pub use store::{AppViewStore, INDEXED_COLLECTIONS};
pub use trending::{
    BIN_COUNT, BIN_SPAN_MS, ComputedTrend, TrendingEngine, TrendingPostSample, WINDOW_24H_MS,
};
pub use types::*;
