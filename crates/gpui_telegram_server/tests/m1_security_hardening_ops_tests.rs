use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ed25519_dalek::Signer as EdSigner;
use gpui_telegram_core::types::UserId;
use gpui_telegram_server::security::ssrf::{
    build_ssrf_safe_http_client, is_forbidden_ip, validate_outbound_url,
};
use gpui_telegram_server::server::{build_router_with_state, AppState};
use gpui_telegram_server::webrtc::signaling_hub::generate_turn_token;
use gpui_telegram_server::ServerConfig;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Signer as P256Signer;
use p256::pkcs8::EncodePublicKey as _;
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

async fn req_json(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn register_user(app: &Router, username: &str) -> (u64, String) {
    let (st, v) = req_json(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword123!",
            "first_name": username
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register failed: {v}");
    let uid = v["user_id"]
        .as_u64()
        .or_else(|| v["user"]["user_id"].as_u64())
        .unwrap_or_else(|| panic!("register response missing user_id: {v}"));
    let tok = v["token"]
        .as_str()
        .or_else(|| v["access_token"].as_str())
        .unwrap_or_else(|| panic!("register response missing token: {v}"))
        .to_string();
    (uid, tok)
}

fn build_auth_data(rp_id: &str, flags: u8, sign_count: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(37);
    out.extend_from_slice(&Sha256::digest(rp_id.as_bytes()));
    out.push(flags);
    out.extend_from_slice(&sign_count.to_be_bytes());
    out
}

fn build_client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
    json!({
        "type": kind,
        "challenge": challenge,
        "origin": origin,
    })
    .to_string()
    .into_bytes()
}

fn encode_cose_p256(vk: &p256::ecdsa::VerifyingKey) -> Vec<u8> {
    let ep = vk.to_encoded_point(false);
    let x = ep.x().unwrap();
    let y = ep.y().unwrap();
    let mut cbor = Vec::new();
    cbor.push(0xa5); // map(5)
    cbor.extend_from_slice(&[0x01, 0x02]); // 1 (kty): 2 (EC2)
    cbor.extend_from_slice(&[0x03, 0x26]); // 3 (alg): -7 (ES256)
    cbor.extend_from_slice(&[0x20, 0x01]); // -1 (crv): 1 (P-256)
    cbor.extend_from_slice(&[0x21, 0x58, 0x20]); // -2 (x): bstr(32)
    cbor.extend_from_slice(x.as_slice());
    cbor.extend_from_slice(&[0x22, 0x58, 0x20]); // -3 (y): bstr(32)
    cbor.extend_from_slice(y.as_slice());
    cbor
}

fn encode_cose_ed25519(vk: &ed25519_dalek::VerifyingKey) -> Vec<u8> {
    let mut cbor = Vec::new();
    cbor.push(0xa4); // map(4)
    cbor.extend_from_slice(&[0x01, 0x01]); // 1 (kty): 1 (OKP)
    cbor.extend_from_slice(&[0x03, 0x27]); // 3 (alg): -8 (EdDSA)
    cbor.extend_from_slice(&[0x20, 0x06]); // -1 (crv): 6 (Ed25519)
    cbor.extend_from_slice(&[0x21, 0x58, 0x20]); // -2 (x): bstr(32)
    cbor.extend_from_slice(vk.as_bytes());
    cbor
}

#[tokio::test]
async fn test_p1_passkey_webauthn_p256_ed25519_and_adversarial_rejections() {
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let app = build_router_with_state(state.clone());
    let (alice_id, alice_tok) = register_user(&app, "passkey_alice").await;
    let (_bob_id, bob_tok) = register_user(&app, "passkey_bob").await;

    // 1. Reject garbage public_key on register
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/register",
        Some(&alice_tok),
        Some(json!({ "credential_id": "bad_cred", "public_key": "not_a_real_key" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Register P-256 key in multiple wire formats (SEC1, DER SPKI, COSE_Key CBOR, JWK)
    let p256_sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
    let p256_vk = *p256_sk.verifying_key();
    let ep = p256_vk.to_encoded_point(false);
    let p256_formats = vec![
        ("p256_sec1", URL_SAFE_NO_PAD.encode(ep.as_bytes()), true),
        (
            "p256_spki",
            URL_SAFE_NO_PAD.encode(p256_vk.to_public_key_der().unwrap().as_bytes()),
            false,
        ),
        ("p256_cose", URL_SAFE_NO_PAD.encode(encode_cose_p256(&p256_vk)), true),
        (
            "p256_jwk",
            json!({
                "kty": "EC",
                "crv": "P-256",
                "x": URL_SAFE_NO_PAD.encode(ep.x().unwrap().as_slice()),
                "y": URL_SAFE_NO_PAD.encode(ep.y().unwrap().as_slice()),
            })
            .to_string(),
            false,
        ),
    ];

    for (cred_id, pub_key_str, use_der_sig) in &p256_formats {
        let (st, _) = req_json(
            &app,
            Method::POST,
            "/api/v1/auth/passkey/register",
            Some(&alice_tok),
            Some(json!({ "credential_id": cred_id, "public_key": pub_key_str })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "register failed for {cred_id}");

        let (st, ch) = req_json(
            &app,
            Method::POST,
            "/api/v1/auth/passkey/challenge",
            None,
            Some(json!({ "user_id": alice_id })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let challenge = ch["challenge"].as_str().unwrap().to_string();
        assert_eq!(ch["rp_id"], "connect.ombhrum.com");

        let auth_data = build_auth_data("connect.ombhrum.com", 0x05, 1);
        let client_data = build_client_data("webauthn.get", &challenge, "https://connect.ombhrum.com");
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data));
        let sig: p256::ecdsa::Signature = p256_sk.sign(&signed);
        let sig_bytes = if *use_der_sig {
            sig.to_der().as_bytes().to_vec()
        } else {
            sig.to_bytes().to_vec()
        };

        let (st, v) = req_json(
            &app,
            Method::POST,
            "/api/v1/auth/passkey/verify",
            None,
            Some(json!({
                "challenge": challenge,
                "credential_id": cred_id,
                "client_data_json": URL_SAFE_NO_PAD.encode(&client_data),
                "authenticator_data": URL_SAFE_NO_PAD.encode(&auth_data),
                "signature": URL_SAFE_NO_PAD.encode(&sig_bytes),
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "verify failed for {cred_id}: {v}");
        assert!(
            v["token"].as_str().is_some(),
            "expected session token in passkey verify response: {v}"
        );

        // Verify sign_count was persisted in DB
        let stored = state.db.get_passkey_credential(cred_id).unwrap().unwrap();
        assert_eq!(stored.sign_count, 1);
    }

    // 3. Cross-user credential hijacking returns 409 Conflict
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/register",
        Some(&bob_tok),
        Some(json!({
            "credential_id": "p256_sec1",
            "public_key": p256_formats[0].1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[tokio::test]
async fn test_p1_passkey_ed25519_and_rejection_vectors() {
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let app = build_router_with_state(state.clone());
    let (uid, tok) = register_user(&app, "passkey_ed").await;

    let sk = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
    let vk = sk.verifying_key();
    let cose_pk = URL_SAFE_NO_PAD.encode(encode_cose_ed25519(&vk));
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/register",
        Some(&tok),
        Some(json!({ "credential_id": "ed_cred_1", "public_key": cose_pk })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let issue_challenge = || async {
        let (_, ch) = req_json(
            &app,
            Method::POST,
            "/api/v1/auth/passkey/challenge",
            None,
            Some(json!({ "user_id": uid })),
        )
        .await;
        ch["challenge"].as_str().unwrap().to_string()
    };

    // Valid Ed25519 login with sign_count = 5
    let ch1 = issue_challenge().await;
    let ad1 = build_auth_data("connect.ombhrum.com", 0x05, 5);
    let cd1 = build_client_data("webauthn.get", &ch1, "https://connect.ombhrum.com");
    let mut msg1 = ad1.clone();
    msg1.extend_from_slice(&Sha256::digest(&cd1));
    let sig1 = sk.sign(&msg1);
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/verify",
        None,
        Some(json!({
            "challenge": ch1,
            "credential_id": "ed_cred_1",
            "client_data_json": URL_SAFE_NO_PAD.encode(&cd1),
            "authenticator_data": URL_SAFE_NO_PAD.encode(&ad1),
            "signature": URL_SAFE_NO_PAD.encode(sig1.to_bytes()),
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(state.db.get_passkey_credential("ed_cred_1").unwrap().unwrap().sign_count, 5);

    // Challenge replay MUST be rejected (400)
    let (st_replay, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/verify",
        None,
        Some(json!({
            "challenge": ch1,
            "credential_id": "ed_cred_1",
            "client_data_json": URL_SAFE_NO_PAD.encode(&cd1),
            "authenticator_data": URL_SAFE_NO_PAD.encode(&ad1),
            "signature": URL_SAFE_NO_PAD.encode(sig1.to_bytes()),
        })),
    )
    .await;
    assert_eq!(st_replay, StatusCode::BAD_REQUEST);

    // sign_count rollback/equal (5 <= 5) MUST be rejected (401)
    let ch_cnt = issue_challenge().await;
    let ad_cnt = build_auth_data("connect.ombhrum.com", 0x05, 5);
    let cd_cnt = build_client_data("webauthn.get", &ch_cnt, "https://connect.ombhrum.com");
    let mut msg_cnt = ad_cnt.clone();
    msg_cnt.extend_from_slice(&Sha256::digest(&cd_cnt));
    let sig_cnt = sk.sign(&msg_cnt);
    let (st_cnt, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/verify",
        None,
        Some(json!({
            "challenge": ch_cnt,
            "credential_id": "ed_cred_1",
            "client_data_json": URL_SAFE_NO_PAD.encode(&cd_cnt),
            "authenticator_data": URL_SAFE_NO_PAD.encode(&ad_cnt),
            "signature": URL_SAFE_NO_PAD.encode(sig_cnt.to_bytes()),
        })),
    )
    .await;
    assert_eq!(st_cnt, StatusCode::UNAUTHORIZED);

    // Forged signature, wrong rpIdHash, UP flag unset, wrong origin, wrong ceremony type
    let bad_cases = vec![
        ("wrong_rp", "evil.example.com", 0x01u8, "webauthn.get", "https://connect.ombhrum.com", false),
        ("no_up_flag", "connect.ombhrum.com", 0x00u8, "webauthn.get", "https://connect.ombhrum.com", false),
        ("wrong_origin", "connect.ombhrum.com", 0x01u8, "webauthn.get", "https://evil.example.com", false),
        ("wrong_type", "connect.ombhrum.com", 0x01u8, "webauthn.create", "https://connect.ombhrum.com", false),
        ("forged_sig", "connect.ombhrum.com", 0x01u8, "webauthn.get", "https://connect.ombhrum.com", true),
    ];
    for (label, rp, flags, kind, origin, forge) in bad_cases {
        let ch = issue_challenge().await;
        let ad = build_auth_data(rp, flags, 10);
        let cd = build_client_data(kind, &ch, origin);
        let mut msg = ad.clone();
        msg.extend_from_slice(&Sha256::digest(&cd));
        let mut sig_bytes = sk.sign(&msg).to_bytes();
        if forge {
            sig_bytes[0] ^= 0xff;
        }
        let (st, v) = req_json(
            &app,
            Method::POST,
            "/api/v1/auth/passkey/verify",
            None,
            Some(json!({
                "challenge": ch,
                "credential_id": "ed_cred_1",
                "client_data_json": URL_SAFE_NO_PAD.encode(&cd),
                "authenticator_data": URL_SAFE_NO_PAD.encode(&ad),
                "signature": URL_SAFE_NO_PAD.encode(sig_bytes),
            })),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "case {label} should be rejected: {v}");
    }
}

#[tokio::test]
async fn test_p2_story_privacy_acl_and_bidirectional_blocking() {
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let app = build_router_with_state(state);

    let (alice_id, alice_tok) = register_user(&app, "story_alice").await;
    let (bob_id, bob_tok) = register_user(&app, "story_bob").await;
    let (charlie_id, charlie_tok) = register_user(&app, "story_charlie").await;

    // Alice adds Bob as a contact (NOT Charlie)
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/contacts",
        Some(&alice_tok),
        Some(json!({ "user_id": bob_id, "first_name": "Bob" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let post_story = |tok: String, body: Value| {
        let app = app.clone();
        async move {
            let (st, v) = req_json(&app, Method::POST, "/api/v1/stories", Some(&tok), Some(body)).await;
            assert_eq!(st, StatusCode::CREATED, "story create failed: {v}");
            v["story_id"].as_str().unwrap().to_string()
        }
    };

    let s_contacts = post_story(
        alice_tok.clone(),
        json!({ "media_url": "https://connect.ombhrum.com/m/1", "privacy": "contacts" }),
    )
    .await;
    let s_nobody = post_story(
        alice_tok.clone(),
        json!({ "media_url": "https://connect.ombhrum.com/m/2", "privacy": "nobody" }),
    )
    .await;
    let s_close = post_story(
        alice_tok.clone(),
        json!({
            "media_url": "https://connect.ombhrum.com/m/3",
            "privacy": { "mode": "close_friends", "allow_user_ids": [charlie_id], "deny_user_ids": [bob_id] }
        }),
    )
    .await;
    let s_everyone = post_story(
        alice_tok.clone(),
        json!({ "media_url": "https://connect.ombhrum.com/m/4", "privacy": "everyone" }),
    )
    .await;

    // Author sees all 4
    let (_, a_list) = req_json(&app, Method::GET, "/api/v1/stories", Some(&alice_tok), None).await;
    assert_eq!(a_list["stories"].as_array().unwrap().len(), 4);

    // Bob (contact, denied from close_friends): sees contacts + everyone, NOT nobody or close_friends
    let (_, b_list) = req_json(&app, Method::GET, "/api/v1/stories", Some(&bob_tok), None).await;
    let b_ids: Vec<&str> = b_list["stories"].as_array().unwrap().iter().map(|s| s["story_id"].as_str().unwrap()).collect();
    assert!(b_ids.contains(&s_contacts.as_str()));
    assert!(b_ids.contains(&s_everyone.as_str()));
    assert!(!b_ids.contains(&s_nobody.as_str()));
    assert!(!b_ids.contains(&s_close.as_str()));

    // Charlie (non-contact, allowlisted in close_friends): sees close_friends + everyone, NOT contacts or nobody
    let (_, c_list) = req_json(&app, Method::GET, "/api/v1/stories", Some(&charlie_tok), None).await;
    let c_ids: Vec<&str> = c_list["stories"].as_array().unwrap().iter().map(|s| s["story_id"].as_str().unwrap()).collect();
    assert!(c_ids.contains(&s_close.as_str()));
    assert!(c_ids.contains(&s_everyone.as_str()));
    assert!(!c_ids.contains(&s_contacts.as_str()));
    assert!(!c_ids.contains(&s_nobody.as_str()));

    // Direct view enforcement (403 on unauthorized stories)
    assert_eq!(req_json(&app, Method::POST, &format!("/api/v1/stories/{s_contacts}/view"), Some(&bob_tok), None).await.0, StatusCode::OK);
    assert_eq!(req_json(&app, Method::POST, &format!("/api/v1/stories/{s_contacts}/view"), Some(&charlie_tok), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(req_json(&app, Method::POST, &format!("/api/v1/stories/{s_nobody}/view"), Some(&bob_tok), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(req_json(&app, Method::POST, &format!("/api/v1/stories/{s_close}/view"), Some(&charlie_tok), None).await.0, StatusCode::OK);
    assert_eq!(req_json(&app, Method::POST, &format!("/api/v1/stories/{s_close}/view"), Some(&bob_tok), None).await.0, StatusCode::FORBIDDEN);

    // Bidirectional block: Bob blocks Alice -> even `everyone` and `contacts` stories are hidden & 403!
    let (st_blk, _) = req_json(&app, Method::POST, &format!("/api/v1/users/{alice_id}/block"), Some(&bob_tok), None).await;
    assert_eq!(st_blk, StatusCode::OK);
    let (_, b_after) = req_json(&app, Method::GET, "/api/v1/stories", Some(&bob_tok), None).await;
    assert!(b_after["stories"].as_array().unwrap().is_empty());
    assert_eq!(req_json(&app, Method::POST, &format!("/api/v1/stories/{s_everyone}/view"), Some(&bob_tok), None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_p3_ssrf_ip_ranges_webhook_guard_and_no_redirect() {
    // 1. Unit checks across IPv4, IPv6, IPv4-mapped, NAT64, metadata, CGNAT, and public IPs
    for bad in [
        "0.0.0.0",
        "10.0.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.168.1.1",
        "224.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "64:ff9b::7f00:1",
        "fc00::1",
        "fe80::1",
    ] {
        let ip: IpAddr = bad.parse().unwrap();
        assert!(is_forbidden_ip(ip), "{bad} MUST be forbidden");
    }
    for good in ["1.1.1.1", "93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"] {
        let ip: IpAddr = good.parse().unwrap();
        assert!(!is_forbidden_ip(ip), "{good} MUST be allowed");
    }

    // 2. Bot API setWebhook rejects every SSRF URL by default
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let app = build_router_with_state(state);
    let (_uid, tok) = register_user(&app, "ssrf_owner").await;
    let (st, bot_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/bots",
        Some(&tok),
        Some(json!({ "display_name": "SSRF Bot", "username": "ssrf_guard_bot" })),
    )
    .await;
    assert!(st == StatusCode::OK || st == StatusCode::CREATED, "bot create: {bot_v}");
    let bot_token = bot_v["bot_token"]
        .as_str()
        .or_else(|| bot_v["token"].as_str())
        .or_else(|| bot_v["bot"]["bot_token"].as_str())
        .expect("bot token")
        .to_string();

    for bad_url in [
        "file:///etc/passwd",
        "ftp://example.com/hook",
        "http://user:pass@1.1.1.1/hook",
        "http://127.0.0.1:8080/hook",
        "http://localhost/hook",
        "http://10.0.0.1/hook",
        "http://172.16.0.1/hook",
        "http://192.168.1.1/hook",
        "http://100.64.0.1/hook",
        "http://169.254.169.254/latest/meta-data/",
        "http://0.0.0.0/hook",
        "http://[::1]/hook",
        "http://[::ffff:127.0.0.1]/hook",
        "http://[fc00::1]/hook",
        "http://[fe80::1]/hook",
    ] {
        let (st, resp) = req_json(
            &app,
            Method::POST,
            &format!("/bot{bot_token}/setWebhook"),
            None,
            Some(json!({ "url": bad_url })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "setWebhook must reject {bad_url}: {resp}");
        assert_eq!(resp["ok"], false);
    }

    // 3. Redirect Policy::none() verification on build_ssrf_safe_http_client
    let redirect_app = Router::new().route(
        "/start",
        axum::routing::get(|| async {
            axum::response::Redirect::temporary("http://169.254.169.254/latest/meta-data/")
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, redirect_app).await;
    });

    let validated = validate_outbound_url(&format!("http://{addr}/start"), true)
        .await
        .expect("opt-in loopback validated");
    let client =
        build_ssrf_safe_http_client(&validated, Duration::from_secs(2), Duration::from_secs(4))
            .unwrap();
    let resp = client.get(validated.url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT, "307 must NOT be followed");
    srv.abort();
}

#[tokio::test]
async fn test_p4_otp_debug_code_hidden_by_default_and_opt_in() {
    // Default config hides debug_code on BOTH phone and email OTP endpoints
    let default_app = build_router_with_state(Arc::new(AppState::new(ServerConfig::default())));
    let (st1, phone_resp) = req_json(
        &default_app,
        Method::POST,
        "/api/v1/auth/phone/send-code",
        None,
        Some(json!({ "phone": "+14155550111" })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);
    assert!(phone_resp.get("debug_code").is_none(), "phone debug_code must be omitted by default: {phone_resp}");

    let (st2, email_resp) = req_json(
        &default_app,
        Method::POST,
        "/api/v1/auth/email/send-code",
        None,
        Some(json!({ "email": "otp_hidden@example.com" })),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    assert!(email_resp.get("debug_code").is_none(), "email debug_code must be omitted by default: {email_resp}");

    // Opt-in config exposes 6-digit debug_code
    let opt_in_app = build_router_with_state(Arc::new(AppState::new(ServerConfig {
        expose_debug_otp: true,
        ..Default::default()
    })));
    let (st3, phone_opt) = req_json(
        &opt_in_app,
        Method::POST,
        "/api/v1/auth/phone/send-code",
        None,
        Some(json!({ "phone": "+14155550112" })),
    )
    .await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(phone_opt["debug_code"].as_str().unwrap().len(), 6);

    let (st4, email_opt) = req_json(
        &opt_in_app,
        Method::POST,
        "/api/v1/auth/email/send-code",
        None,
        Some(json!({ "email": "otp_shown@example.com" })),
    )
    .await;
    assert_eq!(st4, StatusCode::OK);
    assert_eq!(email_opt["debug_code"].as_str().unwrap().len(), 6);
}

#[tokio::test]
async fn test_p5_coturn_hmac_sha1_turn_credentials_and_no_google_fallback() {
    // 1. Exact RFC 2104 / coturn REST HMAC-SHA1 verification (20 bytes -> 28-char base64)
    let secret = "coturn_shared_auth_secret_2026";
    let token = generate_turn_token(
        UserId(42),
        secret,
        vec!["turn:turn.ombhrum.com:3478?transport=udp".into()],
        12,
    );
    let raw = STANDARD.decode(&token.credential).unwrap();
    assert_eq!(raw.len(), 20, "coturn credential MUST be 20-byte HMAC-SHA1");

    let mut mac = Hmac::<Sha1>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(token.username.as_bytes());
    let expected = STANDARD.encode(mac.finalize().into_bytes());
    assert_eq!(token.credential, expected);

    // 2. Unconfigured server returns turn_enabled=false and zero Google/.local URLs
    let uncfg_app = build_router_with_state(Arc::new(AppState::new(ServerConfig::default())));
    let (_, tok_u) = register_user(&uncfg_app, "turn_uncfg").await;
    let (st, v_u) = req_json(&uncfg_app, Method::GET, "/api/v1/webrtc/turn_credentials", Some(&tok_u), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v_u["turn_enabled"], false);
    assert!(v_u["urls"].as_array().unwrap().is_empty());
    let serialized = v_u.to_string();
    assert!(!serialized.contains("stun.l.google.com"));
    assert!(!serialized.contains("gpui-telegram.local"));

    // 3. Configured server returns turn_enabled=true + valid HMAC-SHA1
    let cfg = ServerConfig {
        stun_urls: vec!["stun:stun.ombhrum.com:3478".into()],
        turn_urls: vec!["turn:turn.ombhrum.com:3478?transport=udp".into()],
        turn_secret: Some(secret.into()),
        ..Default::default()
    };
    let cfg_app = build_router_with_state(Arc::new(AppState::new(cfg)));
    let (_, tok_c) = register_user(&cfg_app, "turn_cfg").await;
    let (st2, v_c) = req_json(&cfg_app, Method::GET, "/api/v1/webrtc/turn_credentials", Some(&tok_c), None).await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(v_c["turn_enabled"], true);
    let cred_bytes = STANDARD.decode(v_c["credential"].as_str().unwrap()).unwrap();
    assert_eq!(cred_bytes.len(), 20);
}

#[tokio::test]
async fn test_p6_probes_metrics_status_rate_limit_cache_control_and_large_upload() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = ServerConfig {
        media_storage_path: dir.path().join("media").to_string_lossy().into_owned(),
        rate_limit_rps: 1,
        rate_limit_burst: 12,
        ..Default::default()
    };
    let state = Arc::new(AppState::new(cfg));
    let app = build_router_with_state(state);

    // 1. GET /ready -> 200 OK with sqlite_rw & tantivy checks
    let (st_r, v_r) = req_json(&app, Method::GET, "/ready", None, None).await;
    assert_eq!(st_r, StatusCode::OK, "ready: {v_r}");
    assert_eq!(v_r["status"], "ready");
    assert_eq!(v_r["checks"]["sqlite_rw"], "ok");
    assert_eq!(v_r["checks"]["tantivy"], "ok");

    // 2. GET /api/v1/status enriched fields + preserved legacy fields
    let (st_s, v_s) = req_json(&app, Method::GET, "/api/v1/status", None, None).await;
    assert_eq!(st_s, StatusCode::OK);
    assert_eq!(v_s["server"], "gpui_telegram_server");
    assert_eq!(v_s["status"], "healthy");
    assert_eq!(v_s["public_base_url"], "https://connect.ombhrum.com");
    assert_eq!(v_s["bot_api_base"], "https://connect.ombhrum.com/bot");
    assert_eq!(v_s["turn_enabled"], false);
    assert_eq!(v_s["max_upload_bytes"], 50 * 1024 * 1024);
    assert!(v_s["auth_methods"].as_array().unwrap().len() >= 6);

    // 3. Direct upload > 2 MiB (3 MiB) succeeds under default 50 MiB limit + private Cache-Control on 200 & 206
    let (_, tok) = register_user(&app, "ops_uploader").await;
    let payload_3mib = vec![0x42u8; 3 * 1024 * 1024];
    let up_req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/media/upload?filename=big.bin&mime_type=application/octet-stream")
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .body(Body::from(payload_3mib))
        .unwrap();
    let up_res = app.clone().oneshot(up_req).await.unwrap();
    assert_eq!(up_res.status(), StatusCode::CREATED);
    let up_json: Value = serde_json::from_slice(&to_bytes(up_res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let file_id = up_json["file_id"].as_str().unwrap().to_string();

    // HTTP 200 streaming -> Cache-Control: private, max-age=3600
    let dl_200 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/media/stream/{file_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_200.status(), StatusCode::OK);
    assert_eq!(dl_200.headers().get(header::CACHE_CONTROL).unwrap(), "private, max-age=3600");

    // HTTP 206 partial streaming -> Cache-Control: private, max-age=3600
    let dl_206 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/media/stream/{file_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .header(header::RANGE, "bytes=0-1023")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_206.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(dl_206.headers().get(header::CACHE_CONTROL).unwrap(), "private, max-age=3600");

    // 4. Rate limiter triggers 429 + Retry-After on burst exhaustion, but NEVER blocks /health or /ready
    let mut got_429 = false;
    for _ in 0..20 {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/status")
            .header("x-forwarded-for", "198.51.100.77")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            assert!(resp.headers().get(header::RETRY_AFTER).is_some(), "429 must include Retry-After");
            got_429 = true;
            break;
        }
    }
    assert!(got_429, "rate limiter must reject burst overflow with 429");

    // Same rate-limited IP can still probe /health and /ready cleanly
    let h_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .header("x-forwarded-for", "198.51.100.77")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(h_resp.status(), StatusCode::OK);

    let r_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ready")
                .header("x-forwarded-for", "198.51.100.77")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_resp.status(), StatusCode::OK);

    // 5. GET /metrics exposes all 5 Prometheus metrics
    let m_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/metrics")
                .header("x-forwarded-for", "203.0.113.5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(m_resp.status(), StatusCode::OK);
    let metrics_text = String::from_utf8(to_bytes(m_resp.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
    for metric_name in [
        "gpui_telegram_http_requests_total",
        "gpui_telegram_ws_active_connections",
        "gpui_telegram_uptime_seconds",
        "gpui_telegram_db_healthy 1",
        "gpui_telegram_rate_limited_total",
    ] {
        assert!(metrics_text.contains(metric_name), "missing metric {metric_name} in:\n{metrics_text}");
    }
}
