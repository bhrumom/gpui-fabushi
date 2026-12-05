//! Comprehensive mock-server integration tests for `BillingClient`, `IntegrationsClient`,
//! `PriorityLaneDispatcher` (`opencode_core::PriorityWriteRouter`), and `ApiWireError`
//! (`opencode_core::WireError` / `classify_http_response`) (`OC-F19`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::any;
use axum::Router;
use gpui_telegram_client::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, ApiKeyResourceScope, AttemptStateDto,
    AutoRechargeRule, BillingClient, BillingPaymentRail, BillingPlanId, BudgetAudienceType,
    BudgetCoverage, BudgetPer, BudgetScope, ByokCustomCostRequest, CheckoutRequest,
    CompleteOAuthRequest, ConnectExternalRequest, ConnectKeyRequest, CreateApiKeyRequest,
    CreateBudgetRequest, CreateCredentialRequest, CredentialValueDto, IntegrationOAuthMode,
    IntegrationsClient, PatchBudgetRequest, PatchCredentialRequest,
    PaySubscriptionWithCreditRequest, PriorityLaneDispatcher, RedeemCodeRequest,
    StartCommandRequest, StartOAuthRequest, UpsertByokProviderRequest, VerifyIapRequest,
    HEADER_OPENCODE_ORG_ID,
};
use opencode_core::WireKind;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Notify;

async fn spawn_mock_server(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
    let addr = listener.local_addr().expect("mock local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn sample_go_windows() -> Value {
    json!({
        "rolling": {
            "status": "ok",
            "percent": 12.5,
            "used_ppm": 125_000,
            "limit_ppm": 1_000_000,
            "resetsAt": "2026-12-04T20:00:00Z",
            "resets_at_ms": 1_796_414_400_000i64
        },
        "weekly": {
            "status": "ok",
            "percent": 25.0,
            "used_ppm": 250_000,
            "limit_ppm": 1_000_000,
            "resetsAt": "2026-12-10T00:00:00Z",
            "resets_at_ms": 1_796_860_800_000i64
        },
        "monthly": {
            "status": "ok",
            "percent": 33.0,
            "used_ppm": 330_000,
            "limit_ppm": 1_000_000,
            "resetsAt": "2027-01-01T00:00:00Z",
            "resets_at_ms": 1_798_761_600_000i64
        }
    })
}

fn sample_subscription_json() -> Value {
    json!({
        "sub_id": "sub_01",
        "workspace_id": "ws_acme",
        "subscriber_user_id": 42,
        "plan_id": "go_plus",
        "status": "active",
        "seat_count": 2,
        "payment_rail": "credit",
        "external_sub_id": null,
        "current_period_start_ms": 1_796_000_000_000i64,
        "current_period_end_ms": 1_798_592_000_000i64,
        "cancel_at_period_end": false,
        "retry_attempt": 0,
        "next_retry_at_ms": null,
        "created_at_ms": 1_796_000_000_000i64,
        "updated_at_ms": 1_796_000_000_000i64
    })
}

fn sample_budget_json(policy_id: &str, limit: i64) -> Value {
    json!({
        "policy_id": policy_id,
        "workspace_id": "ws_acme",
        "audience_type": "workspace",
        "audience_targets": [],
        "scope": "combined",
        "per": "set",
        "coverage": "all",
        "models": [],
        "vendors": [],
        "input_price_floor_micros": null,
        "monthly_limit_micros": limit,
        "enabled": true,
        "created_at_ms": 1_796_000_000_000i64,
        "updated_at_ms": 1_796_000_001_000i64
    })
}

fn sample_api_key_json(key_id: &str, with_secret: bool) -> Value {
    json!({
        "key_id": key_id,
        "workspace_id": "ws_acme",
        "owner_user_id": 42,
        "account_kind": "service_account",
        "name": "CI Deployer",
        "key_prefix": "fb_sk_1234",
        "permission_level": "restricted",
        "scopes": ["models:request", "usage:read"],
        "expires_at_ms": 1_800_000_000_000i64,
        "revoked_at_ms": null,
        "last_used_at_ms": null,
        "created_at_ms": 1_796_000_000_000i64,
        "secret_once": if with_secret { Value::String("fb_sk_live_secret_once".into()) } else { Value::Null }
    })
}

fn sample_byok_json(slug: &str) -> Value {
    json!({
        "slug": slug,
        "workspace_id": "ws_acme",
        "provider_kind": "openai",
        "display_name": "Acme OpenAI",
        "base_url": "https://proxy.acme.test/v1",
        "send_identity": true,
        "enabled": true,
        "models": ["gpt-5"],
        "created_at_ms": 1_796_000_000_000i64,
        "updated_at_ms": 1_796_000_000_000i64
    })
}

#[derive(Default)]
struct BillingRecorder {
    calls: Mutex<Vec<(String, String)>>,
}

async fn billing_mock_handler(
    State(rec): State<Arc<BillingRecorder>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or(uri.path()).to_string();
    rec.calls.lock().push((method.as_str().to_string(), path_and_query.clone()));

    assert!(
        headers.get("x-device-id").and_then(|v| v.to_str().ok()).is_some_and(|s| !s.is_empty()),
        "X-Device-Id must always be sent"
    );
    let is_public = matches!(uri.path(), "/api/v1/billing/plans" | "/api/v1/inference/.well-known/jwks.json");
    if !is_public {
        assert_eq!(headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()), Some("Bearer tok_billing_123"));
        assert_eq!(headers.get(HEADER_OPENCODE_ORG_ID).and_then(|v| v.to_str().ok()), Some("ws_acme"));
    }

    let body_json: Value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };

    match (method.as_str(), path_and_query.as_str()) {
        ("GET", "/api/v1/billing/plans") => Json(json!({
            "plans": [{
                "plan_id": "go",
                "name": "Fabushi Go",
                "monthly_usd_micros": 10_000_000,
                "monthly_cny_fen": 6900,
                "min_seats": 1,
                "per_seat": false,
                "extra_usage_default": false,
                "features": ["Go allowance"],
                "included_models": ["gpt-5-mini"],
                "processing_fee_bps": 460,
                "processing_fee_fixed_micros": 310_000
            }],
            "models": [{
                "model_id": "gpt-5-mini",
                "vendor": "openai",
                "display_name": "GPT-5 Mini",
                "is_free": false,
                "included_in_go": true,
                "go_monthly_cap_micros": 15_000_000,
                "go_plus_monthly_cap_micros": 60_000_000,
                "go_team_monthly_cap_micros": null,
                "input_per_million_micros": 250_000,
                "output_per_million_micros": 1_000_000,
                "reasoning_per_million_micros": null,
                "cache_read_per_million_micros": 25_000,
                "cache_write_5m_per_million_micros": 300_000,
                "cache_write_1h_per_million_micros": 500_000
            }]
        })).into_response(),
        ("GET", "/api/v1/billing/summary") => Json(json!({
            "workspace_id": "ws_acme",
            "workspace_name": "Acme Corp",
            "plan_tier": "go_plus",
            "currency": "USD",
            "credit_balance_micros": 50_000_000,
            "credit_limit_micros": 0,
            "invoiced_billing": false,
            "extra_usage_enabled": true,
            "pay_sub_with_credit": true,
            "auto_recharge": { "enabled": true, "trigger_usd_micros": 5_000_000, "topup_usd_micros": 25_000_000 },
            "subscription": sample_subscription_json(),
            "go_usage": sample_go_windows(),
            "invoices": [],
            "catalog": []
        })).into_response(),
        ("POST", "/api/v1/billing/checkout/subscription") => {
            assert_eq!(body_json["plan_id"], "go_plus");
            Json(json!({
                "checkout_id": "chk_sub_1",
                "order_id": "ord_sub_1",
                "rail": "stripe",
                "status": "open",
                "currency": "USD",
                "subtotal_micros": 20_000_000,
                "fee_micros": 0,
                "total_micros": 20_000_000,
                "checkout_url": "https://checkout.stripe.test/sub_1"
            })).into_response()
        }
        ("POST", "/api/v1/billing/checkout/credits") => {
            assert_eq!(body_json["amount_usd_micros"], 10_000_000);
            Json(json!({
                "checkout_id": "chk_cred_1",
                "order_id": "ord_cred_1",
                "rail": "alipay",
                "status": "open",
                "currency": "USD",
                "subtotal_micros": 10_000_000,
                "fee_micros": 0,
                "total_micros": 10_000_000,
                "qr_code_url": "https://qr.alipay.test/123"
            })).into_response()
        }
        ("POST", "/api/v1/billing/portal") => Json(json!({
            "url": "https://billing.stripe.test/portal/ws_acme",
            "expires_at_ms": 1_796_500_000_000i64
        })).into_response(),
        ("POST", "/api/v1/billing/iap/verify") => {
            assert_eq!(body_json["provider"], "apple");
            Json(json!({
                "ok": true,
                "deduplicated": false,
                "provider": "apple_iap",
                "transaction_id": "tx_99",
                "product_id": "com.fabushi.go"
            })).into_response()
        }
        ("POST", "/api/v1/billing/subscription/pay-with-credit") => Json(json!({
            "ok": true,
            "subscription": sample_subscription_json(),
            "credit_balance_micros": 30_000_000
        })).into_response(),
        ("POST", "/api/v1/billing/subscription/cancel") => {
            assert_eq!(body_json["immediate"], true);
            Json(json!({ "ok": true, "subscription": sample_subscription_json() })).into_response()
        }
        ("POST", "/api/v1/billing/extra-usage") => {
            assert_eq!(body_json["enabled"], true);
            Json(json!({ "ok": true, "workspace_id": "ws_acme", "extra_usage_enabled": true })).into_response()
        }
        ("PUT", "/api/v1/billing/auto-recharge") => Json(json!({
            "ok": true,
            "workspace_id": "ws_acme",
            "auto_recharge": body_json
        })).into_response(),
        ("POST", "/api/v1/billing/redeem") => {
            assert_eq!(body_json["code"], "PROMO-2026");
            Json(json!({
                "ok": true,
                "code": "PROMO-2026",
                "granted_plan": "go",
                "granted_days": 30,
                "granted_credit_micros": 5_000_000,
                "new_credit_balance_micros": 55_000_000
            })).into_response()
        }
        ("GET", "/api/v1/billing/usage/limits") | ("GET", "/api/experimental/usage/limits") => Json(json!({
            "workspace": { "id": "ws_acme", "name": "Acme", "usageURL": "https://app.fabushi.test/usage" },
            "go": sample_go_windows(),
            "budgets": [],
            "credit_balance_micros": 55_000_000,
            "extra_usage_enabled": true
        })).into_response(),
        ("GET", "/api/v1/inference/go/v1/usage") => Json(json!({ "usage": sample_go_windows() })).into_response(),
        ("GET", "/api/v1/billing/usage/export?days=14&format=json") => Json(json!({
            "workspace_id": "ws_acme",
            "days": 14,
            "rows": [{
                "event_id": "ev_1",
                "timestamp_rfc3339": "2026-12-04T12:00:00Z",
                "workspace_id": "ws_acme",
                "user_id": 42,
                "provider_id": "openai",
                "model_id": "gpt-5-mini",
                "billing_source": "go",
                "input_tokens": 1200,
                "output_tokens": 300,
                "reasoning_tokens": 0,
                "cache_read_tokens": 0,
                "cache_write_5m_tokens": 0,
                "cache_write_1h_tokens": 0,
                "list_cost_micros": 600,
                "charged_micros": 0,
                "allowance_ppm": 50
            }]
        })).into_response(),
        ("GET", "/api/v1/billing/usage/export?days=7&format=csv") => {
            let mut resp = (StatusCode::OK, "event_id,model_id\nev_1,gpt-5-mini\n").into_response();
            resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
            resp
        }
        ("GET", "/api/v1/billing/budgets") => Json(json!({ "workspace_id": "ws_acme", "budgets": [sample_budget_json("pol_1", 10_000_000)] })).into_response(),
        ("POST", "/api/v1/billing/budgets") => (StatusCode::CREATED, Json(sample_budget_json("pol_new", 25_000_000))).into_response(),
        ("PATCH", "/api/v1/billing/budgets/pol%2Fwith%20space") => Json(sample_budget_json("pol/with space", 35_000_000)).into_response(),
        ("DELETE", "/api/v1/billing/budgets/pol%2Fwith%20space") => Json(json!({ "ok": true, "policy_id": "pol/with space" })).into_response(),
        ("GET", "/api/v1/billing/api-keys") => Json(json!({ "workspace_id": "ws_acme", "api_keys": [sample_api_key_json("key_1", false)] })).into_response(),
        ("POST", "/api/v1/billing/api-keys") => (StatusCode::CREATED, Json(sample_api_key_json("key_2", true))).into_response(),
        ("DELETE", "/api/v1/billing/api-keys/key%2B1") => Json(json!({ "ok": true, "key_id": "key+1", "revoked_at_ms": 1_796_100_000_000i64 })).into_response(),
        ("GET", "/api/v1/billing/byok-providers") => Json(json!({ "workspace_id": "ws_acme", "providers": [sample_byok_json("my-openai")] })).into_response(),
        ("POST", "/api/v1/billing/byok-providers") => (StatusCode::CREATED, Json(sample_byok_json("my/byok"))).into_response(),
        ("DELETE", "/api/v1/billing/byok-providers/my%2Fbyok") => Json(json!({ "ok": true, "slug": "my/byok" })).into_response(),
        ("GET", "/api/v1/inference/.well-known/jwks.json") => Json(json!({
            "keys": [{ "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": "kid_1", "x": "AAA", "y": "BBB" }]
        })).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "unmatched_route", "message": format!("{method} {path_and_query}") }))).into_response(),
    }
}

#[tokio::test]
async fn test_01_billing_client_all_27_endpoints_and_headers() {
    let rec = Arc::new(BillingRecorder::default());
    let app = Router::new()
        .fallback(any(billing_mock_handler))
        .with_state(rec.clone());
    let base_url = spawn_mock_server(app).await;

    let client = BillingClient::from_url(base_url, Some("tok_billing_123".to_string()))
        .with_workspace_id("ws_acme");

    let plans = client.get_plans().await.expect("get_plans");
    assert_eq!(plans.plans.len(), 1);
    assert_eq!(plans.models[0].model_id, "gpt-5-mini");
    assert_eq!(plans.models[0].go_team_monthly_cap_micros, None);

    let summary = client.get_summary().await.expect("get_summary");
    assert_eq!(summary.workspace_id, "ws_acme");
    assert_eq!(summary.plan_tier, BillingPlanId::GoPlus);

    let sub_chk = client.checkout_subscription(&CheckoutRequest {
        plan_id: Some(BillingPlanId::GoPlus),
        amount_usd_micros: None,
        seat_count: Some(2),
        rail: BillingPaymentRail::Stripe,
        currency: Some("USD".into()),
        success_url: None,
        cancel_url: None,
        idempotency_key: Some("idem_1".into()),
    }).await.expect("checkout_subscription");
    assert_eq!(sub_chk.checkout_id, "chk_sub_1");

    let cred_chk = client.checkout_credits(&CheckoutRequest {
        plan_id: None,
        amount_usd_micros: Some(10_000_000),
        seat_count: None,
        rail: BillingPaymentRail::Alipay,
        currency: Some("USD".into()),
        success_url: None,
        cancel_url: None,
        idempotency_key: None,
    }).await.expect("checkout_credits");
    assert_eq!(cred_chk.order_id, "ord_cred_1");

    let portal = client.create_billing_portal().await.expect("create_billing_portal");
    assert!(portal.url.contains("ws_acme"));

    let iap = client.verify_iap(&VerifyIapRequest {
        provider: "apple".into(),
        signed_transaction_info: Some("jws_token".into()),
        jws: None,
        purchase_data: None,
        signature: None,
    }).await.expect("verify_iap");
    assert!(iap.ok);
    assert_eq!(iap.transaction_id, "tx_99");

    let pwc = client.pay_subscription_with_credit(&PaySubscriptionWithCreditRequest {
        plan_id: BillingPlanId::GoPlus,
        seat_count: Some(2),
    }).await.expect("pay_subscription_with_credit");
    assert_eq!(pwc.credit_balance_micros, 30_000_000);

    let cancel = client.cancel_subscription(Some(true)).await.expect("cancel_subscription");
    assert!(cancel.ok);

    let extra = client.set_extra_usage(true).await.expect("set_extra_usage");
    assert!(extra.extra_usage_enabled);

    let auto = client.update_auto_recharge(&AutoRechargeRule {
        enabled: true,
        trigger_usd_micros: 5_000_000,
        topup_usd_micros: 25_000_000,
        disabled_reason: None,
    }).await.expect("update_auto_recharge");
    assert_eq!(auto.auto_recharge.topup_usd_micros, 25_000_000);

    let redeemed = client.redeem_code(&RedeemCodeRequest { code: "PROMO-2026".into() }).await.expect("redeem_code");
    assert_eq!(redeemed.granted_days, 30);

    let limits = client.get_usage_limits().await.expect("get_usage_limits");
    assert_eq!(limits.workspace.id, "ws_acme");

    let exp_limits = client.get_experimental_usage_limits().await.expect("get_experimental_usage_limits");
    assert_eq!(exp_limits.workspace.usage_url, "https://app.fabushi.test/usage");

    let go = client.get_go_usage().await.expect("get_go_usage");
    assert_eq!(go.usage.rolling.used_ppm, 125_000);

    let export_json = client.export_usage_json(14).await.expect("export_usage_json");
    assert_eq!(export_json.days, 14);
    assert_eq!(export_json.rows.len(), 1);

    let export_csv = client.export_usage_csv(7).await.expect("export_usage_csv");
    assert!(export_csv.contains("event_id,model_id"));

    let budgets = client.list_budgets().await.expect("list_budgets");
    assert_eq!(budgets.budgets.len(), 1);

    let created_budget = client.create_budget(&CreateBudgetRequest {
        name: Some("Eng".into()),
        audience_type: BudgetAudienceType::Workspace,
        audience_targets: vec![],
        scope: Some(BudgetScope::Combined),
        per: Some(BudgetPer::Set),
        coverage: Some(BudgetCoverage::All),
        models: vec![],
        vendors: vec![],
        input_price_floor_micros: None,
        monthly_limit_micros: 25_000_000,
        enabled: Some(true),
    }).await.expect("create_budget");
    assert_eq!(created_budget.policy_id, "pol_new");

    let patched_budget = client.patch_budget("pol/with space", &PatchBudgetRequest {
        monthly_limit_micros: Some(35_000_000),
        ..Default::default()
    }).await.expect("patch_budget");
    assert_eq!(patched_budget.monthly_limit_micros, 35_000_000);

    let del_budget = client.delete_budget("pol/with space").await.expect("delete_budget");
    assert!(del_budget.ok);

    let keys = client.list_api_keys().await.expect("list_api_keys");
    assert_eq!(keys.api_keys.len(), 1);

    let created_key = client.create_api_key(&CreateApiKeyRequest {
        name: "CI Deployer".into(),
        account_kind: Some(ApiKeyAccountKind::ServiceAccount),
        permission_level: Some(ApiKeyPermissionLevel::Restricted),
        scopes: vec![ApiKeyResourceScope::ModelsRequest, ApiKeyResourceScope::UsageRead],
        expires_in_days: Some(30),
        expires_at_ms: None,
    }).await.expect("create_api_key");
    assert_eq!(created_key.secret_once.as_deref(), Some("fb_sk_live_secret_once"));

    let revoked = client.revoke_api_key("key+1").await.expect("revoke_api_key");
    assert!(revoked.ok);

    let byoks = client.list_byok_providers().await.expect("list_byok_providers");
    assert_eq!(byoks.providers.len(), 1);

    let upserted = client.upsert_byok_provider(&UpsertByokProviderRequest {
        slug: "my/byok".into(),
        provider_kind: "openai".into(),
        display_name: Some("Acme OpenAI".into()),
        base_url: "https://proxy.acme.test/v1".into(),
        api_key_secret: Some("sk-secret".into()),
        send_identity: true,
        models: vec!["gpt-5".into()],
        custom_cost: Some(ByokCustomCostRequest {
            input_per_million_micros: 1_000_000,
            output_per_million_micros: 2_000_000,
            reasoning_per_million_micros: None,
            cache_read_per_million_micros: 100_000,
            cache_write_5m_per_million_micros: 0,
            cache_write_1h_per_million_micros: 0,
        }),
        enabled: Some(true),
    }).await.expect("upsert_byok_provider");
    assert_eq!(upserted.slug, "my/byok");

    let del_byok = client.delete_byok_provider("my/byok").await.expect("delete_byok_provider");
    assert!(del_byok.ok);

    let jwks = client.get_inference_jwks().await.expect("get_inference_jwks");
    assert_eq!(jwks.keys.len(), 1);
    assert_eq!(jwks.keys[0].kid, "kid_1");
    assert_eq!(jwks.keys[0].key_use, "sig");

    assert_eq!(rec.calls.lock().len(), 27, "all 27 billing endpoints must be called");
}

fn sample_integration_view_json(id: &str) -> Value {
    json!({
        "id": id,
        "name": "ChatGPT",
        "description": "Sign in with ChatGPT",
        "popular": true,
        "methods": [{
            "id": "oauth",
            "kind": "oauth",
            "label": "Browser OAuth",
            "mode": "auto",
            "paste": true,
            "fields": [{
                "id": "deployment",
                "label": "Deployment",
                "field_type": "select",
                "required": true,
                "options": [{ "value": "cloud", "label": "Cloud" }],
                "when": { "op": "present", "field": "deployment" }
            }]
        }],
        "connections": [{
            "kind": "credential",
            "credential_id": "cred_1",
            "label": "Work",
            "method_id": "oauth",
            "active": true,
            "needs_auth": false
        }],
        "connected_count": 1,
        "active_credential_id": "cred_1"
    })
}

fn sample_cred_summary_json(id: &str, active: bool) -> Value {
    json!({
        "id": id,
        "credential_id": id,
        "integration_id": "chatgpt",
        "label": "Work Account",
        "value_kind": "oauth",
        "method_id": "oauth",
        "active": active,
        "metadata": { "plan": "plus" },
        "email": "dev@acme.test",
        "account_id": "acct_1",
        "expires_at_ms": 1_800_000_000_000i64,
        "has_refresh_token": true,
        "has_dpop_key": false,
        "created_at_ms": 1_796_000_000_000i64,
        "updated_at_ms": 1_796_000_000_000i64
    })
}

fn sample_attempt_time_json() -> Value {
    json!({ "created": 1_796_000_000_000i64, "expires": 1_796_000_600_000i64 })
}

async fn integrations_mock_handler(
    State(rec): State<Arc<BillingRecorder>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let pq = uri.path_and_query().map(|x| x.as_str()).unwrap_or(uri.path()).to_string();
    rec.calls.lock().push((method.as_str().to_string(), pq.clone()));
    assert_eq!(headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()), Some("Bearer tok_int_456"));
    let _body_val: Value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };

    // Normalize OpenCode v2 aliases onto canonical path for shared fixture dispatch
    let canonical = pq
        .replace("/api/experimental/integration/wellknown", "/api/v1/integrations/wellknown")
        .replace("/api/integration", "/api/v1/integrations")
        .replace("/api/credential", "/api/v1/credentials");

    match (method.as_str(), canonical.as_str()) {
        ("GET", "/api/v1/integrations") => Json(json!({ "integrations": [sample_integration_view_json("chatgpt")], "total": 1 })).into_response(),
        ("GET", "/api/v1/integrations/chatgpt") | ("GET", "/api/v1/integrations/https%3A%2F%2Fauth.acme.test") => {
            Json(sample_integration_view_json("chatgpt")).into_response()
        }
        ("POST", "/api/v1/integrations/chatgpt/connect/key") => (StatusCode::CREATED, Json(sample_cred_summary_json("cred_key", true))).into_response(),
        ("POST", "/api/v1/integrations/claude-agent/connect/external") => (StatusCode::CREATED, Json(sample_cred_summary_json("cred_ext", true))).into_response(),
        ("POST", "/api/v1/integrations/chatgpt/connect/oauth") => Json(json!({
            "attempt_id": "att/42",
            "attemptID": "att/42",
            "integration_id": "chatgpt",
            "method_id": "oauth",
            "mode": "auto",
            "authorize_url": "https://auth.openai.com/authorize?state=st1",
            "url": "https://auth.openai.com/authorize?state=st1",
            "instructions": "Sign in",
            "paste_supported": true,
            "paste": true,
            "state": "st1",
            "redirect_uri": "http://127.0.0.1:41234/auth/callback",
            "time": sample_attempt_time_json()
        })).into_response(),
        ("GET", "/api/v1/integrations/chatgpt/connect/oauth/att%2F42") => Json(json!({
            "attempt_id": "att/42",
            "attemptID": "att/42",
            "integration_id": "chatgpt",
            "method_id": "oauth",
            "status": "pending",
            "time": sample_attempt_time_json()
        })).into_response(),
        ("POST", "/api/v1/integrations/chatgpt/connect/oauth/att%2F42/complete") => Json(json!({
            "attempt_id": "att/42",
            "attemptID": "att/42",
            "integration_id": "chatgpt",
            "method_id": "oauth",
            "status": "complete",
            "credential_id": "cred_oauth_1",
            "credential": sample_cred_summary_json("cred_oauth_1", true),
            "time": sample_attempt_time_json()
        })).into_response(),
        ("DELETE", "/api/v1/integrations/chatgpt/connect/oauth/att%2F42") => Json(json!({
            "attempt_id": "att/42",
            "attemptID": "att/42",
            "integration_id": "chatgpt",
            "method_id": "oauth",
            "status": "failed",
            "message": "Cancelled by user",
            "time": sample_attempt_time_json()
        })).into_response(),
        ("POST", "/api/v1/integrations/https%3A%2F%2Fauth.acme.test/connect/command") => Json(json!({
            "attempt_id": "cmd/7",
            "attemptID": "cmd/7",
            "integration_id": "https://auth.acme.test",
            "method_id": "command",
            "status": "pending",
            "time": sample_attempt_time_json()
        })).into_response(),
        ("GET", "/api/v1/integrations/https%3A%2F%2Fauth.acme.test/connect/command/cmd%2F7") => Json(json!({
            "attempt_id": "cmd/7",
            "attemptID": "cmd/7",
            "integration_id": "https://auth.acme.test",
            "method_id": "command",
            "status": "complete",
            "credential_id": "cred_cmd_1",
            "time": sample_attempt_time_json()
        })).into_response(),
        ("DELETE", "/api/v1/integrations/https%3A%2F%2Fauth.acme.test/connect/command/cmd%2F7") => Json(json!({
            "attempt_id": "cmd/7",
            "attemptID": "cmd/7",
            "integration_id": "https://auth.acme.test",
            "method_id": "command",
            "status": "failed",
            "message": "Command cancelled",
            "time": sample_attempt_time_json()
        })).into_response(),
        ("POST", "/api/v1/integrations/wellknown") => {
            let mut v = sample_integration_view_json("https://auth.acme.test");
            v.as_object_mut().unwrap().insert("origin".into(), json!("https://auth.acme.test"));
            v.as_object_mut().unwrap().insert("fetched_at_ms".into(), json!(1_796_000_000_000i64));
            Json(v).into_response()
        }
        ("GET", "/api/v1/credentials") | ("GET", "/api/v1/credentials?integration_id=https%3A%2F%2Fauth.acme.test") => {
            Json(json!({ "credentials": [sample_cred_summary_json("cred+1", true)], "total": 1 })).into_response()
        }
        ("GET", "/api/v1/credentials/cred%2B1") => Json(sample_cred_summary_json("cred+1", true)).into_response(),
        ("POST", "/api/v1/credentials") => (StatusCode::CREATED, Json(sample_cred_summary_json("cred_new", true))).into_response(),
        ("PATCH", "/api/v1/credentials/cred%2B1") => Json(sample_cred_summary_json("cred+1", true)).into_response(),
        ("DELETE", "/api/v1/credentials/cred%2B1") => Json(json!({
            "ok": true,
            "deleted_credential_id": "cred+1",
            "integration_id": "chatgpt",
            "was_active": true,
            "fallback_active_credential_id": "cred_2",
            "revoke": { "integration_id": "chatgpt", "endpoint": "https://auth.openai.com/oauth/revoke", "attempted": true, "succeeded": true, "http_status": 200 }
        })).into_response(),
        ("POST", "/api/v1/credentials/cred%2B1/activate") => Json(sample_cred_summary_json("cred+1", true)).into_response(),
        ("GET", "/api/v1/credentials/export") => Json(json!({
            "version": 1,
            "exported_at_ms": 1_796_000_000_000i64,
            "credentials": [{
                "credential_id": "cred+1",
                "integration_id": "chatgpt",
                "label": "Work",
                "method_id": "key",
                "active": true,
                "value": { "type": "key", "api_key": "sk-exported" },
                "created_at_ms": 1_796_000_000_000i64,
                "updated_at_ms": 1_796_000_000_000i64
            }]
        })).into_response(),
        ("POST", "/api/v1/credentials/import") => Json(json!({
            "ok": true,
            "format": "opencode_export",
            "imported_count": 1,
            "skipped_count": 0,
            "imported_ids": ["cred_imp_1"],
            "skipped_ids": [],
            "credentials": [sample_cred_summary_json("cred_imp_1", false)]
        })).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "unmatched", "message": format!("{method} {pq}") }))).into_response(),
    }
}

#[tokio::test]
async fn test_02_integrations_client_all_20_endpoints_and_v2_aliases() {
    let rec = Arc::new(BillingRecorder::default());
    let app = Router::new().fallback(any(integrations_mock_handler)).with_state(rec.clone());
    let base_url = spawn_mock_server(app).await;

    let v1 = IntegrationsClient::from_url(&base_url, Some("tok_int_456".to_string()));
    assert!(!v1.use_v2_aliases());

    assert_eq!(v1.list_integrations().await.expect("list_integrations").total, 1);
    assert_eq!(v1.get_integration("https://auth.acme.test").await.expect("get_integration").id, "chatgpt");
    assert_eq!(v1.connect_key("chatgpt", &ConnectKeyRequest {
        key: "sk-test".into(), method_id: None, label: Some("Work".into()),
        fields: BTreeMap::new(), metadata: BTreeMap::new(), activate: Some(true),
    }).await.expect("connect_key").credential_id, "cred_key");
    assert_eq!(v1.connect_external("claude-agent", &ConnectExternalRequest {
        method_id: Some("claude-login".into()), ..Default::default()
    }).await.expect("connect_external").credential_id, "cred_ext");
    let started = v1.start_oauth("chatgpt", &StartOAuthRequest::default()).await.expect("start_oauth");
    assert_eq!(started.attempt_id, "att/42");
    assert_eq!(started.mode, IntegrationOAuthMode::Auto);
    assert_eq!(v1.poll_oauth("chatgpt", "att/42").await.expect("poll_oauth").status, AttemptStateDto::Pending);
    let completed = v1.complete_oauth("chatgpt", "att/42", &CompleteOAuthRequest {
        redirect_url: Some("http://127.0.0.1:41234/auth/callback?code=abc&state=st1".into()),
        ..Default::default()
    }).await.expect("complete_oauth");
    assert_eq!(completed.status, AttemptStateDto::Complete);
    assert_eq!(v1.cancel_oauth("chatgpt", "att/42").await.expect("cancel_oauth").status, AttemptStateDto::Failed);

    let cmd = v1.start_command("https://auth.acme.test", &StartCommandRequest::default()).await.expect("start_command");
    assert_eq!(cmd.attempt_id, "cmd/7");
    assert_eq!(v1.poll_command("https://auth.acme.test", "cmd/7").await.expect("poll_command").status, AttemptStateDto::Complete);
    assert_eq!(v1.cancel_command("https://auth.acme.test", "cmd/7").await.expect("cancel_command").status, AttemptStateDto::Failed);

    let wk = v1.register_wellknown("https://auth.acme.test").await.expect("register_wellknown");
    assert_eq!(wk.origin, "https://auth.acme.test");

    assert_eq!(v1.list_credentials(Some("https://auth.acme.test")).await.expect("list_creds filtered").total, 1);
    assert_eq!(v1.list_credentials(None).await.expect("list_creds all").total, 1);
    assert_eq!(v1.get_credential("cred+1").await.expect("get_credential").id, "cred+1");
    assert_eq!(v1.create_credential(&CreateCredentialRequest {
        integration_id: "chatgpt".into(), label: Some("New".into()), method_id: Some("key".into()),
        value: CredentialValueDto::Key { api_key: "sk-new".into() },
        metadata: BTreeMap::new(), activate: Some(true),
    }).await.expect("create_credential").credential_id, "cred_new");
    assert!(v1.patch_credential("cred+1", &PatchCredentialRequest { label: Some("Renamed".into()), ..Default::default() }).await.expect("patch_credential").active);
    let del = v1.delete_credential("cred+1").await.expect("delete_credential");
    assert_eq!(del.fallback_active_credential_id.as_deref(), Some("cred_2"));
    assert!(del.revoke.expect("revoke report").succeeded);
    assert!(v1.activate_credential("cred+1").await.expect("activate_credential").active);
    let exported = v1.export_credentials().await.expect("export_credentials");
    assert_eq!(exported.version, 1);
    assert_eq!(exported.credentials.len(), 1);
    let imported = v1.import_credentials(&json!({ "version": 1, "exported_at_ms": 0, "credentials": [] })).await.expect("import_credentials");
    assert_eq!(imported.imported_count, 1);

    // Verify OpenCode v2 alias mode emits /api/integration*, /api/experimental/integration/wellknown, /api/credential*
    let v2 = IntegrationsClient::from_url(&base_url, Some("tok_int_456".to_string())).with_v2_aliases(true);
    assert!(v2.use_v2_aliases());
    assert_eq!(v2.list_integrations().await.expect("v2 list_integrations").total, 1);
    assert_eq!(v2.register_wellknown("https://auth.acme.test").await.expect("v2 wellknown").origin, "https://auth.acme.test");
    assert_eq!(v2.list_credentials(None).await.expect("v2 list_credentials").total, 1);
    assert!(v2.activate_credential("cred+1").await.expect("v2 activate_credential").active);

    let recorded = rec.calls.lock();
    assert!(recorded.contains(&("GET".into(), "/api/integration".into())));
    assert!(recorded.contains(&("POST".into(), "/api/experimental/integration/wellknown".into())));
    assert!(recorded.contains(&("GET".into(), "/api/credential".into())));
    assert!(recorded.contains(&("POST".into(), "/api/credential/cred%2B1/activate".into())));
}

struct PriorityBarrierState {
    first_entered: Notify,
    release_first: Notify,
    arrivals: Mutex<Vec<String>>,
}

async fn priority_mock_handler(
    State(st): State<Arc<PriorityBarrierState>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let key = format!("{} {}", method.as_str(), uri.path());
    st.arrivals.lock().push(key.clone());

    if key == "GET /api/v1/integrations" {
        st.first_entered.notify_one();
        st.release_first.notified().await;
        return Json(json!({ "integrations": [], "total": 0 })).into_response();
    }
    match key.as_str() {
        "DELETE /api/v1/integrations/chatgpt/connect/oauth/att_prio" => Json(json!({
            "attempt_id": "att_prio",
            "integration_id": "chatgpt",
            "method_id": "oauth",
            "status": "failed",
            "time": sample_attempt_time_json()
        })).into_response(),
        "POST /api/v1/credentials/cred_prio/activate" => Json(sample_cred_summary_json("cred_prio", true)).into_response(),
        "POST /api/v1/billing/subscription/cancel" => Json(json!({ "ok": true, "subscription": sample_subscription_json() })).into_response(),
        "GET /api/v1/credentials" => Json(json!({ "credentials": [], "total": 0 })).into_response(),
        "GET /api/v1/billing/budgets" => Json(json!({ "workspace_id": "ws_1", "budgets": [] })).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "unexpected", "message": key }))).into_response(),
    }
}

#[tokio::test]
async fn test_03_priority_write_lane_control_preempts_queued_session_requests() {
    let st = Arc::new(PriorityBarrierState {
        first_entered: Notify::new(),
        release_first: Notify::new(),
        arrivals: Mutex::new(Vec::new()),
    });
    let app = Router::new().fallback(any(priority_mock_handler)).with_state(st.clone());
    let base_url = spawn_mock_server(app).await;

    // Shared concurrency-1 dispatcher backed by opencode_core::PriorityWriteRouter
    let dispatcher = PriorityLaneDispatcher::new(1);
    let int_client = IntegrationsClient::from_url(&base_url, Some("tok".into()))
        .with_dispatcher(dispatcher.clone());
    let bill_client = BillingClient::from_url(&base_url, Some("tok".into()))
        .with_dispatcher(dispatcher.clone());

    // 1) Occupy the single in-flight slot with a Session request held at the server barrier.
    let c0 = int_client.clone();
    let h0 = tokio::spawn(async move { c0.list_integrations().await });
    st.first_entered.notified().await;
    assert_eq!(dispatcher.in_flight(), 1);

    // 2) Queue two Session requests behind the in-flight request.
    let c_s1 = int_client.clone();
    let h_s1 = tokio::spawn(async move { c_s1.list_credentials(None).await });
    let c_s2 = bill_client.clone();
    let h_s2 = tokio::spawn(async move { c_s2.list_budgets().await });
    while dispatcher.pending_session() < 2 {
        tokio::task::yield_now().await;
    }

    // 3) Queue three Control requests AFTER the two Session requests.
    let c_c1 = int_client.clone();
    let h_c1 = tokio::spawn(async move { c_c1.cancel_oauth("chatgpt", "att_prio").await });
    while dispatcher.pending_control() < 1 {
        tokio::task::yield_now().await;
    }
    let c_c2 = int_client.clone();
    let h_c2 = tokio::spawn(async move { c_c2.activate_credential("cred_prio").await });
    while dispatcher.pending_control() < 2 {
        tokio::task::yield_now().await;
    }
    let c_c3 = bill_client.clone();
    let h_c3 = tokio::spawn(async move { c_c3.cancel_subscription(Some(true)).await });
    while dispatcher.pending_control() < 3 {
        tokio::task::yield_now().await;
    }

    // 4) Release blocker and verify strict Control-ahead-of-Session dispatch order!
    st.release_first.notify_one();
    h0.await.unwrap().expect("blocker session");
    h_c1.await.unwrap().expect("control cancel_oauth");
    h_c2.await.unwrap().expect("control activate_credential");
    h_c3.await.unwrap().expect("control cancel_subscription");
    h_s1.await.unwrap().expect("queued session 1");
    h_s2.await.unwrap().expect("queued session 2");

    let order = st.arrivals.lock().clone();
    assert_eq!(
        order,
        vec![
            "GET /api/v1/integrations",
            "DELETE /api/v1/integrations/chatgpt/connect/oauth/att_prio",
            "POST /api/v1/credentials/cred_prio/activate",
            "POST /api/v1/billing/subscription/cancel",
            "GET /api/v1/credentials",
            "GET /api/v1/billing/budgets",
        ],
        "Control lane writes MUST preempt all queued Session writes while preserving FIFO within each lane"
    );
    assert_eq!(dispatcher.in_flight(), 0);
    assert_eq!(dispatcher.pending_control(), 0);
    assert_eq!(dispatcher.pending_session(), 0);
}

async fn wire_error_mock_handler(OriginalUri(uri): OriginalUri) -> Response {
    match uri.path() {
        "/api/v1/billing/summary" => (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "error": "insufficient_funds", "message": "Insufficient account funds" })),
        ).into_response(),
        "/api/v1/billing/budgets" => {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "rate_limited", "message": "Slow down" })),
            ).into_response();
            resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("17"));
            resp
        }
        "/api/v1/billing/api-keys" => {
            let future_http_date = (chrono::Utc::now() + chrono::Duration::seconds(30))
                .format("%a, %d %b %Y %H:%M:%S GMT")
                .to_string();
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "rate_limited", "message": "HTTP date retry" })),
            ).into_response();
            resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_str(&future_http_date).unwrap());
            resp
        }
        "/api/v1/billing/plans" | "/api/v1/billing/usage/export" => {
            let mut resp = (
                StatusCode::OK,
                "<!DOCTYPE html><html><body><h1>Hotel Wi-Fi Login</h1></body></html>",
            ).into_response();
            resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
            resp
        }
        "/api/v1/integrations" => {
            let mut resp = StatusCode::FOUND.into_response();
            resp.headers_mut().insert(header::LOCATION, HeaderValue::from_static("https://captive.hotel.test/login"));
            resp
        }
        "/api/v1/credentials" => (StatusCode::BAD_GATEWAY, "upstream unavailable").into_response(),
        "/api/v1/billing/byok-providers" => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "SkillLoadError", "skill": "billing_plugin" })),
        ).into_response(),
        "/api/v1/billing/usage/limits" => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "maintenance", "message": "Temporarily unavailable" })),
        ).into_response(),
        "/api/v1/inference/.well-known/jwks.json" => {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Json(json!({ "keys": [] })).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::test]
async fn test_04_wire_error_classification_and_non_redirecting_transport() {
    let app = Router::new().fallback(any(wire_error_mock_handler));
    let base_url = spawn_mock_server(app).await;
    let bill = BillingClient::from_url(&base_url, Some("tok".into()));
    let int = IntegrationsClient::from_url(&base_url, Some("tok".into()));

    // 1) 402 Payment Required -> definitive HttpStatus(402) + api_code preserved
    let e402 = bill.get_summary().await.expect_err("402 error");
    assert_eq!(e402.kind(), &WireKind::HttpStatus(402));
    assert!(e402.failed_for_sure());
    assert!(!e402.is_transient());
    assert!(!e402.is_intercepted());
    assert_eq!(e402.api_code(), Some("insufficient_funds"));
    assert_eq!(e402.status(), Some(402));

    // 2) 429 Too Many Requests with integer Retry-After: 17 -> transient + 17_000 ms
    let e429 = bill.list_budgets().await.expect_err("429 error");
    assert_eq!(e429.kind(), &WireKind::HttpStatus(429));
    assert!(e429.is_transient());
    assert!(!e429.failed_for_sure());
    assert_eq!(e429.retry_after_ms(), Some(17_000));
    assert_eq!(e429.api_code(), Some("rate_limited"));

    // 3) 429 Too Many Requests with HTTP-date Retry-After -> parsed delta in ms
    let e429_date = bill.list_api_keys().await.expect_err("429 HTTP-date");
    assert!(e429_date.is_transient());
    let delta_ms = e429_date.retry_after_ms().expect("HTTP-date Retry-After parsed");
    assert!((15_000..=35_000).contains(&delta_ms), "unexpected HTTP-date delta: {delta_ms}");

    // 4) Captive-portal 200 OK HTML on JSON AND CSV endpoints -> NotOpenCode (intercepted)
    let e_html = bill.get_plans().await.expect_err("200 HTML captive portal");
    assert!(matches!(e_html.kind(), WireKind::NotOpenCode { content_type: Some(ct) } if ct.contains("text/html")));
    assert!(e_html.is_intercepted());
    assert!(!e_html.failed_for_sure());
    let e_csv_html = bill.export_usage_csv(7).await.expect_err("200 HTML on CSV export");
    assert!(e_csv_html.is_intercepted());

    // 5) 302 Found redirect NOT followed (Policy::none) -> Redirected { location } (intercepted)
    let e302 = int.list_integrations().await.expect_err("302 redirect");
    assert_eq!(
        e302.kind(),
        &WireKind::Redirected { location: Some("https://captive.hotel.test/login".to_string()) }
    );
    assert!(e302.is_intercepted());
    assert_eq!(e302.wire_error().intercepted(), true);

    // 6) 502 generic -> transient; 502 SkillLoadError -> definitive; 503 -> transient
    let e502 = int.list_credentials(None).await.expect_err("502 transient");
    assert_eq!(e502.kind(), &WireKind::HttpStatus(502));
    assert!(e502.is_transient());

    let e502_skill = bill.list_byok_providers().await.expect_err("502 SkillLoadError");
    assert_eq!(e502_skill.kind(), &WireKind::SkillLoadError { skill: "billing_plugin".to_string() });
    assert!(e502_skill.failed_for_sure());

    let e503 = bill.get_usage_limits().await.expect_err("503 transient");
    assert_eq!(e503.kind(), &WireKind::HttpStatus(503));
    assert!(e503.is_transient());

    // 7) Timeout -> TimedOut (transient); closed port -> Unreachable (failed_for_sure)
    let short_bill = BillingClient::from_url(&base_url, None).with_timeout(Duration::from_millis(80));
    let e_timeout = short_bill.get_inference_jwks().await.expect_err("timeout");
    assert_eq!(e_timeout.kind(), &WireKind::TimedOut);
    assert!(e_timeout.is_transient());

    let closed_listener = TcpListener::bind("127.0.0.1:0").await.expect("ephemeral port");
    let dead_addr = closed_listener.local_addr().expect("dead addr");
    drop(closed_listener);
    let dead_client = BillingClient::from_url(format!("http://{dead_addr}"), None);
    let e_unreach = dead_client.get_plans().await.expect_err("unreachable");
    assert_eq!(e_unreach.kind(), &WireKind::Unreachable);
    assert!(e_unreach.failed_for_sure());
}
