//! Unified CI integration test binary for `atproto_pds` (1 link instead of 4).

#[path = "auth_sessions_admin.rs"]
mod auth_sessions_admin;
#[path = "proxy_raw_wellknown_bots.rs"]
mod proxy_raw_wellknown_bots;
#[path = "repo_blobs_identity.rs"]
mod repo_blobs_identity;
#[path = "sync_firehose_ws.rs"]
mod sync_firehose_ws;
