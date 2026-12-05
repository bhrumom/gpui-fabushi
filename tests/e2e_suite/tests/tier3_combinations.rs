//! Fabushi Live E2E — WebSocket Realtime Delivery + REST Send Combination.

use std::time::Duration;

use e2e_suite::common::{boot_and_seed_two_users, connect_ws, recv_ws_frame_matching};
use reqwest::Method;
use serde_json::json;

#[tokio::test]
async fn fabushi_rest_send_delivers_ws_frame_to_member() -> anyhow::Result<()> {
    let (server, driver, (_alice_id, alice_tok), (_bob_id, bob_tok), chat_id) =
        boot_and_seed_two_users().await?;

    let mut bob_ws = connect_ws(&server, &bob_tok).await?;
    let (st, sent) = driver
        .json_req(
            Method::POST,
            &format!("/api/v1/chats/{chat_id}/messages"),
            Some(&alice_tok),
            Some(json!({ "text": "realtime-ws-ping" })),
        )
        .await?;
    assert!(st == 200 || st == 201, "send failed ({st}): {sent}");

    let frame = recv_ws_frame_matching(&mut bob_ws, Duration::from_secs(5), |f| {
        format!("{f:?}").contains("realtime-ws-ping")
    })
    .await?;
    assert!(format!("{frame:?}").contains("realtime-ws-ping"));
    Ok(())
}
