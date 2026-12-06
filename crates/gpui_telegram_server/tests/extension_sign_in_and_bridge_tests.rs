use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bot_browser::{
    EXTENSION_CLIENT_KIND, EXTENSION_MAX_WIRE_FRAME_BYTES, EXTENSION_PROTOCOL_VERSION,
    ExtAuthProof, ExtBrowserCommand, ExtResultFacts, ExtTabInfo, ExtWireFrame,
    ExtensionMemberStatus,
};
use futures::{SinkExt, StreamExt};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::contracts::AuthResponse;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::schema::UserRecord;
use gpui_telegram_server::routes::extension_sign_in::{
    AnswerExtensionSignInResponse, ClearSnoozeResponse, DenyExtensionSignInResponse,
    ListExtensionSignInRequestsResponse, PollExtensionSignInResponse,
    StartExtensionSignInResponse,
};
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;

const TEST_EXT_ID: &str = "abcdefghijklmnopabcdefghijklmnop";

fn new_test_state() -> Arc<AppState> {
    let mut cfg = ServerConfig::default();
    cfg.rate_limit_rps = 0;
    cfg.rate_limit_burst = 0;
    Arc::new(AppState::new(cfg))
}

fn seed_user_with_email(state: &AppState, user_id: u64, username: &str, email: &str) -> (UserId, String) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let uid = UserId(user_id);
    state.db.create_user(&UserRecord {
        user_id: uid,
        username: Some(username.to_string()),
        phone: None,
        first_name: username.to_string(),
        last_name: None,
        bio: None,
        password_hash: Some("hash".to_string()),
        is_bot: false,
        is_verified: true,
        is_support: false,
        is_scam: false,
        is_fake: false,
        profile_photo_file_id: None,
        account_generation: 1,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    }).expect("create user");
    state.db.set_user_email_verified(uid, email).expect("set verified email");
    let (_, token) = state.session_store
        .issue_session(user_id, "desktop-main", "gpui_desktop", "1.0.0", 1, 3600)
        .expect("issue desktop session");
    (uid, token)
}

fn pkce_pair(seed: &str) -> (String, String) {
    let verifier = format!("fabushi_pkce_verifier_{seed}_0123456789abcdef0123456789");
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

async fn send_json(
    app: &axum::Router,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    peer_ip: Option<SocketAddr>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req_body = if let Some(val) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&val).unwrap())
    } else {
        Body::empty()
    };
    let mut req = builder.body(req_body).unwrap();
    if let Some(addr) = peer_ip {
        req.extensions_mut().insert(ConnectInfo(addr));
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let json_val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json_val)
}

async fn spawn_test_server(state: Arc<AppState>) -> SocketAddr {
    let router = build_router_with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    addr
}

fn ws_req_with_origin(url: &str, origin: Option<&str>) -> tokio_tungstenite::tungstenite::http::Request<()> {
    let mut req = url.into_client_request().unwrap();
    if let Some(o) = origin {
        req.headers_mut().insert(header::ORIGIN, o.parse().unwrap());
    }
    req
}

async fn next_wire_frame(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) -> ExtWireFrame {
    let msg = tokio::time::timeout(Duration::from_secs(3), ws.next()).await.unwrap().unwrap().unwrap();
    match msg {
        WsMsg::Text(t) => ExtWireFrame::parse_bounded(&t).unwrap(),
        other => panic!("expected text wire frame, got {other:?}"),
    }
}

#[tokio::test]
async fn test_extension_sign_in_happy_path_pkce_s256_and_session_auth() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user_with_email(&state, 100_101, "alice", "alice@example.com");
    let (_, bob_tok) = seed_user_with_email(&state, 100_102, "bob", "bob@example.com");
    let app = build_router_with_state(Arc::clone(&state));
    let (verifier, challenge) = pkce_pair("happy");

    let (st, _, v) = send_json(
        &app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None,
        Some(json!({
            "email": "  ALICE@Example.COM ",
            "extension_id": TEST_EXT_ID,
            "client_challenge": challenge,
            "platform": "Chrome on macOS"
        })),
    ).await;
    assert_eq!(st, StatusCode::OK, "start failed: {v}");
    let start: StartExtensionSignInResponse = serde_json::from_value(v).unwrap();
    assert!((10..=99).contains(&start.number));
    assert_eq!(start.poll_interval_ms, 2000);

    // Plaintext poll_token must NEVER be stored in SQLite.
    let raw_tok_hits: i64 = state.db.pool().with_reader(|c| {
        Ok(c.query_row("SELECT COUNT(*) FROM extension_sign_in_requests WHERE poll_token_hash = ?1", [&start.poll_token], |r| r.get(0)).unwrap())
    }).unwrap();
    assert_eq!(raw_tok_hits, 0);

    // Poll before approval -> pending.
    let (st, _, pv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": start.poll_token }))).await;
    assert_eq!(st, StatusCode::OK);
    let poll: PollExtensionSignInResponse = serde_json::from_value(pv).unwrap();
    assert_eq!(poll.status, "pending");
    assert!(poll.code.is_none());

    // Cross-user isolation: Bob sees nothing; Alice sees 3 distinct shuffled choices containing start.number.
    let (_, _, bv) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&bob_tok), None, None).await;
    assert!(serde_json::from_value::<ListExtensionSignInRequestsResponse>(bv).unwrap().requests.is_empty());

    let (st, _, av) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    assert_eq!(st, StatusCode::OK);
    let alice_reqs: ListExtensionSignInRequestsResponse = serde_json::from_value(av).unwrap();
    assert_eq!(alice_reqs.requests.len(), 1);
    let req_item = &alice_reqs.requests[0];
    assert_eq!(req_item.platform.as_deref(), Some("Chrome on macOS"));
    assert!(req_item.choices.contains(&start.number));
    assert_ne!(req_item.choices[0], req_item.choices[1]);
    assert_ne!(req_item.choices[1], req_item.choices[2]);
    assert_ne!(req_item.choices[0], req_item.choices[2]);

    // Bob cannot answer Alice's request; Alice approves with correct number.
    let (st, _, _) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{}/answer", req_item.id), Some(&bob_tok), None, Some(json!({ "number": start.number }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, ansv) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{}/answer", req_item.id), Some(&alice_tok), None, Some(json!({ "number": start.number }))).await;
    assert_eq!(st, StatusCode::OK);
    let ans: AnswerExtensionSignInResponse = serde_json::from_value(ansv).unwrap();
    assert!(ans.ok && ans.status == "approved");

    // First poll atomically emits one-time code; second poll omits code; plaintext code never stored.
    let (_, _, p1v) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": start.poll_token }))).await;
    let p1: PollExtensionSignInResponse = serde_json::from_value(p1v).unwrap();
    assert_eq!(p1.status, "approved");
    let code = p1.code.expect("first poll must return one-time code");
    let raw_code_hits: i64 = state.db.pool().with_reader(|c| {
        Ok(c.query_row("SELECT COUNT(*) FROM extension_sign_in_requests WHERE exchange_code_hash = ?1", [&code], |r| r.get(0)).unwrap())
    }).unwrap();
    assert_eq!(raw_code_hits, 0);

    let (_, _, p2v) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": start.poll_token }))).await;
    let p2: PollExtensionSignInResponse = serde_json::from_value(p2v).unwrap();
    assert_eq!(p2.status, "approved");
    assert!(p2.code.is_none());

    // Wrong verifier or wrong extension_id rejected with 401; valid PKCE exchange succeeds once.
    let (bad_verifier, _) = pkce_pair("wrong");
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/exchange", None, None, Some(json!({ "code": code, "code_verifier": bad_verifier, "extension_id": TEST_EXT_ID }))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/exchange", None, None, Some(json!({ "code": code, "code_verifier": verifier, "extension_id": "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz" }))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, exv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/exchange", None, None, Some(json!({ "code": code, "code_verifier": verifier, "extension_id": TEST_EXT_ID }))).await;
    assert_eq!(st, StatusCode::OK, "exchange failed: {exv}");
    let auth: AuthResponse = serde_json::from_value(exv).unwrap();
    assert_eq!(auth.user_id, alice_id.raw());

    // Replay same code fails with 401; issued token authenticates protected routes.
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/exchange", None, None, Some(json!({ "code": code, "code_verifier": verifier, "extension_id": TEST_EXT_ID }))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, sv) = send_json(&app, "GET", "/api/v1/fabushi/browser/extension/status", Some(&auth.token), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(serde_json::from_value::<ExtensionMemberStatus>(sv).unwrap().member_id, alice_id.raw().to_string());
}

#[tokio::test]
async fn test_extension_sign_in_wrong_number_blocks_and_superseding_invalidates_prior() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user_with_email(&state, 100_201, "alice2", "alice2@example.com");
    let app = build_router_with_state(Arc::clone(&state));

    let (_, chal1) = pkce_pair("first");
    let (_, _, v1) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice2@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal1 }))).await;
    let s1: StartExtensionSignInResponse = serde_json::from_value(v1).unwrap();

    let (_, chal2) = pkce_pair("second");
    let (_, _, v2) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice2@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal2 }))).await;
    let s2: StartExtensionSignInResponse = serde_json::from_value(v2).unwrap();

    // Prior pending request was invalidated.
    let (_, _, p1v) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": s1.poll_token }))).await;
    assert_eq!(serde_json::from_value::<PollExtensionSignInResponse>(p1v).unwrap().status, "expired");

    let (_, _, rv) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    let reqs: ListExtensionSignInRequestsResponse = serde_json::from_value(rv).unwrap();
    assert_eq!(reqs.requests.len(), 1);
    let item = &reqs.requests[0];
    let wrong_num = *item.choices.iter().find(|&&c| c != s2.number).unwrap();

    // Wrong answer immediately marks blocked and prevents retry.
    let (st, _, ansv) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{}/answer", item.id), Some(&alice_tok), None, Some(json!({ "number": wrong_num }))).await;
    assert_eq!(st, StatusCode::OK);
    let ans: AnswerExtensionSignInResponse = serde_json::from_value(ansv).unwrap();
    assert!(!ans.ok && ans.status == "blocked");

    let (st, _, _) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{}/answer", item.id), Some(&alice_tok), None, Some(json!({ "number": s2.number }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (_, _, p2v) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": s2.poll_token }))).await;
    assert_eq!(serde_json::from_value::<PollExtensionSignInResponse>(p2v).unwrap().status, "blocked");
}

#[tokio::test]
async fn test_extension_sign_in_anti_enumeration_snooze_and_hourly_hidden_cap() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user_with_email(&state, 100_301, "alice3", "alice3@example.com");
    let app = build_router_with_state(Arc::clone(&state));
    let (_, chal) = pkce_pair("antienum");

    // 1. Non-existent email returns identical 200 shape and stays pending.
    let (st, _, gv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "ghost@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::OK);
    let ghost: StartExtensionSignInResponse = serde_json::from_value(gv).unwrap();
    let (_, _, gpv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": ghost.poll_token }))).await;
    assert_eq!(serde_json::from_value::<PollExtensionSignInResponse>(gpv).unwrap().status, "pending");

    // 2. Deny with 8h snooze -> subsequent request is hidden until DELETE /snooze.
    let (_, _, sv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice3@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    let s_first: StartExtensionSignInResponse = serde_json::from_value(sv).unwrap();
    let (_, _, rv) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    let req_id = serde_json::from_value::<ListExtensionSignInRequestsResponse>(rv).unwrap().requests[0].id.clone();

    let (st, _, dv) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{req_id}/deny"), Some(&alice_tok), None, Some(json!({ "snooze": "8h" }))).await;
    assert_eq!(st, StatusCode::OK);
    let deny: DenyExtensionSignInResponse = serde_json::from_value(dv).unwrap();
    assert!(deny.status == "denied" && deny.snoozed_until.is_some());

    let (_, _, pdv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": s_first.poll_token }))).await;
    assert_eq!(serde_json::from_value::<PollExtensionSignInResponse>(pdv).unwrap().status, "denied");

    let (st, _, hv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice3@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::OK);
    let hidden: StartExtensionSignInResponse = serde_json::from_value(hv).unwrap();
    let (_, _, lv) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    let list: ListExtensionSignInRequestsResponse = serde_json::from_value(lv).unwrap();
    assert!(list.requests.is_empty() && list.snoozed_until.is_some());
    let (_, _, phv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": hidden.poll_token }))).await;
    assert_eq!(serde_json::from_value::<PollExtensionSignInResponse>(phv).unwrap().status, "pending");

    let (st, _, cv) = send_json(&app, "DELETE", "/api/v1/fabushi/extension-sign-in/snooze", Some(&alice_tok), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(serde_json::from_value::<ClearSnoozeResponse>(cv).unwrap().snoozed_until.is_none());

    // 3. Account past 10 shown/hr receives hidden 200 (never 429 oracle) and stays invisible on Desktop.
    let now_ms = chrono::Utc::now().timestamp_millis();
    state.db.pool().with_writer(|c| {
        for i in 0..10 {
            c.execute(
                "INSERT INTO extension_sign_in_requests (
                    id, user_id, email_hash, extension_id, client_challenge, platform,
                    poll_token_hash, verification_number, choices_json, status, created_at_ms, expires_at_ms
                 ) VALUES (?1, ?2, 'eh', ?3, ?4, NULL, ?5, 42, '[42,11,22]', 'expired', ?6, ?7)",
                rusqlite::params![format!("seed_1h_{i}"), alice_id.raw() as i64, TEST_EXT_ID, chal, format!("seed_h_{i}"), now_ms - 10_000, now_ms + 60_000],
            ).unwrap();
        }
        Ok(())
    }).unwrap();
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice3@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, _, lv2) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    assert!(serde_json::from_value::<ListExtensionSignInRequestsResponse>(lv2).unwrap().requests.is_empty());
}

#[tokio::test]
async fn test_extension_sign_in_rate_limits_and_expiry() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user_with_email(&state, 100_401, "alice4", "alice4@example.com");
    let app = build_router_with_state(Arc::clone(&state));
    let (_, chal) = pkce_pair("ratelimit");
    let ip1: SocketAddr = "198.51.100.10:40000".parse().unwrap();

    // Per-email 5/15m -> 6th returns 429 + Retry-After.
    for _ in 0..5 {
        let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, Some(ip1), Some(json!({ "email": "limit_a@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, hdrs, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, Some(ip1), Some(json!({ "email": "limit_a@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(hdrs.contains_key(header::RETRY_AFTER));

    // Per-IP 10/15m -> 5 more on distinct emails succeed, 11th returns 429 + Retry-After.
    for i in 0..5 {
        let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, Some(ip1), Some(json!({ "email": format!("other_{i}@example.com"), "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, hdrs, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, Some(ip1), Some(json!({ "email": "eleventh@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(hdrs.contains_key(header::RETRY_AFTER));

    // Per-user answer 30/15m -> 31st returns 429 + Retry-After.
    for i in 0..30 {
        let (st, _, _) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/missing_{i}/answer"), Some(&alice_tok), None, Some(json!({ "number": 42 }))).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }
    let (st, hdrs, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/requests/missing_31/answer", Some(&alice_tok), None, Some(json!({ "number": 42 }))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(hdrs.contains_key(header::RETRY_AFTER));

    // Expired request transitions to expired on poll.
    let ip2: SocketAddr = "198.51.100.20:40000".parse().unwrap();
    let (_, _, ev) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, Some(ip2), Some(json!({ "email": "alice4@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    let exp_start: StartExtensionSignInResponse = serde_json::from_value(ev).unwrap();
    state.db.pool().with_writer(|c| {
        c.execute("UPDATE extension_sign_in_requests SET expires_at_ms = 1 WHERE status = 'pending'", []).unwrap();
        Ok(())
    }).unwrap();
    let (_, _, epv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": exp_start.poll_token }))).await;
    assert_eq!(serde_json::from_value::<PollExtensionSignInResponse>(epv).unwrap().status, "expired");
}

#[tokio::test]
async fn test_extension_bridge_ws_security_rejections() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user_with_email(&state, 100_501, "alice5", "alice5@example.com");
    let addr = spawn_test_server(Arc::clone(&state)).await;
    let ext_origin = format!("chrome-extension://{TEST_EXT_ID}");

    // 1. Query-string token MUST be rejected with 400.
    let err = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge?token={alice_tok}"), Some(&ext_origin))).await.expect_err("query token");
    assert!(err.to_string().contains("400"), "got {err}");

    // 2. Missing Origin and evil web Origin MUST be rejected with 403.
    let err = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge"), None)).await.expect_err("missing origin");
    assert!(err.to_string().contains("403"), "got {err}");
    let err = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge"), Some("https://evil.example"))).await.expect_err("evil origin");
    assert!(err.to_string().contains("403"), "got {err}");

    // 3. Invalid Bearer token -> AuthError("invalid_auth").
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge"), Some(&ext_origin))).await.unwrap();
    assert!(matches!(next_wire_frame(&mut ws).await, ExtWireFrame::AuthChallenge { protocol_version: 1, .. }));
    let bad_hello = ExtWireFrame::AuthHello {
        extension_id: TEST_EXT_ID.into(),
        extension_version: "1.0.0".into(),
        device_id: "dev-1".into(),
        protocol_version: EXTENSION_PROTOCOL_VERSION,
        capabilities: vec!["atomic_commands_v1".into()],
        client_kind: EXTENSION_CLIENT_KIND.into(),
        auth: ExtAuthProof::Bearer { token: "sess_fake.invalid".into() },
    };
    ws.send(WsMsg::Text(bad_hello.to_json_bounded().unwrap().into())).await.unwrap();
    assert!(matches!(next_wire_frame(&mut ws).await, ExtWireFrame::AuthError { ref code, .. } if code == "invalid_auth"));

    // 4. Origin extension_id mismatch -> AuthError("origin_identity_mismatch").
    let (mut ws2, _) = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge"), Some(&ext_origin))).await.unwrap();
    let _ = next_wire_frame(&mut ws2).await;
    let spoof = ExtWireFrame::AuthHello {
        extension_id: "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".into(),
        extension_version: "1.0.0".into(),
        device_id: "dev-1".into(),
        protocol_version: EXTENSION_PROTOCOL_VERSION,
        capabilities: vec![],
        client_kind: EXTENSION_CLIENT_KIND.into(),
        auth: ExtAuthProof::Bearer { token: alice_tok },
    };
    ws2.send(WsMsg::Text(spoof.to_json_bounded().unwrap().into())).await.unwrap();
    assert!(matches!(next_wire_frame(&mut ws2).await, ExtWireFrame::AuthError { ref code, .. } if code == "origin_identity_mismatch"));
}

#[tokio::test]
async fn test_extension_bridge_e2e_relay_isolation_ssrf_emergency_stop_and_size_cap() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user_with_email(&state, 100_601, "alice6", "alice6@example.com");
    let (_, bob_tok) = seed_user_with_email(&state, 100_602, "bob6", "bob6@example.com");
    let addr = spawn_test_server(Arc::clone(&state)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let ext_origin = format!("chrome-extension://{TEST_EXT_ID}");

    // Connect Alice's extension via WS first-frame Bearer handshake.
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge"), Some(&ext_origin))).await.unwrap();
    assert!(matches!(next_wire_frame(&mut ws).await, ExtWireFrame::AuthChallenge { .. }));
    let hello = ExtWireFrame::AuthHello {
        extension_id: TEST_EXT_ID.into(),
        extension_version: "1.0.0".into(),
        device_id: "chrome-macbook-1".into(),
        protocol_version: EXTENSION_PROTOCOL_VERSION,
        capabilities: vec!["atomic_commands_v1".into()],
        client_kind: EXTENSION_CLIENT_KIND.into(),
        auth: ExtAuthProof::Bearer { token: alice_tok.clone() },
    };
    ws.send(WsMsg::Text(hello.to_json_bounded().unwrap().into())).await.unwrap();
    let alice_session_id = match next_wire_frame(&mut ws).await {
        ExtWireFrame::AuthOk { session_id, .. } => session_id,
        other => panic!("expected AuthOk, got {other:?}"),
    };

    // Presence: dirty URL sanitized; non-http(s) tabs dropped.
    let presence = ExtWireFrame::Presence {
        share_enabled: true,
        tabs: vec![
            ExtTabInfo {
                tab_id: 42, window_id: Some(1), active: true, pinned: false, incognito: false, group_id: None,
                url: "https://user:secret@docs.example.com/guide?token=leaked#frag".into(),
                title: "Docs".into(),
            },
            ExtTabInfo {
                tab_id: 99, window_id: Some(1), active: false, pinned: false, incognito: false, group_id: None,
                url: "chrome://settings".into(), title: "Settings".into(),
            },
            ExtTabInfo {
                tab_id: 100, window_id: Some(1), active: false, pinned: false, incognito: false, group_id: None,
                url: "file:///etc/passwd".into(), title: "Secrets".into(),
            },
        ],
        active_tab_id: Some(42),
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
    };
    ws.send(WsMsg::Text(presence.to_json_bounded().unwrap().into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let alice_status: ExtensionMemberStatus = client.get(format!("{base}/api/v1/fabushi/browser/extension/status")).bearer_auth(&alice_tok).send().await.unwrap().json().await.unwrap();
    assert!(alice_status.connected && alice_status.sessions.len() == 1 && alice_status.shared_tabs.len() == 1);
    assert_eq!(alice_status.shared_tabs[0].tab.url, "https://docs.example.com/guide");
    let alice_ntid = alice_status.shared_tabs[0].namespaced_tab_id.clone();

    // Bob sees zero sessions/tabs and receives 403 when targeting Alice's session or tab.
    let bob_status: ExtensionMemberStatus = client.get(format!("{base}/api/v1/fabushi/browser/extension/status")).bearer_auth(&bob_tok).send().await.unwrap().json().await.unwrap();
    assert!(!bob_status.connected && bob_status.sessions.is_empty() && bob_status.shared_tabs.is_empty());

    let r1 = client.post(format!("{base}/api/v1/fabushi/browser/extension/exec")).bearer_auth(&bob_tok).json(&json!({ "session_id": alice_session_id, "command": { "op": "health" } })).send().await.unwrap();
    assert_eq!(r1.status(), StatusCode::FORBIDDEN);
    let r2 = client.post(format!("{base}/api/v1/fabushi/browser/extension/exec")).bearer_auth(&bob_tok).json(&json!({ "namespaced_tab_id": alice_ntid, "command": { "op": "snapshot", "tab_id": 42 } })).send().await.unwrap();
    assert_eq!(r2.status(), StatusCode::FORBIDDEN);

    // SSRF / dangerous URLs rejected with 403 before touching extension_hub.
    for blocked in [
        "http://169.254.169.254/latest/meta-data/",
        "http://127.0.0.1:8080/admin",
        "http://10.0.0.1/internal",
        "http://0x7f000001/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "chrome://settings",
        "chrome-extension://abcdefghijklmnopabcdefghijklmnop/sidepanel.html",
        "https://user:pass@example.com/",
    ] {
        let resp = client.post(format!("{base}/api/v1/fabushi/browser/extension/exec")).bearer_auth(&alice_tok).json(&json!({ "command": { "op": "open", "url": blocked } })).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "blocked URL must fail: {blocked}");
    }

    // Legitimate exec relays Command over WS and returns sanitized facts.
    let (ec, eu, et, en) = (client.clone(), format!("{base}/api/v1/fabushi/browser/extension/exec"), alice_tok.clone(), alice_ntid.clone());
    let exec_task = tokio::spawn(async move {
        ec.post(eu).bearer_auth(et).json(&json!({
            "namespaced_tab_id": en,
            "command": { "op": "navigate", "tab_id": 42, "url": "https://example.com/hello" }
        })).send().await.unwrap()
    });
    let req_id = match next_wire_frame(&mut ws).await {
        ExtWireFrame::Command { request_id, command: ExtBrowserCommand::Navigate { tab_id: 42, url: Some(u), .. }, .. } => {
            assert_eq!(u, "https://example.com/hello");
            request_id
        }
        other => panic!("unexpected frame: {other:?}"),
    };
    let result_frame = ExtWireFrame::Result {
        request_id: req_id,
        ok: true,
        data: Some(json!({ "navigated": true })),
        error_code: None,
        error_message: None,
        facts: ExtResultFacts {
            true_origin: Some("https://example.com".into()),
            sanitized_url: "https://example.com/hello?secret=1#top".into(),
            title: "Example".into(),
            ..Default::default()
        },
    };
    ws.send(WsMsg::Text(result_frame.to_json_bounded().unwrap().into())).await.unwrap();
    let exec_resp = exec_task.await.unwrap();
    assert_eq!(exec_resp.status(), StatusCode::OK);
    let outcome: Value = exec_resp.json().await.unwrap();
    assert_eq!(outcome["ok"], true);
    assert_eq!(outcome["facts"]["sanitized_url"], "https://example.com/hello");
    assert_eq!(outcome["facts"]["true_origin"], "https://example.com");

    // Emergency stop broadcasts EmergencyStop to Alice's extension session.
    let stop_resp = client.post(format!("{base}/api/v1/fabushi/browser/extension/emergency-stop")).bearer_auth(&alice_tok).json(&json!({ "reason": "User hit emergency stop" })).send().await.unwrap();
    assert_eq!(stop_resp.status(), StatusCode::OK);
    let stop_json: Value = stop_resp.json().await.unwrap();
    assert_eq!(stop_json["affected_sessions"], 1);
    assert!(matches!(next_wire_frame(&mut ws).await, ExtWireFrame::EmergencyStop { ref reason, .. } if reason == "User hit emergency stop"));

    // Oversized > 2 MiB message + close cleans up session in ExtensionHub.
    let _ = ws.send(WsMsg::Text("x".repeat(EXTENSION_MAX_WIRE_FRAME_BYTES + 1024).into())).await;
    let _ = ws.close(None).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after_close: ExtensionMemberStatus = client.get(format!("{base}/api/v1/fabushi/browser/extension/status")).bearer_auth(&alice_tok).send().await.unwrap().json().await.unwrap();
    assert!(!after_close.connected && after_close.sessions.is_empty() && after_close.shared_tabs.is_empty());
}

#[tokio::test]
async fn test_extension_sign_in_code_expiry_and_validation_guards() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user_with_email(&state, 100_701, "alice7", "alice7@example.com");
    let app = build_router_with_state(Arc::clone(&state));
    let (_, chal) = pkce_pair("expiry");

    // Unauthenticated access to protected endpoints MUST fail with 401.
    for (method, path) in [
        ("GET", "/api/v1/fabushi/extension-sign-in/requests"),
        ("POST", "/api/v1/fabushi/extension-sign-in/requests/any/answer"),
        ("POST", "/api/v1/fabushi/extension-sign-in/requests/any/deny"),
        ("DELETE", "/api/v1/fabushi/extension-sign-in/snooze"),
        ("GET", "/api/v1/fabushi/browser/extension/status"),
        ("POST", "/api/v1/fabushi/browser/extension/exec"),
        ("POST", "/api/v1/fabushi/browser/extension/emergency-stop"),
    ] {
        let (st, _, _) = send_json(&app, method, path, None, None, Some(json!({}))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{method} {path} must require AuthBearer");
    }

    // Input validation guards: bad email, short/non-base64url PKCE challenge, bad number, bad snooze.
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "invalid", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice7@example.com", "extension_id": TEST_EXT_ID, "client_challenge": "too_short" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice7@example.com", "extension_id": TEST_EXT_ID, "client_challenge": "===========================================" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/requests/any/answer", Some(&alice_tok), None, Some(json!({ "number": 9 }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _, _) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/requests/any/deny", Some(&alice_tok), None, Some(json!({ "snooze": "99h" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Approved request whose 2-minute code collection window expires -> poll returns "expired", no code.
    let (st, _, sv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice7@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    assert_eq!(st, StatusCode::OK);
    let start: StartExtensionSignInResponse = serde_json::from_value(sv).unwrap();
    let (_, _, rv) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    let req_id = serde_json::from_value::<ListExtensionSignInRequestsResponse>(rv).unwrap().requests[0].id.clone();
    let (st, _, _) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{req_id}/answer"), Some(&alice_tok), None, Some(json!({ "number": start.number }))).await;
    assert_eq!(st, StatusCode::OK);

    state.db.pool().with_writer(|c| {
        c.execute("UPDATE extension_sign_in_requests SET code_expires_at_ms = 1 WHERE id = ?1", [&req_id]).unwrap();
        Ok(())
    }).unwrap();
    let (_, _, pv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": start.poll_token }))).await;
    let poll: PollExtensionSignInResponse = serde_json::from_value(pv).unwrap();
    assert_eq!(poll.status, "expired");
    assert!(poll.code.is_none());
}

#[tokio::test]
async fn test_extension_bridge_hmac_rejected_blocklist_and_concurrent_exchange() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user_with_email(&state, 100_801, "alice8", "alice8@example.com");
    let addr = spawn_test_server(Arc::clone(&state)).await;
    let ext_origin = format!("chrome-extension://{TEST_EXT_ID}");
    let app = build_router_with_state(Arc::clone(&state));

    // 1. Remote server bridge rejects HmacSha256 auth (local loopback only; remote requires Bearer).
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req_with_origin(&format!("ws://{addr}/api/v1/fabushi/browser/bridge"), Some(&ext_origin))).await.unwrap();
    assert!(matches!(next_wire_frame(&mut ws).await, ExtWireFrame::AuthChallenge { .. }));
    let hmac_hello = ExtWireFrame::AuthHello {
        extension_id: TEST_EXT_ID.into(),
        extension_version: "1.0.0".into(),
        device_id: "dev-hmac".into(),
        protocol_version: EXTENSION_PROTOCOL_VERSION,
        capabilities: vec![],
        client_kind: EXTENSION_CLIENT_KIND.into(),
        auth: ExtAuthProof::HmacSha256 { mac: "0".repeat(64) },
    };
    ws.send(WsMsg::Text(hmac_hello.to_json_bounded().unwrap().into())).await.unwrap();
    assert!(matches!(next_wire_frame(&mut ws).await, ExtWireFrame::AuthError { ref code, .. } if code == "invalid_auth_method"));

    // 2. Member blocklist rule enforced on /browser/extension/exec with 403 explicit_blocklist.
    state.extension_hub
        .sync_policy(&alice_id.raw().to_string(), vec![], vec!["*.blocked.example".into()], None, None)
        .unwrap();
    let (st, _, err_json) = send_json(
        &app, "POST", "/api/v1/fabushi/browser/extension/exec", Some(&alice_tok), None,
        Some(json!({ "command": { "op": "open", "url": "https://sub.blocked.example/path" } })),
    ).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(err_json["code"], "explicit_blocklist");

    // 3. Concurrent duplicate /exchange calls with same valid one-time code -> strictly ONE succeeds.
    let (verifier, chal) = pkce_pair("race");
    let (_, _, sv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/start", None, None, Some(json!({ "email": "alice8@example.com", "extension_id": TEST_EXT_ID, "client_challenge": chal }))).await;
    let start: StartExtensionSignInResponse = serde_json::from_value(sv).unwrap();
    let (_, _, rv) = send_json(&app, "GET", "/api/v1/fabushi/extension-sign-in/requests", Some(&alice_tok), None, None).await;
    let req_id = serde_json::from_value::<ListExtensionSignInRequestsResponse>(rv).unwrap().requests[0].id.clone();
    let (st, _, _) = send_json(&app, "POST", &format!("/api/v1/fabushi/extension-sign-in/requests/{req_id}/answer"), Some(&alice_tok), None, Some(json!({ "number": start.number }))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, _, pv) = send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/poll", None, None, Some(json!({ "poll_token": start.poll_token }))).await;
    let code = serde_json::from_value::<PollExtensionSignInResponse>(pv).unwrap().code.unwrap();

    let payload = json!({ "code": code, "code_verifier": verifier, "extension_id": TEST_EXT_ID });
    let ((st1, _, _), (st2, _, _)) = tokio::join!(
        send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/exchange", None, None, Some(payload.clone())),
        send_json(&app, "POST", "/api/v1/fabushi/extension-sign-in/exchange", None, None, Some(payload)),
    );
    let mut statuses = [st1, st2];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, [StatusCode::OK, StatusCode::UNAUTHORIZED], "atomic one-time code exchange must allow strictly one winner");
}
