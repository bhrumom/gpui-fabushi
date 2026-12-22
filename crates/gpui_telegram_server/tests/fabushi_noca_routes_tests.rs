//! End-to-end HTTP integration tests for canonical `/api/v1/fabushi/{tasks,computer/lite,gateway/guardrails}/*`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fabushi_harness::engine::compute_config_fingerprint;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

fn boot_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("fabushi_noca_routes_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("server.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.rate_limit_rps = 10_000;
    cfg.rate_limit_burst = 10_000;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let router = build_router_with_state(Arc::clone(&state));
    (dir, state, router)
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req_body = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string().into_bytes())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).into_owned() }));
    (status, val)
}

async fn register_user(app: &Router, username: &str) -> String {
    let (st, v) = send_json(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword!2026",
            "first_name": username,
            "device_name": "noca-routes-e2e"
        })),
    )
    .await;
    assert!(
        st == StatusCode::OK || st == StatusCode::CREATED,
        "register failed ({st}): {v}"
    );
    v["access_token"]
        .as_str()
        .or_else(|| v["token"].as_str())
        .unwrap_or_else(|| panic!("missing token in register response: {v}"))
        .to_string()
}

#[tokio::test]
async fn tasks_lite_and_guardrails_routes_end_to_end() {
    let (_dir, _state, app) = boot_test_server();

    // Unauthenticated requests fail closed with HTTP 401.
    let (unauth_st, _) = send_json(&app, Method::GET, "/api/v1/fabushi/tasks", None, None).await;
    assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);

    let token = register_user(&app, "noca_e2e_user").await;
    let fp = compute_config_fingerprint(&json!({ "model": "fabushi-pro" }));

    // 1. Start task -> Activate parallel plan -> Schedule (browser + terminal run together!) -> Record results -> Whiteboard -> Assess Succeeded!
    let (st, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/tasks/start",
        Some(&token),
        Some(json!({
            "task_id": "task_e2e_1",
            "query": "Cross-check portal and local checksum",
            "mode": "parallel",
            "config_fingerprint": fp
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "start_task: {created}");

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/tasks/task_e2e_1/plan",
        Some(&token),
        Some(json!({
            "steps": [
                { "id": "s_browser", "description": "Check web status", "profile": "browser_use", "dependencies": [], "reuse": false, "skills": [] },
                { "id": "s_term", "description": "Verify local sha256", "profile": "terminal_use", "dependencies": [], "reuse": false, "skills": [] }
            ],
            "requirements": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, sched) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/tasks/task_e2e_1/schedule",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sched["batch"].as_array().unwrap().len(), 2);

    for (sid, prof, oid) in [
        ("s_browser", "browser_use", "obs_b1"),
        ("s_term", "terminal_use", "obs_t1"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/tasks/task_e2e_1/step-result",
            Some(&token),
            Some(json!({
                "step_id": sid,
                "description": "done",
                "profile": prof,
                "dependencies": [],
                "skills": [],
                "status": "completed",
                "substeps_used": 1,
                "output": { "status": "completed", "conclusion": "verified", "evidence": [oid], "state": "ok", "facts": [] },
                "observations": [{ "observation_id": oid, "tool": "terminal", "arguments": {"command": "state"}, "output": "verified output", "artifacts": [], "is_error": false, "recorded_at_ms": 100 }]
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st, wb) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/tasks/task_e2e_1/whiteboard?role=assessor",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wb["entries"].as_array().unwrap().len(), 2);

    let (st, assess) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/tasks/task_e2e_1/assess",
        Some(&token),
        Some(json!({
            "proposal": {
                "conclusion": "Both portal and checksum verified.",
                "outcomes": [{
                    "requirement_id": "r1",
                    "status": "satisfied",
                    "evidence": [{ "step_id": "s_browser", "observation_id": "obs_b1" }]
                }]
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(assess["verdict"], "succeeded");

    // 2. Lite Mode routes: tools catalog, start session, allowlisted send, unknown route 404, terminate.
    let (st, tools) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/computer/lite/tools",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(tools["route_count"].as_u64().unwrap() >= 40);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/computer/lite/sessions/start",
        Some(&token),
        Some(json!({ "session_id": "lite_e2e" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, sent) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/computer/lite/send",
        Some(&token),
        Some(json!({ "service": "computer", "method": "POST", "path": "/actions", "body": {"x": 1} })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sent["route"], "computer.actions");

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/computer/lite/send",
        Some(&token),
        Some(json!({ "service": "computer", "method": "POST", "path": "/unlisted" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 3. Fail-Closed Input Preflight Guardrails: loop rejection (400), blocked (403), stop fails closed (503).
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/gateway/guardrails/configure",
        Some(&token),
        Some(json!({
            "enabled": true,
            "service_running": true,
            "service_url": "http://127.0.0.1:8000",
            "safety_model_endpoint": "http://127.0.0.1:8090/v1",
            "safety_model": "safety-1",
            "timeout_secs": 5
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/gateway/guardrails/configure",
        Some(&token),
        Some(json!({
            "enabled": true,
            "service_running": true,
            "service_url": "http://127.0.0.1:8000",
            "safety_model_endpoint": "https://safety.example.com/v1",
            "safety_model": "safety-1",
            "timeout_secs": 5
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/gateway/guardrails/check",
        Some(&token),
        Some(json!({
            "request_body": { "messages": [{ "role": "user", "content": "malicious prompt" }] },
            "evaluator_verdict": { "status": "blocked", "reason": "policy" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, stopped) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/gateway/guardrails/stop",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stopped["fail_closed_active"], true);

    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/gateway/guardrails/check",
        Some(&token),
        Some(json!({
            "request_body": { "messages": [{ "role": "user", "content": "hello" }] }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
}
