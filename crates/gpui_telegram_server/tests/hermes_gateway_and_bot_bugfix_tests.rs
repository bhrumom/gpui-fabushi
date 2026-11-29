use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use gpui_telegram_server::{build_router_with_state, server::AppState, ServerConfig};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tower::ServiceExt;
use uuid::Uuid;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_durable(dir: &TempDirGuard) -> (Arc<AppState>, Router) {
    let cfg = ServerConfig {
        database_url: dir.0.join("hermes_server.db").to_string_lossy().into_owned(),
        media_storage_path: dir.0.join("cas").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let state = Arc::new(AppState::try_new(cfg).unwrap());
    let app = build_router_with_state(state.clone());
    (state, app)
}

async fn api_raw(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    accept: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(a) = accept {
        b = b.header(header::ACCEPT, a);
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
    (st, String::from_utf8_lossy(&bytes).into_owned())
}

async fn api(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (st, raw) = api_raw(app, method, uri, token, None, body).await;
    (st, serde_json::from_str(&raw).unwrap_or(Value::Null))
}

async fn reg(app: &Router, uname: &str) -> (u64, String) {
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
    assert_eq!(st, StatusCode::CREATED);
    (
        v["user_id"].as_u64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

async fn poll_chat_messages_until(
    app: &Router,
    token: &str,
    chat_id: i64,
    min_count: usize,
) -> Vec<Value> {
    let uri = format!("/api/v1/chats/{chat_id}/messages");
    for _ in 0..80 {
        let (st, v) = api(app, Method::GET, &uri, Some(token), None).await;
        assert_eq!(st, StatusCode::OK);
        let msgs = v["messages"].as_array().cloned().unwrap_or_default();
        if msgs.len() >= min_count {
            return msgs;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (_, v) = api(app, Method::GET, &uri, Some(token), None).await;
    v["messages"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn test_custom_ai_bot_creation_single_reply_slash_commands_and_call_invite() {
    let dir = TempDirGuard::new("hermes_bot_bugfix");
    let (_state, app) = open_durable(&dir);
    let (_uid, tok) = reg(&app, "alice_bot_user").await;

    // 1. Create custom AI bot via /api/v1/contacts/add
    let (st, created_bot) = api(
        &app,
        Method::POST,
        "/api/v1/contacts/add",
        Some(&tok),
        Some(json!({
            "first_name": "Kestrel Quant",
            "username": "kestrel_quant_bot",
            "is_bot": true,
            "persona": "Quantitative Rust architecture strategist",
            "system_prompt": "You are Kestrel Quant, focused exclusively on Rust architecture.",
            "model": "hermes-local-v1",
            "welcome_message": "Kestrel Quant online and ready."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(created_bot["chat_type"], 4);
    assert_eq!(created_bot["is_bot"], true);
    assert_eq!(created_bot["username"], "kestrel_quant_bot");
    assert_eq!(
        created_bot["persona"],
        "Quantitative Rust architecture strategist"
    );

    let bot_uid = created_bot["user_id"].as_u64().unwrap();
    let bot_chat_id = created_bot["chat_id"].as_i64().unwrap();

    // Chat list & detail report chat_type=4, is_bot=true, custom persona (NOT "大乘 AI 助手")
    let (st, chats_list) = api(&app, Method::GET, "/api/v1/chats", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let bot_chat = chats_list["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(bot_chat_id))
        .expect("custom bot chat present in list");
    assert_eq!(bot_chat["chat_type"], 4);
    assert_eq!(bot_chat["is_bot"], true);
    assert_eq!(bot_chat["peer_user_id"], bot_uid);
    let bio = bot_chat["peer_bio"].as_str().unwrap_or("");
    assert!(bio.contains("Quantitative Rust architecture strategist"));
    assert!(!bio.contains("大乘 AI 助手"));

    let (st, chat_detail) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{bot_chat_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chat_detail["chat_type"], 4);
    assert_eq!(chat_detail["is_bot"], true);
    assert_eq!(chat_detail["peer_username"], "kestrel_quant_bot");

    // Resolve peer details by @username
    let (st, resolved) = api(
        &app,
        Method::GET,
        "/api/v1/peers/resolve?username=kestrel_quant_bot",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(resolved["kind"], "user");
    assert_eq!(resolved["user"]["is_bot"], true);
    assert_eq!(resolved["user"]["username"], "kestrel_quant_bot");

    // Per-bot SOUL KV returns custom persona
    let (st, bot_soul) = api(
        &app,
        Method::GET,
        &format!("/api/v1/hermes/soul?bot_id={bot_uid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bot_soul["persona_name"]
        .as_str()
        .unwrap_or("")
        .contains("大乘 AI 助手"));

    // 2. Sending "你好" triggers single authoritative bot reply (welcome + "你好" + 1 reply = 3 msgs)
    let (st, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/messages"),
        Some(&tok),
        Some(json!({ "text": "你好", "client_nonce": 101 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let msgs = poll_chat_messages_until(&app, &tok, bot_chat_id, 3).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let (_, recheck) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{bot_chat_id}/messages"),
        Some(&tok),
        None,
    )
    .await;
    let recheck_msgs = recheck["messages"].as_array().unwrap();
    assert_eq!(
        recheck_msgs.len(),
        3,
        "Expected welcome + user '你好' + single authoritative reply, got {:?}",
        recheck_msgs
    );
    let reply = &msgs[2];
    assert_eq!(reply["is_bot_sender"], true);
    assert_eq!(reply["sender_id"], bot_uid);
    assert_eq!(reply["sender_name"], "Kestrel Quant");
    assert!(!reply["text"].as_str().unwrap_or("").is_empty());
    assert!(!reply["text"].as_str().unwrap_or("").contains("大乘 AI 助手"));

    // Follow-up message with voice hint triggers inline Talk Mode keyboard & preserves history
    let (st, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/messages"),
        Some(&tok),
        Some(json!({ "text": "Let's test voice talk mode", "client_nonce": 102 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let msgs2 = poll_chat_messages_until(&app, &tok, bot_chat_id, 5).await;
    assert_eq!(msgs2.len(), 5);
    assert!(
        msgs2[4]["inline_keyboard"].is_array() || msgs2[4]["bot_keyboard"].is_array(),
        "Expected inline keyboard buttons on bot reply: {:?}",
        msgs2[4]
    );

    // Verify slash command execution in bot chat persists reply + buttons
    let (st, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/messages"),
        Some(&tok),
        Some(json!({ "text": "/help", "client_nonce": 103 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let msgs3 = poll_chat_messages_until(&app, &tok, bot_chat_id, 7).await;
    assert_eq!(msgs3.len(), 7);
    assert_eq!(msgs3[6]["is_bot_sender"], true);

    // Persistent conversation history inside Hermes SQLite store
    let (st, sessions_val) = api(
        &app,
        Method::GET,
        &format!("/api/v1/hermes/sessions?chat_id={bot_chat_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sessions = sessions_val["sessions"].as_array().unwrap();
    assert!(!sessions.is_empty());
    let sid = sessions[0]["session_id"].as_str().unwrap().to_string();
    let (st, session_detail) = api(
        &app,
        Method::GET,
        &format!("/api/v1/hermes/sessions/{sid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(session_detail["messages"].as_array().unwrap().len() >= 2);

    // Idempotent /api/v1/chats/{chat_id}/agent-runs
    let (st, run1) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/agent-runs"),
        Some(&tok),
        Some(json!({
            "prompt": "/soul",
            "bot_id": bot_uid,
            "idempotency_key": "idem_run_1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, run2) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/agent-runs"),
        Some(&tok),
        Some(json!({
            "prompt": "/soul",
            "bot_id": bot_uid,
            "idempotency_key": "idem_run_1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(run1["turn_id"], run2["turn_id"]);

    // 3. POST /api/v1/calls/invite targeting AI bot by peer user_id AND by chat_id succeeds 201 mode="ai_talk"
    let (st, call_by_uid) = api(
        &app,
        Method::POST,
        "/api/v1/calls/invite",
        Some(&tok),
        Some(json!({
            "callee_id": bot_uid,
            "is_video": false,
            "chat_id": bot_chat_id
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(call_by_uid["mode"], "ai_talk");
    assert_eq!(call_by_uid["is_bot"], true);
    assert_eq!(call_by_uid["state"], "active");
    assert!(!call_by_uid["talk_session_id"]
        .as_str()
        .unwrap_or("")
        .is_empty());

    let (st, call_by_chat_id) = api(
        &app,
        Method::POST,
        "/api/v1/calls/invite",
        Some(&tok),
        Some(json!({
            "callee_id": bot_chat_id as u64,
            "is_video": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(call_by_chat_id["mode"], "ai_talk");
    assert_eq!(call_by_chat_id["is_bot"], true);
    assert_eq!(call_by_chat_id["callee_id"], bot_uid);

    let (st, missing_call) = api(
        &app,
        Method::POST,
        "/api/v1/calls/invite",
        Some(&tok),
        Some(json!({ "callee_id": 9_888_777_666u64, "is_video": false })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(missing_call["error"], "user_not_found");
}

#[tokio::test]
async fn test_hermes_gateway_http_routes_openai_compat_and_acp_rpc() {
    let dir = TempDirGuard::new("hermes_gateway_routes");
    let (state, app) = open_durable(&dir);
    let (_uid, tok) = reg(&app, "alice_gateway").await;

    // Status & Commands
    let (st, status_json) = api(&app, Method::GET, "/api/v1/hermes/status", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_json["healthy"], true);
    assert_eq!(status_json["engine"], "fabushi-agent");
    assert!(status_json["toolsets_count"].as_u64().unwrap() >= 28);
    assert!(status_json["tools_count"].as_u64().unwrap() >= 40);

    let (st, cmds_json) = api(&app, Method::GET, "/api/v1/hermes/commands", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(cmds_json["commands"].as_array().unwrap().len() >= 50);

    // Direct slash command runner (/help, /memory, /soul, /kanban, /cron)
    for cmd in [
        "/help",
        "/memory add Always keep debug=0 in Cargo.toml",
        "/soul",
        "/kanban list",
        "/cron list",
    ] {
        let (st, out) = api(
            &app,
            Method::POST,
            "/api/v1/hermes/command",
            Some(&tok),
            Some(json!({ "command": cmd })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(out["handled"], true);
        assert!(!out["output"].as_str().unwrap_or("").is_empty());
    }

    // Turns + Events (JSON and SSE)
    let (st, turn) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/turns",
        Some(&tok),
        Some(json!({
            "prompt": "Summarize workspace status",
            "session_id": "gw_sess_1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let turn_id = turn["turn_id"].as_str().unwrap();
    let sess_id = turn["session_id"].as_str().unwrap();
    assert!(!turn["response"].as_str().unwrap_or("").is_empty());

    let (st, evs) = api(
        &app,
        Method::GET,
        &format!("/api/v1/hermes/turns/{turn_id}/events"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!evs["events"].as_array().unwrap().is_empty());

    let (st, sse_body) = api_raw(
        &app,
        Method::GET,
        &format!("/api/v1/hermes/turns/{turn_id}/events?stream=true"),
        Some(&tok),
        Some("text/event-stream"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sse_body.contains("data: [DONE]"));

    // Sessions: list, search, branch, compress, undo, export
    let (st, search) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/sessions/search",
        Some(&tok),
        Some(json!({ "query": "workspace" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!search["hits"].as_array().unwrap().is_empty());

    let (st, branch) = api(
        &app,
        Method::POST,
        &format!("/api/v1/hermes/sessions/{sess_id}/branch"),
        Some(&tok),
        Some(json!({ "branch_name": "alt-branch" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(branch["parent_session_id"], sess_id);

    let (st, comp) = api(
        &app,
        Method::POST,
        &format!("/api/v1/hermes/sessions/{sess_id}/compress"),
        Some(&tok),
        Some(json!({ "focus": "decisions" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(comp["compressed"], true);

    let (st, exp) = api(
        &app,
        Method::POST,
        &format!("/api/v1/hermes/sessions/{sess_id}/export"),
        Some(&tok),
        Some(json!({ "format": "sharegpt", "redact": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!exp["content"].as_str().unwrap_or("").is_empty());
    assert_eq!(exp["format"], "sharegpt");

    let (st, undo_res) = api(
        &app,
        Method::POST,
        &format!("/api/v1/hermes/sessions/{sess_id}/undo"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(undo_res.get("removed_messages").is_some());

    // Memory GET/PUT/action + Soul GET/PUT + Honcho GET/POST
    let (st, _) = api(
        &app,
        Method::PUT,
        "/api/v1/hermes/memory",
        Some(&tok),
        Some(json!({
            "memory_markdown": "Lean dev builds",
            "user_markdown": "Concise Rust style"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, mem_after) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/memory/action",
        Some(&tok),
        Some(json!({ "action": "add", "scope": "memory", "content": "Zero stale target artifacts" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(mem_after["memory_markdown"]
        .as_str()
        .unwrap()
        .contains("Zero stale target artifacts"));

    let (st, soul_put) = api(
        &app,
        Method::PUT,
        "/api/v1/hermes/soul",
        Some(&tok),
        Some(json!({
            "persona_name": "Hermes Architect",
            "content": "# Hermes Architect\nPure Rust multi-agent engineer."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(soul_put["persona_name"], "Hermes Architect");

    let (st, honcho) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/honcho",
        Some(&tok),
        Some(json!({
            "peer_name": "alice",
            "note": "Values fast local SQLite WAL indexing",
            "query": "What storage does alice value?"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!honcho["profile_summary"].as_str().unwrap_or("").is_empty());

    // Skills CRUD + Approve
    let (st, skill_created) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/skills",
        Some(&tok),
        Some(json!({
            "name": "wal-hygiene",
            "description": "Checks SQLite WAL checkpoints",
            "content": "Run PRAGMA wal_checkpoint(TRUNCATE).",
            "trusted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(skill_created["name"], "wal-hygiene");

    let (st, _) = api(
        &app,
        Method::PATCH,
        "/api/v1/hermes/skills/wal-hygiene",
        Some(&tok),
        Some(json!({ "old_text": "TRUNCATE", "new_text": "PASSIVE" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, skill_got) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/skills/wal-hygiene",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(skill_got["content"].as_str().unwrap().contains("PASSIVE"));

    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/skills/wal-hygiene/approve",
        Some(&tok),
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = api(
        &app,
        Method::DELETE,
        "/api/v1/hermes/skills/wal-hygiene",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Toolsets + Approvals + Cron + Heartbeat + Kanban + Providers + Usage + Rollback + Terminal + Talk
    let (st, ts) = api(&app, Method::GET, "/api/v1/hermes/toolsets", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(ts["toolsets"].as_array().unwrap().len() >= 28);
    // Non-admin user cannot mutate global toolsets without admin privileges (C2-02)
    let (st_forbidden, _) = api(
        &app,
        Method::PUT,
        "/api/v1/hermes/toolsets",
        Some(&tok),
        Some(json!({ "toolset": "web", "enabled": false })),
    )
    .await;
    assert_eq!(st_forbidden, StatusCode::FORBIDDEN);
    // Elevate user to server admin (is_support=1) and confirm global toolset mutation succeeds
    let uid_i64 = _uid as i64;
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute("UPDATE users SET is_support = 1 WHERE user_id = ?1", [uid_i64])
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            Ok(())
        })
        .unwrap();
    let (st, _) = api(
        &app,
        Method::PUT,
        "/api/v1/hermes/toolsets",
        Some(&tok),
        Some(json!({ "toolset": "web", "enabled": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let apr = state
        .fabushi_core()
        .store()
        .enqueue_approval(
            gpui_telegram_agent::hermes::state_db::CreateApprovalRequest {
                id: None,
                session_id: sess_id.to_string(),
                command: "rm -rf /tmp/staging".into(),
                risk_level: "dangerous".into(),
                pattern_name: "recursive_rm".into(),
            },
        )
        .unwrap();
    let (st, aprs) = api(&app, Method::GET, "/api/v1/hermes/approvals", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!aprs["approvals"].as_array().unwrap().is_empty());
    let (st, dec) = api(
        &app,
        Method::POST,
        &format!("/api/v1/hermes/approvals/{}/decide", apr.id),
        Some(&tok),
        Some(json!({ "decision": "deny", "reason": "unsafe" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dec["status"], "denied");

    let (st, cron) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/cron",
        Some(&tok),
        Some(json!({
            "name": "Daily Digest",
            "schedule": "0 9 * * *",
            "prompt": "Report open cards",
            "enabled": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_id = cron["job_id"].as_str().unwrap();
    let (st, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/hermes/cron/{job_id}/run"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = api(
        &app,
        Method::DELETE,
        &format!("/api/v1/hermes/cron/{job_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, hb) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/heartbeat",
        Some(&tok),
        Some(json!({ "enabled": true, "interval_secs": 300 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hb["enabled"], true);

    let (st, board) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/kanban/boards",
        Some(&tok),
        Some(json!({ "name": "Gateway Board", "columns": ["Backlog", "Done"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let board_id = board["board_id"].as_str().unwrap();
    let (st, card) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/kanban/cards",
        Some(&tok),
        Some(json!({ "board_id": board_id, "title": "Verify HTTP", "column": "Backlog" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let card_id = card["card_id"].as_str().unwrap();
    let (st, moved) = api(
        &app,
        Method::PATCH,
        &format!("/api/v1/hermes/kanban/cards/{card_id}"),
        Some(&tok),
        Some(json!({ "column": "Done" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(moved["column"], "Done");
    let (st, _) = api(
        &app,
        Method::DELETE,
        &format!("/api/v1/hermes/kanban/cards/{card_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = api(&app, Method::GET, "/api/v1/hermes/providers", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = api(&app, Method::GET, "/api/v1/hermes/usage", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/rollback",
        Some(&tok),
        Some(json!({ "session_id": sess_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/terminal/processes",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, talk) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/talk/turn",
        Some(&tok),
        Some(json!({ "transcript": "Hello Hermes Voice" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!talk["reply_text"].as_str().unwrap_or("").is_empty());

    // OpenAI-compatible /v1/models & /v1/chat/completions (JSON + SSE)
    let (st, models) = api(&app, Method::GET, "/v1/models", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(models["object"], "list");
    assert!(!models["data"].as_array().unwrap().is_empty());

    let (st, oai) = api(
        &app,
        Method::POST,
        "/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "hermes-local-v1",
            "messages": [{ "role": "user", "content": "Say hello via OpenAI gateway" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(oai["object"], "chat.completion");
    assert!(!oai["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .is_empty());

    let (st, oai_sse) = api_raw(
        &app,
        Method::POST,
        "/v1/chat/completions",
        Some(&tok),
        Some("text/event-stream"),
        Some(json!({
            "model": "hermes-local-v1",
            "stream": true,
            "messages": [{ "role": "user", "content": "Stream greeting" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(oai_sse.contains("chat.completion.chunk"));
    assert!(oai_sse.contains("data: [DONE]"));

    // ACP JSON-RPC 2.0 endpoint
    let (st, acp_init) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/acp",
        Some(&tok),
        Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(acp_init["jsonrpc"], "2.0");
    assert_eq!(acp_init["result"]["serverInfo"]["name"], "fabushi-agent");

    let (st, acp_tools) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/acp",
        Some(&tok),
        Some(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(acp_tools["result"]["tools"].as_array().unwrap().len() >= 40);
}

#[tokio::test]
async fn test_numeric_named_bot_reply_uses_display_name_without_debug_banner() {
    let dir = TempDirGuard::new("hermes_bot_name_clean");
    let (_state, app) = open_durable(&dir);
    let (_uid, tok) = reg(&app, "alice_clean_bot").await;

    let (st, created_bot) = api(
        &app,
        Method::POST,
        "/api/v1/contacts/add",
        Some(&tok),
        Some(json!({
            "first_name": "1",
            "username": "1_bot",
            "is_bot": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let bot_uid = created_bot["user_id"].as_u64().unwrap();
    let bot_chat_id = created_bot["chat_id"].as_i64().unwrap();
    let bot_uid_str = bot_uid.to_string();

    for (idx, prompt) in ["你好", "你可以做什么", "1"].iter().enumerate() {
        let (st, _) = api(
            &app,
            Method::POST,
            &format!("/api/v1/chats/{bot_chat_id}/messages"),
            Some(&tok),
            Some(json!({ "text": prompt, "client_nonce": 500 + idx })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    let msgs = poll_chat_messages_until(&app, &tok, bot_chat_id, 7).await;
    let bot_replies: Vec<&str> = msgs
        .iter()
        .filter(|m| m["is_bot_sender"] == true && m["sender_id"].as_u64() == Some(bot_uid))
        .filter_map(|m| m["text"].as_str())
        .skip(1) // skip initial welcome message
        .collect();
    assert_eq!(bot_replies.len(), 3, "expected 3 bot replies, got {bot_replies:?}");
    for reply in bot_replies {
        assert!(!reply.contains(&bot_uid_str), "reply leaked numeric user id: {reply}");
        assert!(!reply.contains("You are 1 (@1_bot)"), "reply leaked English system prompt: {reply}");
        assert!(!reply.contains("Received:"), "reply leaked debug echo: {reply}");
        assert!(!reply.contains("Configure an upstream API key"), "reply leaked API key tip: {reply}");
    }
}

#[tokio::test]
async fn test_webmcp_call_tool_failure_surfaces_registered_tools_and_webview_open_guidance() {
    use gpui_telegram_agent::hermes::toolsets::{HermesToolExecutor, ToolsetPreset};
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::miniapp_contracts::{
        MiniAppControlMode, MiniAppWebMcpResponse, WebMcpToolDescriptor,
    };
    use gpui_telegram_proto::sync::UpdateEvent;
    use gpui_telegram_proto::ws::WsServerFrame;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::mpsc;

    let dir = TempDirGuard::new("webmcp_error_context");
    let (state, app) = open_durable(&dir);
    let (uid, _tok) = reg(&app, "alice_webmcp_err").await;

    let bot = state
        .db
        .create_registered_bot(
            uid as i64,
            "dharma_err_bot",
            "Dharma Error Bot",
            "desc",
            "about",
            "persona",
            "",
            "https://dharma.example/app",
            "[]",
            false,
            true,
        )
        .expect("create bot");
    state
        .db
        .create_or_upsert_mini_app_with_options(
            bot.bot_user_id,
            "dharma_err_bot",
            "fabushi",
            "全球法布施",
            "Dharma Mini App",
            "tools",
            "☸️",
            Some("https://dharma.example/app"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed miniapp");
    let (chat_rec, _) = state
        .db
        .ensure_companion_bot_chat_record(UserId(uid), UserId(bot.bot_user_id as u64))
        .expect("companion chat");

    let uid_str = uid.to_string();
    let mut ctx = state.fabushi_core().build_tool_context_with_user(
        "sess_webmcp_err",
        Some(chat_rec.0),
        None,
        Some(&uid_str),
        1,
        Some(ToolsetPreset::Full),
        0,
        Arc::new(AtomicBool::new(false)),
    );
    ctx.bot_id = Some(bot.bot_user_id);

    // Case 1: Headless fallback (no connected WebView)
    let disc = HermesToolExecutor::execute("webmcp_discover", json!({}), &ctx).await;
    assert!(disc.success, "discover failed: {:?}", disc.error);
    let disc_v: Value = serde_json::from_str(&disc.output).unwrap();
    assert_eq!(disc_v["webview_connected"], false);
    assert!(
        disc_v["notice"]
            .as_str()
            .is_some_and(|n| n.contains("全球法布施") && n.contains("打开")),
        "expected headless notice with app title, got {disc_v}"
    );

    let unreg_headless = HermesToolExecutor::execute(
        "webmcp_call_tool",
        json!({ "tool_name": "fabushi_send_dharma", "arguments": { "sutra": "金刚经" } }),
        &ctx,
    )
    .await;
    assert!(!unreg_headless.success);
    let err1 = unreg_headless.error.as_deref().unwrap_or("");
    assert!(err1.contains("未注册的 WebMCP 工具: fabushi_send_dharma"), "got {err1}");
    assert!(err1.contains("全球法布施"), "missing app title in error: {err1}");
    assert!(err1.contains("get_state"), "missing headless tools in error: {err1}");

    // Case 2: Live WS client returning !ok with registered_tools + boot_error
    let (tx, mut rx) = mpsc::unbounded_channel();
    state.gateway_hub.register(UserId(uid), tx);
    let state_bg = Arc::clone(&state);
    let responder = tokio::spawn(async move {
        let mut round = 0usize;
        while let Some(frame) = rx.recv().await {
            if let WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(cmd)) = frame {
                round += 1;
                let resp = if round == 1 {
                    MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        result: json!({}),
                        error: Some("未注册的 WebMCP 工具: fabushi_send_dharma".to_string()),
                        tools: vec![
                            WebMcpToolDescriptor {
                                name: "get_state".to_string(),
                                description: "state".to_string(),
                                input_schema: json!({}),
                                read_only: true,
                            },
                            WebMcpToolDescriptor {
                                name: "page_inspect".to_string(),
                                description: "inspect".to_string(),
                                input_schema: json!({}),
                                read_only: true,
                            },
                        ],
                        state_summary: Some(json!({
                            "boot_error": "HTTP 404 (/api/v1/fabushi-miniapp/app.wasm)"
                        })),
                        control_mode: MiniAppControlMode::AiControlling,
                    }
                } else {
                    MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        result: json!({}),
                        error: Some("未注册的 WebMCP 工具: fabushi_send_dharma".to_string()),
                        tools: Vec::new(),
                        state_summary: None,
                        control_mode: MiniAppControlMode::AiControlling,
                    }
                };
                state_bg
                    .webmcp_broker
                    .resolve_rpc_response(UserId(uid), resp);
                if round >= 2 {
                    break;
                }
            }
        }
    });

    let live_err_with_tools = HermesToolExecutor::execute(
        "webmcp_call_tool",
        json!({ "tool_name": "fabushi_send_dharma", "arguments": { "sutra": "金刚经" } }),
        &ctx,
    )
    .await;
    assert!(!live_err_with_tools.success);
    let err2 = live_err_with_tools.error.as_deref().unwrap_or("");
    assert!(err2.contains("当前已注册工具: [get_state, page_inspect]"), "got {err2}");
    assert!(err2.contains("HTTP 404 (/api/v1/fabushi-miniapp/app.wasm)"), "got {err2}");

    // Case 3: Live WS client returning !ok with empty tools -> Mini App open/refresh guidance
    let live_err_empty_tools = HermesToolExecutor::execute(
        "webmcp_call_tool",
        json!({ "tool_name": "fabushi_send_dharma", "arguments": {} }),
        &ctx,
    )
    .await;
    assert!(!live_err_empty_tools.success);
    let err3 = live_err_empty_tools.error.as_deref().unwrap_or("");
    assert!(err3.contains("请先在桌面端打开或刷新「全球法布施」小程序窗口后重试"), "got {err3}");

    let _ = responder.await;
}

#[tokio::test]
async fn test_hermes_usage_endpoint_real_billing_user_isolation_and_date_windows() {
    use gpui_telegram_agent::hermes::state_db::UsageEventRecord;

    let dir = TempDirGuard::new("hermes_real_billing");
    let (state, app) = open_durable(&dir);

    // Register two distinct users: Alice (owner/admin) and Bob (regular user).
    let (alice_id, alice_tok) = reg(&app, "alice_bill").await;
    let (bob_id, bob_tok) = reg(&app, "bob_bill").await;

    // 1. Fresh user starts at exact zero with empty by_provider (zero fake data).
    let (st, bob_empty) = api(&app, Method::GET, "/api/v1/hermes/usage?days=7", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_empty["total_tokens"], 0);
    assert_eq!(bob_empty["estimated_cost_usd"], 0.0);
    assert_eq!(bob_empty["range_days"], 7);
    assert_eq!(bob_empty["dates"].as_array().unwrap().len(), 7);
    assert!(bob_empty["by_provider"].as_array().unwrap().is_empty());

    // 2. Record real usage events for Bob (today & 12 days ago) and for Alice (today).
    let now_ms = chrono::Utc::now().timestamp_millis();
    let core = state.fabushi_core();
    let store = core.store();
    store
        .record_usage_event(UsageEventRecord {
            id: "ev_bob_claude_today".into(),
            session_id: "sess_bob_1".into(),
            user_id: bob_id.to_string(),
            bot_id: String::new(),
            provider_id: "anthropic".into(),
            model: "claude-sonnet-4-20250514".into(),
            input_tokens: 10_000,
            output_tokens: 2_000,
            cached_tokens: 4_000,
            cache_creation_tokens: 0,
            cost_usd: 0.0612,
            occurred_at_ms: now_ms,
        })
        .unwrap();
    store
        .record_usage_event(UsageEventRecord {
            id: "ev_bob_openai_12d".into(),
            session_id: "sess_bob_old".into(),
            user_id: bob_id.to_string(),
            bot_id: String::new(),
            provider_id: "openai".into(),
            model: "gpt-4o".into(),
            input_tokens: 20_000,
            output_tokens: 5_000,
            cached_tokens: 1_000,
            cache_creation_tokens: 0,
            cost_usd: 0.10,
            occurred_at_ms: now_ms - 12 * 86_400_000,
        })
        .unwrap();
    store
        .record_usage_event(UsageEventRecord {
            id: "ev_alice_grok_today".into(),
            session_id: "sess_alice_1".into(),
            user_id: alice_id.to_string(),
            bot_id: String::new(),
            provider_id: "xai".into(),
            model: "grok-3".into(),
            input_tokens: 50_000,
            output_tokens: 10_000,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: 0.30,
            occurred_at_ms: now_ms,
        })
        .unwrap();

    // 3. Bob querying ?days=7 sees ONLY Bob's 7-day Claude event (isolated from Alice & >7d event).
    let (st, bob_7d) = api(&app, Method::GET, "/api/v1/hermes/usage?days=7", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_7d["prompt_tokens"], 10_000);
    assert_eq!(bob_7d["completion_tokens"], 2_000);
    assert_eq!(bob_7d["cached_tokens"], 4_000);
    assert_eq!(bob_7d["total_tokens"], 12_000);
    let cost_7d = bob_7d["estimated_cost_usd"].as_f64().unwrap();
    assert!((cost_7d - 0.0612).abs() < 1e-6, "got {cost_7d}");
    let provs_7d = bob_7d["by_provider"].as_array().unwrap();
    assert_eq!(provs_7d.len(), 1);
    assert_eq!(provs_7d[0]["provider_id"], "claude");
    assert_eq!(provs_7d[0]["display_name"], "Claude");
    let daily_costs = provs_7d[0]["daily_cost_usd"].as_array().unwrap();
    assert_eq!(daily_costs.len(), 7);
    assert!((daily_costs[6].as_f64().unwrap() - 0.0612).abs() < 1e-6);
    assert_eq!(daily_costs[0].as_f64().unwrap(), 0.0);

    // 4. Bob querying ?days=30 sees both Bob's Claude and OpenAI events, still isolated from Alice.
    let (st, bob_30d) = api(&app, Method::GET, "/api/v1/hermes/usage?days=30", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_30d["total_tokens"], 37_000);
    let cost_30d = bob_30d["estimated_cost_usd"].as_f64().unwrap();
    assert!((cost_30d - 0.1612).abs() < 1e-6, "got {cost_30d}");
    let provs_30d = bob_30d["by_provider"].as_array().unwrap();
    assert_eq!(provs_30d.len(), 2);
    assert!(provs_30d.iter().all(|p| p["provider_id"] != "grok"));
    let _ = alice_tok;
}

#[tokio::test]
async fn test_hermes_usage_filters_synthetic_local_supports_365d_and_enforces_admin_isolation() {
    use gpui_telegram_agent::hermes::state_db::{
        AppendMessageRequest, CreateSessionRequest, UsageEventRecord,
    };

    let dir = TempDirGuard::new("hermes_usage_openbot_parity");
    let (state, app) = open_durable(&dir);

    // First registered user (Alice) is admin/owner; second (Bob) is regular user.
    let (alice_id, alice_tok) = reg(&app, "alice_usage_iso").await;
    let (bob_id, bob_tok) = reg(&app, "bob_usage_iso").await;

    let now_ms = chrono::Utc::now().timestamp_millis();
    let core = state.fabushi_core();
    let store = core.store();

    // Create a real session with 2 user messages, 2 assistant messages, and 1 tool message
    let sess = store
        .create_session(CreateSessionRequest {
            bot_id: Some("777001".into()),
            source: Some("codex_oauth".into()),
            model: Some("gpt-6.1-sol".into()),
            api_mode: Some("chat_completions".into()),
            ..Default::default()
        })
        .unwrap();
    for (role, text, tc_id, t_name) in [
        ("user", "hello", None, None),
        ("tool", "tool_out", Some("call_1"), Some("web")),
        ("assistant", "hi there", None, None),
        ("user", "follow up", None, None),
        ("assistant", "done", None, None),
    ] {
        store
            .append_message(AppendMessageRequest {
                id: None,
                session_id: sess.id.clone(),
                role: role.into(),
                content: text.into(),
                reasoning: None,
                tool_calls_json: None,
                tool_call_id: tc_id.map(ToString::to_string),
                tool_name: t_name.map(ToString::to_string),
                token_count: 100,
                created_at: Some(now_ms),
            })
            .unwrap();
    }

    // Record a synthetic local_hermes event for Bob (must be completely excluded!)
    store
        .record_usage_event(UsageEventRecord {
            id: "ev_bob_fake_local".into(),
            session_id: "sess_fake_local".into(),
            user_id: bob_id.to_string(),
            bot_id: "777001".into(),
            provider_id: "local_hermes".into(),
            model: "hermes-local-v1".into(),
            input_tokens: 121_400,
            output_tokens: 1_054,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: 0.0,
            occurred_at_ms: now_ms,
        })
        .unwrap();

    // Record a real codex_oauth event for Bob with cost_usd = 0.0 (must re-estimate > 0 and canonicalize to ChatGPT)
    store
        .record_usage_event(UsageEventRecord {
            id: "ev_bob_real_codex".into(),
            session_id: sess.id.clone(),
            user_id: bob_id.to_string(),
            bot_id: "777001".into(),
            provider_id: "codex_oauth".into(),
            model: "gpt-6.1-sol".into(),
            input_tokens: 100_000,
            output_tokens: 10_000,
            cached_tokens: 50_000,
            cache_creation_tokens: 0,
            cost_usd: 0.0,
            occurred_at_ms: now_ms,
        })
        .unwrap();

    // Record a real event for Alice 120 days ago (tests ?days=365 window + admin isolation)
    store
        .record_usage_event(UsageEventRecord {
            id: "ev_alice_old_120d".into(),
            session_id: "sess_alice_120d".into(),
            user_id: alice_id.to_string(),
            bot_id: String::new(),
            provider_id: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            input_tokens: 20_000,
            output_tokens: 5_000,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: 0.135,
            occurred_at_ms: now_ms - 120 * 86_400_000,
        })
        .unwrap();

    // 1. Bob sees ONLY his real codex_oauth event (canonicalized to ChatGPT), re-estimated cost > 0, and exact 2/2 message counts.
    let (st, bob_30d) = api(&app, Method::GET, "/api/v1/hermes/usage?days=30", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_30d["prompt_tokens"], 100_000);
    assert_eq!(bob_30d["completion_tokens"], 10_000);
    assert_eq!(bob_30d["total_tokens"], 110_000);
    assert_eq!(bob_30d["user_messages"], 2);
    assert_eq!(bob_30d["assistant_messages"], 2);
    assert!(bob_30d["estimated_cost_usd"].as_f64().unwrap() > 0.15);
    let bob_provs = bob_30d["by_provider"].as_array().unwrap();
    assert_eq!(bob_provs.len(), 1);
    assert_eq!(bob_provs[0]["provider_id"], "codex");
    assert_eq!(bob_provs[0]["display_name"], "ChatGPT");

    // 2. Alice (admin) querying ?days=365 gets full 365-day window and ONLY Alice's event (no leakage from Bob!).
    let (st, alice_365d) = api(&app, Method::GET, "/api/v1/hermes/usage?days=365", Some(&alice_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alice_365d["range_days"], 365);
    assert_eq!(alice_365d["dates"].as_array().unwrap().len(), 365);
    assert_eq!(alice_365d["total_tokens"], 25_000);
    let alice_provs = alice_365d["by_provider"].as_array().unwrap();
    assert_eq!(alice_provs.len(), 1);
    assert_eq!(alice_provs[0]["provider_id"], "claude");
}

#[tokio::test]
async fn test_group_creation_and_cloud_bot_avatar_persistence_across_devices() {
    let dir = TempDirGuard::new("group_create_cloud_avatar_v2017");
    let (_state, app) = open_durable(&dir);

    let (_alice_id, alice_tok) = reg(&app, "alice_v2017").await;

    // 1. Create two Fabushi bots with explicit cloud avatar shapes/colors and models.
    let (st1, bot1) = api(
        &app,
        Method::POST,
        "/api/v1/fabushi-bots",
        Some(&alice_tok),
        Some(json!({
            "display_name": "github",
            "username": "github_v2017_bot",
            "description": "GitHub assistant",
            "avatar_shape": "plush:pentagone",
            "avatar_color": "#8b5cf6",
            "preferred_model": "gpt-6.2-sol",
            "thinking_level": "medium"
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "bot1 create failed: {bot1}");
    let bot1_uid = bot1["bot"]["bot_user_id"].as_i64().unwrap();
    let bot1_agent_id = bot1["bot"]["agent_id"].as_str().unwrap().to_string();
    let bot1_dm_cid = bot1["companion_chat_id"].as_i64().unwrap();
    assert!(bot1_uid > 0 && bot1_dm_cid > 0);
    assert_eq!(bot1["bot"]["avatar_shape"], "plush:pentagone");
    assert!(bot1["bot"]["avatar_color"].as_str().unwrap().eq_ignore_ascii_case("#8b5cf6"));
    assert_eq!(bot1["bot"]["preferred_model"], "gpt-6.2-sol");

    let (st2, bot2) = api(
        &app,
        Method::POST,
        "/api/v1/fabushi-bots",
        Some(&alice_tok),
        Some(json!({
            "display_name": "11",
            "username": "eleven_v2017_bot",
            "description": "Second assistant",
            "avatar_shape": "plush:trefle",
            "avatar_color": "#22c55e",
            "preferred_model": "gpt-6.2-astra",
            "thinking_level": "low"
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "bot2 create failed: {bot2}");
    let bot2_uid = bot2["bot"]["bot_user_id"].as_i64().unwrap();
    let bot2_agent_id = bot2["bot"]["agent_id"].as_str().unwrap().to_string();
    let bot2_dm_cid = bot2["companion_chat_id"].as_i64().unwrap();
    assert!(bot2_uid > 0 && bot2_dm_cid > 0);

    // 2. Fresh second-device login must receive exact same cloud bot avatar metadata on /api/v1/chats.
    let (st_login, login_v) = api(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({
            "username": "alice_v2017",
            "password": "Password!1"
        })),
    )
    .await;
    assert_eq!(st_login, StatusCode::OK, "second device login failed: {login_v}");
    let device2_tok = login_v["token"].as_str().unwrap().to_string();

    let (st_chats, chats_v) = api(&app, Method::GET, "/api/v1/chats", Some(&device2_tok), None).await;
    assert_eq!(st_chats, StatusCode::OK);
    let chats = chats_v["chats"].as_array().unwrap();
    let c1 = chats
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(bot1_dm_cid))
        .expect("bot1 DM chat present on device 2");
    assert_eq!(c1["is_bot"], true);
    assert_eq!(c1["peer_user_id"], bot1_uid);
    assert_eq!(c1["peer_agent_id"], bot1_agent_id);
    assert_eq!(c1["peer_avatar_shape"], "plush:pentagone");
    assert!(c1["peer_avatar_color"].as_str().unwrap().eq_ignore_ascii_case("#8b5cf6"));

    let c2 = chats
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(bot2_dm_cid))
        .expect("bot2 DM chat present on device 2");
    assert_eq!(c2["peer_agent_id"], bot2_agent_id);
    assert_eq!(c2["peer_avatar_shape"], "plush:trefle");
    assert!(c2["peer_avatar_color"].as_str().unwrap().eq_ignore_ascii_case("#22c55e"));

    // 3. Create a group chat using real bot user_ids -> 201 CREATED, members carry cloud bot avatar specs.
    let (st_grp, grp_v) = api(
        &app,
        Method::POST,
        "/api/v1/chats/create",
        Some(&alice_tok),
        Some(json!({
            "title": "产品设计讨论组",
            "member_ids": [bot1_uid, bot2_uid]
        })),
    )
    .await;
    assert_eq!(st_grp, StatusCode::CREATED, "group create failed: {grp_v}");
    let grp_cid = grp_v["chat_id"].as_i64().unwrap();
    assert!(grp_cid > 0);
    assert_eq!(grp_v["title"], "产品设计讨论组");

    let (st_mem, mem_v) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{grp_cid}/members"),
        Some(&device2_tok),
        None,
    )
    .await;
    assert_eq!(st_mem, StatusCode::OK);
    let members = mem_v["members"].as_array().unwrap();
    let m1 = members
        .iter()
        .find(|m| m["user_id"].as_i64() == Some(bot1_uid))
        .expect("bot1 is a member of the group");
    assert_eq!(m1["is_bot"], true);
    assert_eq!(m1["agent_id"], bot1_agent_id);
    assert_eq!(m1["avatar_shape"], "plush:pentagone");
    assert!(m1["avatar_color"].as_str().unwrap().eq_ignore_ascii_case("#8b5cf6"));

    let m2 = members
        .iter()
        .find(|m| m["user_id"].as_i64() == Some(bot2_uid))
        .expect("bot2 is a member of the group");
    assert_eq!(m2["is_bot"], true);
    assert_eq!(m2["agent_id"], bot2_agent_id);
    assert_eq!(m2["avatar_shape"], "plush:trefle");
    assert!(m2["avatar_color"].as_str().unwrap().eq_ignore_ascii_case("#22c55e"));

    // 4. Defensive server compatibility: even if a legacy client sends DM chat_id + nonexistent ID,
    //    POST /api/v1/chats/create resolves the peer bot_user_id and skips invalid IDs without a 500 FK error.
    let (st_legacy, legacy_v) = api(
        &app,
        Method::POST,
        "/api/v1/chats/create",
        Some(&alice_tok),
        Some(json!({
            "title": "兼容群聊",
            "member_ids": [bot1_dm_cid, 999_888_777]
        })),
    )
    .await;
    assert_eq!(
        st_legacy,
        StatusCode::CREATED,
        "legacy chat_id / unknown member_id must not trigger FK 500: {legacy_v}"
    );
    let legacy_cid = legacy_v["chat_id"].as_i64().unwrap();
    let (st_lmem, lmem_v) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{legacy_cid}/members"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_lmem, StatusCode::OK);
    let lmembers = lmem_v["members"].as_array().unwrap();
    assert!(
        lmembers.iter().any(|m| m["user_id"].as_i64() == Some(bot1_uid)),
        "companion DM chat_id must resolve to real bot_user_id in chat_members: {lmembers:?}"
    );
}

#[tokio::test]
async fn test_openbot_group_lead_persistence_promotion_and_local_reply_archive() {
    let dir = TempDirGuard::new("openbot_group_lead_e2e");
    let (_state, app) = open_durable(&dir);
    let (_alice_uid, alice_tok) = reg(&app, "alice_group_lead").await;

    // 1. Provision two Fabushi AI bots.
    let (st_b1, b1) = api(
        &app,
        Method::POST,
        "/api/v1/fabushi-bots",
        Some(&alice_tok),
        Some(json!({
            "display_name": "产品经理",
            "username": "pm_lead_bot",
            "description": "Product manager"
        })),
    )
    .await;
    assert_eq!(st_b1, StatusCode::CREATED, "bot1 create failed: {b1}");
    let bot1_uid = b1["bot"]["bot_user_id"].as_u64().unwrap();

    let (st_b2, b2) = api(
        &app,
        Method::POST,
        "/api/v1/fabushi-bots",
        Some(&alice_tok),
        Some(json!({
            "display_name": "GitHub 助手",
            "username": "github_group_bot",
            "description": "Rust & GitHub engineer"
        })),
    )
    .await;
    assert_eq!(st_b2, StatusCode::CREATED, "bot2 create failed: {b2}");
    let bot2_uid = b2["bot"]["bot_user_id"].as_u64().unwrap();

    // 2. Create group explicitly nominating bot2 as Lead with channel instructions (`about`).
    let (st_grp, grp_v) = api(
        &app,
        Method::POST,
        "/api/v1/chats/create",
        Some(&alice_tok),
        Some(json!({
            "title": "chanping",
            "about": "默认使用简洁中文输出",
            "member_ids": [bot1_uid, bot2_uid],
            "lead_user_id": bot2_uid
        })),
    )
    .await;
    assert_eq!(st_grp, StatusCode::CREATED, "group create failed: {grp_v}");
    let grp_cid = grp_v["chat_id"].as_i64().unwrap();

    // 3. Verify GET /api/v1/chats and GET /api/v1/chats/{id} expose `lead_user_id == bot2_uid`.
    let (st_list, list_v) = api(&app, Method::GET, "/api/v1/chats", Some(&alice_tok), None).await;
    assert_eq!(st_list, StatusCode::OK);
    let grp_entry = list_v["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(grp_cid))
        .expect("created group in chats list");
    assert_eq!(grp_entry["lead_user_id"].as_u64(), Some(bot2_uid));
    assert_eq!(grp_entry["about"].as_str(), Some("默认使用简洁中文输出"));

    let (st_mem, mem_v) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{grp_cid}/members"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_mem, StatusCode::OK);
    let members = mem_v["members"].as_array().unwrap();
    let m2 = members
        .iter()
        .find(|m| m["user_id"].as_u64() == Some(bot2_uid))
        .unwrap();
    assert_eq!(m2["admin_title"].as_str(), Some("Lead"));
    let m1 = members
        .iter()
        .find(|m| m["user_id"].as_u64() == Some(bot1_uid))
        .unwrap();
    assert!(m1["admin_title"].is_null());

    // 4. Promote bot1 to Lead and verify previous Lead (bot2) is atomically demoted.
    let (st_prom, prom_v) = api(
        &app,
        Method::PUT,
        &format!("/api/v1/chats/{grp_cid}/members/{bot1_uid}"),
        Some(&alice_tok),
        Some(json!({
            "role": "admin",
            "admin_title": "Lead"
        })),
    )
    .await;
    assert_eq!(st_prom, StatusCode::OK, "promote lead failed: {prom_v}");

    let (st_mem2, mem_v2) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{grp_cid}/members"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_mem2, StatusCode::OK);
    let members2 = mem_v2["members"].as_array().unwrap();
    let m1_after = members2
        .iter()
        .find(|m| m["user_id"].as_u64() == Some(bot1_uid))
        .unwrap();
    let m2_after = members2
        .iter()
        .find(|m| m["user_id"].as_u64() == Some(bot2_uid))
        .unwrap();
    assert_eq!(m1_after["admin_title"].as_str(), Some("Lead"));
    assert!(
        m2_after["admin_title"].is_null(),
        "previous lead must be demoted when a new lead is promoted: {m2_after}"
    );

    let (st_list2, list_v2) =
        api(&app, Method::GET, "/api/v1/chats", Some(&alice_tok), None).await;
    assert_eq!(st_list2, StatusCode::OK);
    let grp_entry2 = list_v2["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(grp_cid))
        .unwrap();
    assert_eq!(grp_entry2["lead_user_id"].as_u64(), Some(bot1_uid));

    // 5. Send user message with skip_server_bot_reply=true and archive local bot reply into group.
    let (st_send, send_v) = api(
        &app,
        Method::POST,
        "/api/v1/messages/send",
        Some(&alice_tok),
        Some(json!({
            "chat_id": grp_cid,
            "text": "你好",
            "skip_server_bot_reply": true
        })),
    )
    .await;
    assert!(
        st_send == StatusCode::OK || st_send == StatusCode::CREATED,
        "group send failed ({st_send}): {send_v}"
    );
    let user_msg_id = send_v["message_id"].as_i64().unwrap();

    let (st_arch, arch_v) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{grp_cid}/messages/archive-local-bot-reply"),
        Some(&alice_tok),
        Some(json!({
            "bot_user_id": bot1_uid as i64,
            "text": "你好！我是本群主理人产品经理，有什么可以帮你？",
            "reply_to_msg_id": user_msg_id,
            "client_nonce": 900123
        })),
    )
    .await;
    assert!(
        st_arch == StatusCode::OK || st_arch == StatusCode::CREATED,
        "group archive failed ({st_arch}): {arch_v}"
    );
    let archived_msg_id = arch_v["message_id"].as_i64().unwrap();
    assert!(archived_msg_id > user_msg_id);

    let msgs = poll_chat_messages_until(&app, &alice_tok, grp_cid, 2).await;
    let bot_msg = msgs
        .iter()
        .find(|m| m["message_id"].as_i64() == Some(archived_msg_id))
        .expect("archived bot reply persisted in group history");
    assert_eq!(bot_msg["sender_id"].as_u64(), Some(bot1_uid));
    assert_eq!(bot_msg["reply_to"].as_i64(), Some(user_msg_id));

    // 6. Creating a group without explicit `lead_user_id` auto-promotes the first bot as Lead.
    let (st_auto, auto_v) = api(
        &app,
        Method::POST,
        "/api/v1/chats/create",
        Some(&alice_tok),
        Some(json!({
            "title": "auto-lead-group",
            "member_ids": [bot1_uid, bot2_uid]
        })),
    )
    .await;
    assert_eq!(st_auto, StatusCode::CREATED);
    let auto_cid = auto_v["chat_id"].as_i64().unwrap();
    let (st_alist, alist_v) =
        api(&app, Method::GET, "/api/v1/chats", Some(&alice_tok), None).await;
    assert_eq!(st_alist, StatusCode::OK);
    let auto_entry = alist_v["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(auto_cid))
        .unwrap();
    assert_eq!(auto_entry["lead_user_id"].as_u64(), Some(bot1_uid));
}



