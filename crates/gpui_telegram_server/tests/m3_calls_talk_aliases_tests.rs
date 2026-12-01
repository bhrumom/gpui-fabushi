use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use base64::Engine as _;
use gpui_telegram_core::types::UserId;
use gpui_telegram_media::media::audio::wav::encode_wav_i16;
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_server::{build_router_with_state, server::AppState, ServerConfig};
use serde_json::{json, Value};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

fn open_server(tmp: &TempDir) -> (Arc<AppState>, Router) {
    let cfg = ServerConfig {
        database_url: tmp.path().join("m3_calls.db").to_string_lossy().into_owned(),
        media_storage_path: tmp.path().join("cas").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let state = Arc::new(AppState::try_new(cfg).expect("open server state"));
    let app = build_router_with_state(state.clone());
    (state, app)
}

async fn api(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

async fn register_user(app: &Router, uname: &str) -> (u64, String) {
    let (st, v) = api(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": uname,
            "password": "Password!1",
            "first_name": uname
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register {uname} failed: {v}");
    (
        v["user_id"].as_u64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn test_calls_accept_decline_hangup_aliases_and_ws_broadcast() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, app) = open_server(&tmp);

    let (alice_id, alice_tok) = register_user(&app, "m3_call_alice").await;
    let (bob_id, bob_tok) = register_user(&app, "m3_call_bob").await;
    let (_charlie_id, charlie_tok) = register_user(&app, "m3_call_charlie").await;

    let (alice_tx, mut alice_rx) = tokio::sync::mpsc::unbounded_channel();
    let (bob_tx, mut bob_rx) = tokio::sync::mpsc::unbounded_channel();
    state.gateway_hub.register(UserId(alice_id), alice_tx);
    state.gateway_hub.register(UserId(bob_id), bob_tx);

    // 1. Alice invites Bob
    let (st, inv) = api(
        &app,
        Method::POST,
        "/api/v1/calls/invite",
        Some(&alice_tok),
        Some(json!({ "callee_id": bob_id, "is_video": false })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "invite failed: {inv}");
    let call_id = inv["call_id"].as_str().unwrap().to_string();

    // Drain initial ringing broadcasts
    let _ = alice_rx.try_recv();
    let _ = bob_rx.try_recv();

    // 2. Charlie (non-participant) cannot accept
    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/calls/accept",
        Some(&charlie_tok),
        Some(json!({ "call_id": call_id })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 3. Bob accepts -> 200 OK CallRecordDto & Alice receives CallUpdated("accept")
    let (st, accepted) = api(
        &app,
        Method::POST,
        "/api/v1/calls/accept",
        Some(&bob_tok),
        Some(json!({ "call_id": call_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "accept failed: {accepted}");
    assert_eq!(accepted["call_id"].as_str(), Some(call_id.as_str()));
    assert_eq!(accepted["state"].as_str(), Some("active"));
    let ev = alice_rx.try_recv().expect("caller should get CallUpdated on accept");
    match ev {
        WsServerFrame::Update(UpdateEvent::CallUpdated { call_id: cid, state: s, signal }) => {
            assert_eq!(cid, call_id);
            assert_eq!(s, "active");
            assert_eq!(signal.as_ref().map(|x| x.signal_type.as_str()), Some("accept"));
        }
        other => panic!("unexpected ws frame: {other:?}"),
    }

    // 4. Alice hangs up -> 200 OK & Bob receives CallUpdated("hangup")
    let (st, hung) = api(
        &app,
        Method::POST,
        "/api/v1/calls/hangup",
        Some(&alice_tok),
        Some(json!({ "call_id": call_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "hangup failed: {hung}");
    assert_eq!(hung["state"].as_str(), Some("ended"));
    let ev2 = bob_rx.try_recv().expect("callee should get CallUpdated on hangup");
    assert!(matches!(
        ev2,
        WsServerFrame::Update(UpdateEvent::CallUpdated { state: ref s, .. }) if s == "ended"
    ));

    // 5. Second invite declined by Bob -> 200 OK ended
    let (st, inv2) = api(
        &app,
        Method::POST,
        "/api/v1/calls/invite",
        Some(&alice_tok),
        Some(json!({ "callee_id": bob_id, "is_video": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let call_id_2 = inv2["call_id"].as_str().unwrap().to_string();
    let (st, declined) = api(
        &app,
        Method::POST,
        "/api/v1/calls/decline",
        Some(&bob_tok),
        Some(json!({ "call_id": call_id_2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "decline failed: {declined}");
    assert_eq!(declined["state"].as_str(), Some("ended"));
}

#[tokio::test]
async fn test_hermes_talk_turn_barge_in_and_audio_wav_tts_synthesis() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (_state, app) = open_server(&tmp);
    let (_uid, tok) = register_user(&app, "m3_talk_user").await;

    // 1. Empty transcript without barge_in or audio still returns 400
    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/talk/turn",
        Some(&tok),
        Some(json!({ "transcript": "" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. Barge-in with empty transcript succeeds cleanly (200 OK -> listening)
    let (st, barge) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/talk/turn",
        Some(&tok),
        Some(json!({ "transcript": "", "barge_in": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "barge-in failed: {barge}");
    assert_eq!(barge["state"].as_str(), Some("listening"));
    let session_id = barge["session_id"].as_str().unwrap().to_string();

    // 3. Spoken RIFF/WAV audio turn with empty transcript returns 200 OK + real RIFF/WAV TTS
    let pcm: Vec<i16> = (0..1600)
        .map(|i| ((i as f32 * 0.1).sin() * 6000.0) as i16)
        .collect();
    let wav = encode_wav_i16(&pcm, 16_000, 1).expect("encode wav");
    let wav_b64 = base64::engine::general_purpose::STANDARD.encode(&wav);

    let (st, turn) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/talk/turn",
        Some(&tok),
        Some(json!({
            "session_id": session_id,
            "transcript": "",
            "audio_wav_b64": wav_b64,
            "sample_rate": 16000,
            "duration_ms": 100
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "audio wav talk turn failed: {turn}");
    assert_eq!(turn["state"].as_str(), Some("speaking"));
    assert!(turn["transcript"].as_str().unwrap_or("").contains("Spoken audio input"));
    let tts_b64 = turn["tts_audio_wav_b64"]
        .as_str()
        .expect("tts_audio_wav_b64 must be present");
    let tts_wav = base64::engine::general_purpose::STANDARD
        .decode(tts_b64)
        .expect("valid base64 tts wav");
    assert!(tts_wav.len() > 44);
    assert_eq!(&tts_wav[0..4], b"RIFF");
    assert_eq!(&tts_wav[8..12], b"WAVE");
    assert_eq!(turn["tts_sample_rate"].as_u64(), Some(16_000));
    assert!(turn["tts_duration_ms"].as_u64().unwrap_or(0) > 0);
}
