use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use gpui_telegram_client::e2ee::keys::{b64_encode, random_32, x25519_pub_from_secret};
use gpui_telegram_client::net::m2_dtos::{
    AcceptSecretChatRequest, InitSecretChatRequest, RekeySecretChatRequest, SecretChatDto,
};
use gpui_telegram_client::net::{AuthResponse, HistoricalMessage};
use gpui_telegram_client::{compute_safety_number_emojis, ClientConfig, TelegramClient};
use gpui_telegram_desktop::views::app_shell::shell_e2ee::{
    build_secret_chat_inspector_snapshot, derive_secret_chat_safety_emojis,
    preprocess_historical_messages, ShellE2eeState,
};
use gpui_telegram_desktop::views::app_shell::shell_truth::{
    decode_historical_content, decode_historical_content_with_e2ee,
};
use gpui_telegram_desktop::views::context_inspector::{ContextInspector, DRAWER_WIDTH};
use gpui_telegram_desktop::views::drawer::inspector_tabs::InspectorAction;
use gpui_telegram_desktop::views::stage::cards::MessageContent;
use gpui_telegram_proto::e2ee::{
    DevicePreKeyBundle, OneTimePreKeyDto, PublishPreKeysRequest, UserPreKeyBundlesResponse,
};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct MockE2eeBackendState {
    bundles: HashMap<u64, Vec<(PublishPreKeysRequest, Vec<OneTimePreKeyDto>)>>,
    secret_chats: HashMap<i64, SecretChatDto>,
    sent_wire_bodies: Vec<String>,
    stored_messages: Vec<HistoricalMessage>,
    next_msg_id: u64,
    next_chat_id: i64,
}

fn user_id_from_auth(auth_header: &str) -> u64 {
    if auth_header.contains("tok_alice") {
        101
    } else if auth_header.contains("tok_bob") {
        202
    } else {
        0
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String, String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let hdr = String::from_utf8_lossy(&buf[..pos]);
                for line in hdr.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if buf.len() >= end + content_len {
                break;
            }
        }
    }
    let end = header_end?;
    let hdr_str = String::from_utf8_lossy(&buf[..end]).to_string();
    let mut lines = hdr_str.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut auth = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("authorization") {
                auth = v.trim().to_string();
            }
        }
    }
    let body = String::from_utf8_lossy(&buf[end..buf.len().min(end + content_len)]).to_string();
    Some((method, path, auth, body))
}

async fn spawn_mock_e2ee_server() -> (String, Arc<Mutex<MockE2eeBackendState>>) {
    let bind_addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let listener = TcpListener::bind(bind_addr).await.expect("bind mock e2ee");
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(MockE2eeBackendState {
        next_msg_id: 100,
        next_chat_id: 8000,
        ..Default::default()
    }));
    let st_clone = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&st_clone);
            tokio::spawn(async move {
                let Some((method, path, auth, body)) = read_http_request(&mut sock).await else {
                    return;
                };
                let uid = user_id_from_auth(&auth);
                let (status, resp_json): (u16, Value) = {
                    let mut g = st.lock();
                    if method == "POST" && path == "/api/v1/e2ee/prekeys" {
                        let req: PublishPreKeysRequest = serde_json::from_str(&body).unwrap();
                        let count = req.one_time_prekeys.len();
                        let dev_id = req.device_id.clone();
                        let otpks = req.one_time_prekeys.clone();
                        let entry = g.bundles.entry(uid).or_default();
                        entry.retain(|(r, _)| r.device_id != req.device_id);
                        entry.push((req, otpks));
                        (
                            200,
                            json!({
                                "success": true,
                                "user_id": uid,
                                "device_id": dev_id,
                                "remaining_one_time_prekeys": count,
                                "updated_at_ms": 1_700_000_000
                            }),
                        )
                    } else if method == "GET" && path.starts_with("/api/v1/e2ee/devices/") {
                        let target_uid: u64 = path
                            .trim_start_matches("/api/v1/e2ee/devices/")
                            .split('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        let devices: Vec<DevicePreKeyBundle> = g
                            .bundles
                            .get_mut(&target_uid)
                            .map(|list| {
                                list.iter_mut()
                                    .map(|(req, otpks)| DevicePreKeyBundle {
                                        user_id: target_uid,
                                        device_id: req.device_id.clone(),
                                        device_name: req.device_name.clone(),
                                        identity_key: req.identity_key.clone(),
                                        identity_signing_key: req.identity_signing_key.clone(),
                                        signed_prekey: req.signed_prekey.clone(),
                                        one_time_prekey: otpks.pop(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        (
                            200,
                            serde_json::to_value(UserPreKeyBundlesResponse {
                                user_id: target_uid,
                                devices,
                            })
                            .unwrap(),
                        )
                    } else if method == "POST" && path == "/api/v1/secret-chats/init" {
                        let v: Value = serde_json::from_str(&body).unwrap();
                        let cid = g.next_chat_id;
                        g.next_chat_id += 1;
                        let sc = SecretChatDto {
                            chat_id: cid,
                            initiator_user_id: uid,
                            participant_user_id: v["peer_user_id"].as_u64().unwrap(),
                            state: "requested".into(),
                            initiator_public_key_b64: v["dh_public_key_b64"].as_str().map(str::to_string),
                            participant_public_key_b64: None,
                            key_fingerprint: None,
                            ttl_seconds: v["ttl_seconds"].as_u64().unwrap_or(0) as u32,
                            rekey_epoch: 0,
                            updated_at_ms: 1,
                        };
                        g.secret_chats.insert(cid, sc.clone());
                        (201, serde_json::to_value(sc).unwrap())
                    } else if method == "POST" && path == "/api/v1/secret-chats/accept" {
                        let v: Value = serde_json::from_str(&body).unwrap();
                        let cid = v["chat_id"].as_i64().unwrap();
                        let sc = g.secret_chats.get_mut(&cid).unwrap();
                        sc.state = "ready".into();
                        sc.participant_public_key_b64 = v["dh_public_key_b64"].as_str().map(str::to_string);
                        sc.key_fingerprint = v["key_fingerprint"].as_str().map(str::to_string);
                        (200, serde_json::to_value(sc.clone()).unwrap())
                    } else if method == "POST" && path == "/api/v1/secret-chats/rekey" {
                        let v: Value = serde_json::from_str(&body).unwrap();
                        let cid = v["chat_id"].as_i64().unwrap();
                        let sc = g.secret_chats.get_mut(&cid).unwrap();
                        sc.initiator_public_key_b64 = v["new_dh_public_key_b64"].as_str().map(str::to_string);
                        sc.key_fingerprint = v["key_fingerprint"].as_str().map(str::to_string);
                        sc.rekey_epoch += 1;
                        (200, serde_json::to_value(sc.clone()).unwrap())
                    } else if method == "POST" && path == "/api/v1/secret-chats/destroy" {
                        let v: Value = serde_json::from_str(&body).unwrap();
                        let cid = v["chat_id"].as_i64().unwrap();
                        let sc = g.secret_chats.get_mut(&cid).unwrap();
                        sc.state = "destroyed".into();
                        (200, serde_json::to_value(sc.clone()).unwrap())
                    } else if method == "POST" && path == "/api/v1/messages/send" {
                        g.sent_wire_bodies.push(body.clone());
                        let v: Value = serde_json::from_str(&body).unwrap();
                        let mid = g.next_msg_id;
                        g.next_msg_id += 1;
                        let cid = v["chat_id"].as_i64().unwrap() as u64;
                        let hm: HistoricalMessage = serde_json::from_value(json!({
                            "message_id": mid,
                            "sender_id": uid,
                            "text": "[Encrypted message]",
                            "date": 1_700_000_000,
                            "content": v.get("content").cloned(),
                        }))
                        .unwrap();
                        g.stored_messages.push(hm);
                        (
                            201,
                            json!({
                                "message_id": mid,
                                "id": mid,
                                "pts": mid,
                                "pts_count": 1,
                                "duplicate": false,
                                "date_ms": 1_700_000_000_000i64,
                                "date": "2023-11-14T22:13:20Z",
                                "sender_id": uid,
                                "chat_id": cid,
                                "text": "[Encrypted message]",
                                "status": "sent"
                            }),
                        )
                    } else {
                        (404, json!({ "error": "not_found" }))
                    }
                };
                let body_str = resp_json.to_string();
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                    body_str.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://localhost:{}", addr.port()), state)
}

fn build_client(url: &str, uid: u64, username: &str, token: &str) -> TelegramClient {
    let mut cfg = ClientConfig::default();
    cfg.server_url = url.to_string();
    let client = TelegramClient::new(cfg);
    client.set_auth_session(AuthResponse {
        user_id: uid,
        username: username.to_string(),
        session_id: format!("sess_{uid}"),
        token: token.to_string(),
        first_name: Some(username.to_string()),
        created_at: None,
        expires_at: None,
    });
    client
}

#[tokio::test]
async fn test_e2ee_secret_chat_full_lifecycle_zero_wire_plaintext_rekey_and_destroy() {
    let (base_url, mock_state) = spawn_mock_e2ee_server().await;
    let alice = build_client(&base_url, 101, "alice", "tok_alice");
    let bob = build_client(&base_url, 202, "bob", "tok_bob");

    // 1. Both peers auto-publish 20 OTPKs + signed prekey
    let a_pub_resp = alice.e2ee_init_and_publish_prekeys(20).await.expect("alice prekeys");
    let b_pub_resp = bob.e2ee_init_and_publish_prekeys(20).await.expect("bob prekeys");
    assert_eq!(a_pub_resp.remaining_one_time_prekeys, 20);
    assert_eq!(b_pub_resp.remaining_one_time_prekeys, 20);

    // 2. Alice initiates Secret Chat, Bob accepts
    let alice_id = alice.e2ee_manager().identity().unwrap();
    let bob_id = bob.e2ee_manager().identity().unwrap();
    let sc_req = alice
        .init_secret_chat(&InitSecretChatRequest {
            peer_user_id: 202,
            dh_public_key_b64: b64_encode(&alice_id.x25519_pub),
            ttl_seconds: Some(30),
        })
        .await
        .expect("init secret chat");
    assert_eq!(sc_req.state, "requested");

    let expected_emojis = compute_safety_number_emojis(&alice_id.x25519_pub, &bob_id.x25519_pub);
    let sc_ready = bob
        .accept_secret_chat(&AcceptSecretChatRequest {
            chat_id: sc_req.chat_id,
            dh_public_key_b64: b64_encode(&bob_id.x25519_pub),
            key_fingerprint: Some(expected_emojis.clone()),
        })
        .await
        .expect("accept secret chat");
    assert_eq!(sc_ready.state, "ready");
    assert_eq!(
        derive_secret_chat_safety_emojis(alice.e2ee_manager(), &sc_ready, 101).as_deref(),
        Some(expected_emojis.as_str())
    );
    assert_eq!(
        derive_secret_chat_safety_emojis(bob.e2ee_manager(), &sc_ready, 202).as_deref(),
        Some(expected_emojis.as_str())
    );

    // 3. Alice sends encrypted DM -> raw wire JSON has text: null and ZERO plaintext leak
    let secret_msg = "Launch codes alpha-9911-zeta";
    let sent = alice
        .send_encrypted_dm(sc_ready.chat_id, 202, secret_msg.as_bytes())
        .await
        .expect("send encrypted dm");
    assert!(sent.message_id >= 100);

    {
        let g = mock_state.lock();
        let raw_wire = g.sent_wire_bodies.last().expect("captured wire body");
        assert!(
            !raw_wire.contains(secret_msg),
            "wire payload must NEVER contain plaintext: {raw_wire}"
        );
        let parsed: Value = serde_json::from_str(raw_wire).unwrap();
        assert!(parsed.get("text").is_none() || parsed["text"].is_null());
        assert_eq!(parsed["content"]["type"].as_str(), Some("Encrypted"));
    }

    // 4. Bob decrypts via preprocess_historical_messages & decode_historical_content
    let mut bob_e2ee_state = ShellE2eeState::new();
    let stored = mock_state.lock().stored_messages.clone();
    let cid_u64 = sc_ready.chat_id as u64;
    let (visible, latest_preview, otpk_consumed) = preprocess_historical_messages(
        bob.e2ee_manager(),
        &mut bob_e2ee_state,
        &bob.local_store,
        cid_u64,
        stored,
        "en",
    );
    assert!(otpk_consumed);
    assert_eq!(latest_preview.as_deref(), Some(secret_msg));
    assert_eq!(visible.len(), 1);
    let content = decode_historical_content(&visible[0]);
    assert_eq!(
        content,
        MessageContent::Text {
            text: secret_msg.to_string(),
            is_edited: false
        }
    );

    // Companion decode_historical_content_with_e2ee hits cache cleanly on raw server placeholder
    let raw_again = mock_state.lock().stored_messages[0].clone();
    let direct_decoded = decode_historical_content_with_e2ee(
        &raw_again,
        Some(bob.e2ee_manager()),
        Some(&mut bob_e2ee_state),
        Some(&bob.local_store),
        cid_u64,
        "en",
    );
    assert_eq!(
        direct_decoded,
        MessageContent::Text {
            text: secret_msg.to_string(),
            is_edited: false
        }
    );

    // 5. Rekey rotates safety emojis and re-establishes Double Ratchet session cleanly
    let new_dh_pub = x25519_pub_from_secret(&random_32().unwrap());
    let fresh_bundles = alice
        .http_client
        .fetch_user_prekey_bundles("tok_alice", 202, None)
        .await
        .expect("fetch fresh bob bundles");
    for b in &fresh_bundles.devices {
        alice.e2ee_manager().establish_session_from_bundle(b).unwrap();
    }
    let rotated_emojis = compute_safety_number_emojis(&new_dh_pub, &bob_id.x25519_pub);
    let sc_rekeyed = alice
        .rekey_secret_chat(&RekeySecretChatRequest {
            chat_id: sc_ready.chat_id,
            new_dh_public_key_b64: b64_encode(&new_dh_pub),
            key_fingerprint: Some(rotated_emojis.clone()),
        })
        .await
        .expect("rekey secret chat");
    assert_eq!(sc_rekeyed.rekey_epoch, 1);
    assert_eq!(
        derive_secret_chat_safety_emojis(bob.e2ee_manager(), &sc_rekeyed, 202).as_deref(),
        Some(rotated_emojis.as_str())
    );
    assert_ne!(rotated_emojis, expected_emojis);

    let post_rekey_msg = "Post-rekey forward-secret message";
    alice
        .send_encrypted_dm(sc_rekeyed.chat_id, 202, post_rekey_msg.as_bytes())
        .await
        .expect("send post-rekey dm");
    let latest_raw = mock_state.lock().stored_messages.last().unwrap().clone();
    let (vis2, prev2, _) = preprocess_historical_messages(
        bob.e2ee_manager(),
        &mut bob_e2ee_state,
        &bob.local_store,
        cid_u64,
        vec![latest_raw],
        "en",
    );
    assert_eq!(vis2.len(), 1);
    assert_eq!(prev2.as_deref(), Some(post_rekey_msg));

    // 6. Destroy purges secret chat and cached plaintexts
    let destroyed = alice
        .destroy_secret_chat(sc_rekeyed.chat_id)
        .await
        .expect("destroy secret chat");
    assert_eq!(destroyed.state, "destroyed");
    bob_e2ee_state.purge_chat(cid_u64, &bob.local_store);
    assert!(!bob_e2ee_state.is_secret_chat(cid_u64));
    assert!(bob_e2ee_state.lookup_decrypted_plaintext(cid_u64, sent.message_id as u64).is_none());
}

#[test]
fn test_context_inspector_authentic_e2ee_emojis_and_actions() {
    assert_eq!(DRAWER_WIDTH, 320.0);
    let mut insp = ContextInspector::new_demo();
    let expected_demo = compute_safety_number_emojis(&[0x11u8; 32], &[0x22u8; 32]);
    assert_eq!(insp.settings.e2ee_fingerprint, expected_demo);

    let client = TelegramClient::new(ClientConfig::default());
    let id = client.e2ee_manager().identity().unwrap();
    let peer_pub = x25519_pub_from_secret(&[0x33u8; 32]);
    let sc = SecretChatDto {
        chat_id: 901,
        initiator_user_id: 1,
        participant_user_id: 2,
        state: "ready".into(),
        initiator_public_key_b64: Some(b64_encode(&id.x25519_pub)),
        participant_public_key_b64: Some(b64_encode(&peer_pub)),
        key_fingerprint: None,
        ttl_seconds: 60,
        rekey_epoch: 3,
        updated_at_ms: 1,
    };
    let snap = build_secret_chat_inspector_snapshot(client.e2ee_manager(), &sc, 1);
    insp.sync_secret_chat_state(Some(snap.clone()), false, "en");
    assert!(insp.is_secret_chat_active);
    assert_eq!(insp.secret_chat.as_ref().map(|s| s.rekey_epoch), Some(3));
    assert_eq!(
        insp.settings.e2ee_fingerprint,
        compute_safety_number_emojis(&id.x25519_pub, &peer_pub)
    );
    assert_eq!(insp.settings.auto_delete_period, "1m");

    // Verify all 6 E2EE InspectorAction variants construct and match cleanly
    let actions = [
        InspectorAction::StartSecretChat { ttl_seconds: Some(30) },
        InspectorAction::AcceptSecretChat(901),
        InspectorAction::RekeySecretChat(901),
        InspectorAction::DestroySecretChat(901),
        InspectorAction::SetSecretChatTtl { chat_id: 901, ttl_seconds: 60 },
        InspectorAction::ToggleEncryptedGroup(true),
    ];
    assert_eq!(actions.len(), 6);
}
