use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    routing::post,
    Json, Router,
};
use futures::StreamExt;
use gpui_telegram_core::types::{ChatId, MsgId, UserId};
use gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USER_ID;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::server::{build_router_with_state, AppState};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tower::ServiceExt;

fn make_test_server(allow_private_ssrf: bool) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("m2_parity.db");
    let media_dir = dir.path().join("cas");
    std::fs::create_dir_all(&media_dir).unwrap();
    let cfg = ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        database_url: db_path.to_string_lossy().into_owned(),
        media_storage_path: media_dir.to_string_lossy().into_owned(),
        ssrf_allow_private_nets: allow_private_ssrf,
        ..ServerConfig::default()
    };
    let state = Arc::new(AppState::new(cfg));
    let app = build_router_with_state(Arc::clone(&state));
    (dir, state, app)
}

async fn spawn_http_server(app: Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

async fn http_json(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req_body = if let Some(v) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&v).unwrap())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(builder.body(req_body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn http_bot_call(
    app: &Router,
    method: &str,
    uri: &str,
    auth_bot_token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = auth_bot_token {
        builder = builder.header(header::AUTHORIZATION, format!("Bot {tok}"));
    }
    let req_body = if let Some(v) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&v).unwrap())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(builder.body(req_body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn register_user(app: &Router, username: &str, first_name: &str) -> (u64, String) {
    let (st, v) = http_json(
        app,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "Password123!",
            "first_name": first_name,
        })),
    )
    .await;
    assert!(st == StatusCode::CREATED || st == StatusCode::OK, "register failed: {st} {v}");
    let uid = v["user"]["user_id"]
        .as_u64()
        .or_else(|| v["user_id"].as_u64())
        .expect("user_id");
    let tok = v["token"]
        .as_str()
        .or_else(|| v["access_token"].as_str())
        .expect("token")
        .to_string();
    (uid, tok)
}

async fn create_dev_bot(app: &Router, owner_tok: &str, username: &str, name: &str) -> (i64, String) {
    let (st, v) = http_json(
        app,
        "POST",
        "/api/v1/bots",
        Some(owner_tok),
        Some(json!({
            "username": username,
            "display_name": name,
            "description": "M2 Parity Bot",
            "is_standard_bot": true,
            "is_inline": true,
        })),
    )
    .await;
    assert!(st == StatusCode::CREATED || st == StatusCode::OK, "bot create failed: {st} {v}");
    let bot_uid = v["bot"]["bot_user_id"]
        .as_i64()
        .or_else(|| v["bot_user_id"].as_i64())
        .expect("bot_user_id");
    (
        bot_uid,
        v["bot_token"].as_str().expect("bot_token").to_string(),
    )
}

#[tokio::test]
async fn test_m2_scheduled_messages_lifecycle_and_send_when_online() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_sched_alice", "Alice").await;
    let (bob_uid, _bob_tok) = register_user(&app, "m2_sched_bob", "Bob").await;

    let (st_c, chat_v) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 0, "peer_user_id": bob_uid })),
    )
    .await;
    assert_eq!(st_c, StatusCode::CREATED, "dm create: {chat_v}");
    let cid = chat_v["chat_id"].as_i64().unwrap();

    let future_ms = chrono::Utc::now().timestamp_millis() + 120_000;
    let (st_s, sched_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "Scheduled hello", "scheduled_at_ms": future_ms })),
    )
    .await;
    assert_eq!(st_s, StatusCode::CREATED, "schedule create: {sched_v}");
    assert_eq!(sched_v["scheduled"], true);
    let sid = sched_v["scheduled_id"].as_i64().unwrap();

    // Must NOT appear in live history before delivery
    let (_, hist_before) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), None).await;
    assert!(hist_before["messages"].as_array().unwrap().is_empty());

    // List & Edit scheduled message
    let (st_l, list_v) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/scheduled"), Some(&alice_tok), None).await;
    assert_eq!(st_l, StatusCode::OK);
    assert_eq!(list_v["messages"].as_array().unwrap().len(), 1);

    let (st_u, upd_v) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{cid}/scheduled/{sid}"),
        Some(&alice_tok),
        Some(json!({ "text": "Scheduled edited" })),
    )
    .await;
    assert_eq!(st_u, StatusCode::OK, "schedule edit: {upd_v}");

    // Send now -> moves into live history
    let (st_now, now_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/scheduled/{sid}/send-now"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_now, StatusCode::OK, "send-now: {now_v}");

    let (_, hist_after) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), None).await;
    let msgs = hist_after["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["text"], "Scheduled edited");

    // send_when_online queued then delivered when Bob comes online
    let (st_swo, swo_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "When Bob arrives", "send_when_online": true })),
    )
    .await;
    assert_eq!(st_swo, StatusCode::CREATED, "send_when_online: {swo_v}");
    let delivered = gpui_telegram_server::messaging::workers::dispatch_send_when_online_for_user(
        &state.db,
        &state.message_pipeline,
        &state.gateway_hub,
        Some(&state.search_indexer),
        UserId(bob_uid),
    )
    .await;
    assert_eq!(delivered, 1);

    let (_, hist_final) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), None).await;
    assert_eq!(hist_final["messages"].as_array().unwrap().len(), 2);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_webpage_preview_instant_view_and_ssrf_guard() {
    // 1. Default strict SSRF server rejects loopback preview & IV
    let (_dir1, state_strict, app_strict) = make_test_server(false);
    let (_u1, tok1) = register_user(&app_strict, "m2_ssrf_strict", "Strict").await;

    let html_app = Router::new().route(
        "/article",
        axum::routing::get(|| async {
            (
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                r#"<!doctype html><html><head>
                    <meta property="og:title" content="Self-Hosted Rust IM" />
                    <meta property="og:description" content="Zero Telegram dependencies." />
                    <meta property="og:site_name" content="FabushiDocs" />
                    <meta property="og:image" content="https://example.com/cover.png" />
                </head><body>
                    <article><h1>Self-Hosted Rust IM</h1><p>Paragraph one.</p><script>alert(1)</script></article>
                </body></html>"#,
            )
        }),
    );
    let (mock_addr, mock_handle) = spawn_http_server(html_app).await;
    let mock_url = format!("http://{mock_addr}/article");

    let (st_block, _) = http_json(
        &app_strict,
        "POST",
        "/api/v1/media/webpage-preview",
        Some(&tok1),
        Some(json!({ "url": mock_url })),
    )
    .await;
    assert_eq!(st_block, StatusCode::BAD_REQUEST, "SSRF guard must block loopback by default");
    state_strict.shutdown();

    // 2. Server with ssrf_allow_private_nets=true parses OG tags & sanitizes Instant View
    let (_dir2, state_allow, app_allow) = make_test_server(true);
    let (_u2, tok2) = register_user(&app_allow, "m2_ssrf_allow", "Allow").await;

    let (st_og, og_v) = http_json(
        &app_allow,
        "POST",
        "/api/v1/media/webpage-preview",
        Some(&tok2),
        Some(json!({ "url": mock_url })),
    )
    .await;
    assert_eq!(st_og, StatusCode::OK, "webpage-preview failed: {og_v}");
    assert_eq!(og_v["title"], "Self-Hosted Rust IM");
    assert_eq!(og_v["site_name"], "FabushiDocs");

    let encoded_url = mock_url.replace(':', "%3A").replace('/', "%2F");
    let (st_iv, iv_v) = http_json(
        &app_allow,
        "GET",
        &format!("/api/v1/iv/fetch?url={encoded_url}"),
        Some(&tok2),
        None,
    )
    .await;
    assert_eq!(st_iv, StatusCode::OK, "iv/fetch failed: {iv_v}");
    let iv_str = serde_json::to_string(&iv_v).unwrap();
    assert!(iv_str.contains("Self-Hosted Rust IM"));
    assert!(!iv_str.contains("alert(1)"), "script tags must be stripped from IV: {iv_str}");

    mock_handle.abort();
    state_allow.shutdown();
}

#[tokio::test]
async fn test_m2_delete_for_me_vs_everyone_and_join_requests_approval() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_del_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_del_bob", "Bob").await;
    let (carol_uid, carol_tok) = register_user(&app, "m2_del_carol", "Carol").await;
    let (dave_uid, dave_tok) = register_user(&app, "m2_del_dave", "Dave").await;

    let (st_g, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "M2 Supergroup", "member_ids": [bob_uid] })),
    )
    .await;
    assert_eq!(st_g, StatusCode::CREATED, "group create: {grp}");
    let cid = grp["chat_id"].as_i64().unwrap();

    let (_, m1) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "Keep for Bob" }))).await;
    let mid1 = m1["message_id"].as_i64().unwrap();
    let (_, m2) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "Revoke all" }))).await;
    let mid2 = m2["message_id"].as_i64().unwrap();

    // Delete-for-me by Alice hides mid1 from Alice ONLY
    let (st_dm, _) = http_json(
        &app,
        "DELETE",
        &format!("/api/v1/chats/{cid}/messages/{mid1}?for_everyone=false"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_dm, StatusCode::OK);

    let (_, a_hist) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), None).await;
    let (_, b_hist) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/messages"), Some(&bob_tok), None).await;
    assert!(!a_hist["messages"].as_array().unwrap().iter().any(|m| m["message_id"] == mid1));
    assert!(b_hist["messages"].as_array().unwrap().iter().any(|m| m["message_id"] == mid1));

    // Delete-for-everyone removes mid2 for both Alice and Bob
    let (st_de, _) = http_json(
        &app,
        "DELETE",
        &format!("/api/v1/chats/{cid}/messages/{mid2}?for_everyone=true"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_de, StatusCode::OK);
    let (_, b_hist2) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/messages"), Some(&bob_tok), None).await;
    assert!(!b_hist2["messages"].as_array().unwrap().iter().any(|m| m["message_id"] == mid2));

    // Join-request gated invite link
    let (st_inv, inv_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/invites"),
        Some(&alice_tok),
        Some(json!({ "title": "Gated", "request_needed": true })),
    )
    .await;
    assert_eq!(st_inv, StatusCode::CREATED, "invite create: {inv_v}");
    let inv_code = inv_v["code"].as_str().unwrap().to_string();
    assert!(!inv_v["link"].as_str().unwrap().contains("t.me"), "must not generate t.me link");

    // Carol & Dave request to join -> 202 Pending
    let (st_c_req, _) = http_json(&app, "POST", "/api/v1/invites/join", Some(&carol_tok), Some(json!({ "code": inv_code }))).await;
    assert_eq!(st_c_req, StatusCode::ACCEPTED);
    let (st_d_req, _) = http_json(&app, "POST", "/api/v1/invites/join", Some(&dave_tok), Some(json!({ "code": inv_code }))).await;
    assert_eq!(st_d_req, StatusCode::ACCEPTED);

    let (st_jrl, jrl_v) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/join-requests"), Some(&alice_tok), None).await;
    assert_eq!(st_jrl, StatusCode::OK);
    assert_eq!(jrl_v["requests"].as_array().unwrap().len(), 2);

    // Approve Carol, decline Dave
    let (st_app, _) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/join-requests/{carol_uid}/approve"), Some(&alice_tok), None).await;
    assert_eq!(st_app, StatusCode::OK);
    let (st_dec, _) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/join-requests/{dave_uid}/decline"), Some(&alice_tok), None).await;
    assert_eq!(st_dec, StatusCode::OK);

    let (st_cs, _) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&carol_tok), Some(json!({ "text": "Carol joined!" }))).await;
    assert_eq!(st_cs, StatusCode::CREATED);
    let (st_ds, _) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&dave_tok), Some(json!({ "text": "Dave blocked" }))).await;
    assert_eq!(st_ds, StatusCode::FORBIDDEN);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_permissions_slowmode_linked_discussion_and_transfer_ownership() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_perm_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_perm_bob", "Bob").await;

    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Discussion Group", "member_ids": [bob_uid] })),
    )
    .await;
    let grp_cid = grp["chat_id"].as_i64().unwrap();

    // 1. Restrict Bob from sending messages -> 403
    let (st_r, _) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{grp_cid}/members/{bob_uid}/restrict"),
        Some(&alice_tok),
        Some(json!({ "permissions": { "can_send_messages": false } })),
    )
    .await;
    assert_eq!(st_r, StatusCode::OK);
    let (st_b1, _) = http_json(&app, "POST", &format!("/api/v1/chats/{grp_cid}/messages"), Some(&bob_tok), Some(json!({ "text": "blocked" }))).await;
    assert_eq!(st_b1, StatusCode::FORBIDDEN);

    // Unrestrict Bob & enable slowmode=30s -> 1st succeeds, 2nd returns 429
    let _ = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{grp_cid}/members/{bob_uid}/restrict"),
        Some(&alice_tok),
        Some(json!({ "permissions": { "can_send_messages": true } })),
    )
    .await;
    let (st_sm, _) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{grp_cid}"),
        Some(&alice_tok),
        Some(json!({ "slowmode_seconds": 30 })),
    )
    .await;
    assert_eq!(st_sm, StatusCode::OK);
    let (st_b2, _) = http_json(&app, "POST", &format!("/api/v1/chats/{grp_cid}/messages"), Some(&bob_tok), Some(json!({ "text": "first" }))).await;
    assert_eq!(st_b2, StatusCode::CREATED);
    let (st_b3, b3_v) = http_json(&app, "POST", &format!("/api/v1/chats/{grp_cid}/messages"), Some(&bob_tok), Some(json!({ "text": "too fast" }))).await;
    assert_eq!(st_b3, StatusCode::TOO_MANY_REQUESTS, "slowmode must enforce 429: {b3_v}");

    // 2. Linked Discussion Group on Broadcast Channel
    let (_, ch) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 3, "title": "News Channel", "member_ids": [bob_uid] })),
    )
    .await;
    let ch_cid = ch["chat_id"].as_i64().unwrap();
    let (st_link, _) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{ch_cid}"),
        Some(&alice_tok),
        Some(json!({ "linked_chat_id": grp_cid })),
    )
    .await;
    assert_eq!(st_link, StatusCode::OK);

    let (st_post, post_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{ch_cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "Channel Announcement" })),
    )
    .await;
    assert_eq!(st_post, StatusCode::CREATED, "channel post: {post_v}");
    let ch_mid = post_v["message_id"].as_i64().unwrap();
    let disc_mid = post_v["discussion_message_id"].as_i64().expect("mirrored discussion_message_id");

    // Disable slowmode and post a comment in the linked group
    let _ = http_json(&app, "PUT", &format!("/api/v1/chats/{grp_cid}"), Some(&alice_tok), Some(json!({ "slowmode_seconds": 0 }))).await;
    let (st_cmt, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{grp_cid}/messages"),
        Some(&bob_tok),
        Some(json!({ "text": "Great announcement!", "reply_to": disc_mid })),
    )
    .await;
    assert_eq!(st_cmt, StatusCode::CREATED);

    let (st_cmts, cmts_v) = http_json(
        &app,
        "GET",
        &format!("/api/v1/chats/{ch_cid}/messages/{ch_mid}/comments"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_cmts, StatusCode::OK, "comments: {cmts_v}");
    assert_eq!(cmts_v["comments"].as_array().unwrap().len(), 1);

    // 3. Transfer ownership from Alice to Bob (requires Cloud 2FA password verification)
    let (st_tr_no_2fa, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{grp_cid}/transfer-ownership"),
        Some(&alice_tok),
        Some(json!({ "new_owner_id": bob_uid })),
    )
    .await;
    assert_eq!(st_tr_no_2fa, StatusCode::FORBIDDEN, "transfer without 2FA must return 403");

    let (st_2fa, v_2fa) = http_json(
        &app,
        "POST",
        "/api/v1/auth/2fa",
        Some(&alice_tok),
        Some(json!({ "new_password": "CloudSecret2FA!", "hint": "test" })),
    )
    .await;
    assert!(st_2fa == StatusCode::OK || st_2fa == StatusCode::CREATED, "enable 2FA: {v_2fa}");

    let (st_tr, tr_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{grp_cid}/transfer-ownership"),
        Some(&alice_tok),
        Some(json!({ "new_owner_id": bob_uid, "password": "CloudSecret2FA!" })),
    )
    .await;
    assert_eq!(st_tr, StatusCode::OK, "transfer ownership: {tr_v}");
    assert_eq!(tr_v["new_owner_id"].as_u64().or_else(|| tr_v["creator_id"].as_u64()), Some(bob_uid));

    state.shutdown();
}

#[tokio::test]
async fn test_m2_admin_log_and_channel_boosts() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_log_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_log_bob", "Bob").await;

    let (_, ch) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 3, "title": "Boost Channel", "member_ids": [bob_uid] })),
    )
    .await;
    let cid = ch["chat_id"].as_i64().unwrap();

    // Perform auditable actions: update title + edit message + delete message
    let _ = http_json(&app, "PUT", &format!("/api/v1/chats/{cid}"), Some(&alice_tok), Some(json!({ "title": "Boost Channel v2" }))).await;
    let (_, msg) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "v1" }))).await;
    let mid = msg["message_id"].as_i64().unwrap();
    let _ = http_json(&app, "PUT", &format!("/api/v1/chats/{cid}/messages/{mid}"), Some(&alice_tok), Some(json!({ "text": "v2" }))).await;
    let _ = http_json(&app, "DELETE", &format!("/api/v1/chats/{cid}/messages/{mid}?for_everyone=true"), Some(&alice_tok), None).await;

    // Admin log visible to admin, 403 to non-admin Bob
    let (st_bob_log, _) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/admin-log"), Some(&bob_tok), None).await;
    assert_eq!(st_bob_log, StatusCode::FORBIDDEN);
    let (st_log, log_v) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/admin-log"), Some(&alice_tok), None).await;
    assert_eq!(st_log, StatusCode::OK, "admin log: {log_v}");
    let entries = log_v["entries"].as_array().unwrap();
    assert!(entries.len() >= 3, "expected >=3 audit log entries: {entries:?}");

    // Channel Boosts -> level >= 1
    let (st_b, b_v) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/boosts"), Some(&bob_tok), Some(json!({ "slot_id": 1 }))).await;
    assert_eq!(st_b, StatusCode::CREATED, "boost create: {b_v}");
    assert!(b_v["level"].as_u64().unwrap() >= 1);
    let (st_bl, bl_v) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/boosts"), Some(&alice_tok), None).await;
    assert_eq!(st_bl, StatusCode::OK);
    assert_eq!(bl_v["boost_count"], 1);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_forward_batch_todo_checklist_poll_voters_saved_tags_reports_translate() {
    let (_dir, state, app) = make_test_server(false);
    let (alice_uid, alice_tok) = register_user(&app, "m2_feat_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_feat_bob", "Bob").await;

    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Feature Group", "member_ids": [bob_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();

    // 1. Batch forward with drop_author
    let (_, m1) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "Fwd One" }))).await;
    let (_, m2) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "Fwd Two" }))).await;
    let (st_fwd, fwd_v) = http_json(
        &app,
        "POST",
        "/api/v1/messages/forward",
        Some(&alice_tok),
        Some(json!({
            "from_chat_id": cid,
            "to_chat_id": cid,
            "message_ids": [m1["message_id"], m2["message_id"]],
            "drop_author": true
        })),
    )
    .await;
    assert!(st_fwd == StatusCode::OK || st_fwd == StatusCode::CREATED, "batch forward: {fwd_v}");
    assert_eq!(fwd_v["messages"].as_array().unwrap().len(), 2);

    // 2. Todo checklist create, toggle, append
    let (st_todo, todo_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages"),
        Some(&alice_tok),
        Some(json!({
            "content": {
                "type": "Todo",
                "data": {
                    "id": "todo_m2",
                    "title": "Release Checklist",
                    "items": [{ "id": "t1", "title": "Build", "completed": false }],
                    "completed_count": 0
                }
            },
            "others_can_append": true,
            "others_can_complete": true
        })),
    )
    .await;
    assert_eq!(st_todo, StatusCode::CREATED, "todo send: {todo_v}");
    let todo_mid = todo_v["message_id"].as_i64().unwrap();
    let (st_tog, tog_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages/{todo_mid}/todo/toggle"),
        Some(&bob_tok),
        Some(json!({ "item_id": "t1" })),
    )
    .await;
    assert_eq!(st_tog, StatusCode::OK, "todo toggle: {tog_v}");
    assert_eq!(tog_v["todo"]["completed_count"], 1);

    let (st_app, app_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages/{todo_mid}/todo/append"),
        Some(&bob_tok),
        Some(json!({ "title": "Ship" })),
    )
    .await;
    assert_eq!(st_app, StatusCode::OK, "todo append: {app_v}");
    assert_eq!(app_v["todo"]["items"].as_array().unwrap().len(), 2);

    // 3. Non-anonymous Poll + voters endpoint
    let (st_p, poll_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/polls"),
        Some(&alice_tok),
        Some(json!({
            "question": "Preferred language?",
            "options": ["Rust", "Go"],
            "is_anonymous": false
        })),
    )
    .await;
    assert_eq!(st_p, StatusCode::CREATED, "poll create: {poll_v}");
    let poll_id = poll_v["poll"]["poll_id"].as_i64().unwrap();
    let (st_v, _) = http_json(&app, "POST", &format!("/api/v1/polls/{poll_id}/vote"), Some(&bob_tok), Some(json!({ "option_ids": [0] }))).await;
    assert_eq!(st_v, StatusCode::OK);
    let (st_vl, vl_v) = http_json(&app, "GET", &format!("/api/v1/polls/{poll_id}/voters"), Some(&alice_tok), None).await;
    assert_eq!(st_vl, StatusCode::OK, "poll voters: {vl_v}");
    assert_eq!(vl_v["voters"].as_array().unwrap().len(), 1);

    // 4. Saved Messages tags + mark-unread + report
    let (_, saved_chat) = http_json(&app, "POST", "/api/v1/chats", Some(&alice_tok), Some(json!({ "chat_type": 5 }))).await;
    let saved_cid = saved_chat["chat_id"].as_i64().unwrap();
    let (_, smsg) = http_json(&app, "POST", &format!("/api/v1/chats/{saved_cid}/messages"), Some(&alice_tok), Some(json!({ "text": "Bookmark" }))).await;
    let smid = smsg["message_id"].as_i64().unwrap();
    let (st_tag, _) = http_json(
        &app,
        "POST",
        "/api/v1/saved/tags",
        Some(&alice_tok),
        Some(json!({ "message_id": smid, "tag": "⭐", "title": "Starred" })),
    )
    .await;
    assert!(st_tag == StatusCode::CREATED || st_tag == StatusCode::OK);
    let (st_tl, tl_v) = http_json(&app, "GET", "/api/v1/saved/tags", Some(&alice_tok), None).await;
    assert_eq!(st_tl, StatusCode::OK);
    assert!(!tl_v["tags"].as_array().unwrap().is_empty());

    let (st_mu, _) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/mark-unread"), Some(&bob_tok), Some(json!({ "unread": true }))).await;
    assert_eq!(st_mu, StatusCode::OK);
    let (st_rep, rep_v) = http_json(
        &app,
        "POST",
        "/api/v1/reports",
        Some(&bob_tok),
        Some(json!({ "chat_id": cid, "user_id": alice_uid, "reason": "spam", "comment": "test report" })),
    )
    .await;
    assert_eq!(st_rep, StatusCode::CREATED, "report: {rep_v}");

    // 5. Translation: built-in self-hosted engine fallback -> 200 real translation; configured LibreTranslate mock -> 200 delegation
    unsafe {
        std::env::remove_var("TRANSLATE_API_URL");
        std::env::set_var("GPUI_OFFLINE_TEST", "1");
    }
    let (st_tr_builtin, tr_builtin) = http_json(
        &app,
        "POST",
        "/api/v1/messages/translate",
        Some(&alice_tok),
        Some(json!({ "text": "Hello world", "to_lang": "es" })),
    )
    .await;
    assert_eq!(st_tr_builtin, StatusCode::OK, "builtin translator failed: {tr_builtin}");
    assert_eq!(tr_builtin["provider"], "builtin_self_hosted");
    assert_eq!(tr_builtin["translated_text"], "Hola mundo");

    let lt_mock = Router::new().route(
        "/translate",
        post(|Json(body): Json<Value>| async move {
            let q = body["q"].as_str().unwrap_or("");
            let target = body["target"].as_str().unwrap_or("es");
            Json(json!({ "translatedText": format!("Hola ({target}): {q}") }))
        }),
    );
    let (lt_addr, lt_handle) = spawn_http_server(lt_mock).await;
    unsafe {
        std::env::set_var("TRANSLATE_API_URL", format!("http://{lt_addr}/translate"));
    }
    let (st_tr_ok, tr_ok) = http_json(
        &app,
        "POST",
        "/api/v1/messages/translate",
        Some(&alice_tok),
        Some(json!({ "text": "Hello world", "to_lang": "es" })),
    )
    .await;
    unsafe {
        std::env::remove_var("TRANSLATE_API_URL");
    }
    lt_handle.abort();
    assert_eq!(st_tr_ok, StatusCode::OK, "libretranslate mock failed: {tr_ok}");
    assert_eq!(tr_ok["translated_text"], "Hola (es): Hello world");

    state.shutdown();
}

#[tokio::test]
async fn test_m2_privacy_rules_enforcement_for_profile_dm_groups_and_calls() {
    let (_dir, state, app) = make_test_server(false);
    let (alice_uid, alice_tok) = register_user(&app, "m2_priv_alice", "Alice").await;
    let (_bob_uid, bob_tok) = register_user(&app, "m2_priv_bob", "Bob").await;

    // Alice restricts groups, messages, and phone to Nobody
    let (st_p, p_v) = http_json(
        &app,
        "PUT",
        "/api/v1/users/me/settings",
        Some(&alice_tok),
        Some(json!({
            "groups_privacy": "Nobody",
            "messages_privacy": "Nobody",
            "phone_privacy": "Nobody",
            "last_seen_privacy": "Nobody"
        })),
    )
    .await;
    assert_eq!(st_p, StatusCode::OK, "privacy update: {p_v}");

    // Bob cannot add Alice to a group
    let (st_g, _) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&bob_tok),
        Some(json!({ "chat_type": 2, "title": "Unwanted Group", "member_ids": [alice_uid] })),
    )
    .await;
    assert_eq!(st_g, StatusCode::FORBIDDEN);

    // Bob opens DM with Alice -> sending message is blocked by messages_privacy=Nobody
    let (st_dm, dm_v) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&bob_tok),
        Some(json!({ "chat_type": 0, "peer_user_id": alice_uid })),
    )
    .await;
    assert_eq!(st_dm, StatusCode::CREATED);
    let dm_cid = dm_v["chat_id"].as_i64().unwrap();
    let (st_m, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{dm_cid}/messages"),
        Some(&bob_tok),
        Some(json!({ "text": "Unsolicited" })),
    )
    .await;
    assert_eq!(st_m, StatusCode::FORBIDDEN);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_rich_media_stickers_gifs_shared_media_and_albums() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_media_alice", "Alice").await;
    let (bob_uid, _bob_tok) = register_user(&app, "m2_media_bob", "Bob").await;

    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Media Room", "member_ids": [bob_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();

    // Custom sticker set creation
    let (st_ss, ss_v) = http_json(
        &app,
        "POST",
        "/api/v1/stickers/sets",
        Some(&alice_tok),
        Some(json!({
            "short_name": "m2_rust_pack",
            "title": "Rust Pack",
            "stickers": [{ "emoji": "🦀", "file_id": "stk_crab_1", "width": 512, "height": 512 }]
        })),
    )
    .await;
    assert_eq!(st_ss, StatusCode::CREATED, "sticker set create: {ss_v}");

    // Custom GIF upload + search
    let (st_gif, gif_v) = http_json(
        &app,
        "POST",
        "/api/v1/gifs",
        Some(&alice_tok),
        Some(json!({ "title": "Dancing Ferris", "tags": ["rust", "ferris"], "file_id": "gif_ferris_1" })),
    )
    .await;
    assert_eq!(st_gif, StatusCode::CREATED, "gif create: {gif_v}");
    let (st_gs, gs_v) = http_json(&app, "GET", "/api/v1/gifs/search?q=ferris", Some(&alice_tok), None).await;
    assert_eq!(st_gs, StatusCode::OK);
    assert!(gs_v["gifs"].as_array().unwrap().iter().any(|g| g["title"] == "Dancing Ferris"));

    // Send Album (2 photos with grouped_id) + Voice + Dice + Shared Media filter
    for idx in 1..=2 {
        let (st_ph, _) = http_json(
            &app,
            "POST",
            &format!("/api/v1/chats/{cid}/messages"),
            Some(&alice_tok),
            Some(json!({
                "grouped_id": 888001,
                "media_spoiler": true,
                "content": { "type": "Photo", "data": { "file_id": format!("ph_{idx}"), "width": 800, "height": 600, "caption": format!("pic {idx}") } }
            })),
        )
        .await;
        assert_eq!(st_ph, StatusCode::CREATED);
    }
    let (st_dice, dice_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "content": { "type": "Dice", "data": { "emoji": "🎲", "value": 99 } } })),
    )
    .await;
    assert_eq!(st_dice, StatusCode::CREATED);
    let rolled = dice_v["content"]["data"]["value"].as_u64().unwrap();
    assert!((1..=6).contains(&rolled), "server must authoritatively roll dice 1..=6, got {rolled}");

    let (st_sm, sm_v) = http_json(&app, "GET", &format!("/api/v1/chats/{cid}/shared_media?type=photo"), Some(&alice_tok), None).await;
    assert_eq!(st_sm, StatusCode::OK, "shared_media: {sm_v}");
    assert_eq!(sm_v["items"].as_array().unwrap().len(), 2);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_stories_privacy_secret_chats_and_group_calls_sfu() {
    let (_dir, state, app) = make_test_server(false);
    let (alice_uid, alice_tok) = register_user(&app, "m2_s9_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_s9_bob", "Bob").await;
    let (_carol_uid, carol_tok) = register_user(&app, "m2_s9_carol", "Carol").await;

    // 1. Story with selected_users=[bob_uid] -> Bob sees & replies, Carol does NOT
    let (st_st, st_v) = http_json(
        &app,
        "POST",
        "/api/v1/stories",
        Some(&alice_tok),
        Some(json!({
            "media_id": "story_img_1",
            "caption": "Close friend update",
            "privacy": "selected_users",
            "allow_user_ids": [bob_uid]
        })),
    )
    .await;
    assert_eq!(st_st, StatusCode::CREATED, "story create: {st_v}");
    let story_id = st_v["story_id"].as_str().unwrap().to_string();

    let (_, bob_stories) = http_json(&app, "GET", "/api/v1/stories", Some(&bob_tok), None).await;
    let (_, carol_stories) = http_json(&app, "GET", "/api/v1/stories", Some(&carol_tok), None).await;
    assert!(bob_stories["stories"].as_array().unwrap().iter().any(|s| s["story_id"] == story_id));
    assert!(!carol_stories["stories"].as_array().unwrap().iter().any(|s| s["story_id"] == story_id));

    let (st_sr, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/stories/{story_id}/reply"),
        Some(&bob_tok),
        Some(json!({ "text": "Nice story!" })),
    )
    .await;
    assert!(st_sr == StatusCode::CREATED || st_sr == StatusCode::OK);

    // 2. Secret Chat init -> accept -> rekey -> destroy
    let (st_si, si_v) = http_json(
        &app,
        "POST",
        "/api/v1/secret-chats/init",
        Some(&alice_tok),
        Some(json!({
            "recipient_user_id": bob_uid,
            "device_id": "dev_a",
            "public_key_b64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "ttl_seconds": 60
        })),
    )
    .await;
    assert_eq!(st_si, StatusCode::CREATED, "secret init: {si_v}");
    let sc_cid = si_v["chat_id"].as_i64().unwrap();

    let (st_sa, sa_v) = http_json(
        &app,
        "POST",
        "/api/v1/secret-chats/accept",
        Some(&bob_tok),
        Some(json!({
            "chat_id": sc_cid,
            "device_id": "dev_b",
            "public_key_b64": "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB="
        })),
    )
    .await;
    assert_eq!(st_sa, StatusCode::OK, "secret accept: {sa_v}");
    assert_eq!(sa_v["state"], "ready");

    let (st_rk, rk_v) = http_json(
        &app,
        "POST",
        "/api/v1/secret-chats/rekey",
        Some(&alice_tok),
        Some(json!({ "chat_id": sc_cid, "public_key_b64": "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC=" })),
    )
    .await;
    assert_eq!(st_rk, StatusCode::OK, "secret rekey: {rk_v}");
    assert_eq!(rk_v["rekey_generation"], 2);

    let (st_sd, _) = http_json(&app, "POST", "/api/v1/secret-chats/destroy", Some(&alice_tok), Some(json!({ "chat_id": sc_cid }))).await;
    assert_eq!(st_sd, StatusCode::OK);

    // 3. Group Call SFU lifecycle
    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Voice Room", "member_ids": [bob_uid] })),
    )
    .await;
    let gcid = grp["chat_id"].as_i64().unwrap();
    let (st_gc, gc_v) = http_json(&app, "POST", "/api/v1/calls/group/create", Some(&alice_tok), Some(json!({ "chat_id": gcid, "title": "Standup" }))).await;
    assert_eq!(st_gc, StatusCode::CREATED, "group call create: {gc_v}");
    let (st_gj, gj_v) = http_json(&app, "POST", "/api/v1/calls/group/join", Some(&bob_tok), Some(json!({ "chat_id": gcid }))).await;
    assert_eq!(st_gj, StatusCode::OK, "group call join: {gj_v}");
    assert_eq!(gj_v["participant_count"], 2);
    let (st_rh, _) = http_json(&app, "POST", "/api/v1/calls/group/raise-hand", Some(&bob_tok), Some(json!({ "chat_id": gcid, "hand_raised": true }))).await;
    assert_eq!(st_rh, StatusCode::OK);
    let (st_ss, ss_v) = http_json(&app, "POST", "/api/v1/calls/group/screen-share", Some(&alice_tok), Some(json!({ "chat_id": gcid, "sharing": true }))).await;
    assert_eq!(st_ss, StatusCode::OK);
    assert_eq!(ss_v["screen_sharer"], alice_uid);
    let (st_gl, _) = http_json(&app, "POST", "/api/v1/calls/group/leave", Some(&bob_tok), Some(json!({ "chat_id": gcid }))).await;
    assert_eq!(st_gl, StatusCode::OK);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_bot_api_full_methods_multipart_getfile_and_admin_actions() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_bot_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_bot_bob", "Bob").await;
    let (bot_uid, bot_token) = create_dev_bot(&app, &alice_tok, "m2_full_bot", "Full Bot").await;

    // 1. Authorization: Bot <token> header auth on /bot/{method}
    let (st_me, me_v) = http_bot_call(&app, "GET", "/bot/getMe", Some(&bot_token), None).await;
    assert_eq!(st_me, StatusCode::OK, "header auth getMe: {me_v}");
    assert_eq!(me_v["result"]["id"], bot_uid);
    assert_eq!(me_v["result"]["can_read_all_group_messages"], false);

    // 2. Create forum supergroup with bot + Bob, promote bot to full admin
    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Bot Admin Forum", "is_forum": true, "member_ids": [bot_uid, bob_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();
    let (st_pr, _) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{cid}/members/{bot_uid}"),
        Some(&alice_tok),
        Some(json!({ "role": "admin", "admin_rights": 0x000F_FFFFu32 })),
    )
    .await;
    assert_eq!(st_pr, StatusCode::OK);

    // 3. Real multipart/form-data sendDocument -> getFile -> /file/bot/{token}/{file_path} + Range 206
    let boundary = "----M2TestBoundary777";
    let payload_bytes = b"Hello self-hosted Telegram Bot API file streaming!";
    let mut mp_body = Vec::new();
    mp_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"chat_id\"\r\n\r\n{cid}\r\n").as_bytes());
    mp_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"caption\"\r\n\r\nDoc caption\r\n").as_bytes());
    mp_body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"document\"; filename=\"report.txt\"\r\nContent-Type: text/plain\r\n\r\n").as_bytes());
    mp_body.extend_from_slice(payload_bytes);
    mp_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mp_req = Request::builder()
        .method("POST")
        .uri("/bot/sendDocument")
        .header(header::AUTHORIZATION, format!("Bot {bot_token}"))
        .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
        .body(Body::from(mp_body))
        .unwrap();
    let mp_resp = app.clone().oneshot(mp_req).await.unwrap();
    assert_eq!(mp_resp.status(), StatusCode::OK);
    let doc_v: Value = serde_json::from_slice(&to_bytes(mp_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let file_id = doc_v["result"]["document"]["file_id"].as_str().expect("file_id").to_string();

    let (st_gf, gf_v) = http_bot_call(&app, "POST", "/bot/getFile", Some(&bot_token), Some(json!({ "file_id": file_id }))).await;
    assert_eq!(st_gf, StatusCode::OK, "getFile: {gf_v}");
    let file_path = gf_v["result"]["file_path"].as_str().expect("file_path");

    // Stream full file via /file/bot/{token}/{file_path} and partial via compact /file/bot{token}/{file_path}
    let dl_resp = app.clone().oneshot(Request::builder().uri(format!("/file/bot/{bot_token}/{file_path}")).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    assert_eq!(&to_bytes(dl_resp.into_body(), 1024 * 1024).await.unwrap()[..], payload_bytes);

    let range_resp = app.clone().oneshot(
        Request::builder()
            .uri(format!("/file/bot{bot_token}/{file_path}"))
            .header(header::RANGE, "bytes=0-4")
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&to_bytes(range_resp.into_body(), 1024).await.unwrap()[..], b"Hello");

    // 4. Rich send methods: Photo, Location, Venue, Contact, Poll + stopPoll, Dice, Checklist, ReplyKeyboard, ChatAction, Draft, Forward, Copy, EditReplyMarkup, Reaction
    let (st_ph, ph_v) = http_bot_call(&app, "POST", "/bot/sendPhoto", Some(&bot_token), Some(json!({
        "chat_id": cid, "photo": file_id, "caption": "Pic",
        "reply_markup": { "keyboard": [[{ "text": "Yes" }, { "text": "No" }]], "resize_keyboard": true }
    }))).await;
    assert_eq!(st_ph, StatusCode::OK, "sendPhoto: {ph_v}");
    let ph_mid = ph_v["result"]["message_id"].as_i64().unwrap();
    assert!(ph_v["result"]["reply_markup"]["keyboard"].is_array());

    for (method, body) in [
        ("sendLocation", json!({ "chat_id": cid, "latitude": 37.7749, "longitude": -122.4194 })),
        ("sendVenue", json!({ "chat_id": cid, "latitude": 37.77, "longitude": -122.41, "title": "HQ", "address": "1 Main St" })),
        ("sendContact", json!({ "chat_id": cid, "phone_number": "+15550001111", "first_name": "Support" })),
        ("sendDice", json!({ "chat_id": cid, "emoji": "🎯" })),
        ("sendChecklist", json!({ "chat_id": cid, "checklist": { "title": "Bot Tasks", "tasks": [{ "id": "1", "text": "Run tests" }] } })),
        ("sendChatAction", json!({ "chat_id": cid, "action": "typing" })),
        ("sendMessageDraft", json!({ "chat_id": cid, "draft_id": 7, "text": "Streaming partial..." })),
        ("forwardMessage", json!({ "chat_id": cid, "from_chat_id": cid, "message_id": ph_mid })),
        ("copyMessage", json!({ "chat_id": cid, "from_chat_id": cid, "message_id": ph_mid, "caption": "Copied" })),
        ("editMessageCaption", json!({ "chat_id": cid, "message_id": ph_mid, "caption": "Edited pic" })),
        ("editMessageReplyMarkup", json!({ "chat_id": cid, "message_id": ph_mid, "reply_markup": { "inline_keyboard": [[{ "text": "Tap", "callback_data": "k1" }]] } })),
        ("setMessageReaction", json!({ "chat_id": cid, "message_id": ph_mid, "reaction": [{ "type": "emoji", "emoji": "🔥" }] })),
    ] {
        let (st, v) = http_bot_call(&app, "POST", &format!("/bot/{method}"), Some(&bot_token), Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{method} failed: {v}");
        assert_eq!(v["ok"], true);
    }

    let (st_sp, sp_v) = http_bot_call(&app, "POST", "/bot/sendPoll", Some(&bot_token), Some(json!({
        "chat_id": cid, "question": "Bot poll?", "options": ["A", "B"], "is_anonymous": false
    }))).await;
    assert_eq!(st_sp, StatusCode::OK, "sendPoll: {sp_v}");
    let poll_mid = sp_v["result"]["message_id"].as_i64().unwrap();
    let (st_stop, stop_v) = http_bot_call(&app, "POST", "/bot/stopPoll", Some(&bot_token), Some(json!({ "chat_id": cid, "message_id": poll_mid }))).await;
    assert_eq!(st_stop, StatusCode::OK, "stopPoll: {stop_v}");
    assert_eq!(stop_v["result"]["is_closed"], true);

    // 5. Chat Admin, Invite Links, Forum Topics & deleteForumTopic General guard
    let (st_gc, gc_v) = http_bot_call(&app, "POST", "/bot/getChat", Some(&bot_token), Some(json!({ "chat_id": cid }))).await;
    assert_eq!(st_gc, StatusCode::OK, "getChat: {gc_v}");
    assert_eq!(gc_v["result"]["is_forum"], true);
    let (st_cnt, cnt_v) = http_bot_call(&app, "POST", "/bot/getChatMemberCount", Some(&bot_token), Some(json!({ "chat_id": cid }))).await;
    assert_eq!(st_cnt, StatusCode::OK);
    assert_eq!(cnt_v["result"], 3);

    let (st_inv, inv_v) = http_bot_call(&app, "POST", "/bot/createChatInviteLink", Some(&bot_token), Some(json!({ "chat_id": cid, "name": "Bot Invite" }))).await;
    assert_eq!(st_inv, StatusCode::OK, "createChatInviteLink: {inv_v}");
    let inv_link = inv_v["result"]["invite_link"].as_str().unwrap().to_string();
    assert!(!inv_link.contains("t.me"), "bot invite link must not use t.me");
    let (st_rev, rev_v) = http_bot_call(&app, "POST", "/bot/revokeChatInviteLink", Some(&bot_token), Some(json!({ "chat_id": cid, "invite_link": inv_link }))).await;
    assert_eq!(st_rev, StatusCode::OK, "revokeChatInviteLink: {rev_v}");
    assert_eq!(rev_v["result"]["is_revoked"], true);

    let (st_ft, ft_v) = http_bot_call(&app, "POST", "/bot/createForumTopic", Some(&bot_token), Some(json!({ "chat_id": cid, "name": "Dev Topic" }))).await;
    assert_eq!(st_ft, StatusCode::OK, "createForumTopic: {ft_v}");
    let tid = ft_v["result"]["message_thread_id"].as_i64().unwrap();
    let (st_del_gen, _) = http_bot_call(&app, "POST", "/bot/deleteForumTopic", Some(&bot_token), Some(json!({ "chat_id": cid, "message_thread_id": 1 }))).await;
    assert_eq!(st_del_gen, StatusCode::BAD_REQUEST, "General topic (id=1) cannot be deleted");
    let (st_del_ok, _) = http_bot_call(&app, "POST", "/bot/deleteForumTopic", Some(&bot_token), Some(json!({ "chat_id": cid, "message_thread_id": tid }))).await;
    assert_eq!(st_del_ok, StatusCode::OK);

    // Restrict & unban & promote Bob via Bot API
    let (st_rst, _) = http_bot_call(&app, "POST", "/bot/restrictChatMember", Some(&bot_token), Some(json!({ "chat_id": cid, "user_id": bob_uid, "permissions": { "can_send_messages": false } }))).await;
    assert_eq!(st_rst, StatusCode::OK);
    let (st_bob_blk, _) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&bob_tok), Some(json!({ "text": "restricted" }))).await;
    assert_eq!(st_bob_blk, StatusCode::FORBIDDEN);
    let (st_prom, _) = http_bot_call(&app, "POST", "/bot/promoteChatMember", Some(&bot_token), Some(json!({ "chat_id": cid, "user_id": bob_uid, "can_pin_messages": true }))).await;
    assert_eq!(st_prom, StatusCode::OK);
    let (st_ct, _) = http_bot_call(&app, "POST", "/bot/setChatAdministratorCustomTitle", Some(&bot_token), Some(json!({ "chat_id": cid, "user_id": bob_uid, "custom_title": "Mod" }))).await;
    assert_eq!(st_ct, StatusCode::OK);

    state.shutdown();
}

#[tokio::test]
async fn test_m2_bot_updates_long_poll_ws_push_and_webhook_retry() {
    let (_dir, state, app) = make_test_server(true);
    let (addr, server_handle) = spawn_http_server(app.clone()).await;
    let (_alice_uid, alice_tok) = register_user(&app, "m2_rt_alice", "Alice").await;
    let (bot_uid, bot_token) = create_dev_bot(&app, &alice_tok, "m2_realtime_bot", "RT Bot").await;

    // Open DM between Alice and Bot
    let (_, dm) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 4, "peer_user_id": bot_uid })),
    )
    .await;
    let dm_cid = dm["chat_id"].as_i64().unwrap();

    // 1. Race-free blocking getUpdates?timeout=5 wakes immediately on incoming human message
    let lp_app = app.clone();
    let lp_tok = bot_token.clone();
    let start_t = std::time::Instant::now();
    let lp_task = tokio::spawn(async move {
        http_bot_call(&lp_app, "GET", "/bot/getUpdates?timeout=5", Some(&lp_tok), None).await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let (st_send, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{dm_cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "Wake up long poll!" })),
    )
    .await;
    assert_eq!(st_send, StatusCode::CREATED);
    let (st_lp, lp_v) = lp_task.await.unwrap();
    assert_eq!(st_lp, StatusCode::OK, "long-poll failed: {lp_v}");
    let lp_elapsed = start_t.elapsed();
    assert!(lp_elapsed < Duration::from_secs(3), "long-poll must wake immediately, took {lp_elapsed:?}");
    let updates = lp_v["result"].as_array().unwrap();
    assert!(!updates.is_empty());
    assert_eq!(updates[0]["message"]["text"], "Wake up long poll!");
    let next_offset = updates.last().unwrap()["update_id"].as_i64().unwrap() + 1;

    // 2. Real-time Bot WebSocket Gateway (/api/v1/bots/ws) + instant CloseFrame(4001) on token rotation
    let ws_url = format!("ws://{addr}/api/v1/bots/ws?token={bot_token}&offset={next_offset}");
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.expect("bot ws connect");

    let _ = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{dm_cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "WS push hello" })),
    )
    .await;

    let ws_frame = tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
        .await
        .expect("ws push timeout")
        .expect("ws stream item")
        .expect("ws ok");
    let ws_text = ws_frame.into_text().expect("text frame");
    let ws_json: Value = serde_json::from_str(&ws_text).unwrap();
    assert_eq!(ws_json["message"]["text"], "WS push hello");

    // Rotate token -> WS immediately drops with CloseFrame code 4001, old token returns 401
    let (st_rot, rot_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/bots/{bot_uid}/rotate-token"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_rot, StatusCode::OK, "rotate token: {rot_v}");
    let new_token = rot_v["bot_token"].as_str().unwrap().to_string();
    assert_ne!(new_token, bot_token);

    let close_msg = tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
        .await
        .expect("ws close timeout");
    match close_msg {
        Some(Ok(WsMsg::Close(Some(cf)))) => assert_eq!(cf.code, tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Library(4001)),
        Some(Ok(WsMsg::Close(None))) | None => {}
        other => panic!("expected WS close 4001 after token rotation, got {other:?}"),
    }
    let _ = ws_stream.close(None).await;

    let (st_old_401, _) = http_bot_call(&app, "GET", "/bot/getMe", Some(&bot_token), None).await;
    assert_eq!(st_old_401, StatusCode::UNAUTHORIZED);

    // 3. Webhook 409 Conflict guard + exponential retry (500 -> 200) + X-Telegram-Bot-Api-Secret-Token
    let attempts = Arc::new(AtomicUsize::new(0));
    let received_secrets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let att_c = Arc::clone(&attempts);
    let sec_c = Arc::clone(&received_secrets);
    let wh_app = Router::new().route(
        "/hook",
        post(move |headers: axum::http::HeaderMap, Json(_body): Json<Value>| {
            let att_c = Arc::clone(&att_c);
            let sec_c = Arc::clone(&sec_c);
            async move {
                if let Some(s) = headers.get("X-Telegram-Bot-Api-Secret-Token").and_then(|v| v.to_str().ok()) {
                    sec_c.lock().unwrap().push(s.to_string());
                }
                let n = att_c.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    StatusCode::OK
                }
            }
        }),
    );
    let (wh_addr, wh_handle) = spawn_http_server(wh_app).await;
    let wh_url = format!("http://{wh_addr}/hook");

    let (st_sw, sw_v) = http_bot_call(
        &app,
        "POST",
        "/bot/setWebhook",
        Some(&new_token),
        Some(json!({ "url": wh_url, "secret_token": "sec_m2_xyz", "max_connections": 25 })),
    )
    .await;
    assert_eq!(st_sw, StatusCode::OK, "setWebhook: {sw_v}");

    // getUpdates MUST return 409 Conflict while webhook is active
    let (st_409, v_409) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&new_token), None).await;
    assert_eq!(st_409, StatusCode::CONFLICT, "getUpdates while webhook active must be 409: {v_409}");

    // Trigger webhook -> attempt 1 gets 500, retry after 1s gets 200
    let _ = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{dm_cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "Deliver via webhook retry" })),
    )
    .await;

    let mut delivered = false;
    for _ in 0..40 {
        if attempts.load(Ordering::SeqCst) >= 2 {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(delivered, "webhook retry should succeed on attempt 2 (got {} attempts)", attempts.load(Ordering::SeqCst));
    assert!(received_secrets.lock().unwrap().iter().all(|s| s == "sec_m2_xyz"));

    // deleteWebhook restores getUpdates
    let (st_dw, _) = http_bot_call(&app, "POST", "/bot/deleteWebhook", Some(&new_token), Some(json!({ "drop_pending_updates": true }))).await;
    assert_eq!(st_dw, StatusCode::OK);
    let (st_gu, _) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&new_token), None).await;
    assert_eq!(st_gu, StatusCode::OK);

    wh_handle.abort();
    server_handle.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_m2_bot_privacy_anti_loop_inline_callback_localized_and_ownership() {
    let (_dir, state, app) = make_test_server(false);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_adv_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_adv_bob", "Bob").await;
    let (bot1_uid, bot1_tok) = create_dev_bot(&app, &alice_tok, "m2_alpha_bot", "Alpha Bot").await;
    let (bot2_uid, bot2_tok) = create_dev_bot(&app, &alice_tok, "m2_beta_bot", "Beta Bot").await;

    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Multi-Bot Room", "member_ids": [bob_uid, bot1_uid, bot2_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();

    // Drain initial my_chat_member updates
    let _ = http_bot_call(&app, "GET", "/bot/getUpdates?offset=999999", Some(&bot1_tok), None).await;
    let _ = http_bot_call(&app, "GET", "/bot/getUpdates?offset=999999", Some(&bot2_tok), None).await;

    // 1. Privacy Mode: normal message dropped for both; /ping@m2_alpha_bot ONLY delivered to bot1
    let _ = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "plain chatter" }))).await;
    let _ = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "/ping@m2_alpha_bot hi" }))).await;

    let (_, u1) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&bot1_tok), None).await;
    let (_, u2) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&bot2_tok), None).await;
    let arr1 = u1["result"].as_array().unwrap();
    let arr2 = u2["result"].as_array().unwrap();
    assert_eq!(arr1.len(), 1, "bot1 should receive ONLY /ping@m2_alpha_bot: {arr1:?}");
    assert_eq!(arr1[0]["message"]["text"], "/ping@m2_alpha_bot hi");
    assert!(arr2.is_empty(), "bot2 must NOT receive /ping@m2_alpha_bot: {arr2:?}");

    // Toggle bot1 privacy mode OFF (can_read_all_group_messages=true)
    let (st_pr, pr_v) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/bots/{bot1_uid}/privacy"),
        Some(&alice_tok),
        Some(json!({ "can_read_all_group_messages": true })),
    )
    .await;
    assert_eq!(st_pr, StatusCode::OK, "privacy toggle: {pr_v}");
    let (_, me1) = http_bot_call(&app, "GET", "/bot/getMe", Some(&bot1_tok), None).await;
    assert_eq!(me1["result"]["can_read_all_group_messages"], true);

    let _ = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "visible to bot1 now" }))).await;
    let (_, u1b) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&bot1_tok), None).await;
    assert!(u1b["result"].as_array().unwrap().iter().any(|u| u["message"]["text"] == "visible to bot1 now"));

    // 2. Anti-Bot-Loop max_hops: 12 alternating bot-to-bot sends halt cleanly at hop 7 with 429
    let mut ok_count = 0usize;
    let mut rate_limited = false;
    for turn in 0..12 {
        let (tok, target_mention) = if turn % 2 == 0 {
            (&bot1_tok, "@m2_beta_bot")
        } else {
            (&bot2_tok, "@m2_alpha_bot")
        };
        let (st, _) = http_bot_call(
            &app,
            "POST",
            "/bot/sendMessage",
            Some(tok),
            Some(json!({ "chat_id": cid, "text": format!("hop {turn} {target_mention}") })),
        )
        .await;
        if st == StatusCode::OK {
            ok_count += 1;
        } else if st == StatusCode::TOO_MANY_REQUESTS {
            rate_limited = true;
            break;
        }
    }
    assert!(ok_count >= 1 && ok_count <= 6, "expected 1..=6 allowed hops, got {ok_count}");
    assert!(rate_limited, "anti-bot-loop guard must trip with 429");

    // Human message resets hop counter -> bot1 can send again!
    let _ = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "human reset" }))).await;
    let (st_after, msg_v) = http_bot_call(
        &app,
        "POST",
        "/bot/sendMessage",
        Some(&bot1_tok),
        Some(json!({
            "chat_id": cid,
            "text": "Choose an option",
            "reply_markup": { "inline_keyboard": [[{ "text": "Click Me", "callback_data": "opt:1" }]] }
        })),
    )
    .await;
    assert_eq!(st_after, StatusCode::OK);
    let bot1_mid = msg_v["result"]["message_id"].as_i64().unwrap();

    // 3. Multi-bot Callback Attribution + answerCallbackQuery ownership & URL validation
    let _ = http_bot_call(&app, "GET", "/bot/getUpdates?offset=999999", Some(&bot1_tok), None).await;
    let (st_cb, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/callback"),
        Some(&bob_tok),
        Some(json!({ "message_id": bot1_mid, "callback_data": "opt:1" })),
    )
    .await;
    assert_eq!(st_cb, StatusCode::OK);
    let (_, cb_upds) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&bot1_tok), None).await;
    let cb_qid = cb_upds["result"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|u| u["callback_query"]["id"].as_str().map(String::from))
        .expect("bot1 must receive callback_query");

    // Wrong bot gets 403; unsafe URL gets 400; owning bot succeeds!
    let (st_wrong_bot, _) = http_bot_call(&app, "POST", "/bot/answerCallbackQuery", Some(&bot2_tok), Some(json!({ "callback_query_id": cb_qid }))).await;
    assert_eq!(st_wrong_bot, StatusCode::FORBIDDEN);
    let (st_bad_url, _) = http_bot_call(&app, "POST", "/bot/answerCallbackQuery", Some(&bot1_tok), Some(json!({ "callback_query_id": cb_qid, "url": "javascript:alert(1)" }))).await;
    assert_eq!(st_bad_url, StatusCode::BAD_REQUEST);
    let (st_cb_ok, _) = http_bot_call(&app, "POST", "/bot/answerCallbackQuery", Some(&bot1_tok), Some(json!({ "callback_query_id": cb_qid, "text": "Confirmed!", "show_alert": true }))).await;
    assert_eq!(st_cb_ok, StatusCode::OK);

    // 4. Real-time Inline Query Broker + QUERY_ID_INVALID + via_bot_id + chosen_inline_result
    let (st_iq_bad, _) = http_bot_call(&app, "POST", "/bot/answerInlineQuery", Some(&bot1_tok), Some(json!({ "inline_query_id": "nonexistent_qid", "results": [] }))).await;
    assert_eq!(st_iq_bad, StatusCode::BAD_REQUEST);

    let _ = http_bot_call(&app, "GET", "/bot/getUpdates?offset=999999", Some(&bot1_tok), None).await;
    let app_iq = app.clone();
    let bob_tok_c = bob_tok.clone();
    let iq_req_task = tokio::spawn(async move {
        http_json(
            &app_iq,
            "GET",
            "/api/v1/bots/inline-query?bot_username=m2_alpha_bot&query=rust_secret_probe",
            Some(&bob_tok_c),
            None,
        )
        .await
    });
    // Bot polls via blocking long-poll and resolves the inline query live
    let (_, bot_iq_u) = http_bot_call(&app, "GET", "/bot/getUpdates?timeout=3", Some(&bot1_tok), None).await;
    let live_iq_id = bot_iq_u["result"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|u| u["inline_query"]["id"].as_str().map(String::from))
        .expect("bot1 must receive live inline_query");
    let (st_ans, ans_v) = http_bot_call(
        &app,
        "POST",
        "/bot/answerInlineQuery",
        Some(&bot1_tok),
        Some(json!({
            "inline_query_id": live_iq_id,
            "cache_time": 60,
            "next_offset": "p2",
            "results": [{ "type": "article", "id": "res_rust_1", "title": "Rust Guide" }]
        })),
    )
    .await;
    assert_eq!(st_ans, StatusCode::OK, "live answerInlineQuery: {ans_v}");

    let (st_iq, iq_v) = iq_req_task.await.unwrap();
    assert_eq!(st_iq, StatusCode::OK, "inline-query client response: {iq_v}");
    assert_eq!(iq_v["results"][0]["id"], "res_rust_1");
    assert_eq!(iq_v["next_offset"], "p2");
    assert!(!serde_json::to_string(&iq_v).unwrap().contains("rust_secret_probe"), "ZERO-LEAK: must not echo raw query");

    let (st_via, via_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{cid}/messages"),
        Some(&bob_tok),
        Some(json!({ "text": "Shared via inline", "via_bot_id": bot1_uid, "inline_result_id": "res_rust_1" })),
    )
    .await;
    assert_eq!(st_via, StatusCode::CREATED);
    assert_eq!(via_v["via_bot_id"], bot1_uid);

    // 5. Localized info, Media Previews, Ownership Transfer, Strict setMyCommands & Safe MiniApp URI
    let (st_loc, _) = http_bot_call(&app, "POST", "/bot/setMyName", Some(&bot1_tok), Some(json!({ "name": "アルファボット", "language_code": "ja" }))).await;
    assert_eq!(st_loc, StatusCode::OK);
    let (_, loc_v) = http_bot_call(&app, "GET", "/bot/getMyName?language_code=ja", Some(&bot1_tok), None).await;
    assert_eq!(loc_v["result"]["name"], "アルファボット");

    let (st_mp, mp_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/bots/{bot1_uid}/media-previews"),
        Some(&alice_tok),
        Some(json!({ "kind": "photo", "file_id": "prev_1", "caption": "Demo", "is_story": true })),
    )
    .await;
    assert_eq!(st_mp, StatusCode::CREATED, "media preview create: {mp_v}");
    let prev_id = mp_v["preview_id"].as_str().unwrap().to_string();
    let (st_mpl, mpl_v) = http_json(&app, "GET", &format!("/api/v1/bots/{bot1_uid}/media-previews"), Some(&alice_tok), None).await;
    assert_eq!(st_mpl, StatusCode::OK);
    assert_eq!(mpl_v["previews"].as_array().unwrap().len(), 1);
    let (st_mpd, _) = http_json(&app, "DELETE", &format!("/api/v1/bots/{bot1_uid}/media-previews/{prev_id}"), Some(&alice_tok), None).await;
    assert_eq!(st_mpd, StatusCode::OK);

    // setMyCommands rejects uppercase, whitespace, and >32 chars
    for bad_cmd in ["Start", "my cmd", &"a".repeat(33)] {
        let (st_bc, _) = http_bot_call(
            &app,
            "POST",
            "/bot/setMyCommands",
            Some(&bot1_tok),
            Some(json!({ "commands": [{ "command": bad_cmd, "description": "desc" }] })),
        )
        .await;
        assert_eq!(st_bc, StatusCode::BAD_REQUEST, "command '{bad_cmd}' must be rejected");
    }

    // publishMiniApp rejects unsafe URI schemes
    for bad_uri in ["javascript:alert(1)", "data:text/html,<h1>x</h1>", "file:///etc/passwd"] {
        let (st_bu, _) = http_bot_call(
            &app,
            "POST",
            "/bot/publishMiniApp",
            Some(&bot1_tok),
            Some(json!({ "short_name": "evilapp", "title": "Evil", "web_url": bad_uri })),
        )
        .await;
        assert_eq!(st_bu, StatusCode::BAD_REQUEST, "unsafe web_url '{bad_uri}' must be rejected");
    }

    // Transfer bot ownership from Alice to Bob -> Alice loses control (403), Bob gains control (200)
    let (st_to, _) = http_json(
        &app,
        "POST",
        &format!("/api/v1/bots/{bot1_uid}/transfer-ownership"),
        Some(&alice_tok),
        Some(json!({ "new_owner_user_id": bob_uid })),
    )
    .await;
    assert_eq!(st_to, StatusCode::OK);
    let (st_a_403, _) = http_json(&app, "POST", &format!("/api/v1/bots/{bot1_uid}/rotate-token"), Some(&alice_tok), None).await;
    assert_eq!(st_a_403, StatusCode::FORBIDDEN);
    let (st_b_200, _) = http_json(&app, "POST", &format!("/api/v1/bots/{bot1_uid}/rotate-token"), Some(&bob_tok), None).await;
    assert_eq!(st_b_200, StatusCode::OK);

    // Silence unused imports check on shared core types
    let _ = (ChatId(cid), MsgId(bot1_mid), CREATOR_STUDIO_BOT_USER_ID);
    state.shutdown();
}

#[tokio::test]
async fn test_m2_bot_update_types_webhook_error_info_and_ws_auth_guard() {
    let (_dir, state, app) = make_test_server(true);
    let (_alice_uid, alice_tok) = register_user(&app, "m2_ut_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "m2_ut_bob", "Bob").await;
    let (_carol_uid, carol_tok) = register_user(&app, "m2_ut_carol", "Carol").await;
    let (bot_uid, bot_tok) = create_dev_bot(&app, &alice_tok, "m2_events_bot", "Events Bot").await;

    // 1. Bot WS rejects invalid/missing token with 401 BEFORE WS upgrade
    let (st_ws_noauth, _) = http_json(&app, "GET", "/api/v1/bots/ws", None, None).await;
    assert_eq!(st_ws_noauth, StatusCode::UNAUTHORIZED);
    let (st_ws_bad, _) = http_json(&app, "GET", "/api/v1/bots/ws?token=bad_token_123", None, None).await;
    assert_eq!(st_ws_bad, StatusCode::UNAUTHORIZED);

    // 2. setChatMenuButton rejects unsafe web_app URI schemes
    let (st_mb_bad, _) = http_bot_call(
        &app,
        "POST",
        "/bot/setChatMenuButton",
        Some(&bot_tok),
        Some(json!({ "menu_button": { "type": "web_app", "text": "Open", "web_app": { "url": "javascript:alert(1)" } } })),
    )
    .await;
    assert_eq!(st_mb_bad, StatusCode::BAD_REQUEST);

    // 3. Create group with bot promoted to admin + privacy disabled so all events flow
    let _ = http_json(&app, "PUT", &format!("/api/v1/bots/{bot_uid}/privacy"), Some(&alice_tok), Some(json!({ "can_read_all_group_messages": true }))).await;
    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "Events Room", "member_ids": [bob_uid, bot_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();
    let _ = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{cid}/members/{bot_uid}"),
        Some(&alice_tok),
        Some(json!({ "role": "admin", "admin_rights": 0x000F_FFFFu32 })),
    )
    .await;
    let _ = http_bot_call(&app, "GET", "/bot/getUpdates?offset=999999", Some(&bot_tok), None).await;

    // Emit edited_message, message_reaction, poll + poll_answer, chat_join_request, and chosen_inline_result
    let (_, m) = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "orig" }))).await;
    let mid = m["message_id"].as_i64().unwrap();
    let _ = http_json(&app, "PUT", &format!("/api/v1/chats/{cid}/messages/{mid}"), Some(&alice_tok), Some(json!({ "text": "edited" }))).await;
    let _ = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages/{mid}/reactions"), Some(&bob_tok), Some(json!({ "emoji": "👍", "action": "add" }))).await;

    let (_, sp) = http_bot_call(&app, "POST", "/bot/sendPoll", Some(&bot_tok), Some(json!({
        "chat_id": cid, "question": "Events poll?", "options": ["One", "Two"], "is_anonymous": false
    }))).await;
    let poll_id = sp["result"]["poll"]["id"].as_str().unwrap().parse::<i64>().unwrap();
    let _ = http_json(&app, "POST", &format!("/api/v1/polls/{poll_id}/vote"), Some(&bob_tok), Some(json!({ "option_ids": [1] }))).await;

    let (_, inv) = http_bot_call(&app, "POST", "/bot/createChatInviteLink", Some(&bot_tok), Some(json!({ "chat_id": cid, "creates_join_request": true }))).await;
    let inv_link = inv["result"]["invite_link"].as_str().unwrap();
    let inv_code = inv_link.rsplit('/').next().unwrap();
    let _ = http_json(&app, "POST", "/api/v1/invites/join", Some(&carol_tok), Some(json!({ "code": inv_code }))).await;

    let (st_chosen, _) = http_json(
        &app,
        "POST",
        "/api/v1/bots/inline-query/chosen",
        Some(&bob_tok),
        Some(json!({ "bot_user_id": bot_uid, "result_id": "r42", "query": "search" })),
    )
    .await;
    assert_eq!(st_chosen, StatusCode::OK);

    // Filter with allowed_updates=["edited_message","message_reaction"] first
    let (st_filt, filt_v) = http_bot_call(
        &app,
        "POST",
        "/bot/getUpdates",
        Some(&bot_tok),
        Some(json!({ "allowed_updates": ["edited_message", "message_reaction"] })),
    )
    .await;
    assert_eq!(st_filt, StatusCode::OK, "filtered getUpdates: {filt_v}");
    let filt_arr = filt_v["result"].as_array().unwrap();
    assert!(filt_arr.iter().any(|u| u.get("edited_message").is_some()));
    assert!(filt_arr.iter().any(|u| u.get("message_reaction").is_some()));
    assert!(filt_arr.iter().all(|u| u.get("edited_message").is_some() || u.get("message_reaction").is_some()));

    // Fetch all updates and verify poll, poll_answer, chat_join_request, chosen_inline_result
    let (_, all_v) = http_bot_call(&app, "GET", "/bot/getUpdates", Some(&bot_tok), None).await;
    let all_arr = all_v["result"].as_array().unwrap();
    assert!(all_arr.iter().any(|u| u.get("poll").is_some()), "missing poll update: {all_arr:?}");
    assert!(all_arr.iter().any(|u| u.get("poll_answer").is_some()), "missing poll_answer update: {all_arr:?}");
    assert!(all_arr.iter().any(|u| u.get("chat_join_request").is_some()), "missing chat_join_request update: {all_arr:?}");
    assert!(all_arr.iter().any(|u| u.get("chosen_inline_result").is_some()), "missing chosen_inline_result update: {all_arr:?}");

    // 4. getWebhookInfo reports last_error_message & last_error_date on 400 permanent failure
    let bad_wh_app = Router::new().route("/fail", post(|| async { StatusCode::BAD_REQUEST }));
    let (bad_wh_addr, bad_wh_handle) = spawn_http_server(bad_wh_app).await;
    let _ = http_bot_call(&app, "POST", "/bot/setWebhook", Some(&bot_tok), Some(json!({ "url": format!("http://{bad_wh_addr}/fail") }))).await;
    let _ = http_json(&app, "POST", &format!("/api/v1/chats/{cid}/messages"), Some(&alice_tok), Some(json!({ "text": "trigger 400 webhook" }))).await;

    let mut saw_error = false;
    for _ in 0..30 {
        let (_, wi) = http_bot_call(&app, "GET", "/bot/getWebhookInfo", Some(&bot_tok), None).await;
        if wi["result"]["last_error_message"].as_str().is_some_and(|s| s.contains("400")) {
            assert!(wi["result"]["last_error_date"].as_i64().unwrap_or(0) > 0);
            saw_error = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(saw_error, "getWebhookInfo must surface last_error_message & last_error_date");

    bad_wh_handle.abort();
    state.shutdown();
}
