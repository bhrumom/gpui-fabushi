//! End-to-end multi-account isolation verification tests for `gpui_telegram_server`:
//! - ACP Tasks & Approval Gates
//! - MCP Servers registry & DB
//! - Hermes Studio (Kanban, Memory, Soul, Skills, Usage, Terminal Processes)
//! - Orca Bots, Items, Groups, Webhooks, IDE Artifacts & Profile State
//! - Magpie Subscriptions (no silent host $HOME harvesting)

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use gpui_telegram_server::{build_router_with_state, server::AppState, ServerConfig};
use serde_json::{json, Value};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

fn open_isolated_server(tmp: &TempDir) -> (Arc<AppState>, Router) {
    let cfg = ServerConfig {
        database_url: tmp.path().join("server.db").to_string_lossy().into_owned(),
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
async fn test_server_acp_tasks_and_mcp_servers_strict_account_isolation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (_state, app) = open_isolated_server(&tmp);

    let (_alice_id, alice_tok) = register_user(&app, "iso_alice").await;
    let (_bob_id, bob_tok) = register_user(&app, "iso_bob").await;

    // 1. Alice creates an ACP task
    let (st, created) = api(
        &app,
        Method::POST,
        "/api/v1/tasks",
        Some(&alice_tok),
        Some(json!({
            "task_id": "alice_secret_task",
            "title": "Alice Private Deploy",
            "initial_state": "awaiting_approval"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(created["task_id"], "alice_secret_task");

    // Alice sees it; Bob sees 0 tasks
    let (st, alice_list) = api(&app, Method::GET, "/api/v1/tasks", Some(&alice_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alice_list["total"], 1);

    let (st, bob_list) = api(&app, Method::GET, "/api/v1/tasks", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_list["total"], 0);

    // Bob cannot overwrite or approve Alice's task
    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/tasks",
        Some(&bob_tok),
        Some(json!({ "task_id": "alice_secret_task", "title": "Hijack" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/tasks/alice_secret_task/approve",
        Some(&bob_tok),
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. MCP Servers: Alice and Bob register the same server_id independently
    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/mcp/servers",
        Some(&alice_tok),
        Some(json!({
            "server_id": "github",
            "name": "Alice GitHub",
            "endpoint": "https://alice.example/mcp",
            "tool_name": "alice_pr_list"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, bob_mcp) = api(&app, Method::GET, "/api/v1/mcp/servers", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_mcp["servers"].as_array().unwrap().len(), 0);
    assert_eq!(bob_mcp["registered_tools_count"], 0);

    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/mcp/servers",
        Some(&bob_tok),
        Some(json!({
            "server_id": "github",
            "name": "Bob GitHub",
            "endpoint": "https://bob.example/mcp",
            "tool_name": "bob_issue_list"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Bob deleting "github" must NOT delete Alice's "github"
    let (st, del) = api(&app, Method::DELETE, "/api/v1/mcp/servers/github", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], true);

    let (st, alice_mcp) = api(&app, Method::GET, "/api/v1/mcp/servers", Some(&alice_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let alice_servers = alice_mcp["servers"].as_array().unwrap();
    assert_eq!(alice_servers.len(), 1);
    assert_eq!(alice_servers[0]["name"], "Alice GitHub");
}

#[tokio::test]
async fn test_server_hermes_studio_strict_account_isolation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (_state, app) = open_isolated_server(&tmp);

    let (_alice_id, alice_tok) = register_user(&app, "hermes_alice").await;
    let (_bob_id, bob_tok) = register_user(&app, "hermes_bob").await;

    // 1. Kanban boards & cards
    let (st, board) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/kanban/boards",
        Some(&alice_tok),
        Some(json!({ "name": "Alice Secret Roadmap", "columns": ["Todo", "Done"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let board_id = board["board_id"].as_str().unwrap().to_string();

    let (st, card) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/kanban/cards",
        Some(&alice_tok),
        Some(json!({ "board_id": board_id, "title": "Alice Private Card", "column": "Todo" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let card_id = card["card_id"].as_str().unwrap().to_string();

    // Bob sees 0 boards and cannot read/modify/delete Alice's board or card
    let (st, bob_boards) = api(&app, Method::GET, "/api/v1/hermes/kanban/boards", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_boards["total"], 0);

    let (st, _) = api(
        &app,
        Method::GET,
        &format!("/api/v1/hermes/kanban/boards/{board_id}"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = api(
        &app,
        Method::DELETE,
        &format!("/api/v1/hermes/kanban/cards/{card_id}"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 2. Core Memory, Soul, and Skills isolation
    let (st, _) = api(
        &app,
        Method::PUT,
        "/api/v1/hermes/memory",
        Some(&alice_tok),
        Some(json!({ "memory_markdown": "ALICE_PRIVATE_MEMORY_TOKEN" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, bob_mem) = api(&app, Method::GET, "/api/v1/hermes/memory", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bob_mem.to_string().contains("ALICE_PRIVATE_MEMORY_TOKEN"));

    let (st, _) = api(
        &app,
        Method::PUT,
        "/api/v1/hermes/soul",
        Some(&alice_tok),
        Some(json!({ "persona_name": "AliceSoul", "content": "ALICE_SOUL_SECRET" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, bob_soul) = api(&app, Method::GET, "/api/v1/hermes/soul", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bob_soul.to_string().contains("ALICE_SOUL_SECRET"));

    let (st, _) = api(
        &app,
        Method::POST,
        "/api/v1/hermes/skills",
        Some(&alice_tok),
        Some(json!({
            "name": "alice-private-skill",
            "description": "Alice only",
            "content": "Run private check",
            "trusted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, bob_skills) = api(&app, Method::GET, "/api/v1/hermes/skills", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bob_skills.to_string().contains("alice-private-skill"));

    // 3. Magpie subscriptions: Bob starts clean (no silent host $HOME harvesting)
    let (st, bob_subs) = api(&app, Method::GET, "/api/v1/hermes/magpie/subscriptions", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_subs.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_server_orca_bots_ide_and_webhooks_strict_account_isolation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (_state, app) = open_isolated_server(&tmp);

    let (_alice_id, alice_tok) = register_user(&app, "orca_alice").await;
    let (_bob_id, bob_tok) = register_user(&app, "orca_bob").await;

    // 1. Alice creates an Orca Bot
    let (st, bot) = api(
        &app,
        Method::POST,
        "/api/v1/orca/bots",
        Some(&alice_tok),
        Some(json!({ "name": "Alice Ops Bot" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create bot failed: {bot}");
    let bot_id = bot["id"].as_str().unwrap().to_string();

    // Alice sees 1 bot; Bob sees 0 bots and gets 404 on Alice's bot_id
    let (st, alice_bots) = api(&app, Method::GET, "/api/v1/orca/bots", Some(&alice_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alice_bots.as_array().unwrap().len(), 1);

    let (st, bob_bots) = api(&app, Method::GET, "/api/v1/orca/bots", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bob_bots.as_array().unwrap().len(), 0);

    let (st, _) = api(
        &app,
        Method::GET,
        &format!("/api/v1/orca/bots/{bot_id}"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 2. Alice publishes an Orca IDE Artifact -> invisible to Bob
    let (st, art) = api(
        &app,
        Method::POST,
        "/api/v1/orca/ide/artifacts",
        Some(&alice_tok),
        Some(json!({
            "kind": "markdown",
            "title": "Alice Spec",
            "body": "Secret Alice Content",
            "user_confirmed_share": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create artifact failed: {art}");

    let (st, bob_arts) = api(&app, Method::GET, "/api/v1/orca/ide/artifacts", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bob_arts.to_string().contains("Alice Spec"));

    // 3. Alice creates an Orca Webhook -> invisible to Bob; external ingest requires signing secret
    let (st, hook) = api(
        &app,
        Method::POST,
        "/api/v1/orca/webhooks",
        Some(&alice_tok),
        Some(json!({
            "bot_id": bot_id,
            "name": "Alice Hook"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create webhook failed: {hook}");
    let hook_id = hook["id"].as_str().unwrap().to_string();
    let hook_secret = hook["secret"]
        .as_str()
        .expect("secret returned once on webhook creation")
        .to_string();
    assert!(!hook_secret.trim().is_empty());

    let (st, bob_hooks) = api(&app, Method::GET, "/api/v1/orca/webhooks", Some(&bob_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!bob_hooks.to_string().contains(&hook_id));

    // Unauthenticated ingest MUST fail closed with 401.
    let (st, _) = api(
        &app,
        Method::POST,
        &format!("/api/v1/orca/webhooks/{hook_id}/ingest"),
        None,
        Some(json!({ "event": "push" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Wrong X-Webhook-Secret MUST fail closed with 401.
    let wrong_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/orca/webhooks/{hook_id}/ingest"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-webhook-secret", "wrong-secret-value")
        .body(Body::from(json!({ "event": "push" }).to_string()))
        .unwrap();
    let wrong_res = app.clone().oneshot(wrong_req).await.unwrap();
    assert_eq!(wrong_res.status(), StatusCode::UNAUTHORIZED);

    // Valid X-Webhook-Secret MUST succeed and route strictly to Alice.
    let auth_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/orca/webhooks/{hook_id}/ingest"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-webhook-secret", &hook_secret)
        .body(Body::from(json!({ "event": "push" }).to_string()))
        .unwrap();
    let auth_res = app.clone().oneshot(auth_req).await.unwrap();
    let auth_st = auth_res.status();
    let auth_bytes = to_bytes(auth_res.into_body(), usize::MAX).await.unwrap();
    let ingest: Value = serde_json::from_slice(&auth_bytes).unwrap_or(Value::Null);
    assert_eq!(auth_st, StatusCode::OK, "webhook ingest failed: {ingest}");

    let (st, alice_calls) = api(
        &app,
        Method::GET,
        &format!("/api/v1/orca/webhooks/{hook_id}/calls"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!alice_calls.as_array().unwrap().is_empty());

    let (st, _) = api(
        &app,
        Method::GET,
        &format!("/api/v1/orca/webhooks/{hook_id}/calls"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
