//! Fabushi Live E2E — Forged Payment Webhook & Invalid Auth Fail-Closed Resilience.

use e2e_suite::common::{E2eSystemDriver, boot_test_server};
use reqwest::Method;
use serde_json::json;

#[tokio::test]
async fn fabushi_rejects_forged_webhooks_and_bad_tokens() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let driver = E2eSystemDriver::new(server.base_url());

    let (st_bad_tok, _) = driver
        .json_req(
            Method::GET,
            "/api/v1/chats",
            Some("forged.invalid.token"),
            None,
        )
        .await?;
    assert_eq!(st_bad_tok, 401);

    let (st_stripe, _) = driver
        .json_req(
            Method::POST,
            "/api/v1/billing/webhooks/stripe",
            None,
            Some(json!({ "id": "evt_forged", "type": "checkout.session.completed" })),
        )
        .await?;
    assert!(
        matches!(st_stripe, 400 | 401 | 403 | 503),
        "forged stripe webhook must fail closed, got {st_stripe}"
    );
    Ok(())
}
