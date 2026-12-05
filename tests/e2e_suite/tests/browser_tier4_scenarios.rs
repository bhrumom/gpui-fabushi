//! Fabushi Browser E2E — Server Browser Tool Discovery Scenario.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn fabushi_harness_tools_catalog_available() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (_uid, tok) = driver.register_user("browser_e2e", "pass1234").await?;

    let (st, body) = driver
        .json_req(
            Method::GET,
            "/api/v1/fabushi/harness/tools",
            Some(&tok),
            None,
        )
        .await?;
    assert_eq!(st, 200, "tools list failed: {body}");
    Ok(())
}
