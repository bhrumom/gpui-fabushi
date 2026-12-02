//! Pure-Rust Bluesky Ozone Moderation & Signed Labeler Service (`BSKY-F15`).
//!
//! Implements canonical DRISL-CBOR signed ATProto labels (`#atproto_label`), 3-phase `subscribeLabels`
//! WebSocket streaming, `com.atproto.moderation.createReport`, 4-tier RBAC `tools.ozone.team.*` and
//! `tools.ozone.moderation.*` XRPC endpoints, and a ReDoS-safe automated AI-bot AutoMod engine
//! (`fabushi.automod.bot`).

pub mod auth;
pub mod automod;
pub mod config;
pub mod error;
pub mod http;
pub mod labels;
pub mod sequencer;
pub mod service;
pub mod store;
pub mod types;

pub use auth::{
    BearerAuthHook, OzoneAuthRegistry, OzoneCaller, SessionValidator, VerifyingKeyResolver,
    check_event_permission, require_admin, require_team_member,
};
pub use automod::{
    AUTOMOD_TOOL_NAME, AutoModAction, AutoModConfig, AutoModDecision, AutoModEngine, AutoModInput,
    DUPLICATE_SPAM_JACCARD_THRESHOLD, MAX_REGEX_SIZE_BYTES, check_safe_json_value,
    compile_bounded_regex, contains_keyword, contains_xss_pattern, extract_urls,
    has_disallowed_url_chars, trigram_jaccard_similarity,
};
pub use config::{
    DEFAULT_BACKFILL_WINDOW_SEQ, DEFAULT_OUTBOX_BUFFER_SIZE, OzoneConfig, OzoneMetadata,
};
pub use error::{OzoneError, OzoneResult};
pub use labels::{
    CUSTOM_COMMUNITY_LABELS, default_labeler_policies, resolve_active_labels, sign_label,
    uri_matches_pattern, validate_label_value, validate_report_reason_type,
};
pub use sequencer::{LabelOutbox, LabelOutboxFrame, LabelSequencer, SequencedLabelBatch};
pub use service::OzoneService;
pub use store::OzoneStore;
pub use types::{
    ModerationDetail, QueryEventsFilter, QueryStatusesFilter, RecordSnapshot, RecordViewDetail,
    RepoSnapshot, RepoView, RepoViewDetail, SearchReposOutput,
};
