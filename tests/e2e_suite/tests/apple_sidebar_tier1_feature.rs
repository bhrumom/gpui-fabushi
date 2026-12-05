//! Fabushi Creations & Sidebar E2E — Authenticated Creations Route Smoke.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;

#[tokio::test]
async fn fabushi_creations_list_requires_auth_and_succeeds() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());

    let (st_unauth, _) = driver
        .json_req(Method::GET, "/api/v1/creations", None, None)
        .await?;
    assert_eq!(st_unauth, 401);

    let (_uid, tok) = driver.register_user("creator_t1", "pass1234").await?;
    let (st_ok, body) = driver
        .json_req(Method::GET, "/api/v1/creations", Some(&tok), None)
        .await?;
    assert_eq!(st_ok, 200, "creations list failed: {body}");
    Ok(())
}
