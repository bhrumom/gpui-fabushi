//! Unified CI integration test binary for `fabushi_server` (1 link instead of 8).

#[path = "db_pts_messaging_tests.rs"]
mod db_pts_messaging_tests;
#[path = "server_routes_auth_tests.rs"]
mod server_routes_auth_tests;
#[path = "hermes_gateway_and_bot_bugfix_tests.rs"]
mod hermes_gateway_and_bot_bugfix_tests;
#[path = "mcp_oauth_official_mcp_remote_assist_tests.rs"]
mod mcp_oauth_official_mcp_remote_assist_tests;
#[path = "community_rest_auth_media_tests.rs"]
mod community_rest_auth_media_tests;
#[path = "community_bot_api_hermes_ws_tests.rs"]
mod community_bot_api_hermes_ws_tests;
#[path = "marketplace_connectors_real_e2e.rs"]
mod marketplace_connectors_real_e2e;
#[path = "atproto_bluesky_server_fusion_tests.rs"]
mod atproto_bluesky_server_fusion_tests;
