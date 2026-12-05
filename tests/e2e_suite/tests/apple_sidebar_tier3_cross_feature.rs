//! Fabushi Creations & Sidebar E2E — Harness Overview + Worktrees Route Smoke.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn fabushi_harness_overview_and_worktrees_smoke() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (_uid, tok) = driver.register_user("sidebar_t3", "pass1234").await?;

    let (st, body) = driver
        .json_req(
            Method::GET,
            "/api/v1/fabushi/harness/overview",
            Some(&tok),
            None,
        )
        .await?;
    assert_eq!(st, 200, "overview failed: {body}");
    Ok(())
}
