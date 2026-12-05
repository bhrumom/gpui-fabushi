//! Unified Fabushi CLI headless UI evaluation (`ui-probe`, `theme-eval`, `avatar-eval`),
//! legacy `openbot` alias compatibility, and live `/api/v1/fabushi/*` harness roundtrip tests.
//!
//! Zero `openbot_*` crate dependencies and zero `gpui_telegram_desktop` dependencies (H5).

use std::sync::Arc;

use gpui_telegram_cli::run_cli_with_args;
use gpui_telegram_server::{build_router_with_state, server::AppState, ServerConfig};
use serde_json::Value;
use tempfile::tempdir;
use tokio::net::TcpListener;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn fabushi_cli_avatar_eval_and_theme_eval_work_headless() {
    let dir = tempdir().expect("tempdir");
    let data_dir = dir.path().to_str().expect("utf8 path");

    let avatar_out = run_cli_with_args(&args(&[
        "avatar-eval",
        "--seed",
        "fabushi-agent-1",
        "--shape",
        "nuage",
        "--data-dir",
        data_dir,
        "--json",
    ]))
    .await
    .expect("avatar-eval succeeds");
    let avatar_val: Value = serde_json::from_str(&avatar_out).expect("valid avatar json");
    assert_eq!(avatar_val["success"], true);
    assert_eq!(avatar_val["data"]["command"], "avatar-eval");
    assert!(avatar_val["data"]["result"].is_object());

    let theme_out = run_cli_with_args(&args(&[
        "theme-eval",
        "--mode",
        "dark",
        "--data-dir",
        data_dir,
        "--json",
    ]))
    .await
    .expect("theme-eval succeeds");
    let theme_val: Value = serde_json::from_str(&theme_out).expect("valid theme json");
    assert_eq!(theme_val["success"], true);
    assert_eq!(theme_val["data"]["command"], "theme-eval");
    assert!(theme_val["data"]["result"].is_object());
}

#[tokio::test]
async fn fabushi_cli_ui_probe_and_legacy_openbot_alias_succeed() {
    let dir = tempdir().expect("tempdir");
    let data_dir = dir.path().to_str().expect("utf8 path");

    let canonical_out = run_cli_with_args(&args(&[
        "ui-probe",
        "--scenario",
        "openbot-shell",
        "--data-dir",
        data_dir,
        "--json",
    ]))
    .await
    .expect("ui-probe succeeds");
    let canonical_val: Value = serde_json::from_str(&canonical_out).expect("valid ui-probe json");
    assert_eq!(canonical_val["success"], true);
    assert_eq!(canonical_val["data"]["command"], "ui-probe");

    // Legacy `fabushi openbot ui-probe ...` compatibility alias stays operational.
    let legacy_out = run_cli_with_args(&args(&[
        "openbot",
        "ui-probe",
        "--scenario",
        "openbot-shell",
        "--data-dir",
        data_dir,
        "--json",
    ]))
    .await
    .expect("legacy openbot ui-probe alias succeeds");
    let legacy_val: Value = serde_json::from_str(&legacy_out).expect("valid legacy ui-probe json");
    assert_eq!(legacy_val["success"], true);
    assert_eq!(legacy_val["data"]["command"], "ui-probe");
}

#[tokio::test]
async fn fabushi_cli_harness_and_rpc_hit_canonical_fabushi_routes() {
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let (_user, _sess, token) = state
        .session_manager
        .register("cli_harness_user", "StrongPass#2026", "CliUser", None, "fabushi-cli")
        .expect("register test user");

    let app = build_router_with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let server_url = format!("http://{addr}");

    let status_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "harness",
        "status",
    ]))
    .await
    .expect("fabushi harness status succeeds");
    let status_val: Value = serde_json::from_str(&status_out).expect("json");
    assert_eq!(status_val["success"], true);
    assert_eq!(status_val["data"]["brand"], "Fabushi");
    assert_eq!(status_val["data"]["canonical_api_prefix"], "/api/v1/fabushi");

    let tools_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "harness",
        "tools",
        "--query",
        "terminal",
        "--limit",
        "5",
    ]))
    .await
    .expect("fabushi harness tools succeeds");
    let tools_val: Value = serde_json::from_str(&tools_out).expect("json");
    assert_eq!(tools_val["success"], true);
    assert!(tools_val["data"]["search_hits"].is_array());

    let rpc_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "rpc",
        "bots.list",
    ]))
    .await
    .expect("fabushi rpc bots.list succeeds");
    let rpc_val: Value = serde_json::from_str(&rpc_out).expect("json");
    assert_eq!(rpc_val["success"], true);

    let wt_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "workspace",
        "list",
    ]))
    .await
    .expect("fabushi workspace list succeeds");
    let wt_val: Value = serde_json::from_str(&wt_out).expect("json");
    assert_eq!(wt_val["success"], true);

    srv.abort();
}
