//! Fabushi Community E2E — ATProto Health Endpoint Live Smoke.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn community_atproto_health_smoke() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (st, body) = driver
        .json_req(Method::GET, "/xrpc/_health", None, None)
        .await?;
    assert_eq!(st, 200, "xrpc health failed: {body}");
    Ok(())
}
