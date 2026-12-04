use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};

use base64::Engine as _;
use fabushi_subscription::SubscriptionError;
use fabushi_subscription::actor_jwt::{
    ACTOR_JWT_TTL_SECS, ActorJwtInput, ActorJwtSigner, is_spoofed_opencode_header,
    strip_spoofed_opencode_headers, verify_actor_jwt,
};
use fabushi_subscription::payments::alipay::{
    alipay_canonical_sign_content, alipay_sign_rsa2, alipay_verify_rsa2, parse_alipay_amount_cents,
};
use fabushi_subscription::payments::iap::{
    IapVerificationKey, verify_apple_storekit2_jws, verify_google_play_purchase,
};
use fabushi_subscription::payments::stripe::{
    DEFAULT_STRIPE_TOLERANCE_SECS, sign_stripe_signature, verify_stripe_signature,
};
use fabushi_subscription::payments::wechat::{
    wechat_canonical_request_message, wechat_canonical_sign_message,
    wechat_decrypt_aead_aes_256_gcm, wechat_encrypt_aead_aes_256_gcm, wechat_sign_rsa_sha256,
    wechat_verify_rsa_sha256,
};
use gpui_telegram_proto::{
    BillingPlanId, BillingSource, GoAllowanceWindow, OpenCodeTokenBreakdown, OpenCodeUsageDetail,
    UsageCostEnvelope, UsageWorkspaceInfo,
};
use p256::ecdsa::signature::Signer as _;
use p256::pkcs8::EncodePublicKey as _;

fn generate_ephemeral_rsa2048_keypair() -> (String, String, String) {
    let priv_out = Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"])
        .output()
        .expect("openssl genpkey");
    assert!(priv_out.status.success());
    let priv_pem = String::from_utf8(priv_out.stdout).unwrap();

    let mut pub_child = Command::new("openssl")
        .args(["pkey", "-pubout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    pub_child.stdin.as_mut().unwrap().write_all(priv_pem.as_bytes()).unwrap();
    let spki_pem = String::from_utf8(pub_child.wait_with_output().unwrap().stdout).unwrap();

    let mut pkcs1_child = Command::new("openssl")
        .args(["rsa", "-pubin", "-RSAPublicKey_out"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    pkcs1_child.stdin.as_mut().unwrap().write_all(spki_pem.as_bytes()).unwrap();
    let pkcs1_pem = String::from_utf8(pkcs1_child.wait_with_output().unwrap().stdout).unwrap();

    (priv_pem, spki_pem, pkcs1_pem)
}

#[test]
fn stripe_hmac_signature_rotation_replay_and_tamper() {
    let secret = "whsec_test_secret_12345";
    let body = br#"{"id":"evt_123","type":"checkout.session.completed"}"#;
    let ts = 1_796_000_000;

    let header = sign_stripe_signature(secret, ts, body).unwrap();
    assert_eq!(
        verify_stripe_signature(&header, body, secret, ts + 300, DEFAULT_STRIPE_TOLERANCE_SECS)
            .unwrap(),
        ts
    );

    // Rotation header with an old invalid v1 plus valid v1 succeeds
    let rotated = format!("t={ts},v1=deadbeef,{}", header.strip_prefix(&format!("t={ts},")).unwrap());
    assert_eq!(
        verify_stripe_signature(&rotated, body, secret, ts + 10, DEFAULT_STRIPE_TOLERANCE_SECS)
            .unwrap(),
        ts
    );

    // Expired & far-future timestamps rejected
    assert!(matches!(
        verify_stripe_signature(&header, body, secret, ts + 301, DEFAULT_STRIPE_TOLERANCE_SECS),
        Err(SubscriptionError::TimestampOutOfTolerance { .. })
    ));
    assert!(matches!(
        verify_stripe_signature(&header, body, secret, ts - 301, DEFAULT_STRIPE_TOLERANCE_SECS),
        Err(SubscriptionError::TimestampOutOfTolerance { .. })
    ));

    // Tampered body, wrong secret, malformed header rejected
    assert!(verify_stripe_signature(&header, b"tampered", secret, ts, 300).is_err());
    assert!(verify_stripe_signature(&header, body, "wrong_secret", ts, 300).is_err());
    assert!(verify_stripe_signature("t=123,t=456,v1=abcd", body, secret, 123, 300).is_err());
    assert!(verify_stripe_signature("v1=abcd", body, secret, ts, 300).is_err());
}

#[test]
fn alipay_rsa2_and_wechat_v3_crypto_roundtrips() {
    let (priv_pem, spki_pem, pkcs1_pem) = generate_ephemeral_rsa2048_keypair();
    let mut params = BTreeMap::new();
    params.insert("total_amount".into(), "68.00".into());
    params.insert("out_trade_no".into(), "ORD_GO_1".into());
    params.insert("sign".into(), "EXCLUDED".into());
    params.insert("sign_type".into(), "RSA2".into());
    params.insert("empty".into(), "".into());

    let canonical = alipay_canonical_sign_content(&params);
    assert_eq!(canonical, "out_trade_no=ORD_GO_1&total_amount=68.00");

    let sig = alipay_sign_rsa2(&canonical, &priv_pem).unwrap();
    alipay_verify_rsa2(&canonical, &sig, &spki_pem).unwrap();
    alipay_verify_rsa2(&canonical, &sig, &pkcs1_pem).unwrap();
    assert!(alipay_verify_rsa2("out_trade_no=ORD_GO_1&total_amount=0.01", &sig, &spki_pem).is_err());

    // Amount parsing
    assert_eq!(parse_alipay_amount_cents("68.00"), Some(6_800));
    assert_eq!(parse_alipay_amount_cents("12.5"), Some(1_250));
    assert_eq!(parse_alipay_amount_cents("10"), Some(1_000));
    assert_eq!(parse_alipay_amount_cents("-1.00"), None);
    assert_eq!(parse_alipay_amount_cents("1.234"), None);

    // WeChat Pay v3 RSA-SHA256 + AEAD_AES_256_GCM
    let msg = wechat_canonical_sign_message("1796000000", "nonce123", r#"{"id":"ev1"}"#);
    assert_eq!(msg, "1796000000\nnonce123\n{\"id\":\"ev1\"}\n");
    let req_msg = wechat_canonical_request_message("post", "/v3/pay/transactions/native", "1", "n", "{}");
    assert!(req_msg.starts_with("POST\n/v3/pay/transactions/native\n"));

    let wx_sig = wechat_sign_rsa_sha256(&msg, &priv_pem).unwrap();
    wechat_verify_rsa_sha256(&msg, &wx_sig, &spki_pem).unwrap();
    assert!(wechat_verify_rsa_sha256("tampered", &wx_sig, &spki_pem).is_err());

    let api_v3_key = b"0123456789abcdef0123456789abcdef";
    let aad = b"transaction";
    let nonce = b"12byte_nonce";
    let plaintext = br#"{"out_trade_no":"WX_1","trade_state":"SUCCESS","amount":{"total":6800}}"#;

    let ct_b64 = wechat_encrypt_aead_aes_256_gcm(api_v3_key, aad, nonce, plaintext).unwrap();
    let decrypted = wechat_decrypt_aead_aes_256_gcm(api_v3_key, aad, nonce, &ct_b64).unwrap();
    assert_eq!(decrypted, plaintext);

    // Wrong AAD, wrong nonce, wrong key, tampered ciphertext all fail
    assert!(wechat_decrypt_aead_aes_256_gcm(api_v3_key, b"wrong_aad", nonce, &ct_b64).is_err());
    assert!(wechat_decrypt_aead_aes_256_gcm(api_v3_key, aad, b"other_nonce!", &ct_b64).is_err());
    assert!(wechat_decrypt_aead_aes_256_gcm(b"short_key", aad, nonce, &ct_b64).is_err());
    let mut bad_ct = base64::engine::general_purpose::STANDARD.decode(&ct_b64).unwrap();
    bad_ct[0] ^= 0xff;
    let bad_ct_b64 = base64::engine::general_purpose::STANDARD.encode(bad_ct);
    assert!(wechat_decrypt_aead_aes_256_gcm(api_v3_key, aad, nonce, &bad_ct_b64).is_err());
}

#[test]
fn apple_storekit2_jws_and_google_play_iap_verification() {
    // 1. Apple StoreKit 2 ES256 JWS
    let sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
    let vk = *sk.verifying_key();
    let spki_der = vk.to_public_key_der().unwrap();
    let spki_b64 = base64::engine::general_purpose::STANDARD.encode(spki_der.as_bytes());
    let sec1 = vk.to_encoded_point(false).as_bytes().to_vec();

    let hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"ES256","typ":"JWT"}"#);
    let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        r#"{"transactionId":"tx_100","originalTransactionId":"orig_100","productId":"fabushi.go.monthly","bundleId":"com.fabushi.app","environment":"Production","quantity":1}"#,
    );
    let signing_input = format!("{hdr}.{pay}");
    let sig: p256::ecdsa::Signature = sk.sign(signing_input.as_bytes());
    let sig_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig.to_bytes());
    let jws = format!("{signing_input}.{sig_b64}");

    let tx1 = verify_apple_storekit2_jws(&jws, &IapVerificationKey::Es256SpkiPemOrB64(spki_b64.clone())).unwrap();
    assert_eq!(tx1.transaction_id, "tx_100");
    assert_eq!(tx1.product_id, "fabushi.go.monthly");
    let tx2 = verify_apple_storekit2_jws(&jws, &IapVerificationKey::Es256Sec1(sec1)).unwrap();
    assert_eq!(tx1, tx2);

    // Tampered payload rejected
    let bad_pay = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        r#"{"transactionId":"tx_999","originalTransactionId":"orig_100","productId":"fabushi.go_plus","bundleId":"com.fabushi.app"}"#,
    );
    let bad_jws = format!("{hdr}.{bad_pay}.{sig_b64}");
    assert!(verify_apple_storekit2_jws(&bad_jws, &IapVerificationKey::Es256SpkiPemOrB64(spki_b64)).is_err());

    // 2. Apple StoreKit 2 RS256 JWS + Google Play RSA-SHA256
    let (rsa_priv, rsa_spki, _) = generate_ephemeral_rsa2048_keypair();
    let rs_hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let rs_input = format!("{rs_hdr}.{pay}");
    let rs_sig_std = alipay_sign_rsa2(&rs_input, &rsa_priv).unwrap();
    let rs_sig_raw = base64::engine::general_purpose::STANDARD.decode(&rs_sig_std).unwrap();
    let rs_sig_url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&rs_sig_raw);
    let rs_jws = format!("{rs_input}.{rs_sig_url}");
    let rs_tx = verify_apple_storekit2_jws(&rs_jws, &IapVerificationKey::Rs256PemOrB64(rsa_spki.clone())).unwrap();
    assert_eq!(rs_tx.transaction_id, "tx_100");

    // Non-RSA key rejected by Alipay RSA2 OID check
    let p256_spki_b64 = base64::engine::general_purpose::STANDARD.encode(spki_der.as_bytes());
    assert!(alipay_verify_rsa2("data", &rs_sig_std, &p256_spki_b64).is_err());

    let gp_payload = r#"{"orderId":"GPA.1234","packageName":"com.fabushi.app","productId":"fabushi.go","purchaseTime":1796000000000,"purchaseState":0,"purchaseToken":"tok_abc","autoRenewing":true}"#;
    let gp_sig = alipay_sign_rsa2(gp_payload, &rsa_priv).unwrap();
    let purchase = verify_google_play_purchase(gp_payload, &gp_sig, &rsa_spki).unwrap();
    assert_eq!(purchase.product_id, "fabushi.go");
    assert_eq!(purchase.purchase_token, "tok_abc");
    assert!(verify_google_play_purchase(r#"{"packageName":"tampered"}"#, &gp_sig, &rsa_spki).is_err());
}

#[test]
fn actor_jwt_es256_jwks_expiry_and_header_stripping_plus_proto_serde() {
    let signer = ActorJwtSigner::generate().unwrap();
    let pem = signer.to_pkcs8_pem().unwrap();
    let reloaded = ActorJwtSigner::from_pkcs8_pem_or_b64(&pem).unwrap();
    assert_eq!(signer.kid(), reloaded.kid());
    assert_eq!(signer.jwks(), reloaded.jwks());

    let now = 1_796_000_000;
    let input = ActorJwtInput {
        sub: "user_42".to_string(),
        workspace_id: "ws_user_42".to_string(),
        role: "owner".to_string(),
        email: Some("alice@fabushi.ai".to_string()),
        api_key_id: Some("key_9".to_string()),
        provider_slug: Some("console-openai".to_string()),
    };
    let token = signer.sign_actor_jwt(&input, now).unwrap();
    let jwks = reloaded.jwks();
    assert_eq!(jwks.keys[0].kty, "EC");
    assert_eq!(jwks.keys[0].crv, "P-256");
    assert_eq!(jwks.keys[0].alg, "ES256");
    assert_eq!(jwks.keys[0].key_use, "sig");

    let claims = verify_actor_jwt(&token, &jwks, now + 60).unwrap();
    assert_eq!(claims.sub, "user_42");
    assert_eq!(claims.exp, now + ACTOR_JWT_TTL_SECS);
    assert_eq!(claims.provider_slug.as_deref(), Some("console-openai"));

    // Expiry & future iat & wrong JWKS rejected
    assert!(matches!(
        verify_actor_jwt(&token, &jwks, now + ACTOR_JWT_TTL_SECS),
        Err(SubscriptionError::JwtExpired { .. })
    ));
    assert!(matches!(
        verify_actor_jwt(&token, &jwks, now - 60),
        Err(SubscriptionError::JwtNotYetValid { .. })
    ));
    let other_signer = ActorJwtSigner::generate().unwrap();
    assert!(matches!(
        verify_actor_jwt(&token, &other_signer.jwks(), now + 10),
        Err(SubscriptionError::UnknownKeyId(_))
    ));

    // Spoofed x-opencode-* headers stripped case-insensitively
    let mut headers = vec![
        ("Authorization".to_string(), "Bearer tok".to_string()),
        ("x-opencode-actor".to_string(), "forged".to_string()),
        ("X-OpenCode-Org-Id".to_string(), "org_evil".to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
    ];
    assert!(is_spoofed_opencode_header("X-OPENCODE-SESSION"));
    strip_spoofed_opencode_headers(&mut headers);
    assert_eq!(headers.len(), 2);
    assert_eq!(headers[0].0, "Authorization");
    assert_eq!(headers[1].0, "Content-Type");

    // Proto DTO serde compatibility check
    let src_hyphen: BillingSource = serde_json::from_str("\"go-plus\"").unwrap();
    let src_snake: BillingSource = serde_json::from_str("\"go_plus\"").unwrap();
    assert_eq!(src_hyphen, BillingSource::GoPlus);
    assert_eq!(src_snake, BillingSource::GoPlus);
    assert_eq!(serde_json::to_string(&BillingSource::GoPlus).unwrap(), "\"go-plus\"");
    assert_eq!(serde_json::to_string(&BillingPlanId::GoTeam).unwrap(), "\"go_team\"");

    let win: GoAllowanceWindow = serde_json::from_str(
        r#"{"status":"ok","percent":12.5,"resetsAt":"2026-12-04T16:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(win.resets_at, "2026-12-04T16:00:00Z");
    assert!(serde_json::to_string(&win).unwrap().contains("\"resetsAt\""));

    let ws = UsageWorkspaceInfo {
        id: "ws_1".into(),
        name: Some("Team".into()),
        usage_url: "https://connect.ombhrum.com/billing".into(),
    };
    assert!(serde_json::to_string(&ws).unwrap().contains("\"usageURL\""));

    let env = UsageCostEnvelope {
        cost: 0.0,
        opencode: OpenCodeUsageDetail {
            billing_source: "go".into(),
            list_cost: 0.15,
            estimated: false,
            allowance: Some(0.01),
            tokens: OpenCodeTokenBreakdown { input: 100, output: 50, ..Default::default() },
        },
    };
    let roundtrip: UsageCostEnvelope =
        serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
    assert_eq!(roundtrip, env);
}
