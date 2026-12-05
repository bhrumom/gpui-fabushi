//! Fabushi Creations & Sidebar E2E — Computers & Admin Boundary Hardening.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn fabushi_computers_endpoint_enforces_auth() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (st, _) = driver
        .json_req(Method::GET, "/api/v1/computers", None, None)
        .await?;
    assert_eq!(st, 401);
    Ok(())
}
