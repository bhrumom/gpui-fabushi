//! Regression tests verifying Document and Audio caption persistence & text backfill
//! across `/api/v1/chats/:id/messages` send and history retrieval.

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use gpui_telegram_server::ServerConfig;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

fn test_router(dir: &TempDir) -> axum::Router {
    let mut cfg = ServerConfig::default();
    cfg.database_url = dir.path().join("att_caption.db").display().to_string();
    cfg.media_storage_path = dir.path().join("media").display().to_string();
    cfg.allow_deterministic_bot_fallback = true;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    build_router_with_state(state)
}

async fn req_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        b = b.header("Authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(val) = body {
        b.header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_vec(&val).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }));
    (status, json)
}

#[tokio::test]
async fn test_document_and_audio_caption_roundtrip_and_text_backfill() {
    let dir = TempDir::new().expect("tempdir");
    let app = test_router(&dir);

    // Register two users and create a direct chat.
    let (st1, u1) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": "alice_cap",
            "password": "Password123!",
            "first_name": "Alice",
            "device_name": "test"
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "{u1}");
    let tok1 = u1["token"].as_str().unwrap().to_string();

    let (st2, u2) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": "bob_cap",
            "password": "Password123!",
            "first_name": "Bob",
            "device_name": "test"
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "{u2}");
    let bob_id = u2["user_id"].as_i64().unwrap();

    let (st_chat, chat_val) = req_json(
        &app,
        Method::POST,
        "/api/v1/chats",
        Some(&tok1),
        Some(json!({
            "title": "Alice & Bob",
            "peer_user_id": bob_id
        })),
    )
    .await;
    assert!(
        st_chat == StatusCode::OK || st_chat == StatusCode::CREATED,
        "create chat failed ({st_chat}): {chat_val}"
    );
    let chat_id = chat_val["chat_id"]
        .as_i64()
        .or_else(|| chat_val["id"].as_i64())
        .expect("chat_id");

    // 1. Send Document with explicit caption inside content
    let (st_doc1, res_doc1) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{chat_id}/messages"),
        Some(&tok1),
        Some(json!({
            "text": "测试这个脚本",
            "content": {
                "type": "Document",
                "data": {
                    "file_id": "fid_doc_zip_1",
                    "file_name": "Ultra 0刀开通脚本.zip",
                    "mime_type": "application/zip",
                    "size_bytes": 230400,
                    "caption": "测试这个脚本"
                }
            }
        })),
    )
    .await;
    assert!(
        st_doc1 == StatusCode::OK || st_doc1 == StatusCode::CREATED,
        "send doc1 failed ({st_doc1}): {res_doc1}"
    );

    // 2. Send legacy Document without content.caption, only top-level text -> server backfills caption!
    let (st_doc2, res_doc2) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{chat_id}/messages"),
        Some(&tok1),
        Some(json!({
            "text": "老客户端附带说明文字",
            "content": {
                "type": "Document",
                "data": {
                    "file_id": "fid_doc_zip_2",
                    "file_name": "legacy.zip",
                    "mime_type": "application/zip",
                    "size_bytes": 1024
                }
            }
        })),
    )
    .await;
    assert!(
        st_doc2 == StatusCode::OK || st_doc2 == StatusCode::CREATED,
        "send doc2 failed ({st_doc2}): {res_doc2}"
    );

    // 3. Send Audio with caption
    let (st_aud, res_aud) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{chat_id}/messages"),
        Some(&tok1),
        Some(json!({
            "text": "会议录音请整理重点",
            "content": {
                "type": "Audio",
                "data": {
                    "file_id": "fid_audio_1",
                    "duration": 42,
                    "title": "sync.mp3",
                    "caption": "会议录音请整理重点"
                }
            }
        })),
    )
    .await;
    assert!(
        st_aud == StatusCode::OK || st_aud == StatusCode::CREATED,
        "send audio failed ({st_aud}): {res_aud}"
    );

    // Fetch history and verify all three messages preserved content.caption AND human-readable text
    let (st_hist, hist) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{chat_id}/messages?limit=20"),
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_hist, StatusCode::OK, "{hist}");
    let msgs = hist["messages"]
        .as_array()
        .or_else(|| hist.as_array())
        .expect("messages array");
    assert!(msgs.len() >= 3, "expected at least 3 messages: {hist}");

    let doc1 = msgs
        .iter()
        .find(|m| m["content"]["data"]["file_id"] == "fid_doc_zip_1")
        .expect("doc1 in history");
    assert_eq!(doc1["content"]["data"]["caption"], "测试这个脚本");
    assert!(
        doc1["text"]
            .as_str()
            .unwrap_or("")
            .contains("测试这个脚本")
    );

    let doc2 = msgs
        .iter()
        .find(|m| m["content"]["data"]["file_id"] == "fid_doc_zip_2")
        .expect("doc2 in history");
    assert_eq!(
        doc2["content"]["data"]["caption"],
        "老客户端附带说明文字",
        "server must backfill Document.caption from non-placeholder payload.text"
    );

    let aud = msgs
        .iter()
        .find(|m| m["content"]["data"]["file_id"] == "fid_audio_1")
        .expect("audio in history");
    assert_eq!(aud["content"]["data"]["caption"], "会议录音请整理重点");
    assert!(
        aud["text"]
            .as_str()
            .unwrap_or("")
            .contains("会议录音请整理重点")
    );
}

#[tokio::test]
async fn test_voice_transcript_roundtrip_and_top_level_backfill() {
    let dir = TempDir::new().expect("tempdir");
    let app = test_router(&dir);

    let (st1, u1) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": "alice_voice_tr",
            "password": "Password123!",
            "first_name": "Alice",
            "device_name": "test"
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "{u1}");
    let tok1 = u1["token"].as_str().unwrap().to_string();

    let (st2, u2) = req_json(
        &app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": "bob_voice_tr",
            "password": "Password123!",
            "first_name": "Bob",
            "device_name": "test"
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "{u2}");
    let bob_id = u2["user_id"].as_i64().unwrap();

    let (st_chat, chat_val) = req_json(
        &app,
        Method::POST,
        "/api/v1/chats",
        Some(&tok1),
        Some(json!({
            "title": "Voice Chat",
            "peer_user_id": bob_id
        })),
    )
    .await;
    assert!(st_chat == StatusCode::OK || st_chat == StatusCode::CREATED, "{chat_val}");
    let chat_id = chat_val["chat_id"]
        .as_i64()
        .or_else(|| chat_val["id"].as_i64())
        .expect("chat_id");

    // 1. Voice with explicit content.data.transcript
    let (st_v1, v1) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{chat_id}/messages"),
        Some(&tok1),
        Some(json!({
            "content": {
                "type": "Voice",
                "data": {
                    "file_id": "fid_voice_tr_1",
                    "duration_seconds": 4,
                    "waveform": [4, 16, 28, 12],
                    "mime_type": "audio/wav",
                    "size_bytes": 64000,
                    "transcript": "你好，帮我查一下今天天气"
                }
            }
        })),
    )
    .await;
    assert!(st_v1 == StatusCode::OK || st_v1 == StatusCode::CREATED, "{v1}");

    // 2. Voice with top-level transcript fallback
    let (st_v2, v2) = req_json(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{chat_id}/messages"),
        Some(&tok1),
        Some(json!({
            "transcript": "顶层字段语音转写",
            "content": {
                "type": "Voice",
                "data": {
                    "file_id": "fid_voice_tr_2",
                    "duration_seconds": 2,
                    "waveform": [8, 12],
                    "mime_type": "audio/wav",
                    "size_bytes": 32000
                }
            }
        })),
    )
    .await;
    assert!(st_v2 == StatusCode::OK || st_v2 == StatusCode::CREATED, "{v2}");

    let (st_hist, hist) = req_json(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{chat_id}/messages?limit=20"),
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_hist, StatusCode::OK, "{hist}");
    let msgs = hist["messages"]
        .as_array()
        .or_else(|| hist.as_array())
        .expect("messages array");

    let mv1 = msgs
        .iter()
        .find(|m| m["content"]["data"]["file_id"] == "fid_voice_tr_1")
        .expect("v1 in history");
    assert_eq!(mv1["content"]["data"]["transcript"], "你好，帮我查一下今天天气");
    assert!(
        mv1["text"]
            .as_str()
            .unwrap_or("")
            .contains("你好，帮我查一下今天天气")
    );

    let mv2 = msgs
        .iter()
        .find(|m| m["content"]["data"]["file_id"] == "fid_voice_tr_2")
        .expect("v2 in history");
    assert_eq!(mv2["content"]["data"]["transcript"], "顶层字段语音转写");
    assert!(
        mv2["text"]
            .as_str()
            .unwrap_or("")
            .contains("顶层字段语音转写")
    );
}

