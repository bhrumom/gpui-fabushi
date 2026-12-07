use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use gpui_telegram_server::{ServerConfig, build_router_with_state, server::AppState};
use serde_json::{Value, json};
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
        database_url: dir
            .0
            .join("hermes_server.db")
            .to_string_lossy()
            .into_owned(),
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
    assert!(
        !bot_soul["persona_name"]
            .as_str()
            .unwrap_or("")
            .contains("大乘 AI 助手")
    );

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
    assert!(
        !reply["text"]
            .as_str()
            .unwrap_or("")
            .contains("大乘 AI 助手")
    );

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
    assert!(
        !call_by_uid["talk_session_id"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    );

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

    let (st, cmds_json) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/commands",
        Some(&tok),
        None,
    )
    .await;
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
        Some(
            json!({ "action": "add", "scope": "memory", "content": "Zero stale target artifacts" }),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        mem_after["memory_markdown"]
            .as_str()
            .unwrap()
            .contains("Zero stale target artifacts")
    );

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
    let (st, ts) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/toolsets",
        Some(&tok),
        None,
    )
    .await;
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
            conn.execute(
                "UPDATE users SET is_support = 1 WHERE user_id = ?1",
                [uid_i64],
            )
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
    let (st, aprs) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/approvals",
        Some(&tok),
        None,
    )
    .await;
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

    let (st, _) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/providers",
        Some(&tok),
        None,
    )
    .await;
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
    assert!(
        !oai["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    );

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

    let mut msgs = Vec::new();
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
        msgs = poll_chat_messages_until(&app, &tok, bot_chat_id, 1 + (idx + 1) * 2).await;
    }
    let bot_replies: Vec<&str> = msgs
        .iter()
        .filter(|m| m["is_bot_sender"] == true && m["sender_id"].as_u64() == Some(bot_uid))
        .filter_map(|m| m["text"].as_str())
        .skip(1) // skip initial welcome message
        .collect();
    assert_eq!(
        bot_replies.len(),
        3,
        "expected 3 bot replies, got {bot_replies:?}"
    );
    for reply in bot_replies {
        assert!(
            !reply.contains(&bot_uid_str),
            "reply leaked numeric user id: {reply}"
        );
        assert!(
            !reply.contains("You are 1 (@1_bot)"),
            "reply leaked English system prompt: {reply}"
        );
        assert!(
            !reply.contains("Received:"),
            "reply leaked debug echo: {reply}"
        );
        assert!(
            !reply.contains("Configure an upstream API key"),
            "reply leaked API key tip: {reply}"
        );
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
    if let Ok(mut sec) = state.fabushi_core().security().write() {
        sec.approvals.set_session_mode(
            "sess_webmcp_err".to_string(),
            gpui_telegram_agent::hermes::security::ApprovalMode::Yolo,
        );
    }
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
    assert!(
        err1.contains("未注册的 WebMCP 工具: fabushi_send_dharma"),
        "got {err1}"
    );
    assert!(
        err1.contains("全球法布施"),
        "missing app title in error: {err1}"
    );
    assert!(
        err1.contains("get_state"),
        "missing headless tools in error: {err1}"
    );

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
                            WebMcpToolDescriptor::basic("get_state", "state", json!({}), true),
                            WebMcpToolDescriptor::basic("page_inspect", "inspect", json!({}), true),
                        ],
                        state_summary: Some(json!({
                            "boot_error": "HTTP 404 (/api/v1/fabushi-miniapp/app.wasm)"
                        })),
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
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
                        ..Default::default()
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
    assert!(
        err2.contains("当前已注册工具: [get_state, page_inspect]"),
        "got {err2}"
    );
    assert!(
        err2.contains("HTTP 404 (/api/v1/fabushi-miniapp/app.wasm)"),
        "got {err2}"
    );

    // Case 3: Live WS client returning !ok with empty tools -> Mini App open/refresh guidance
    let live_err_empty_tools = HermesToolExecutor::execute(
        "webmcp_call_tool",
        json!({ "tool_name": "fabushi_send_dharma", "arguments": {} }),
        &ctx,
    )
    .await;
    assert!(!live_err_empty_tools.success);
    let err3 = live_err_empty_tools.error.as_deref().unwrap_or("");
    assert!(
        err3.contains("请先在桌面端打开或刷新「全球法布施」小程序窗口后重试"),
        "got {err3}"
    );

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
    let (st, bob_empty) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/usage?days=7",
        Some(&bob_tok),
        None,
    )
    .await;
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
    let (st, bob_7d) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/usage?days=7",
        Some(&bob_tok),
        None,
    )
    .await;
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
    let (st, bob_30d) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/usage?days=30",
        Some(&bob_tok),
        None,
    )
    .await;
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
async fn test_miniapp_sdk_preserves_early_webmcp_shim_and_bridges_webview_events() {
    let dir = TempDirGuard::new("miniapp_sdk_bridge");
    let (state, app) = open_durable(&dir);

    // 1. /js/telegram-web-app.js must expose Telegram.WebView.receiveEvent, preserve native WKWebView
    //    _isEarlyShim/_isHostWrapper without clobbering, and use lowercase telegramWebviewProxy.
    let (st_sdk, sdk_js) = api_raw(
        &app,
        Method::GET,
        "/js/telegram-web-app.js",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st_sdk, StatusCode::OK);
    assert!(
        sdk_js.contains("window.Telegram.WebView.receiveEvent = handleHostEvent;"),
        "SDK must expose window.Telegram.WebView.receiveEvent for native MainButton/BackButton/theme events"
    );
    assert!(
        sdk_js.contains("if (existing._isHostWrapper || (existing._isEarlyShim && existing._version >= 3))")
            || sdk_js.contains("if (existing._isHostWrapper || existing._isEarlyShim)"),
        "SDK must never clobber native WKWebView early WebMCP shim or host wrapper"
    );
    assert!(
        sdk_js.contains("window.webkit.messageHandlers.telegramWebviewProxy"),
        "SDK postToHost must target lowercase telegramWebviewProxy WKScriptMessageHandler"
    );
    assert!(
        sdk_js.contains("checkReady: emitReadySignal")
            && sdk_js.contains("gpui_webmcp_response")
            && sdk_js.contains("waitForTool(String(toolName), 2500)"),
        "Standalone WebMCP fallback must preserve checkReady, waitForTool, and iframe replyTarget"
    );

    // 2. Seed an external Mini App and a schema Mini App and verify both HTML shells.
    let (uid, _) = reg(&app, "miniapp_bridge_owner").await;
    let ext_bot = state
        .db
        .create_registered_bot(
            uid as i64,
            "ext_bridge_bot",
            "External Bridge Bot",
            "desc",
            "about",
            "persona",
            "",
            "https://ext-miniapp.example/",
            "[]",
            false,
            true,
        )
        .expect("create external bot");
    state
        .db
        .create_or_upsert_mini_app_with_options(
            ext_bot.bot_user_id,
            "ext_bridge_bot",
            "fabushi",
            "全球法布施",
            "External Mini App",
            "tools",
            "🪷",
            Some("https://ext-miniapp.example/"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed external miniapp");
    let (st_ext, ext_html) = api_raw(
        &app,
        Method::GET,
        "/miniapps/ext_bridge_bot/fabushi",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st_ext, StatusCode::OK);
    assert!(
        ext_html.contains("window.addEventListener('hashchange', syncHashToFrame)"),
        "External iframe wrapper must forward hashchange tgWebAppData updates"
    );
    assert!(
        ext_html.contains("direction: 'host_to_app'"),
        "External iframe wrapper must forward Telegram.WebView.receiveEvent to inner frame"
    );
    assert!(
        ext_html.contains("d.eventType === 'webmcp_response'"),
        "External iframe wrapper must settle pending WebMCP promises on telegram_web_app_event fallback"
    );

    let schema_bot = state
        .db
        .create_registered_bot(
            uid as i64,
            "schema_bridge_bot",
            "Schema Bridge Bot",
            "desc",
            "about",
            "persona",
            "",
            "",
            "[]",
            false,
            true,
        )
        .expect("create schema bot");
    state
        .db
        .create_or_upsert_mini_app_with_options(
            schema_bot.bot_user_id,
            "schema_bridge_bot",
            "app",
            "Schema App",
            "Schema Mini App",
            "tools",
            "⚙️",
            None,
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed schema miniapp");
    let (st_schema, schema_html) = api_raw(
        &app,
        Method::GET,
        "/miniapps/schema_bridge_bot/app",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st_schema, StatusCode::OK);
    assert!(
        schema_html.contains("if (!buttonsBound)")
            && schema_html.contains("web_app_action")
            && schema_html.contains("miniapp_action_result"),
        "Schema Mini App HTML must bind MainButton once and bridge actions via TelegramWebviewProxy"
    );
}

#[tokio::test]
async fn test_bot_rename_propagates_to_chats_list_detail_contacts_members_and_search() {
    let dir = TempDirGuard::new("bot_rename_propagation");
    let (state, app) = open_durable(&dir);
    let (_uid, tok) = reg(&app, "rename_owner").await;

    // 1. Create a Fabushi bot with initial name "全球法布施 cli"
    let (st, created) = api(
        &app,
        Method::POST,
        "/api/v1/fabushi-bots",
        Some(&tok),
        Some(json!({
            "display_name": "全球法布施 cli",
            "username": "cli_bot",
            "description": "CLI coding agent"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create bot response: {created}");
    let bot_uid = created["bot"]["bot_user_id"]
        .as_i64()
        .expect("bot.bot_user_id");
    let companion_cid = created["companion_chat_id"]
        .as_i64()
        .expect("companion_chat_id");
    assert_eq!(created["bot"]["display_name"], "全球法布施 cli");

    // 2. Rename the bot via PATCH /api/v1/fabushi-bots/{bot_uid} -> "宝典"
    let (st, patched) = api(
        &app,
        Method::PATCH,
        &format!("/api/v1/fabushi-bots/{bot_uid}"),
        Some(&tok),
        Some(json!({
            "display_name": "宝典",
            "title": "Fabushi Agent",
            "description": "Updated CLI coding agent"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "patch bot response: {patched}");
    assert_eq!(patched["display_name"], "宝典");

    // 3. GET /api/v1/chats must report BOTH title == "宝典" AND peer_display_name == "宝典"
    let (st, chats_list) = api(&app, Method::GET, "/api/v1/chats", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let chat_row = chats_list["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(companion_cid))
        .expect("bot companion chat in list");
    assert_eq!(chat_row["title"], "宝典");
    assert_eq!(chat_row["peer_display_name"], "宝典");

    // Verify welcome chat title is NOT clobbered while unrenamed
    if let Some(welcome) = chats_list["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64().is_some_and(|id| (700_000_000..750_000_000).contains(&id)))
    {
        assert_eq!(welcome["title"], "Telegram Official Bot");
    }

    // 4. GET /api/v1/chats/{companion_cid} must also report title == "宝典" & peer_display_name == "宝典"
    let (st, detail) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{companion_cid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["title"], "宝典");
    assert_eq!(detail["peer_display_name"], "宝典");

    // 5. GET /api/v1/chats/{companion_cid}/members & GET /api/v1/contacts reflect "宝典"
    let (st, members_resp) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{companion_cid}/members"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bot_member = members_resp["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["user_id"].as_i64() == Some(bot_uid))
        .expect("bot member present");
    assert_eq!(bot_member["first_name"], "宝典");
    assert!(bot_member["last_name"].is_null());

    let (st, contacts_resp) = api(&app, Method::GET, "/api/v1/contacts", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let bot_contact = contacts_resp["contacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["user_id"].as_i64() == Some(bot_uid))
        .expect("bot contact present");
    assert_eq!(bot_contact["first_name"], "宝典");

    // 6. Search finds the chat under the new name "宝典"
    let (st, search_resp) = api(
        &app,
        Method::GET,
        "/api/v1/search?q=%E5%AE%9D%E5%85%B8&category=chats",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        search_resp["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["chat_id"].as_i64() == Some(companion_cid) && r["title"] == "宝典"),
        "search results must include renamed bot chat: {search_resp}"
    );

    // 7. Self-healing for pre-fix legacy DB rows where chats.title was left stale while bot was renamed
    state
        .db
        .pool()
        .with_conn(|conn| {
            conn.execute(
                "UPDATE chats SET title = '全球法布施 cli' WHERE chat_id = ?1",
                rusqlite::params![companion_cid],
            )
            .unwrap();
            Ok::<_, gpui_telegram_core::error::TelegramError>(())
        })
        .unwrap();
    let (st, healed_list) = api(&app, Method::GET, "/api/v1/chats", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let healed_row = healed_list["chats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["chat_id"].as_i64() == Some(companion_cid))
        .unwrap();
    assert_eq!(healed_row["title"], "宝典");
    assert_eq!(healed_row["peer_display_name"], "宝典");

    let (st, healed_detail) = api(
        &app,
        Method::GET,
        &format!("/api/v1/chats/{companion_cid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(healed_detail["title"], "宝典");
    assert_eq!(healed_detail["peer_display_name"], "宝典");

    // 8. update_bot_name (BotFather /setname / Bot API setMyName) also updates chats.title & contacts
    let updated_via_name = state
        .db
        .update_bot_name(bot_uid, "法布施宝典 Pro")
        .expect("update_bot_name");
    assert_eq!(updated_via_name.display_name, "法布施宝典 Pro");
    let raw_chat = state
        .db
        .get_chat(gpui_telegram_core::types::ChatId(companion_cid))
        .unwrap()
        .unwrap();
    assert_eq!(raw_chat.title, "法布施宝典 Pro");
}

#[tokio::test]
async fn test_launch_miniapp_opens_live_desktop_webview_and_dead_socket_fast_fallback() {
    use gpui_telegram_agent::hermes::toolsets::{PlatformImBridge, PlatformImCaller};
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::miniapp_contracts::{
        MiniAppControlMode, MiniAppWebMcpCommand, MiniAppWebMcpResponse, WebMcpToolDescriptor,
    };
    use gpui_telegram_proto::sync::UpdateEvent;
    use gpui_telegram_proto::ws::WsServerFrame;
    use gpui_telegram_server::hermes_im_bridge::ServerPlatformImBridge;
    use std::sync::{OnceLock, Weak};

    // 1. Server WS inactivity timeout must leave comfortable margin above client heartbeat pings.
    assert!(
        ServerConfig::default().ws_inactivity_timeout_secs >= 150,
        "default ws_inactivity_timeout_secs must exceed 60s to prevent premature disconnect of idle desktop clients"
    );

    let dir = TempDirGuard::new("launch_miniapp_live_open");
    let (state, app) = open_durable(&dir);
    let (uid, _tok) = reg(&app, "miniapp_live_user").await;
    let user_id = UserId(uid);

    // 2. Dead/closed WS receivers must NOT be treated as connected, and dispatch_to_client must
    //    return Ok(None) immediately instead of hanging for 30s.
    {
        let (dead_tx, dead_rx) = tokio::sync::mpsc::unbounded_channel();
        state.gateway_hub.register(user_id, dead_tx);
        assert!(state.gateway_hub.has_connected_user(user_id));
        drop(dead_rx);
        assert!(
            !state.gateway_hub.has_connected_user(user_id),
            "closed WS sender must not report has_connected_user == true"
        );
        let started = std::time::Instant::now();
        let res = state
            .webmcp_broker
            .dispatch_to_client(
                user_id,
                MiniAppWebMcpCommand {
                    request_id: "wmcp_dead_sock_1".to_string(),
                    bot_username: "fabushi_bot".to_string(),
                    short_name: "fabushi".to_string(),
                    operation: "discover".to_string(),
                    ..Default::default()
                },
                Duration::from_secs(10),
            )
            .await
            .expect("dead socket dispatch returns Ok(None)");
        assert!(res.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "dead socket dispatch must return immediately, took {:?}",
            started.elapsed()
        );
    }

    // Seed companion bot + flagship MiniApp (`fabushi_bot/fabushi`).
    let bot = state
        .db
        .create_registered_bot(
            uid as i64,
            "fabushi_bot",
            "全球法布施",
            "Global Dharma Bot",
            "About",
            "Persona",
            "",
            "",
            "[]",
            false,
            true,
        )
        .expect("create fabushi_bot");
    state
        .db
        .create_or_upsert_mini_app_with_options(
            bot.bot_user_id,
            "fabushi_bot",
            "fabushi",
            "全球法布施",
            "Global Dharma Mini App",
            "community",
            "🪷",
            Some("https://fabushi.app/"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed fabushi miniapp");

    let bridge = ServerPlatformImBridge::new(
        state.db.clone(),
        state.message_pipeline.clone(),
        state.pts_engine.clone(),
        Arc::downgrade(&state.gateway_hub),
        Weak::new(),
        Weak::new(),
        Arc::downgrade(&state.webmcp_broker),
        Weak::new(),
        Weak::new(),
        Arc::new(OnceLock::new()),
    );
    let caller = PlatformImCaller {
        user_id: Some(uid),
        chat_id: None,
        bot_id: Some(bot.bot_user_id),
        bound_agent_id: None,
        session_id: "sess_launch_test".to_string(),
    };

    // 3. Headless fallback when no client socket is connected.
    let headless = bridge
        .execute_im_tool("launch_miniapp", &json!({}), caller.clone())
        .await
        .expect("headless launch_miniapp succeeds");
    assert_eq!(headless["success"], true);
    assert_eq!(headless["mode"], "headless_fallback");
    assert_eq!(headless["webview_opened"], false);
    assert_eq!(headless["bot_username"], "fabushi_bot");
    assert_eq!(headless["short_name"], "fabushi");

    // 4. Connected desktop client: launch_miniapp (even with omitted bot_username/short_name)
    //    must dispatch MiniAppWebMcpCommand(operation="discover", arguments.open_in_ui=true)
    //    and return webview_opened == true + live tools.
    let (live_tx, mut live_rx) = tokio::sync::mpsc::unbounded_channel();
    state.gateway_hub.register(user_id, live_tx);

    let broker_for_client = state.webmcp_broker.clone();
    let client_responder = tokio::spawn(async move {
        let mut received_cmds = Vec::new();
        while let Some(frame) = live_rx.recv().await {
            if let WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(cmd)) = frame {
                let fail_case = cmd
                    .arguments
                    .get("start_param")
                    .and_then(|v| v.as_str())
                    == Some("simulate_fail");
                let req_id = cmd.request_id.clone();
                received_cmds.push(cmd);
                let resp = if fail_case {
                    MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: false,
                        error: Some("Mini App launch failed: 502 Bad Gateway".to_string()),
                        control_mode: MiniAppControlMode::Idle,
                        ..Default::default()
                    }
                } else {
                    MiniAppWebMcpResponse {
                        request_id: req_id,
                        ok: true,
                        tools: vec![WebMcpToolDescriptor::basic(
                            "fabushi_send_dharma",
                            "发送法布施经文",
                            json!({ "type": "object" }),
                            false,
                        )],
                        state_summary: Some(json!({ "status_text": "已打开全球法布施" })),
                        observed_origin: Some("https://connect.ombhrum.com".to_string()),
                        iframe_origin: Some("https://fabushi.app".to_string()),
                        app_ready: true,
                        control_mode: MiniAppControlMode::AiControlling,
                        ..Default::default()
                    }
                };
                assert!(broker_for_client.resolve_rpc_response(user_id, resp));
                if received_cmds.len() == 3 {
                    break;
                }
            }
        }
        received_cmds
    });

    let live_res = bridge
        .execute_im_tool(
            "launch_miniapp",
            &json!({ "start_param": "sutra_diamond" }),
            caller.clone(),
        )
        .await
        .expect("live launch_miniapp succeeds");
    assert_eq!(live_res["success"], true);
    assert_eq!(live_res["mode"], "live_webmcp");
    assert_eq!(live_res["webview_opened"], true);
    assert_eq!(live_res["webview_connected"], true);
    assert_eq!(live_res["iframe_origin"], "https://fabushi.app");
    assert_eq!(live_res["tools"].as_array().map(Vec::len), Some(1));
    assert!(live_res["session"].is_object());
    assert!(live_res["agent_manifest"].is_object());

    // 5. Flagship alias `global-dharma` resolves cleanly to `fabushi_bot/fabushi`.
    let alias_res = bridge
        .execute_im_tool(
            "launch_miniapp",
            &json!({ "bot_username": "fabushi_bot", "short_name": "global-dharma" }),
            caller.clone(),
        )
        .await
        .expect("flagship alias launch_miniapp succeeds");
    assert_eq!(alias_res["webview_opened"], true);
    assert_eq!(alias_res["short_name"], "fabushi");

    // 6. Desktop failure reported via MiniAppWebMcpResult surfaces immediately as Err.
    let fail_err = bridge
        .execute_im_tool(
            "launch_miniapp",
            &json!({ "start_param": "simulate_fail" }),
            caller,
        )
        .await
        .expect_err("desktop launch failure must return Err");
    assert!(
        fail_err.contains("502 Bad Gateway"),
        "expected exact desktop failure message, got: {fail_err}"
    );

    let cmds = tokio::time::timeout(Duration::from_secs(3), client_responder)
        .await
        .expect("responder finished")
        .expect("responder join");
    assert_eq!(cmds.len(), 3);
    assert_eq!(cmds[0].operation, "discover");
    assert_eq!(cmds[0].app_id.as_deref(), Some("com.fabushi.global-dharma"));
    assert_eq!(cmds[0].arguments["open_in_ui"], true);
    assert_eq!(cmds[0].arguments["start_param"], "sutra_diamond");
    assert_eq!(cmds[1].short_name, "fabushi");
}

#[tokio::test]
async fn test_webmcp_s1_full_bounded_queue_fast_fallback_even_with_event_bus() {
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand;
    use gpui_telegram_proto::ws::WsServerFrame;

    let dir = TempDirGuard::new("webmcp_s1_event_bus");
    let (state, app) = open_durable(&dir);
    let (uid, _tok) = reg(&app, "webmcp_s1_user").await;
    let user_id = UserId(uid);

    // AppState always attaches InProcessEventBus -> has_event_bus() is true.
    assert!(
        state.gateway_hub.has_event_bus(),
        "AppState attaches InProcessEventBus by default"
    );

    // Register a bounded channel with capacity 1 and saturate it so `!is_closed()` is true
    // (has_connected_user == true) while the WebMCP dispatch try_send fails -> delivered == 0.
    let (tx, _rx_kept_alive) = tokio::sync::mpsc::channel::<WsServerFrame>(1);
    tx.try_send(WsServerFrame::Pong { nonce: 1 })
        .expect("fill 1-slot channel");
    state
        .gateway_hub
        .register_bounded_session(user_id, Some("sess_full".to_string()), tx);
    assert!(state.gateway_hub.has_connected_user(user_id));

    let started = std::time::Instant::now();
    let res = state
        .webmcp_broker
        .dispatch_to_client(
            user_id,
            MiniAppWebMcpCommand {
                request_id: "wmcp_s1_full_1".to_string(),
                bot_username: "fabushi_bot".to_string(),
                short_name: "fabushi".to_string(),
                app_id: Some("com.fabushi.global-dharma".to_string()),
                operation: "discover".to_string(),
                ..Default::default()
            },
            Duration::from_secs(10),
        )
        .await
        .expect("delivered == 0 must return Ok(None), not timeout Err");
    assert!(res.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "delivered == 0 must fall back immediately even with event_bus, took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn test_webmcp_s2_server_sends_rfc6455_ping_and_closes_evicted_slow_consumer() {
    use futures::StreamExt;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::ws::WsServerFrame;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let dir = TempDirGuard::new("webmcp_s2_ws_ping_evict");
    let cfg = ServerConfig {
        database_url: dir.0.join("ws_s2.db").to_string_lossy().into_owned(),
        media_storage_path: dir.0.join("cas").to_string_lossy().into_owned(),
        ws_heartbeat_interval_secs: 1,
        ws_inactivity_timeout_secs: 15,
        ..Default::default()
    };
    let state = Arc::new(AppState::try_new(cfg).unwrap());
    let app = build_router_with_state(Arc::clone(&state));
    let (uid, token) = reg(&app, "webmcp_s2_user").await;
    let user_id = UserId(uid);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let srv_task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    // 1. Live client receives periodic RFC 6455 Message::Ping from server heartbeat_timer.
    let ws_url = format!("ws://{addr}/api/v1/ws?token={token}");
    let (mut ws_ping_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect ping ws");
    let mut saw_rfc6455_ping = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, ws_ping_stream.next()).await {
            Ok(Some(Ok(WsMessage::Ping(_)))) => {
                saw_rfc6455_ping = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            _ => break,
        }
    }
    assert!(
        saw_rfc6455_ping,
        "server must emit periodic RFC 6455 Message::Ping frames"
    );
    drop(ws_ping_stream);
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.gateway_hub.user_connection_count(user_id) > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("ping ws unregistered cleanly");

    // 2. Slow consumer whose bounded outbound queue overflows gets actively closed on eviction.
    let (mut ws_slow, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect slow ws");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !state.gateway_hub.has_connected_user(user_id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slow ws registered");

    let big_payload = "x".repeat(4096);
    for i in 0..4096u64 {
        state.gateway_hub.broadcast_to_user(
            user_id,
            WsServerFrame::Error {
                code: 503,
                message: format!("{i}:{big_payload}"),
                details: None,
            },
        );
        if !state.gateway_hub.has_connected_user(user_id) {
            break;
        }
    }
    assert!(
        !state.gateway_hub.has_connected_user(user_id),
        "overflowed slow consumer must be evicted from GatewayHub"
    );

    // Draining the evicted client stream must terminate promptly with Close/EOF instead of hanging.
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(item) = ws_slow.next().await {
            match item {
                Ok(WsMessage::Close(_)) | Err(_) => return true,
                Ok(_) => continue,
            }
        }
        true
    })
    .await
    .unwrap_or(false);
    assert!(
        closed,
        "evicted slow consumer WebSocket must be actively closed by server"
    );

    let _ = shutdown_tx.send(());
    state.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
}

#[tokio::test]
async fn test_webmcp_s3_multi_socket_aggregation_and_capable_session_routing() {
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::miniapp_contracts::{
        MiniAppControlMode, MiniAppWebMcpCommand, MiniAppWebMcpResponse,
    };
    use gpui_telegram_proto::sync::UpdateEvent;
    use gpui_telegram_proto::ws::WsServerFrame;

    let dir = TempDirGuard::new("webmcp_s3_multi_socket");
    let (state, app) = open_durable(&dir);
    let (uid, _tok) = reg(&app, "webmcp_s3_user").await;
    let user_id = UserId(uid);

    let (mobile_tx, mut mobile_rx) = tokio::sync::mpsc::unbounded_channel();
    let (desktop_tx, mut desktop_rx) = tokio::sync::mpsc::unbounded_channel();
    state
        .gateway_hub
        .register_session(user_id, Some("sess_mobile".to_string()), mobile_tx);
    state
        .gateway_hub
        .register_session(user_id, Some("sess_desktop".to_string()), desktop_tx);

    // 3a. Two untagged sockets: socket 1 returns error first, socket 2 returns ok=true -> resolves ok=true!
    let broker_bg = state.webmcp_broker.clone();
    let dispatch_handle = tokio::spawn({
        let broker = state.webmcp_broker.clone();
        async move {
            broker
                .dispatch_to_client(
                    user_id,
                    MiniAppWebMcpCommand {
                        request_id: "wmcp_s3_ok_wins".to_string(),
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        app_id: Some("com.fabushi.global-dharma".to_string()),
                        operation: "call_tool".to_string(),
                        tool_name: Some("fabushi_get_status".to_string()),
                        ..Default::default()
                    },
                    Duration::from_secs(3),
                )
                .await
        }
    });

    // Wait until both sockets received the command.
    async fn wait_cmd(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<gpui_telegram_proto::ws::WsServerFrame>,
    ) -> gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await {
                Ok(Some(gpui_telegram_proto::ws::WsServerFrame::Update(
                    gpui_telegram_proto::sync::UpdateEvent::MiniAppWebMcpCommand(c),
                ))) => {
                    return c;
                }
                Ok(Some(_)) => continue,
                other => panic!("expected MiniAppWebMcpCommand, got {other:?}"),
            }
        }
    }
    let c1 = wait_cmd(&mut mobile_rx).await;
    let c2 = wait_cmd(&mut desktop_rx).await;
    assert_eq!(c1.request_id, "wmcp_s3_ok_wins");
    assert_eq!(c2.request_id, "wmcp_s3_ok_wins");

    // Mobile replies error first -> buffered, does not fail RPC.
    assert!(broker_bg.resolve_rpc_response(
        user_id,
        MiniAppWebMcpResponse {
            request_id: "wmcp_s3_ok_wins".to_string(),
            ok: false,
            error: Some("desktop_webview_unavailable".to_string()),
            control_mode: MiniAppControlMode::Idle,
            ..Default::default()
        },
    ));
    // Desktop replies success -> resolves immediately with ok == true.
    assert!(broker_bg.resolve_rpc_response(
        user_id,
        MiniAppWebMcpResponse {
            request_id: "wmcp_s3_ok_wins".to_string(),
            ok: true,
            result: json!({ "is_transferring": true }),
            control_mode: MiniAppControlMode::AiControlling,
            ..Default::default()
        },
    ));
    let res_ok = dispatch_handle
        .await
        .unwrap()
        .expect("rpc ok")
        .expect("some resp");
    assert!(res_ok.ok);
    assert_eq!(res_ok.result["is_transferring"], true);

    // 3b. Both sockets reply error -> resolves immediately with preferred concrete error.
    let dispatch_all_err = tokio::spawn({
        let broker = state.webmcp_broker.clone();
        async move {
            broker
                .dispatch_to_client(
                    user_id,
                    MiniAppWebMcpCommand {
                        request_id: "wmcp_s3_all_err".to_string(),
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        operation: "discover".to_string(),
                        ..Default::default()
                    },
                    Duration::from_secs(3),
                )
                .await
        }
    });
    let _ = wait_cmd(&mut mobile_rx).await;
    let _ = wait_cmd(&mut desktop_rx).await;
    assert!(broker_bg.resolve_rpc_response(
        user_id,
        MiniAppWebMcpResponse {
            request_id: "wmcp_s3_all_err".to_string(),
            ok: false,
            error: Some("desktop_webview_unavailable".to_string()),
            ..Default::default()
        },
    ));
    assert!(broker_bg.resolve_rpc_response(
        user_id,
        MiniAppWebMcpResponse {
            request_id: "wmcp_s3_all_err".to_string(),
            ok: false,
            error: Some("Mini App 502 Bad Gateway".to_string()),
            ..Default::default()
        },
    ));
    let res_err = dispatch_all_err
        .await
        .unwrap()
        .expect("rpc ok")
        .expect("some err resp");
    assert!(!res_err.ok);
    assert_eq!(res_err.error.as_deref(), Some("Mini App 502 Bad Gateway"));

    // 3c. Socket 1 returns error while socket 2 hangs -> timeout returns stored error instead of generic timeout.
    let dispatch_partial_timeout = tokio::spawn({
        let broker = state.webmcp_broker.clone();
        async move {
            broker
                .dispatch_to_client(
                    user_id,
                    MiniAppWebMcpCommand {
                        request_id: "wmcp_s3_partial_err".to_string(),
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        operation: "discover".to_string(),
                        ..Default::default()
                    },
                    Duration::from_millis(150),
                )
                .await
        }
    });
    let _ = wait_cmd(&mut mobile_rx).await;
    let _ = wait_cmd(&mut desktop_rx).await;
    assert!(broker_bg.resolve_rpc_response(
        user_id,
        MiniAppWebMcpResponse {
            request_id: "wmcp_s3_partial_err".to_string(),
            ok: false,
            error: Some("WebView crashed on load".to_string()),
            ..Default::default()
        },
    ));
    let res_partial = dispatch_partial_timeout
        .await
        .unwrap()
        .expect("should return best stored error rather than generic timeout")
        .expect("some error resp");
    assert!(!res_partial.ok);
    assert_eq!(res_partial.error.as_deref(), Some("WebView crashed on load"));

    // 3d. Once sess_desktop is tagged WebMCP-capable, commands route ONLY to desktop, not mobile.
    state
        .gateway_hub
        .mark_user_session_webmcp_capable(user_id, "sess_desktop");
    while mobile_rx.try_recv().is_ok() {}
    while desktop_rx.try_recv().is_ok() {}

    let dispatch_targeted = tokio::spawn({
        let broker = state.webmcp_broker.clone();
        async move {
            broker
                .dispatch_to_client(
                    user_id,
                    MiniAppWebMcpCommand {
                        request_id: "wmcp_s3_targeted".to_string(),
                        bot_username: "fabushi_bot".to_string(),
                        short_name: "fabushi".to_string(),
                        operation: "discover".to_string(),
                        ..Default::default()
                    },
                    Duration::from_secs(2),
                )
                .await
        }
    });
    let desktop_cmd = wait_cmd(&mut desktop_rx).await;
    assert_eq!(desktop_cmd.request_id, "wmcp_s3_targeted");
    // Mobile must NOT receive MiniAppWebMcpCommand.
    while let Ok(frame) = mobile_rx.try_recv() {
        assert!(
            !matches!(
                frame,
                WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(_))
            ),
            "non-capable mobile socket must not receive WebMCP command when desktop socket is tagged"
        );
    }
    assert!(broker_bg.resolve_rpc_response(
        user_id,
        MiniAppWebMcpResponse {
            request_id: "wmcp_s3_targeted".to_string(),
            ok: true,
            ..Default::default()
        },
    ));
    let res_targeted = dispatch_targeted
        .await
        .unwrap()
        .expect("targeted rpc ok")
        .expect("some resp");
    assert!(res_targeted.ok);
}

#[tokio::test]
async fn test_webmcp_s4_s5_hybrid_fallback_on_timeout_and_call_tool_app_id_open_in_ui() {
    use gpui_telegram_agent::hermes::toolsets::{PlatformImBridge, PlatformImCaller};
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::sync::UpdateEvent;
    use gpui_telegram_proto::ws::WsServerFrame;
    use gpui_telegram_server::hermes_im_bridge::ServerPlatformImBridge;
    use std::sync::{OnceLock, Weak};

    let dir = TempDirGuard::new("webmcp_s4_s5_hybrid");
    let (state, app) = open_durable(&dir);
    let (uid, _tok) = reg(&app, "webmcp_s4_user").await;
    let user_id = UserId(uid);

    // Seed flagship Hybrid MiniApp (`@fabushi_bot/fabushi`, server_action_url on loopback so fallback
    // invocation is deterministically observable offline without external network).
    let fabushi_bot = state
        .db
        .create_registered_bot(
            uid as i64,
            "fabushi_bot",
            "全球法布施",
            "Global Dharma",
            "About",
            "Persona",
            "",
            "",
            "[]",
            false,
            true,
        )
        .expect("create fabushi_bot");
    let mut hybrid_manifest =
        fabushi_miniapp::fabushi_miniapp_capability_manifest(Some("http://127.0.0.1:19991"));
    hybrid_manifest["server_action_url"] =
        json!("http://127.0.0.1:19991/api/v1/fabushi-miniapp/agent-action");
    let fabushi_app = state
        .db
        .create_or_upsert_mini_app_with_options(
            fabushi_bot.bot_user_id,
            "fabushi_bot",
            "fabushi",
            "全球法布施",
            "Global Dharma Mini App",
            "community",
            "🪷",
            Some("https://fabushi.app/"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed fabushi");
    state
        .db
        .update_mini_app_manifest(
            &fabushi_app.app_id,
            &hybrid_manifest.to_string(),
            "",
            1_765_000_000,
        )
        .expect("set hybrid manifest");

    // Seed pure WebMCP MiniApp (no server_action_url) -> must fail closed on timeout!
    let pure_bot = state
        .db
        .create_registered_bot(
            uid as i64,
            "pure_webmcp_bot",
            "Pure WebMCP",
            "Pure",
            "About",
            "Persona",
            "",
            "",
            "[]",
            false,
            true,
        )
        .expect("create pure_bot");
    let _pure_app = state
        .db
        .create_or_upsert_mini_app_with_options(
            pure_bot.bot_user_id,
            "pure_webmcp_bot",
            "pure",
            "Pure App",
            "Pure WebMCP App",
            "utility",
            "🧩",
            Some("https://pure.example.com/"),
            "{}",
            true,
            true,
            false,
            "",
            "",
            None,
            false,
        )
        .expect("seed pure app");

    // Connect a silent socket that receives commands but never replies (forces RPC timeout).
    let (silent_tx, mut silent_rx) = tokio::sync::mpsc::unbounded_channel();
    state.gateway_hub.register(user_id, silent_tx);

    let bridge = ServerPlatformImBridge::new(
        state.db.clone(),
        state.message_pipeline.clone(),
        state.pts_engine.clone(),
        Arc::downgrade(&state.gateway_hub),
        Weak::new(),
        Weak::new(),
        Arc::downgrade(&state.webmcp_broker),
        Weak::new(),
        Weak::new(),
        Arc::new(OnceLock::new()),
    )
    .with_webmcp_rpc_timeout(Duration::from_millis(80));

    let hybrid_caller = PlatformImCaller {
        user_id: Some(uid),
        chat_id: None,
        bot_id: Some(fabushi_bot.bot_user_id),
        bound_agent_id: None,
        session_id: "sess_s4_hybrid".to_string(),
    };

    // 1. Hybrid tool timeout attempts ServerAction fallback AND populates app_id + open_in_ui=true.
    let hybrid_err = bridge
        .execute_im_tool(
            "webmcp_call_tool",
            &json!({
                "tool_name": "fabushi_get_status",
                "arguments": {}
            }),
            hybrid_caller.clone(),
        )
        .await
        .expect_err("loopback ServerAction fallback fails SSRF after timeout");
    assert!(
        hybrid_err.contains("服务端 Hybrid 兜底执行亦失败"),
        "expected Hybrid ServerAction fallback attempt on timeout, got: {hybrid_err}"
    );
    let mut saw_hybrid_cmd = None;
    while let Ok(frame) = silent_rx.try_recv() {
        if let WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(c)) = frame {
            saw_hybrid_cmd = Some(c);
        }
    }
    let hybrid_cmd = saw_hybrid_cmd.expect("dispatched webmcp_call_tool command");
    assert_eq!(
        hybrid_cmd.app_id.as_deref(),
        Some("com.fabushi.global-dharma")
    );
    assert_eq!(hybrid_cmd.arguments["open_in_ui"], true);

    // 2. Explicit open_in_ui=false is respected on webmcp_call_tool.
    let _ = bridge
        .execute_im_tool(
            "webmcp_call_tool",
            &json!({
                "tool_name": "fabushi_get_status",
                "open_in_ui": false,
                "arguments": {}
            }),
            hybrid_caller,
        )
        .await;
    let mut saw_opt_out_cmd = None;
    while let Ok(frame) = silent_rx.try_recv() {
        if let WsServerFrame::Update(UpdateEvent::MiniAppWebMcpCommand(c)) = frame {
            saw_opt_out_cmd = Some(c);
        }
    }
    let opt_out_cmd = saw_opt_out_cmd.expect("dispatched opt-out command");
    assert_eq!(opt_out_cmd.arguments["open_in_ui"], false);

    // 3. Pure WebMCP tool (no ServerAction endpoint) fails closed on timeout without fallback.
    let pure_caller = PlatformImCaller {
        user_id: Some(uid),
        chat_id: None,
        bot_id: Some(pure_bot.bot_user_id),
        bound_agent_id: None,
        session_id: "sess_s4_pure".to_string(),
    };
    let pure_err = bridge
        .execute_im_tool(
            "webmcp_call_tool",
            &json!({
                "tool_name": "custom_pure_tool",
                "arguments": {}
            }),
            pure_caller,
        )
        .await
        .expect_err("pure WebMCP tool must fail closed on timeout");
    assert!(
        pure_err.contains("桌面窗口未在超时时间内响应")
            && !pure_err.contains("服务端 Hybrid 兜底执行亦失败"),
        "pure WebMCP tool must fail closed directly without ServerAction fallback, got: {pure_err}"
    );
}
