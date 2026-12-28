//! Unified CI integration test binary for `atproto_relay` (1 link instead of 4).

#[path = "admin_ratelimit_ssrf.rs"]
mod admin_ratelimit_ssrf;
#[path = "jetstream_ws.rs"]
mod jetstream_ws;
#[path = "pds_slurper_and_xrpc.rs"]
mod pds_slurper_and_xrpc;
#[path = "verify_commit_edge_cases.rs"]
mod verify_commit_edge_cases;
