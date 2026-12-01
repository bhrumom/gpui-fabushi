//! Production-grade Rust AT Protocol Relay (Sync 1.1) and Jetstream JSON/zstd WebSocket service (`BSKY-F09`).

pub mod config;
pub mod error;
pub mod http;
pub mod jetstream;
pub mod metrics;
pub mod rate_limit;
pub mod resolver;
pub mod security;
pub mod sequencer;
pub mod service;
pub mod slurper;
pub mod store;
pub mod verify;

pub use config::{
    DEFAULT_JETSTREAM_MAX_BUFFER_SIZE, DEFAULT_OUTBOX_MAX_BUFFER_SIZE, DEFAULT_PLC_URL,
    DEFAULT_RELAY_PORT, HostRateLimits, RelayConfig,
};
pub use error::{RelayError, RelayResult};
pub use jetstream::{
    JetstreamQueryParams, JetstreamSubscriberFilter, MAX_OPTIONS_UPDATE_BYTES,
    compress_jetstream_payload, decompress_jetstream_payload, parse_jetstream_query,
};
pub use metrics::{ConsumerGuard, ConsumerKind, ConsumerView, RelayMetrics};
pub use rate_limit::{RateLimitWindow, SlidingWindowLimiter};
pub use resolver::DidResolver;
pub use security::{
    extract_url_host_authority, is_domain_banned, is_public_unicast_ip, validate_outbound_url,
    validate_outbound_url_with_dns, validate_pds_host, verify_admin_basic_auth,
};
pub use sequencer::{
    BACKFILL_PAGE_SIZE, OutboxFrame, RelayFirehoseOutbox, RelaySequencer, SequencedRelayEvent,
};
pub use service::{AdminHostView, RelayService};
pub use slurper::Slurper;
pub use store::{DomainBanRecord, HostRecord, JetstreamEventRow, RelayStore, RepoRecord};
pub use verify::{
    MAX_FUTURE_REV_SKEW_US, MAX_SINGLE_RECORD_BYTES, VerifiedCommit, VerifiedCommitOp,
    VerifiedSyncHead, verify_repo_commit, verify_sync_event,
};
