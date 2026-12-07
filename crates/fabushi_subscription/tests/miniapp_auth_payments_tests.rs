mod common;

use common::b64_url_encode;
use fabushi_subscription::SubscriptionError;
use fabushi_subscription::actor_jwt::{ActorJwtInput, ActorJwtSigner};
use fabushi_subscription::miniapp_auth::{
    CanonicalMiniAppScope, DEFAULT_INIT_DATA_MAX_AGE_SECS, DEFAULT_INIT_DATA_MAX_SKEW_SECS,
    MINIAPP_ID_TOKEN_TYP, MINIAPP_OPENID_PREFIX, MINIAPP_UNIONID_PREFIX, MiniAppIdTokenClaims,
    compute_pkce_s256_challenge, derive_miniapp_openid, derive_miniapp_unionid,
    generate_miniapp_secret, hash_one_time_secret, is_valid_miniapp_scope,
    parse_and_validate_scopes, sign_miniapp_id_token, verify_init_data_auth_date,
    verify_miniapp_id_token, verify_pkce_s256, verify_secret_hash_ct,
};
use fabushi_subscription::miniapp_payments::{
    DEFAULT_MERCHANT_WEBHOOK_TOLERANCE_SECS, MAX_FEE_BPS, MINIAPP_PAY_TOKEN_TYP, MiniAppGoodsType,
    MiniAppOrderStatus, MiniAppPayTokenClaims, MiniAppPaymentRail, MiniAppPlatform, PaymentSplit,
    compute_payment_split, is_rail_allowed, normalize_payment_currency, require_rail_allowed,
    resolve_allowed_payment_rails, sign_merchant_webhook, sign_miniapp_pay_token,
    verify_merchant_webhook, verify_miniapp_pay_token,
};
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    AppCredentialsCreateRequest, AppCredentialsResponse, CancelMiniAppOrderRequest,
    CreateMiniAppOrderRequest, CreateMiniAppOrderResponse, MerchantLedgerEntryDto,
    MerchantLedgerResponse, MerchantPaymentWebhookEvent, MerchantPayoutRequest,
    MerchantPayoutResponse, MerchantProfileDto, MerchantRegisterRequest, MiniAppAuthCodeRequest,
    MiniAppAuthCodeResponse, MiniAppCode2SessionRequest, MiniAppCode2SessionResponse,
    MiniAppInitDataMintRequest, MiniAppInitDataMintResponse, MiniAppOpenIdConfigurationResponse,
    MiniAppOrderDetailResponse, MiniAppOrderLineItem, MiniAppScopeGrantRequest,
    MiniAppScopesResponse, MiniAppUserInfoResponse, PayMiniAppOrderRequest,
    PayMiniAppOrderResponse, PreCheckoutCallbackPayload, PreCheckoutCallbackResponse,
    RefundMiniAppOrderRequest, RefundMiniAppOrderResponse,
};
use gpui_telegram_proto::miniapp_package_contracts::AppPlatform;

#[test]
fn openid_per_app_isolation_and_unionid_cross_app_consistency() {
    let secret_a = b"fabushi-platform-master-secret-32b!";
    let secret_b = b"fabushi-platform-other-secret-32b!!";

    let oid_app1 = derive_miniapp_openid(secret_a, "com.vendor.alpha", 42_007);
    let oid_app1_repeat = derive_miniapp_openid(secret_a, "com.vendor.alpha", 42_007);
    let oid_app2 = derive_miniapp_openid(secret_a, "com.vendor.beta", 42_007);
    let oid_other_user = derive_miniapp_openid(secret_a, "com.vendor.alpha", 42_008);
    let oid_other_secret = derive_miniapp_openid(secret_b, "com.vendor.alpha", 42_007);

    assert!(oid_app1.starts_with(MINIAPP_OPENID_PREFIX));
    assert_eq!(oid_app1, oid_app1_repeat);
    assert_ne!(oid_app1, oid_app2);
    assert_ne!(oid_app1, oid_other_user);
    assert_ne!(oid_app1, oid_other_secret);
    assert!(!oid_app1.contains("42007"));
    assert!(!oid_app1.contains("com.vendor.alpha"));

    let uid_org1 = derive_miniapp_unionid(secret_a, "org_acme", 42_007);
    let uid_org1_repeat = derive_miniapp_unionid(secret_a, "org_acme", 42_007);
    let uid_org2 = derive_miniapp_unionid(secret_a, "org_other", 42_007);
    let uid_other_user = derive_miniapp_unionid(secret_a, "org_acme", 99_999);

    assert!(uid_org1.starts_with(MINIAPP_UNIONID_PREFIX));
    assert_eq!(uid_org1, uid_org1_repeat);
    assert_ne!(uid_org1, uid_org2);
    assert_ne!(uid_org1, uid_other_user);

    // Distinct domain tags guarantee OpenID and UnionID never collide even when scope string matches.
    let oid_same_scope = derive_miniapp_openid(secret_a, "org_acme", 42_007);
    assert_ne!(
        oid_same_scope.strip_prefix(MINIAPP_OPENID_PREFIX),
        uid_org1.strip_prefix(MINIAPP_UNIONID_PREFIX)
    );
}

#[test]
fn miniapp_id_token_es256_sign_verify_tamper_and_cross_typ_rejection() {
    let signer = ActorJwtSigner::generate().unwrap();
    let other_signer = ActorJwtSigner::generate().unwrap();
    let jwks = signer.jwks();
    let now = 1_796_000_000;

    let openid = derive_miniapp_openid(b"secret", "com.fabushi.global-dharma", 77);
    let unionid = derive_miniapp_unionid(b"secret", "org_fabushi", 77);
    let claims = MiniAppIdTokenClaims {
        iss: "https://connect.ombhrum.com".to_string(),
        aud: "com.fabushi.global-dharma".to_string(),
        sub: openid,
        unionid: Some(unionid),
        auth_date: now,
        nonce: Some("nonce_abc_123".to_string()),
        scopes: vec!["openid".to_string(), "profile".to_string()],
        iat: now,
        exp: now + 300,
    };

    let token = sign_miniapp_id_token(&signer, &claims).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let expected_hdr = format!(
        r#"{{"alg":"ES256","typ":"{MINIAPP_ID_TOKEN_TYP}","kid":"{}"}}"#,
        signer.kid()
    );
    assert_eq!(parts[0], b64_url_encode(expected_hdr));

    let verified = verify_miniapp_id_token(
        &jwks, &token, "https://connect.ombhrum.com", "com.fabushi.global-dharma", now + 60,
    )
    .unwrap();
    assert_eq!(verified, claims);

    // Tampered payload rejected
    let mut tampered = claims.clone();
    tampered.sub = derive_miniapp_openid(b"secret", "com.fabushi.global-dharma", 999);
    let tampered_tok = format!(
        "{}.{}.{}",
        parts[0],
        b64_url_encode(serde_json::to_vec(&tampered).unwrap()),
        parts[2]
    );
    assert!(matches!(
        verify_miniapp_id_token(
            &jwks, &tampered_tok, "https://connect.ombhrum.com", "com.fabushi.global-dharma", now + 60,
        ),
        Err(SubscriptionError::SignatureVerificationFailed(_))
    ));

    // Wrong issuer, audience, JWKS, expiry, and future iat all rejected
    assert!(matches!(
        verify_miniapp_id_token(&jwks, &token, "https://evil.example", "com.fabushi.global-dharma", now + 60),
        Err(SubscriptionError::InvalidJwt(_))
    ));
    assert!(matches!(
        verify_miniapp_id_token(&jwks, &token, "https://connect.ombhrum.com", "com.other.app", now + 60),
        Err(SubscriptionError::InvalidJwt(_))
    ));
    assert!(matches!(
        verify_miniapp_id_token(&other_signer.jwks(), &token, "https://connect.ombhrum.com", "com.fabushi.global-dharma", now + 60),
        Err(SubscriptionError::UnknownKeyId(_))
    ));
    assert!(matches!(
        verify_miniapp_id_token(&jwks, &token, "https://connect.ombhrum.com", "com.fabushi.global-dharma", now + 300),
        Err(SubscriptionError::JwtExpired { .. })
    ));
    assert!(matches!(
        verify_miniapp_id_token(&jwks, &token, "https://connect.ombhrum.com", "com.fabushi.global-dharma", now - 31),
        Err(SubscriptionError::JwtNotYetValid { .. })
    ));

    // Cross-type JWT confusion rejected (`opencode-actor+jwt` cannot verify as MiniApp ID token)
    let actor_jwt = signer
        .sign_actor_jwt(
            &ActorJwtInput {
                sub: "u1".into(),
                workspace_id: "ws1".into(),
                role: "owner".into(),
                email: None,
                api_key_id: None,
                provider_slug: None,
            },
            now,
        )
        .unwrap();
    assert!(matches!(
        verify_miniapp_id_token(&jwks, &actor_jwt, "https://connect.ombhrum.com", "com.fabushi.global-dharma", now + 10),
        Err(SubscriptionError::InvalidJwt(_))
    ));

    let mut bad_scope = claims;
    bad_scope.scopes.push("super_admin".to_string());
    assert!(matches!(sign_miniapp_id_token(&signer, &bad_scope), Err(SubscriptionError::InvalidInput(_))));
}

#[test]
fn init_data_auth_date_replay_and_skew_boundaries() {
    let now = 1_796_000_500;
    let age = DEFAULT_INIT_DATA_MAX_AGE_SECS;
    let skew = DEFAULT_INIT_DATA_MAX_SKEW_SECS;

    assert!(verify_init_data_auth_date(now, now, age, skew).is_ok());
    assert!(verify_init_data_auth_date(now - age, now, age, skew).is_ok());
    assert!(verify_init_data_auth_date(now + skew, now, age, skew).is_ok());

    assert!(matches!(
        verify_init_data_auth_date(now - age - 1, now, age, skew),
        Err(SubscriptionError::TimestampOutOfTolerance { .. })
    ));
    assert!(matches!(
        verify_init_data_auth_date(now + skew + 1, now, age, skew),
        Err(SubscriptionError::TimestampOutOfTolerance { .. })
    ));
    assert!(matches!(verify_init_data_auth_date(0, now, age, skew), Err(SubscriptionError::InvalidInput(_))));
    assert!(matches!(verify_init_data_auth_date(now, now, -1, skew), Err(SubscriptionError::InvalidInput(_))));
}

#[test]
fn secret_hashing_ct_pkce_s256_and_canonical_scopes() {
    let s1 = generate_miniapp_secret("fb_app_", 32).unwrap();
    let s2 = generate_miniapp_secret("fb_app_", 32).unwrap();
    assert!(s1.starts_with("fb_app_"));
    assert_ne!(s1, s2);
    assert!(generate_miniapp_secret("fb_app_", 8).is_err());
    assert!(generate_miniapp_secret("fb_app_", 65).is_err());

    let digest = hash_one_time_secret(&s1);
    assert_eq!(digest.len(), 64);
    assert!(verify_secret_hash_ct(&s1, &digest));
    assert!(verify_secret_hash_ct(&s1, &digest.to_ascii_uppercase()));
    assert!(!verify_secret_hash_ct(&s2, &digest));
    assert!(!verify_secret_hash_ct(&s1, "deadbeef"));
    assert!(!verify_secret_hash_ct(&s1, "zzzz"));

    // RFC 7636 Appendix B official PKCE S256 test vector
    let rfc_verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let rfc_challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert_eq!(compute_pkce_s256_challenge(rfc_verifier).unwrap(), rfc_challenge);
    assert!(verify_pkce_s256(rfc_verifier, rfc_challenge));
    assert!(!verify_pkce_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl", rfc_challenge));

    let short_verifier = "a".repeat(42);
    let long_verifier = "a".repeat(129);
    let bad_char_verifier = format!("{}!", "a".repeat(42));
    assert!(compute_pkce_s256_challenge(&short_verifier).is_err());
    assert!(compute_pkce_s256_challenge(&long_verifier).is_err());
    assert!(compute_pkce_s256_challenge(&bad_char_verifier).is_err());
    assert!(!verify_pkce_s256(&short_verifier, rfc_challenge));
    assert!(!verify_pkce_s256(rfc_verifier, &format!("{rfc_challenge}=")));

    assert!(is_valid_miniapp_scope("openid"));
    assert!(is_valid_miniapp_scope("write_to_pm"));
    assert!(!is_valid_miniapp_scope("admin"));
    assert!(!is_valid_miniapp_scope(""));

    let parsed = parse_and_validate_scopes(&["openid", "profile", "email", "profile", "phone", "write_to_pm"]).unwrap();
    assert_eq!(parsed, CanonicalMiniAppScope::ALL);
    assert_eq!(CanonicalMiniAppScope::Openid.required_manifest_capability(), "identity.read");
    assert_eq!(CanonicalMiniAppScope::Profile.required_manifest_capability(), "identity.profile");
    assert_eq!(CanonicalMiniAppScope::Email.required_manifest_capability(), "identity.email");
    assert_eq!(CanonicalMiniAppScope::Phone.required_manifest_capability(), "identity.phone");
    assert_eq!(CanonicalMiniAppScope::WriteToPm.required_manifest_capability(), "chat.sendMessage");
    assert!(CanonicalMiniAppScope::Email.is_sensitive());
    assert!(CanonicalMiniAppScope::Phone.is_sensitive());
    assert!(!CanonicalMiniAppScope::Profile.is_sensitive());
    assert!(parse_and_validate_scopes(&["openid", "unknown"]).is_err());
}

#[test]
fn integer_fee_split_exactness_rounding_and_overflow_safety() {
    assert_eq!(
        compute_payment_split(10_000, 0).unwrap(),
        PaymentSplit { gross_minor: 10_000, platform_fee_minor: 0, merchant_net_minor: 10_000 }
    );
    assert_eq!(
        compute_payment_split(10_000, MAX_FEE_BPS).unwrap(),
        PaymentSplit { gross_minor: 10_000, platform_fee_minor: 10_000, merchant_net_minor: 0 }
    );
    assert_eq!(
        compute_payment_split(0, 500).unwrap(),
        PaymentSplit { gross_minor: 0, platform_fee_minor: 0, merchant_net_minor: 0 }
    );

    let half_up = compute_payment_split(1, 5_000).unwrap();
    assert_eq!((half_up.platform_fee_minor, half_up.merchant_net_minor), (1, 0));
    let below_half = compute_payment_split(1, 4_999).unwrap();
    assert_eq!((below_half.platform_fee_minor, below_half.merchant_net_minor), (0, 1));

    for bps in [0, 1, 250, 500, 3_000, 9_999, 10_000] {
        let split = compute_payment_split(i64::MAX, bps).unwrap();
        assert_eq!(split.gross_minor, i64::MAX);
        assert!(split.platform_fee_minor >= 0 && split.merchant_net_minor >= 0);
        assert_eq!(split.platform_fee_minor.checked_add(split.merchant_net_minor), Some(split.gross_minor));
    }

    assert!(matches!(compute_payment_split(-1, 500), Err(SubscriptionError::InvalidInput(_))));
    assert!(matches!(compute_payment_split(i64::MIN, 500), Err(SubscriptionError::InvalidInput(_))));
    assert!(matches!(compute_payment_split(1_000, 10_001), Err(SubscriptionError::InvalidInput(_))));
}

#[test]
fn ios_android_digital_compliance_and_rail_routing() {
    assert_eq!(normalize_payment_currency(" xtr ").unwrap(), "XTR");
    assert_eq!(normalize_payment_currency("cny").unwrap(), "CNY");
    assert!(normalize_payment_currency("BTC").is_err());

    for mobile in [MiniAppPlatform::Ios, MiniAppPlatform::Android] {
        assert_eq!(
            resolve_allowed_payment_rails(mobile, MiniAppGoodsType::Digital, "XTR").unwrap(),
            vec![MiniAppPaymentRail::Stars]
        );
        assert!(is_rail_allowed(mobile, MiniAppGoodsType::Digital, "XTR", MiniAppPaymentRail::Stars));
        assert!(!is_rail_allowed(mobile, MiniAppGoodsType::Digital, "CNY", MiniAppPaymentRail::Alipay));
        assert!(!is_rail_allowed(mobile, MiniAppGoodsType::Digital, "USD", MiniAppPaymentRail::Stripe));
        assert!(resolve_allowed_payment_rails(mobile, MiniAppGoodsType::Digital, "USD").is_err());
        assert!(resolve_allowed_payment_rails(mobile, MiniAppGoodsType::Digital, "CNY").is_err());

        assert_eq!(
            resolve_allowed_payment_rails(mobile, MiniAppGoodsType::Physical, "CNY").unwrap(),
            vec![MiniAppPaymentRail::Alipay, MiniAppPaymentRail::Wechat, MiniAppPaymentRail::Stripe]
        );
        assert_eq!(
            resolve_allowed_payment_rails(mobile, MiniAppGoodsType::Service, "USD").unwrap(),
            vec![MiniAppPaymentRail::Stripe]
        );
    }

    for open_platform in [MiniAppPlatform::Desktop, MiniAppPlatform::Web] {
        assert_eq!(
            resolve_allowed_payment_rails(open_platform, MiniAppGoodsType::Digital, "XTR").unwrap(),
            vec![MiniAppPaymentRail::Stars]
        );
        assert_eq!(
            resolve_allowed_payment_rails(open_platform, MiniAppGoodsType::Digital, "CNY").unwrap(),
            vec![MiniAppPaymentRail::Alipay, MiniAppPaymentRail::Wechat, MiniAppPaymentRail::Stripe]
        );
        assert_eq!(
            resolve_allowed_payment_rails(open_platform, MiniAppGoodsType::Digital, "EUR").unwrap(),
            vec![MiniAppPaymentRail::Stripe]
        );
    }

    assert!(require_rail_allowed(MiniAppPlatform::Desktop, MiniAppGoodsType::Digital, "CNY", MiniAppPaymentRail::Alipay).is_ok());
    assert!(require_rail_allowed(MiniAppPlatform::Desktop, MiniAppGoodsType::Digital, "USD", MiniAppPaymentRail::Alipay).is_err());
    assert!(require_rail_allowed(MiniAppPlatform::Ios, MiniAppGoodsType::Digital, "CNY", MiniAppPaymentRail::Wechat).is_err());
}

#[test]
fn pay_token_es256_tamper_expiry_and_cross_typ_rejection() {
    let signer = ActorJwtSigner::generate().unwrap();
    let other_signer = ActorJwtSigner::generate().unwrap();
    let jwks = signer.jwks();
    let now = 1_796_001_000;

    let claims = MiniAppPayTokenClaims {
        order_id: "ord_mapp_001".into(),
        app_id: "com.fabushi.global-dharma".into(),
        merchant_id: "mch_001".into(),
        amount_minor: 1_990,
        currency: "CNY".into(),
        goods_type: MiniAppGoodsType::Digital,
        iat: now,
        exp: now + 900,
    };

    let token = sign_miniapp_pay_token(&signer, &claims).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let expected_hdr = format!(
        r#"{{"alg":"ES256","typ":"{MINIAPP_PAY_TOKEN_TYP}","kid":"{}"}}"#,
        signer.kid()
    );
    assert_eq!(parts[0], b64_url_encode(expected_hdr));
    assert_eq!(verify_miniapp_pay_token(&jwks, &token, now + 100).unwrap(), claims);

    // Amount tampering rejected
    let mut forged = claims.clone();
    forged.amount_minor = 1;
    let forged_token = format!(
        "{}.{}.{}",
        parts[0],
        b64_url_encode(serde_json::to_vec(&forged).unwrap()),
        parts[2]
    );
    assert!(matches!(
        verify_miniapp_pay_token(&jwks, &forged_token, now + 100),
        Err(SubscriptionError::SignatureVerificationFailed(_))
    ));

    assert!(matches!(verify_miniapp_pay_token(&other_signer.jwks(), &token, now + 100), Err(SubscriptionError::UnknownKeyId(_))));
    assert!(matches!(verify_miniapp_pay_token(&jwks, &token, now + 900), Err(SubscriptionError::JwtExpired { .. })));
    assert!(matches!(verify_miniapp_pay_token(&jwks, &token, now - 31), Err(SubscriptionError::JwtNotYetValid { .. })));

    // Cross-type token confusion rejected
    let id_token = sign_miniapp_id_token(
        &signer,
        &MiniAppIdTokenClaims {
            iss: "https://connect.ombhrum.com".into(),
            aud: "com.fabushi.global-dharma".into(),
            sub: "fb_oid_demo".into(),
            unionid: None,
            auth_date: now,
            nonce: None,
            scopes: vec!["openid".into()],
            iat: now,
            exp: now + 300,
        },
    )
    .unwrap();
    assert!(matches!(verify_miniapp_pay_token(&jwks, &id_token, now + 10), Err(SubscriptionError::InvalidJwt(_))));

    let mut zero_amount = claims.clone();
    zero_amount.amount_minor = 0;
    assert!(sign_miniapp_pay_token(&signer, &zero_amount).is_err());
    let mut lower_cur = claims;
    lower_cur.currency = "cny".into();
    assert!(sign_miniapp_pay_token(&signer, &lower_cur).is_err());
}

#[test]
fn merchant_webhook_hmac_signature_rotation_and_replay_rejection() {
    let secret = "fb_whsec_merchant_secret_987654321";
    let body = br#"{"event_id":"evt_1","event_type":"payment.succeeded","order_id":"ord_mapp_1"}"#;
    let ts = 1_796_002_000;
    let tol = DEFAULT_MERCHANT_WEBHOOK_TOLERANCE_SECS;

    let sig = sign_merchant_webhook(secret, ts, body).unwrap();
    assert!(sig.starts_with("v1="));
    assert_eq!(sig.len(), 67);

    assert!(verify_merchant_webhook(secret, ts, body, &sig, ts + tol, tol).is_ok());
    assert!(verify_merchant_webhook(secret, ts, body, &sig, ts - tol, tol).is_ok());

    let rotated = format!("v1={}, {sig}", "00".repeat(32));
    assert!(verify_merchant_webhook(secret, ts, body, &rotated, ts + 5, tol).is_ok());

    assert!(matches!(verify_merchant_webhook(secret, ts, body, &sig, ts + tol + 1, tol), Err(SubscriptionError::TimestampOutOfTolerance { .. })));
    assert!(matches!(verify_merchant_webhook(secret, ts, body, &sig, ts - tol - 1, tol), Err(SubscriptionError::TimestampOutOfTolerance { .. })));
    assert!(matches!(verify_merchant_webhook(secret, ts, b"tampered", &sig, ts, tol), Err(SubscriptionError::SignatureVerificationFailed(_))));
    assert!(matches!(verify_merchant_webhook(secret, ts + 1, body, &sig, ts, tol), Err(SubscriptionError::SignatureVerificationFailed(_))));
    assert!(matches!(verify_merchant_webhook("wrong_secret", ts, body, &sig, ts, tol), Err(SubscriptionError::SignatureVerificationFailed(_))));
    assert!(matches!(verify_merchant_webhook(secret, ts, body, "v2=abcd", ts, tol), Err(SubscriptionError::SignatureVerificationFailed(_))));
    assert!(matches!(sign_merchant_webhook("   ", ts, body), Err(SubscriptionError::InvalidKeyMaterial(_))));
}

#[test]
fn proto_auth_and_payments_contracts_serde_and_aliases() {
    assert_eq!(MiniAppPlatform::from(AppPlatform::Extension), MiniAppPlatform::Web);
    assert!(MiniAppOrderStatus::Refunded.is_terminal());
    assert!(MiniAppOrderStatus::Closed.is_terminal());
    assert!(MiniAppOrderStatus::Expired.is_terminal());
    assert!(!MiniAppOrderStatus::Paid.is_terminal());

    let creds = AppCredentialsResponse {
        app_id: "com.fabushi.demo".into(),
        developer_org_id: "org_demo".into(),
        app_secret_prefix: "fb_app_123456".into(),
        app_secret: None,
        webhook_secret: None,
        allowed_redirect_uris: vec!["https://demo.example/cb".into()],
        webhook_url: Some("https://demo.example/wh".into()),
        pre_checkout_url: None,
        created_at_ms: 10,
        updated_at_ms: 20,
    };
    let creds_json = serde_json::to_string(&creds).unwrap();
    assert!(!creds_json.contains("\"app_secret\""));
    assert!(!creds_json.contains("\"webhook_secret\""));

    let create_req: CreateMiniAppOrderRequest = serde_json::from_str(
        r#"{"appId":"com.fabushi.demo","outTradeNo":"ext_1","title":"Pro Pass","amountMinor":500,"currency":"XTR","goodsType":"digital","buyerOpenId":"fb_oid_abc","lineItems":[{"label":"Pro Pass","unitAmountMinor":500,"totalAmountMinor":500}]}"#,
    )
    .unwrap();
    assert_eq!(create_req.amount_minor, 500);
    assert_eq!(create_req.line_items[0].quantity, 1);

    let pay_req: PayMiniAppOrderRequest = serde_json::from_str(
        r#"{"payToken":"tok_1","preferredRail":"wechat_pay","platform":"desktop"}"#,
    )
    .unwrap();
    assert_eq!(pay_req.rail, MiniAppPaymentRail::Wechat);

    let c2s_req: MiniAppCode2SessionRequest = serde_json::from_str(
        r#"{"appId":"app_1","appSecret":"sec_1","code":"code_1","codeVerifier":"ver_1"}"#,
    )
    .unwrap();
    assert_eq!(c2s_req.code_verifier.as_deref(), Some("ver_1"));

    let c2s_resp = MiniAppCode2SessionResponse {
        openid: "fb_oid_1".into(),
        unionid: Some("fb_uid_1".into()),
        id_token: "jwt".into(),
        access_token: "at".into(),
        token_type: "Bearer".into(),
        expires_in: 3600,
        scope: "openid profile".into(),
    };
    let c2s_rt: MiniAppCode2SessionResponse =
        serde_json::from_str(&serde_json::to_string(&c2s_resp).unwrap()).unwrap();
    assert_eq!(c2s_rt, c2s_resp);

    let _cred_req: AppCredentialsCreateRequest =
        serde_json::from_str(r#"{"developerOrgId":"org_1","rotateSecret":true}"#).unwrap();
    let _mch_req: MerchantRegisterRequest = serde_json::from_str(r#"{"merchantName":"Acme"}"#).unwrap();
    let _mch_prof = MerchantProfileDto::default();
    let _mch_entry = MerchantLedgerEntryDto::default();
    let _mch_ledger = MerchantLedgerResponse::default();
    let _payout_req: MerchantPayoutRequest =
        serde_json::from_str(r#"{"amountMinor":100,"currency":"XTR"}"#).unwrap();
    let _payout_resp = MerchantPayoutResponse::default();
    let _oidc_cfg = MiniAppOpenIdConfigurationResponse::default();
    let _init_req = MiniAppInitDataMintRequest::default();
    let _init_resp: MiniAppInitDataMintResponse = serde_json::from_str(
        r#"{"initData":"k=v","idToken":"jwt","openId":"fb_oid_1","appId":"app_1","authDate":100,"expiresAt":400}"#,
    )
    .unwrap();
    let _code_req = MiniAppAuthCodeRequest::default();
    let _code_resp = MiniAppAuthCodeResponse::default();
    let _userinfo = MiniAppUserInfoResponse::default();
    let _scope_req = MiniAppScopeGrantRequest::default();
    let _scope_resp = MiniAppScopesResponse::default();
    let _line = MiniAppOrderLineItem { sku: Some("sku1".into()), label: "Item".into(), quantity: 2, unit_amount_minor: 50, total_amount_minor: 100 };
    let _create_resp = CreateMiniAppOrderResponse {
        order_id: "ord_mapp_1".into(), app_id: "app_1".into(), merchant_id: "mch_1".into(),
        out_trade_no: "ext_1".into(), status: MiniAppOrderStatus::Created, amount_minor: 100,
        currency: "XTR".into(), goods_type: MiniAppGoodsType::Digital, pay_token: "tok".into(),
        expires_at_ms: 200, created_at_ms: 100,
    };
    let _detail = MiniAppOrderDetailResponse {
        order_id: "ord_mapp_1".into(), app_id: "app_1".into(), app_name: "Demo".into(),
        merchant_id: "mch_1".into(), merchant_name: "Acme".into(), out_trade_no: "ext_1".into(),
        title: "Pass".into(), description: None, status: MiniAppOrderStatus::PendingPay,
        amount_minor: 100, currency: "XTR".into(), goods_type: MiniAppGoodsType::Digital,
        line_items: vec![_line], allowed_rails: vec![MiniAppPaymentRail::Stars], selected_rail: None,
        buyer_stars_balance: Some(500), refunded_minor: 0, receipt_id: None, is_subscription: false,
        expires_at_ms: 200, paid_at_ms: None, created_at_ms: 100,
    };
    let _pay_resp = PayMiniAppOrderResponse {
        order_id: "ord_mapp_1".into(), status: MiniAppOrderStatus::Paid, rail: MiniAppPaymentRail::Stars,
        currency: "XTR".into(), amount_minor: 100, paid_at_ms: Some(150), receipt_id: Some("rcpt_1".into()),
        checkout_url: None, qr_code_url: None, client_secret: None, order_string: None,
        buyer_stars_balance_after: Some(400),
    };
    let _cancel_req = CancelMiniAppOrderRequest::default();
    let _refund_req: RefundMiniAppOrderRequest =
        serde_json::from_str(r#"{"orderId":"ord_mapp_1","amountMinor":50}"#).unwrap();
    let _refund_resp = RefundMiniAppOrderResponse {
        refund_id: "ref_1".into(), order_id: "ord_mapp_1".into(), status: MiniAppOrderStatus::PartiallyRefunded,
        refunded_amount_minor: 50, total_refunded_minor: 50, currency: "XTR".into(),
        rail: MiniAppPaymentRail::Stars, created_at_ms: 180,
    };
    let _pre_payload = PreCheckoutCallbackPayload {
        event_id: "evt_pre_1".into(), order_id: "ord_mapp_1".into(), app_id: "app_1".into(),
        merchant_id: "mch_1".into(), out_trade_no: "ext_1".into(), buyer_open_id: "fb_oid_1".into(),
        amount_minor: 100, currency: "XTR".into(), rail: MiniAppPaymentRail::Stars,
        goods_type: MiniAppGoodsType::Digital, timestamp_secs: 1_796_000_000,
    };
    let _pre_resp = PreCheckoutCallbackResponse { ok: true, error_message: None };
    let _wh_evt = MerchantPaymentWebhookEvent {
        event_id: "evt_1".into(), event_type: "payment.succeeded".into(), order_id: "ord_mapp_1".into(),
        app_id: "app_1".into(), merchant_id: "mch_1".into(), out_trade_no: "ext_1".into(),
        buyer_open_id: Some("fb_oid_1".into()), status: MiniAppOrderStatus::Paid,
        rail: Some(MiniAppPaymentRail::Stars), currency: "XTR".into(), gross_minor: 100,
        platform_fee_minor: 5, merchant_net_minor: 95, refund_id: None, receipt_id: Some("rcpt_1".into()),
        occurred_at_ms: 150,
    };
}
