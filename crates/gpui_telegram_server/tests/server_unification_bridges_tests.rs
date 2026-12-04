//! Integration tests for Slice W2.5-E Server & Runtime Unification Bridges:
//! 1. Single Billing Truth (legacy redeem code -> billing_store, Alipay fulfill_order_membership -> billing_store,
//!    wallet_balance enrichment + Fabushi Credits rebrand + verified-receipt/admin guard, Alipay OAuth HTML rebrand)
//! 2. `integrations_api` -> `magpie_api` (`ProviderRouter`) live synchronization on insert/update/activate/delete/import
//! 3. `POST /api/v1/hermes/sessions/{id}/mode` enforcing live Plan/Explore guards in `HermesEngine`
//! 4. Pre-M7 Server E2E fixes: `T3-OCXF-34` (wellknown scheme/credential validation) & `T3-OCXF-18` (`openai` `chatgpt-token-sharing`)

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use gpui_telegram_agent::hermes::toolsets::HermesToolExecutor;
use gpui_telegram_agent::opencode::AgentMode;
use gpui_telegram_core::types::UserId;
use gpui_telegram_server::db::billing_store::personal_workspace_id;
use gpui_telegram_server::{build_router_with_state, config::ServerConfig, server::AppState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

fn boot_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("unify_server_bridges_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("unify_server.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.host = "127.0.0.1".to_string();
    cfg.port = 0;
    cfg.public_base_url = "https://unify.fabushi.test".to_string();
    let state = Arc::new(AppState::try_new(cfg).expect("boot AppState"));
    let router = build_router_with_state(state.clone());
    (dir, state, router)
}

async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .expect("build request")
    } else {
        builder.body(Body::empty()).expect("build request")
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "_raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn send_text(router: &Router, method: Method, uri: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .expect("build request");
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn register_user(router: &Router, username: &str) -> (UserId, String) {
    let (status, val) = send_json(
        router,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "Password123!",
            "first_name": username
        })),
    )
    .await;
    assert!(
        status == StatusCode::OK || status == StatusCode::CREATED,
        "register failed ({status}): {val}"
    );
    let token = val["access_token"]
        .as_str()
        .or_else(|| val["token"].as_str())
        .expect("access_token")
        .to_string();
    let uid = val["user"]["user_id"]
        .as_u64()
        .or_else(|| val["user_id"].as_u64())
        .expect("user_id");
    (UserId(uid), token)
}

#[tokio::test]
async fn single_billing_truth_unifies_legacy_redeem_alipay_and_wallet_balance() {
    let (_dir, state, router) = boot_test_server();
    let (uid, token) = register_user(&router, "billing_unify_user").await;

    // 1. Seed a legacy subscription redeem code and redeem via `/api/admin/use-redeem-code`.
    state
        .db
        .create_redeem_code("FABUSHI-GO-2026", 30, "go_plus")
        .expect("seed go_plus redeem code");
    let (st_redeem, redeem_val) = send_json(
        &router,
        Method::POST,
        "/api/admin/use-redeem-code",
        Some(&token),
        Some(json!({ "code": "FABUSHI-GO-2026" })),
    )
    .await;
    assert_eq!(st_redeem, StatusCode::OK, "redeem failed: {redeem_val}");
    assert_eq!(redeem_val["success"], json!(true));
    assert_eq!(redeem_val["plan"], json!("go_plus"));
    assert_eq!(redeem_val["duration_days"], json!(30));
    assert_eq!(redeem_val["membership"]["isActive"], json!(true));

    // Duplicate redemption returns 409 CONFLICT with legacy message.
    let (st_dup, dup_val) = send_json(
        &router,
        Method::POST,
        "/api/admin/use-redeem-code",
        Some(&token),
        Some(json!({ "code": "FABUSHI-GO-2026" })),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT, "duplicate redeem must be 409: {dup_val}");

    // 2. Seed a credits promo code and redeem via `/api/admin/use-redeem-code`.
    state
        .db
        .create_redeem_code("FABUSHI-CRED-005", 0, "credits_usd:5")
        .expect("seed credit redeem code");
    let (st_cred, cred_val) = send_json(
        &router,
        Method::POST,
        "/api/admin/use-redeem-code",
        Some(&token),
        Some(json!({ "code": "FABUSHI-CRED-005" })),
    )
    .await;
    assert_eq!(st_cred, StatusCode::OK, "credit redeem failed: {cred_val}");
    assert_eq!(cred_val["granted_credit_micros"], json!(5_000_000));

    // Verify `/api/v1/billing/summary` and `/api/v1/wallet/balance` agree on single billing truth.
    let (st_sum, sum_val) = send_json(
        &router,
        Method::GET,
        "/api/v1/billing/summary",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st_sum, StatusCode::OK, "billing summary failed: {sum_val}");
    assert_eq!(sum_val["plan_tier"], json!("go_plus"));
    assert_eq!(sum_val["credit_balance_micros"], json!(5_000_000));

    let (st_bal, bal_val) = send_json(
        &router,
        Method::GET,
        "/api/v1/wallet/balance",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st_bal, StatusCode::OK, "wallet balance failed: {bal_val}");
    assert_eq!(bal_val["credit_balance_micros"], json!(5_000_000));
    assert_eq!(bal_val["plan_tier"], json!("go_plus"));
    assert_eq!(bal_val["stars_balance"], json!(0));
    assert_eq!(bal_val["ton_nano"], json!(0));

    // Verify unverified `/api/v1/wallet/topup` still enforces 403 guard.
    let (st_topup, _) = send_json(
        &router,
        Method::POST,
        "/api/v1/wallet/topup",
        Some(&token),
        Some(json!({ "amount_stars": 100 })),
    )
    .await;
    assert_eq!(st_topup, StatusCode::FORBIDDEN);

    // 3. Mirror legacy Alipay `fulfill_order_membership` into `billing_store`.
    let (uid2, token2) = register_user(&router, "alipay_mirror_user").await;
    let order_id = "ORD_ALIPAY_UNIFY_1";
    let now_ms = chrono::Utc::now().timestamp_millis();
    state
        .db
        .create_order(&gpui_telegram_server::db::OrderRecord {
            order_id: order_id.into(),
            user_id: uid2,
            username: "alipay_mirror_user".into(),
            plan: "yearly".into(),
            amount: "199.00".into(),
            original_amount: Some("199.00".into()),
            is_admin_order: false,
            status: "PENDING".into(),
            platform: "app".into(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
        .expect("create legacy order");
    let mem = state
        .db
        .fulfill_order_membership(order_id, Some("TRADE_UNIFY_99"))
        .expect("fulfill_order_membership");
    assert!(mem.is_active);
    let (st_sum2, sum2_val) = send_json(
        &router,
        Method::GET,
        "/api/v1/billing/summary",
        Some(&token2),
        None,
    )
    .await;
    assert_eq!(st_sum2, StatusCode::OK, "summary after alipay mirror: {sum2_val}");
    assert_eq!(sum2_val["plan_tier"], json!("go_plus"));
    assert_eq!(sum2_val["workspace_id"], json!(personal_workspace_id(uid2)));
    let invoices = sum2_val["invoices"].as_array().expect("invoices array");
    assert!(
        invoices.iter().any(|inv| {
            inv["order_id"] == json!(order_id)
                && inv["status"] == json!("paid")
                && inv["rail"] == json!("alipay")
        }),
        "mirrored Alipay invoice missing from billing summary: {sum2_val}"
    );

    // 4. Alipay OAuth HTML portal is rebranded to Fabushi 发布士 (zero GPUI Telegram leak).
    let (st_portal, html) = send_text(&router, Method::GET, "/api/v1/auth/alipay/portal").await;
    assert_eq!(st_portal, StatusCode::OK);
    assert!(html.contains("Fabushi 发布士"), "portal missing Fabushi branding");
    assert!(!html.contains("GPUI Telegram"), "portal still leaks GPUI Telegram");
    let _ = uid;
}

#[tokio::test]
async fn integrations_api_syncs_live_into_magpie_provider_router_with_tenant_isolation() {
    let (_dir, state, router) = boot_test_server();
    let (uid_a, token_a) = register_user(&router, "bridge_user_a").await;
    let (uid_b, _token_b) = register_user(&router, "bridge_user_b").await;

    // 1. Connect OpenAI key via `/api/v1/integrations/openai/connect/key`.
    let (st1, cred1) = send_json(
        &router,
        Method::POST,
        "/api/v1/integrations/openai/connect/key",
        Some(&token_a),
        Some(json!({ "key": "sk-live-bridge-first-1111", "label": "Primary OpenAI" })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "connect/key failed: {cred1}");
    let cred1_id = cred1["credential_id"].as_str().expect("cred1 id").to_string();

    // Immediately reflected in User A's ProviderRouter (never in User B's).
    let snap_a = state
        .fabushi_core()
        .providers_for_user(&uid_a.0.to_string())
        .snapshot();
    let oa_cfg = snap_a
        .providers
        .get("openai")
        .expect("openai must be synced into User A ProviderRouter");
    assert_eq!(
        oa_cfg.credentials.entries[0].api_key,
        "sk-live-bridge-first-1111"
    );
    let snap_b = state
        .fabushi_core()
        .providers_for_user(&uid_b.0.to_string())
        .snapshot();
    assert!(
        !snap_b.providers.contains_key("openai"),
        "tenant isolation violated: User B must not see User A's provider"
    );

    // 2. Add second credential and activate it -> ProviderRouter updates to second key.
    let (st2, cred2) = send_json(
        &router,
        Method::POST,
        "/api/v1/integrations/openai/connect/key",
        Some(&token_a),
        Some(json!({
            "key": "sk-live-bridge-second-2222",
            "label": "Secondary OpenAI",
            "activate": false
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "second connect/key failed: {cred2}");
    let cred2_id = cred2["credential_id"].as_str().expect("cred2 id").to_string();

    let (st_act, _) = send_json(
        &router,
        Method::POST,
        &format!("/api/v1/credentials/{cred2_id}/activate"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(st_act, StatusCode::OK);
    let snap_after_act = state
        .fabushi_core()
        .providers_for_user(&uid_a.0.to_string())
        .snapshot();
    assert_eq!(
        snap_after_act.providers["openai"].credentials.entries[0].api_key,
        "sk-live-bridge-second-2222"
    );

    // 3. Delete active cred2 -> falls back to cred1; delete cred1 -> removes openai from ProviderRouter.
    let (st_del2, _) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/v1/credentials/{cred2_id}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(st_del2, StatusCode::OK);
    let snap_after_del2 = state
        .fabushi_core()
        .providers_for_user(&uid_a.0.to_string())
        .snapshot();
    assert_eq!(
        snap_after_del2.providers["openai"].credentials.entries[0].api_key,
        "sk-live-bridge-first-1111"
    );

    let (st_del1, _) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/v1/credentials/{cred1_id}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(st_del1, StatusCode::OK);
    let snap_after_del1 = state
        .fabushi_core()
        .providers_for_user(&uid_a.0.to_string())
        .snapshot();
    assert!(
        !snap_after_del1.providers.contains_key("openai"),
        "evicting last credential must remove provider from ProviderRouter"
    );

    // 4. Legacy auth.json import immediately syncs into ProviderRouter.
    let (st_imp, imp_val) = send_json(
        &router,
        Method::POST,
        "/api/v1/credentials/import",
        Some(&token_a),
        Some(json!({
            "anthropic": { "type": "api", "key": "sk-ant-imported-9999" }
        })),
    )
    .await;
    assert_eq!(st_imp, StatusCode::OK, "import failed: {imp_val}");
    let snap_after_imp = state
        .fabushi_core()
        .providers_for_user(&uid_a.0.to_string())
        .snapshot();
    assert_eq!(
        snap_after_imp.providers["anthropic"].credentials.entries[0].api_key,
        "sk-ant-imported-9999"
    );
}

#[tokio::test]
async fn session_mode_http_route_enforces_live_plan_guards_in_hermes_engine() {
    let (_dir, state, router) = boot_test_server();
    let (_uid, token) = register_user(&router, "mode_bridge_user").await;
    let sid = "sess_http_plan_guard";

    let (st, val) = send_json(
        &router,
        Method::POST,
        &format!("/api/v1/hermes/sessions/{sid}/mode"),
        Some(&token),
        Some(json!({ "mode": "plan", "delivery": "steer" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "mode switch failed: {val}");
    assert_eq!(state.fabushi_core().session_agent_mode(sid), AgentMode::Plan);

    let ctx = state.fabushi_core().build_tool_context(
        sid,
        None,
        None,
        1,
        None,
        0,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let blocked = HermesToolExecutor::execute(
        "write_file",
        json!({ "path": "src/blocked.rs", "content": "fn nope() {}" }),
        &ctx,
    )
    .await;
    assert!(
        !blocked.success && blocked.output.contains("Plan mode"),
        "live tool execution must be blocked after POST /sessions/{{id}}/mode=plan: {}",
        blocked.output
    );
}

#[tokio::test]
async fn pre_m7_fixes_t3_ocxf_34_wellknown_validation_and_t3_ocxf_18_chatgpt_token_sharing() {
    let (_dir, _state, router) = boot_test_server();
    let (_uid, token) = register_user(&router, "pre_m7_fixes_user").await;

    // T3-OCXF-34: hostile wellknown origins MUST return 400 (never 502).
    for bad_origin in [
        "file:///etc/passwd",
        "http://169.254.169.254",
        "https://user:pass@evil.example.invalid",
    ] {
        let (st, body) = send_json(
            &router,
            Method::POST,
            "/api/v1/integrations/wellknown",
            Some(&token),
            Some(json!({ "origin": bad_origin })),
        )
        .await;
        assert!(
            matches!(
                st,
                StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::UNPROCESSABLE_ENTITY
            ),
            "hostile origin {bad_origin} must return 400/403/422, got {st}: {body}"
        );
    }

    // T3-OCXF-18: POST /api/v1/integrations/openai/connect/oauth accepts method_id=chatgpt-token-sharing.
    let (st_start, start_val) = send_json(
        &router,
        Method::POST,
        "/api/v1/integrations/openai/connect/oauth",
        Some(&token),
        Some(json!({ "method_id": "chatgpt-token-sharing" })),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK, "openai chatgpt-token-sharing start failed: {start_val}");
    let attempt_id = start_val["attempt_id"].as_str().expect("attempt_id");
    let auth_url = start_val["url"].as_str().expect("url");
    assert!(auth_url.contains("code_challenge_method=S256"));
    assert!(auth_url.contains("state="));

    // Wrong-state paste returns 400 and keeps attempt pending.
    let (st_bad, _) = send_json(
        &router,
        Method::POST,
        &format!("/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete"),
        Some(&token),
        Some(json!({
            "redirect_url": "http://127.0.0.1:1455/auth/callback?code=c_123&state=WRONG_STATE"
        })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);

    let (st_poll, poll_val) = send_json(
        &router,
        Method::GET,
        &format!("/api/v1/integrations/openai/connect/oauth/{attempt_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st_poll, StatusCode::OK);
    assert_eq!(poll_val["status"], json!("pending"));

    // Cancel attempt cleanly.
    let (st_cancel, _) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/v1/integrations/openai/connect/oauth/{attempt_id}"),
        Some(&token),
        None,
    )
    .await;
    assert!(st_cancel == StatusCode::OK || st_cancel == StatusCode::NO_CONTENT);
}
