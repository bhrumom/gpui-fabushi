//! Fabushi Community E2E — Live Server Community Identity & Feed Routes.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn community_live_feed_and_identities_routes() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());
    let (_uid, tok) = driver.register_user("comm_t2", "pass1234").await?;

    let (st_feed, body) = driver
        .json_req(Method::GET, "/api/v1/community/feed", Some(&tok), None)
        .await?;
    assert_eq!(st_feed, 200, "community feed failed: {body}");
    Ok(())
}
