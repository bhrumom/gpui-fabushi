use base64::Engine as _;
use fabushi_subscription::SubscriptionError;
use fabushi_subscription::actor_jwt::{ActorJwtSigner, verify_actor_jwt};
use fabushi_subscription::allowance::{
    WEEKLY_WINDOW_CAP_PPM, compute_allowance_ppm, evaluate_go_windows, monthly_window_bounds,
};
use fabushi_subscription::api_keys::generate_scoped_api_key;
use fabushi_subscription::budgets::{
    BudgetActorContext, evaluate_budgets, month_window_bounds_utc, policy_matches_actor,
    policy_matches_model,
};
use fabushi_subscription::payments::iap::{IapVerificationKey, verify_apple_storekit2_jws};
use gpui_telegram_proto::{
    ApiKeyAccountKind, ApiKeyPermissionLevel, BudgetAudienceType, BudgetCoverage, BudgetPer,
    BudgetPolicy, BudgetScope, ScopedApiKey,
};
use p256::pkcs8::EncodePublicKey as _;

#[test]
fn allowance_weekly_only_limit_and_calendar_month_fallback() {
    let now = 1_796_000_000_000;
    // Rolling is well under 20%, monthly under 100%, weekly hits 50%
    let eval = evaluate_go_windows(
        10_000,
        now + 60_000,
        WEEKLY_WINDOW_CAP_PPM - 1_000,
        now + 120_000,
        WEEKLY_WINDOW_CAP_PPM - 1_000,
        now + 1_000_000,
        5_000,
        now,
    );
    assert!(!eval.allowed);
    assert_eq!(eval.limit_name.as_deref(), Some("weekly"));
    assert_eq!(eval.retry_after_secs, Some(120));
    assert_eq!(eval.windows.rolling.status, "ok");
    assert_eq!(eval.windows.weekly.status, "rate-limited");
    assert_eq!(eval.windows.monthly.status, "ok");

    // Invalid/zero subscription period falls back to calendar UTC month bounds
    assert_eq!(monthly_window_bounds(0, 0, now), month_window_bounds_utc(now));
    // Zero/negative cap returns full PPM_SCALE defensively
    assert_eq!(compute_allowance_ppm(100, 0), 1_000_000);
}

#[test]
fn budget_edge_cases_disabled_wrong_workspace_empty_coverage_and_allowed() {
    let actor = BudgetActorContext {
        workspace_id: "ws_alpha".to_string(),
        user_id: 11,
        is_service_account: false,
        member_tags: vec!["core".to_string()],
        model_id: "gpt-5".to_string(),
        vendor: "openai".to_string(),
        input_price_per_million_micros: 1_250_000,
    };

    let mut disabled = BudgetPolicy {
        policy_id: "pol_disabled".to_string(),
        workspace_id: "ws_alpha".to_string(),
        audience_type: BudgetAudienceType::Workspace,
        audience_targets: vec![],
        scope: BudgetScope::Combined,
        per: BudgetPer::Set,
        coverage: BudgetCoverage::All,
        models: vec![],
        vendors: vec![],
        input_price_floor_micros: None,
        monthly_limit_micros: 1,
        enabled: false,
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    assert!(!policy_matches_actor(&disabled, &actor));

    disabled.enabled = true;
    disabled.workspace_id = "ws_other".to_string();
    assert!(!policy_matches_actor(&disabled, &actor));

    let mut empty_models_cov = disabled.clone();
    empty_models_cov.workspace_id = "ws_alpha".to_string();
    empty_models_cov.coverage = BudgetCoverage::Models;
    assert!(!policy_matches_model(&empty_models_cov, "gpt-5", "openai", 1_250_000));

    let mut explicit_model = empty_models_cov.clone();
    explicit_model.models = vec!["GPT-5".to_string()];
    explicit_model.monthly_limit_micros = 50_000_000;
    assert!(policy_matches_model(&explicit_model, "gpt-5", "openai", 1_250_000));

    let eval = evaluate_budgets(&[explicit_model], &actor, 1_796_000_000_000, 1_000_000, |_, _| {
        10_000_000
    });
    assert!(eval.allowed);
    assert!(eval.violation.is_none());
    assert_eq!(eval.summaries.len(), 1);
    assert!((eval.summaries[0].percent - 20.0).abs() < 1e-6);
}

#[test]
fn actor_jwt_rejects_alg_typ_spoofing_and_invalid_pkcs8_fails_closed() {
    assert!(ActorJwtSigner::from_pkcs8_or_generate(None).is_ok());
    assert!(ActorJwtSigner::from_pkcs8_or_generate(Some("   ")).is_ok());
    assert!(ActorJwtSigner::from_pkcs8_or_generate(Some("not-a-valid-key")).is_err());

    let signer = ActorJwtSigner::generate().unwrap();
    let jwks = signer.jwks();

    // Forged `alg: "none"` token must be rejected
    let hdr_none = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
        r#"{{"alg":"none","typ":"opencode-actor+jwt","kid":"{}"}}"#,
        signer.kid()
    ));
    let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        r#"{"sub":"u1","workspace_id":"ws1","role":"owner","iat":1000,"exp":1120}"#,
    );
    let sig_dummy = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0u8; 64]);
    assert!(matches!(
        verify_actor_jwt(&format!("{hdr_none}.{pay}.{sig_dummy}"), &jwks, 1050),
        Err(SubscriptionError::InvalidJwt(_))
    ));

    // Wrong `typ` ("JWT" instead of "opencode-actor+jwt") must be rejected
    let hdr_wrong_typ = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
        r#"{{"alg":"ES256","typ":"JWT","kid":"{}"}}"#,
        signer.kid()
    ));
    assert!(matches!(
        verify_actor_jwt(&format!("{hdr_wrong_typ}.{pay}.{sig_dummy}"), &jwks, 1050),
        Err(SubscriptionError::InvalidJwt(_))
    ));
}

#[test]
fn iap_rejects_alg_mismatch_and_scoped_api_key_omits_secret_once_when_none() {
    let sk = p256::ecdsa::SigningKey::from_slice(&[9u8; 32]).unwrap();
    let spki_der = sk.verifying_key().to_public_key_der().unwrap();
    let spki_b64 = base64::engine::general_purpose::STANDARD.encode(spki_der.as_bytes());

    let hdr_rs = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        r#"{"transactionId":"t1","originalTransactionId":"o1","productId":"p1","bundleId":"b1"}"#,
    );
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([1u8; 64]);
    assert!(matches!(
        verify_apple_storekit2_jws(
            &format!("{hdr_rs}.{pay}.{sig}"),
            &IapVerificationKey::Es256SpkiPemOrB64(spki_b64)
        ),
        Err(SubscriptionError::SignatureVerificationFailed(_))
    ));

    let k1 = generate_scoped_api_key().unwrap();
    let k2 = generate_scoped_api_key().unwrap();
    assert_ne!(k1.full_key, k2.full_key);
    assert_ne!(k1.key_hash, k2.key_hash);

    let dto = ScopedApiKey {
        key_id: "k1".into(),
        workspace_id: "ws_1".into(),
        owner_user_id: 1,
        account_kind: ApiKeyAccountKind::Personal,
        name: "My Key".into(),
        key_prefix: k1.key_prefix,
        permission_level: ApiKeyPermissionLevel::All,
        scopes: vec![],
        expires_at_ms: None,
        revoked_at_ms: None,
        last_used_at_ms: None,
        created_at_ms: 100,
        secret_once: None,
    };
    let serialized = serde_json::to_string(&dto).unwrap();
    assert!(!serialized.contains("secret_once"));
}
