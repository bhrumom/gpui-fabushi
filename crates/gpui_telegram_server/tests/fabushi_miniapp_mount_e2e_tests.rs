//! End-to-end integration tests for the in-process mounted `/api/v1/fabushi-miniapp/*`
//! routes on `gpui_telegram_server`:
//! - Unauthenticated `/bootstrap` fail-closed (`authenticated: false`, zero fake guest user)
//! - CORS preflight for `fabushi-app://com.fabushi.global-dharma` with `Authorization`,
//!   `Content-Type`, `X-Chunk-Sha256`, `Idempotency-Key`
//! - Real Fabushi Login via ES256 `init_data`, RFC 7636 PKCE S256 `auth/code`, and legacy
//!   `@fabushi_bot` HMAC `Telegram.WebApp.initData` (with strict fail-closed rejection of
//!   forged, wrong-app, stale, and replayed credentials)
//! - Real multi-chunk binary streaming broadcast (`POST /broadcast/sessions` ->
//!   `PUT /chunks/{idx}` with `X-Chunk-Sha256` -> `POST /commit`) with SHA-256 verification
//!   and mismatch rejection
//! - Real Dual-Rail Stars payment order creation, unpaid verification rejection, atomic
//!   Stars settlement (`/api/v1/fabushi/apps/payments/orders/{id}/pay`), and authoritative
//!   VIP activation (`/api/v1/fabushi-miniapp/payments/orders/{id}/verify`)
//! - Strict rejection of legacy free-VIP (`POST /membership` -> 403) and unverified transfer
//!   (`POST /transfer` -> 410) backdoors

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use fabushi_subscription::miniapp_auth::compute_pkce_s256_challenge;
use gpui_telegram_core::types::UserId;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::miniapp_store::sign_webapp_init_data;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;

fn boot_miniapp_mount_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("fabushi_miniapp_mount_e2e_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("server.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.rate_limit_rps = 10_000;
    cfg.rate_limit_burst = 10_000;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let router = build_router_with_state(Arc::clone(&state));
    (dir, state, router)
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

async fn send_raw_with_headers(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req_body = match body {
        Some(b) => Body::from(b),
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, resp_headers, bytes.to_vec())
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut hdrs: Vec<(String, String)> = extra_headers
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    if let Some(tok) = bearer {
        hdrs.push(("authorization".to_string(), format!("Bearer {tok}")));
    }
    let bytes = if let Some(v) = body {
        hdrs.push(("content-type".to_string(), "application/json".to_string()));
        Some(v.to_string().into_bytes())
    } else {
        None
    };
    let hdr_refs: Vec<(&str, &str)> = hdrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let (st, _resp_hdrs, raw) = send_raw_with_headers(app, method, uri, &hdr_refs, bytes).await;
    let val = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw).into_owned() }));
    (st, val)
}

async fn register_user(app: &Router, username: &str) -> (u64, String) {
    let (st, v) = send_json(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        &[],
        Some(json!({
            "username": username,
            "password": "StrongPassword!2026",
            "first_name": username,
            "device_name": "miniapp-mount-e2e",
            "auto_welcome": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register failed: {v}");
    (
        v["user_id"].as_u64().expect("user_id"),
        v["token"].as_str().expect("token").to_string(),
    )
}

#[tokio::test]
async fn test_fabushi_miniapp_mounted_e2e_auth_streaming_broadcast_and_stars_vip() {
    let (_dir, state, app) = boot_miniapp_mount_test_server();

    // 1. CORS preflight for fabushi-app://com.fabushi.global-dharma & required headers.
    let (st_cors, cors_headers, _) = send_raw_with_headers(
        &app,
        Method::OPTIONS,
        "/api/v1/fabushi-miniapp/broadcast/sessions",
        &[
            ("origin", "fabushi-app://com.fabushi.global-dharma"),
            ("access-control-request-method", "PUT"),
            (
                "access-control-request-headers",
                "authorization, content-type, x-chunk-sha256, idempotency-key",
            ),
        ],
        None,
    )
    .await;
    assert_eq!(st_cors, StatusCode::OK, "CORS preflight must succeed");
    assert_eq!(
        cors_headers
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("fabushi-app://com.fabushi.global-dharma")
    );
    let allow_headers = cors_headers
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(allow_headers.contains("authorization"), "allow_headers: {allow_headers}");
    assert!(allow_headers.contains("content-type"), "allow_headers: {allow_headers}");
    assert!(allow_headers.contains("x-chunk-sha256"), "allow_headers: {allow_headers}");
    assert!(allow_headers.contains("idempotency-key"), "allow_headers: {allow_headers}");

    // 2. Unauthenticated /bootstrap returns authenticated: false (ZERO fake guest user!).
    let (st_health, health) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/health",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st_health, StatusCode::OK, "health: {health}");

    let (st_nodes, nodes_val) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/nodes",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st_nodes, StatusCode::OK, "nodes: {nodes_val}");
    let nodes = nodes_val["nodes"].as_array().expect("nodes array");
    assert!(!nodes.is_empty(), "must expose at least the live primary server node");

    let (st_unauth_bs, unauth_bs) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/bootstrap",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st_unauth_bs, StatusCode::OK, "unauth bootstrap: {unauth_bs}");
    assert_eq!(
        unauth_bs["authenticated"].as_bool(),
        Some(false),
        "unauthenticated /bootstrap MUST return authenticated: false: {unauth_bs}"
    );
    if let Some(prof) = unauth_bs.get("profile").filter(|v| !v.is_null()) {
        assert_ne!(prof["authenticated"].as_bool(), Some(true));
        assert_ne!(prof["username"].as_str(), Some("dharma_practitioner"));
        assert_ne!(prof["user_no"].as_u64(), Some(10001));
    }

    // 3. Fail-closed auth checks: empty, forged, and wrong-app ES256 init_data MUST be rejected.
    let (alice_uid, tok_alice) = register_user(&app, "alice_dharma").await;
    let (_bob_uid, tok_bob) = register_user(&app, "bob_dharma").await;

    let (st_empty, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({})),
    )
    .await;
    assert_eq!(st_empty, StatusCode::UNAUTHORIZED);

    let (st_forged, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "init_data": "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.eyJzdWIiOiJmYWtlIn0.bad" })),
    )
    .await;
    assert_eq!(st_forged, StatusCode::UNAUTHORIZED);

    let (st_other_mint, other_init) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.other.unrelated/auth/init-data",
        Some(&tok_alice),
        &[],
        Some(json!({})),
    )
    .await;
    assert_eq!(st_other_mint, StatusCode::OK);
    let (st_wrong_app, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "init_data": other_init["init_data"].as_str().unwrap() })),
    )
    .await;
    assert_eq!(
        st_wrong_app,
        StatusCode::UNAUTHORIZED,
        "init_data for another app_id MUST fail closed"
    );

    // 4. Grant `profile` scope and authenticate Alice via REAL ES256 init_data.
    let (st_scope, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.fabushi.global-dharma/auth/scopes",
        Some(&tok_alice),
        &[],
        Some(json!({ "scopes": ["profile"], "reason": "Display Dharma profile" })),
    )
    .await;
    assert_eq!(st_scope, StatusCode::OK);

    let (st_mint, minted) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.fabushi.global-dharma/auth/init-data",
        Some(&tok_alice),
        &[],
        Some(json!({ "nonce": "dharma_e2e_nonce_1" })),
    )
    .await;
    assert_eq!(st_mint, StatusCode::OK, "mint init_data: {minted}");
    let expected_alice_oid = minted["open_id"].as_str().expect("open_id").to_string();

    let (st_sess_init, sess_init) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "init_data": minted["init_data"].as_str().unwrap() })),
    )
    .await;
    assert_eq!(st_sess_init, StatusCode::OK, "auth/session via init_data: {sess_init}");
    assert_eq!(sess_init["authenticated"].as_bool(), Some(true));
    let alice_miniapp_token = sess_init["session_token"]
        .as_str()
        .expect("session_token")
        .to_string();
    assert!(!alice_miniapp_token.is_empty());
    assert_eq!(
        sess_init["profile"]["openid"].as_str(),
        Some(expected_alice_oid.as_str())
    );
    assert_eq!(sess_init["profile"]["is_vip"].as_bool(), Some(false));

    // Also authenticate Alice via REAL PKCE S256 auth/code -> same openid, replay rejected!
    let verifier = "FabushiDharmaPkceVerifier_2026_SecureRandomEntropy_123456";
    let challenge = compute_pkce_s256_challenge(verifier).expect("pkce challenge");
    let (st_code, code_resp) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.fabushi.global-dharma/auth/code",
        Some(&tok_alice),
        &[],
        Some(json!({
            "scopes": ["openid", "profile"],
            "code_challenge": challenge,
            "code_challenge_method": "S256"
        })),
    )
    .await;
    assert_eq!(st_code, StatusCode::OK, "issue PKCE code: {code_resp}");
    let auth_code = code_resp["code"].as_str().expect("code").to_string();

    // Wrong PKCE verifier MUST fail closed without consuming the code? (or fail closed cleanly).
    let (st_bad_pkce, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({
            "code": auth_code,
            "code_verifier": "WrongPkceVerifierWithValidLength_0123456789abcdef"
        })),
    )
    .await;
    assert!(
        st_bad_pkce == StatusCode::BAD_REQUEST || st_bad_pkce == StatusCode::UNAUTHORIZED,
        "wrong PKCE verifier must fail closed, got {st_bad_pkce}"
    );

    let (st_sess_pkce, sess_pkce) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "code": auth_code, "code_verifier": verifier })),
    )
    .await;
    assert_eq!(st_sess_pkce, StatusCode::OK, "auth/session via PKCE code: {sess_pkce}");
    assert_eq!(sess_pkce["authenticated"].as_bool(), Some(true));
    assert_eq!(
        sess_pkce["profile"]["openid"].as_str(),
        Some(expected_alice_oid.as_str())
    );
    assert_eq!(sess_pkce["profile"]["username"].as_str(), Some("alice_dharma"));

    // Replay of consumed PKCE code MUST fail closed!
    let (st_replay, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "code": auth_code, "code_verifier": verifier })),
    )
    .await;
    assert_eq!(st_replay, StatusCode::UNAUTHORIZED, "replayed PKCE code must fail");

    // Also verify legacy @fabushi_bot HMAC Telegram.WebApp.initData maps to the EXACT same openid!
    let fabushi_bot = state
        .db
        .create_registered_bot(
            alice_uid as i64,
            "fabushi_bot",
            "Fabushi Bot",
            "Official Global Dharma Bot",
            "about",
            "persona",
            "",
            "",
            "[]",
            true,
            false,
        )
        .expect("register fabushi_bot");
    let now_secs = chrono::Utc::now().timestamp();
    let (legacy_init, _, _) = sign_webapp_init_data(
        &fabushi_bot.bot_token,
        &[
            ("auth_date".to_string(), now_secs.to_string()),
            (
                "user".to_string(),
                json!({ "id": alice_uid, "username": "alice_dharma", "first_name": "Alice" })
                    .to_string(),
            ),
        ],
    );
    let (st_legacy_ok, legacy_sess) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "legacy_webapp_init_data": legacy_init })),
    )
    .await;
    assert_eq!(st_legacy_ok, StatusCode::OK, "legacy HMAC initData: {legacy_sess}");
    assert_eq!(
        legacy_sess["profile"]["openid"].as_str(),
        Some(expected_alice_oid.as_str()),
        "legacy hosted WebView and .fapp MUST resolve to the same openid"
    );

    // Stale legacy HMAC initData (> 300s old) MUST fail closed!
    let (stale_legacy_init, _, _) = sign_webapp_init_data(
        &fabushi_bot.bot_token,
        &[
            ("auth_date".to_string(), (now_secs - 600).to_string()),
            (
                "user".to_string(),
                json!({ "id": alice_uid, "username": "alice_dharma", "first_name": "Alice" })
                    .to_string(),
            ),
        ],
    );
    let (st_legacy_stale, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "legacy_webapp_init_data": stale_legacy_init })),
    )
    .await;
    assert_eq!(st_legacy_stale, StatusCode::UNAUTHORIZED, "stale legacy initData must fail closed");

    // Authenticated /bootstrap reflects real authenticated session.
    let (st_auth_bs, auth_bs) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/bootstrap",
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(st_auth_bs, StatusCode::OK, "auth bootstrap: {auth_bs}");
    assert_eq!(auth_bs["authenticated"].as_bool(), Some(true));
    assert_eq!(
        auth_bs["profile"]["openid"].as_str(),
        Some(expected_alice_oid.as_str())
    );

    // 5. Multi-chunk binary streaming broadcast with real SHA-256 verification.
    let chunk0 = vec![0xA5u8; 524_288];
    let chunk1 = vec![0x5Au8; 131_072];
    let total_bytes = (chunk0.len() + chunk1.len()) as u64;
    let mut full_payload = Vec::with_capacity(total_bytes as usize);
    full_payload.extend_from_slice(&chunk0);
    full_payload.extend_from_slice(&chunk1);
    let chunk0_sha = sha256_lower_hex(&chunk0);
    let chunk1_sha = sha256_lower_hex(&chunk1);
    let full_sha = sha256_lower_hex(&full_payload);

    // Unauthenticated broadcast session start MUST be rejected.
    let (st_bc_unauth, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/broadcast/sessions",
        None,
        &[],
        Some(json!({
            "content_title": "Unauth Video.mp4",
            "content_kind": "本机文件",
            "target_countries": ["CA"],
            "total_bytes": total_bytes
        })),
    )
    .await;
    assert_eq!(st_bc_unauth, StatusCode::UNAUTHORIZED);

    let (st_bc_start, bc_start) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/broadcast/sessions",
        Some(&alice_miniapp_token),
        &[],
        Some(json!({
            "content_title": "10-17文殊师利菩萨除一切冤恶怖畏陀罗尼.mp4",
            "content_kind": "本机文件",
            "target_countries": ["CA", "US"],
            "total_bytes": total_bytes,
            "expected_sha256": full_sha,
            "mime_type": "video/mp4"
        })),
    )
    .await;
    assert!(
        st_bc_start == StatusCode::OK || st_bc_start == StatusCode::CREATED,
        "start broadcast session: {bc_start}"
    );
    let session_id = bc_start["session_id"]
        .as_str()
        .expect("session_id")
        .to_string();
    assert_eq!(bc_start["chunk_size_bytes"].as_u64(), Some(524_288));
    assert_eq!(bc_start["total_bytes"].as_u64(), Some(total_bytes));
    assert_eq!(bc_start["total_chunks"].as_u64(), Some(2));

    let bearer_hdr = format!("Bearer {alice_miniapp_token}");

    // Mismatched X-Chunk-Sha256 MUST be rejected cleanly without corrupting session state!
    let (st_bad_sha, _, bad_sha_body) = send_raw_with_headers(
        &app,
        Method::PUT,
        &format!("/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/0"),
        &[
            ("authorization", &bearer_hdr),
            ("content-type", "application/octet-stream"),
            ("x-chunk-sha256", "0000000000000000000000000000000000000000000000000000000000000000"),
        ],
        Some(chunk0.clone()),
    )
    .await;
    assert!(
        st_bad_sha == StatusCode::BAD_REQUEST || st_bad_sha == StatusCode::UNPROCESSABLE_ENTITY,
        "mismatched chunk SHA-256 must be rejected, got {st_bad_sha}: {}",
        String::from_utf8_lossy(&bad_sha_body)
    );

    // Upload valid chunk 0.
    let (st_c0, _, c0_raw) = send_raw_with_headers(
        &app,
        Method::PUT,
        &format!("/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/0"),
        &[
            ("authorization", &bearer_hdr),
            ("content-type", "application/octet-stream"),
            ("x-chunk-sha256", &chunk0_sha),
        ],
        Some(chunk0),
    )
    .await;
    assert_eq!(st_c0, StatusCode::OK, "chunk 0 failed: {}", String::from_utf8_lossy(&c0_raw));
    let c0_val: Value = serde_json::from_slice(&c0_raw).expect("chunk 0 json");
    assert_eq!(c0_val["chunk_bytes"].as_u64(), Some(524_288));
    assert_eq!(c0_val["received_bytes"].as_u64(), Some(524_288));
    assert_eq!(c0_val["chunk_sha256"].as_str(), Some(chunk0_sha.as_str()));

    // Upload valid chunk 1.
    let (st_c1, _, c1_raw) = send_raw_with_headers(
        &app,
        Method::PUT,
        &format!("/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/1"),
        &[
            ("authorization", &bearer_hdr),
            ("content-type", "application/octet-stream"),
            ("x-chunk-sha256", &chunk1_sha),
        ],
        Some(chunk1),
    )
    .await;
    assert_eq!(st_c1, StatusCode::OK, "chunk 1 failed: {}", String::from_utf8_lossy(&c1_raw));
    let c1_val: Value = serde_json::from_slice(&c1_raw).expect("chunk 1 json");
    assert_eq!(c1_val["chunk_bytes"].as_u64(), Some(131_072));
    assert_eq!(c1_val["received_bytes"].as_u64(), Some(total_bytes));
    assert_eq!(c1_val["chunk_sha256"].as_str(), Some(chunk1_sha.as_str()));

    // Commit and verify exact SHA-256 and exact byte accounting (ZERO size/250 fabrication!).
    let (st_commit, commit_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/commit"),
        Some(&alice_miniapp_token),
        &[],
        Some(json!({ "expected_sha256": full_sha })),
    )
    .await;
    assert_eq!(st_commit, StatusCode::OK, "broadcast commit failed: {commit_val}");
    assert_eq!(commit_val["receipt"]["verified_bytes"].as_u64(), Some(total_bytes));
    assert_eq!(commit_val["receipt"]["sha256"].as_str(), Some(full_sha.as_str()));
    assert_eq!(commit_val["total_transfer_bytes"].as_u64(), Some(total_bytes));
    assert_eq!(commit_val["total_transfer_count"].as_u64(), Some(1));
    assert_eq!(commit_val["profile"]["total_transfer_bytes"].as_u64(), Some(total_bytes));

    // Legacy unverified /transfer MUST be disabled (410 Gone).
    let (st_legacy_tr, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/transfer",
        Some(&alice_miniapp_token),
        &[],
        Some(json!({ "content_title": "Fake", "bytes": 999_999_999 })),
    )
    .await;
    assert_eq!(st_legacy_tr, StatusCode::GONE);

    // 6. Real Dual-Rail Payment Order -> Unpaid Verify Rejected -> Stars Pay -> Real VIP Activated!
    let (st_plans, plans_val) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/payments/plans",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st_plans, StatusCode::OK, "plans: {plans_val}");
    let plans = plans_val["plans"].as_array().expect("plans array");
    assert!(!plans.is_empty(), "must expose at least one VIP payment plan");
    let vip_plan = plans
        .iter()
        .find(|p| {
            p["kind"].as_str() == Some("vip") && p["price_stars"].as_i64().unwrap_or(0) > 0
        })
        .expect("at least one Stars-priced VIP plan in /payments/plans");
    let vip_sku_id = vip_plan["sku_id"].as_str().expect("vip sku_id").to_string();
    let expected_stars = vip_plan["price_stars"].as_i64().expect("price_stars");

    let (st_order, order_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/payments/orders",
        Some(&alice_miniapp_token),
        &[],
        Some(json!({
            "sku_id": vip_sku_id,
            "currency": "XTR",
            "preferred_rail": "stars",
            "idempotency_key": "e2e_vip_stars_001"
        })),
    )
    .await;
    assert!(
        st_order == StatusCode::OK || st_order == StatusCode::CREATED,
        "create miniapp payment order: {order_val}"
    );
    let order_id = order_val["order_id"].as_str().expect("order_id").to_string();
    let pay_token = order_val["pay_token"].as_str().expect("pay_token").to_string();
    let amount_minor = order_val["amount_minor"].as_i64().expect("amount_minor");
    assert!(order_id.starts_with("ord_mapp_"));
    assert_eq!(amount_minor, expected_stars);
    assert_eq!(order_val["currency"].as_str(), Some("XTR"));

    // Unpaid order MUST NOT activate VIP!
    let (st_unpaid_verify, unpaid_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"),
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st_unpaid_verify,
        StatusCode::CONFLICT,
        "unpaid order verify MUST fail with 409: {unpaid_val}"
    );
    let (_, bs_still_unpaid) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/bootstrap",
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(bs_still_unpaid["profile"]["is_vip"].as_bool(), Some(false));

    // Top up Alice's real Stars balance and settle the order via the authoritative Stars checkout route.
    state
        .db
        .topup_wallet_stars(UserId(alice_uid), amount_minor + 500, "E2E Stars topup")
        .expect("topup alice stars");

    let (st_pay, pay_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{order_id}/pay"),
        Some(&tok_alice),
        &[],
        Some(json!({
            "pay_token": pay_token,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_pay, StatusCode::OK, "stars pay failed: {pay_val}");
    assert_eq!(pay_val["status"].as_str(), Some("paid"));
    assert_eq!(pay_val["buyer_stars_balance_after"].as_i64(), Some(500));

    // Verify paid order via MiniApp -> real VIP activation!
    let (st_verified, verified_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"),
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(st_verified, StatusCode::OK, "verify paid order failed: {verified_val}");
    assert_eq!(verified_val["verified"].as_bool(), Some(true));
    assert_eq!(verified_val["profile"]["is_vip"].as_bool(), Some(true));

    // Confirm /bootstrap now authoritatively shows is_vip == true.
    let (_, bs_after_vip) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/bootstrap",
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(bs_after_vip["profile"]["is_vip"].as_bool(), Some(true));
    let alice_vip_expires_before = bs_after_vip["profile"]["vip_expires_at"]
        .as_str()
        .expect("vip_expires_at must be set after paid verification")
        .to_string();

    // P0 Security Regression: replaying POST /payments/orders with the SAME idempotency_key
    // after fulfillment MUST NOT reset `fulfilled = 0` or allow double-granting / extending VIP!
    let (st_replay_ord, replay_ord) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/payments/orders",
        Some(&alice_miniapp_token),
        &[],
        Some(json!({
            "sku_id": vip_sku_id,
            "currency": "XTR",
            "preferred_rail": "stars",
            "idempotency_key": "e2e_vip_stars_001"
        })),
    )
    .await;
    assert!(
        st_replay_ord == StatusCode::OK || st_replay_ord == StatusCode::CREATED,
        "idempotent order replay: {replay_ord}"
    );
    assert_eq!(replay_ord["order_id"].as_str(), Some(order_id.as_str()));

    let (st_reverify, reverify_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"),
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(st_reverify, StatusCode::OK, "re-verify paid order: {reverify_val}");
    assert_eq!(
        reverify_val["profile"]["vip_expires_at"].as_str(),
        Some(alice_vip_expires_before.as_str()),
        "replaying idempotency_key + /verify MUST NOT extend VIP duration"
    );
    let (_, bs_after_replay) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/bootstrap",
        Some(&alice_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(
        bs_after_replay["profile"]["vip_expires_at"].as_str(),
        Some(alice_vip_expires_before.as_str()),
        "bootstrap vip_expires_at MUST remain unchanged after idempotency_key replay"
    );

    // 7. Legacy POST /api/v1/fabushi-miniapp/membership free-VIP backdoor MUST be rejected (403),
    //    and another user (Bob) MUST NOT be able to hijack Alice's paid order or collide on her idempotency_key!
    let (_, bob_init) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.fabushi.global-dharma/auth/init-data",
        Some(&tok_bob),
        &[],
        Some(json!({})),
    )
    .await;
    let (st_bob_sess, bob_sess) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/auth/session",
        None,
        &[],
        Some(json!({ "init_data": bob_init["init_data"].as_str().unwrap() })),
    )
    .await;
    assert_eq!(st_bob_sess, StatusCode::OK, "bob session: {bob_sess}");
    let bob_miniapp_token = bob_sess["session_token"]
        .as_str()
        .expect("bob session_token")
        .to_string();

    // Cross-user idempotency_key isolation: Bob using Alice's exact idempotency_key MUST get
    // a distinct unpaid order_id (NEVER Alice's paid order_id!).
    let (st_bob_ord, bob_ord) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/payments/orders",
        Some(&bob_miniapp_token),
        &[],
        Some(json!({
            "sku_id": vip_sku_id,
            "currency": "XTR",
            "preferred_rail": "stars",
            "idempotency_key": "e2e_vip_stars_001"
        })),
    )
    .await;
    assert!(
        st_bob_ord == StatusCode::OK || st_bob_ord == StatusCode::CREATED,
        "bob order with same client idempotency_key: {bob_ord}"
    );
    let bob_order_id = bob_ord["order_id"].as_str().expect("bob order_id");
    assert_ne!(
        bob_order_id,
        order_id.as_str(),
        "Bob's order MUST NOT collide with or return Alice's order_id"
    );
    let (st_bob_verify_own, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi-miniapp/payments/orders/{bob_order_id}/verify"),
        Some(&bob_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st_bob_verify_own,
        StatusCode::CONFLICT,
        "Bob's own unpaid order must not verify as paid"
    );

    let (st_backdoor, backdoor_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi-miniapp/membership",
        Some(&bob_miniapp_token),
        &[],
        Some(json!({ "plan": "vip_yearly", "days": 365 })),
    )
    .await;
    assert_eq!(
        st_backdoor,
        StatusCode::FORBIDDEN,
        "legacy free-VIP /membership backdoor MUST return 403: {backdoor_val}"
    );

    let (st_hijack, hijack_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"),
        Some(&bob_miniapp_token),
        &[],
        None,
    )
    .await;
    assert!(
        st_hijack == StatusCode::FORBIDDEN || st_hijack == StatusCode::NOT_FOUND,
        "Bob must not activate VIP from Alice's paid order, got {st_hijack}: {hijack_val}"
    );

    let (_, bob_bs) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi-miniapp/bootstrap",
        Some(&bob_miniapp_token),
        &[],
        None,
    )
    .await;
    assert_eq!(
        bob_bs["profile"]["is_vip"].as_bool(),
        Some(false),
        "Bob must remain non-VIP after rejected backdoor and hijack attempts"
    );
}
