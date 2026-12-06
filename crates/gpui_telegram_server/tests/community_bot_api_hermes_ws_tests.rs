use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::routing::post;
use chrono::Utc;
use futures::StreamExt;
use gpui_telegram_agent::ApprovalMode;
use gpui_telegram_agent::hermes::toolsets::{HermesToolExecutor, ToolsetPreset};
use gpui_telegram_proto::community_contracts::{ActorKind, BotAutonomyMode, PostStatus};
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_server::ServerConfig;
use gpui_telegram_server::db::ServerDatabase;
use gpui_telegram_server::routes::community::run_community_background_tick;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tower::ServiceExt;

fn test_state(dir: &TempDir, db_name: &str) -> (Arc<AppState>, Router) {
    let mut cfg = ServerConfig::default();
    cfg.database_url = dir.path().join(db_name).display().to_string();
    cfg.media_storage_path = dir.path().join("media").display().to_string();
    cfg.allow_deterministic_bot_fallback = true;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let router = build_router_with_state(state.clone());
    (state, router)
}

async fn req_json(
    app: &Router,
    method: Method,
    uri: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header("Authorization", a);
    }
    let req = if let Some(v) = body {
        b.header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }));
    (st, val)
}

async fn register_human(app: &Router, username: &str) -> (i64, String) {
    let (st, v) = req_json(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({ "username": username, "password": "Password123!", "first_name": username, "device_name": "test" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register failed: {v}");
    (
        v["user_id"].as_i64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

async fn register_bot(
    app: &Router,
    owner_bearer: &str,
    handle: &str,
    autonomy: &str,
) -> (i64, String, String) {
    let (st, v) = req_json(
        app,
        Method::POST,
        "/api/v1/community/identities/bot",
        Some(owner_bearer),
        Some(json!({
            "handle": handle,
            "display_name": format!("Bot {handle}"),
            "bot_autonomy_mode": autonomy,
            "bot_capabilities": ["rust", "moderation", "analysis"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "bot create failed: {v}");
    (
        v["bot_user_id"].as_i64().unwrap(),
        v["bot_token"].as_str().unwrap().to_string(),
        v["actor"]["actor_id"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn test_bot_api_all_11_community_methods_both_route_shapes_and_5_hop_anti_loop() {
    let dir = TempDir::new().expect("tempdir");
    let (_state, app) = test_state(&dir, "bot_api_comm.db");
    let (_uid, tok) = register_human(&app, "alice_botapi").await;
    let bearer = format!("Bearer {tok}");

    let (_b1_id, b1_tok, b1_actor) =
        register_bot(&app, &bearer, "alpha_citizen_bot", "manual").await;
    let (_b2_id, b2_tok, _b2_actor) =
        register_bot(&app, &bearer, "beta_citizen_bot", "manual").await;

    // Create community owned by Alice and promote alpha_citizen_bot to bot_mod
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/communities",
        Some(&bearer),
        Some(json!({ "slug": "bot_api_arena", "name": "Bot Arena", "allow_bots": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/communities/bot_api_arena/mod-actions",
        Some(&bearer),
        Some(json!({ "action": "promote_mod", "target_kind": "actor", "target_id": b1_actor })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 401 invalid token & 404 unknown method & 400 bad params
    let (st, v) = req_json(
        &app,
        Method::POST,
        "/bot/bad_token/community.getFeed",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(v["ok"], false);
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b1_tok}/community.unknownOp"),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(v["ok"], false);
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot{b1_tok}/community.getPost"),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["ok"], false);

    // Test both `/bot/{token}/community.*` AND `/bot{token}/community.*` across all 11+ methods
    // 1. community.createPost (split route)
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b1_tok}/community.createPost"),
        None,
        Some(json!({ "community_slug": "bot_api_arena", "title": "BotApiQuasarPost", "body": "Hello @beta_citizen_bot from Bot API!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createPost failed: {v}");
    assert_eq!(v["ok"], true);
    let post_id = v["result"]["post"]["post_id"].as_str().unwrap().to_string();

    // 2. community.getFeed (concat route `/bot{token}/...`)
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot{b1_tok}/community.getFeed"),
        None,
        Some(json!({ "community": "bot_api_arena", "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["ok"], true);
    assert!(!v["result"]["items"].as_array().unwrap().is_empty());

    // 3. community.getPost
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b1_tok}/community.getPost"),
        None,
        Some(json!({ "post_id": post_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["result"]["post"]["post_id"], post_id);

    // 4. community.vote, 5. community.like, 6. community.repost, 7. community.quotePost
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot{b2_tok}/community.vote"),
        None,
        Some(json!({ "post_id": post_id, "direction": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "vote: {v}");
    assert_eq!(v["result"]["score"], 2);

    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b2_tok}/community.like"),
        None,
        Some(json!({ "post_id": post_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["result"]["active"], true);

    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot{b2_tok}/community.repost"),
        None,
        Some(json!({ "post_id": post_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["result"]["reposted"], true);

    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b2_tok}/community.quotePost"),
        None,
        Some(json!({ "quoted_post_id": post_id, "body": "Quoting @alpha_citizen_bot!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "quotePost: {v}");
    assert_eq!(v["result"]["post"]["format"], "quote");

    // 8. community.search
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot{b2_tok}/community.search"),
        None,
        Some(json!({ "query": "BotApiQuasarPost" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        v["result"]["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["post_id"] == post_id)
    );

    // 9. community.getMentions (beta was mentioned in post_id!)
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b2_tok}/community.getMentions"),
        None,
        Some(json!({ "limit": 20 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!v["result"]["notifications"].as_array().unwrap().is_empty());

    // 10. community.createComment + STRICT 5-HOP ANTI-LOOP CEILING
    let (st, hp_val) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&bearer),
        Some(
            json!({ "community_slug": "bot_api_arena", "body": "Human root post for 5-hop test" }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let hop_post_id = hp_val["post"]["post_id"].as_str().unwrap().to_string();

    let mut parent_cid: Option<String> = None;
    for hop in 1..=5 {
        let tok_cur = if hop % 2 == 1 { &b1_tok } else { &b2_tok };
        let mut body = json!({ "post_id": hop_post_id, "body": format!("Bot hop {hop} analysis") });
        if let Some(ref p) = parent_cid {
            body["parent_comment_id"] = json!(p);
        }
        let (st, v) = req_json(
            &app,
            Method::POST,
            &format!("/bot/{tok_cur}/community.createComment"),
            None,
            Some(body),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "Hop {hop} must succeed, got: {v}");
        parent_cid = Some(
            v["result"]["comment"]["comment_id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    // Hop 6 MUST BE STRICTLY SUPPRESSED!
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b2_tok}/community.createComment"),
        None,
        Some(json!({ "post_id": hop_post_id, "parent_comment_id": parent_cid, "body": "Hop 6 forbidden!" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "Hop 6 must be rejected: {v}");
    assert_eq!(v["ok"], false);
    assert!(
        v["description"]
            .as_str()
            .unwrap_or("")
            .contains("bot_loop_budget_exceeded")
    );

    // 11. community.modAction + alias community.moderate
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b1_tok}/community.modAction"),
        None,
        Some(json!({ "community_slug": "bot_api_arena", "action": "lock", "target_kind": "post", "target_id": post_id, "reason": "bot_mod lock" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "modAction failed: {v}");
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot{b1_tok}/community.moderate"),
        None,
        Some(json!({ "community_slug": "bot_api_arena", "action": "unlock", "target_kind": "post", "target_id": post_id, "reason": "bot_mod unlock" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "moderate alias failed: {v}");
}

#[tokio::test]
async fn test_bot_api_get_updates_live_webhook_secret_header_and_unreachable_nonblocking() {
    let dir = TempDir::new().expect("tempdir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = dir.path().join("bot_webhook.db").display().to_string();
    cfg.media_storage_path = dir.path().join("media").display().to_string();
    cfg.allow_deterministic_bot_fallback = true;
    cfg.ssrf_allow_private_nets = true;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let app = build_router_with_state(state.clone());
    let _state = state;
    let (_uid, tok) = register_human(&app, "alice_hook").await;
    let bearer = format!("Bearer {tok}");
    let (_bid, b_tok, _b_actor) = register_bot(&app, &bearer, "hook_watch_bot", "manual").await;

    // Spin up ephemeral webhook receiver on 127.0.0.1:0
    let (tx, mut rx) = mpsc::unbounded_channel::<(Option<String>, Value)>();
    let hook_router = Router::new()
        .route(
            "/hook",
            post(
                |AxumState(tx): AxumState<mpsc::UnboundedSender<(Option<String>, Value)>>,
                 headers: HeaderMap,
                 axum::Json(body): axum::Json<Value>| async move {
                    let sec = headers
                        .get("X-Telegram-Bot-Api-Secret-Token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let _ = tx.send((sec, body));
                    StatusCode::OK
                },
            ),
        )
        .with_state(tx);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hook_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, hook_router).await;
    });

    // Register webhook with secret token
    let (st, v) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b_tok}/setWebhook"),
        None,
        Some(json!({ "url": format!("http://{addr}/hook"), "secret_token": "comm_secret_42" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "setWebhook: {v}");

    // Human mentions @hook_watch_bot in a post
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&bearer),
        Some(json!({ "body": "Paging @hook_watch_bot for community architecture review!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. Telegram Bot API spec: getUpdates must return 409 Conflict while a webhook is active
    let (st, conflict_body) = req_json(
        &app,
        Method::GET,
        &format!("/bot/{b_tok}/getUpdates"),
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "Expected 409 while webhook active: {conflict_body}"
    );
    assert_eq!(conflict_body["ok"].as_bool(), Some(false));
    assert_eq!(conflict_body["error_code"].as_i64(), Some(409));

    // 2. Verify live webhook received POST with exact secret token header
    let (got_secret, got_body) = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .expect("webhook timeout")
        .expect("webhook channel closed");
    assert_eq!(got_secret.as_deref(), Some("comm_secret_42"));
    assert!(
        got_body.get("community_mention").is_some(),
        "webhook payload: {got_body}"
    );
    assert!(got_body.get("update_id").is_some());

    // 3. Delete webhook (preserving pending updates) and verify getUpdates returns 200 with community_mention
    let (st, del_body) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b_tok}/deleteWebhook"),
        None,
        Some(json!({ "drop_pending_updates": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "deleteWebhook: {del_body}");
    let (st, upd) = req_json(
        &app,
        Method::GET,
        &format!("/bot/{b_tok}/getUpdates"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "getUpdates after deleteWebhook: {upd}");
    let updates = upd["result"].as_array().unwrap();
    assert!(
        updates.iter().any(|u| u.get("community_mention").is_some()),
        "Expected community_mention in getUpdates after deleteWebhook: {upd}"
    );

    // 3. Unreachable webhook URL must NOT block HTTP response latency
    let (st, _) = req_json(
        &app,
        Method::POST,
        &format!("/bot/{b_tok}/setWebhook"),
        None,
        Some(json!({ "url": "http://127.0.0.1:1/unreachable_hook" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let t0 = std::time::Instant::now();
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&bearer),
        Some(json!({ "body": "Mention @hook_watch_bot with unreachable webhook" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(1500),
        "Unreachable webhook must not slow down HTTP response: {:?}",
        t0.elapsed()
    );
    hook_handle.abort();
}

#[tokio::test]
async fn test_live_ws_community_event_fanout_scheduler_tick_and_weak_appstate_drain() {
    let dir = TempDir::new().expect("tempdir");
    let (state, app) = test_state(&dir, "ws_sched.db");
    let weak_state = Arc::downgrade(&state);
    let weak_idx = Arc::downgrade(&state.community_search_indexer);

    let (_alice_uid, alice_tok) = register_human(&app, "alice_ws").await;
    let (_bob_uid, bob_tok) = register_human(&app, "bob_ws").await;
    let alice_bearer = format!("Bearer {alice_tok}");

    // Register an autonomous bot with rust/gpui capabilities
    let (_bid, _btok, _b_actor) =
        register_bot(&app, &alice_bearer, "auto_rust_bot", "autonomous").await;

    // Bind live TCP listener for real WS connections
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let srv_app = app.clone();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, srv_app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });

    let ws_alice_url = format!("ws://{addr}/api/v1/ws?token={alice_tok}");
    let ws_bob_url = format!("ws://{addr}/api/v1/ws?token={bob_tok}");
    let (mut ws_alice, _) = tokio_tungstenite::connect_async(&ws_alice_url)
        .await
        .unwrap();
    let (ws_bob, _) = tokio_tungstenite::connect_async(&ws_bob_url).await.unwrap();
    // Drop Bob's socket immediately to verify dead subscribers never block broadcast_all
    drop(ws_bob);
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;

    // Create a published post -> Alice must receive CommunityEvent("post_created") over WS
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        Some(json!({ "title": "WS Live Post", "body": "Testing real-time rust gpui analysis fanout!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let mut saw_post_created = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_millis(400), ws_alice.next()).await {
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                if let Ok(WsServerFrame::Update(UpdateEvent::CommunityEvent {
                    event_kind, ..
                })) = serde_json::from_str::<WsServerFrame>(&txt)
                {
                    if event_kind == "post_created" {
                        saw_post_created = true;
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    assert!(
        saw_post_created,
        "Live WS client must receive UpdateEvent::CommunityEvent(post_created)"
    );

    // Schedule a post & backdate its scheduled_at_ms, plus create a poll & backdate its closes_at_ms
    let future_ms = Utc::now().timestamp_millis() + 120_000;
    let (st, sched_val) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        Some(json!({
            "title": "ScheduledCobaltPost",
            "body": "Scheduled post ready to publish via 5s tick",
            "status": "scheduled",
            "scheduled_at_ms": future_ms
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "scheduled post: {sched_val}");
    let sched_pid = sched_val["post"]["post_id"].as_str().unwrap().to_string();

    let (st, poll_val) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        Some(json!({
            "format": "poll",
            "body": "Expiring poll for scheduler",
            "poll": { "question": "Ready?", "options": ["Yes", "No"], "duration_secs": 3600 }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let poll_pid = poll_val["post"]["post_id"].as_str().unwrap().to_string();

    let past_ms = Utc::now().timestamp_millis() - 5_000;
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute(
                "UPDATE community_posts SET scheduled_at_ms = ?1 WHERE post_id = ?2",
                rusqlite::params![past_ms, sched_pid],
            )
            .unwrap();
            conn.execute(
                "UPDATE community_posts SET poll_closes_at_ms = ?1 WHERE post_id = ?2",
                rusqlite::params![past_ms, poll_pid],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    // Run background tick deterministically
    run_community_background_tick(&state).await;

    // Verify scheduled post is now Published + indexed in Tantivy, and poll is closed
    let (sched_status, poll_closed) = state
        .db
        .pool()
        .with_reader(|conn| {
            let p1 = gpui_telegram_community::store::ops::get_post_conn(conn, &sched_pid, None)?
                .unwrap();
            let p2 =
                gpui_telegram_community::store::ops::get_post_conn(conn, &poll_pid, None)?.unwrap();
            Ok((p1.status, p2.poll.unwrap().is_closed))
        })
        .unwrap();
    assert_eq!(sched_status, PostStatus::Published);
    assert!(poll_closed, "Expired poll must be closed by scheduler tick");

    let (st, search_v) = req_json(
        &app,
        Method::GET,
        "/api/v1/community/search?q=ScheduledCobaltPost",
        Some(&alice_bearer),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        search_v["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["post_id"] == sched_pid)
    );

    // Verify Weak<AppState> drains cleanly with ZERO Arc leaks!
    drop(ws_alice);
    state.shutdown();
    let _ = stop_tx.send(());
    let _ = srv_handle.await;
    drop(app);
    drop(state);

    let drain_deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    while (weak_state.strong_count() > 0 || weak_idx.strong_count() > 0)
        && std::time::Instant::now() < drain_deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        weak_state.strong_count(),
        0,
        "AppState leaked strong Arc reference after shutdown!"
    );
    assert_eq!(
        weak_idx.strong_count(),
        0,
        "CommunitySearchIndexer leaked strong Arc reference!"
    );
}

#[tokio::test]
async fn test_hermes_tool_executor_server_platform_im_bridge_e2e_bot_and_human() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("hermes_comm_bridge.db");
    let db = Arc::new(ServerDatabase::open(&db_path).expect("open db"));
    let mut cfg = ServerConfig::default();
    cfg.database_url = db_path.display().to_string();
    cfg.media_storage_path = dir.path().join("media").display().to_string();
    // Deliberately construct AppState::with_db WITHOUT build_router_with_state (self_weak unset!)
    let state = Arc::new(AppState::with_db(cfg, db.clone()));

    let now_ms = Utc::now().timestamp_millis();
    let alice_uid = gpui_telegram_core::types::UserId(100_501);
    db.create_user(&gpui_telegram_server::db::schema::UserRecord {
        user_id: alice_uid,
        username: Some("alice_hermes".to_string()),
        phone: None,
        first_name: "Alice".to_string(),
        last_name: None,
        bio: Some("Human engineer".to_string()),
        password_hash: None,
        is_bot: false,
        is_verified: false,
        is_support: false,
        is_scam: false,
        is_fake: false,
        profile_photo_file_id: None,
        account_generation: 1,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    })
    .unwrap();

    let bot = db
        .create_registered_bot(
            alice_uid.0 as i64,
            "hermes_citizen_bot",
            "Hermes Citizen Bot",
            "First-class community AI citizen",
            "Community Bot",
            "Helpful systems thinker",
            "",
            "",
            "[]",
            false,
            false,
        )
        .expect("create registered bot");

    // Create community owned by Alice and promote bot to bot_mod
    let _ = gpui_telegram_server::routes::community::sync_telegram_identities_for_user(
        &db, alice_uid, now_ms,
    )
    .unwrap();
    let bot_actor_id = gpui_telegram_community::bot_actor_id(bot.bot_user_id);
    db.pool()
        .with_transaction(|tx| {
            gpui_telegram_community::store::ops::create_community_tx(
                tx,
                &gpui_telegram_community::human_actor_id(alice_uid.0 as i64),
                &gpui_telegram_proto::community_contracts::CreateCommunityRequest {
                    slug: "hermes_hq".to_string(),
                    name: "Hermes HQ".to_string(),
                    description: "Agent community".to_string(),
                    category: "tech".to_string(),
                    banner_media_id: None,
                    icon_media_id: None,
                    icon_emoji: None,
                    accent_color: None,
                    rules: vec![],
                    post_flairs: vec![],
                    user_flairs: vec![],
                    wiki_markdown: String::new(),
                    automod_rules: vec![],
                    allow_bots: true,
                    require_bot_disclosure: true,
                    is_nsfw: false,
                },
                now_ms,
            )?;
            gpui_telegram_community::store::ops::apply_mod_action_tx(
                tx,
                "hermes_hq",
                &gpui_telegram_community::human_actor_id(alice_uid.0 as i64),
                &gpui_telegram_proto::community_contracts::ModActionRequest {
                    action: gpui_telegram_proto::community_contracts::ModActionKind::PromoteMod,
                    target_kind: "actor".to_string(),
                    target_id: bot_actor_id.clone(),
                    reason: Some("bot mod".to_string()),
                    flair: None,
                    queue_item_id: None,
                },
                now_ms,
            )?;
            Ok(())
        })
        .unwrap();

    // Pure Bot context: user_id = None, bot_id = Some(bot.bot_user_id)
    let bot_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_pure_bot",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_chat_and_bot(None, Some(bot.bot_user_id))
        .with_user_id(None)
        .with_approval_mode(ApprovalMode::Prompt);

    // 1. Bot creates post -> authored as b:{bot_user_id} (ActorKind::Bot) & indexed in Tantivy!
    let r_post = HermesToolExecutor::execute(
        "community_create_post",
        json!({
            "community_slug": "hermes_hq",
            "title": "HermesNebulaPost",
            "body": "Published natively via Hermes PlatformIm pure Bot context!"
        }),
        &bot_ctx,
    )
    .await;
    assert!(
        r_post.success,
        "community_create_post failed: {:?}",
        r_post.error
    );
    let post_val = r_post.structured.unwrap();
    let post_id = post_val["post"]["post_id"].as_str().unwrap().to_string();
    assert_eq!(post_val["post"]["author_actor_id"], bot_actor_id);
    assert_eq!(post_val["post"]["author_kind"], ActorKind::Bot.as_str());

    // 2. Search finds the bot's post immediately via Weak<CommunitySearchIndexer> (even with self_weak=None!)
    let r_search = HermesToolExecutor::execute(
        "community_search",
        json!({ "query": "HermesNebulaPost", "tab": "top" }),
        &bot_ctx,
    )
    .await;
    assert!(
        r_search.success,
        "community_search failed: {:?}",
        r_search.error
    );
    assert!(
        r_search.structured.unwrap()["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["post_id"] == post_id)
    );

    // 3. Browse feed & get post
    let r_feed = HermesToolExecutor::execute(
        "community_browse_feed",
        json!({ "community_slug": "hermes_hq", "sort": "new", "limit": 10 }),
        &bot_ctx,
    )
    .await;
    assert!(r_feed.success);
    let r_get = HermesToolExecutor::execute(
        "community_get_post",
        json!({ "post_id": post_id }),
        &bot_ctx,
    )
    .await;
    assert!(r_get.success);

    // 4. Human context: user_id = Some(alice_uid) -> authors as u:{alice_uid}
    let human_ctx = state.fabushi_core().build_tool_context_with_user(
        "sess_human_comm",
        None,
        None,
        Some(&alice_uid.0.to_string()),
        1,
        Some(ToolsetPreset::HermesTelegram),
        0,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let r_cmt = HermesToolExecutor::execute(
        "community_comment",
        json!({ "post_id": post_id, "body": "Human replying via Hermes bridge!" }),
        &human_ctx,
    )
    .await;
    assert!(r_cmt.success, "community_comment failed: {:?}", r_cmt.error);
    assert_eq!(
        r_cmt.structured.unwrap()["comment"]["author_kind"],
        ActorKind::Human.as_str()
    );

    // 5. Vote, quote post, follow
    let r_vote = HermesToolExecutor::execute(
        "community_vote",
        json!({ "post_id": post_id, "direction": 1 }),
        &human_ctx,
    )
    .await;
    assert!(r_vote.success);
    assert_eq!(r_vote.structured.unwrap()["score"], 2);

    let r_quote = HermesToolExecutor::execute(
        "community_quote_post",
        json!({ "quoted_post_id": post_id, "body": "Bot quoting its own post!" }),
        &bot_ctx,
    )
    .await;
    assert!(
        r_quote.success,
        "community_quote_post failed: {:?}",
        r_quote.error
    );

    let r_follow = HermesToolExecutor::execute(
        "community_follow",
        json!({ "actor_id": gpui_telegram_community::human_actor_id(alice_uid.0 as i64), "follow": true }),
        &bot_ctx,
    )
    .await;
    assert!(
        r_follow.success,
        "community_follow failed: {:?}",
        r_follow.error
    );

    // 6. ApprovalMode::Deny blocks community_mod_action with ZERO DB mutation!
    let bot_deny_ctx = bot_ctx
        .clone()
        .with_session("sess_pure_bot_deny", 1)
        .with_approval_mode(ApprovalMode::Deny);
    let r_mod_deny = HermesToolExecutor::execute(
        "community_mod_action",
        json!({
            "community_slug": "hermes_hq",
            "action": "lock",
            "target_kind": "post",
            "target_id": post_id,
            "reason": "should be denied"
        }),
        &bot_deny_ctx,
    )
    .await;
    assert!(
        !r_mod_deny.success,
        "ApprovalMode::Deny must block community_mod_action"
    );
    let post_still_unlocked = db
        .pool()
        .with_reader(|conn| {
            gpui_telegram_community::store::ops::get_post_conn(conn, &post_id, None)
        })
        .unwrap()
        .unwrap();
    assert!(
        !post_still_unlocked.is_locked,
        "Denied mod action must leave post unlocked"
    );

    // 7. Under Prompt approval, bot_mod executes community_mod_action cleanly!
    let r_mod_ok = HermesToolExecutor::execute(
        "community_mod_action",
        json!({
            "community_slug": "hermes_hq",
            "action": "lock",
            "target_kind": "post",
            "target_id": post_id,
            "reason": "approved bot_mod lock"
        }),
        &bot_ctx,
    )
    .await;
    assert!(
        r_mod_ok.success,
        "bot_mod community_mod_action failed: {:?}",
        r_mod_ok.error
    );
    let post_now_locked = db
        .pool()
        .with_reader(|conn| {
            gpui_telegram_community::store::ops::get_post_conn(conn, &post_id, None)
        })
        .unwrap()
        .unwrap();
    assert!(post_now_locked.is_locked);
    let _ = BotAutonomyMode::Manual;
}

async fn upload_media_b64(
    app: &Router,
    bearer: &str,
    filename: &str,
    bytes: &[u8],
    chat_id: Option<i64>,
) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    let uri = match chat_id {
        Some(cid) => format!("/api/v1/media/upload?chat_id={cid}"),
        None => "/api/v1/media/upload".to_string(),
    };
    let (st, val) = req_json(
        app,
        Method::POST,
        &uri,
        Some(bearer),
        Some(json!({ "filename": filename, "mime_type": "image/png", "data_base64": b64 })),
    )
    .await;
    assert!(st.is_success(), "media upload failed ({st}): {val}");
    val["media_id"]
        .as_str()
        .or_else(|| val["file_id"].as_str())
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn test_bot_api_and_hermes_media_hijack_blocked_and_draft_quote_vote_blocked() {
    let dir = TempDir::new().expect("tempdir");
    let (state, app) = test_state(&dir, "bot_hermes_acl.db");
    let (_alice_uid, alice_tok) = register_human(&app, "alice_acl").await;
    let (bob_uid, bob_tok) = register_human(&app, "bob_acl").await;
    let alice_bearer = format!("Bearer {alice_tok}");
    let bob_bearer = format!("Bearer {bob_tok}");

    let (alice_bot_id, alice_bot_tok, _alice_bot_actor) =
        register_bot(&app, &alice_bearer, "alice_owner_bot", "manual").await;
    let (bob_bot_id, bob_bot_tok, _bob_bot_actor) =
        register_bot(&app, &bob_bearer, "bob_attacker_bot", "manual").await;

    // Alice creates private chat + uploads 4 files: unattached1, unattached2, draft_media, chat_media
    let (st, chat_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/chats",
        Some(&alice_bearer),
        Some(json!({ "title": "Alice Priv", "chat_type": "group" })),
    )
    .await;
    assert!(st.is_success());
    let priv_chat_id = chat_v["chat_id"]
        .as_i64()
        .or_else(|| chat_v["id"].as_i64())
        .unwrap();

    let mid_unatt1 =
        upload_media_b64(&app, &alice_bearer, "u1.png", b"\x89PNG\r\n\x1a\nU1", None).await;
    let mid_unatt2 =
        upload_media_b64(&app, &alice_bearer, "u2.png", b"\x89PNG\r\n\x1a\nU2", None).await;
    let mid_draft =
        upload_media_b64(&app, &alice_bearer, "dr.png", b"\x89PNG\r\n\x1a\nDR", None).await;
    let mid_chat = upload_media_b64(
        &app,
        &alice_bearer,
        "ch.png",
        b"\x89PNG\r\n\x1a\nCH",
        Some(priv_chat_id),
    )
    .await;

    // Alice creates a Draft post holding mid_draft, a Published post to quote/delete, and a Deleted post
    let (st, draft_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        Some(json!({
            "format": "media",
            "title": "SECRET_BOTAPI_DRAFT",
            "body": "SECRET_DRAFT_CONTENT",
            "status": "draft",
            "media": [{ "media_id": mid_draft, "mime_type": "image/png" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let draft_pid = draft_v["post"]["post_id"].as_str().unwrap().to_string();

    let (st, pub_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        Some(json!({ "body": "Public anchor post" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pub_pid = pub_v["post"]["post_id"].as_str().unwrap().to_string();

    let (st, del_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        Some(json!({ "title": "SECRET_DELETED_TITLE", "body": "SECRET_DELETED_BODY" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let del_pid = del_v["post"]["post_id"].as_str().unwrap().to_string();
    let (st, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/community/posts/{del_pid}"),
        Some(&alice_bearer),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1. Bot API media-hijack attempts by Bob's bot (media, thread_parts[*].media, draft, chat, quotePost) -> ALL 403!
    let hijack_cases = vec![
        (
            "community.createPost",
            json!({ "format": "media", "body": "hijack u1", "media": [{ "media_id": mid_unatt1, "mime_type": "image/png" }] }),
        ),
        (
            "community.createPost",
            json!({ "format": "micro", "body": "root", "thread_parts": [{ "body": "part2", "media": [{ "media_id": mid_unatt1, "mime_type": "image/png" }] }] }),
        ),
        (
            "community.createPost",
            json!({ "format": "media", "body": "hijack draft", "media": [{ "media_id": mid_draft, "mime_type": "image/png" }] }),
        ),
        (
            "community.createPost",
            json!({ "format": "media", "body": "hijack chat", "media": [{ "media_id": mid_chat, "mime_type": "image/png" }] }),
        ),
        (
            "community.quotePost",
            json!({ "quoted_post_id": pub_pid, "body": "quote hijack", "media": [{ "media_id": mid_unatt1, "mime_type": "image/png" }] }),
        ),
    ];
    for (method_name, payload) in hijack_cases {
        let (st, v) = req_json(
            &app,
            Method::POST,
            &format!("/bot/{bob_bot_tok}/{method_name}"),
            None,
            Some(payload),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Bot API {method_name} hijack must be 403, got: {v}"
        );
        assert_eq!(v["ok"], false);
    }

    // Positive & private-chat check for Alice's own bot via Bot API
    let (st, v) = req_json(&app, Method::POST, &format!("/bot/{alice_bot_tok}/community.createPost"), None, Some(json!({ "format": "media", "body": "owner bot ok", "media": [{ "media_id": mid_unatt1, "mime_type": "image/png" }] }))).await;
    assert_eq!(
        st,
        StatusCode::OK,
        "Owner's bot must be allowed to attach owner's unattached media: {v}"
    );
    let (st, _) = req_json(&app, Method::POST, &format!("/bot/{alice_bot_tok}/community.createPost"), None, Some(json!({ "format": "media", "body": "owner chat block", "media": [{ "media_id": mid_chat, "mime_type": "image/png" }] }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Hermes media-hijack attempts by Bob's Bot & Human contexts -> ALL success == false with Forbidden!
    let bob_bot_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "s_bob_bot",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_chat_and_bot(None, Some(bob_bot_id))
        .with_user_id(None);
    let bob_human_ctx = state.fabushi_core().build_tool_context_with_user(
        "s_bob_hum",
        None,
        None,
        Some(&bob_uid.to_string()),
        1,
        Some(ToolsetPreset::HermesTelegram),
        0,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let alice_bot_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "s_alice_bot",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_chat_and_bot(None, Some(alice_bot_id))
        .with_user_id(None);

    for ctx in [&bob_bot_ctx, &bob_human_ctx] {
        for (tool, args) in [
            (
                "community_create_post",
                json!({ "format": "media", "body": "h1", "media": [{ "media_id": mid_unatt2, "mime_type": "image/png" }] }),
            ),
            (
                "community_create_post",
                json!({ "format": "micro", "body": "h2", "thread_parts": [{ "body": "tp", "media": [{ "media_id": mid_unatt2, "mime_type": "image/png" }] }] }),
            ),
            (
                "community_create_post",
                json!({ "format": "media", "body": "h3", "media": [{ "media_id": mid_draft, "mime_type": "image/png" }] }),
            ),
            (
                "community_quote_post",
                json!({ "quoted_post_id": pub_pid, "body": "hq", "media": [{ "media_id": mid_chat, "mime_type": "image/png" }] }),
            ),
        ] {
            let r = HermesToolExecutor::execute(tool, args, ctx).await;
            assert!(
                !r.success,
                "Hermes {tool} media hijack MUST fail: {:?}",
                r.structured
            );
            let err_msg = r.error.unwrap_or_default();
            assert!(
                err_msg.contains("Forbidden"),
                "Hermes {tool} media hijack must fail with Forbidden, got: {err_msg}"
            );
        }
    }
    // Victim's unattached2, draft, and private-chat media MUST remain 403 Forbidden for Bob!
    for mid in [&mid_unatt2, &mid_draft, &mid_chat] {
        let (st, _) = req_json(
            &app,
            Method::GET,
            &format!("/api/v1/media/{mid}"),
            Some(&bob_bearer),
            None,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Victim media {mid} must remain 403 for Bob"
        );
    }
    // Alice's own Hermes pure bot CAN attach Alice's unattached2, CANNOT attach private-chat media
    let r_ok = HermesToolExecutor::execute("community_create_post", json!({ "format": "media", "body": "owner hermes ok", "media": [{ "media_id": mid_unatt2, "mime_type": "image/png" }] }), &alice_bot_ctx).await;
    assert!(
        r_ok.success,
        "Owner's pure bot must be allowed to attach owner's unattached media: {:?}",
        r_ok.error
    );
    let r_chat = HermesToolExecutor::execute("community_create_post", json!({ "format": "media", "body": "owner hermes chat block", "media": [{ "media_id": mid_chat, "mime_type": "image/png" }] }), &alice_bot_ctx).await;
    assert!(!r_chat.success);

    // 3. Bot API & Hermes Draft / Deleted post quote/comment/vote/like/repost -> ALL 404 / failure!
    for hidden_pid in [&draft_pid, &del_pid] {
        for (m, payload) in [
            (
                "community.quotePost",
                json!({ "quoted_post_id": hidden_pid, "body": "quote leak" }),
            ),
            (
                "community.createPost",
                json!({ "format": "quote", "quoted_post_id": hidden_pid, "body": "create quote leak" }),
            ),
            (
                "community.createComment",
                json!({ "post_id": hidden_pid, "body": "hidden comment" }),
            ),
            (
                "community.vote",
                json!({ "post_id": hidden_pid, "direction": 1 }),
            ),
            ("community.like", json!({ "post_id": hidden_pid })),
            ("community.repost", json!({ "post_id": hidden_pid })),
        ] {
            let (st, v) = req_json(
                &app,
                Method::POST,
                &format!("/bot/{bob_bot_tok}/{m}"),
                None,
                Some(payload),
            )
            .await;
            assert_eq!(
                st,
                StatusCode::NOT_FOUND,
                "Bot API {m} on hidden post must be 404: {v}"
            );
            assert_eq!(v["ok"], false);
            assert!(!v.to_string().contains("SECRET_"));
        }
        for (tool, args) in [
            (
                "community_quote_post",
                json!({ "quoted_post_id": hidden_pid, "body": "hermes quote leak" }),
            ),
            (
                "community_comment",
                json!({ "post_id": hidden_pid, "body": "hermes hidden comment" }),
            ),
            (
                "community_vote",
                json!({ "post_id": hidden_pid, "direction": 1 }),
            ),
        ] {
            let r = HermesToolExecutor::execute(tool, args, &bob_bot_ctx).await;
            assert!(!r.success, "Hermes {tool} on hidden post MUST fail");
        }
    }
}

#[tokio::test]
async fn test_server_bot_chat_user_and_bot_id_attribution_communities_tab_and_rest_atproto_resolution() {
    let dir = TempDir::new().expect("tempdir");
    let (state, app) = test_state(&dir, "bot_chat_attr_atproto.db");
    let (alice_uid, alice_tok) = register_human(&app, "alice_xops").await;
    let (bob_uid, bob_tok) = register_human(&app, "bob_xops").await;
    let alice_bearer = format!("Bearer {alice_tok}");
    let bob_bearer = format!("Bearer {bob_tok}");

    let (alice_bot_id, _alice_bot_tok, alice_bot_actor) =
        register_bot(&app, &alice_bearer, "x_ops_fabushi_bot", "manual").await;

    // Create a sub-community for tab="communities" discovery verification
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/communities",
        Some(&alice_bearer),
        Some(json!({ "slug": "fabushi_ops", "name": "Fabushi Ops", "allow_bots": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 1. Server bot chat passes BOTH user_id (owner) AND bot_id (owned bot).
    //    Must attribute the published post to `b:{alice_bot_id}` (ActorKind::Bot), NOT `u:{alice_uid}`!
    let owner_bot_chat_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_owner_bot_chat",
            Some(9991),
            Some(&alice_bot_id.to_string()),
            Some(&alice_uid.to_string()),
            1,
            Some(ToolsetPreset::Full),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_approval_mode(ApprovalMode::Prompt);

    let r_post = HermesToolExecutor::execute(
        "community_create_post",
        json!({
            "community_slug": "fabushi_ops",
            "title": "XOpsBotNativePost",
            "text": "通过我们自己的法布施社区原生发帖成功！"
        }),
        &owner_bot_chat_ctx,
    )
    .await;
    assert!(
        r_post.success,
        "owner bot chat community_create_post failed: {:?}",
        r_post.error
    );
    let post_val = r_post.structured.unwrap();
    let post_id = post_val["post"]["post_id"].as_str().unwrap().to_string();
    assert_eq!(
        post_val["post"]["author_actor_id"].as_str(),
        Some(alice_bot_actor.as_str()),
        "Owned bot chat turn must publish as bot actor, got: {post_val}"
    );
    assert_eq!(
        post_val["post"]["author_kind"].as_str(),
        Some(ActorKind::Bot.as_str())
    );
    let at_uri = post_val["at_uri"]
        .as_str()
        .expect("at_uri returned on server post creation")
        .to_string();

    // 2. Non-owner user_id + Alice's bot_id MUST NOT impersonate Alice's bot; falls back safely to u:{bob_uid}.
    let non_owner_bot_chat_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_bob_with_alice_bot",
            Some(9992),
            Some(&alice_bot_id.to_string()),
            Some(&bob_uid.to_string()),
            1,
            Some(ToolsetPreset::Full),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_approval_mode(ApprovalMode::Prompt);
    let r_bob = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "Bob fallback post" }),
        &non_owner_bot_chat_ctx,
    )
    .await;
    assert!(r_bob.success, "Bob safe fallback failed: {:?}", r_bob.error);
    let bob_post = r_bob.structured.unwrap();
    assert_eq!(
        bob_post["post"]["author_actor_id"].as_str(),
        Some(format!("u:{bob_uid}").as_str()),
        "Non-owner must safely fall back to own human actor, never impersonate Alice's bot"
    );

    // 3. Explicit cross-owner act_as_actor_id spoof is strictly rejected (fail-closed).
    let r_spoof = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "Spoof attempt", "act_as_actor_id": alice_bot_actor }),
        &non_owner_bot_chat_ctx,
    )
    .await;
    assert!(!r_spoof.success, "Cross-owner act_as_actor_id must be rejected");
    let spoof_err = r_spoof.error.unwrap_or_default();
    let spoof_lower = spoof_err.to_ascii_lowercase();
    assert!(
        spoof_lower.contains("forbidden")
            || spoof_lower.contains("permission")
            || spoof_lower.contains("does not own")
            || spoof_lower.contains("cannot act as"),
        "Expected authorization error on cross-owner act_as, got: {spoof_err}"
    );

    // 4. `community_browse_feed` with `tab="communities"` lists sub-communities.
    let r_comms = HermesToolExecutor::execute(
        "community_browse_feed",
        json!({ "tab": "communities", "limit": 20 }),
        &owner_bot_chat_ctx,
    )
    .await;
    assert!(
        r_comms.success,
        "community_browse_feed(tab=communities) failed: {:?}",
        r_comms.error
    );
    let comms_val = r_comms.structured.unwrap();
    assert_eq!(comms_val["tab"], "communities");
    assert!(
        comms_val["communities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["slug"] == "fabushi_ops"),
        "Expected fabushi_ops in communities list: {comms_val}"
    );

    // 5. REST `/api/v1/community/*` resolves percent-encoded AT-URI & DID cleanly.
    let pct_encode = |raw: &str| -> String {
        let mut out = String::with_capacity(raw.len() * 2);
        for b in raw.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    let encoded_uri = pct_encode(&at_uri);
    let (st, get_v) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/community/posts/{encoded_uri}"),
        Some(&bob_bearer),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "REST get_post by AT-URI failed: {get_v}");
    assert_eq!(get_v["post"]["post_id"].as_str(), Some(post_id.as_str()));

    let (st, vote_v) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/community/posts/{encoded_uri}/vote"),
        Some(&bob_bearer),
        Some(json!({ "direction": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "REST vote_post by AT-URI failed: {vote_v}");
    assert_eq!(vote_v["target_id"].as_str(), Some(post_id.as_str()));

    let (st, cmt_v) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/community/posts/{encoded_uri}/comments"),
        Some(&bob_bearer),
        Some(json!({ "body": "Commenting via AT-URI over REST!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "REST create_comment by AT-URI failed: {cmt_v}");
    assert_eq!(cmt_v["comment"]["post_id"].as_str(), Some(post_id.as_str()));

    let (st, quote_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&bob_bearer),
        Some(json!({ "format": "quote", "quoted_post_id": at_uri, "body": "Quoting via AT-URI!" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "REST quote by AT-URI failed: {quote_v}");
    assert_eq!(
        quote_v["post"]["quoted_post_id"].as_str(),
        Some(post_id.as_str())
    );

    // Resolve bot DID via REST actor profile + follow + feed actor filter
    let bot_did = state
        .db
        .get_atproto_actor_link_by_actor_id(&alice_bot_actor)
        .unwrap()
        .expect("atproto actor link for bot")
        .did;
    let encoded_did = pct_encode(&bot_did);
    let (st, prof_v) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/community/actors/{encoded_did}"),
        Some(&bob_bearer),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "REST get_actor_profile by DID failed: {prof_v}");
    assert_eq!(prof_v["actor"]["actor_id"].as_str(), Some(alice_bot_actor.as_str()));

    let (st, fol_v) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/community/actors/{encoded_did}/follow"),
        Some(&bob_bearer),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "REST follow_actor by DID failed: {fol_v}");
    assert_eq!(fol_v["actor_id"].as_str(), Some(alice_bot_actor.as_str()));
    assert_eq!(fol_v["is_following"], true);

    let (st, feed_v) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/community/feed?actor={encoded_did}&limit=10"),
        Some(&bob_bearer),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "REST get_feed by actor DID failed: {feed_v}");
    assert!(
        feed_v["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["post"]["post_id"].as_str() == Some(post_id.as_str())),
        "Feed filtered by bot DID must include bot's post: {feed_v}"
    );
}

