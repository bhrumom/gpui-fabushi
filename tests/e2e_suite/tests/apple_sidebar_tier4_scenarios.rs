//! Fabushi Creations & Sidebar E2E — Canonical API Status Scenario.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn fabushi_api_status_scenario() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (st, body) = driver
        .json_req(Method::GET, "/api/v1/status", None, None)
        .await?;
    assert_eq!(st, 200, "api status failed: {body}");
    assert!(body.is_object());
    Ok(())
}
