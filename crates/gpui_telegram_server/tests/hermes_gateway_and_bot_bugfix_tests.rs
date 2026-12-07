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

// ============================================================================
// Fabushi First-Party AI Subscription v2.14.0 Gateway & Bot Fallback E2E Tests
// ============================================================================

static GATEWAY_ENV_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

fn gateway_env_mutex() -> &'static tokio::sync::Mutex<()> {
    GATEWAY_ENV_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct ScopedGatewayEnv {
    saved: Vec<(String, Option<String>)>,
}

impl ScopedGatewayEnv {
    fn set(pairs: &[(&str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            saved.push(((*k).to_string(), std::env::var(k).ok()));
            unsafe {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        Self { saved }
    }

    fn clear_all_hosted() -> Self {
        Self::set(&[
            ("FABUSHI_HOSTED_UPSTREAMS_JSON", None),
            ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", None),
            ("FABUSHI_HOSTED_UPSTREAM_API_KEY", None),
            ("FABUSHI_HOSTED_UPSTREAM_KIND", None),
            ("DEEPSEEK_API_KEY", None),
            ("OPENAI_API_KEY", None),
            ("ANTHROPIC_API_KEY", None),
            ("GEMINI_API_KEY", None),
            ("GOOGLE_API_KEY", None),
            ("OPENROUTER_API_KEY", None),
            ("DASHSCOPE_API_KEY", None),
            ("QWEN_API_KEY", None),
            ("ZHIPU_API_KEY", None),
            ("MOONSHOT_API_KEY", None),
            ("MINIMAX_API_KEY", None),
            ("XAI_API_KEY", None),
            ("FREE_DAILY_REQUEST_LIMIT", None),
        ])
    }
}

impl Drop for ScopedGatewayEnv {
    fn drop(&mut self) {
        for (k, prev) in self.saved.iter().rev() {
            unsafe {
                match prev {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

fn open_durable_with_private_nets(
    dir: &TempDirGuard,
    ssrf_allow_private_nets: bool,
) -> (Arc<gpui_telegram_server::server::AppState>, axum::Router) {
    let mut cfg = ServerConfig {
        database_url: dir
            .0
            .join("hermes_server.db")
            .to_string_lossy()
            .into_owned(),
        media_storage_path: dir.0.join("cas").to_string_lossy().into_owned(),
        public_base_url: "https://cloud.fabushi.example".to_string(),
        ssrf_allow_private_nets,
        ..ServerConfig::default()
    };
    cfg.expose_debug_otp = false;
    let state = Arc::new(AppState::try_new(cfg).expect("open server"));
    let app = build_router_with_state(Arc::clone(&state));
    (state, app)
}

#[tokio::test]
async fn test_fabushi_first_party_session_and_legacy_device_connect_without_external_call() {
    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let dir = TempDirGuard::new("fabushi_first_party_connect");
    let (_state, app) = open_durable_with_private_nets(&dir, false);
    let (_uid, tok) = reg(&app, "alice_first_party").await;

    // 1. Zero-config first-party session connect via POST /api/v1/integrations/fabushi/connect/external
    let (st_ext, ext_val) = api(
        &app,
        Method::POST,
        "/api/v1/integrations/fabushi/connect/external",
        Some(&tok),
        Some(json!({ "method_id": "session" })),
    )
    .await;
    assert_eq!(st_ext, StatusCode::CREATED, "connect/external: {ext_val}");
    assert_eq!(ext_val["integration_id"], "fabushi");
    assert_eq!(ext_val["method_id"], "session");
    assert_eq!(ext_val["active"], true);
    assert_eq!(ext_val["metadata"]["first_party"], true);
    assert_eq!(
        ext_val["metadata"]["inference_base_url"],
        "https://cloud.fabushi.example/api/v1/inference/openai/v1"
    );
    let cred_id = ext_val["credential_id"]
        .as_str()
        .expect("credential_id")
        .to_string();

    // 2. Re-connecting is idempotent (reuses the same session credential without duplicating).
    let (st_ext2, ext_val2) = api(
        &app,
        Method::POST,
        "/api/v1/integrations/fabushi/connect/external",
        Some(&tok),
        Some(json!({ "method_id": "session" })),
    )
    .await;
    assert_eq!(st_ext2, StatusCode::CREATED);
    assert_eq!(ext_val2["credential_id"].as_str(), Some(cred_id.as_str()));

    // 3. Legacy desktop client calling POST /api/v1/integrations/fabushi/connect/oauth
    //    with `method_id: "device"` succeeds immediately WITHOUT calling nonexistent /auth/device/code!
    let (st_oauth, oauth_val) = api(
        &app,
        Method::POST,
        "/api/v1/integrations/fabushi/connect/oauth",
        Some(&tok),
        Some(json!({ "method_id": "device" })),
    )
    .await;
    assert_eq!(st_oauth, StatusCode::OK, "legacy device fallback: {oauth_val}");
    assert_eq!(
        oauth_val["url"],
        "https://cloud.fabushi.example/api/v1/inference/openai/v1"
    );
    assert!(oauth_val["user_code"].is_null());
    let attempt_id = oauth_val["attempt_id"].as_str().expect("attempt_id");

    let (st_poll, poll_val) = api(
        &app,
        Method::GET,
        &format!("/api/v1/integrations/fabushi/connect/oauth/{attempt_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_poll, StatusCode::OK, "poll attempt: {poll_val}");
    assert_eq!(poll_val["status"], "complete");
    assert_eq!(poll_val["credential_id"].as_str(), Some(cred_id.as_str()));

    // 4. Magpie state synced with real public_base_url inference URL & real catalog model (NEVER api.fabushi.ai or fabushi-go!).
    let (st_state, magpie_state) = api(
        &app,
        Method::GET,
        "/api/v1/hermes/magpie/state",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_state, StatusCode::OK);
    let providers = magpie_state["providers"].as_array().expect("providers");
    let fabushi_prov = providers
        .iter()
        .find(|p| p["provider_id"] == "fabushi")
        .expect("fabushi provider registered");
    assert_eq!(
        fabushi_prov["base_url"],
        "https://cloud.fabushi.example/api/v1/inference/openai/v1"
    );
    assert_ne!(fabushi_prov["default_model"], "fabushi-go");
    assert!(!magpie_state.to_string().contains("api.fabushi.ai"));

    // 5. Anti-SSRF: untrusted loopback server field is still rejected with 400.
    let (st_ssrf, _) = api(
        &app,
        Method::POST,
        "/api/v1/integrations/fabushi/connect/oauth",
        Some(&tok),
        Some(json!({ "method_id": "device", "fields": { "server": "http://127.0.0.1:9999" } })),
    )
    .await;
    assert_eq!(st_ssrf, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_hosted_gateway_multi_upstream_failover_model_mapping_and_circuit_breaker() {
    use axum::body::Body;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::db::billing_store::personal_workspace_id;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let primary_hits = Arc::new(AtomicUsize::new(0));
    let primary_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let backup_hits = Arc::new(AtomicUsize::new(0));
    let backup_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    // Mock primary upstream: returns 503 on non-streaming and 429 on streaming.
    let p_hits_cl = Arc::clone(&primary_hits);
    let p_models_cl = Arc::clone(&primary_models);
    let primary_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let hits = Arc::clone(&p_hits_cl);
            let models = Arc::clone(&p_models_cl);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if let Some(m) = body.get("model").and_then(Value::as_str) {
                    models.lock().unwrap().push(m.to_string());
                }
                if body.get("stream").and_then(Value::as_bool).unwrap_or(false) {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        axum::Json(json!({ "error": { "message": "primary rate limited" } })),
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        axum::Json(json!({ "error": { "message": "primary overloaded" } })),
                    )
                        .into_response()
                }
            }
        }),
    );
    let p_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_addr = p_listener.local_addr().unwrap();
    let p_task = tokio::spawn(async move {
        let _ = axum::serve(p_listener, primary_app).await;
    });

    // Mock backup upstream: succeeds for both JSON and SSE and echoes its mapped model name.
    let b_hits_cl = Arc::clone(&backup_hits);
    let b_models_cl = Arc::clone(&backup_models);
    let backup_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let hits = Arc::clone(&b_hits_cl);
            let models = Arc::clone(&b_models_cl);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let req_model = body
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                models.lock().unwrap().push(req_model.clone());
                if body.get("stream").and_then(Value::as_bool).unwrap_or(false) {
                    let sse = concat!(
                        "data: {\"id\":\"cmpl_bk_sse\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"BACKUP_STREAM_OK\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"cmpl_bk_sse\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500,\"total_tokens\":1500}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    axum::http::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                } else {
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "id": format!("cmpl_bk_{}", hits.load(Ordering::SeqCst)),
                            "object": "chat.completion",
                            "model": req_model,
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "BACKUP_JSON_OK" },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": 10000,
                                "completion_tokens": 5000,
                                "total_tokens": 15000
                            }
                        })),
                    )
                        .into_response()
                }
            }
        }),
    );
    let b_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_addr = b_listener.local_addr().unwrap();
    let b_task = tokio::spawn(async move {
        let _ = axum::serve(b_listener, backup_app).await;
    });

    let upstreams_json = json!([
        {
            "id": "primary-ds",
            "kind": "deepseek",
            "base_url": format!("http://{p_addr}/v1"),
            "api_keys": ["sk-primary-1"],
            "priority": 10,
            "weight": 100,
            "enabled": true,
            "model_map": { "deepseek-v3.2": "ds-primary-model" },
            "upstream_cost_multiplier_bps": 10000,
            "supports_all_models": false
        },
        {
            "id": "backup-or",
            "kind": "openrouter",
            "base_url": format!("http://{b_addr}/v1"),
            "api_keys": ["sk-backup-1"],
            "priority": 20,
            "weight": 100,
            "enabled": true,
            "model_map": { "deepseek-v3.2": "ds-backup-chat" },
            "upstream_cost_multiplier_bps": 10500,
            "supports_all_models": false
        }
    ])
    .to_string();
    let _env = ScopedGatewayEnv::set(&[("FABUSHI_HOSTED_UPSTREAMS_JSON", Some(&upstreams_json))]);

    let dir = TempDirGuard::new("hosted_multi_failover");
    let (state, app) = open_durable_with_private_nets(&dir, true);
    let (uid, tok) = reg(&app, "failover_user").await;
    let ws_id = personal_workspace_id(UserId(uid));
    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "failover_user")
        .unwrap();
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            10_000_000,
            0,
            Some("failover_topup"),
            None,
            "Credit $10",
        )
        .unwrap();

    // 1. Non-stream request: primary fails 503 -> automatic failover to backup -> 200 OK with logical model!
    let (st1, res1) = api(
        &app,
        Method::POST,
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "Hello failover" }]
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "non-stream failover: {res1}");
    assert_eq!(res1["model"], "deepseek-v3.2");
    assert_eq!(res1["choices"][0]["message"]["content"], "BACKUP_JSON_OK");
    assert_eq!(primary_hits.load(Ordering::SeqCst), 1);
    assert_eq!(backup_hits.load(Ordering::SeqCst), 1);
    assert_eq!(primary_models.lock().unwrap().as_slice(), &["ds-primary-model"]);
    assert_eq!(backup_models.lock().unwrap().as_slice(), &["ds-backup-chat"]);
    assert!(!state
        .hosted_upstream_health
        .is_healthy("primary-ds", chrono::Utc::now().timestamp_millis()));
    assert!(state
        .hosted_upstream_health
        .is_healthy("backup-or", chrono::Utc::now().timestamp_millis()));

    // Verify upstream_cost_micros (1.05x) and caller_kind='gateway' were recorded in billing_usage_events.
    let (list_cost, upstream_cost, caller_kind): (i64, i64, String) = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT list_cost_micros, upstream_cost_micros, caller_kind FROM billing_usage_events WHERE workspace_id = ?1 ORDER BY created_at_ms DESC LIMIT 1",
                [&ws_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert!(list_cost > 0, "expected positive list cost");
    assert!(
        upstream_cost > list_cost,
        "expected 10500 bps multiplier to yield upstream_cost ({upstream_cost}) > list_cost ({list_cost})"
    );
    assert_eq!(caller_kind, "gateway");

    // 2. Immediate second request: primary-ds is in circuit-breaker cooldown, so it MUST be skipped!
    let (st2, res2) = api(
        &app,
        Method::POST,
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "deepseek-v3.2",
            "messages": [{ "role": "user", "content": "Second call while primary cooled down" }]
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "cooldown routing: {res2}");
    assert_eq!(
        primary_hits.load(Ordering::SeqCst),
        1,
        "cooled-down primary must NOT be hit again"
    );
    assert_eq!(backup_hits.load(Ordering::SeqCst), 2);

    // 3. Pre-first-byte streaming failover: reset breaker, primary returns 429 -> seamless SSE from backup!
    state.hosted_upstream_health.reset("primary-ds");
    let (st_sse, sse_body) = api_raw(
        &app,
        Method::POST,
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some("text/event-stream"),
        Some(json!({
            "model": "deepseek-v3.2",
            "stream": true,
            "messages": [{ "role": "user", "content": "Stream failover test" }]
        })),
    )
    .await;
    assert_eq!(st_sse, StatusCode::OK, "stream failover: {sse_body}");
    assert!(sse_body.contains("BACKUP_STREAM_OK"), "got: {sse_body}");
    assert!(sse_body.contains("\"deepseek-v3.2\""), "logical model preserved: {sse_body}");
    assert!(sse_body.contains("data: [DONE]"));
    assert_eq!(primary_hits.load(Ordering::SeqCst), 2);
    assert_eq!(backup_hits.load(Ordering::SeqCst), 3);

    // 4. Unroutable model (no upstream configured for claude-opus-4.5) returns honest 503 and leaks 0 reservations.
    let (st_unrouted, unrouted_val) = api(
        &app,
        Method::POST,
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "claude-opus-4.5",
            "messages": [{ "role": "user", "content": "No upstream for opus" }]
        })),
    )
    .await;
    assert_eq!(st_unrouted, StatusCode::SERVICE_UNAVAILABLE, "got: {unrouted_val}");
    assert_eq!(unrouted_val["error"], "provider_not_configured");
    let leaked: i64 = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM billing_usage_reservations WHERE workspace_id = ?1 AND state = 'reserved'",
                [&ws_id],
                |r| r.get(0),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert_eq!(leaked, 0, "failed unrouted request must release reservation cleanly");

    p_task.abort();
    b_task.abort();
}

#[tokio::test]
async fn test_partial_streaming_settlement_charges_midstream_disconnect_and_releases_zero_byte_abort() {
    use axum::body::Body;
    use axum::routing::post;
    use futures::StreamExt;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::db::billing_store::personal_workspace_id;

    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    // Controlled SSE mock: when prompt contains "STALL_ZERO", emits 0 chunks and stalls;
    // otherwise emits 2 large text deltas (~180 bytes) and then stalls indefinitely.
    let mock_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| async move {
            let prompt = body.to_string();
            let stall_zero = prompt.contains("STALL_ZERO");
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(8);
            tokio::spawn(async move {
                if !stall_zero {
                    let chunk1 = format!(
                        "data: {}\n\n",
                        json!({
                            "id": "cmpl_partial_1",
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": "Partial streamed answer chunk one with plenty of characters so estimated output tokens are clearly non-zero. " },
                                "finish_reason": Value::Null
                            }]
                        })
                    );
                    let _ = tx.send(Ok(axum::body::Bytes::from(chunk1))).await;
                    let chunk2 = format!(
                        "data: {}\n\n",
                        json!({
                            "id": "cmpl_partial_1",
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": { "content": "Second streamed delta before client aborts connection mid-flight." },
                                "finish_reason": Value::Null
                            }]
                        })
                    );
                    let _ = tx.send(Ok(axum::body::Bytes::from(chunk2))).await;
                }
                // Hold stream open until the client disconnects / drops the body.
                tokio::time::sleep(Duration::from_secs(30)).await;
                drop(tx);
            });
            let body_stream = futures::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });
            axum::http::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(body_stream))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let mock_base = format!("http://{addr}");
    let _env = ScopedGatewayEnv::set(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&mock_base)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-partial-test")),
    ]);

    let dir = TempDirGuard::new("partial_stream_settlement");
    let (state, app) = open_durable_with_private_nets(&dir, true);
    let (uid, tok) = reg(&app, "partial_stream_user").await;
    let ws_id = personal_workspace_id(UserId(uid));
    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "partial_stream_user")
        .unwrap();
    let initial_balance = 10_000_000i64;
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            initial_balance,
            0,
            Some("partial_topup"),
            None,
            "Credit $10",
        )
        .unwrap();

    // Case A: Client reads first SSE text chunk, then disconnects mid-stream -> MUST settle partial charge!
    let req_a = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/inference/openai/v1/chat/completions")
        .header("authorization", format!("Bearer {tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "claude-sonnet-4.5",
                "stream": true,
                "messages": [{ "role": "user", "content": "Generate a long explanation that I will abort mid-stream." }]
            })
            .to_string(),
        ))
        .unwrap();
    let resp_a = app.clone().oneshot(req_a).await.unwrap();
    assert_eq!(resp_a.status(), StatusCode::OK);
    let mut body_stream_a = resp_a.into_body().into_data_stream();
    let first_frame = tokio::time::timeout(Duration::from_secs(3), body_stream_a.next())
        .await
        .expect("received first chunk")
        .expect("chunk present")
        .expect("chunk ok");
    let first_str = String::from_utf8_lossy(&first_frame);
    assert!(
        first_str.contains("Partial streamed answer chunk one"),
        "unexpected first frame: {first_str}"
    );
    // Simulate client disconnecting at 50% completion before [DONE].
    drop(body_stream_a);

    let ws_after_a = state.db.billing_get_workspace(&ws_id).unwrap().unwrap();
    assert!(
        ws_after_a.credit_balance_micros < initial_balance,
        "mid-stream disconnect after emitted output MUST charge partial usage (balance stayed {})",
        ws_after_a.credit_balance_micros
    );
    let (captured_events, output_tokens, charged_micros): (i64, i64, i64) = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(output_tokens), 0), COALESCE(SUM(charged_micros), 0)
                 FROM billing_usage_events WHERE workspace_id = ?1",
                [&ws_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert_eq!(captured_events, 1);
    assert!(output_tokens > 0, "expected estimated partial output tokens > 0");
    assert!(charged_micros > 0, "expected partial charged_micros > 0");

    // Case B: Upstream emits 0 bytes and client drops connection -> MUST release cleanly with $0 charge!
    let balance_before_b = ws_after_a.credit_balance_micros;
    let req_b = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/inference/openai/v1/chat/completions")
        .header("authorization", format!("Bearer {tok}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "claude-sonnet-4.5",
                "stream": true,
                "messages": [{ "role": "user", "content": "STALL_ZERO" }]
            })
            .to_string(),
        ))
        .unwrap();
    let resp_b_fut = app.clone().oneshot(req_b);
    // First-chunk peek in failover loop will wait for upstream; abort request before any byte arrives!
    let timed_out = tokio::time::timeout(Duration::from_millis(250), resp_b_fut).await;
    assert!(timed_out.is_err(), "expected stalled zero-byte upstream to be aborted by client drop");

    let ws_after_b = state.db.billing_get_workspace(&ws_id).unwrap().unwrap();
    assert_eq!(
        ws_after_b.credit_balance_micros, balance_before_b,
        "zero-byte disconnect must charge $0"
    );
    let active_res: i64 = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM billing_usage_reservations WHERE workspace_id = ?1 AND state = 'reserved'",
                [&ws_id],
                |r| r.get(0),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert_eq!(active_res, 0, "zero-byte disconnect must release reservation cleanly");

    mock_task.abort();
}

#[tokio::test]
async fn test_rich_inference_models_catalog_honest_availability_and_plan_tier() {
    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let dir = TempDirGuard::new("rich_inference_models");
    let (_state, app) = open_durable(&dir);
    let (_uid, tok) = reg(&app, "catalog_user").await;

    // 1. No hosted upstream configured -> hosted_gateway_ready == false, available == false.
    let (st1, v1) = api(
        &app,
        Method::GET,
        "/api/v1/inference/models",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "models unconfigured: {v1}");
    assert_eq!(v1["object"], "list");
    assert_eq!(v1["hosted_gateway_ready"], false);
    assert_eq!(v1["plan_tier"], "free");
    let data1 = v1["data"].as_array().expect("data array");
    assert!(!data1.is_empty());
    let descriptors1: Vec<gpui_telegram_proto::HostedModelDescriptor> =
        serde_json::from_value(v1["data"].clone()).expect("data deserializes as HostedModelDescriptor");
    assert!(descriptors1.iter().all(|d| !d.available));
    assert!(descriptors1.iter().any(|d| d.tier == "free" && d.is_free));
    assert!(descriptors1.iter().any(|d| d.tier == "go" && d.included_in_go));
    assert!(descriptors1.iter().any(|d| d.tier == "frontier"));
    assert!(data1.iter().all(|row| row["id"].is_string() && row["owned_by"].is_string()));

    // 2. Configure ONLY DEEPSEEK_API_KEY -> hosted_gateway_ready == true, DeepSeek & free models available,
    //    while unconfigured frontier Anthropic models honestly report available == false.
    let _env_ds = ScopedGatewayEnv::set(&[("DEEPSEEK_API_KEY", Some("sk-deepseek-catalog-test"))]);
    let (st2, v2) = api(
        &app,
        Method::GET,
        "/api/v1/inference/models",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "models with deepseek: {v2}");
    assert_eq!(v2["hosted_gateway_ready"], true);
    let descriptors2: Vec<gpui_telegram_proto::HostedModelDescriptor> =
        serde_json::from_value(v2["data"].clone()).expect("deserialize descriptors");
    let ds = descriptors2
        .iter()
        .find(|d| d.model_id == "deepseek-v3.2")
        .expect("deepseek-v3.2 in catalog");
    assert!(ds.available, "deepseek-v3.2 should be available with DEEPSEEK_API_KEY");
    assert!(ds.included_in_go);
    assert!(ds.go_monthly_cap_micros.is_some());
    assert!(ds.context_window > 0);

    let free_coder = descriptors2
        .iter()
        .find(|d| d.model_id == "fabushi-free-coder")
        .expect("fabushi-free-coder in catalog");
    assert!(free_coder.available, "free coder mapped via DeepSeek should be available");
    assert_eq!(free_coder.tier, "free");

    let opus = descriptors2
        .iter()
        .find(|d| d.model_id == "claude-opus-4.5")
        .expect("claude-opus-4.5 in catalog");
    assert!(
        !opus.available,
        "claude-opus-4.5 must honestly report available=false when only DEEPSEEK_API_KEY is set"
    );
    assert_eq!(opus.tier, "frontier");

    // 3. Attested public caller sees ONLY free models.
    let req_pub = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/inference/models")
        .header("authorization", "Bearer public")
        .header("x-fabushi-client", "fabushi-desktop/2.14")
        .body(Body::empty())
        .unwrap();
    let resp_pub = app.clone().oneshot(req_pub).await.unwrap();
    assert_eq!(resp_pub.status(), StatusCode::OK);
    let bytes_pub = axum::body::to_bytes(resp_pub.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let v_pub: Value = serde_json::from_slice(&bytes_pub).unwrap();
    let pub_descs: Vec<gpui_telegram_proto::HostedModelDescriptor> =
        serde_json::from_value(v_pub["data"].clone()).expect("public descriptors");
    assert!(!pub_descs.is_empty());
    assert!(pub_descs.iter().all(|d| d.is_free));
}

#[tokio::test]
async fn test_server_hosted_bot_fallback_meters_bot_im_and_handles_quota_exhaustion() {
    use axum::body::Body;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::db::billing_store::personal_workspace_id;

    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let mock_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| async move {
            if body.get("stream").and_then(Value::as_bool).unwrap_or(false) {
                let sse = concat!(
                    "data: {\"id\":\"cmpl_bot_im_1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hosted Fabushi Cloud reply: Rust ownership guarantees memory safety.\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"cmpl_bot_im_1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":40,\"total_tokens\":160}}\n\n",
                    "data: [DONE]\n\n"
                );
                axum::http::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap()
            } else {
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": "cmpl_bot_im_json",
                        "object": "chat.completion",
                        "model": "fabushi-free-coder",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "Hosted Fabushi Cloud non-stream reply." },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130 }
                    })),
                )
                    .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let mock_base = format!("http://{addr}");
    let _env = ScopedGatewayEnv::set(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&mock_base)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-hosted-bot-im")),
        ("FREE_DAILY_REQUEST_LIMIT", Some("1")),
    ]);

    let dir = TempDirGuard::new("hosted_bot_im_fallback");
    let (state, app) = open_durable_with_private_nets(&dir, true);
    let (uid, tok) = reg(&app, "bot_fallback_user").await;
    let ws_id = personal_workspace_id(UserId(uid));

    // Create a custom AI bot while user has NO personal BYOK provider configured.
    let (st_bot, created_bot) = api(
        &app,
        Method::POST,
        "/api/v1/contacts/add",
        Some(&tok),
        Some(json!({
            "first_name": "Hosted Assistant",
            "username": "hosted_fallback_bot",
            "is_bot": true
        })),
    )
    .await;
    assert_eq!(st_bot, StatusCode::CREATED, "create bot: {created_bot}");
    let bot_uid = created_bot["user_id"].as_u64().unwrap();
    let bot_chat_id = created_bot["chat_id"].as_i64().unwrap();

    // 1. First message routes through metered hosted gateway (`caller_kind = "bot_im"`).
    let (st_m1, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/messages"),
        Some(&tok),
        Some(json!({ "text": "Explain Rust ownership briefly", "client_nonce": 9001 })),
    )
    .await;
    assert_eq!(st_m1, StatusCode::CREATED);
    let msgs1 = poll_chat_messages_until(&app, &tok, bot_chat_id, 3).await;
    let reply1 = msgs1
        .iter()
        .filter(|m| m["is_bot_sender"] == true && m["sender_id"].as_u64() == Some(bot_uid))
        .filter_map(|m| m["text"].as_str())
        .last()
        .expect("bot reply 1");
    assert!(
        reply1.contains("Hosted Fabushi Cloud reply: Rust ownership guarantees memory safety."),
        "expected hosted upstream reply, got: {reply1}"
    );

    let (caller_kind, billing_source): (String, String) = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT caller_kind, billing_source FROM billing_usage_events WHERE workspace_id = ?1 ORDER BY created_at_ms DESC LIMIT 1",
                [&ws_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert_eq!(caller_kind, "bot_im");
    assert_eq!(billing_source, "free");

    // 2. Second message exceeds FREE_DAILY_REQUEST_LIMIT=1 -> actionable 429 quota notice + inline buttons!
    let (st_m2, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/chats/{bot_chat_id}/messages"),
        Some(&tok),
        Some(json!({ "text": "Second question after quota exhausted", "client_nonce": 9002 })),
    )
    .await;
    assert_eq!(st_m2, StatusCode::CREATED);
    let msgs2 = poll_chat_messages_until(&app, &tok, bot_chat_id, 5).await;
    let reply2 = msgs2
        .iter()
        .filter(|m| m["is_bot_sender"] == true && m["sender_id"].as_u64() == Some(bot_uid))
        .last()
        .expect("bot quota reply 2");
    let reply2_text = reply2["text"].as_str().unwrap_or("");
    assert!(
        reply2_text.contains("429") && reply2_text.contains("Fabushi Go"),
        "expected actionable 429 quota exhaustion message, got: {reply2_text}"
    );
    assert!(
        reply2["inline_keyboard"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "expected actionable upgrade/provider inline buttons on quota exhaustion: {reply2}"
    );

    mock_task.abort();
}

#[tokio::test]
async fn test_streaming_chat_completions_injects_include_usage_and_bills_when_usage_omitted() {
    use axum::body::Body;
    use axum::routing::post;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::db::billing_store::personal_workspace_id;

    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let captured_bodies = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let bodies_cl = Arc::clone(&captured_bodies);
    // Mock SSE upstream that records incoming request payloads and intentionally OMITS any
    // `usage` object from all SSE chunks despite emitting substantive streamed output.
    let mock_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let bodies = Arc::clone(&bodies_cl);
            async move {
                bodies.lock().unwrap().push(body);
                let sse = concat!(
                    "data: {\"id\":\"cmpl_no_usage_1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Streamed answer without an upstream usage block so fallback metering must trigger.\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"cmpl_no_usage_1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                );
                axum::http::Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let mock_base = format!("http://{addr}");
    let _env = ScopedGatewayEnv::set(&[
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&mock_base)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-stream-usage-test")),
    ]);

    let dir = TempDirGuard::new("stream_include_usage_fallback");
    let (state, app) = open_durable_with_private_nets(&dir, true);
    let (uid, tok) = reg(&app, "stream_usage_user").await;
    let ws_id = personal_workspace_id(UserId(uid));
    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "stream_usage_user")
        .unwrap();
    let initial_balance = 20_000_000i64;
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            initial_balance,
            0,
            Some("stream_usage_topup"),
            None,
            "Credit $20",
        )
        .unwrap();

    // 1. Streaming paid Balance call with omitted upstream usage: must inject
    //    stream_options.include_usage = true AND still bill non-zero fallback tokens!
    let (st_sse, sse_body) = api_raw(
        &app,
        Method::POST,
        "/api/v1/inference/openai/v1/chat/completions",
        Some(&tok),
        Some("text/event-stream"),
        Some(json!({
            "model": "claude-sonnet-4.5",
            "stream": true,
            "messages": [{ "role": "user", "content": "Explain why streaming usage must always be metered." }]
        })),
    )
    .await;
    assert_eq!(st_sse, StatusCode::OK, "stream balance: {sse_body}");
    assert!(sse_body.contains("Streamed answer without an upstream usage block"));
    assert!(sse_body.contains("data: [DONE]"));

    {
        let bodies = captured_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0]["stream"], json!(true));
        assert_eq!(
            bodies[0]["stream_options"]["include_usage"],
            json!(true),
            "ChatCompletions streaming request must inject stream_options.include_usage = true: {}",
            bodies[0]
        );
    }

    let ws_after_bal = state.db.billing_get_workspace(&ws_id).unwrap().unwrap();
    assert!(
        ws_after_bal.credit_balance_micros < initial_balance,
        "omitted upstream usage on non-empty stream MUST still debit credits (stayed {})",
        ws_after_bal.credit_balance_micros
    );
    let (in_toks, out_toks, charged): (i64, i64, i64) = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT input_tokens, output_tokens, charged_micros
                 FROM billing_usage_events WHERE workspace_id = ?1 ORDER BY created_at_ms DESC LIMIT 1",
                [&ws_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert!(in_toks > 0, "fallback estimated input_tokens must be > 0");
    assert!(out_toks > 0, "fallback estimated output_tokens must be > 0");
    assert!(charged > 0, "fallback charged_micros must be > 0");

    // 2. Activate Fabushi Go and verify streaming Go call with omitted upstream usage
    //    consumes non-zero Go allowance_ppm (never 0 free Go inference!).
    let (st_sub, sub_val) = api(
        &app,
        Method::POST,
        "/api/v1/billing/subscription/pay-with-credit",
        Some(&tok),
        Some(json!({ "plan_id": "go" })),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "activate go: {sub_val}");

    let (st_go_sse, go_sse_body) = api_raw(
        &app,
        Method::POST,
        "/api/v1/inference/go/v1/chat/completions",
        Some(&tok),
        Some("text/event-stream"),
        Some(json!({
            "model": "deepseek-v3.2",
            "stream": true,
            "messages": [{ "role": "user", "content": "Go streaming call with omitted usage." }]
        })),
    )
    .await;
    assert_eq!(st_go_sse, StatusCode::OK, "stream go: {go_sse_body}");
    let (go_src, go_in, go_out, go_ppm): (String, i64, i64, i64) = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT billing_source, input_tokens, output_tokens, allowance_ppm
                 FROM billing_usage_events WHERE workspace_id = ?1 ORDER BY created_at_ms DESC LIMIT 1",
                [&ws_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap();
    assert_eq!(go_src, "go");
    assert!(go_in > 0 && go_out > 0, "Go fallback tokens must be non-zero");
    assert!(go_ppm > 0, "Go omitted-usage stream must consume non-zero allowance_ppm");

    mock_task.abort();
}

#[tokio::test]
async fn test_community_feed_bot_reply_never_escalates_to_paid_credits_or_user1() {
    use axum::routing::post;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::{CommunityActorDto, CommunityPostDto};
    use gpui_telegram_server::db::billing_store::personal_workspace_id;
    use gpui_telegram_server::routes::community::bot_dispatch::generate_bot_reply_text;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let mock_hits = Arc::new(AtomicUsize::new(0));
    let requested_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hits_cl = Arc::clone(&mock_hits);
    let models_cl = Arc::clone(&requested_models);

    let mock_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let hits = Arc::clone(&hits_cl);
            let models = Arc::clone(&models_cl);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let model = body["model"].as_str().unwrap_or("unknown").to_string();
                models.lock().unwrap().push(model.clone());
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": format!("cmpl_feed_{}", hits.load(Ordering::SeqCst)),
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "Thoughtful free-tier community bot commentary on Rust async safety." },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 200, "completion_tokens": 50, "total_tokens": 250 }
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let dir = TempDirGuard::new("feed_bot_billing_isolation");
    let (state, app) = open_durable_with_private_nets(&dir, true);

    // Register UserId(1) and a separate bot owner user, both funded with $20 credits.
    let (uid1, _tok1) = reg(&app, "first_admin_user1").await;
    let (owner_uid, owner_tok) = reg(&app, "feed_bot_owner").await;
    let ws1 = personal_workspace_id(UserId(uid1));
    let ws_owner = personal_workspace_id(UserId(owner_uid));
    let initial_balance = 20_000_000i64;
    for (uid, uname, ws) in [
        (uid1, "first_admin_user1", &ws1),
        (owner_uid, "feed_bot_owner", &ws_owner),
    ] {
        state
            .db
            .billing_ensure_personal_workspace(UserId(uid), uname)
            .unwrap();
        state
            .db
            .billing_credit_workspace(
                ws,
                UserId(uid),
                "topup",
                initial_balance,
                0,
                Some(&format!("feed_topup_{uid}")),
                None,
                "Credit $20",
            )
            .unwrap();
    }

    // Create a user-owned bot via /api/v1/contacts/add.
    let (st_bot, created_bot) = api(
        &app,
        Method::POST,
        "/api/v1/contacts/add",
        Some(&owner_tok),
        Some(json!({
            "first_name": "Feed Reviewer",
            "username": "feed_reviewer_bot",
            "is_bot": true
        })),
    )
    .await;
    assert_eq!(st_bot, StatusCode::CREATED, "create bot: {created_bot}");
    let bot_uid = created_bot["user_id"].as_i64().unwrap();

    let post_dto: CommunityPostDto = serde_json::from_value(json!({
        "post_id": "post_feed_sec_1",
        "author_actor_id": "u:999",
        "author_handle": "stranger",
        "author_display_name": "Random Community Poster",
        "title": "Public community question",
        "body": "Hey bots, please write a long essay on Rust borrow checker internals."
    }))
    .unwrap();

    let unowned_bot: CommunityActorDto = serde_json::from_value(json!({
        "actor_id": "b:unowned",
        "linked_user_id": null,
        "owner_user_id": null,
        "actor_kind": "bot",
        "handle": "unowned_feed_bot",
        "display_name": "Unowned Feed Bot",
        "bot_model": "claude-sonnet-4.5"
    }))
    .unwrap();

    let system_bot: CommunityActorDto = serde_json::from_value(json!({
        "actor_id": "b:777020",
        "linked_user_id": 777020,
        "owner_user_id": null,
        "actor_kind": "bot",
        "handle": "creator_studio_bot",
        "display_name": "Creator Studio Bot",
        "bot_model": "claude-sonnet-4.5"
    }))
    .unwrap();

    let owned_bot: CommunityActorDto = serde_json::from_value(json!({
        "actor_id": format!("b:{bot_uid}"),
        "linked_user_id": bot_uid,
        "owner_user_id": owner_uid as i64,
        "actor_kind": "bot",
        "handle": "feed_reviewer_bot",
        "display_name": "Feed Reviewer",
        "bot_model": "claude-sonnet-4.5"
    }))
    .unwrap();

    // Phase 1: Hosted pool ONLY supports PAID model `claude-sonnet-4.5` (NO free models).
    let paid_only_pool = json!([{
        "id": "paid-only",
        "kind": "openai",
        "base_url": format!("http://{addr}/v1"),
        "api_keys": ["sk-paid-only"],
        "priority": 10,
        "weight": 100,
        "enabled": true,
        "model_map": { "claude-sonnet-4.5": "claude-sonnet-4.5" },
        "supports_all_models": false
    }])
    .to_string();
    {
        let _env_paid =
            ScopedGatewayEnv::set(&[("FABUSHI_HOSTED_UPSTREAMS_JSON", Some(&paid_only_pool))]);

        let _ = generate_bot_reply_text(&state, &unowned_bot, &post_dto, &[], "ping").await;
        let _ = generate_bot_reply_text(&state, &system_bot, &post_dto, &[], "ping").await;
        let _ = generate_bot_reply_text(&state, &owned_bot, &post_dto, &[], "ping").await;

        assert_eq!(
            mock_hits.load(Ordering::SeqCst),
            0,
            "community feed bots must NEVER escalate to paid models or unowned UserId(1) fallback"
        );
    }

    // Phase 2: Hosted pool supports BOTH paid `claude-sonnet-4.5` and free `fabushi-free-coder`.
    let mixed_pool = json!([{
        "id": "mixed-pool",
        "kind": "openai",
        "base_url": format!("http://{addr}/v1"),
        "api_keys": ["sk-mixed"],
        "priority": 10,
        "weight": 100,
        "enabled": true,
        "model_map": {
            "claude-sonnet-4.5": "claude-sonnet-4.5",
            "fabushi-free-coder": "fabushi-free-coder"
        },
        "supports_all_models": false
    }])
    .to_string();
    {
        let _env_mixed =
            ScopedGatewayEnv::set(&[("FABUSHI_HOSTED_UPSTREAMS_JSON", Some(&mixed_pool))]);

        // Unowned and system (owner_user_id = 0) bots must STILL not call hosted upstream or bill UserId(1).
        let _ = generate_bot_reply_text(&state, &unowned_bot, &post_dto, &[], "ping").await;
        let _ = generate_bot_reply_text(&state, &system_bot, &post_dto, &[], "ping").await;
        assert_eq!(
            mock_hits.load(Ordering::SeqCst),
            0,
            "unowned/system community bots must never invoke hosted billing"
        );

        // Owned bot with paid bot_model hint must strictly select free-tier model (`fabushi-free-coder`).
        let reply = generate_bot_reply_text(&state, &owned_bot, &post_dto, &[], "ping")
            .await
            .expect("owned bot gets free-tier hosted reply");
        assert!(reply.contains("Thoughtful free-tier community bot commentary"));
        assert_eq!(mock_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            requested_models.lock().unwrap().as_slice(),
            &["fabushi-free-coder".to_string()]
        );
    }

    // Verify UserId(1) has ZERO usage events and untouched balance; owner also has untouched balance and only `free` usage.
    let ws1_after = state.db.billing_get_workspace(&ws1).unwrap().unwrap();
    let ws_owner_after = state.db.billing_get_workspace(&ws_owner).unwrap().unwrap();
    assert_eq!(ws1_after.credit_balance_micros, initial_balance);
    assert_eq!(ws_owner_after.credit_balance_micros, initial_balance);

    let (u1_events, u0_events, owner_paid_events): (i64, i64, i64) = state
        .db
        .pool()
        .with_reader(|conn| {
            let u1: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_events WHERE workspace_id = ?1",
                    [&ws1],
                    |r| r.get(0),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            let u0: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_events WHERE user_id = 0",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            let paid: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_events WHERE workspace_id = ?1 AND (billing_source != 'free' OR charged_micros > 0)",
                    [&ws_owner],
                    |r| r.get(0),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            Ok((u1, u0, paid))
        })
        .unwrap();
    assert_eq!(u1_events, 0, "UserId(1) must have 0 community bot usage events");
    assert_eq!(u0_events, 0, "UserId(0) must have 0 community bot usage events");
    assert_eq!(owner_paid_events, 0, "bot owner must never incur paid charges from feed replies");

    mock_task.abort();
}

#[tokio::test]
async fn test_hosted_endpoint_personal_byok_fallback_does_not_deduct_credits_or_go() {
    use axum::routing::post;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::db::billing_store::personal_workspace_id;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_guard = gateway_env_mutex().lock().await;
    let _clear = ScopedGatewayEnv::clear_all_hosted();

    let hosted_hits = Arc::new(AtomicUsize::new(0));
    let personal_hits = Arc::new(AtomicUsize::new(0));

    let h_cl = Arc::clone(&hosted_hits);
    let hosted_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let hits = Arc::clone(&h_cl);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": "cmpl_hosted_ds",
                        "object": "chat.completion",
                        "model": body["model"].as_str().unwrap_or("deepseek-v3.2"),
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "HOSTED_REPLY" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 500, "completion_tokens": 200, "total_tokens": 700 }
                    })),
                )
            }
        }),
    );
    let h_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h_addr = h_listener.local_addr().unwrap();
    let h_task = tokio::spawn(async move {
        let _ = axum::serve(h_listener, hosted_app).await;
    });

    let p_cl = Arc::clone(&personal_hits);
    let personal_app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| {
            let hits = Arc::clone(&p_cl);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": "cmpl_personal_byok",
                        "object": "chat.completion",
                        "model": body["model"].as_str().unwrap_or("claude-opus-4.5"),
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "PERSONAL_BYOK_REPLY" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 2000, "completion_tokens": 1000, "total_tokens": 3000 }
                    })),
                )
            }
        }),
    );
    let p_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_addr = p_listener.local_addr().unwrap();
    let p_task = tokio::spawn(async move {
        let _ = axum::serve(p_listener, personal_app).await;
    });

    // Hosted pool ONLY routes `deepseek-v3.2` — NOT `claude-opus-4.5`.
    let upstreams_json = json!([{
        "id": "hosted-ds-only",
        "kind": "deepseek",
        "base_url": format!("http://{h_addr}/v1"),
        "api_keys": ["sk-hosted-ds"],
        "priority": 10,
        "weight": 100,
        "enabled": true,
        "model_map": { "deepseek-v3.2": "deepseek-chat" },
        "supports_all_models": false
    }])
    .to_string();
    let _env = ScopedGatewayEnv::set(&[("FABUSHI_HOSTED_UPSTREAMS_JSON", Some(&upstreams_json))]);

    let dir = TempDirGuard::new("hosted_personal_byok_fallback");
    let (state, app) = open_durable_with_private_nets(&dir, true);
    let (uid, tok) = reg(&app, "byok_fallback_user").await;
    let ws_id = personal_workspace_id(UserId(uid));
    state
        .db
        .billing_ensure_personal_workspace(UserId(uid), "byok_fallback_user")
        .unwrap();
    state
        .db
        .billing_credit_workspace(
            &ws_id,
            UserId(uid),
            "topup",
            20_000_000,
            0,
            Some("byok_fb_topup"),
            None,
            "Credit $20",
        )
        .unwrap();

    // Activate Fabushi Go ($10/mo -> $10 remaining credits + active Go windows).
    let (st_sub, sub_val) = api(
        &app,
        Method::POST,
        "/api/v1/billing/subscription/pay-with-credit",
        Some(&tok),
        Some(json!({ "plan_id": "go" })),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "activate go: {sub_val}");
    let balance_before = state
        .db
        .billing_get_workspace(&ws_id)
        .unwrap()
        .unwrap()
        .credit_balance_micros;
    assert_eq!(balance_before, 10_000_000);

    // Configure caller's own personal OpenAI-compatible BYOK provider in user_router.
    let (st_prov, prov_val) = api(
        &app,
        Method::POST,
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "personal_custom_openai",
            "api_mode": "chat_completions",
            "base_url": format!("http://{p_addr}/v1"),
            "api_key": "sk-user-personal-key",
            "default_model": "claude-opus-4.5",
            "activate": true
        })),
    )
    .await;
    assert_eq!(st_prov, StatusCode::OK, "configure personal provider: {prov_val}");

    // 1. Call hosted endpoint for `claude-opus-4.5` (absent from hosted pool -> falls back to personal user_router).
    //    MUST NOT charge Credits or Go allowance; MUST bill as `byok` with $0.00 cost.
    let req_fb = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/inference/openai/v1/chat/completions")
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-request-id", "req-personal-byok-fallback-1")
        .body(Body::from(
            json!({
                "model": "claude-opus-4.5",
                "messages": [{ "role": "user", "content": "Route through my personal key" }]
            })
            .to_string(),
        ))
        .unwrap();
    let resp_fb = app.clone().oneshot(req_fb).await.unwrap();
    assert_eq!(resp_fb.status(), StatusCode::OK);
    let fb_bytes = to_bytes(resp_fb.into_body(), usize::MAX).await.unwrap();
    let fb_val: Value = serde_json::from_slice(&fb_bytes).unwrap();
    assert_eq!(fb_val["choices"][0]["message"]["content"], "PERSONAL_BYOK_REPLY");
    assert_eq!(fb_val["usage"]["cost"].as_f64(), Some(0.0));
    assert_eq!(fb_val["usage"]["opencode"]["billing_source"], "byok");
    assert_eq!(personal_hits.load(Ordering::SeqCst), 1);
    assert_eq!(hosted_hits.load(Ordering::SeqCst), 0);

    let balance_after = state
        .db
        .billing_get_workspace(&ws_id)
        .unwrap()
        .unwrap()
        .credit_balance_micros;
    assert_eq!(
        balance_after, balance_before,
        "personal BYOK fallback must NEVER deduct paid credit balance"
    );

    let (evt_src, evt_charged, evt_ppm, leaked_res): (String, i64, i64, i64) = state
        .db
        .pool()
        .with_reader(|conn| {
            let (src, charged, ppm): (String, i64, i64) = conn
                .query_row(
                    "SELECT billing_source, charged_micros, allowance_ppm
                     FROM billing_usage_events WHERE workspace_id = ?1 ORDER BY created_at_ms DESC LIMIT 1",
                    [&ws_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            let leaked: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM billing_usage_reservations WHERE workspace_id = ?1 AND state = 'reserved'",
                    [&ws_id],
                    |r| r.get(0),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))?;
            Ok((src, charged, ppm, leaked))
        })
        .unwrap();
    assert_eq!(evt_src, "byok");
    assert_eq!(evt_charged, 0);
    assert_eq!(evt_ppm, 0);
    assert_eq!(leaked_res, 0);

    // 2. Call `/api/v1/inference/go/v1/chat/completions` for unrouted `claude-opus-4.5`:
    //    Go endpoints must NEVER fall back onto a personal key; must return 503 provider_not_configured!
    let (st_go_unrouted, go_unrouted_val) = api(
        &app,
        Method::POST,
        "/api/v1/inference/go/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "model": "claude-opus-4.5",
            "messages": [{ "role": "user", "content": "Go must not silently use personal BYOK" }]
        })),
    )
    .await;
    assert_eq!(
        st_go_unrouted,
        StatusCode::SERVICE_UNAVAILABLE,
        "Go endpoint must return 503 on unrouted model: {go_unrouted_val}"
    );
    assert_eq!(go_unrouted_val["error"], "provider_not_configured");
    assert_eq!(
        personal_hits.load(Ordering::SeqCst),
        1,
        "Go endpoint must not forward to personal BYOK provider"
    );

    h_task.abort();
    p_task.abort();
}
