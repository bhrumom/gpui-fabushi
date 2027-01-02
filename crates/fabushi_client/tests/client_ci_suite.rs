//! Unified CI integration test binary for `fabushi_client` (1 link instead of 3).

#[path = "auth_client_tests.rs"]
mod auth_client_tests;
#[path = "community_client_tests.rs"]
mod community_client_tests;
#[path = "bluesky_atproto_client_e2e.rs"]
mod bluesky_atproto_client_e2e;
