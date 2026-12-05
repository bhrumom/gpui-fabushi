//! Fabushi Live E2E — Core Auth, Chat Lifecycle & Messaging Happy Paths.

use e2e_suite::common::boot_and_seed_two_users;
use reqwest::Method;
use serde_json::json;

#[tokio::test]
async fn fabushi_core_chat_and_messaging_roundtrip() -> anyhow::Result<()> {
    let (_server, driver, (alice_id, alice_tok), (_bob_id, bob_tok), chat_id) =
        boot_and_seed_two_users().await?;
    assert!(alice_id > 0);

    let (st, sent) = driver
        .json_req(
            Method::POST,
            &format!("/api/v1/chats/{chat_id}/messages"),
            Some(&alice_tok),
            Some(json!({ "text": "Hello Fabushi E2E!" })),
        )
        .await?;
    assert!(st == 200 || st == 201, "send message failed ({st}): {sent}");

    let (st2, list) = driver
        .json_req(
            Method::GET,
            &format!("/api/v1/chats/{chat_id}/messages?limit=20"),
            Some(&bob_tok),
            None,
        )
        .await?;
    assert_eq!(st2, 200, "list messages failed: {list}");
    assert!(list.to_string().contains("Hello Fabushi E2E!"));
    Ok(())
}
