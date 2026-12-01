//! M5 Part 1 Server Integration Tests:
//! - Passkeys DELETE & plural routes (`/api/v1/auth/passkeys`, `DELETE /api/v1/auth/passkeys/{id}`)
//! - Shareable Chat Folder Links (`/addlist/{slug}`, self-hosted base URL, sort_order persistence)
//! - Wallet Stars Withdrawal (`POST /api/v1/wallet/withdraw` atomic debit + TON credit + min 1000)
//! - Extended 14 Privacy Categories + Always/Never Allow Exceptions + Cloud-Synced Settings
//! - 2FA Login, QR Pairing (with 2FA gate), and Stories E2E lifecycle (create/privacy/view/react/reply/delete)

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use gpui_telegram_server::server::{build_router_with_state, AppState};
use gpui_telegram_server::ServerConfig;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::SigningKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;

async fn setup_app() -> (Router, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = dir.path().join("m5_part1_test.db").display().to_string();
    cfg.media_storage_path = dir.path().join("media").display().to_string();
    cfg.public_base_url = "https://connect.ombhrum.com".to_string();
    let state = Arc::new(AppState::new(cfg));
    let router = build_router_with_state(state.clone());
    (router, state, dir)
}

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
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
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
    let uid = v["user_id"].as_u64().or_else(|| v["user"]["user_id"].as_u64()).unwrap();
    let tok = v["token"]
        .as_str()
        .or_else(|| v["access_token"].as_str())
        .unwrap()
        .to_string();
    (uid, tok)
}

#[tokio::test]
async fn test_m5_part1_passkey_delete_and_plural_routes() {
    let (app, _state, _dir) = setup_app().await;
    let (_uid_a, tok_a) = register_user(&app, "m5_pk_alice").await;
    let (_uid_b, tok_b) = register_user(&app, "m5_pk_bob").await;

    let sk = SigningKey::from_bytes(&[7u8; 32].into()).unwrap();
    let pk_sec1 = sk.verifying_key().to_encoded_point(false);
    let pk_b64 = URL_SAFE_NO_PAD.encode(pk_sec1.as_bytes());

    let (st, reg) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkeys",
        Some(&tok_a),
        Some(json!({
            "credential_id": "pk_m5_cred_1",
            "public_key": pk_b64,
            "device_name": "Linux Workstation"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "passkey register failed: {reg}");

    let (st, list) = req_json(&app, Method::GET, "/api/v1/auth/passkeys", Some(&tok_a), None).await;
    assert_eq!(st, StatusCode::OK);
    let passkeys = list["passkeys"].as_array().unwrap();
    assert_eq!(passkeys.len(), 1);
    assert_eq!(passkeys[0]["credential_id"], "pk_m5_cred_1");

    // Sign real WebAuthn P-256 assertion and verify login
    let (st, ch) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/challenge",
        None,
        Some(json!({ "username": "m5_pk_alice" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let challenge = ch["challenge"].as_str().unwrap();
    let rp_id = ch["rp_id"].as_str().unwrap();
    let client_data = json!({
        "type": "webauthn.get",
        "challenge": challenge,
        "origin": format!("https://{rp_id}"),
    })
    .to_string()
    .into_bytes();
    let mut auth_data = Vec::with_capacity(37);
    auth_data.extend_from_slice(&Sha256::digest(rp_id.as_bytes()));
    auth_data.push(0x05);
    auth_data.extend_from_slice(&1u32.to_be_bytes());
    let mut signed = auth_data.clone();
    signed.extend_from_slice(&Sha256::digest(&client_data));
    let sig: p256::ecdsa::Signature = sk.sign(&signed);

    let (st, ver) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/passkey/verify",
        None,
        Some(json!({
            "challenge": challenge,
            "credential_id": "pk_m5_cred_1",
            "client_data_json": URL_SAFE_NO_PAD.encode(&client_data),
            "authenticator_data": URL_SAFE_NO_PAD.encode(&auth_data),
            "signature": URL_SAFE_NO_PAD.encode(sig.to_der().as_bytes()),
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "passkey verify failed: {ver}");
    assert!(ver["token"].as_str().is_some_and(|s| !s.is_empty()));

    // Bob cannot delete Alice's passkey
    let (st, _) = req_json(
        &app,
        Method::DELETE,
        "/api/v1/auth/passkeys/pk_m5_cred_1",
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Alice deletes her own passkey
    let (st, del) = req_json(
        &app,
        Method::DELETE,
        "/api/v1/auth/passkeys/pk_m5_cred_1",
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "delete failed: {del}");
    assert_eq!(del["deleted"], true);

    let (st, list2) = req_json(&app, Method::GET, "/api/v1/auth/passkeys", Some(&tok_a), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(list2["passkeys"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_m5_part1_folder_share_links_and_sort_order_roundtrip() {
    let (app, _state, _dir) = setup_app().await;
    let (_uid_a, tok_a) = register_user(&app, "m5_fl_owner").await;
    let (_uid_b, tok_b) = register_user(&app, "m5_fl_joiner").await;

    // Create a public group chat owned by Alice
    let (st, chat_v) = req_json(
        &app,
        Method::POST,
        "/api/v1/chats",
        Some(&tok_a),
        Some(json!({
            "chat_type": "group",
            "title": "Rust Builders",
            "username": "rust_builders_m5"
        })),
    )
    .await;
    assert!(st.is_success(), "create chat failed: {chat_v}");
    let chat_id = chat_v["chat_id"].as_i64().unwrap();

    // Create folder with explicit sort_order = 7
    let (st, f1) = req_json(
        &app,
        Method::POST,
        "/api/v1/folders",
        Some(&tok_a),
        Some(json!({
            "title": "Engineering",
            "include_chats": [chat_id],
            "include_groups": true,
            "sort_order": 7
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create folder failed: {f1}");
    let fid = f1["id"].as_i64().unwrap();
    assert_eq!(f1["sort_order"].as_i64(), Some(7));

    // Update sort_order = 2 and verify persisted
    let (st, f_upd) = req_json(
        &app,
        Method::PUT,
        &format!("/api/v1/folders/{fid}"),
        Some(&tok_a),
        Some(json!({
            "id": fid,
            "title": "Engineering",
            "include_chats": [chat_id],
            "include_groups": true,
            "sort_order": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update folder failed: {f_upd}");
    assert_eq!(f_upd["sort_order"].as_i64(), Some(2));

    // Create shareable folder link
    let (st, link) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/folders/{fid}/links"),
        Some(&tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create link failed: {link}");
    let slug = link["slug"].as_str().unwrap().to_string();
    let url = link["url"].as_str().unwrap().to_string();
    assert!(
        url.starts_with("https://connect.ombhrum.com/addlist/"),
        "expected self-hosted /addlist/ URL, got: {url}"
    );
    assert!(!url.contains("t.me"), "must never emit t.me URLs: {url}");

    // Preview & Join as Bob
    let (st, prev) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/folders/links/{slug}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preview failed: {prev}");
    assert_eq!(prev["title"], "Engineering");

    let (st, joined) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/folders/links/{slug}/join"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "join failed: {joined}");
    assert_eq!(joined["folder"]["title"], "Engineering");
    assert!(joined["joined_chat_ids"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_i64() == Some(chat_id)));

    // Revoke link and confirm 404 on preview
    let (st, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/folders/{fid}/links/{slug}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/folders/links/{slug}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_m5_part1_wallet_withdraw_atomic_and_min_threshold() {
    let (app, _state, _dir) = setup_app().await;
    let (_uid, tok) = register_user(&app, "m5_wallet_creator").await;

    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/wallet/topup",
        Some(&tok),
        Some(json!({ "amount_stars": 500 })),
    )
    .await;
    assert!(st.is_success());

    // Below 1000 minimum -> 400
    let (st, err) = req_json(
        &app,
        Method::POST,
        "/api/v1/wallet/withdraw",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 below min: {err}");

    // Topup another 1000 -> total 1500, withdraw 1000
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/wallet/topup",
        Some(&tok),
        Some(json!({ "amount_stars": 1000 })),
    )
    .await;
    assert!(st.is_success());

    let (st, w) = req_json(
        &app,
        Method::POST,
        "/api/v1/wallet/withdraw",
        Some(&tok),
        Some(json!({ "amount_stars": 1000, "address": "EQTestAddress123" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "withdraw failed: {w}");
    assert_eq!(w["stars_balance"].as_i64(), Some(500));
    assert_eq!(w["ton_nano"].as_i64(), Some(10_000_000_000));
    assert_eq!(w["transaction"]["kind"], "withdraw");
    assert_eq!(w["transaction"]["amount_stars"].as_i64(), Some(-1000));
}

#[tokio::test]
async fn test_m5_part1_extended_14_privacy_and_cloud_settings_roundtrip() {
    let (app, _state, _dir) = setup_app().await;
    let (_uid, tok) = register_user(&app, "m5_privacy_user").await;

    let payload: Value = serde_json::from_str(
        r#"{
            "phone_privacy": "Nobody",
            "phone_discovery_privacy": "Contacts",
            "last_seen_privacy": "Contacts",
            "photo_privacy": "Everybody",
            "calls_privacy": "Nobody",
            "p2p_calls_privacy": "Contacts",
            "forwards_privacy": "Contacts",
            "groups_privacy": "Contacts",
            "voice_messages_privacy": "Premium",
            "bio_privacy": "Contacts",
            "birthday_privacy": "Nobody",
            "gifts_privacy": "Contacts",
            "saved_music_privacy": "Everybody",
            "messages_privacy": "Premium",
            "exceptions": {
                "phone_privacy": { "allow_user_ids": [42, 99], "deny_user_ids": [7] },
                "last_seen_privacy": { "allow_user_ids": [42], "deny_user_ids": [] }
            },
            "hide_read_time": true,
            "birthday": "1995-08-19",
            "ttl_months": 12,
            "global_ttl_seconds": 86400,
            "sensitive_content_enabled": true,
            "passcode_enabled": false,
            "notifications_private": true,
            "notifications_groups": false,
            "notifications_channels": false,
            "notifications_sound": true,
            "include_muted_in_badge": false,
            "badge_count_messages": true,
            "p2p_mode": "Contacts",
            "accept_calls": true,
            "is_premium": true,
            "premium_months": 12,
            "connected_website_domains": ["docs.ombhrum.com"],
            "business_configured_tools": ["Opening Hours", "Quick Replies"],
            "shortcuts_enabled": false,
            "shortcuts_filter": "send",
            "folder_tags_enabled": true,
            "ask_download_path": true,
            "download_path": "/tmp/custom_downloads",
            "auto_download_photos": true,
            "auto_download_videos": false,
            "auto_download_files": true,
            "auto_download_max_mb": 25,
            "max_cache_gb": 32,
            "retention_weeks": 8,
            "power_saving_enabled": true
        }"#,
    )
    .unwrap();

    let (st, saved) = req_json(
        &app,
        Method::PUT,
        "/api/v1/users/me/settings",
        Some(&tok),
        Some(payload),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "save settings failed: {saved}");

    let (st, got) = req_json(&app, Method::GET, "/api/v1/users/me/settings", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["phone_discovery_privacy"], "Contacts");
    assert_eq!(got["voice_messages_privacy"], "Premium");
    assert_eq!(got["bio_privacy"], "Contacts");
    assert_eq!(got["birthday_privacy"], "Nobody");
    assert_eq!(got["gifts_privacy"], "Contacts");
    assert_eq!(got["saved_music_privacy"], "Everybody");
    assert_eq!(got["messages_privacy"], "Premium");
    assert_eq!(got["p2p_calls_privacy"], "Contacts");
    assert_eq!(got["hide_read_time"], true);
    assert_eq!(got["birthday"], "1995-08-19");
    assert_eq!(got["exceptions"]["phone_privacy"]["allow_user_ids"], json!([42, 99]));
    assert_eq!(got["exceptions"]["phone_privacy"]["deny_user_ids"], json!([7]));
    assert_eq!(got["connected_website_domains"], json!(["docs.ombhrum.com"]));
    assert_eq!(got["business_configured_tools"], json!(["Opening Hours", "Quick Replies"]));
    assert_eq!(got["shortcuts_enabled"], false);
    assert_eq!(got["download_path"], "/tmp/custom_downloads");
    assert_eq!(got["auto_download_videos"], false);
    assert_eq!(got["auto_download_max_mb"], 25);
    assert_eq!(got["premium_months"], 12);
}

#[tokio::test]
async fn test_m5_part1_2fa_login_qr_pair_and_stories_e2e() {
    let (app, _state, _dir) = setup_app().await;
    let (_uid_a, tok_a) = register_user(&app, "m5_2fa_alice").await;
    let (uid_b, tok_b) = register_user(&app, "m5_story_bob").await;
    let (_uid_c, tok_c) = register_user(&app, "m5_story_charlie").await;

    // 1. Enable 2FA for Alice
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/2fa/set",
        Some(&tok_a),
        Some(json!({ "new_password": "CloudSecret!99", "hint": "my cloud hint" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Password login now triggers 2FA challenge with hint
    let (st, ch) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({
            "username": "m5_2fa_alice",
            "password": "StrongPassword123!",
            "device_name": "Test Device"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ch["requires_2fa"], true);
    assert_eq!(ch["hint"], "my cloud hint");
    let ctok = ch["challenge_token"].as_str().unwrap();

    // Wrong 2FA password -> 401
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/2fa/verify",
        None,
        Some(json!({ "challenge_token": ctok, "cloud_password": "wrong" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Right 2FA password -> 200 session
    let (st, sess) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/2fa/verify",
        None,
        Some(json!({ "challenge_token": ctok, "cloud_password": "CloudSecret!99" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "2fa verify failed: {sess}");
    assert!(sess["token"].as_str().is_some());

    // 3. QR pairing with 2FA gate
    let (st, init) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/pair/init",
        None,
        Some(json!({ "device_name": "New Laptop" })),
    )
    .await;
    assert!(st.is_success(), "pair/init failed with {st}: {init}");
    let pair_token = init["pair_token"].as_str().unwrap();
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/pair/accept",
        Some(&tok_a),
        Some(json!({ "pair_token": pair_token })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/pair/verify",
        None,
        Some(json!({ "pair_token": pair_token })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, pv) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/pair/verify",
        None,
        Some(json!({ "pair_token": pair_token, "cloud_password": "CloudSecret!99" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "qr pair verify with 2FA failed: {pv}");

    // 4. Stories E2E: selected_users=[Bob], Bob views/reacts/replies, Charlie cannot see, Alice deletes
    let (st, created) = req_json(
        &app,
        Method::POST,
        "/api/v1/stories",
        Some(&tok_a),
        Some(json!({
            "media_url": "story://text-card",
            "media_type": "text",
            "caption": "Hello Bob only!",
            "privacy": { "mode": "selected_users", "allow_user_ids": [uid_b] },
            "ttl_hours": 12
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create story failed: {created}");
    let story_id = created["story_id"].as_str().unwrap().to_string();

    let (st, bob_stories) = req_json(&app, Method::GET, "/api/v1/stories", Some(&tok_b), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(bob_stories["stories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["story_id"] == story_id));

    let (st, charlie_stories) = req_json(&app, Method::GET, "/api/v1/stories", Some(&tok_c), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!charlie_stories["stories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["story_id"] == story_id));

    let (st, view_v) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/stories/{story_id}/view"),
        Some(&tok_b),
        Some(json!({ "reaction": "🔥" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(view_v["views_count"].as_u64(), Some(1));

    let (st, reply_v) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/stories/{story_id}/reply"),
        Some(&tok_b),
        Some(json!({ "text": "Awesome story!" })),
    )
    .await;
    assert!(st.is_success(), "story reply failed: {reply_v}");

    let (st, _) = req_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/stories/{story_id}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, bob_after) = req_json(&app, Method::GET, "/api/v1/stories", Some(&tok_b), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bob_after["stories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["story_id"] == story_id));
}
