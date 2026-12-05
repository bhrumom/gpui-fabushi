//! Fabushi Browser E2E — Policy & URL Guard Happy Paths.

use bot_browser::validate_navigation_url;

#[test]
fn browser_policy_allows_public_https_and_blocks_file_scheme() {
    assert!(validate_navigation_url("https://example.com/docs").is_ok());
    assert!(validate_navigation_url("file:///etc/passwd").is_err());
}
