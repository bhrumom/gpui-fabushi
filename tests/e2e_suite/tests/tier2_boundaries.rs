//! Fabushi Live E2E — Auth & Tenant Isolation Boundaries.

use e2e_suite::common::{boot_and_seed_two_users, boot_test_server, E2eSystemDriver};
use reqwest::Method;
use serde_json::json;

#[tokio::test]
async fn fabushi_unauthenticated_and_outsider_chat_isolation() -> anyhow::Result<()> {
    let (server, driver, _alice, _bob, chat_id) = boot_and_seed_two_users().await?;

    let (st_unauth, _) = driver
        .json_req(Method::GET, "/api/v1/chats", None, None)
        .await?;
    assert_eq!(st_unauth, 401);

    let outsider = driver.register_user("outsider_e2e", "pass1234").await?;
    let (st_forbid, _) = driver
        .json_req(
            Method::GET,
            &format!("/api/v1/chats/{chat_id}/messages?limit=10"),
            Some(&outsider.1),
            None,
        )
        .await?;
    assert!(
        st_forbid == 403 || st_forbid == 404,
        "outsider must be blocked from private group chat, got {st_forbid}"
    );
    drop(server);

    let srv2 = boot_test_server().await?;
    let d2 = E2eSystemDriver::new(srv2.base_url());
    let (st_health, body) = d2.json_req(Method::GET, "/health", None, None).await?;
    assert_eq!(st_health, 200);
    assert!(body.is_object());
    let _ = json!({ "checked": true });
    Ok(())
}
