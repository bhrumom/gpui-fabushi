//! Fabushi Browser E2E — SSRF Loopback, Metadata & Non-Canonical IP Boundaries.

use bot_browser::validate_navigation_url;

#[test]
fn browser_policy_blocks_ssrf_and_metadata_targets() {
    for blocked in [
        "http://127.0.0.1:8080/",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/",
        "http://0x7f000001/",
    ] {
        assert!(
            validate_navigation_url(blocked).is_err(),
            "expected SSRF target to be blocked: {blocked}"
        );
    }
}
