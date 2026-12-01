//! Pure-Rust AT Protocol Personal Data Server (`BSKY-F06`, `BSKY-F07`, `BSKY-F08`).
//!
//! Provides:
//! - `BSKY-F06`: Account lifecycle, HS256 access/refresh JWT domain separation, single-use refresh
//!   rotation, scoped app passwords, ES256K/ES256 inter-service auth JWTs, invites, and admin APIs.
//! - `BSKY-F07`: Atomic SQLite-backed MST repository CRUD & `applyWrites`, Sync 1.1 CARv1 diff
//!   slices, temporary/referenced blob storage with GC, identity resolution, and actor preferences.
//! - `BSKY-F08`: Sync CARv1 exports, sandboxed `getBlob`, binary 2-item DRISL-CBOR `subscribeRepos`
//!   WebSocket stream with 3-phase `Outbox`, SSRF-guarded service proxy (`pipethrough`) with
//!   Read-After-Write overlay, well-known endpoints, `/tls-check`, and throttled crawl notifications.

pub mod config;
pub mod crawlers;
pub mod crypto_store;
pub mod error;
pub mod http;
pub mod jwt;
pub mod proxy;
pub mod repo_ops;
pub mod sequencer;
pub mod service;
pub mod store;

pub use config::{
    DEFAULT_BLOB_UPLOAD_LIMIT, DEFAULT_OUTBOX_MAX_BUFFER_SIZE, DEFAULT_PDS_PORT, PdsConfig,
};
pub use crawlers::{CRAWL_NOTIFY_INTERVAL, CrawlNotifier};
pub use error::{PdsError, PdsResult};
pub use jwt::{
    SCOPE_ACCESS, SCOPE_APP_PASS, SCOPE_APP_PASS_PRIVILEGED, SCOPE_REFRESH, ServiceAuthClaims,
    SessionTokenClaims, verify_service_auth_jwt,
};
pub use proxy::{
    LocalRepoRecord, PROTECTED_METHODS, apply_read_after_write_overlay, is_protected_method,
    is_public_unicast_ip, validate_outbound_url,
};
pub use sequencer::{FirehoseOutbox, OutboxFrame, PdsSequencer, SequencedPdsEvent};
pub use service::{
    AccountInviteCodes, AccountSummary, AuthAccount, CreateInviteCodesInput,
    CreateInviteCodesOutput, GetAccountInviteCodesOutput, PdsService, ReserveSigningKeyInput,
    ReserveSigningKeyOutput, ServerDeleteAccountInput,
};
pub use store::PdsStore;
