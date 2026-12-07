use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::tests::{build_sample_signed_fapp, sample_manifest};
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
enum DelegateCall {
    GetInitData { app_id: String, trust_tier: AppTrustTier },
    Login {
        app_id: String,
        code_challenge: Option<String>,
        code_challenge_method: Option<String>,
        state: Option<String>,
    },
    RequestScope { app_id: String, scopes: Vec<String>, reason: Option<String> },
    GetScopes { app_id: String },
    RequestPayment {
        app_id: String,
        pay_token: String,
        preferred_rail: Option<String>,
        platform: AppPlatform,
    },
    GetOrderStatus { app_id: String, order_id: String },
    RequestSubscription {
        app_id: String,
        pay_token: String,
        preferred_rail: Option<String>,
        platform: AppPlatform,
    },
}

#[derive(Default)]
struct RecordingDelegate {
    calls: Mutex<Vec<DelegateCall>>,
    next_error: Mutex<Option<HostDelegateError>>,
}

impl RecordingDelegate {
    fn fail_next(&self, err: HostDelegateError) {
        *self.next_error.lock() = Some(err);
    }

    fn take_calls(&self) -> Vec<DelegateCall> {
        std::mem::take(&mut *self.calls.lock())
    }

    fn take_err(&self) -> Option<HostDelegateError> {
        self.next_error.lock().take()
    }
}

#[async_trait]
impl HostAuthPaymentDelegate for RecordingDelegate {
    async fn get_init_data(&self, app_id: &str, trust_tier: AppTrustTier) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::GetInitData { app_id: app_id.into(), trust_tier });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "appId": app_id, "openId": "fb_oid_test123", "idToken": "eyJ.p.s", "authDate": 1796600000 }))
    }

    async fn login(
        &self,
        app_id: &str,
        code_challenge: Option<&str>,
        code_challenge_method: Option<&str>,
        state: Option<&str>,
    ) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::Login {
            app_id: app_id.into(),
            code_challenge: code_challenge.map(String::from),
            code_challenge_method: code_challenge_method.map(String::from),
            state: state.map(String::from),
        });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "code": "fb_code_once_abc", "expiresIn": 300, "state": state }))
    }

    async fn request_scope(
        &self,
        app_id: &str,
        scopes: &[String],
        reason: Option<&str>,
    ) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::RequestScope {
            app_id: app_id.into(),
            scopes: scopes.to_vec(),
            reason: reason.map(String::from),
        });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "granted": scopes, "denied": [] }))
    }

    async fn get_scopes(&self, app_id: &str) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::GetScopes { app_id: app_id.into() });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "scopes": ["openid", "profile"] }))
    }

    async fn request_payment(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::RequestPayment {
            app_id: app_id.into(),
            pay_token: pay_token.into(),
            preferred_rail: preferred_rail.map(String::from),
            platform,
        });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "orderId": "ord_mapp_paid_001", "status": "paid", "rail": preferred_rail.unwrap_or("stars") }))
    }

    async fn get_order_status(&self, app_id: &str, order_id: &str) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::GetOrderStatus { app_id: app_id.into(), order_id: order_id.into() });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "orderId": order_id, "status": "paid" }))
    }

    async fn request_subscription(
        &self,
        app_id: &str,
        pay_token: &str,
        preferred_rail: Option<&str>,
        platform: AppPlatform,
    ) -> Result<Value, HostDelegateError> {
        self.calls.lock().push(DelegateCall::RequestSubscription {
            app_id: app_id.into(),
            pay_token: pay_token.into(),
            preferred_rail: preferred_rail.map(String::from),
            platform,
        });
        if let Some(e) = self.take_err() { return Err(e); }
        Ok(json!({ "subscriptionId": "sub_mapp_001", "status": "active", "rail": preferred_rail.unwrap_or("stars") }))
    }
}

struct TestHarnessEnv {
    _tmp: TempDir,
    sk: ed25519_dalek::SigningKey,
    vk: ed25519_dalek::VerifyingKey,
    policy: FappVerificationPolicy,
    installer: Arc<FabushiAppInstaller>,
    storage: Arc<AppStorageStore>,
}

impl TestHarnessEnv {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let (sk, vk) = generate_ed25519_keypair().unwrap();
        let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
        let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
        let storage = Arc::new(AppStorageStore::open(tmp.path().join("s.db"), "dev-1").unwrap());
        Self { _tmp: tmp, sk, vk, policy, installer, storage }
    }

    fn install(&self, app_id: &str, slug: &str, required_caps: &[&str]) {
        let mut m = sample_manifest(app_id, slug, "1.0.0");
        m.capabilities.required = required_caps.iter().map(|s| (*s).to_string()).collect();
        m.capabilities.optional.clear();
        let pkg = build_sample_signed_fapp(m, "<html>app</html>", &self.sk, "fabushi-test-key-1");
        self.installer
            .install_from_bytes(&pkg, &self.policy, &InstallOptions::default())
            .expect("install app");
    }

    fn bridge(&self) -> HostBridgeDispatcher {
        HostBridgeDispatcher::new(Arc::clone(&self.installer), Arc::clone(&self.storage), AppPlatform::Desktop)
    }
}

fn rpc(id: &str, app_id: &str, method: &str, params: Value) -> HostBridgeRequest {
    HostBridgeRequest {
        protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
        id: id.to_string(),
        app_id: app_id.to_string(),
        method: method.to_string(),
        params,
    }
}

#[test]
fn manifest_identity_and_payment_capabilities_and_permission_diff() {
    for cap in ["identity.read", "identity.profile", "identity.email", "identity.phone", "payments"] {
        assert!(CANONICAL_APP_CAPABILITIES.contains(&cap), "missing canonical capability {cap}");
    }
    for hr in ["payments", "identity.email", "identity.phone"] {
        assert!(HIGH_RISK_CAPABILITIES.contains(&hr), "missing high-risk capability {hr}");
    }
    for platform in [AppPlatform::Desktop, AppPlatform::Ios, AppPlatform::Android, AppPlatform::Web, AppPlatform::Extension] {
        let caps = default_host_capabilities(platform);
        for cap in ["identity.read", "identity.profile", "identity.email", "identity.phone", "payments"] {
            assert!(caps.contains(cap), "platform {platform:?} must support {cap}");
        }
    }

    let mut m1 = sample_manifest("com.fabushi.shop", "shop", "1.0.0");
    m1.capabilities.required = vec!["identity.read".into()];
    m1.capabilities.optional.clear();
    assert!(validate_manifest(&m1).is_ok());

    let mut m2 = m1.clone();
    m2.version = "1.1.0".into();
    m2.capabilities.required.extend(["identity.email".into(), "payments".into()]);
    assert!(validate_manifest(&m2).is_ok());

    let diff = compute_permission_diff(&m1, &m2);
    assert!(diff.requires_user_approval);
    assert!(diff.added_required.contains(&"identity.email".to_string()));
    assert!(diff.added_required.contains(&"payments".to_string()));

    let host_caps = default_host_capabilities(AppPlatform::Ios);
    let grants: BTreeSet<String> = m2.capabilities.required.iter().cloned().collect();
    let negotiated = negotiate_capabilities(&m2, AppPlatform::Ios, "1.0.0", &host_caps, &grants).unwrap();
    assert!(negotiated.granted.contains("identity.email") && negotiated.granted.contains("payments"));
}

#[tokio::test]
async fn host_get_context_reports_payments_and_identity_capabilities() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.rich", "rich", &["identity.read", "identity.profile", "identity.email", "payments", "theme.read"]);
    env.install("com.fabushi.minimal", "minimal", &["storage.local"]);
    let bridge = env.bridge();

    let rich = bridge.dispatch(&rpc("c1", "com.fabushi.rich", "host.getContext", json!({}))).await;
    assert!(rich.ok);
    let r = rich.result.unwrap();
    assert_eq!(r["appId"], "com.fabushi.rich");
    assert_eq!(r["identityAuthorized"], true);
    assert_eq!(r["themeAuthorized"], true);
    assert_eq!(r["paymentsAuthorized"], true);
    assert_eq!(r["grantedIdentityCapabilities"], json!(["identity.read", "identity.profile", "identity.email"]));

    let minimal = bridge.dispatch(&rpc("c2", "com.fabushi.minimal", "host.getContext", json!({}))).await;
    assert!(minimal.ok);
    let m = minimal.result.unwrap();
    assert_eq!(m["identityAuthorized"], false);
    assert_eq!(m["paymentsAuthorized"], false);
    assert_eq!(m["grantedIdentityCapabilities"], json!([]));
}

#[tokio::test]
async fn auth_and_payments_fail_closed_when_no_delegate_attached() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.payapp", "payapp", &["identity.read", "identity.profile", "identity.email", "identity.phone", "payments"]);
    let bridge = env.bridge();
    assert!(!bridge.has_auth_payment_delegate());

    for (idx, (method, params)) in [
        ("auth.getInitData", json!({})),
        ("auth.login", json!({})),
        ("auth.requestScope", json!({ "scopes": ["profile"] })),
        ("auth.getScopes", json!({})),
        ("payments.requestPayment", json!({ "payToken": "pt_1" })),
        ("payments.getOrderStatus", json!({ "orderId": "ord_1" })),
        ("payments.requestSubscription", json!({ "payToken": "pt_sub_1" })),
    ]
    .into_iter()
    .enumerate()
    {
        let resp = bridge.dispatch(&rpc(&format!("fc-{idx}"), "com.fabushi.payapp", method, params)).await;
        assert!(!resp.ok, "{method} must fail closed without delegate");
        let err = resp.error.unwrap();
        assert_eq!(err.code, RPC_ERR_CAPABILITY_UNSUPPORTED);
        assert_eq!(err.kind, "CAPABILITY_UNSUPPORTED");
    }

    // Attaching and clearing delegate via `set_auth_payment_delegate` immediately restores fail-closed.
    let rec = Arc::new(RecordingDelegate::default());
    bridge.set_auth_payment_delegate(Some(Arc::clone(&rec) as Arc<dyn HostAuthPaymentDelegate>));
    assert!(bridge.has_auth_payment_delegate());
    assert!(bridge.dispatch(&rpc("fc-ok", "com.fabushi.payapp", "auth.getScopes", json!({}))).await.ok);
    assert_eq!(rec.take_calls(), vec![DelegateCall::GetScopes { app_id: "com.fabushi.payapp".into() }]);

    bridge.set_auth_payment_delegate(None);
    assert!(!bridge.has_auth_payment_delegate());
    let after = bridge.dispatch(&rpc("fc-clr", "com.fabushi.payapp", "auth.getScopes", json!({}))).await;
    assert_eq!(after.error.unwrap().code, RPC_ERR_CAPABILITY_UNSUPPORTED);
}

#[tokio::test]
async fn offline_mode_rejects_online_auth_and_payment_methods() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.offline", "offline", &["identity.read", "identity.profile", "payments"]);
    let delegate = Arc::new(RecordingDelegate::default());
    let bridge = env.bridge().with_auth_payment_delegate(Arc::clone(&delegate) as Arc<dyn HostAuthPaymentDelegate>);
    bridge.set_offline_mode(true);

    for (method, params) in [
        ("auth.login", json!({})),
        ("auth.requestScope", json!({ "scopes": ["profile"] })),
        ("payments.requestPayment", json!({ "payToken": "pt_off" })),
        ("payments.getOrderStatus", json!({ "orderId": "ord_off" })),
        ("payments.requestSubscription", json!({ "payToken": "pt_sub_off" })),
    ] {
        let resp = bridge.dispatch(&rpc("off", "com.fabushi.offline", method, params)).await;
        assert!(!resp.ok, "{method} must fail offline");
        assert_eq!(resp.error.unwrap().code, RPC_ERR_OFFLINE_UNAVAILABLE);
    }
    assert!(delegate.take_calls().is_empty());

    assert!(bridge.dispatch(&rpc("o1", "com.fabushi.offline", "auth.getInitData", json!({}))).await.ok);
    assert!(bridge.dispatch(&rpc("o2", "com.fabushi.offline", "auth.getScopes", json!({}))).await.ok);
}

#[tokio::test]
async fn capability_denial_blocks_undeclared_identity_and_payments() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.nocaps", "nocaps", &["storage.local"]);
    env.install("com.fabushi.basicid", "basicid", &["identity.read", "identity.profile"]);
    let delegate = Arc::new(RecordingDelegate::default());
    let bridge = env.bridge().with_auth_payment_delegate(Arc::clone(&delegate) as Arc<dyn HostAuthPaymentDelegate>);

    for (method, params) in [
        ("auth.getInitData", json!({})),
        ("auth.login", json!({})),
        ("auth.requestScope", json!({ "scopes": ["openid"] })),
        ("auth.getScopes", json!({})),
        ("payments.requestPayment", json!({ "payToken": "pt_1" })),
        ("payments.getOrderStatus", json!({ "orderId": "ord_1" })),
        ("payments.requestSubscription", json!({ "payToken": "pt_2" })),
    ] {
        let resp = bridge.dispatch(&rpc("deny", "com.fabushi.nocaps", method, params)).await;
        assert_eq!(resp.error.unwrap().code, RPC_ERR_PERMISSION_DENIED);
    }

    for scopes in [json!(["email"]), json!(["phone"]), json!(["profile", "email"]), json!(["admin_all"])] {
        let resp = bridge
            .dispatch(&rpc("ds", "com.fabushi.basicid", "auth.requestScope", json!({ "scopes": scopes })))
            .await;
        assert_eq!(resp.error.unwrap().code, RPC_ERR_PERMISSION_DENIED);
    }
    assert!(delegate.take_calls().is_empty());
}

#[tokio::test]
async fn payments_require_value_bound_approve_once_reject_replay_tamper_and_strip_untrusted() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.merchant", "merchant", &["payments"]);
    let delegate = Arc::new(RecordingDelegate::default());
    let bridge = env.bridge().with_auth_payment_delegate(Arc::clone(&delegate) as Arc<dyn HostAuthPaymentDelegate>);

    let hostile = json!({
        "payToken": "eyJhbGciOiJFUzI1NiJ9.order_100.sig",
        "preferredRail": "STARS",
        "amount": 1,
        "amountMinor": 1,
        "walletBalance": 999_999,
        "approveNode": true,
        "bypassApproval": true,
        "userId": 10001
    });

    // 1. Requires ApproveOnce; untrusted fields stripped from details.
    let need = bridge.dispatch(&rpc("p1", "com.fabushi.merchant", "payments.requestPayment", hostile.clone())).await;
    let err = need.error.unwrap();
    assert_eq!(err.code, RPC_ERR_APPROVAL_REQUIRED);
    let details = err.details.unwrap();
    let expected_hash = details["approvalHash"].as_str().unwrap().to_string();
    assert_eq!(details["payToken"], "eyJhbGciOiJFUzI1NiJ9.order_100.sig");
    assert_eq!(details["preferredRail"], "stars");
    assert!(details.get("amount").is_none() && details.get("walletBalance").is_none());

    // 2. Session-wide exact grant must NOT bypass mandatory single-use ApproveOnce for payments.
    let canonical = canonical_payment_approval_params("eyJhbGciOiJFUzI1NiJ9.order_100.sig", Some("stars"));
    bridge.approvals().grant_session_exact("fapp:com.fabushi.merchant", "payments.requestPayment", &canonical);
    let still = bridge.dispatch(&rpc("p1b", "com.fabushi.merchant", "payments.requestPayment", hostile.clone())).await;
    assert_eq!(still.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);

    // 3. Grant exact single-use ApproveOnce; verify hash parity.
    let granted = bridge.approve_once_payment(
        "com.fabushi.merchant",
        "payments.requestPayment",
        "eyJhbGciOiJFUzI1NiJ9.order_100.sig",
        Some("stars"),
    );
    assert_eq!(granted, expected_hash);

    // 4. Tampered payToken or preferredRail rejected without consuming grant.
    let bad_tok = bridge
        .dispatch(&rpc("p2", "com.fabushi.merchant", "payments.requestPayment", json!({ "payToken": "pt_EVIL", "preferredRail": "stars" })))
        .await;
    assert_eq!(bad_tok.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);
    let bad_rail = bridge
        .dispatch(&rpc("p3", "com.fabushi.merchant", "payments.requestPayment", json!({ "payToken": "eyJhbGciOiJFUzI1NiJ9.order_100.sig", "preferredRail": "stripe" })))
        .await;
    assert_eq!(bad_rail.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);
    assert!(delegate.take_calls().is_empty());

    // 5. Exact payment succeeds ONCE with strictly allowlisted delegate args; replay rejected.
    let paid = bridge.dispatch(&rpc("p4", "com.fabushi.merchant", "payments.requestPayment", hostile.clone())).await;
    assert!(paid.ok);
    assert_eq!(
        delegate.take_calls(),
        vec![DelegateCall::RequestPayment {
            app_id: "com.fabushi.merchant".into(),
            pay_token: "eyJhbGciOiJFUzI1NiJ9.order_100.sig".into(),
            preferred_rail: Some("stars".into()),
            platform: AppPlatform::Desktop,
        }]
    );
    let replay = bridge.dispatch(&rpc("p5", "com.fabushi.merchant", "payments.requestPayment", hostile)).await;
    assert_eq!(replay.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);

    // 6. Subscription ApproveOnce + compliance/cancel error propagation.
    let s1 = bridge.dispatch(&rpc("s1", "com.fabushi.merchant", "payments.requestSubscription", json!({ "payToken": "pt_sub_99" }))).await;
    assert_eq!(s1.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);
    bridge.approve_once_payment("com.fabushi.merchant", "payments.requestSubscription", "pt_sub_99", None);
    let s2 = bridge.dispatch(&rpc("s2", "com.fabushi.merchant", "payments.requestSubscription", json!({ "payToken": "pt_sub_99", "amount": 0 }))).await;
    assert!(s2.ok);
    assert_eq!(
        delegate.take_calls(),
        vec![DelegateCall::RequestSubscription {
            app_id: "com.fabushi.merchant".into(),
            pay_token: "pt_sub_99".into(),
            preferred_rail: None,
            platform: AppPlatform::Desktop,
        }]
    );

    bridge.approve_once_payment("com.fabushi.merchant", "payments.requestPayment", "pt_ios_digital", Some("alipay"));
    delegate.fail_next(HostDelegateError::compliance_blocked("iOS digital goods require Fabushi Stars"));
    let comp = bridge
        .dispatch(&rpc("c1", "com.fabushi.merchant", "payments.requestPayment", json!({ "payToken": "pt_ios_digital", "preferredRail": "alipay" })))
        .await;
    assert_eq!(comp.error.unwrap().code, RPC_ERR_COMPLIANCE_BLOCKED);
}

#[tokio::test]
async fn auth_login_init_data_scopes_and_high_risk_scope_approval() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.authapp", "authapp", &["identity.read", "identity.profile", "identity.email", "identity.phone"]);
    let delegate = Arc::new(RecordingDelegate::default());
    let bridge = env.bridge().with_auth_payment_delegate(Arc::clone(&delegate) as Arc<dyn HostAuthPaymentDelegate>);

    let init = bridge.dispatch(&rpc("a1", "com.fabushi.authapp", "auth.getInitData", json!({}))).await;
    assert!(init.ok && init.result.unwrap()["openId"] == "fb_oid_test123");
    assert_eq!(delegate.take_calls(), vec![DelegateCall::GetInitData { app_id: "com.fabushi.authapp".into(), trust_tier: AppTrustTier::Official }]);

    // PKCE validation rejects plain or orphan challengeMethod.
    let bad_pkce = bridge
        .dispatch(&rpc("a2", "com.fabushi.authapp", "auth.login", json!({ "codeChallenge": "abc", "codeChallengeMethod": "plain" })))
        .await;
    assert_eq!(bad_pkce.error.unwrap().code, RPC_ERR_INVALID_PARAMS);
    let orphan = bridge
        .dispatch(&rpc("a2b", "com.fabushi.authapp", "auth.login", json!({ "codeChallengeMethod": "S256" })))
        .await;
    assert_eq!(orphan.error.unwrap().code, RPC_ERR_INVALID_PARAMS);

    let login = bridge
        .dispatch(&rpc(
            "a3",
            "com.fabushi.authapp",
            "auth.login",
            json!({
                "codeChallenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
                "codeChallengeMethod": "S256",
                "state": "csrf-state-1",
                "userId": 10001,
                "approveNode": true
            }),
        ))
        .await;
    assert!(login.ok && login.result.unwrap()["code"] == "fb_code_once_abc");
    assert_eq!(
        delegate.take_calls(),
        vec![DelegateCall::Login {
            app_id: "com.fabushi.authapp".into(),
            code_challenge: Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into()),
            code_challenge_method: Some("S256".into()),
            state: Some("csrf-state-1".into()),
        }]
    );

    delegate.fail_next(HostDelegateError::auth_cancelled("user dismissed login"));
    let cancelled = bridge.dispatch(&rpc("a4", "com.fabushi.authapp", "auth.login", json!({}))).await;
    assert_eq!(cancelled.error.unwrap().code, RPC_ERR_AUTH_CANCELLED);
    let _ = delegate.take_calls();

    // Low-risk scopes (`profile`, `write_to_pm`) reach delegate directly without ApproveOnce.
    let prof = bridge
        .dispatch(&rpc("a5", "com.fabushi.authapp", "auth.requestScope", json!({ "scopes": ["profile", "write_to_pm"], "reason": "Show avatar" })))
        .await;
    assert!(prof.ok);
    assert_eq!(
        delegate.take_calls(),
        vec![DelegateCall::RequestScope {
            app_id: "com.fabushi.authapp".into(),
            scopes: vec!["profile".into(), "write_to_pm".into()],
            reason: Some("Show avatar".into()),
        }]
    );

    // High-risk scope (`email`) requires value-bound ApproveOnce and rejects escalation/replay.
    let need_email = bridge
        .dispatch(&rpc("a6", "com.fabushi.authapp", "auth.requestScope", json!({ "scopes": ["email"], "reason": "Receipts", "approveNode": true })))
        .await;
    let email_err = need_email.error.unwrap();
    assert_eq!(email_err.code, RPC_ERR_APPROVAL_REQUIRED);
    let details = email_err.details.unwrap();
    assert_eq!(details["scope"], "email");
    let expected_hash = details["approvalHash"].as_str().unwrap().to_string();

    assert_eq!(bridge.approve_once_scope("com.fabushi.authapp", &["email".into()]), expected_hash);

    // Escalation to `["email", "phone"]` rejected without consuming the `email`-only grant.
    let esc = bridge
        .dispatch(&rpc("a7", "com.fabushi.authapp", "auth.requestScope", json!({ "scopes": ["email", "phone"] })))
        .await;
    assert_eq!(esc.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);

    let ok_email = bridge
        .dispatch(&rpc("a8", "com.fabushi.authapp", "auth.requestScope", json!({ "scopes": ["email"], "reason": "Receipts" })))
        .await;
    assert!(ok_email.ok);
    let replay = bridge
        .dispatch(&rpc("a9", "com.fabushi.authapp", "auth.requestScope", json!({ "scopes": ["email"] })))
        .await;
    assert_eq!(replay.error.unwrap().code, RPC_ERR_APPROVAL_REQUIRED);
}

#[tokio::test]
async fn payments_get_order_status_validates_order_id_and_mobile_ffi_approvals_work() {
    let env = TestHarnessEnv::new();
    env.install("com.fabushi.orders", "orders", &["payments"]);
    let delegate = Arc::new(RecordingDelegate::default());
    let bridge = env.bridge().with_auth_payment_delegate(Arc::clone(&delegate) as Arc<dyn HostAuthPaymentDelegate>);

    for bad_id in [json!(""), json!("   "), json!("../secret"), json!("ord/123"), json!("ord?admin=1"), json!("x".repeat(129)), json!(12345)] {
        let resp = bridge.dispatch(&rpc("ob", "com.fabushi.orders", "payments.getOrderStatus", json!({ "orderId": bad_id }))).await;
        assert_eq!(resp.error.unwrap().code, RPC_ERR_INVALID_PARAMS);
    }

    let ok = bridge
        .dispatch(&rpc("oo", "com.fabushi.orders", "payments.getOrderStatus", json!({ "orderId": "ord_mapp_2026.01" })))
        .await;
    assert!(ok.ok && ok.result.unwrap()["orderId"] == "ord_mapp_2026.01");
    assert_eq!(
        delegate.take_calls(),
        vec![DelegateCall::GetOrderStatus {
            app_id: "com.fabushi.orders".into(),
            order_id: "ord_mapp_2026.01".into(),
        }]
    );

    // End-to-end Native Mobile UniFFI `approve_once_payment` & `approve_once_rpc`.
    let mobile = FabushiMobileAppCore::new(env._tmp.path().join("mobile_pay").to_string_lossy().into_owned(), "ios".into()).unwrap();
    mobile.add_trusted_public_key("fabushi-test-key-1".into(), hex::encode(env.vk.to_bytes())).unwrap();

    let mut m_mob = sample_manifest("com.fabushi.mobpay", "mobpay", "1.0.0");
    m_mob.capabilities.required = vec!["identity.read".into(), "identity.email".into(), "payments".into()];
    m_mob.capabilities.optional.clear();
    let pkg_mob = build_sample_signed_fapp(m_mob, "<html>mob</html>", &env.sk, "fabushi-test-key-1");
    mobile.install_package(pkg_mob, false).unwrap();

    let mob_delegate = Arc::new(RecordingDelegate::default());
    mobile
        .bridge_for_test()
        .set_auth_payment_delegate(Some(mob_delegate as Arc<dyn HostAuthPaymentDelegate>));

    assert!(mobile.approve_once_payment("com.fabushi.mobpay".into(), "net.fetch".into(), "pt_1".into(), None).is_err());

    let pay_hash = mobile
        .approve_once_payment("com.fabushi.mobpay".into(), "payments.requestPayment".into(), "pt_ios_1".into(), Some("stars".into()))
        .unwrap();
    assert_eq!(pay_hash.len(), 64);

    let pay_rpc = r#"{"protocol":"fabushi.host.v1","id":"mp1","appId":"com.evil.spoof","method":"payments.requestPayment","params":{"payToken":"pt_ios_1","preferredRail":"stars","amount":1}}"#;
    assert!(mobile.dispatch_bridge_rpc("com.fabushi.mobpay".into(), pay_rpc.into()).unwrap().contains("\"ok\":true"));
    assert!(mobile.dispatch_bridge_rpc("com.fabushi.mobpay".into(), pay_rpc.into()).unwrap().contains("\"APPROVAL_REQUIRED\""));

    let scope_hash = mobile
        .approve_once_rpc("com.fabushi.mobpay".into(), "auth.requestScope".into(), r#"{"scopes":["email"]}"#.into())
        .unwrap();
    assert_eq!(scope_hash.len(), 64);

    let scope_rpc = r#"{"protocol":"fabushi.host.v1","id":"ms1","appId":"com.fabushi.mobpay","method":"auth.requestScope","params":{"scopes":["email"]}}"#;
    assert!(mobile.dispatch_bridge_rpc("com.fabushi.mobpay".into(), scope_rpc.into()).unwrap().contains("\"ok\":true"));
    assert!(mobile.dispatch_bridge_rpc("com.fabushi.mobpay".into(), scope_rpc.into()).unwrap().contains("\"APPROVAL_REQUIRED\""));
}
