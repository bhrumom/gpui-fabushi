use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    extract::{Path as AxumPath, State as AxumState},
    http::{HeaderMap, Method, Request, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::Engine as _;
use fabushi_subscription::actor_jwt::{verify_actor_jwt, ActorJwtSigner, JwksDocument};
use fabushi_subscription::allowance::DAY_MS;
use fabushi_subscription::catalog::MICROS_PER_USD;
use fabushi_subscription::payments::alipay::{alipay_canonical_sign_content, alipay_sign_rsa2};
use fabushi_subscription::payments::stripe::sign_stripe_signature;
use fabushi_subscription::payments::wechat::{
    wechat_canonical_sign_message, wechat_encrypt_aead_aes_256_gcm, wechat_sign_rsa_sha256,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::{BillingPlanId, BillingSource, OpenCodeTokenBreakdown};
use gpui_telegram_server::db::billing_store::{
    personal_workspace_id, BillingRejection, CaptureUsageRequest, ReserveQuotaRequest,
};
use gpui_telegram_server::{build_router_with_state, config::ServerConfig, server::AppState};
use p256::ecdsa::signature::Signer as _;
use p256::pkcs8::EncodePublicKey as _;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

static ENV_RWLOCK: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

struct ScopedEnvVars {
    previous: Vec<(String, Option<String>)>,
}

impl ScopedEnvVars {
    fn set(vars: &[(&str, Option<&str>)]) -> Self {
        let mut previous = Vec::with_capacity(vars.len());
        for (key, value) in vars {
            previous.push(((*key).to_string(), std::env::var(key).ok()));
            unsafe {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
        Self { previous }
    }
}

impl Drop for ScopedEnvVars {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..).rev() {
            unsafe {
                match value {
                    Some(v) => std::env::set_var(&key, v),
                    None => std::env::remove_var(&key),
                }
            }
        }
    }
}

fn boot_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("billing_subs_e2e_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("billing_e2e.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.host = "127.0.0.1".to_string();
    cfg.port = 0;
    cfg.public_base_url = "https://billing.fabushi.test".to_string();
    cfg.ssrf_allow_private_nets = true;
    let state = Arc::new(AppState::try_new(cfg).expect("boot AppState"));
    let router = build_router_with_state(state.clone());
    (dir, state, router)
}

async fn http_req_full(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body_bytes: Option<Vec<u8>>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("valid method"))
        .uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body_bytes {
        Some(b) => Body::from(b),
        None => Body::empty(),
    };
    let req = builder.body(body).expect("build request");
    let resp = router.clone().oneshot(req).await.expect("oneshot request");
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, resp_headers, bytes)
}

async fn http_json_with_headers(
    router: &Router,
    method: &str,
    uri: &str,
    extra_headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut hdrs: Vec<(&str, &str)> = extra_headers.to_vec();
    let bytes = body.map(|v| {
        if !hdrs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            hdrs.push(("content-type", "application/json"));
        }
        v.to_string().into_bytes()
    });
    let (st, resp_hdrs, raw) = http_req_full(router, method, uri, &hdrs, bytes).await;
    let val = serde_json::from_slice::<Value>(&raw)
        .unwrap_or_else(|_| json!({ "_raw": String::from_utf8_lossy(&raw).to_string() }));
    (st, resp_hdrs, val)
}

async fn http_json(
    router: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let auth_val = bearer.map(|t| format!("Bearer {t}"));
    let mut hdrs = Vec::new();
    if let Some(ref a) = auth_val {
        hdrs.push(("authorization", a.as_str()));
    }
    let (st, _hdrs, val) = http_json_with_headers(router, method, uri, &hdrs, body).await;
    (st, val)
}

async fn register_user(router: &Router, username: &str) -> (u64, String) {
    let (st, val) = http_json(
        router,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword#2026",
            "first_name": username,
            "device_name": "billing_e2e_test",
            "auto_welcome": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register {username}: {val}");
    let uid = val["user_id"].as_u64().expect("user_id");
    let tok = val["token"].as_str().expect("token").to_string();
    (uid, tok)
}

fn generate_ephemeral_rsa2048_keypair() -> (String, String) {
    let priv_out = Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"])
        .output()
        .expect("openssl genpkey");
    assert!(priv_out.status.success());
    let priv_pem = String::from_utf8(priv_out.stdout).expect("utf8 priv pem");

    let mut pub_child = Command::new("openssl")
        .args(["pkey", "-pubout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("openssl pkey -pubout");
    pub_child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(priv_pem.as_bytes())
        .expect("write priv");
    let spki_pem = String::from_utf8(pub_child.wait_with_output().expect("pub out").stdout)
        .expect("utf8 spki pem");
    (priv_pem, spki_pem)
}

#[derive(Default)]
struct CapturedUpstreamCall {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

#[derive(Default)]
struct MockUpstreamRecorder {
    calls: Mutex<Vec<CapturedUpstreamCall>>,
}

async fn spawn_billing_mock_upstream() -> (String, Arc<MockUpstreamRecorder>) {
    let recorder = Arc::new(MockUpstreamRecorder::default());
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |AxumState(rec): AxumState<Arc<MockUpstreamRecorder>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let hdr_map: HashMap<String, String> = headers
                        .iter()
                        .filter_map(|(k, v)| {
                            v.to_str()
                                .ok()
                                .map(|s| (k.as_str().to_ascii_lowercase(), s.to_string()))
                        })
                        .collect();
                    rec.calls.lock().expect("lock calls").push(CapturedUpstreamCall {
                        path: "/v1/chat/completions".to_string(),
                        headers: hdr_map,
                        body: body.clone(),
                    });
                    let model = body["model"].as_str().unwrap_or("mock-model").to_string();
                    if body["stream"].as_bool() == Some(true) {
                        let c1 = json!({
                            "id": "chatcmpl-stream-1",
                            "object": "chat.completion.chunk",
                            "model": model,
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": "STREAM_OK" },
                                "finish_reason": Value::Null
                            }]
                        });
                        let c2 = json!({
                            "id": "chatcmpl-stream-1",
                            "object": "chat.completion.chunk",
                            "model": model,
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": 120,
                                "completion_tokens": 40,
                                "total_tokens": 160,
                                "prompt_tokens_details": { "cached_tokens": 20 },
                                "completion_tokens_details": { "reasoning_tokens": 10 }
                            }
                        });
                        return (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n"),
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "chatcmpl-billing-mock",
                            "object": "chat.completion",
                            "model": model,
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "MOCK_BILLING_OK" },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": 1000,
                                "completion_tokens": 500,
                                "total_tokens": 1500,
                                "prompt_tokens_details": { "cached_tokens": 200 },
                                "completion_tokens_details": { "reasoning_tokens": 100 }
                            }
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/v1beta/models/{*model_action}",
            post(
                |AxumState(rec): AxumState<Arc<MockUpstreamRecorder>>,
                 AxumPath(model_action): AxumPath<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let hdr_map: HashMap<String, String> = headers
                        .iter()
                        .filter_map(|(k, v)| {
                            v.to_str()
                                .ok()
                                .map(|s| (k.as_str().to_ascii_lowercase(), s.to_string()))
                        })
                        .collect();
                    rec.calls.lock().expect("lock calls").push(CapturedUpstreamCall {
                        path: format!("/v1beta/models/{model_action}"),
                        headers: hdr_map,
                        body,
                    });
                    (
                        StatusCode::OK,
                        Json(json!({
                            "candidates": [{
                                "content": { "role": "model", "parts": [{ "text": "MOCK_GEMINI_BILLING_OK" }] },
                                "finishReason": "STOP"
                            }],
                            "usageMetadata": {
                                "promptTokenCount": 400,
                                "candidatesTokenCount": 200,
                                "totalTokenCount": 600
                            }
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/v1/models",
            get(|| async { (StatusCode::OK, Json(json!({ "object": "list", "data": [] }))) }),
        )
        .with_state(recorder.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let port = listener.local_addr().expect("local_addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}/v1"), recorder)
}

#[tokio::test]
async fn v51_schema_idempotency_plans_and_workspace_summary() {
    let _env_read = ENV_RWLOCK.read().await;
    let (_dir, state, router) = boot_test_server();

    let expected_tables = [
        "billing_workspaces",
        "billing_workspace_members",
        "billing_subscriptions",
        "billing_credit_ledger",
        "billing_usage_reservations",
        "billing_go_allowance_windows",
        "billing_usage_events",
        "billing_budget_policies",
        "billing_invoices",
        "billing_api_keys",
        "billing_webhook_events",
        "provider_credentials",
        "billing_workspace_byok_providers",
    ];
    state
        .db
        .pool()
        .with_reader(|conn| {
            for tbl in expected_tables {
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                        [tbl],
                        |r| r.get(0),
                    )
                    .expect("query sqlite_master");
                assert!(exists, "expected V51 table `{tbl}` to exist");
            }
            Ok(())
        })
        .expect("verify tables");

    // Re-running migrations must be strictly idempotent.
    state
        .db
        .pool()
        .with_writer(|conn| gpui_telegram_server::db::migrations::run_migrations(conn))
        .expect("idempotent re-run migrations");

    let (st_plans, plans_val) = http_json(&router, "GET", "/api/v1/billing/plans", None, None).await;
    assert_eq!(st_plans, StatusCode::OK, "plans: {plans_val}");
    let plans = plans_val["plans"].as_array().expect("plans array");
    assert_eq!(plans.len(), 5);
    assert!(plans_val["models"].as_array().expect("models").len() >= 15);

    let (uid, tok) = register_user(&router, "v51_summary_user").await;
    let (st_sum, sum_val) =
        http_json(&router, "GET", "/api/v1/billing/summary", Some(&tok), None).await;
    assert_eq!(st_sum, StatusCode::OK, "summary: {sum_val}");
    assert_eq!(sum_val["workspace_id"].as_str(), Some(format!("ws_user_{uid}").as_str()));
    assert_eq!(sum_val["plan_tier"].as_str(), Some("free"));
    assert_eq!(sum_val["credit_balance_micros"].as_i64(), Some(0));
}

#[tokio::test]
async fn atomic_reserve_capture_idempotency_and_non_negative_clamping() {
    let _env_read = ENV_RWLOCK.read().await;
    let (_dir, state, router) = boot_test_server();
    let (uid, _tok) = register_user(&router, "atomic_reserve_user").await;
    let ws_id = personal_workspace_id(UserId(uid));
    let now_ms = chrono::Utc::now().timestamp_millis();

    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "atomic_reserve_user")
        .expect("provision ws");
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            MICROS_PER_USD, // $1.00
            0,
            Some("credit_init_1"),
            None,
            "Initial $1 credit",
        )
        .expect("credit $1");

    // 1. Reserve ~$0.60 (`claude-sonnet-4.5` $3/$15 per 1M -> 200k input = $0.60)
    let req1 = ReserveQuotaRequest {
        workspace_id: ws_id.clone(),
        user_id: UserId(uid),
        api_key_id: None,
        is_service_account: false,
        request_id: "req_idem_001".to_string(),
        model_id: "claude-sonnet-4.5".to_string(),
        provider_id: "anthropic".to_string(),
        preferred_source: Some(BillingSource::Balance),
        estimated_tokens: OpenCodeTokenBreakdown {
            input: 200_000,
            output: 0,
            ..Default::default()
        },
        custom_cost_override: None,
        reservation_ttl_ms: 60_000,
        now_ms,
    };
    let r1 = state.db.billing_reserve_inference_quota(&req1).expect("reserve 1");
    assert!(!r1.already_existed);
    assert_eq!(r1.reserved_micros, 600_000);

    // 2. Idempotent repeat with same request_id returns existing reservation without double-holding.
    let r1_dup = state
        .db
        .billing_reserve_inference_quota(&req1)
        .expect("idempotent reserve");
    assert!(r1_dup.already_existed);
    assert_eq!(r1_dup.reservation_id, r1.reservation_id);

    // 3. Second concurrent reservation needing $0.60 fails with InsufficientFunds ($0.40 left).
    let mut req2 = req1.clone();
    req2.request_id = "req_concurrent_002".to_string();
    let err = state
        .db
        .billing_reserve_inference_quota(&req2)
        .expect_err("must reject concurrent over-reservation");
    assert!(matches!(err, BillingRejection::InsufficientFunds { .. }));

    // 4. Releasing reservation 1 frees funds so reservation 2 now succeeds.
    let released = state
        .db
        .billing_release_reservation(&r1.reservation_id)
        .expect("release r1");
    assert!(released);
    let r2 = state
        .db
        .billing_reserve_inference_quota(&req2)
        .expect("reserve 2 after release");

    // 5. Capture actual usage costing $3.00 (> $1.00 balance) -> clamps to $1.00, balance == 0!
    let cap_req = CaptureUsageRequest {
        reservation_id: r2.reservation_id.clone(),
        provider_response_id: "resp_clamp_dedup_001".to_string(),
        api_key_id: None,
        session_id: Some("sess_clamp".to_string()),
        provider_id: "anthropic".to_string(),
        model_id: "claude-sonnet-4.5".to_string(),
        tokens: OpenCodeTokenBreakdown {
            input: 0,
            output: 200_000, // 200k * $15/1M = $3.00
            ..Default::default()
        },
        custom_cost_override: None,
        ttft_ms: Some(15),
        duration_ms: Some(120),
        now_ms: now_ms + 100,
    };
    let cap1 = state
        .db
        .billing_capture_inference_usage(&cap_req)
        .expect("capture clamp");
    assert!(!cap1.deduplicated);
    assert_eq!(cap1.list_cost_micros, 3 * MICROS_PER_USD);
    assert_eq!(cap1.charged_micros, MICROS_PER_USD);
    assert_eq!(cap1.balance_after_micros, 0);

    // 6. Duplicate provider_response_id deduplicates cleanly without double-charging.
    let cap2 = state
        .db
        .billing_capture_inference_usage(&cap_req)
        .expect("capture dedup");
    assert!(cap2.deduplicated);
    assert_eq!(cap2.balance_after_micros, 0);

    let ws = state
        .db
        .billing_get_workspace(&ws_id)
        .expect("get ws")
        .expect("ws exists");
    assert_eq!(ws.credit_balance_micros, 0);
}

#[tokio::test]
async fn go_three_windows_rate_limit_and_extra_usage_overflow() {
    let _env_write = ENV_RWLOCK.write().await;
    let (mock_base, _rec) = spawn_billing_mock_upstream().await;
    let _env = ScopedEnvVars::set(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&mock_base)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-hosted-test")),
    ]);

    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "go_windows_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    // 1. Unsubscribed user rejected with 403 EntitlementError on Go route.
    let (st_unsub, unsub_val) = http_json(
        &router,
        "POST",
        "/api/v1/inference/go/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "hi" }]
        })),
    )
    .await;
    assert_eq!(st_unsub, StatusCode::FORBIDDEN, "unsub go: {unsub_val}");
    assert_eq!(unsub_val["error"]["code"].as_str(), Some("EntitlementError"));

    // 2. Credit $20 and activate Go ($10/mo) -> $10 remaining balance.
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            20 * MICROS_PER_USD,
            0,
            Some("go_test_topup"),
            None,
            "Top-up for Go",
        )
        .expect("credit $20");
    let (st_sub, sub_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/subscription/pay-with-credit",
        Some(&tok),
        Some(json!({ "plan_id": "go" })),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "activate go: {sub_val}");

    // 3. Within Go allowance -> 200 OK, cost == 0, billing_source == "go".
    let (st_ok, ok_val) = http_json(
        &router,
        "POST",
        "/api/v1/inference/go/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "Hello Go" }]
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "go within limit: {ok_val}");
    assert_eq!(ok_val["usage"]["cost"].as_f64(), Some(0.0));
    assert_eq!(ok_val["usage"]["opencode"]["billing_source"].as_str(), Some("go"));

    // 4. Exhaust the 5h rolling window (200_000 PPM = 20% of $15 cap = $3.00 on deepseek-v3.2).
    let now_ms = chrono::Utc::now().timestamp_millis();
    let res_fill = state
        .db
        .billing_reserve_inference_quota(&ReserveQuotaRequest {
            workspace_id: ws_id.clone(),
            user_id: UserId(uid),
            api_key_id: None,
            is_service_account: false,
            request_id: "req_fill_go_rolling".to_string(),
            model_id: "deepseek-v3.2".to_string(),
            provider_id: "deepseek".to_string(),
            preferred_source: Some(BillingSource::Go),
            estimated_tokens: OpenCodeTokenBreakdown { input: 100, output: 100, ..Default::default() },
            custom_cost_override: None,
            reservation_ttl_ms: 60_000,
            now_ms,
        })
        .expect("reserve fill");
    state
        .db
        .billing_capture_inference_usage(&CaptureUsageRequest {
            reservation_id: res_fill.reservation_id,
            provider_response_id: "resp_fill_go_rolling".to_string(),
            api_key_id: None,
            session_id: None,
            provider_id: "deepseek".to_string(),
            model_id: "deepseek-v3.2".to_string(),
            tokens: OpenCodeTokenBreakdown {
                input: 5_000_000,  // $1.40
                output: 2_000_000, // $2.20 -> $3.60 total = 240_000 PPM (>20% rolling, <50% weekly)
                ..Default::default()
            },
            custom_cost_override: None,
            ttft_ms: None,
            duration_ms: None,
            now_ms: now_ms + 10,
        })
        .expect("capture fill");

    // 5. Next Go request returns 429 provider.go-limit with Retry-After + metadata.
    let auth_hdr = format!("Bearer {tok}");
    let (st_lim, hdrs_lim, lim_val) = http_json_with_headers(
        &router,
        "POST",
        "/api/v1/inference/go/v1/chat/completions",
        &[("authorization", &auth_hdr)],
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "Over rolling cap" }]
        })),
    )
    .await;
    assert_eq!(st_lim, StatusCode::TOO_MANY_REQUESTS, "go 429: {lim_val}");
    assert!(hdrs_lim.get("retry-after").is_some(), "missing Retry-After header");
    assert_eq!(lim_val["error"]["code"].as_str(), Some("provider.go-limit"));
    assert_eq!(lim_val["error"]["metadata"]["limitName"].as_str(), Some("rolling"));
    assert!(lim_val["error"]["metadata"]["workspace"].as_str().is_some());
    assert!(lim_val["error"]["metadata"]["resetsAt"].as_str().is_some());

    // 6. Enable Extra Usage -> overflows seamlessly to prepaid balance!
    let (st_ex, _) = http_json(
        &router,
        "POST",
        "/api/v1/billing/extra-usage",
        Some(&tok),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(st_ex, StatusCode::OK);

    let (st_ov, ov_val) = http_json(
        &router,
        "POST",
        "/api/v1/inference/go/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "Overflow to balance" }]
        })),
    )
    .await;
    assert_eq!(st_ov, StatusCode::OK, "extra usage overflow: {ov_val}");
    assert_eq!(ov_val["usage"]["opencode"]["billing_source"].as_str(), Some("balance"));
    assert!(ov_val["usage"]["cost"].as_f64().unwrap_or(0.0) > 0.0);

    // 7. Drain remaining credit balance to 0 -> next Go Extra Usage request returns 402!
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute(
                "UPDATE billing_workspaces SET credit_balance_micros = 0 WHERE workspace_id = ?1",
                [&ws_id],
            )
            .expect("zero balance");
            Ok(())
        })
        .expect("zero balance tx");

    let (st_402, val_402) = http_json(
        &router,
        "POST",
        "/api/v1/inference/go/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "Zero funds" }]
        })),
    )
    .await;
    assert_eq!(st_402, StatusCode::PAYMENT_REQUIRED, "expected 402: {val_402}");
    assert!(val_402["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("Insufficient account funds"));
}

#[tokio::test]
async fn multi_rail_webhooks_crypto_and_replay_protection() {
    let _env_write = ENV_RWLOCK.write().await;
    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "multi_rail_user").await;
    let ws_id = personal_workspace_id(UserId(uid));
    let (rsa_priv, rsa_spki) = generate_ephemeral_rsa2048_keypair();
    let wechat_v3_key = "0123456789abcdef0123456789abcdef";

    // Apple ES256 StoreKit 2 keypair
    let apple_sk = p256::ecdsa::SigningKey::from_slice(&[9u8; 32]).expect("p256 key");
    let apple_spki_b64 = base64::engine::general_purpose::STANDARD
        .encode(apple_sk.verifying_key().to_public_key_der().expect("spki").as_bytes());

    // 1. Unset STRIPE_WEBHOOK_SECRET fails closed with 503.
    {
        let _unset = ScopedEnvVars::set(&[("STRIPE_WEBHOOK_SECRET", None)]);
        let (st_503, _, _) = http_json_with_headers(
            &router,
            "POST",
            "/api/v1/billing/webhooks/stripe",
            &[("stripe-signature", "t=1,v1=deadbeef")],
            Some(json!({ "id": "evt_unconfigured", "type": "checkout.session.completed" })),
        )
        .await;
        assert_eq!(st_503, StatusCode::SERVICE_UNAVAILABLE);
    }

    let _env = ScopedEnvVars::set(&[
        ("STRIPE_SECRET_KEY", Some("sk_test_fabushi_billing")),
        ("STRIPE_WEBHOOK_SECRET", Some("whsec_fabushi_e2e_secret")),
        ("STRIPE_API_BASE", None),
        ("ALIPAY_PRIVATE_KEY", Some(&rsa_priv)),
        ("ALIPAY_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_MCH_ID", Some("1900001234")),
        ("WECHAT_PRIVATE_KEY", Some(&rsa_priv)),
        ("WECHAT_API_V3_KEY", Some(wechat_v3_key)),
        ("WECHAT_PLATFORM_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_API_BASE", None),
        ("APPLE_IAP_PUBLIC_KEY", Some(&apple_spki_b64)),
        ("GOOGLE_PLAY_PUBLIC_KEY", Some(&rsa_spki)),
    ]);

    // 2. Stripe Checkout ($50 top-up -> exact 4.6% + $0.31 = $2.61 fee -> $52.61 total)
    let (st_sc, sc_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/credits",
        Some(&tok),
        Some(json!({ "amount_usd_micros": 50 * MICROS_PER_USD, "rail": "stripe" })),
    )
    .await;
    assert_eq!(st_sc, StatusCode::OK, "stripe checkout: {sc_val}");
    assert_eq!(sc_val["subtotal_micros"].as_i64(), Some(50_000_000));
    assert_eq!(sc_val["fee_micros"].as_i64(), Some(2_610_000));
    assert_eq!(sc_val["total_micros"].as_i64(), Some(52_610_000));
    let stripe_order = sc_val["order_id"].as_str().expect("stripe order_id").to_string();

    let stripe_body = json!({
        "id": "evt_stripe_valid_001",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": "cs_live_1",
                "client_reference_id": stripe_order,
                "payment_status": "paid",
                "amount_total": 5261,
                "currency": "usd",
                "metadata": { "workspace_id": ws_id }
            }
        }
    })
    .to_string();
    let now_secs = chrono::Utc::now().timestamp();
    let good_sig = sign_stripe_signature("whsec_fabushi_e2e_secret", now_secs, stripe_body.as_bytes()).expect("sign stripe");
    let expired_sig = sign_stripe_signature("whsec_fabushi_e2e_secret", now_secs - 400, stripe_body.as_bytes()).expect("sign expired");

    let (st_tamper, _, _) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/stripe", &[("stripe-signature", "t=1700000000,v1=0000"), ("content-type", "application/json")], Some(stripe_body.as_bytes().to_vec())).await;
    assert_eq!(st_tamper, StatusCode::UNAUTHORIZED);
    let (st_exp, _, _) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/stripe", &[("stripe-signature", &expired_sig), ("content-type", "application/json")], Some(stripe_body.as_bytes().to_vec())).await;
    assert_eq!(st_exp, StatusCode::UNAUTHORIZED);

    let (st_sw1, _, sw1_bytes) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/stripe", &[("stripe-signature", &good_sig), ("content-type", "application/json")], Some(stripe_body.as_bytes().to_vec())).await;
    assert_eq!(st_sw1, StatusCode::OK);
    let sw1: Value = serde_json::from_slice(&sw1_bytes).expect("sw1 json");
    assert_eq!(sw1["deduplicated"].as_bool(), Some(false));
    assert_eq!(state.db.billing_get_workspace(&ws_id).unwrap().unwrap().credit_balance_micros, 50_000_000);

    let (st_sw2, _, sw2_bytes) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/stripe", &[("stripe-signature", &good_sig), ("content-type", "application/json")], Some(stripe_body.as_bytes().to_vec())).await;
    assert_eq!(st_sw2, StatusCode::OK);
    let sw2: Value = serde_json::from_slice(&sw2_bytes).expect("sw2 json");
    assert_eq!(sw2["deduplicated"].as_bool(), Some(true));
    assert_eq!(state.db.billing_get_workspace(&ws_id).unwrap().unwrap().credit_balance_micros, 50_000_000);

    // 3. Alipay RSA2 checkout & webhook (valid / tampered 401 / replay deduplicated)
    let (st_ali, ali_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok),
        Some(json!({ "plan_id": "go", "rail": "alipay", "currency": "CNY" })),
    )
    .await;
    assert_eq!(st_ali, StatusCode::OK, "alipay checkout: {ali_val}");
    let ali_order = ali_val["order_id"].as_str().expect("ali order_id").to_string();
    let mut ali_params = BTreeMap::new();
    ali_params.insert("notify_id".to_string(), "ali_notify_001".to_string());
    ali_params.insert("out_trade_no".to_string(), ali_order);
    ali_params.insert("total_amount".to_string(), "68.00".to_string());
    ali_params.insert("trade_no".to_string(), "2026120422001".to_string());
    ali_params.insert("trade_status".to_string(), "TRADE_SUCCESS".to_string());
    ali_params.insert("sign_type".to_string(), "RSA2".to_string());
    let ali_sig = alipay_sign_rsa2(&alipay_canonical_sign_content(&ali_params), &rsa_priv).expect("sign alipay");
    let mut ali_bad = ali_params.clone();
    ali_bad.insert("sign".to_string(), "AAAA".to_string());
    let (st_ab, _) = http_json(&router, "POST", "/api/v1/billing/webhooks/alipay", None, Some(json!(ali_bad))).await;
    assert_eq!(st_ab, StatusCode::UNAUTHORIZED);
    ali_params.insert("sign".to_string(), ali_sig);
    let (st_a1, a1) = http_json(&router, "POST", "/api/v1/billing/webhooks/alipay", None, Some(json!(ali_params))).await;
    assert_eq!(st_a1, StatusCode::OK, "alipay webhook: {a1}");
    assert_eq!(a1["deduplicated"].as_bool(), Some(false));
    let (st_a2, a2) = http_json(&router, "POST", "/api/v1/billing/webhooks/alipay", None, Some(json!(ali_params))).await;
    assert_eq!(st_a2, StatusCode::OK);
    assert_eq!(a2["deduplicated"].as_bool(), Some(true));

    // 4. WeChat Pay v3 checkout & AEAD_AES_256_GCM webhook (valid / tampered 401 / replay)
    let (st_wx, wx_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/credits",
        Some(&tok),
        Some(json!({ "amount_usd_micros": 10 * MICROS_PER_USD, "rail": "wechat", "currency": "USD" })),
    )
    .await;
    assert_eq!(st_wx, StatusCode::OK, "wechat checkout: {wx_val}");
    let wx_order = wx_val["order_id"].as_str().expect("wx order_id").to_string();
    let wx_plain = json!({
        "out_trade_no": wx_order,
        "transaction_id": "42000020261204",
        "trade_state": "SUCCESS",
        "amount": { "total": 1000 }
    })
    .to_string();
    let wx_ct = wechat_encrypt_aead_aes_256_gcm(wechat_v3_key.as_bytes(), b"transaction", b"12byte_nonce", wx_plain.as_bytes()).expect("wx encrypt");
    let wx_body = json!({
        "id": "wx_evt_001",
        "resource": { "ciphertext": wx_ct, "nonce": "12byte_nonce", "associated_data": "transaction" }
    })
    .to_string();
    let wx_ts = now_secs.to_string();
    let wx_sig = wechat_sign_rsa_sha256(&wechat_canonical_sign_message(&wx_ts, "wx_nonce_1", &wx_body), &rsa_priv).expect("sign wx");

    let (st_wxb, _, _) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/wechat", &[("wechatpay-timestamp", &wx_ts), ("wechatpay-nonce", "wx_nonce_1"), ("wechatpay-signature", "AAAA")], Some(wx_body.as_bytes().to_vec())).await;
    assert_eq!(st_wxb, StatusCode::UNAUTHORIZED);
    let (st_wx1, _, wx1_b) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/wechat", &[("wechatpay-timestamp", &wx_ts), ("wechatpay-nonce", "wx_nonce_1"), ("wechatpay-signature", &wx_sig)], Some(wx_body.as_bytes().to_vec())).await;
    assert_eq!(st_wx1, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&wx1_b).unwrap()["deduplicated"].as_bool(), Some(false));
    assert_eq!(state.db.billing_get_workspace(&ws_id).unwrap().unwrap().credit_balance_micros, 60_000_000);
    let (st_wx2, _, wx2_b) = http_req_full(&router, "POST", "/api/v1/billing/webhooks/wechat", &[("wechatpay-timestamp", &wx_ts), ("wechatpay-nonce", "wx_nonce_1"), ("wechatpay-signature", &wx_sig)], Some(wx_body.as_bytes().to_vec())).await;
    assert_eq!(st_wx2, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&wx2_b).unwrap()["deduplicated"].as_bool(), Some(true));

    // 5. Apple StoreKit 2 JWS & Google Play IAP verify + replay deduplication
    let a_hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"ES256","typ":"JWT"}"#);
    let a_pay = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"transactionId":"apple_tx_1","originalTransactionId":"apple_tx_1","productId":"fabushi.credits_10","bundleId":"com.fabushi.app","environment":"Production"}"#);
    let a_input = format!("{a_hdr}.{a_pay}");
    let a_sig: p256::ecdsa::Signature = apple_sk.sign(a_input.as_bytes());
    let a_jws = format!("{a_input}.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(a_sig.to_bytes()));
    let (st_ap1, ap1) = http_json(&router, "POST", "/api/v1/billing/iap/verify", Some(&tok), Some(json!({ "provider": "apple", "signed_transaction_info": a_jws }))).await;
    assert_eq!(st_ap1, StatusCode::OK, "apple iap: {ap1}");
    assert_eq!(ap1["deduplicated"].as_bool(), Some(false));
    let (st_ap2, ap2) = http_json(&router, "POST", "/api/v1/billing/iap/verify", Some(&tok), Some(json!({ "provider": "apple", "signed_transaction_info": a_jws }))).await;
    assert_eq!(st_ap2, StatusCode::OK);
    assert_eq!(ap2["deduplicated"].as_bool(), Some(true));

    let gp_data = r#"{"orderId":"GPA.999","packageName":"com.fabushi.app","productId":"fabushi.go_plus","purchaseTime":1796000000000,"purchaseState":0,"purchaseToken":"gp_tok_001"}"#;
    let gp_sig = alipay_sign_rsa2(gp_data, &rsa_priv).expect("sign gp");
    let (st_gp1, gp1) = http_json(&router, "POST", "/api/v1/billing/iap/verify", Some(&tok), Some(json!({ "provider": "google_play", "purchase_data": gp_data, "signature": gp_sig }))).await;
    assert_eq!(st_gp1, StatusCode::OK, "google iap: {gp1}");
    assert_eq!(gp1["deduplicated"].as_bool(), Some(false));
    let (st_gp2, gp2) = http_json(&router, "POST", "/api/v1/billing/iap/verify", Some(&tok), Some(json!({ "provider": "google_play", "purchase_data": gp_data, "signature": gp_sig }))).await;
    assert_eq!(st_gp2, StatusCode::OK);
    assert_eq!(gp2["deduplicated"].as_bool(), Some(true));
    assert_eq!(state.db.billing_get_workspace(&ws_id).unwrap().unwrap().plan_tier, BillingPlanId::GoPlus);
}

#[tokio::test]
async fn pay_with_credit_grace_retries_topup_recovery_cancel_auto_recharge_and_redeem() {
    let _env_read = ENV_RWLOCK.read().await;
    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "credit_grace_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "credit_grace_user")
        .expect("provision ws");
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            12 * MICROS_PER_USD,
            0,
            Some("init_12"),
            None,
            "Init $12",
        )
        .expect("credit $12");

    // 1. Pay-with-credit Go activation ($10 -> $2 remaining).
    let (st_pwc, pwc_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/subscription/pay-with-credit",
        Some(&tok),
        Some(json!({ "plan_id": "go" })),
    )
    .await;
    assert_eq!(st_pwc, StatusCode::OK, "pay-with-credit: {pwc_val}");
    let sub_id = pwc_val["subscription"]["sub_id"]
        .as_str()
        .expect("sub_id")
        .to_string();
    assert_eq!(pwc_val["credit_balance_micros"].as_i64(), Some(2 * MICROS_PER_USD));

    // 2. Insufficient balance renewal enters +1d / +3d grace_retry while staying active.
    let t0 = chrono::Utc::now().timestamp_millis() + 31 * DAY_MS;
    let r1 = state
        .db
        .billing_attempt_credit_renewal(&sub_id, t0)
        .expect("retry 0 -> +1d");
    assert!(!r1.renewed);
    assert_eq!(r1.subscription.status, "grace_retry");
    assert_eq!(r1.subscription.retry_attempt, 1);
    assert_eq!(r1.subscription.next_retry_at_ms, Some(t0 + DAY_MS));

    let r2 = state
        .db
        .billing_attempt_credit_renewal(&sub_id, t0 + DAY_MS)
        .expect("retry 1 -> +3d");
    assert!(!r2.renewed);
    assert_eq!(r2.subscription.status, "grace_retry");
    assert_eq!(r2.subscription.retry_attempt, 2);
    assert_eq!(r2.subscription.next_retry_at_ms, Some(t0 + 4 * DAY_MS));

    // 3. Topping up credits immediately recovers grace_retry subscription!
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            10 * MICROS_PER_USD,
            0,
            Some("recovery_topup"),
            None,
            "Top-up to recover grace_retry",
        )
        .expect("credit recovery");
    let (st_sum, sum_val) =
        http_json(&router, "GET", "/api/v1/billing/summary", Some(&tok), None).await;
    assert_eq!(st_sum, StatusCode::OK);
    assert_eq!(sum_val["subscription"]["status"].as_str(), Some("active"));
    assert_eq!(sum_val["subscription"]["retry_attempt"].as_u64(), Some(0));
    assert_eq!(sum_val["credit_balance_micros"].as_i64(), Some(2 * MICROS_PER_USD));

    // 4. Exhaust full +1d / +3d / +7d grace window on a second user -> expires to free!
    let (uid2, tok2) = register_user(&router, "grace_expire_user").await;
    let ws2 = personal_workspace_id(UserId(uid2));
    state.db.billing_ensure_personal_workspace(UserId(uid2), "grace_expire_user").unwrap();
    state.db.billing_credit_workspace(&ws2, UserId(uid2), "topup", 10 * MICROS_PER_USD, 0, Some("u2_init"), None, "u2").unwrap();
    let (_, pwc2) = http_json(&router, "POST", "/api/v1/billing/subscription/pay-with-credit", Some(&tok2), Some(json!({ "plan_id": "go" }))).await;
    let sub2 = pwc2["subscription"]["sub_id"].as_str().unwrap().to_string();
    let e0 = state.db.billing_attempt_credit_renewal(&sub2, t0).unwrap();
    assert_eq!(e0.subscription.next_retry_at_ms, Some(t0 + DAY_MS));
    let e1 = state.db.billing_attempt_credit_renewal(&sub2, t0 + DAY_MS).unwrap();
    assert_eq!(e1.subscription.next_retry_at_ms, Some(t0 + 4 * DAY_MS));
    let e2 = state.db.billing_attempt_credit_renewal(&sub2, t0 + 4 * DAY_MS).unwrap();
    assert_eq!(e2.subscription.next_retry_at_ms, Some(t0 + 11 * DAY_MS));
    let e3 = state.db.billing_attempt_credit_renewal(&sub2, t0 + 11 * DAY_MS).unwrap();
    assert_eq!(e3.subscription.status, "expired");
    assert_eq!(e3.workspace_plan_tier, BillingPlanId::Free);

    // 5. Cancel at period end + Auto-recharge config & failure disable.
    let (st_can, can_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/subscription/cancel",
        Some(&tok),
        Some(json!({ "immediate": false })),
    )
    .await;
    assert_eq!(st_can, StatusCode::OK, "cancel: {can_val}");
    assert_eq!(can_val["subscription"]["cancel_at_period_end"].as_bool(), Some(true));

    let (st_ar, ar_val) = http_json(
        &router,
        "PUT",
        "/api/v1/billing/auto-recharge",
        Some(&tok),
        Some(json!({
            "enabled": true,
            "trigger_usd_micros": 5 * MICROS_PER_USD,
            "topup_usd_micros": 20 * MICROS_PER_USD
        })),
    )
    .await;
    assert_eq!(st_ar, StatusCode::OK, "auto-recharge: {ar_val}");
    let disabled = state
        .db
        .billing_process_auto_recharge_failure(&ws_id, "card_declined")
        .expect("disable auto recharge")
        .expect("rule present");
    assert!(!disabled.enabled);
    assert_eq!(disabled.disabled_reason.as_deref(), Some("card_declined"));

    // 6. Redeem codes: Go days AND prepaid credits + replay rejection.
    state.db.create_redeem_code("FABUSHI-GO-15DAYS", 15, "go").expect("create go code");
    state.db.create_redeem_code("FABUSHI-CREDITS-25", 1, "credits_usd:25").expect("create credit code");

    let (st_rg, rg_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/redeem",
        Some(&tok2),
        Some(json!({ "code": "FABUSHI-GO-15DAYS" })),
    )
    .await;
    assert_eq!(st_rg, StatusCode::OK, "redeem go: {rg_val}");
    assert_eq!(rg_val["granted_plan"].as_str(), Some("go"));
    assert_eq!(rg_val["granted_days"].as_u64(), Some(15));
    let (st_rg_dup, _) = http_json(
        &router,
        "POST",
        "/api/v1/billing/redeem",
        Some(&tok2),
        Some(json!({ "code": "FABUSHI-GO-15DAYS" })),
    )
    .await;
    assert_eq!(st_rg_dup, StatusCode::BAD_REQUEST);

    let (st_rc, rc_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/redeem",
        Some(&tok2),
        Some(json!({ "code": "FABUSHI-CREDITS-25" })),
    )
    .await;
    assert_eq!(st_rc, StatusCode::OK, "redeem credits: {rc_val}");
    assert_eq!(rc_val["granted_credit_micros"].as_i64(), Some(25 * MICROS_PER_USD));
    assert_eq!(rc_val["new_credit_balance_micros"].as_i64(), Some(25 * MICROS_PER_USD));
    let (st_rc_dup, _) = http_json(
        &router,
        "POST",
        "/api/v1/billing/redeem",
        Some(&tok2),
        Some(json!({ "code": "FABUSHI-CREDITS-25" })),
    )
    .await;
    assert_eq!(st_rc_dup, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn scoped_api_keys_budgets_usage_limits_aliases_and_csv_export() {
    let _env_write = ENV_RWLOCK.write().await;
    let (mock_base, _rec) = spawn_billing_mock_upstream().await;
    let _env = ScopedEnvVars::set(&[("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&mock_base))]);

    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "keys_budgets_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    state.db.billing_ensure_personal_workspace(UserId(uid), "keys_budgets_user").unwrap();
    state
        .db
        .billing_credit_workspace(&ws_id, UserId(uid), "topup", 50 * MICROS_PER_USD, 0, Some("kb_init"), None, "Init $50")
        .unwrap();

    // 1. Create ReadOnly fb_sk_* key -> returns secret_once ONCE; list omits secret_once.
    let (st_ck, ck_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&tok),
        Some(json!({
            "name": "CI ReadOnly",
            "account_kind": "service_account",
            "permission_level": "read_only",
            "expires_in_days": 30
        })),
    )
    .await;
    assert_eq!(st_ck, StatusCode::CREATED, "create key: {ck_val}");
    let key_id = ck_val["key_id"].as_str().expect("key_id").to_string();
    let raw_key = ck_val["secret_once"].as_str().expect("secret_once").to_string();
    assert!(raw_key.starts_with("fb_sk_"));

    let (st_lk, lk_val) = http_json(&router, "GET", "/api/v1/billing/api-keys", Some(&tok), None).await;
    assert_eq!(st_lk, StatusCode::OK);
    let listed = lk_val["api_keys"].as_array().expect("api_keys array");
    assert_eq!(listed.len(), 1);
    assert!(listed[0].get("secret_once").is_none());

    // 2. ReadOnly key allowed on models:read & usage:read, blocked 403 on models:request & budgets!
    let (st_mr, _) = http_json(&router, "GET", "/api/v1/inference/models", Some(&raw_key), None).await;
    assert_eq!(st_mr, StatusCode::OK);
    let (st_ur, _) = http_json(&router, "GET", "/api/v1/billing/usage/limits", Some(&raw_key), None).await;
    assert_eq!(st_ur, StatusCode::OK);
    let (st_mreq, _) = http_json(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&raw_key),
        Some(json!({ "model": "claude-sonnet-4.5", "messages": [{ "role": "user", "content": "blocked" }] })),
    )
    .await;
    assert_eq!(st_mreq, StatusCode::FORBIDDEN);
    let (st_bw, _) = http_json(
        &router,
        "POST",
        "/api/v1/billing/budgets",
        Some(&raw_key),
        Some(json!({ "audience_type": "workspace", "monthly_limit_micros": 1_000_000 })),
    )
    .await;
    assert_eq!(st_bw, StatusCode::FORBIDDEN);

    // 3. Revoked & expired keys return 401.
    let (st_rev, _) = http_json(&router, "DELETE", &format!("/api/v1/billing/api-keys/{key_id}"), Some(&tok), None).await;
    assert_eq!(st_rev, StatusCode::OK);
    let (st_after_rev, _) = http_json(&router, "GET", "/api/v1/inference/models", Some(&raw_key), None).await;
    assert_eq!(st_after_rev, StatusCode::UNAUTHORIZED);

    let (_, ck2) = http_json(&router, "POST", "/api/v1/billing/api-keys", Some(&tok), Some(json!({ "name": "Expiring", "permission_level": "all", "expires_in_days": 1 }))).await;
    let key2_id = ck2["key_id"].as_str().unwrap().to_string();
    let raw_key2 = ck2["secret_once"].as_str().unwrap().to_string();
    state.db.pool().with_writer(|conn| {
        conn.execute("UPDATE billing_api_keys SET expires_at_ms = 1 WHERE key_id = ?1", [&key2_id]).unwrap();
        Ok(())
    }).unwrap();
    let (st_exp_key, _) = http_json(&router, "GET", "/api/v1/inference/models", Some(&raw_key2), None).await;
    assert_eq!(st_exp_key, StatusCode::UNAUTHORIZED);

    // 4. Budgets CRUD + strictest overlapping budget -> 429 Policy budget exceeded.
    let (st_b1, b1) = http_json(&router, "POST", "/api/v1/billing/budgets", Some(&tok), Some(json!({ "name": "Loose", "audience_type": "workspace", "monthly_limit_micros": 10 * MICROS_PER_USD }))).await;
    assert_eq!(st_b1, StatusCode::CREATED);
    let (st_b2, b2) = http_json(&router, "POST", "/api/v1/billing/budgets", Some(&tok), Some(json!({ "name": "Strict", "audience_type": "all_members", "monthly_limit_micros": 1_000 }))).await;
    assert_eq!(st_b2, StatusCode::CREATED);
    let strict_id = b2["policy_id"].as_str().unwrap().to_string();

    let (st_bl, bl) = http_json(&router, "GET", "/api/v1/billing/budgets", Some(&tok), None).await;
    assert_eq!(st_bl, StatusCode::OK);
    assert_eq!(bl["budgets"].as_array().unwrap().len(), 2);

    let (st_bp, bp) = http_json(&router, "PATCH", &format!("/api/v1/billing/budgets/{strict_id}"), Some(&tok), Some(json!({ "monthly_limit_micros": 500 }))).await;
    assert_eq!(st_bp, StatusCode::OK);
    assert_eq!(bp["monthly_limit_micros"].as_i64(), Some(500));

    let auth_hdr = format!("Bearer {tok}");
    let (st_429, hdrs_429, val_429) = http_json_with_headers(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        &[("authorization", &auth_hdr)],
        Some(json!({ "model": "claude-sonnet-4.5", "messages": [{ "role": "user", "content": "over strict budget" }] })),
    )
    .await;
    assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS, "budget 429: {val_429}");
    assert!(hdrs_429.get("retry-after").is_some());
    assert_eq!(val_429["error"]["message"].as_str(), Some("Policy budget exceeded"));

    let (st_bd, _) = http_json(&router, "DELETE", &format!("/api/v1/billing/budgets/{strict_id}"), Some(&tok), None).await;
    assert_eq!(st_bd, StatusCode::OK);
    let (st_pass, _) = http_json(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some(json!({ "model": "claude-sonnet-4.5", "messages": [{ "role": "user", "content": "now under loose budget" }] })),
    )
    .await;
    assert_eq!(st_pass, StatusCode::OK);
    let _ = b1;

    // 5. Usage limits aliases (/api/v1/billing/usage/limits, /api/experimental/usage/limits, /api/v1/inference/go/v1/usage) + CSV/JSON export.
    let (st_go, _) = http_json(&router, "POST", "/api/v1/billing/subscription/pay-with-credit", Some(&tok), Some(json!({ "plan_id": "go" }))).await;
    assert_eq!(st_go, StatusCode::OK);
    for path in ["/api/v1/billing/usage/limits", "/api/experimental/usage/limits"] {
        let (st, lim) = http_json(&router, "GET", path, Some(&tok), None).await;
        assert_eq!(st, StatusCode::OK, "{path}: {lim}");
        assert!(lim["workspace"]["usageURL"].as_str().is_some());
        assert!(lim["go"]["rolling"]["resetsAt"].as_str().is_some());
        assert!(lim["go"]["weekly"]["resetsAt"].as_str().is_some());
        assert!(lim["go"]["monthly"]["resetsAt"].as_str().is_some());
    }
    let (st_gu, gu) = http_json(&router, "GET", "/api/v1/inference/go/v1/usage", Some(&tok), None).await;
    assert_eq!(st_gu, StatusCode::OK, "go usage: {gu}");
    assert!(gu["usage"]["rolling"]["resetsAt"].as_str().is_some());

    let (st_csv, csv_hdrs, csv_bytes) = http_req_full(&router, "GET", "/api/v1/billing/usage/export?days=30&format=csv", &[("authorization", &auth_hdr)], None).await;
    assert_eq!(st_csv, StatusCode::OK);
    assert!(csv_hdrs.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").contains("text/csv"));
    let csv_text = String::from_utf8(csv_bytes).expect("utf8 csv");
    assert!(csv_text.starts_with("event_id,timestamp_rfc3339,workspace_id,"));
    assert!(csv_text.contains("claude-sonnet-4.5"), "CSV missing recorded event: {csv_text}");

    let (st_ej, ej) = http_json(&router, "GET", "/api/v1/billing/usage/export?days=30&format=json", Some(&tok), None).await;
    assert_eq!(st_ej, StatusCode::OK);
    assert!(!ej["rows"].as_array().expect("rows").is_empty());
}

#[tokio::test]
async fn metered_gateway_free_attestation_cost_telemetry_and_byok_actor_jwt_jwks() {
    let _env_write = ENV_RWLOCK.write().await;
    let (mock_base, recorder) = spawn_billing_mock_upstream().await;
    let signer_fixture = ActorJwtSigner::generate().expect("generate P-256 fixture");
    let signer_pem = signer_fixture.to_pkcs8_pem().expect("export pkcs8 pem");
    let _env = ScopedEnvVars::set(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&mock_base)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-hosted-platform")),
        ("BILLING_ACTOR_JWT_PRIVATE_KEY", Some(&signer_pem)),
    ]);

    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "byok_jwt_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    // 1. `apiKey: "public"` WITHOUT X-OpenCode-Client / X-Fabushi-Client -> 403!
    let (st_no_att, _, no_att_val) = http_json_with_headers(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        &[("authorization", "Bearer public")],
        Some(json!({
            "model": "big-pickle",
            "messages": [{ "role": "user", "content": "unattested free call" }]
        })),
    )
    .await;
    assert_eq!(st_no_att, StatusCode::FORBIDDEN, "unattested free: {no_att_val}");
    assert_eq!(
        no_att_val["error"]["code"].as_str(),
        Some("client_attestation_required")
    );

    // 2. `apiKey: "public"` WITH X-OpenCode-Client on curated free model -> 200 OK, cost == 0!
    let (st_free, _, free_val) = http_json_with_headers(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        &[
            ("authorization", "Bearer public"),
            ("x-opencode-client", "opencode-desktop/1.2"),
        ],
        Some(json!({
            "model": "big-pickle",
            "messages": [{ "role": "user", "content": "attested free call" }]
        })),
    )
    .await;
    assert_eq!(st_free, StatusCode::OK, "attested free: {free_val}");
    assert_eq!(free_val["usage"]["cost"].as_f64(), Some(0.0));
    assert_eq!(
        free_val["usage"]["opencode"]["billing_source"].as_str(),
        Some("free")
    );

    // 3. `apiKey: "public"` WITH attestation on a PAID model -> 401 Unauthorized!
    let (st_paid_pub, _, _) = http_json_with_headers(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        &[
            ("authorization", "Bearer public"),
            ("x-fabushi-client", "fabushi-desktop/2.2"),
        ],
        Some(json!({
            "model": "claude-sonnet-4.5",
            "messages": [{ "role": "user", "content": "paid model anonymously" }]
        })),
    )
    .await;
    assert_eq!(st_paid_pub, StatusCode::UNAUTHORIZED);

    // 4. Hosted JSON & SSE completions + Gemini generateContent attach usage.cost & usage.opencode!
    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "byok_jwt_user")
        .unwrap();
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            20 * MICROS_PER_USD,
            0,
            Some("byok_jwt_topup"),
            None,
            "Credit $20",
        )
        .unwrap();

    let (st_json, json_val) = http_json(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "claude-sonnet-4.5",
            "messages": [{ "role": "user", "content": "non-stream paid" }]
        })),
    )
    .await;
    assert_eq!(st_json, StatusCode::OK, "hosted json: {json_val}");
    assert!(json_val["usage"]["cost"].as_f64().unwrap_or(0.0) > 0.0);
    assert_eq!(
        json_val["usage"]["opencode"]["billing_source"].as_str(),
        Some("balance")
    );
    assert_eq!(json_val["usage"]["opencode"]["tokens"]["input"].as_u64(), Some(1000));
    assert_eq!(json_val["usage"]["opencode"]["tokens"]["reasoning"].as_u64(), Some(100));

    let auth_hdr = format!("Bearer {tok}");
    let (st_sse, sse_hdrs, sse_bytes) = http_req_full(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        &[
            ("authorization", &auth_hdr),
            ("content-type", "application/json"),
        ],
        Some(
            json!({
                "model": "claude-sonnet-4.5",
                "stream": true,
                "messages": [{ "role": "user", "content": "stream paid" }]
            })
            .to_string()
            .into_bytes(),
        ),
    )
    .await;
    assert_eq!(st_sse, StatusCode::OK);
    assert!(sse_hdrs
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .contains("text/event-stream"));
    let sse_text = String::from_utf8(sse_bytes).expect("utf8 sse");
    assert!(sse_text.contains("STREAM_OK"));
    assert!(sse_text.contains("\"opencode\""));
    assert!(sse_text.contains("\"cost\""));
    assert!(sse_text.contains("[DONE]"));

    let (st_gem, gem_val) = http_json(
        &router,
        "POST",
        "/api/v1/inference/google/v1beta/models/gemini-2.5-pro:generateContent",
        Some(&tok),
        Some(json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Hello Gemini" }] }]
        })),
    )
    .await;
    assert_eq!(st_gem, StatusCode::OK, "gemini hosted: {gem_val}");
    assert!(gem_val["candidates"].is_array());
    assert!(gem_val["usageMetadata"]["promptTokenCount"].as_u64().is_some());
    assert!(gem_val["usage"]["cost"].as_f64().unwrap_or(0.0) > 0.0);
    assert_eq!(gem_val["usage"]["opencode"]["billing_source"].as_str(), Some("balance"));

    // 5. Workspace `console-<slug>` BYOK with send_identity = true:
    //    spoofed x-opencode-* headers stripped, authentic ES256 x-opencode-actor JWT verified via JWKS!
    let (st_byok_up, byok_up) = http_json(
        &router,
        "POST",
        "/api/v1/billing/byok-providers",
        Some(&tok),
        Some(json!({
            "slug": "corp-openai",
            "provider_kind": "openai",
            "display_name": "Corp OpenAI",
            "base_url": mock_base,
            "api_key_secret": "sk-corp-byok-secret-xyz",
            "send_identity": true,
            "models": ["gpt-5"],
            "enabled": true
        })),
    )
    .await;
    assert_eq!(st_byok_up, StatusCode::CREATED, "upsert byok: {byok_up}");

    let (st_byok, _, byok_val) = http_json_with_headers(
        &router,
        "POST",
        "/api/v1/inference/openai/v1/chat/completions",
        &[
            ("authorization", &auth_hdr),
            ("x-opencode-actor", "spoofed-actor-token"),
            ("x-opencode-user", "evil-spoofed-user"),
            ("x-opencode-org-id", &ws_id),
        ],
        Some(json!({
            "model": "console-corp-openai/gpt-5",
            "messages": [{ "role": "user", "content": "BYOK identity test" }]
        })),
    )
    .await;
    assert_eq!(st_byok, StatusCode::OK, "byok completion: {byok_val}");
    assert_eq!(byok_val["usage"]["cost"].as_f64(), Some(0.0));
    assert_eq!(byok_val["usage"]["opencode"]["billing_source"].as_str(), Some("byok"));

    let (last_path, last_body, last_call) = {
        let guard = recorder.calls.lock().expect("lock calls");
        let rec = guard.last().expect("recorded BYOK call");
        (rec.path.clone(), rec.body.clone(), rec.headers.clone())
    };
    assert_eq!(last_path, "/v1/chat/completions");
    assert_eq!(last_body["model"].as_str(), Some("gpt-5"));
    assert_eq!(
        last_call.get("authorization").map(String::as_str),
        Some("Bearer sk-corp-byok-secret-xyz")
    );
    assert!(
        !last_call.contains_key("x-opencode-user"),
        "spoofed x-opencode-user MUST be stripped before BYOK forwarding: {last_call:?}"
    );
    assert!(
        !last_call.contains_key("x-opencode-org-id"),
        "spoofed x-opencode-org-id MUST be stripped before BYOK forwarding: {last_call:?}"
    );
    let actor_jwt = last_call
        .get("x-opencode-actor")
        .expect("fresh x-opencode-actor JWT must be attached");
    assert_ne!(actor_jwt, "spoofed-actor-token");

    // Fetch JWKS endpoint and cryptographically verify ES256 signature & claims!
    let (st_jwks, jwks_val) = http_json(
        &router,
        "GET",
        "/api/v1/inference/.well-known/jwks.json",
        None,
        None,
    )
    .await;
    assert_eq!(st_jwks, StatusCode::OK, "jwks: {jwks_val}");
    let jwks: JwksDocument = serde_json::from_value(jwks_val).expect("parse JwksDocument");
    assert_eq!(jwks.keys.len(), 1);
    assert_eq!(jwks.keys[0].kid, signer_fixture.kid());

    let claims = verify_actor_jwt(actor_jwt, &jwks, chrono::Utc::now().timestamp())
        .expect("verify ES256 x-opencode-actor JWT against JWKS");
    assert_eq!(claims.sub, format!("user_{uid}"));
    assert_eq!(claims.workspace_id, ws_id);
    assert_eq!(claims.provider_slug.as_deref(), Some("console-corp-openai"));
    assert_eq!(claims.exp - claims.iat, 120);
}

#[derive(Default)]
struct MockStripeRecorder {
    form_bodies: Mutex<Vec<String>>,
}

async fn spawn_mock_stripe_server() -> (String, Arc<MockStripeRecorder>) {
    let rec = Arc::new(MockStripeRecorder::default());
    let app = Router::new()
        .route(
            "/v1/checkout/sessions",
            post(
                |AxumState(r): AxumState<Arc<MockStripeRecorder>>, body: String| async move {
                    r.form_bodies.lock().expect("lock").push(body);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": "cs_mock_stripe_123",
                            "url": "https://checkout.stripe.test/c/pay/cs_mock_stripe_123"
                        })),
                    )
                },
            ),
        )
        .with_state(rec.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock stripe");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}"), rec)
}

#[tokio::test]
async fn v214_stripe_subscription_vs_onetime_payment_methods_and_order_polling() {
    let _env_write = ENV_RWLOCK.write().await;
    let (stripe_base, stripe_rec) = spawn_mock_stripe_server().await;
    let _env = ScopedEnvVars::set(&[
        ("STRIPE_SECRET_KEY", Some("sk_test_v214_methods")),
        ("STRIPE_WEBHOOK_SECRET", Some("whsec_v214_methods")),
        ("STRIPE_API_BASE", Some(&stripe_base)),
        ("STRIPE_FORCE_UPSTREAM", Some("true")),
    ]);

    let (_dir, state, router) = boot_test_server();
    let (uid_a, tok_a) = register_user(&router, "v214_stripe_user_a").await;
    let (_uid_b, tok_b) = register_user(&router, "v214_stripe_user_b").await;
    let ws_a = personal_workspace_id(UserId(uid_a));

    // 1. Recurring monthly subscription (`duration_days: None`) MUST use mode=subscription
    //    and NEVER pass `alipay` or `wechat_pay` in payment_method_types!
    let (st_sub, sub_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok_a),
        Some(json!({ "plan_id": "go", "rail": "stripe" })),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "stripe sub: {sub_val}");
    assert!(sub_val["invoice_id"].as_str().is_some());
    assert!(sub_val["poll_url"].as_str().unwrap_or("").contains("/api/v1/billing/orders/"));
    {
        let bodies = stripe_rec.form_bodies.lock().expect("lock");
        let form = bodies.last().expect("captured sub form");
        assert!(form.contains("mode=subscription"), "expected mode=subscription: {form}");
        assert!(form.contains("card"), "expected card: {form}");
        assert!(form.contains("link"), "expected link: {form}");
        assert!(!form.contains("alipay"), "recurring subscription MUST NOT pass alipay: {form}");
        assert!(
            !form.contains("wechat_pay"),
            "recurring subscription MUST NOT pass wechat_pay: {form}"
        );
    }

    // 2. 90-day time pass (`duration_days: 90`) MUST use mode=payment with 5% discount ($28.50)
    //    AND include alipay/wechat_pay!
    let (st_pass, pass_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok_a),
        Some(json!({ "plan_id": "go", "rail": "stripe", "duration_days": 90 })),
    )
    .await;
    assert_eq!(st_pass, StatusCode::OK, "stripe 90d pass: {pass_val}");
    assert_eq!(pass_val["total_micros"].as_i64(), Some(28_500_000));
    let pass_order_id = pass_val["order_id"].as_str().expect("pass order_id").to_string();
    {
        let bodies = stripe_rec.form_bodies.lock().expect("lock");
        let form = bodies.last().expect("captured pass form");
        assert!(form.contains("mode=payment"), "expected mode=payment for pass: {form}");
        assert!(form.contains("alipay"), "one-time pass should allow alipay: {form}");
        assert!(form.contains("wechat_pay"), "one-time pass should allow wechat_pay: {form}");
    }

    // 3. GET /api/v1/billing/orders/{order_id}: owner sees open order; another user gets 404 (no IDOR).
    let order_path = format!("/api/v1/billing/orders/{pass_order_id}");
    let (st_ord_b, _) = http_json(&router, "GET", &order_path, Some(&tok_b), None).await;
    assert_eq!(st_ord_b, StatusCode::NOT_FOUND, "cross-workspace order poll must 404");

    let (st_ord_a1, ord_a1) = http_json(&router, "GET", &order_path, Some(&tok_a), None).await;
    assert_eq!(st_ord_a1, StatusCode::OK, "owner order poll: {ord_a1}");
    assert_eq!(ord_a1["status"].as_str(), Some("open"));
    assert_eq!(ord_a1["plan_id"].as_str(), Some("go"));
    assert_eq!(ord_a1["total_micros"].as_i64(), Some(28_500_000));

    // 4. Verified Stripe webhook fulfills 90-day pass -> order status transitions to paid & sub lasts 90d!
    let wh_body = json!({
        "id": "evt_v214_pass_90d",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": "cs_mock_stripe_123",
                "client_reference_id": pass_order_id,
                "payment_status": "paid",
                "amount_total": 2850,
                "currency": "usd",
                "metadata": { "workspace_id": ws_a }
            }
        }
    })
    .to_string();
    let now_secs = chrono::Utc::now().timestamp();
    let sig = sign_stripe_signature("whsec_v214_methods", now_secs, wh_body.as_bytes())
        .expect("sign stripe");
    let (st_wh, _, _) = http_req_full(
        &router,
        "POST",
        "/api/v1/billing/webhooks/stripe",
        &[
            ("stripe-signature", &sig),
            ("content-type", "application/json"),
        ],
        Some(wh_body.into_bytes()),
    )
    .await;
    assert_eq!(st_wh, StatusCode::OK);

    let (st_ord_a2, ord_a2) = http_json(&router, "GET", &order_path, Some(&tok_a), None).await;
    assert_eq!(st_ord_a2, StatusCode::OK);
    assert_eq!(ord_a2["status"].as_str(), Some("paid"));
    assert!(ord_a2["paid_at_ms"].as_i64().is_some());

    let (st_sum, sum_val) =
        http_json(&router, "GET", "/api/v1/billing/summary", Some(&tok_a), None).await;
    assert_eq!(st_sum, StatusCode::OK);
    let sub_start = sum_val["subscription"]["current_period_start_ms"].as_i64().unwrap();
    let sub_end = sum_val["subscription"]["current_period_end_ms"].as_i64().unwrap();
    assert_eq!(sub_end - sub_start, 90 * DAY_MS);
    assert_eq!(sum_val["subscription"]["cancel_at_period_end"].as_bool(), Some(true));
    let _ = state;
}

#[tokio::test]
async fn v214_cny_locked_fx_credit_topup_and_time_pass_pricing() {
    let _env_write = ENV_RWLOCK.write().await;
    let (rsa_priv, rsa_spki) = generate_ephemeral_rsa2048_keypair();
    let wechat_v3_key = "fedcba9876543210fedcba9876543210";
    let _env = ScopedEnvVars::set(&[
        ("FABUSHI_CNY_PER_USD_FEN", Some("720")),
        ("ALIPAY_PRIVATE_KEY", Some(&rsa_priv)),
        ("ALIPAY_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_MCH_ID", Some("1900009999")),
        ("WECHAT_PRIVATE_KEY", Some(&rsa_priv)),
        ("WECHAT_API_V3_KEY", Some(wechat_v3_key)),
        ("WECHAT_PLATFORM_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_API_BASE", None),
        ("WECHAT_USE_LIVE_API", Some("false")),
    ]);

    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "v214_cny_fx_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    // 1. Alipay credit top-up ($10 USD) without currency override defaults to locked CNY (¥72.00)
    //    and records credited_usd_micros = 10_000_000.
    let (st_ali, ali_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/credits",
        Some(&tok),
        Some(json!({ "amount_usd_micros": 10 * MICROS_PER_USD, "rail": "alipay" })),
    )
    .await;
    assert_eq!(st_ali, StatusCode::OK, "alipay cny credits: {ali_val}");
    assert_eq!(ali_val["currency"].as_str(), Some("CNY"));
    assert_eq!(ali_val["total_micros"].as_i64(), Some(72_000_000));
    assert_eq!(ali_val["fee_micros"].as_i64(), Some(0));
    assert_eq!(ali_val["credited_usd_micros"].as_i64(), Some(10_000_000));
    assert_eq!(ali_val["cny_per_usd_fen"].as_i64(), Some(720));
    let ali_order = ali_val["order_id"].as_str().expect("ali order").to_string();

    // Verified Alipay webhook for ¥72.00 credits EXACTLY $10.00 USD (NOT $72.00)!
    let mut ali_params = BTreeMap::new();
    ali_params.insert("notify_id".to_string(), "ali_fx_notify_001".to_string());
    ali_params.insert("out_trade_no".to_string(), ali_order);
    ali_params.insert("total_amount".to_string(), "72.00".to_string());
    ali_params.insert("trade_no".to_string(), "202612070001".to_string());
    ali_params.insert("trade_status".to_string(), "TRADE_SUCCESS".to_string());
    ali_params.insert("sign_type".to_string(), "RSA2".to_string());
    let sig = alipay_sign_rsa2(&alipay_canonical_sign_content(&ali_params), &rsa_priv)
        .expect("sign alipay");
    ali_params.insert("sign".to_string(), sig);
    let (st_awh, awh_val) =
        http_json(&router, "POST", "/api/v1/billing/webhooks/alipay", None, Some(json!(ali_params)))
            .await;
    assert_eq!(st_awh, StatusCode::OK, "alipay fx webhook: {awh_val}");
    assert_eq!(
        state.db.billing_get_workspace(&ws_id).unwrap().unwrap().credit_balance_micros,
        10_000_000
    );

    // 2. WeChat 365-day Go Plus annual pass (12 * ¥268 * 0.85 = ¥2,733.60 = 273_360 fen)
    let (st_wx, wx_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok),
        Some(json!({ "plan_id": "go_plus", "rail": "wechat", "duration_days": 365 })),
    )
    .await;
    assert_eq!(st_wx, StatusCode::OK, "wechat 365d pass: {wx_val}");
    assert_eq!(wx_val["currency"].as_str(), Some("CNY"));
    assert_eq!(wx_val["total_micros"].as_i64(), Some(2_733_600_000));
    let wx_order = wx_val["order_id"].as_str().expect("wx order").to_string();

    let wx_plain = json!({
        "out_trade_no": wx_order,
        "transaction_id": "42000020261207",
        "trade_state": "SUCCESS",
        "amount": { "total": 273_360 }
    })
    .to_string();
    let wx_ct = wechat_encrypt_aead_aes_256_gcm(
        wechat_v3_key.as_bytes(),
        b"transaction",
        b"12byte_wx_fx",
        wx_plain.as_bytes(),
    )
    .expect("wx encrypt");
    let wx_body = json!({
        "id": "wx_evt_365d_pass",
        "resource": {
            "ciphertext": wx_ct,
            "nonce": "12byte_wx_fx",
            "associated_data": "transaction"
        }
    })
    .to_string();
    let wx_ts = chrono::Utc::now().timestamp().to_string();
    let wx_sig = wechat_sign_rsa_sha256(
        &wechat_canonical_sign_message(&wx_ts, "wx_nonce_365", &wx_body),
        &rsa_priv,
    )
    .expect("sign wx");
    let (st_wwh, _, _) = http_req_full(
        &router,
        "POST",
        "/api/v1/billing/webhooks/wechat",
        &[
            ("wechatpay-timestamp", &wx_ts),
            ("wechatpay-nonce", "wx_nonce_365"),
            ("wechatpay-signature", &wx_sig),
        ],
        Some(wx_body.into_bytes()),
    )
    .await;
    assert_eq!(st_wwh, StatusCode::OK);
    let (_, sum_after) =
        http_json(&router, "GET", "/api/v1/billing/summary", Some(&tok), None).await;
    assert_eq!(sum_after["plan_tier"].as_str(), Some("go_plus"));
    let dur = sum_after["subscription"]["current_period_end_ms"].as_i64().unwrap()
        - sum_after["subscription"]["current_period_start_ms"].as_i64().unwrap();
    assert_eq!(dur, 365 * DAY_MS);

    // 3. Credit-balance 90-day time pass (5% discount: $28.50)
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            30 * MICROS_PER_USD,
            0,
            Some("credit_pass_topup"),
            None,
            "Extra $30",
        )
        .unwrap();
    let (st_cp, cp_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok),
        Some(json!({ "plan_id": "go", "rail": "credit", "duration_days": 90 })),
    )
    .await;
    assert_eq!(st_cp, StatusCode::OK, "credit 90d pass: {cp_val}");
    assert_eq!(cp_val["total_micros"].as_i64(), Some(28_500_000));
    assert_eq!(
        state.db.billing_get_workspace(&ws_id).unwrap().unwrap().credit_balance_micros,
        11_500_000
    );
}

#[tokio::test]
async fn v214_billing_landing_pages_xss_escaping_and_portal_fallback() {
    let _env_write = ENV_RWLOCK.write().await;
    let _env = ScopedEnvVars::set(&[("STRIPE_SECRET_KEY", None)]);
    let (_dir, _state, router) = boot_test_server();

    let xss_cases = [
        ("/billing/success?order_id=%3Cscript%3Ealert(1)%3C/script%3E", "&lt;script&gt;", "fabushi://billing/success"),
        ("/billing/cancel?order_id=%22%3E%3Cimg%20src=x%20onerror=alert(1)%3E", "&quot;&gt;&lt;img", "fabushi://billing/cancel"),
        ("/billing/portal?workspace_id=%3Csvg%20onload=alert(1)%3E", "&lt;svg", "fabushi://billing/portal"),
    ];
    for (uri, expected_escaped, expected_deeplink) in xss_cases {
        let (st, hdrs, bytes) = http_req_full(&router, "GET", uri, &[], None).await;
        assert_eq!(st, StatusCode::OK, "landing page {uri}");
        assert!(hdrs.get("content-type").unwrap().to_str().unwrap().contains("text/html"));
        assert_eq!(hdrs.get("x-frame-options").unwrap().to_str().unwrap(), "DENY");
        assert!(hdrs
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("default-src 'none'"));
        let html = String::from_utf8(bytes).expect("utf8 html");
        assert!(!html.contains("<script>"), "raw script tag leaked in {uri}");
        assert!(!html.contains("<img "), "raw img tag leaked in {uri}");
        assert!(!html.contains("<svg "), "raw svg tag leaked in {uri}");
        assert!(html.contains(expected_escaped), "missing escaped payload in {uri}");
        assert!(html.contains(expected_deeplink), "missing deeplink in {uri}");
    }

    // POST /api/v1/billing/portal without STRIPE_SECRET_KEY gracefully falls back to /billing/portal!
    let (_uid, tok) = register_user(&router, "v214_portal_user").await;
    let (st_p, p_val) = http_json(&router, "POST", "/api/v1/billing/portal", Some(&tok), None).await;
    assert_eq!(st_p, StatusCode::OK, "portal fallback: {p_val}");
    assert!(p_val["url"].as_str().unwrap_or("").contains("/billing/portal?workspace_id="));
}

#[tokio::test]
async fn v214_billing_sweeper_expires_reservations_renews_credits_and_downgrades() {
    let _env_read = ENV_RWLOCK.read().await;
    let (_dir, state, router) = boot_test_server();
    let now_ms = chrono::Utc::now().timestamp_millis();

    // User 1: active Go + stale Go reservation that must expire and release reserved_ppm
    let (u1, tok1) = register_user(&router, "v214_sweep_res_user").await;
    let ws1 = personal_workspace_id(UserId(u1));
    state.db.billing_ensure_personal_workspace(UserId(u1), "u1").unwrap();
    state.db.billing_credit_workspace(&ws1, UserId(u1), "topup", 20 * MICROS_PER_USD, 0, Some("sw1"), None, "sw1").unwrap();
    http_json(&router, "POST", "/api/v1/billing/subscription/pay-with-credit", Some(&tok1), Some(json!({ "plan_id": "go" }))).await;
    state
        .db
        .billing_reserve_inference_quota(&ReserveQuotaRequest {
            workspace_id: ws1.clone(),
            user_id: UserId(u1),
            api_key_id: None,
            is_service_account: false,
            request_id: "req_stale_sweep_1".to_string(),
            model_id: "deepseek-v3.2".to_string(),
            provider_id: "deepseek".to_string(),
            preferred_source: Some(BillingSource::Go),
            estimated_tokens: OpenCodeTokenBreakdown { input: 100_000, output: 50_000, ..Default::default() },
            custom_cost_override: None,
            reservation_ttl_ms: 5_000,
            now_ms,
        })
        .expect("reserve stale go");

    // User 2: credit-funded Go with enough funds -> auto-renews when period ends
    let (u2, tok2) = register_user(&router, "v214_sweep_renew_user").await;
    let ws2 = personal_workspace_id(UserId(u2));
    state.db.billing_ensure_personal_workspace(UserId(u2), "u2").unwrap();
    state.db.billing_credit_workspace(&ws2, UserId(u2), "topup", 25 * MICROS_PER_USD, 0, Some("sw2"), None, "sw2").unwrap();
    http_json(&router, "POST", "/api/v1/billing/subscription/pay-with-credit", Some(&tok2), Some(json!({ "plan_id": "go" }))).await;

    // User 3: canceled at period end -> downgrades to free once period passes
    let (u3, tok3) = register_user(&router, "v214_sweep_cancel_user").await;
    let ws3 = personal_workspace_id(UserId(u3));
    state.db.billing_ensure_personal_workspace(UserId(u3), "u3").unwrap();
    state.db.billing_credit_workspace(&ws3, UserId(u3), "topup", 10 * MICROS_PER_USD, 0, Some("sw3"), None, "sw3").unwrap();
    http_json(&router, "POST", "/api/v1/billing/subscription/pay-with-credit", Some(&tok3), Some(json!({ "plan_id": "go" }))).await;
    http_json(&router, "POST", "/api/v1/billing/subscription/cancel", Some(&tok3), Some(json!({ "immediate": false }))).await;

    // User 4: credit-funded Go with $0 remaining -> enters grace_retry on sweep!
    let (u4, tok4) = register_user(&router, "v214_sweep_grace_user").await;
    let ws4 = personal_workspace_id(UserId(u4));
    state.db.billing_ensure_personal_workspace(UserId(u4), "u4").unwrap();
    state.db.billing_credit_workspace(&ws4, UserId(u4), "topup", 10 * MICROS_PER_USD, 0, Some("sw4"), None, "sw4").unwrap();
    http_json(&router, "POST", "/api/v1/billing/subscription/pay-with-credit", Some(&tok4), Some(json!({ "plan_id": "go" }))).await;

    // Sweep 1: 10 seconds later -> expires stale reservation only
    let rep1 = gpui_telegram_server::billing_sweeper::run_billing_sweep_once(&state, now_ms + 10_000).await;
    assert_eq!(rep1.expired_reservations, 1);

    // Sweep 2: 31 days later -> renews u2, downgrades u3, puts u4 into grace_retry!
    let future_31d = now_ms + 31 * DAY_MS;
    let rep2 = gpui_telegram_server::billing_sweeper::run_billing_sweep_once(&state, future_31d).await;
    assert!(rep2.subscriptions.renewed_workspaces.contains(&ws2));
    assert!(rep2.subscriptions.downgraded_canceled_workspaces.contains(&ws3));
    assert!(rep2.subscriptions.grace_retry_workspaces.contains(&ws4));

    assert_eq!(state.db.billing_get_workspace(&ws2).unwrap().unwrap().credit_balance_micros, 5 * MICROS_PER_USD);
    assert_eq!(state.db.billing_get_workspace(&ws3).unwrap().unwrap().plan_tier, BillingPlanId::Free);
    assert!(!state.db.get_user_membership(UserId(u3)).unwrap().is_active);
}

#[tokio::test]
async fn v214_admin_billing_ops_rbac_margin_analytics_grants_and_redeem_batch() {
    let _env_write = ENV_RWLOCK.write().await;
    let _env = ScopedEnvVars::set(&[("DEEPSEEK_API_KEY", Some("sk-secret-never-leak-admin"))]);
    let (_dir, state, router) = boot_test_server();

    let (normal_uid, normal_tok) = register_user(&router, "v214_normal_user").await;
    let (admin_uid, admin_tok) = register_user(&router, "v214_admin_user").await;
    let normal_ws = personal_workspace_id(UserId(normal_uid));

    // Promote admin_uid to is_support = 1
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute("UPDATE users SET is_support = 1 WHERE user_id = ?1", [admin_uid as i64])
                .expect("promote admin");
            Ok(())
        })
        .unwrap();

    // 1. Non-admin gets 403 on every admin route.
    for (method, path, body) in [
        ("GET", "/api/v1/admin/billing/overview", None),
        ("GET", &format!("/api/v1/admin/billing/workspaces/{normal_ws}"), None),
        ("POST", "/api/v1/admin/billing/grant-credits", Some(json!({ "user_id": normal_uid, "amount_usd_micros": 1_000_000 }))),
        ("POST", "/api/v1/admin/billing/redeem-codes", Some(json!({ "count": 1, "plan_type": "go", "days": 30 }))),
    ] {
        let (st, _) = http_json(&router, method, path, Some(&normal_tok), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "non-admin must be 403 on {method} {path}");
    }

    // 2. Scoped API key belonging to admin ALSO gets 403 on admin routes.
    let (_, ck) = http_json(
        &router,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&admin_tok),
        Some(json!({ "name": "Admin Key", "permission_level": "all" })),
    )
    .await;
    let admin_api_key = ck["secret_once"].as_str().expect("admin api key");
    let (st_ak, _) = http_json(&router, "GET", "/api/v1/admin/billing/overview", Some(admin_api_key), None).await;
    assert_eq!(st_ak, StatusCode::FORBIDDEN);

    // 3. Admin idempotent credit grant ($15)
    let grant_body = json!({
        "user_id": normal_uid,
        "amount_usd_micros": 15 * MICROS_PER_USD,
        "idempotency_key": "admin_grant_idem_001",
        "description": "VIP onboarding credit"
    });
    let (st_g1, g1) = http_json(&router, "POST", "/api/v1/admin/billing/grant-credits", Some(&admin_tok), Some(grant_body.clone())).await;
    assert_eq!(st_g1, StatusCode::OK, "grant 1: {g1}");
    assert_eq!(g1["new_balance_micros"].as_i64(), Some(15 * MICROS_PER_USD));
    let (st_g2, g2) = http_json(&router, "POST", "/api/v1/admin/billing/grant-credits", Some(&admin_tok), Some(grant_body)).await;
    assert_eq!(st_g2, StatusCode::OK, "grant 2: {g2}");
    assert_eq!(g2["new_balance_micros"].as_i64(), Some(15 * MICROS_PER_USD));

    // 4. Admin batch redeem codes -> user redeems one
    let (st_rc, rc) = http_json(
        &router,
        "POST",
        "/api/v1/admin/billing/redeem-codes",
        Some(&admin_tok),
        Some(json!({ "count": 3, "plan_type": "go", "days": 30, "prefix": "VIP" })),
    )
    .await;
    assert_eq!(st_rc, StatusCode::CREATED, "create codes: {rc}");
    let codes = rc["codes"].as_array().expect("codes");
    assert_eq!(codes.len(), 3);
    let code0 = codes[0].as_str().unwrap();
    assert!(code0.starts_with("VIP-"));
    let (st_red, red_val) = http_json(&router, "POST", "/api/v1/billing/redeem", Some(&normal_tok), Some(json!({ "code": code0 }))).await;
    assert_eq!(st_red, StatusCode::OK, "redeem generated code: {red_val}");
    assert_eq!(red_val["granted_plan"].as_str(), Some("go"));

    // 5. Record usage with upstream_cost_micros + caller_kind="bot_im" AND partial stream capture
    let now_ms = chrono::Utc::now().timestamp_millis();
    let r_bot = state
        .db
        .billing_reserve_inference_quota(&ReserveQuotaRequest {
            workspace_id: normal_ws.clone(),
            user_id: UserId(normal_uid),
            api_key_id: None,
            is_service_account: false,
            request_id: "req_admin_bot_1".to_string(),
            model_id: "claude-sonnet-4.5".to_string(),
            provider_id: "anthropic".to_string(),
            preferred_source: Some(BillingSource::Balance),
            estimated_tokens: OpenCodeTokenBreakdown { input: 100_000, output: 10_000, ..Default::default() },
            custom_cost_override: None,
            reservation_ttl_ms: 60_000,
            now_ms,
        })
        .unwrap();
    state
        .db
        .billing_capture_inference_usage_with_meta(
            &CaptureUsageRequest {
                reservation_id: r_bot.reservation_id,
                provider_response_id: "resp_admin_bot_1".to_string(),
                api_key_id: None,
                session_id: None,
                provider_id: "anthropic".to_string(),
                model_id: "claude-sonnet-4.5".to_string(),
                tokens: OpenCodeTokenBreakdown { input: 100_000, output: 20_000, ..Default::default() }, // $0.60
                custom_cost_override: None,
                ttft_ms: Some(12),
                duration_ms: Some(90),
                now_ms: now_ms + 50,
            },
            Some(400_000), // $0.40 upstream cost -> $0.20 positive margin
            "bot_im",
        )
        .unwrap();

    let r_part = state
        .db
        .billing_reserve_inference_quota(&ReserveQuotaRequest {
            workspace_id: normal_ws.clone(),
            user_id: UserId(normal_uid),
            api_key_id: None,
            is_service_account: false,
            request_id: "req_partial_stream_1".to_string(),
            model_id: "claude-sonnet-4.5".to_string(),
            provider_id: "anthropic".to_string(),
            preferred_source: Some(BillingSource::Balance),
            estimated_tokens: OpenCodeTokenBreakdown { input: 10_000, output: 10_000, ..Default::default() },
            custom_cost_override: None,
            reservation_ttl_ms: 60_000,
            now_ms,
        })
        .unwrap();
    let part_req = CaptureUsageRequest {
        reservation_id: r_part.reservation_id,
        provider_response_id: "resp_partial_stream_1".to_string(),
        api_key_id: None,
        session_id: None,
        provider_id: "anthropic".to_string(),
        model_id: "claude-sonnet-4.5".to_string(),
        tokens: OpenCodeTokenBreakdown { input: 10_000, output: 5_000, ..Default::default() },
        custom_cost_override: None,
        ttft_ms: Some(10),
        duration_ms: Some(40),
        now_ms: now_ms + 60,
    };
    let p1 = state
        .db
        .billing_capture_partial_stream_usage(&part_req, Some(50_000), "gateway")
        .unwrap();
    assert!(p1.is_some());
    // Second partial capture on already-captured reservation MUST return None (no double charge!)
    let p2 = state
        .db
        .billing_capture_partial_stream_usage(&part_req, Some(50_000), "gateway")
        .unwrap();
    assert!(p2.is_none());

    // 6. Admin overview & workspace inspection
    let (st_ov, ov) = http_json(&router, "GET", "/api/v1/admin/billing/overview", Some(&admin_tok), None).await;
    assert_eq!(st_ov, StatusCode::OK, "overview: {ov}");
    assert!(ov["total_workspaces"].as_i64().unwrap() >= 1);
    assert!(ov["active_subscriptions"].as_i64().unwrap() >= 1);
    assert_eq!(ov["revenue_30d"]["upstream_cost_micros"].as_i64(), Some(450_000));
    assert_eq!(ov["revenue_30d"]["usage_events_by_caller_kind"]["bot_im"].as_i64(), Some(1));
    assert_eq!(ov["hosted_gateway"]["ready"].as_bool(), Some(true));
    let ov_text = ov.to_string();
    assert!(
        !ov_text.contains("sk-secret-never-leak-admin"),
        "admin overview MUST NEVER leak raw upstream API keys!"
    );

    let (st_ws, ws_val) = http_json(
        &router,
        "GET",
        &format!("/api/v1/admin/billing/workspaces/{normal_ws}"),
        Some(&admin_tok),
        None,
    )
    .await;
    assert_eq!(st_ws, StatusCode::OK, "admin workspace inspect: {ws_val}");
    assert!(!ws_val["credit_ledger"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn v214_byok_master_key_file_hardening_and_enriched_summary() {
    let _env_write = ENV_RWLOCK.write().await;
    let _env = ScopedEnvVars::set(&[
        ("FABUSHI_BILLING_SECRET_KEY", None),
        ("FABUSHI_VAULT_MASTER_KEY", None),
        ("JWT_SECRET", None),
        ("SERVER_SECRET_KEY", None),
        ("FABUSHI_CNY_PER_USD_FEN", Some("720")),
        ("DEEPSEEK_API_KEY", Some("sk-deepseek-summary-test")),
    ]);

    let (dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "v214_byok_key_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    // Enriched billing summary exposes available_rails, FX rate, hosted readiness, and free limits
    let (st_sum, sum_val) = http_json(&router, "GET", "/api/v1/billing/summary", Some(&tok), None).await;
    assert_eq!(st_sum, StatusCode::OK, "enriched summary: {sum_val}");
    assert_eq!(sum_val["cny_per_usd_fen"].as_i64(), Some(720));
    assert_eq!(sum_val["hosted_gateway_ready"].as_bool(), Some(true));
    assert!(sum_val["hosted_models_count"].as_u64().unwrap_or(0) >= 1);
    assert!(sum_val["available_rails"].as_array().unwrap().len() >= 5);
    assert_eq!(sum_val["free_daily_requests_limit"].as_u64(), Some(50));

    // Upsert BYOK provider with NO env secret -> auto-creates owner-only 0600 `<db_path>.byok.key`!
    let (st_up, _) = http_json(
        &router,
        "POST",
        "/api/v1/billing/byok-providers",
        Some(&tok),
        Some(json!({
            "slug": "secure-openai",
            "provider_kind": "openai",
            "base_url": "https://api.openai.com/v1",
            "api_key_secret": "sk-real-secret-value-999",
            "models": ["gpt-5"],
            "enabled": true
        })),
    )
    .await;
    assert_eq!(st_up, StatusCode::CREATED);

    let key_file = dir.path().join("billing_e2e.db.byok.key");
    assert!(key_file.exists(), "expected sibling 0600 key file at {}", key_file.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "BYOK master key file must have 0600 permissions");
    }

    let decrypted = state
        .db
        .billing_get_byok_provider_with_secret(&ws_id, "secure-openai")
        .expect("decrypt with key file")
        .expect("provider exists");
    assert_eq!(decrypted.api_key_secret, "sk-real-secret-value-999");

    // Corrupting the key file MUST fail closed (Err), never fall back to static key or raw ciphertext!
    std::fs::write(&key_file, b"corrupted").expect("corrupt key file");
    let err = state
        .db
        .billing_get_byok_provider_with_secret(&ws_id, "secure-openai");
    assert!(err.is_err(), "corrupted BYOK key file MUST fail closed");
}

fn parse_form_pairs(body: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(body.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

#[tokio::test]
async fn v214_stripe_redirect_url_sanitization_and_wechat_client_option() {
    let _env_write = ENV_RWLOCK.write().await;
    let (stripe_base, stripe_rec) = spawn_mock_stripe_server().await;
    let _env = ScopedEnvVars::set(&[
        ("STRIPE_SECRET_KEY", Some("sk_test_v214_redirect_wechat")),
        ("STRIPE_API_BASE", Some(&stripe_base)),
        ("STRIPE_FORCE_UPSTREAM", Some("true")),
    ]);

    let (_dir, _state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "v214_stripe_san_user").await;

    // 1. One-time credit top-up with non-HTTP(S) deep-link redirect URLs (`fabushi://...`) MUST
    //    fall back to server landing pages AND pass `payment_method_options[wechat_pay][client]=web`.
    let (st_topup, topup_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/credits",
        Some(&tok),
        Some(json!({
            "amount_usd_micros": 10 * MICROS_PER_USD,
            "rail": "stripe",
            "success_url": "fabushi://billing/success",
            "cancel_url": "fabushi://billing/cancel"
        })),
    )
    .await;
    assert_eq!(st_topup, StatusCode::OK, "stripe credits: {topup_val}");
    let topup_order_id = topup_val["order_id"].as_str().expect("topup order_id");
    {
        let bodies = stripe_rec.form_bodies.lock().expect("lock");
        let params = parse_form_pairs(bodies.last().expect("captured credits form"));
        assert_eq!(params.get("mode").map(String::as_str), Some("payment"));
        assert_eq!(
            params.get("success_url").map(String::as_str),
            Some(format!("https://billing.fabushi.test/billing/success?order_id={topup_order_id}").as_str()),
            "custom scheme success_url must fall back to server HTTP(S) landing page"
        );
        assert_eq!(
            params.get("cancel_url").map(String::as_str),
            Some(format!("https://billing.fabushi.test/billing/cancel?order_id={topup_order_id}").as_str()),
            "custom scheme cancel_url must fall back to server HTTP(S) landing page"
        );
        assert_eq!(params.get("payment_method_types[2]").map(String::as_str), Some("alipay"));
        assert_eq!(params.get("payment_method_types[3]").map(String::as_str), Some("wechat_pay"));
        assert_eq!(
            params
                .get("payment_method_options[wechat_pay][client]")
                .map(String::as_str),
            Some("web"),
            "one-time Stripe checkout with wechat_pay MUST pass payment_method_options[wechat_pay][client]=web"
        );
    }

    // 2. Malicious / credentialed URLs also fall back cleanly.
    let (st_bad, bad_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok),
        Some(json!({
            "plan_id": "go",
            "rail": "stripe",
            "duration_days": 30,
            "success_url": "javascript:alert(1)",
            "cancel_url": "https://user:pass@evil.example/cancel"
        })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::OK, "stripe sanitized pass: {bad_val}");
    let bad_order_id = bad_val["order_id"].as_str().expect("bad order_id");
    {
        let bodies = stripe_rec.form_bodies.lock().expect("lock");
        let params = parse_form_pairs(bodies.last().expect("captured sanitized form"));
        assert_eq!(
            params.get("success_url").map(String::as_str),
            Some(format!("https://billing.fabushi.test/billing/success?order_id={bad_order_id}").as_str())
        );
        assert_eq!(
            params.get("cancel_url").map(String::as_str),
            Some(format!("https://billing.fabushi.test/billing/cancel?order_id={bad_order_id}").as_str())
        );
        assert_eq!(
            params
                .get("payment_method_options[wechat_pay][client]")
                .map(String::as_str),
            Some("web")
        );
    }

    // 3. Valid HTTP(S) URLs (including Stripe's `{CHECKOUT_SESSION_ID}` placeholder) are preserved
    //    verbatim, and recurring subscriptions MUST NOT send wechat_pay options.
    let (st_ok, ok_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/subscription",
        Some(&tok),
        Some(json!({
            "plan_id": "go",
            "rail": "stripe",
            "success_url": "https://app.fabushi.example/ok?session_id={CHECKOUT_SESSION_ID}",
            "cancel_url": "http://localhost:3000/cancel"
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "stripe valid http urls: {ok_val}");
    {
        let bodies = stripe_rec.form_bodies.lock().expect("lock");
        let params = parse_form_pairs(bodies.last().expect("captured sub form"));
        assert_eq!(params.get("mode").map(String::as_str), Some("subscription"));
        assert_eq!(
            params.get("success_url").map(String::as_str),
            Some("https://app.fabushi.example/ok?session_id={CHECKOUT_SESSION_ID}")
        );
        assert_eq!(
            params.get("cancel_url").map(String::as_str),
            Some("http://localhost:3000/cancel")
        );
        assert!(!params.contains_key("payment_method_options[wechat_pay][client]"));
    }
}

#[tokio::test]
async fn v214_expired_order_status_transitions_cleanly_and_still_allows_late_webhook() {
    let _env_write = ENV_RWLOCK.write().await;
    let _env = ScopedEnvVars::set(&[
        ("STRIPE_SECRET_KEY", Some("sk_test_v214_expiry")),
        ("STRIPE_WEBHOOK_SECRET", Some("whsec_v214_expiry")),
        ("STRIPE_API_BASE", None),
        ("STRIPE_FORCE_UPSTREAM", Some("false")),
    ]);

    let (_dir, state, router) = boot_test_server();
    let (uid, tok) = register_user(&router, "v214_expired_order_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    let (st_co, co_val) = http_json(
        &router,
        "POST",
        "/api/v1/billing/checkout/credits",
        Some(&tok),
        Some(json!({ "amount_usd_micros": 10 * MICROS_PER_USD, "rail": "stripe" })),
    )
    .await;
    assert_eq!(st_co, StatusCode::OK, "checkout: {co_val}");
    let order_id = co_val["order_id"].as_str().expect("order_id").to_string();
    let total_cents = (co_val["total_micros"].as_i64().unwrap() + 5_000) / 10_000;
    let order_path = format!("/api/v1/billing/orders/{order_id}");

    // Before due_at_ms passes, order reports "open".
    let (st1, ord1) = http_json(&router, "GET", &order_path, Some(&tok), None).await;
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(ord1["status"].as_str(), Some("open"));

    // Expire the invoice's due_at_ms into the past.
    let expired_at = chrono::Utc::now().timestamp_millis() - 1_000;
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute(
                "UPDATE billing_invoices SET due_at_ms = ?1 WHERE order_id = ?2",
                rusqlite::params![expired_at, &order_id],
            )
            .expect("backdate due_at_ms");
            Ok(())
        })
        .unwrap();

    // Polling order status MUST return "expired" and lazily persist it in SQLite.
    let (st2, ord2) = http_json(&router, "GET", &order_path, Some(&tok), None).await;
    assert_eq!(st2, StatusCode::OK, "expired poll: {ord2}");
    assert_eq!(ord2["status"].as_str(), Some("expired"));
    assert_eq!(ord2["expires_at_ms"].as_i64(), Some(expired_at));
    let db_inv = state
        .db
        .billing_get_invoice_by_order_id(&order_id)
        .unwrap()
        .expect("invoice exists");
    assert_eq!(db_inv.status, "expired");

    // A late verified payment webhook on an expired order MUST still fulfill the customer's payment.
    let wh_body = json!({
        "id": "evt_v214_late_expired_paid",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": "cs_late_paid_1",
                "client_reference_id": order_id,
                "payment_status": "paid",
                "amount_total": total_cents,
                "currency": "usd",
                "metadata": { "workspace_id": ws_id }
            }
        }
    })
    .to_string();
    let now_secs = chrono::Utc::now().timestamp();
    let sig = sign_stripe_signature("whsec_v214_expiry", now_secs, wh_body.as_bytes())
        .expect("sign stripe");
    let (st_wh, _, _) = http_req_full(
        &router,
        "POST",
        "/api/v1/billing/webhooks/stripe",
        &[
            ("stripe-signature", &sig),
            ("content-type", "application/json"),
        ],
        Some(wh_body.into_bytes()),
    )
    .await;
    assert_eq!(st_wh, StatusCode::OK);

    let (st3, ord3) = http_json(&router, "GET", &order_path, Some(&tok), None).await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(ord3["status"].as_str(), Some("paid"));
    assert_eq!(
        state
            .db
            .billing_get_workspace(&ws_id)
            .unwrap()
            .unwrap()
            .credit_balance_micros,
        10 * MICROS_PER_USD
    );
}

#[test]
fn v214_atomic_byok_key_file_creation_concurrent_race_safety() {
    use gpui_telegram_server::db::billing_store::load_or_create_byok_key_file;
    use std::sync::Barrier;

    let dir = tempfile::Builder::new()
        .prefix("byok_atomic_race_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");

    const ROUNDS: usize = 8;
    const THREADS: usize = 12;

    for round in 0..ROUNDS {
        let key_path = dir.path().join(format!("race_{round}.db.byok.key"));
        let barrier = Arc::new(Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let p = key_path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                load_or_create_byok_key_file(&p)
            }));
        }

        let mut results = Vec::with_capacity(THREADS);
        for h in handles {
            let key = h
                .join()
                .expect("worker thread did not panic")
                .expect("concurrent load_or_create_byok_key_file must never fail with 0-byte read");
            results.push(key);
        }

        let winning_key = results[0];
        for k in &results[1..] {
            assert_eq!(
                *k, winning_key,
                "every concurrent caller in round {round} must observe the exact same winning key"
            );
        }

        let raw = std::fs::read(&key_path).expect("read winning key file");
        assert_eq!(raw.len(), 64, "winning key file must be complete 64-byte hex");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "winning key file must remain 0600");
        }

        // Follow-up load must return the exact same key without overwriting.
        assert_eq!(load_or_create_byok_key_file(&key_path).unwrap(), winning_key);
    }

    // Verify no orphaned `.tmp.*` sibling files were left behind.
    let leftover_temps: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read tempdir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        leftover_temps.is_empty(),
        "expected zero leftover temp files, found: {leftover_temps:?}"
    );
}


