//! Comprehensive Integration & Adversarial Security Tests for Fabushi MiniApp Login
//! (OpenID / UnionID isolation, ES256 JWKS ID tokens, one-time code replay, PKCE S256,
//! scope enforcement) and Dual-Rail Payments (atomic Stars settlement + fee split + ledger +
//! partial/full refunds + payouts, iOS/Android digital compliance blocking, forged pay_token
//! tamper rejection, SSRF-blocked notify_url, pre_checkout + signed HMAC merchant webhooks,
//! real Stripe/Alipay RSA2/WeChat Pay v3 fiat webhook settlement, openInvoice bridge, zero
//! `__TG_AUTH_TOKEN__` host bearer exposure, and `auth_date` replay freshness).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Json};
use axum::routing::post;
use fabushi_subscription::actor_jwt::JwksDocument;
use fabushi_subscription::miniapp_auth::{
    compute_pkce_s256_challenge, verify_miniapp_id_token,
};
use fabushi_subscription::miniapp_payments::{
    DEFAULT_MERCHANT_WEBHOOK_TOLERANCE_SECS, MiniAppOrderStatus, MiniAppPaymentRail,
    verify_merchant_webhook,
};
use fabushi_subscription::payments::alipay::{alipay_canonical_sign_content, alipay_sign_rsa2};
use fabushi_subscription::payments::stripe::sign_stripe_signature;
use fabushi_subscription::payments::wechat::{
    wechat_canonical_sign_message, wechat_encrypt_aead_aes_256_gcm, wechat_sign_rsa_sha256,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::miniapp_auth_payments_store::MiniAppStoreError;
use gpui_telegram_server::db::miniapp_store::sign_webapp_init_data;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use parking_lot::Mutex;
use serde_json::{Value, json};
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

fn boot_test_server(allow_private_nets: bool) -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("miniapp_auth_pay_e2e_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("miniapp_auth_pay.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.ssrf_allow_private_nets = allow_private_nets;
    cfg.rate_limit_rps = 10_000;
    cfg.rate_limit_burst = 10_000;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let router = build_router_with_state(Arc::clone(&state));
    (dir, state, router)
}

async fn send_raw(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
) -> (StatusCode, Vec<u8>) {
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
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    (status, bytes.to_vec())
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
    let (st, raw) = send_raw(app, method, uri, &hdr_refs, bytes).await;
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
            "device_name": "miniapp-auth-pay-test",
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

fn generate_ephemeral_rsa2048_keypair() -> (String, String) {
    let priv_out = Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ])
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

#[tokio::test]
async fn test_miniapp_openid_unionid_isolation_jwks_and_credentials_ownership() {
    let (_dir, state, app) = boot_test_server(false);
    let (_dev_a_uid, tok_dev_a) = register_user(&app, "dev_acme_org").await;
    let (_dev_b_uid, tok_dev_b) = register_user(&app, "dev_other_org").await;
    let (_alice_uid, tok_alice) = register_user(&app, "alice_oidc").await;

    // 1. Provision credentials for two apps in org_acme and one app in org_other.
    let (st1, cred_coffee) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.coffee/credentials",
        Some(&tok_dev_a),
        &[],
        Some(json!({ "developer_org_id": "org_acme_shared" })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "cred coffee: {cred_coffee}");
    assert!(cred_coffee["app_secret"].as_str().unwrap().starts_with("fb_app_"));
    assert!(cred_coffee["webhook_secret"].as_str().unwrap().starts_with("fb_whsec_"));

    let (st2, cred_bakery) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.bakery/credentials",
        Some(&tok_dev_a),
        &[],
        Some(json!({ "developer_org_id": "org_acme_shared" })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "cred bakery: {cred_bakery}");

    let (st3, cred_other) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.other.shop/credentials",
        Some(&tok_dev_b),
        &[],
        Some(json!({ "developer_org_id": "org_other_isolated" })),
    )
    .await;
    assert_eq!(st3, StatusCode::CREATED, "cred other: {cred_other}");

    // 2. GET /credentials never leaks stored secrets; non-owner receives 403.
    let (st_get, got_meta) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/apps/com.acme.coffee/credentials",
        Some(&tok_dev_a),
        &[],
        None,
    )
    .await;
    assert_eq!(st_get, StatusCode::OK);
    assert!(got_meta.get("app_secret").is_none());
    assert!(got_meta.get("webhook_secret").is_none());

    let (st_steal, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.coffee/credentials",
        Some(&tok_dev_b),
        &[],
        Some(json!({ "rotate_secret": true })),
    )
    .await;
    assert_eq!(st_steal, StatusCode::FORBIDDEN);

    // 3. Discovery endpoints publish ES256 JWKS & OIDC metadata.
    let (st_disc, disc) = send_json(
        &app,
        Method::GET,
        "/.well-known/fabushi-miniapp-openid",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st_disc, StatusCode::OK);
    assert_eq!(disc["id_token_signing_alg_values_supported"][0], "ES256");

    let (st_jwks, jwks_val) =
        send_json(&app, Method::GET, "/.well-known/jwks.json", None, &[], None).await;
    assert_eq!(st_jwks, StatusCode::OK);
    let jwks: JwksDocument = serde_json::from_value(jwks_val).expect("valid JWKS document");
    assert!(!jwks.keys.is_empty());

    // 4. Mint initData + ES256 id_token for Alice across all 3 apps.
    let (_, id_coffee) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.coffee/auth/init-data",
        Some(&tok_alice),
        &[],
        Some(json!({ "nonce": "nonce_coffee_1" })),
    )
    .await;
    let (_, id_bakery) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.bakery/auth/init-data",
        Some(&tok_alice),
        &[],
        Some(json!({ "nonce": "nonce_bakery_1" })),
    )
    .await;
    let (_, id_other) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.other.shop/auth/init-data",
        Some(&tok_alice),
        &[],
        Some(json!({ "nonce": "nonce_other_1" })),
    )
    .await;

    let oid_coffee = id_coffee["open_id"].as_str().expect("oid coffee");
    let oid_bakery = id_bakery["open_id"].as_str().expect("oid bakery");
    let oid_other = id_other["open_id"].as_str().expect("oid other");
    assert!(oid_coffee.starts_with("fb_oid_"));
    assert_ne!(oid_coffee, oid_bakery, "OpenID must be isolated per app_id");
    assert_ne!(oid_coffee, oid_other, "OpenID must be isolated per app_id");
    assert_ne!(oid_bakery, oid_other, "OpenID must be isolated per app_id");

    let uid_coffee = id_coffee["union_id"].as_str().expect("uid coffee");
    let uid_bakery = id_bakery["union_id"].as_str().expect("uid bakery");
    let uid_other = id_other["union_id"].as_str().expect("uid other");
    assert!(uid_coffee.starts_with("fb_uid_"));
    assert_eq!(uid_coffee, uid_bakery, "UnionID must match within same org");
    assert_ne!(uid_coffee, uid_other, "UnionID must differ across orgs");

    // 5. Offline ES256 JWKS verification of id_token succeeds for matching aud & rejects wrong aud.
    let issuer = state.config.normalized_public_base_url();
    let now_secs = chrono::Utc::now().timestamp();
    let token_coffee = id_coffee["id_token"].as_str().expect("id_token");
    let verified = verify_miniapp_id_token(&jwks, token_coffee, &issuer, "com.acme.coffee", now_secs)
        .expect("ES256 id_token must verify against /.well-known/jwks.json");
    assert_eq!(verified.sub, oid_coffee);
    assert_eq!(verified.unionid.as_deref(), Some(uid_coffee));
    assert_eq!(verified.nonce.as_deref(), Some("nonce_coffee_1"));

    assert!(
        verify_miniapp_id_token(&jwks, token_coffee, &issuer, "com.acme.bakery", now_secs).is_err(),
        "id_token verified against wrong aud must fail"
    );
}

#[tokio::test]
async fn test_miniapp_auth_code_pkce_s256_one_time_replay_and_scope_enforcement() {
    let (_dir, state, app) = boot_test_server(false);
    let (_dev_uid, tok_dev) = register_user(&app, "dev_oauth_owner").await;
    let (alice_uid, tok_alice) = register_user(&app, "alice_oauth_user").await;

    // Seed verified email & phone for Alice in SQLite users table.
    state
        .db
        .set_user_email_verified(UserId(alice_uid), "alice@fabushi.dev")
        .expect("set email");
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute(
                "UPDATE users SET phone = '+14155550199' WHERE user_id = ?1",
                [alice_uid as i64],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.oauth/credentials",
        Some(&tok_dev),
        &[],
        Some(json!({ "developer_org_id": "org_oauth_1" })),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();

    // 1. Requesting ungranted sensitive scope `email` on /auth/code MUST fail with 403.
    let (st_ungranted, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.oauth/auth/code",
        Some(&tok_alice),
        &[],
        Some(json!({ "scopes": ["openid", "email"] })),
    )
    .await;
    assert_eq!(st_ungranted, StatusCode::FORBIDDEN);

    // 2. Grant `profile` only, then issue a PKCE S256 auth code.
    let (st_grant, grant_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.oauth/auth/scopes",
        Some(&tok_alice),
        &[],
        Some(json!({ "scopes": ["profile"], "reason": "Display profile badge" })),
    )
    .await;
    assert_eq!(st_grant, StatusCode::OK, "grant profile: {grant_val}");

    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk_extra_entropy_2026";
    let challenge = compute_pkce_s256_challenge(verifier).expect("pkce challenge");

    let (st_code, code_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.oauth/auth/code",
        Some(&tok_alice),
        &[],
        Some(json!({
            "scopes": ["openid", "profile"],
            "code_challenge": challenge,
            "code_challenge_method": "S256",
            "state": "csrf_state_42"
        })),
    )
    .await;
    assert_eq!(st_code, StatusCode::OK, "issue code: {code_val}");
    let raw_code = code_val["code"].as_str().expect("code").to_string();
    assert_eq!(code_val["state"].as_str(), Some("csrf_state_42"));

    // 3. Adversarial code2session failures: wrong secret, missing PKCE verifier, wrong PKCE verifier.
    let (st_bad_sec, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/auth/code2session",
        None,
        &[],
        Some(json!({
            "app_id": "com.acme.oauth",
            "app_secret": "fb_app_wrong_secret",
            "code": raw_code,
            "code_verifier": verifier
        })),
    )
    .await;
    assert_eq!(st_bad_sec, StatusCode::UNAUTHORIZED);

    let (st_bad_pkce, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/auth/code2session",
        None,
        &[],
        Some(json!({
            "app_id": "com.acme.oauth",
            "app_secret": app_secret,
            "code": raw_code,
            "code_verifier": "wrong_verifier_with_valid_rfc7636_length_1234567890"
        })),
    )
    .await;
    assert_eq!(st_bad_pkce, StatusCode::BAD_REQUEST);

    // 4. Valid code2session succeeds ONCE, then immediate replay MUST be rejected.
    let (st_ok, sess) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/auth/code2session",
        None,
        &[],
        Some(json!({
            "app_id": "com.acme.oauth",
            "app_secret": app_secret,
            "code": raw_code,
            "code_verifier": verifier
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "code2session failed: {sess}");
    let access_token = sess["access_token"].as_str().expect("access_token").to_string();
    assert!(access_token.starts_with("fb_mat_"));

    let (st_replay, replay_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/auth/code2session",
        None,
        &[],
        Some(json!({
            "app_id": "com.acme.oauth",
            "app_secret": app_secret,
            "code": raw_code,
            "code_verifier": verifier
        })),
    )
    .await;
    assert_eq!(st_replay, StatusCode::BAD_REQUEST);
    assert_eq!(replay_val["error"].as_str(), Some("code_already_used"));

    // 5. /userinfo rejects raw host bearer token & enforces strict scope filtering.
    let (st_host_tok, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/apps/auth/userinfo",
        Some(&tok_alice),
        &[],
        None,
    )
    .await;
    assert_eq!(st_host_tok, StatusCode::UNAUTHORIZED);

    let (st_ui1, ui1) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/apps/auth/userinfo",
        Some(&access_token),
        &[],
        None,
    )
    .await;
    assert_eq!(st_ui1, StatusCode::OK, "userinfo 1: {ui1}");
    assert_eq!(ui1["username"].as_str(), Some("alice_oauth_user"));
    assert!(ui1.get("email").is_none(), "email must not leak without scope");
    assert!(ui1.get("phone_number").is_none(), "phone must not leak without scope");

    // 6. Grant email + phone, exchange fresh code, confirm fields appear, then revoke email -> token revoked!
    let (st_g2, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.oauth/auth/scopes",
        Some(&tok_alice),
        &[],
        Some(json!({ "scopes": ["email", "phone"] })),
    )
    .await;
    assert_eq!(st_g2, StatusCode::OK);

    let (_, code2) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.acme.oauth/auth/code",
        Some(&tok_alice),
        &[],
        Some(json!({ "scopes": ["openid", "profile", "email", "phone"] })),
    )
    .await;
    let (_, sess2) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/auth/code2session",
        None,
        &[],
        Some(json!({
            "app_id": "com.acme.oauth",
            "app_secret": app_secret,
            "code": code2["code"].as_str().unwrap()
        })),
    )
    .await;
    let access_token2 = sess2["access_token"].as_str().unwrap().to_string();

    let (st_ui2, ui2) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/apps/auth/userinfo",
        Some(&access_token2),
        &[],
        None,
    )
    .await;
    assert_eq!(st_ui2, StatusCode::OK);
    assert_eq!(ui2["email"].as_str(), Some("alice@fabushi.dev"));
    assert_eq!(ui2["email_verified"].as_bool(), Some(true));
    assert_eq!(ui2["phone_number"].as_str(), Some("+14155550199"));

    let (st_rev, _) = send_json(
        &app,
        Method::DELETE,
        "/api/v1/fabushi/apps/com.acme.oauth/auth/scopes?scope=email",
        Some(&tok_alice),
        &[],
        None,
    )
    .await;
    assert_eq!(st_rev, StatusCode::OK);

    let (st_ui_after_rev, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/apps/auth/userinfo",
        Some(&access_token2),
        &[],
        None,
    )
    .await;
    assert_eq!(st_ui_after_rev, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_miniapp_stars_atomic_checkout_fee_split_ledger_refund_and_payout() {
    let (_dir, state, app) = boot_test_server(false);
    let (_mch_uid, tok_mch) = register_user(&app, "stars_merchant").await;
    let (bob_uid, tok_bob) = register_user(&app, "stars_buyer_bob").await;

    // Top up Bob's Stars wallet to 1000 XTR.
    state
        .db
        .topup_wallet_stars(UserId(bob_uid), 1000, "Initial test stars")
        .expect("topup stars");

    let (st_reg, mch) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/register",
        Some(&tok_mch),
        &[],
        Some(json!({
            "merchant_name": "CloudBrew Digital",
            "settlement_currency": "XTR",
            "payout_destination": "ton://UQTestMerchantWallet"
        })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK, "merchant register: {mch}");
    assert_eq!(mch["fee_bps"].as_u64(), Some(500));

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.cloudbrew.stars/credentials",
        Some(&tok_mch),
        &[],
        Some(json!({})),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();

    // 1. Create a 200 XTR order with matching line items & idempotency key.
    let (st_ord, ord) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[("idempotency-key", "idem_stars_001")],
        Some(json!({
            "app_id": "com.cloudbrew.stars",
            "app_secret": app_secret,
            "out_trade_no": "trade_stars_001",
            "title": "AI Pro Pack",
            "amount_minor": 200,
            "currency": "XTR",
            "goods_type": "digital",
            "line_items": [
                { "sku": "ai-pack", "label": "AI Credits x2", "quantity": 2, "unit_amount_minor": 100, "total_amount_minor": 200 }
            ]
        })),
    )
    .await;
    assert_eq!(st_ord, StatusCode::CREATED, "create order: {ord}");
    let order_id = ord["order_id"].as_str().unwrap().to_string();
    let pay_token = ord["pay_token"].as_str().unwrap().to_string();
    assert!(order_id.starts_with("ord_mapp_"));

    // Idempotent retry returns same order_id; conflicting amount returns 409.
    let (st_retry, ord_retry) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[("idempotency-key", "idem_stars_001")],
        Some(json!({
            "app_id": "com.cloudbrew.stars",
            "app_secret": app_secret,
            "out_trade_no": "trade_stars_001",
            "title": "AI Pro Pack",
            "amount_minor": 200,
            "currency": "XTR",
            "goods_type": "digital"
        })),
    )
    .await;
    assert_eq!(st_retry, StatusCode::OK);
    assert_eq!(ord_retry["order_id"].as_str(), Some(order_id.as_str()));

    let (st_conflict, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[("idempotency-key", "idem_stars_001")],
        Some(json!({
            "app_id": "com.cloudbrew.stars",
            "app_secret": app_secret,
            "out_trade_no": "trade_stars_001",
            "title": "Tampered",
            "amount_minor": 1,
            "currency": "XTR",
            "goods_type": "digital"
        })),
    )
    .await;
    assert_eq!(st_conflict, StatusCode::CONFLICT);

    // 2. Authoritative order detail returns merchant_name, allowed_rails, and Bob's balance.
    let (st_det, det) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/apps/payments/orders/{order_id}?platform=desktop&pay_token={pay_token}"),
        Some(&tok_bob),
        &[],
        None,
    )
    .await;
    assert_eq!(st_det, StatusCode::OK, "order detail: {det}");
    assert_eq!(det["merchant_name"].as_str(), Some("CloudBrew Digital"));
    assert_eq!(det["amount_minor"].as_i64(), Some(200));
    assert_eq!(det["buyer_stars_balance"].as_i64(), Some(1000));
    assert_eq!(det["allowed_rails"], json!(["stars"]));

    // 3. Tampered pay_token signature MUST be rejected with 400.
    let mut parts: Vec<String> = pay_token.split('.').map(str::to_string).collect();
    parts[1].push('A');
    let tampered_token = parts.join(".");
    let (st_tamper, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{order_id}/pay"),
        Some(&tok_bob),
        &[],
        Some(json!({
            "pay_token": tampered_token,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_tamper, StatusCode::BAD_REQUEST);

    // 4. Atomic Stars payment debits Bob (1000 -> 800), splits 5% fee (10 fee / 190 net), credits ledger.
    let (st_pay, pay_res) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{order_id}/pay"),
        Some(&tok_bob),
        &[],
        Some(json!({
            "pay_token": pay_token,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_pay, StatusCode::OK, "stars pay: {pay_res}");
    assert_eq!(pay_res["status"].as_str(), Some("paid"));
    assert_eq!(pay_res["buyer_stars_balance_after"].as_i64(), Some(800));
    assert!(pay_res["receipt_id"].as_str().unwrap().starts_with("rcpt_mapp_"));

    let (st_led, ledger) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/merchants/ledger",
        Some(&tok_mch),
        &[],
        None,
    )
    .await;
    assert_eq!(st_led, StatusCode::OK);
    assert_eq!(ledger["available_balance_minor"].as_i64(), Some(190));
    assert_eq!(ledger["entries"][0]["gross_minor"].as_i64(), Some(200));
    assert_eq!(ledger["entries"][0]["fee_minor"].as_i64(), Some(10));
    assert_eq!(ledger["entries"][0]["net_minor"].as_i64(), Some(190));

    // 5. Partial refund (100 XTR) + remaining partial refund (100 XTR) -> exact full reversal!
    let (st_r1, r1) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/refunds",
        None,
        &[
            ("x-fabushi-app-id", "com.cloudbrew.stars"),
            ("x-fabushi-app-secret", &app_secret),
        ],
        Some(json!({
            "order_id": order_id,
            "amount_minor": 100,
            "reason": "Partial refund 1",
            "idempotency_key": "rf_1"
        })),
    )
    .await;
    assert_eq!(st_r1, StatusCode::OK, "refund 1: {r1}");
    assert_eq!(r1["status"].as_str(), Some("partially_refunded"));
    assert_eq!(state.db.get_wallet_balance(UserId(bob_uid)).unwrap().stars_balance, 900);

    let (st_r2, r2) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/refunds",
        None,
        &[
            ("x-fabushi-app-id", "com.cloudbrew.stars"),
            ("x-fabushi-app-secret", &app_secret),
        ],
        Some(json!({
            "order_id": order_id,
            "amount_minor": 100,
            "reason": "Final refund",
            "idempotency_key": "rf_2"
        })),
    )
    .await;
    assert_eq!(st_r2, StatusCode::OK, "refund 2: {r2}");
    assert_eq!(r2["status"].as_str(), Some("refunded"));
    assert_eq!(state.db.get_wallet_balance(UserId(bob_uid)).unwrap().stars_balance, 1000);

    let (_, me_after_refund) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/merchants/me",
        Some(&tok_mch),
        &[],
        None,
    )
    .await;
    assert_eq!(me_after_refund["available_balance_minor"].as_i64(), Some(0));

    // Over-refund must be rejected.
    let (st_over, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/refunds",
        Some(&tok_mch),
        &[],
        Some(json!({ "order_id": order_id, "amount_minor": 1 })),
    )
    .await;
    assert_eq!(st_over, StatusCode::CONFLICT);

    // 6. Second Stars sale (500 XTR -> 475 merchant net) + Payout (400 ok, 100 overdraft 402).
    let (_, ord2) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.cloudbrew.stars",
            "app_secret": app_secret,
            "out_trade_no": "trade_stars_002",
            "title": "Season Pass",
            "amount_minor": 500,
            "currency": "XTR",
            "goods_type": "digital"
        })),
    )
    .await;
    let oid2 = ord2["order_id"].as_str().unwrap();
    let pt2 = ord2["pay_token"].as_str().unwrap();
    let (st_p2, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid2}/pay"),
        Some(&tok_bob),
        &[],
        Some(json!({ "pay_token": pt2, "rail": "stars", "platform": "desktop" })),
    )
    .await;
    assert_eq!(st_p2, StatusCode::OK);

    let (st_po1, po1) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/payouts",
        Some(&tok_mch),
        &[],
        Some(json!({ "amount_minor": 400, "currency": "XTR", "idempotency_key": "po_1" })),
    )
    .await;
    assert_eq!(st_po1, StatusCode::OK, "payout 1: {po1}");
    assert_eq!(po1["balance_after_minor"].as_i64(), Some(75));

    let (st_po_over, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/payouts",
        Some(&tok_mch),
        &[],
        Some(json!({ "amount_minor": 100, "currency": "XTR" })),
    )
    .await;
    assert_eq!(st_po_over, StatusCode::PAYMENT_REQUIRED);
}

#[tokio::test]
async fn test_miniapp_ios_digital_compliance_blocking_and_ssrf_notify_url_protection() {
    let (_dir, _state, app) = boot_test_server(false);
    let (_mch_uid, tok_mch) = register_user(&app, "compliance_merchant").await;
    let (_buyer_uid, tok_buyer) = register_user(&app, "compliance_buyer").await;

    // 1. SSRF-blocked merchant webhook_url MUST be rejected on registration & credentials.
    for blocked_url in [
        "http://127.0.0.1:9999/hook",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.8/internal",
        "https://localhost/hook",
        "http://public.example.com/non-https",
    ] {
        let (st_m, val_m) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/merchants/register",
            Some(&tok_mch),
            &[],
            Some(json!({
                "merchant_name": "Evil SSRF Corp",
                "settlement_currency": "CNY",
                "webhook_url": blocked_url
            })),
        )
        .await;
        assert_eq!(
            st_m,
            StatusCode::BAD_REQUEST,
            "SSRF URL `{blocked_url}` should be blocked: {val_m}"
        );
        assert_eq!(val_m["error"].as_str(), Some("ssrf_blocked_url"));
    }

    // Register clean merchant & credentials.
    let (st_ok, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/register",
        Some(&tok_mch),
        &[],
        Some(json!({ "merchant_name": "Compliant Shop", "settlement_currency": "CNY" })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.compliant.app/credentials",
        Some(&tok_mch),
        &[],
        Some(json!({})),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();

    // Order creation with SSRF notify_url MUST fail closed with 400 ssrf_blocked_url.
    let (st_ssrf_ord, val_ssrf_ord) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.compliant.app",
            "app_secret": app_secret,
            "out_trade_no": "ssrf_ord_1",
            "title": "Test",
            "amount_minor": 1999,
            "currency": "CNY",
            "goods_type": "digital",
            "notify_url": "http://169.254.169.254/steal"
        })),
    )
    .await;
    assert_eq!(st_ssrf_ord, StatusCode::BAD_REQUEST);
    assert_eq!(val_ssrf_ord["error"].as_str(), Some("ssrf_blocked_url"));

    // 2. Digital CNY order is strictly blocked on iOS and Android (App Store / Play compliance).
    let (st_dig, dig_ord) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.compliant.app",
            "app_secret": app_secret,
            "out_trade_no": "dig_cny_001",
            "title": "Digital Skin",
            "amount_minor": 1999,
            "currency": "CNY",
            "goods_type": "digital"
        })),
    )
    .await;
    assert_eq!(st_dig, StatusCode::CREATED);
    let dig_id = dig_ord["order_id"].as_str().unwrap();
    let dig_pt = dig_ord["pay_token"].as_str().unwrap();

    let (_, det_ios) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/apps/payments/orders/{dig_id}?platform=ios"),
        Some(&tok_buyer),
        &[],
        None,
    )
    .await;
    assert_eq!(det_ios["allowed_rails"], json!([]));

    let (st_ios_block, val_ios) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{dig_id}/pay"),
        Some(&tok_buyer),
        &[],
        Some(json!({ "pay_token": dig_pt, "rail": "alipay", "platform": "ios" })),
    )
    .await;
    assert_eq!(st_ios_block, StatusCode::FORBIDDEN);
    assert_eq!(val_ios["error"].as_str(), Some("compliance_blocked"));

    let (st_and_block, val_and) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{dig_id}/pay"),
        Some(&tok_buyer),
        &[],
        Some(json!({ "pay_token": dig_pt, "rail": "stripe", "platform": "android" })),
    )
    .await;
    assert_eq!(st_and_block, StatusCode::FORBIDDEN);
    assert_eq!(val_and["error"].as_str(), Some("compliance_blocked"));

    // 3. Physical CNY order IS allowed on iOS (physical goods exemption).
    let (_, phys_ord) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.compliant.app",
            "app_secret": app_secret,
            "out_trade_no": "phys_cny_001",
            "title": "Coffee Beans 500g",
            "amount_minor": 4900,
            "currency": "CNY",
            "goods_type": "physical"
        })),
    )
    .await;
    let phys_id = phys_ord["order_id"].as_str().unwrap();
    let (_, det_phys_ios) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/apps/payments/orders/{phys_id}?platform=ios"),
        Some(&tok_buyer),
        &[],
        None,
    )
    .await;
    assert_eq!(det_phys_ios["allowed_rails"], json!(["alipay", "wechat", "stripe"]));
}

#[derive(Default)]
struct CapturedMerchantWebhook {
    timestamp: String,
    signature: String,
    event_id: String,
    body: Vec<u8>,
}

struct MockMerchantState {
    webhook_secret: String,
    webhooks: Mutex<Vec<CapturedMerchantWebhook>>,
    pre_checkouts: Mutex<Vec<CapturedMerchantWebhook>>,
}

#[tokio::test]
async fn test_miniapp_pre_checkout_signed_merchant_webhook_and_fiat_psp_settlement() {
    let _env_guard = ENV_RWLOCK.write().await;
    let (_dir, state, app) = boot_test_server(true);
    let (_mch_uid, tok_mch) = register_user(&app, "fiat_mch_owner").await;
    let (buyer_uid, tok_buyer) = register_user(&app, "fiat_buyer_user").await;
    state
        .db
        .topup_wallet_stars(UserId(buyer_uid), 500, "Stars for pre_checkout")
        .expect("topup");

    let (st_reg, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/register",
        Some(&tok_mch),
        &[],
        Some(json!({ "merchant_name": "Global Merchant", "settlement_currency": "CNY" })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.global.merchant/credentials",
        Some(&tok_mch),
        &[],
        Some(json!({})),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();
    let webhook_secret = cred["webhook_secret"].as_str().unwrap().to_string();

    // Spin up a real local mock merchant HTTP server to verify signed pre_checkout & webhooks.
    let mock_state = Arc::new(MockMerchantState {
        webhook_secret: webhook_secret.clone(),
        webhooks: Mutex::new(Vec::new()),
        pre_checkouts: Mutex::new(Vec::new()),
    });
    let mock_router = Router::new()
        .route(
            "/pre-checkout-ok",
            post(
                |AxumState(ms): AxumState<Arc<MockMerchantState>>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    let ts = headers
                        .get("x-fabushi-timestamp")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let sig = headers
                        .get("x-fabushi-signature")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let eid = headers
                        .get("x-fabushi-event-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let ts_i64 = ts.parse::<i64>().unwrap_or(0);
                    let valid = verify_merchant_webhook(
                        &ms.webhook_secret,
                        ts_i64,
                        &body,
                        &sig,
                        chrono::Utc::now().timestamp(),
                        DEFAULT_MERCHANT_WEBHOOK_TOLERANCE_SECS,
                    )
                    .is_ok();
                    ms.pre_checkouts.lock().push(CapturedMerchantWebhook {
                        timestamp: ts,
                        signature: sig,
                        event_id: eid,
                        body: body.to_vec(),
                    });
                    (StatusCode::OK, Json(json!({ "ok": valid }))).into_response()
                },
            ),
        )
        .route(
            "/pre-checkout-deny",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(json!({ "ok": false, "error_message": "SKU sold out" })),
                )
                    .into_response()
            }),
        )
        .route(
            "/webhook",
            post(
                |AxumState(ms): AxumState<Arc<MockMerchantState>>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    ms.webhooks.lock().push(CapturedMerchantWebhook {
                        timestamp: headers
                            .get("x-fabushi-timestamp")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string(),
                        signature: headers
                            .get("x-fabushi-signature")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string(),
                        event_id: headers
                            .get("x-fabushi-event-id")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string(),
                        body: body.to_vec(),
                    });
                    (StatusCode::OK, Json(json!({ "received": true }))).into_response()
                },
            ),
        )
        .route(
            "/v1/checkout/sessions",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(json!({
                        "id": "cs_mapp_mock_001",
                        "url": "https://checkout.stripe.com/c/pay/cs_mapp_mock_001"
                    })),
                )
                    .into_response()
            }),
        )
        .route(
            "/v3/pay/transactions/native",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(json!({
                        "code_url": "weixin://wxpay/bizpayurl?pr=mock_native_001"
                    })),
                )
                    .into_response()
            }),
        )
        .with_state(Arc::clone(&mock_state));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock merchant");
    let addr = listener.local_addr().unwrap();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });
    let base_mock = format!("http://127.0.0.1:{}", addr.port());

    // 1. pre_checkout rejection closes order & preserves buyer Stars balance.
    let (_, ord_deny) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.global.merchant",
            "app_secret": app_secret,
            "out_trade_no": "pre_deny_001",
            "title": "Limited Drop",
            "amount_minor": 100,
            "currency": "XTR",
            "goods_type": "digital",
            "pre_checkout_url": format!("{base_mock}/pre-checkout-deny")
        })),
    )
    .await;
    let (st_deny, val_deny) = send_json(
        &app,
        Method::POST,
        &format!(
            "/api/v1/fabushi/apps/payments/orders/{}/pay",
            ord_deny["order_id"].as_str().unwrap()
        ),
        Some(&tok_buyer),
        &[],
        Some(json!({
            "pay_token": ord_deny["pay_token"].as_str().unwrap(),
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_deny, StatusCode::CONFLICT, "pre_checkout deny: {val_deny}");
    assert_eq!(val_deny["error"].as_str(), Some("pre_checkout_rejected"));
    assert_eq!(state.db.get_wallet_balance(UserId(buyer_uid)).unwrap().stars_balance, 500);

    // 2. pre_checkout OK allows Stars settlement AND delivers HMAC-signed payment.succeeded webhook.
    let (_, ord_ok) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.global.merchant",
            "app_secret": app_secret,
            "out_trade_no": "pre_ok_001",
            "title": "Verified Pack",
            "amount_minor": 100,
            "currency": "XTR",
            "goods_type": "digital",
            "pre_checkout_url": format!("{base_mock}/pre-checkout-ok"),
            "notify_url": format!("{base_mock}/webhook")
        })),
    )
    .await;
    let oid_ok = ord_ok["order_id"].as_str().unwrap().to_string();
    let (st_paid, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_ok}/pay"),
        Some(&tok_buyer),
        &[],
        Some(json!({
            "pay_token": ord_ok["pay_token"].as_str().unwrap(),
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_paid, StatusCode::OK);
    {
        let pre = mock_state.pre_checkouts.lock();
        assert_eq!(pre.len(), 1);
        assert!(pre[0].event_id.starts_with("evt_pre_"));
    }
    {
        let whs = mock_state.webhooks.lock();
        assert_eq!(whs.len(), 1, "expected 1 delivered merchant webhook");
        let w = &whs[0];
        assert!(w.event_id.starts_with("evt_mapp_"));
        let ts = w.timestamp.parse::<i64>().expect("valid timestamp");
        verify_merchant_webhook(
            &webhook_secret,
            ts,
            &w.body,
            &w.signature,
            chrono::Utc::now().timestamp(),
            DEFAULT_MERCHANT_WEBHOOK_TOLERANCE_SECS,
        )
        .expect("merchant webhook HMAC-SHA256 must verify");
        let ev: Value = serde_json::from_slice(&w.body).unwrap();
        assert_eq!(ev["event_type"].as_str(), Some("payment.succeeded"));
        assert_eq!(ev["order_id"].as_str(), Some(oid_ok.as_str()));
        assert_eq!(ev["gross_minor"].as_i64(), Some(100));
        assert_eq!(ev["platform_fee_minor"].as_i64(), Some(5));
        assert_eq!(ev["merchant_net_minor"].as_i64(), Some(95));
    }
    let (st_wh_list, wh_list) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/apps/payments/webhooks/{oid_ok}"),
        Some(&tok_mch),
        &[],
        None,
    )
    .await;
    assert_eq!(st_wh_list, StatusCode::OK);
    assert_eq!(wh_list["deliveries"][0]["status"].as_str(), Some("delivered"));

    // 3. Real Fiat PSP Webhook Fulfillment (Stripe + Alipay RSA2 + WeChat Pay v3 AEAD).
    let (rsa_priv, rsa_spki) = generate_ephemeral_rsa2048_keypair();
    let wechat_v3_key = "0123456789abcdef0123456789abcdef";
    let _env = ScopedEnvVars::set(&[
        ("STRIPE_SECRET_KEY", Some("sk_test_miniapp_fiat")),
        ("STRIPE_WEBHOOK_SECRET", Some("whsec_miniapp_stripe_test")),
        ("STRIPE_API_BASE", Some(&base_mock)),
        ("ALIPAY_PRIVATE_KEY", Some(&rsa_priv)),
        ("ALIPAY_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_MCH_ID", Some("1900001234")),
        ("WECHAT_APP_ID", Some("wx_test_miniapp_001")),
        ("WECHAT_SERIAL_NO", Some("SERIAL_TEST_001")),
        ("WECHAT_PRIVATE_KEY", Some(&rsa_priv)),
        ("WECHAT_API_V3_KEY", Some(wechat_v3_key)),
        ("WECHAT_PLATFORM_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_API_BASE", Some(&base_mock)),
    ]);

    // 3a. Stripe USD order ($20.00 = 2000 cents -> fee 100, net 1900).
    let (_, ord_stripe) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.global.merchant",
            "app_secret": app_secret,
            "out_trade_no": "fiat_stripe_001",
            "title": "Stripe Hardware Kit",
            "amount_minor": 2000,
            "currency": "USD",
            "goods_type": "physical",
            "notify_url": format!("{base_mock}/webhook")
        })),
    )
    .await;
    let oid_stripe = ord_stripe["order_id"].as_str().unwrap().to_string();
    let (st_spay, spay) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_stripe}/pay"),
        Some(&tok_buyer),
        &[],
        Some(json!({
            "pay_token": ord_stripe["pay_token"].as_str().unwrap(),
            "rail": "stripe",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_spay, StatusCode::OK, "stripe init: {spay}");
    assert_eq!(spay["status"].as_str(), Some("pending_pay"));
    assert!(spay["checkout_url"].as_str().is_some());

    let stripe_evt_body = json!({
        "id": "evt_stripe_mapp_001",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": "cs_mapp_live_1",
                "client_reference_id": oid_stripe,
                "payment_status": "paid",
                "amount_total": 2000,
                "currency": "usd",
                "metadata": { "order_id": oid_stripe }
            }
        }
    })
    .to_string();
    let now_secs = chrono::Utc::now().timestamp();
    let stripe_sig = sign_stripe_signature(
        "whsec_miniapp_stripe_test",
        now_secs,
        stripe_evt_body.as_bytes(),
    )
    .expect("sign stripe");

    let (st_sw_bad, _) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/stripe",
        &[
            ("stripe-signature", "t=1700000000,v1=deadbeef"),
            ("content-type", "application/json"),
        ],
        Some(stripe_evt_body.as_bytes().to_vec()),
    )
    .await;
    assert_eq!(st_sw_bad, StatusCode::UNAUTHORIZED);

    let (st_sw1, sw1_bytes) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/stripe",
        &[
            ("stripe-signature", &stripe_sig),
            ("content-type", "application/json"),
        ],
        Some(stripe_evt_body.as_bytes().to_vec()),
    )
    .await;
    assert_eq!(st_sw1, StatusCode::OK);
    let sw1: Value = serde_json::from_slice(&sw1_bytes).unwrap();
    assert_eq!(sw1["deduplicated"].as_bool(), Some(false));
    assert_eq!(sw1["order_id"].as_str(), Some(oid_stripe.as_str()));

    // Replay is deduplicated.
    let (st_sw2, sw2_bytes) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/stripe",
        &[
            ("stripe-signature", &stripe_sig),
            ("content-type", "application/json"),
        ],
        Some(stripe_evt_body.as_bytes().to_vec()),
    )
    .await;
    assert_eq!(st_sw2, StatusCode::OK);
    let sw2: Value = serde_json::from_slice(&sw2_bytes).unwrap();
    assert_eq!(sw2["deduplicated"].as_bool(), Some(true));

    // 3b. Alipay RSA2 CNY order (¥10.00 = 1000 fen -> fee 50, net 950).
    let (_, ord_ali) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.global.merchant",
            "app_secret": app_secret,
            "out_trade_no": "fiat_ali_001",
            "title": "Alipay Tea Box",
            "amount_minor": 1000,
            "currency": "CNY",
            "goods_type": "physical"
        })),
    )
    .await;
    let oid_ali = ord_ali["order_id"].as_str().unwrap().to_string();
    let (st_apay, apay) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_ali}/pay"),
        Some(&tok_buyer),
        &[],
        Some(json!({
            "pay_token": ord_ali["pay_token"].as_str().unwrap(),
            "rail": "alipay",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_apay, StatusCode::OK);
    assert!(apay["order_string"].as_str().is_some());

    let mut ali_params = BTreeMap::new();
    ali_params.insert("notify_id".to_string(), "ali_notify_mapp_001".to_string());
    ali_params.insert("out_trade_no".to_string(), oid_ali.clone());
    ali_params.insert("trade_no".to_string(), "20261207_ali_trade_01".to_string());
    ali_params.insert("total_amount".to_string(), "10.00".to_string());
    ali_params.insert("trade_status".to_string(), "TRADE_SUCCESS".to_string());
    ali_params.insert("sign_type".to_string(), "RSA2".to_string());
    let ali_canon = alipay_canonical_sign_content(&ali_params);
    let ali_sig = alipay_sign_rsa2(&ali_canon, &rsa_priv).expect("sign alipay");
    ali_params.insert("sign".to_string(), ali_sig);
    let ali_form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(ali_params.iter())
        .finish();
    let (st_aw, aw_bytes) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/alipay",
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(ali_form.into_bytes()),
    )
    .await;
    assert_eq!(st_aw, StatusCode::OK);
    let aw: Value = serde_json::from_slice(&aw_bytes).unwrap();
    assert_eq!(aw["order_id"].as_str(), Some(oid_ali.as_str()));
    assert_eq!(aw["deduplicated"].as_bool(), Some(false));

    // 3c. WeChat Pay v3 AEAD CNY order (¥30.00 = 3000 fen -> fee 150, net 2850).
    let (_, ord_wx) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.global.merchant",
            "app_secret": app_secret,
            "out_trade_no": "fiat_wx_001",
            "title": "WeChat Tea Set",
            "amount_minor": 3000,
            "currency": "CNY",
            "goods_type": "physical"
        })),
    )
    .await;
    let oid_wx = ord_wx["order_id"].as_str().unwrap().to_string();
    let (st_wpay, wpay) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_wx}/pay"),
        Some(&tok_buyer),
        &[],
        Some(json!({
            "pay_token": ord_wx["pay_token"].as_str().unwrap(),
            "rail": "wechat",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_wpay, StatusCode::OK);
    assert!(wpay["qr_code_url"].as_str().is_some());

    let wx_plain = json!({
        "out_trade_no": oid_wx,
        "transaction_id": "420000202612070001",
        "trade_state": "SUCCESS",
        "amount": { "total": 3000, "currency": "CNY" }
    })
    .to_string();
    let wx_nonce = "123456789012";
    let wx_aad = "transaction";
    let wx_ct = wechat_encrypt_aead_aes_256_gcm(
        wechat_v3_key.as_bytes(),
        wx_aad.as_bytes(),
        wx_nonce.as_bytes(),
        wx_plain.as_bytes(),
    )
    .expect("encrypt wechat");
    let wx_body = json!({
        "id": "wx_evt_mapp_001",
        "event_type": "TRANSACTION.SUCCESS",
        "resource": {
            "ciphertext": wx_ct,
            "nonce": wx_nonce,
            "associated_data": wx_aad
        }
    })
    .to_string();
    let wx_ts = chrono::Utc::now().timestamp().to_string();
    let wx_hdr_nonce = "hdrnonce12345";
    let wx_msg = wechat_canonical_sign_message(&wx_ts, wx_hdr_nonce, &wx_body);
    let wx_sig = wechat_sign_rsa_sha256(&wx_msg, &rsa_priv).expect("sign wechat");
    let (st_ww, ww_bytes) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/wechat",
        &[
            ("content-type", "application/json"),
            ("wechatpay-timestamp", &wx_ts),
            ("wechatpay-nonce", wx_hdr_nonce),
            ("wechatpay-signature", &wx_sig),
        ],
        Some(wx_body.into_bytes()),
    )
    .await;
    assert_eq!(st_ww, StatusCode::OK);
    let ww: Value = serde_json::from_slice(&ww_bytes).unwrap();
    assert_eq!(ww["code"].as_str(), Some("SUCCESS"));
    assert_eq!(ww["order_id"].as_str(), Some(oid_wx.as_str()));

    // Total merchant available net balance: 95 (Stars) + 1900 (Stripe) + 950 (Alipay) + 2850 (WeChat) = 5795!
    let (_, me_final) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/merchants/me",
        Some(&tok_mch),
        &[],
        None,
    )
    .await;
    assert_eq!(me_final["available_balance_minor"].as_i64(), Some(5795));

    mock_task.abort();
}

#[tokio::test]
async fn test_webapp_js_open_invoice_zero_auth_token_leak_and_init_data_freshness() {
    let (_dir, state, app) = boot_test_server(false);
    let (owner_uid, tok_owner) = register_user(&app, "webapp_sec_owner").await;

    // 1. /js/telegram-web-app.js must expose openInvoice + invoice_closed and ZERO __TG_AUTH_TOKEN__.
    let (st_js, js_bytes) =
        send_raw(&app, Method::GET, "/js/telegram-web-app.js", &[], None).await;
    assert_eq!(st_js, StatusCode::OK);
    let js_text = String::from_utf8_lossy(&js_bytes);
    assert!(js_text.contains("openInvoice:"), "must expose openInvoice");
    assert!(js_text.contains("web_app_open_invoice"), "must post web_app_open_invoice");
    assert!(js_text.contains("invoice_closed"), "must handle invoice_closed");
    assert!(
        !js_text.contains("__TG_AUTH_TOKEN__"),
        "/js/telegram-web-app.js must NEVER read or expose host __TG_AUTH_TOKEN__"
    );

    // 2. Seed a bot + MiniApp, verify served HTML never contains __TG_AUTH_TOKEN__, and enforce auth_date freshness.
    let bot = state
        .db
        .create_registered_bot(
            owner_uid as i64,
            "fresh_init_bot",
            "Fresh Init Bot",
            "desc",
            "about",
            "persona",
            "",
            "",
            "[]",
            false,
            false,
        )
        .expect("create bot");
    let _miniapp = state
        .db
        .create_or_upsert_mini_app(
            bot.bot_user_id,
            &bot.username,
            "shop",
            "Shop MiniApp",
            "desc",
            "commerce",
            "S",
            None,
            &json!({ "title": "Shop" }).to_string(),
            true,
            false,
            false,
        )
        .expect("create miniapp");

    let (st_html, html_bytes) = send_raw(
        &app,
        Method::GET,
        &format!("/miniapps/{}/shop", bot.username),
        &[],
        None,
    )
    .await;
    assert_eq!(st_html, StatusCode::OK);
    let html_text = String::from_utf8_lossy(&html_bytes);
    assert!(
        !html_text.contains("__TG_AUTH_TOKEN__"),
        "Served MiniApp HTML must NEVER reference __TG_AUTH_TOKEN__"
    );

    let now_secs = chrono::Utc::now().timestamp();
    let (fresh_init, _, _) = sign_webapp_init_data(
        &bot.bot_token,
        &[
            ("auth_date".to_string(), now_secs.to_string()),
            ("user".to_string(), json!({ "id": owner_uid }).to_string()),
        ],
    );
    let (stale_init, _, _) = sign_webapp_init_data(
        &bot.bot_token,
        &[
            ("auth_date".to_string(), (now_secs - 600).to_string()),
            ("user".to_string(), json!({ "id": owner_uid }).to_string()),
        ],
    );
    let (future_init, _, _) = sign_webapp_init_data(
        &bot.bot_token,
        &[
            ("auth_date".to_string(), (now_secs + 120).to_string()),
            ("user".to_string(), json!({ "id": owner_uid }).to_string()),
        ],
    );

    let (st_f, res_f) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/miniapps/{}/shop/validate-init-data", bot.username),
        Some(&tok_owner),
        &[],
        Some(json!({ "init_data": fresh_init })),
    )
    .await;
    assert_eq!(st_f, StatusCode::OK);
    assert_eq!(res_f["valid"].as_bool(), Some(true), "fresh initData: {res_f}");

    let (st_s, res_s) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/miniapps/{}/shop/validate-init-data", bot.username),
        Some(&tok_owner),
        &[],
        Some(json!({ "init_data": stale_init })),
    )
    .await;
    assert_eq!(st_s, StatusCode::OK);
    assert_eq!(res_s["valid"].as_bool(), Some(false), "stale initData must be rejected: {res_s}");

    let (st_fut, res_fut) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/miniapps/{}/shop/validate-init-data", bot.username),
        Some(&tok_owner),
        &[],
        Some(json!({ "init_data": future_init })),
    )
    .await;
    assert_eq!(st_fut, StatusCode::OK);
    assert_eq!(res_fut["valid"].as_bool(), Some(false), "future skewed initData must be rejected: {res_fut}");
}

#[tokio::test]
async fn test_sec1_cross_currency_and_xtr_fiat_webhook_settlement_rejected() {
    let _env_guard = ENV_RWLOCK.write().await;
    let (_dir, state, app) = boot_test_server(false);
    let (_mch_uid, tok_mch) = register_user(&app, "sec1_mch_owner").await;

    let (st_reg, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/register",
        Some(&tok_mch),
        &[],
        Some(json!({ "merchant_name": "Sec1 Global Shop", "settlement_currency": "USD" })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.sec1.shop/credentials",
        Some(&tok_mch),
        &[],
        Some(json!({})),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();

    let (rsa_priv, rsa_spki) = generate_ephemeral_rsa2048_keypair();
    let wechat_v3_key = "0123456789abcdef0123456789abcdef";
    let _env = ScopedEnvVars::set(&[
        ("STRIPE_SECRET_KEY", Some("sk_test_sec1")),
        ("STRIPE_WEBHOOK_SECRET", Some("whsec_sec1_stripe")),
        ("STRIPE_API_BASE", None),
        ("ALIPAY_PRIVATE_KEY", Some(&rsa_priv)),
        ("ALIPAY_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_MCH_ID", Some("1900009999")),
        ("WECHAT_PRIVATE_KEY", Some(&rsa_priv)),
        ("WECHAT_API_V3_KEY", Some(wechat_v3_key)),
        ("WECHAT_PLATFORM_PUBLIC_KEY", Some(&rsa_spki)),
        ("WECHAT_API_BASE", None),
    ]);

    // Create a USD physical order (2000 cents = $20.00) and an XTR digital order (2000 XTR).
    let (st_usd, ord_usd) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.sec1.shop",
            "app_secret": app_secret,
            "out_trade_no": "sec1_usd_2000",
            "title": "USD Hardware",
            "amount_minor": 2000,
            "currency": "USD",
            "goods_type": "physical"
        })),
    )
    .await;
    assert_eq!(st_usd, StatusCode::CREATED);
    let oid_usd = ord_usd["order_id"].as_str().unwrap().to_string();

    let (st_xtr, ord_xtr) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.sec1.shop",
            "app_secret": app_secret,
            "out_trade_no": "sec1_xtr_2000",
            "title": "Stars Bundle",
            "amount_minor": 2000,
            "currency": "XTR",
            "goods_type": "digital"
        })),
    )
    .await;
    assert_eq!(st_xtr, StatusCode::CREATED);
    let oid_xtr = ord_xtr["order_id"].as_str().unwrap().to_string();

    let build_alipay_form =
        |notify_id: &str, out_trade_no: &str, currency: Option<&str>| -> Vec<u8> {
            let mut params = BTreeMap::new();
            params.insert("notify_id".to_string(), notify_id.to_string());
            params.insert("out_trade_no".to_string(), out_trade_no.to_string());
            params.insert("trade_no".to_string(), format!("ali_{notify_id}"));
            params.insert("total_amount".to_string(), "20.00".to_string());
            params.insert("trade_status".to_string(), "TRADE_SUCCESS".to_string());
            params.insert("sign_type".to_string(), "RSA2".to_string());
            if let Some(cur) = currency {
                params.insert("currency".to_string(), cur.to_string());
            }
            let canon = alipay_canonical_sign_content(&params);
            let sig = alipay_sign_rsa2(&canon, &rsa_priv).expect("sign alipay");
            params.insert("sign".to_string(), sig);
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(params.iter())
                .finish()
                .into_bytes()
        };

    // 1. CNY Alipay webhook (default CNY currency) MUST NOT settle USD order of equal minor 2000.
    let (st_ali_usd, body_ali_usd) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/alipay",
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(build_alipay_form("ali_cross_usd_1", &oid_usd, None)),
    )
    .await;
    assert_eq!(
        st_ali_usd,
        StatusCode::BAD_REQUEST,
        "ali->usd must fail: {}",
        String::from_utf8_lossy(&body_ali_usd)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_usd).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    // 2. Alipay webhook claiming currency=USD MUST STILL fail (Alipay rail disallowed for USD).
    let (st_ali_usd_spoof, body_ali_usd_spoof) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/alipay",
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(build_alipay_form("ali_cross_usd_2", &oid_usd, Some("USD"))),
    )
    .await;
    assert_eq!(
        st_ali_usd_spoof,
        StatusCode::BAD_REQUEST,
        "ali(USD)->usd must fail: {}",
        String::from_utf8_lossy(&body_ali_usd_spoof)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_usd).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    // 3. CNY Alipay webhook MUST NOT settle XTR Stars order of equal minor 2000.
    let (st_ali_xtr, body_ali_xtr) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/alipay",
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(build_alipay_form("ali_cross_xtr_1", &oid_xtr, None)),
    )
    .await;
    assert_eq!(
        st_ali_xtr,
        StatusCode::BAD_REQUEST,
        "ali->xtr must fail: {}",
        String::from_utf8_lossy(&body_ali_xtr)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_xtr).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    let build_wechat_req =
        |evt_id: &str, out_trade_no: &str, currency: &str| -> (String, String, String, Vec<u8>) {
            let plain = json!({
                "out_trade_no": out_trade_no,
                "transaction_id": format!("wx_{evt_id}"),
                "trade_state": "SUCCESS",
                "amount": { "total": 2000, "currency": currency }
            })
            .to_string();
            let nonce = "123456789012";
            let aad = "transaction";
            let ct = wechat_encrypt_aead_aes_256_gcm(
                wechat_v3_key.as_bytes(),
                aad.as_bytes(),
                nonce.as_bytes(),
                plain.as_bytes(),
            )
            .expect("encrypt wechat");
            let body = json!({
                "id": evt_id,
                "event_type": "TRANSACTION.SUCCESS",
                "resource": {
                    "ciphertext": ct,
                    "nonce": nonce,
                    "associated_data": aad
                }
            })
            .to_string();
            let ts = chrono::Utc::now().timestamp().to_string();
            let hdr_nonce = "sec1wxnonce99";
            let msg = wechat_canonical_sign_message(&ts, hdr_nonce, &body);
            let sig = wechat_sign_rsa_sha256(&msg, &rsa_priv).expect("sign wechat");
            (ts, hdr_nonce.to_string(), sig, body.into_bytes())
        };

    // 4. CNY WeChat webhook MUST NOT settle USD order of equal minor 2000.
    let (ts1, hn1, sig1, body1) = build_wechat_req("wx_cross_usd_1", &oid_usd, "CNY");
    let (st_wx_usd, resp_wx_usd) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/wechat",
        &[
            ("content-type", "application/json"),
            ("wechatpay-timestamp", &ts1),
            ("wechatpay-nonce", &hn1),
            ("wechatpay-signature", &sig1),
        ],
        Some(body1),
    )
    .await;
    assert_eq!(
        st_wx_usd,
        StatusCode::BAD_REQUEST,
        "wx(CNY)->usd must fail: {}",
        String::from_utf8_lossy(&resp_wx_usd)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_usd).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    // 5. WeChat webhook claiming currency=USD MUST STILL fail (WeChat rail disallowed for USD).
    let (ts2, hn2, sig2, body2) = build_wechat_req("wx_cross_usd_2", &oid_usd, "USD");
    let (st_wx_usd_spoof, resp_wx_usd_spoof) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/wechat",
        &[
            ("content-type", "application/json"),
            ("wechatpay-timestamp", &ts2),
            ("wechatpay-nonce", &hn2),
            ("wechatpay-signature", &sig2),
        ],
        Some(body2),
    )
    .await;
    assert_eq!(
        st_wx_usd_spoof,
        StatusCode::BAD_REQUEST,
        "wx(USD)->usd must fail: {}",
        String::from_utf8_lossy(&resp_wx_usd_spoof)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_usd).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    // 6. CNY WeChat webhook MUST NOT settle XTR Stars order of equal minor 2000.
    let (ts3, hn3, sig3, body3) = build_wechat_req("wx_cross_xtr_1", &oid_xtr, "CNY");
    let (st_wx_xtr, resp_wx_xtr) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/wechat",
        &[
            ("content-type", "application/json"),
            ("wechatpay-timestamp", &ts3),
            ("wechatpay-nonce", &hn3),
            ("wechatpay-signature", &sig3),
        ],
        Some(body3),
    )
    .await;
    assert_eq!(
        st_wx_xtr,
        StatusCode::BAD_REQUEST,
        "wx(CNY)->xtr must fail: {}",
        String::from_utf8_lossy(&resp_wx_xtr)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_xtr).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    // 7. Stripe webhook claiming currency=xtr MUST NOT settle an XTR Stars order.
    let stripe_xtr_body = json!({
        "id": "evt_stripe_xtr_attack",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": "cs_attack_xtr",
                "client_reference_id": oid_xtr,
                "payment_status": "paid",
                "amount_total": 2000,
                "currency": "xtr",
                "metadata": { "order_id": oid_xtr }
            }
        }
    })
    .to_string();
    let stripe_sig = sign_stripe_signature(
        "whsec_sec1_stripe",
        chrono::Utc::now().timestamp(),
        stripe_xtr_body.as_bytes(),
    )
    .expect("sign stripe");
    let (st_stripe_xtr, resp_stripe_xtr) = send_raw(
        &app,
        Method::POST,
        "/api/v1/billing/webhooks/stripe",
        &[
            ("stripe-signature", &stripe_sig),
            ("content-type", "application/json"),
        ],
        Some(stripe_xtr_body.into_bytes()),
    )
    .await;
    assert_eq!(
        st_stripe_xtr,
        StatusCode::BAD_REQUEST,
        "stripe->xtr must fail: {}",
        String::from_utf8_lossy(&resp_stripe_xtr)
    );
    assert_eq!(
        state.db.miniapp_get_payment_order(&oid_xtr).unwrap().unwrap().status,
        MiniAppOrderStatus::Created
    );

    // 8. Store-layer fail-closed check: missing/empty event_currency MUST be rejected.
    let now_ms = chrono::Utc::now().timestamp_millis();
    assert!(matches!(
        state.db.miniapp_record_fiat_webhook_and_settle_order_atomic(
            "stripe",
            "evt_missing_cur",
            "sha_missing_cur",
            &oid_usd,
            None,
            MiniAppPaymentRail::Stripe,
            2000,
            None,
            now_ms,
        ),
        Err(MiniAppStoreError::InvalidInput(_))
    ));
    assert!(matches!(
        state.db.miniapp_record_fiat_webhook_and_settle_order_atomic(
            "stripe",
            "evt_empty_cur",
            "sha_empty_cur",
            &oid_usd,
            None,
            MiniAppPaymentRail::Stripe,
            2000,
            Some("   "),
            now_ms,
        ),
        Err(MiniAppStoreError::InvalidInput(_))
    ));

    // Merchant balance MUST remain 0 after all rejected cross-currency / XTR attacks.
    let (_, me) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/merchants/me",
        Some(&tok_mch),
        &[],
        None,
    )
    .await;
    assert_eq!(me["available_balance_minor"].as_i64(), Some(0));
}

#[tokio::test]
async fn test_sec2_terminal_order_pay_rejected_before_pre_checkout_and_paid_idempotency() {
    let (_dir, state, app) = boot_test_server(true);
    let (_mch_uid, tok_mch) = register_user(&app, "sec2_mch_owner").await;
    let (buyer_a_uid, tok_buyer_a) = register_user(&app, "sec2_buyer_a").await;
    let (buyer_b_uid, tok_buyer_b) = register_user(&app, "sec2_buyer_b").await;

    state
        .db
        .topup_wallet_stars(UserId(buyer_a_uid), 500, "Stars A")
        .expect("topup A");
    state
        .db
        .topup_wallet_stars(UserId(buyer_b_uid), 500, "Stars B")
        .expect("topup B");

    let (st_reg, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/register",
        Some(&tok_mch),
        &[],
        Some(json!({ "merchant_name": "Sec2 Shop", "settlement_currency": "XTR" })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.sec2.shop/credentials",
        Some(&tok_mch),
        &[],
        Some(json!({})),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();
    let webhook_secret = cred["webhook_secret"].as_str().unwrap().to_string();

    let mock_state = Arc::new(MockMerchantState {
        webhook_secret,
        webhooks: Mutex::new(Vec::new()),
        pre_checkouts: Mutex::new(Vec::new()),
    });
    let mock_router = Router::new()
        .route(
            "/pre-checkout-ok",
            post(
                |AxumState(ms): AxumState<Arc<MockMerchantState>>,
                 headers: HeaderMap,
                 body: axum::body::Bytes| async move {
                    ms.pre_checkouts.lock().push(CapturedMerchantWebhook {
                        timestamp: headers
                            .get("x-fabushi-timestamp")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string(),
                        signature: headers
                            .get("x-fabushi-signature")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string(),
                        event_id: headers
                            .get("x-fabushi-event-id")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string(),
                        body: body.to_vec(),
                    });
                    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
                },
            ),
        )
        .with_state(Arc::clone(&mock_state));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock merchant");
    let addr = listener.local_addr().unwrap();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });
    let base_mock = format!("http://127.0.0.1:{}", addr.port());

    // 1. Create an order with pre_checkout_url, cancel it, then attempt /pay -> 409 WITHOUT pre_checkout!
    let (st_c1, ord_closed) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.sec2.shop",
            "app_secret": app_secret,
            "out_trade_no": "sec2_closed_001",
            "title": "Cancelled Pack",
            "amount_minor": 100,
            "currency": "XTR",
            "goods_type": "digital",
            "pre_checkout_url": format!("{base_mock}/pre-checkout-ok")
        })),
    )
    .await;
    assert_eq!(st_c1, StatusCode::CREATED);
    let oid_closed = ord_closed["order_id"].as_str().unwrap().to_string();
    let pt_closed = ord_closed["pay_token"].as_str().unwrap().to_string();

    let (st_cancel, cancel_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_closed}/cancel"),
        Some(&tok_buyer_a),
        &[],
        None,
    )
    .await;
    assert_eq!(st_cancel, StatusCode::OK, "cancel: {cancel_val}");
    assert_eq!(cancel_val["status"].as_str(), Some("closed"));

    let (st_pay_closed, pay_closed_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_closed}/pay"),
        Some(&tok_buyer_a),
        &[],
        Some(json!({
            "pay_token": pt_closed,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_pay_closed, StatusCode::CONFLICT, "pay closed: {pay_closed_val}");
    assert_eq!(pay_closed_val["error"].as_str(), Some("order_not_payable"));
    assert_eq!(
        mock_state.pre_checkouts.lock().len(),
        0,
        "SEC-2: /pay on cancelled/closed order MUST NOT trigger pre_checkout"
    );
    assert_eq!(
        state.db.get_wallet_balance(UserId(buyer_a_uid)).unwrap().stars_balance,
        500
    );

    // 2. Paid order: same buyer retry is idempotent without re-running pre_checkout; other buyer gets 403.
    let (st_c2, ord_paid) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.sec2.shop",
            "app_secret": app_secret,
            "out_trade_no": "sec2_paid_001",
            "title": "Paid Pack",
            "amount_minor": 100,
            "currency": "XTR",
            "goods_type": "digital",
            "pre_checkout_url": format!("{base_mock}/pre-checkout-ok")
        })),
    )
    .await;
    assert_eq!(st_c2, StatusCode::CREATED);
    let oid_paid = ord_paid["order_id"].as_str().unwrap().to_string();
    let pt_paid = ord_paid["pay_token"].as_str().unwrap().to_string();

    let (st_p1, p1_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_paid}/pay"),
        Some(&tok_buyer_a),
        &[],
        Some(json!({
            "pay_token": pt_paid,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_p1, StatusCode::OK, "first pay: {p1_val}");
    assert_eq!(p1_val["status"].as_str(), Some("paid"));
    assert_eq!(p1_val["buyer_stars_balance_after"].as_i64(), Some(400));
    assert_eq!(mock_state.pre_checkouts.lock().len(), 1);

    // Other buyer B calling /pay on Buyer A's paid order MUST get 403 without triggering pre_checkout.
    let (st_other_buyer, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_paid}/pay"),
        Some(&tok_buyer_b),
        &[],
        Some(json!({
            "pay_token": pt_paid,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_other_buyer, StatusCode::FORBIDDEN);
    assert_eq!(mock_state.pre_checkouts.lock().len(), 1);
    assert_eq!(
        state.db.get_wallet_balance(UserId(buyer_b_uid)).unwrap().stars_balance,
        500
    );

    // Same buyer A retrying /pay MUST return idempotent 200 Paid without re-running pre_checkout or re-charging.
    let (st_idem, idem_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_paid}/pay"),
        Some(&tok_buyer_a),
        &[],
        Some(json!({
            "pay_token": pt_paid,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_idem, StatusCode::OK, "idempotent pay: {idem_val}");
    assert_eq!(idem_val["status"].as_str(), Some("paid"));
    assert_eq!(idem_val["buyer_stars_balance_after"].as_i64(), Some(400));
    assert_eq!(mock_state.pre_checkouts.lock().len(), 1);
    assert_eq!(
        state.db.get_wallet_balance(UserId(buyer_a_uid)).unwrap().stars_balance,
        400
    );

    // 3. Refunded order MUST reject /pay with 409 order_not_payable WITHOUT triggering pre_checkout.
    let (st_rf, rf_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/refunds",
        Some(&tok_mch),
        &[],
        Some(json!({ "order_id": oid_paid, "reason": "SEC-2 test refund" })),
    )
    .await;
    assert_eq!(st_rf, StatusCode::OK, "refund: {rf_val}");
    assert_eq!(rf_val["status"].as_str(), Some("refunded"));

    let (st_pay_refunded, pay_ref_val) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/apps/payments/orders/{oid_paid}/pay"),
        Some(&tok_buyer_a),
        &[],
        Some(json!({
            "pay_token": pt_paid,
            "rail": "stars",
            "platform": "desktop"
        })),
    )
    .await;
    assert_eq!(st_pay_refunded, StatusCode::CONFLICT, "pay refunded: {pay_ref_val}");
    assert_eq!(pay_ref_val["error"].as_str(), Some("order_not_payable"));
    assert_eq!(mock_state.pre_checkouts.lock().len(), 1);

    mock_task.abort();
}

#[tokio::test]
async fn test_miniapp_fiat_checkout_fail_closed_when_unconfigured() {
    let _env_guard = ENV_RWLOCK.write().await;
    let (_dir, _state, app) = boot_test_server(true);
    let (_mch_uid, tok_mch) = register_user(&app, "failclosed_mch").await;
    let (_buyer_uid, tok_buyer) = register_user(&app, "failclosed_buyer").await;

    let (st_reg, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/merchants/register",
        Some(&tok_mch),
        &[],
        Some(json!({ "merchant_name": "FailClosed Shop", "settlement_currency": "CNY" })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);

    let (_, cred) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.failclosed.shop/credentials",
        Some(&tok_mch),
        &[],
        Some(json!({})),
    )
    .await;
    let app_secret = cred["app_secret"].as_str().unwrap().to_string();

    // 1. Unconfigured WeChat & Stripe MUST fail closed with 503 (never synthesize fake checkout/QR URLs).
    {
        let _env = ScopedEnvVars::set(&[
            ("STRIPE_SECRET_KEY", None),
            ("STRIPE_API_BASE", None),
            ("WECHAT_MCH_ID", None),
            ("WECHAT_APP_ID", None),
            ("WECHAT_SERIAL_NO", None),
            ("WECHAT_PRIVATE_KEY", None),
            ("WECHAT_API_BASE", None),
        ]);

        let (st_ord_wx, ord_wx) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/apps/payments/orders",
            None,
            &[],
            Some(json!({
                "app_id": "com.failclosed.shop",
                "app_secret": app_secret,
                "out_trade_no": "fc_wx_001",
                "title": "Unconfigured WeChat Order",
                "amount_minor": 1000,
                "currency": "CNY",
                "goods_type": "physical"
            })),
        )
        .await;
        assert_eq!(st_ord_wx, StatusCode::CREATED);
        let (st_wpay, wpay) = send_json(
            &app,
            Method::POST,
            &format!(
                "/api/v1/fabushi/apps/payments/orders/{}/pay",
                ord_wx["order_id"].as_str().unwrap()
            ),
            Some(&tok_buyer),
            &[],
            Some(json!({
                "pay_token": ord_wx["pay_token"].as_str().unwrap(),
                "rail": "wechat",
                "platform": "desktop"
            })),
        )
        .await;
        assert_eq!(st_wpay, StatusCode::SERVICE_UNAVAILABLE, "wechat unconfigured: {wpay}");
        assert_eq!(wpay["error"].as_str(), Some("wechat_not_configured"));
        assert!(wpay.get("qr_code_url").is_none());

        let (st_ord_st, ord_st) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/apps/payments/orders",
            None,
            &[],
            Some(json!({
                "app_id": "com.failclosed.shop",
                "app_secret": app_secret,
                "out_trade_no": "fc_stripe_001",
                "title": "Unconfigured Stripe Order",
                "amount_minor": 2000,
                "currency": "USD",
                "goods_type": "physical"
            })),
        )
        .await;
        assert_eq!(st_ord_st, StatusCode::CREATED);
        let (st_spay, spay) = send_json(
            &app,
            Method::POST,
            &format!(
                "/api/v1/fabushi/apps/payments/orders/{}/pay",
                ord_st["order_id"].as_str().unwrap()
            ),
            Some(&tok_buyer),
            &[],
            Some(json!({
                "pay_token": ord_st["pay_token"].as_str().unwrap(),
                "rail": "stripe",
                "platform": "desktop"
            })),
        )
        .await;
        assert_eq!(st_spay, StatusCode::SERVICE_UNAVAILABLE, "stripe unconfigured: {spay}");
        assert_eq!(spay["error"].as_str(), Some("stripe_not_configured"));
        assert!(spay.get("checkout_url").is_none());
    }

    // 2. Malformed upstream responses missing url / code_url MUST return 502 (zero synthetic fallback).
    let bad_psp_router = Router::new()
        .route(
            "/v1/checkout/sessions",
            post(|| async { (StatusCode::OK, Json(json!({ "id": "cs_missing_url" }))).into_response() }),
        )
        .route(
            "/v3/pay/transactions/native",
            post(|| async { (StatusCode::OK, Json(json!({ "ok": true }))).into_response() }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind bad psp mock");
    let addr = listener.local_addr().unwrap();
    let bad_psp_task = tokio::spawn(async move {
        let _ = axum::serve(listener, bad_psp_router).await;
    });
    let bad_base = format!("http://127.0.0.1:{}", addr.port());
    let (rsa_priv, _) = generate_ephemeral_rsa2048_keypair();
    {
        let _env = ScopedEnvVars::set(&[
            ("STRIPE_SECRET_KEY", Some("sk_test_missing_url")),
            ("STRIPE_API_BASE", Some(&bad_base)),
            ("WECHAT_MCH_ID", Some("1900001234")),
            ("WECHAT_APP_ID", Some("wx_bad_resp")),
            ("WECHAT_SERIAL_NO", Some("SERIAL_BAD")),
            ("WECHAT_PRIVATE_KEY", Some(&rsa_priv)),
            ("WECHAT_API_BASE", Some(&bad_base)),
        ]);

        let (_, ord_wx2) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/apps/payments/orders",
            None,
            &[],
            Some(json!({
                "app_id": "com.failclosed.shop",
                "app_secret": app_secret,
                "out_trade_no": "fc_wx_missing_code_url",
                "title": "WeChat Missing Code URL",
                "amount_minor": 1000,
                "currency": "CNY",
                "goods_type": "physical"
            })),
        )
        .await;
        let (st_wx2, val_wx2) = send_json(
            &app,
            Method::POST,
            &format!(
                "/api/v1/fabushi/apps/payments/orders/{}/pay",
                ord_wx2["order_id"].as_str().unwrap()
            ),
            Some(&tok_buyer),
            &[],
            Some(json!({
                "pay_token": ord_wx2["pay_token"].as_str().unwrap(),
                "rail": "wechat",
                "platform": "desktop"
            })),
        )
        .await;
        assert_eq!(st_wx2, StatusCode::BAD_GATEWAY, "wechat missing code_url: {val_wx2}");
        assert_eq!(val_wx2["error"].as_str(), Some("wechat_upstream_error"));

        let (_, ord_st2) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/apps/payments/orders",
            None,
            &[],
            Some(json!({
                "app_id": "com.failclosed.shop",
                "app_secret": app_secret,
                "out_trade_no": "fc_stripe_missing_url",
                "title": "Stripe Missing URL",
                "amount_minor": 2000,
                "currency": "USD",
                "goods_type": "physical"
            })),
        )
        .await;
        let (st_st2, val_st2) = send_json(
            &app,
            Method::POST,
            &format!(
                "/api/v1/fabushi/apps/payments/orders/{}/pay",
                ord_st2["order_id"].as_str().unwrap()
            ),
            Some(&tok_buyer),
            &[],
            Some(json!({
                "pay_token": ord_st2["pay_token"].as_str().unwrap(),
                "rail": "stripe",
                "platform": "desktop"
            })),
        )
        .await;
        assert_eq!(st_st2, StatusCode::BAD_GATEWAY, "stripe missing url: {val_st2}");
        assert_eq!(val_st2["error"].as_str(), Some("stripe_upstream_error"));
    }

    bad_psp_task.abort();
}

#[tokio::test]
async fn test_flagship_official_merchant_and_credentials_seeded_idempotently() {
    let _env_guard = ENV_RWLOCK.write().await;
    let custom_secret = "fb_app_flagship_env_secret_test_2026";
    let _env = ScopedEnvVars::set(&[("FABUSHI_GLOBAL_DHARMA_APP_SECRET", Some(custom_secret))]);
    let (_dir, state, app) = boot_test_server(false);

    // 1. Official flagship merchant & credentials MUST be seeded automatically on startup.
    let merchant = state
        .db
        .miniapp_get_merchant_by_id("mch_fabushi_official")
        .expect("query official merchant")
        .expect("mch_fabushi_official must be seeded");
    assert_eq!(merchant.status, "active");
    assert_eq!(merchant.developer_org_id, "org_fabushi_official");

    let cred = state
        .db
        .miniapp_get_app_credentials("com.fabushi.global-dharma")
        .expect("query flagship credentials")
        .expect("com.fabushi.global-dharma credentials must be seeded");
    assert_eq!(cred.merchant_id.as_deref(), Some("mch_fabushi_official"));
    assert_eq!(cred.owner_user_id, 0);

    // Second invocation MUST be strictly idempotent (no change).
    let changed_again = state
        .db
        .seed_flagship_official_merchant_and_credentials(&state.miniapp_identity_secret)
        .expect("idempotent re-seed");
    assert!(!changed_again);

    // 2. Out-of-the-box order creation + code2session work immediately with configured secret.
    let (_uid, tok_user) = register_user(&app, "flagship_seed_user").await;
    let (st_code, code_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/com.fabushi.global-dharma/auth/code",
        Some(&tok_user),
        &[],
        Some(json!({})),
    )
    .await;
    assert_eq!(st_code, StatusCode::OK, "flagship auth code: {code_val}");
    let (st_c2s, c2s_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/auth/code2session",
        None,
        &[],
        Some(json!({
            "app_id": "com.fabushi.global-dharma",
            "app_secret": custom_secret,
            "code": code_val["code"].as_str().unwrap()
        })),
    )
    .await;
    assert_eq!(st_c2s, StatusCode::OK, "flagship code2session: {c2s_val}");
    assert!(c2s_val["openid"].as_str().unwrap().starts_with("fb_oid_"));
    assert!(c2s_val["unionid"].as_str().unwrap().starts_with("fb_uid_"));

    let (st_ord, ord_val) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/apps/payments/orders",
        None,
        &[],
        Some(json!({
            "app_id": "com.fabushi.global-dharma",
            "app_secret": custom_secret,
            "out_trade_no": "flagship_seed_ord_001",
            "title": "Global Dharma VIP",
            "amount_minor": 100,
            "currency": "XTR",
            "goods_type": "digital"
        })),
    )
    .await;
    assert_eq!(st_ord, StatusCode::CREATED, "flagship order: {ord_val}");
    assert_eq!(ord_val["merchant_id"].as_str(), Some("mch_fabushi_official"));
}
