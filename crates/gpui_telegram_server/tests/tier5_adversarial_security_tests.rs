//! Tier 5 white-box adversarial security regression tests for `gpui_telegram_server`.
//! Covers Unicode case-expansion panic guards (P1-6), Instant View tag-stripping XSS (P2-3),
//! server-admin redeem code enforcement (P0-6), QR pairing 2FA & zero-orphan invariants (P0-5),
//! and bounded remote media fetch protection (P2-1).

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::routing::get;
use axum::Router;
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::ServerDatabase;
use gpui_telegram_server::routes::bots_miniapps::{extract_clean_subject, synthesize_nl_blueprint};
use gpui_telegram_server::routes::link_preview::strip_tag_blocks;
use gpui_telegram_server::server::{build_router_with_state, AppState};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

fn make_inmem_server(allow_private_nets: bool, max_upload_bytes: usize) -> (Arc<AppState>, Router) {
    let db = ServerDatabase::open_in_memory().expect("in-memory db");
    let mut cfg = ServerConfig::default();
    cfg.ssrf_allow_private_nets = allow_private_nets;
    cfg.max_upload_bytes = max_upload_bytes;
    let state = Arc::new(AppState::with_db(cfg, Arc::new(db)));
    let app = build_router_with_state(Arc::clone(&state));
    (state, app)
}

async fn http_json(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let body_bytes = if let Some(b) = body {
        req = req.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&b).unwrap())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(req.body(body_bytes).unwrap()).await.unwrap();
    let st = resp.status();
    let raw = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw) }));
    (st, val)
}

async fn register_user(app: &Router, username: &str, first_name: &str) -> (u64, String) {
    let (st, v) = http_json(
        app,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword!123",
            "first_name": first_name,
            "device_name": "Tier5Unit",
        })),
    )
    .await;
    assert!(st.is_success(), "register {username} failed ({st}): {v}");
    (
        v["user_id"].as_u64().expect("user_id"),
        v["token"].as_str().expect("token").to_string(),
    )
}

#[test]
fn test_t5_p1_6_extract_clean_subject_unicode_case_expansion_no_panic() {
    // Turkish dotted capital 'İ' (U+0130: 2 UTF-8 bytes) expands to "i\u{0307}" (3 bytes) under .to_lowercase().
    // Previously this caused byte-offset OOB and non-char-boundary panics in extract_clean_subject.
    let hostile_inputs = [
        "İİİİ咖啡bot",
        "İİ咖啡机器人",
        "İİİİİİmini app",
        "İai机器人",
        "ẞẞẞ咖啡BOT",
        "İİİ助手机器人和点单小程序",
    ];
    for input in hostile_inputs {
        let subj = extract_clean_subject(input, "fallback_subject");
        assert!(!subj.is_empty(), "subject must never be empty for {input}");
        let bp = synthesize_nl_blueprint(input);
        assert!(!bp.bot_display_name.is_empty(), "blueprint must synthesize cleanly for {input}");
    }
    assert_eq!(extract_clean_subject("精品咖啡BOT", "fallback"), "精品咖啡");
    assert_eq!(extract_clean_subject("Rust News Mini App", "fallback"), "Rust News");
}

#[test]
fn test_t5_p2_3_strip_tag_blocks_prefix_colliding_tags_cannot_bypass_script_strip() {
    let html = "<article><scripture>Genesis 1:1</scripture><script>alert('XSS_PAYLOAD')</script><style>.x{color:red}</style><p>Safe body</p></article>";
    let stripped = strip_tag_blocks(html, &["script", "style", "noscript", "iframe", "svg"]);
    assert!(
        !stripped.to_ascii_lowercase().contains("<script>"),
        "script tag must be stripped even after <scripture>: {stripped}"
    );
    assert!(
        !stripped.contains("XSS_PAYLOAD"),
        "script payload must be removed: {stripped}"
    );
    assert!(
        !stripped.contains("color:red"),
        "style payload must be removed: {stripped}"
    );
    assert!(
        stripped.contains("Genesis 1:1") && stripped.contains("Safe body"),
        "non-script content must be preserved: {stripped}"
    );
    // Also test closing-tag prefix collision: <script>...</scripture>...</script>
    let tricky = "<script>evil_1</scripture>evil_2</script><p>ok</p>";
    let stripped2 = strip_tag_blocks(tricky, &["script"]);
    assert!(!stripped2.contains("evil_1") && !stripped2.contains("evil_2"), "nested closing collision must be stripped: {stripped2}");
    assert!(stripped2.contains("ok"), "trailing safe content preserved: {stripped2}");
}

#[tokio::test]
async fn test_t5_p0_6_redeem_code_requires_server_admin_and_blocks_regular_users() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (_eve_uid, eve_tok) = register_user(&app, "t5_regular_eve", "Eve").await;
    let (adm_uid, adm_tok) = register_user(&app, "t5_server_admin", "Admin").await;

    // Regular user MUST be forbidden from minting redeem codes
    let (st_eve, v_eve) = http_json(
        &app,
        "POST",
        "/api/admin/create-redeem-code",
        Some(&eve_tok),
        Some(json!({ "plan": "yearly", "code": "FREE_YEAR_EVE" })),
    )
    .await;
    assert_eq!(st_eve, StatusCode::FORBIDDEN, "regular user must get 403: {v_eve}");

    // Promote server admin (is_support=1) in DB -> allowed
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute(
                "UPDATE users SET is_support = 1 WHERE user_id = ?1",
                rusqlite::params![adm_uid as i64],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })
        .unwrap();

    let (st_adm, v_adm) = http_json(
        &app,
        "POST",
        "/api/admin/create-redeem-code",
        Some(&adm_tok),
        Some(json!({ "plan": "monthly", "code": "ADMIN_LEGIT_30D" })),
    )
    .await;
    assert_eq!(st_adm, StatusCode::OK, "server admin must succeed: {v_adm}");
    assert_eq!(v_adm["code"], "ADMIN_LEGIT_30D");
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_5_qr_pair_invalid_accept_creates_zero_orphaned_sessions_and_2fa_enforced() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (alice_uid, alice_tok) = register_user(&app, "t5_qr_alice", "Alice").await;
    let before_sessions = state
        .session_store
        .list_active_sessions_for_user(alice_uid)
        .unwrap()
        .len();

    // 1. Accepting a nonexistent QR token must return 400 and create ZERO orphaned sessions
    let (st_bad, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/accept",
        Some(&alice_tok),
        Some(json!({ "pair_token": "pair_invalid_nonexistent_token" })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);
    let after_bad_sessions = state
        .session_store
        .list_active_sessions_for_user(alice_uid)
        .unwrap()
        .len();
    assert_eq!(before_sessions, after_bad_sessions, "invalid pair_accept must not create orphaned sessions");

    // 2. Enable Cloud 2FA and verify pair_poll NEVER leaks a live token
    let (st_2fa, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/2fa/set",
        Some(&alice_tok),
        Some(json!({ "new_password": "Cloud2FA!Secret", "hint": "secret-hint" })),
    )
    .await;
    assert_eq!(st_2fa, StatusCode::OK);

    let (_, init) = http_json(&app, "POST", "/api/v1/auth/pair/init", None, Some(json!({}))).await;
    let ptok = init["pair_token"].as_str().unwrap();
    let (st_acc, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/accept",
        Some(&alice_tok),
        Some(json!({ "pair_token": ptok })),
    )
    .await;
    assert_eq!(st_acc, StatusCode::OK);

    let (st_poll, poll) = http_json(&app, "GET", &format!("/api/v1/auth/pair/poll/{ptok}"), None, None).await;
    assert_eq!(st_poll, StatusCode::OK);
    assert_eq!(poll["status"], "confirmed");
    assert_eq!(poll["requires_2fa"], true);
    assert!(poll.get("token").is_none() || poll["token"].is_null(), "2FA pair_poll must NEVER expose token: {poll}");
    assert!(poll.get("session").is_none() || poll["session"].is_null(), "2FA pair_poll must NEVER expose session: {poll}");
    assert_eq!(
        state.session_store.list_active_sessions_for_user(alice_uid).unwrap().len(),
        before_sessions,
        "no session may be minted before 2FA verification"
    );

    // 3. Wrong/missing password on pair_verify -> 401; correct password -> 200; replay -> 410; post-verify poll has no token
    let (st_v_no, _) = http_json(&app, "POST", "/api/v1/auth/pair/verify", None, Some(json!({ "pair_token": ptok }))).await;
    assert_eq!(st_v_no, StatusCode::UNAUTHORIZED);
    let (st_v_ok, pv) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/verify",
        None,
        Some(json!({ "pair_token": ptok, "cloud_password": "Cloud2FA!Secret" })),
    )
    .await;
    assert_eq!(st_v_ok, StatusCode::OK);
    let new_tok = pv["token"].as_str().expect("verified token");
    let (st_me, _) = http_json(&app, "GET", "/api/v1/users/me", Some(new_tok), None).await;
    assert_eq!(st_me, StatusCode::OK);
    let (st_replay, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/verify",
        None,
        Some(json!({ "pair_token": ptok, "cloud_password": "Cloud2FA!Secret" })),
    )
    .await;
    assert_eq!(st_replay, StatusCode::GONE);
    let (_, poll_after) = http_json(&app, "GET", &format!("/api/v1/auth/pair/poll/{ptok}"), None, None).await;
    assert!(poll_after.get("token").is_none() || poll_after["token"].is_null());
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p2_1_bot_remote_media_fetch_enforces_streaming_size_limit() {
    // Spawn local HTTP server serving a 64 KiB body while server max_upload_bytes is 8 KiB
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let big_app = Router::new().route(
        "/huge.bin",
        get(|| async { vec![b'X'; 64 * 1024] }),
    );
    let srv_task = tokio::spawn(async move {
        let _ = axum::serve(listener, big_app).await;
    });

    let (state, app) = make_inmem_server(true, 8 * 1024);
    let (_owner_uid, owner_tok) = register_user(&app, "t5_media_owner", "Owner").await;
    let (st_b, b_val) = http_json(
        &app,
        "POST",
        "/api/v1/bots",
        Some(&owner_tok),
        Some(json!({ "username": "t5_stream_bot", "display_name": "Stream Bot" })),
    )
    .await;
    assert!(st_b.is_success(), "create bot: {b_val}");
    let bot_uid = b_val["bot"]["bot_user_id"]
        .as_i64()
        .or_else(|| b_val["bot_user_id"].as_i64())
        .expect("bot_user_id");
    let bot_tok = b_val["bot_token"].as_str().expect("bot_token").to_string();
    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&owner_tok),
        Some(json!({ "chat_type": 2, "title": "StreamGroup", "member_ids": [bot_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();

    let (st_doc, doc_v) = http_json(
        &app,
        "POST",
        &format!("/bot/{bot_tok}/sendDocument"),
        None,
        Some(json!({ "chat_id": cid, "document": format!("http://{addr}/huge.bin") })),
    )
    .await;
    assert_eq!(st_doc, StatusCode::BAD_REQUEST, "oversized remote media must be rejected: {doc_v}");
    assert_eq!(doc_v["ok"], false);
    srv_task.abort();
    state.shutdown();
}
