//! Fabushi Live E2E — Harness Status, Tool Catalog & Billing Summary Flow.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn fabushi_harness_and_billing_live_flow() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (_uid, tok) = driver.register_user("harness_user", "pass1234").await?;

    let (st_status, status_body) = driver
        .json_req(
            Method::GET,
            "/api/v1/fabushi/harness/status",
            Some(&tok),
            None,
        )
        .await?;
    assert_eq!(st_status, 200, "harness status failed: {status_body}");

    let (st_plans, plans_body) = driver
        .json_req(Method::GET, "/api/v1/billing/plans", Some(&tok), None)
        .await?;
    assert_eq!(st_plans, 200, "billing plans failed: {plans_body}");
    Ok(())
}
