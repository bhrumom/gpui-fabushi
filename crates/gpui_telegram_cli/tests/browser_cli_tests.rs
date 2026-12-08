//! Comprehensive unit & integration tests for the canonical `fabushi browser` CLI surface:
//! parser validation, OS-tailored version-locked `skill`, single-source `help`, safe
//! non-destructive `install-skill`, and live `/api/v1/fabushi/*` HTTP roundtrips.

use std::fs;
use std::sync::Arc;

use axum::{
    Json, Router,
    http::HeaderMap,
    routing::post,
};
use gpui_telegram_cli::browser_cmd::{
    BrowserCliOp, BrowserRunInput, FABUSHI_BROWSER_GUIDE_VERSION, PUBLIC_BROWSER_API_SCHEMA,
    SKILL_GUIDE_END_MARKER, SkillPlatform,
};
use gpui_telegram_cli::cli_parser::{CliCommand, parse_args};
use gpui_telegram_cli::error::CliError;
use gpui_telegram_cli::help::format_topic_help;
use gpui_telegram_cli::registry::{build_default_registry, default_cli_schema};
use gpui_telegram_cli::run_cli_with_args;
use gpui_telegram_cli::unified_parser::UnifiedCommand;
use gpui_telegram_server::{ServerConfig, build_router_with_state, server::AppState};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn browser_parser_covers_all_subcommands_and_validation() {
    let registry = build_default_registry();
    let schema = default_cli_schema(&registry);

    // 1. skill --platform
    let p_skill = parse_args(&args(&["browser", "skill", "--platform", "macos"]), &registry, &schema, None)
        .expect("parse browser skill");
    assert!(matches!(
        p_skill.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if b.op == BrowserCliOp::Skill { platform: Some(SkillPlatform::MacOs) }
    ));

    let bad_plat = parse_args(&args(&["browser", "skill", "--platform", "plan9"]), &registry, &schema, None)
        .expect_err("invalid platform rejected");
    assert_eq!(bad_plat.exit_code(), 2);

    // 2. help [topic]
    let p_help = parse_args(&args(&["browser", "help", "paste_rich"]), &registry, &schema, None)
        .expect("parse browser help");
    assert!(matches!(
        p_help.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if b.op == BrowserCliOp::Help { topic: Some("paste_rich".to_string()) }
    ));

    // 3. install-skill --dir --force
    let p_install = parse_args(
        &args(&["browser", "install-skill", "--dir", "/tmp/fabushi-skill", "--force"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse install-skill");
    assert!(matches!(
        p_install.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::InstallSkill { ref dir, force: true } if dir.as_deref().and_then(|p| p.to_str()) == Some("/tmp/fabushi-skill"))
    ));

    // 4. spaces normalization
    let p_spaces = parse_args(
        &args(&["browser", "spaces", "hand-off", "sp_42", "--keep"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse spaces");
    assert!(matches!(
        p_spaces.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if b.op == BrowserCliOp::Spaces {
                action: "hand_off".to_string(),
                space_id: Some("sp_42".to_string()),
                name: None,
                keep: true,
            }
    ));

    // 5. tabs conflict rejection
    let bad_tabs = parse_args(
        &args(&["browser", "tabs", "--open", "https://example.com", "--close", "42"]),
        &registry,
        &schema,
        None,
    )
    .expect_err("open+close conflict rejected");
    assert_eq!(bad_tabs.exit_code(), 2);

    // 6. snapshot subtree requires --root-ref
    let bad_snap = parse_args(
        &args(&["browser", "snapshot", "--scope", "subtree"]),
        &registry,
        &schema,
        None,
    )
    .expect_err("subtree without root-ref rejected");
    assert_eq!(bad_snap.exit_code(), 2);

    let ok_snap = parse_args(
        &args(&["browser", "snapshot", "--scope", "subtree", "--root-ref", "el_12", "--no-stable-locators"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse subtree snapshot");
    assert!(matches!(
        ok_snap.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::Snapshot { ref scope, ref root_ref, include_stable_locators: false, .. }
                if scope == "subtree" && root_ref.as_deref() == Some("el_12"))
    ));

    // 7. run accepts array or object with steps and rejects empty steps
    let p_run = parse_args(
        &args(&["browser", "run", "--steps", r#"[{"action":"snapshot"}]"#, "--distill"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse browser run");
    assert!(matches!(
        p_run.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::Run { input: BrowserRunInput::Inline(ref v), distill: true, .. }
                if v["steps"].as_array().map(|a| a.len()) == Some(1))
    ));

    let empty_run = parse_args(
        &args(&["browser", "run", "--steps", "[]"]),
        &registry,
        &schema,
        None,
    )
    .expect_err("empty steps rejected");
    assert_eq!(empty_run.exit_code(), 2);

    // 8. Top-level & two-word help topics
    let top_help = format_topic_help(&schema, None).expect("top help");
    assert!(top_help.contains("browser skill|help|install-skill|status|spaces|tabs|snapshot|run"));
    let browser_help = format_topic_help(&schema, Some("browser")).expect("browser help");
    assert!(browser_help.contains("Fabushi Browser"));
    let snap_help = format_topic_help(&schema, Some("browser snapshot")).expect("browser snapshot help");
    assert!(snap_help.contains("browser_snapshot"));
}

#[tokio::test]
async fn browser_skill_renders_version_locked_platform_guides() {
    for (platform, expected_path_hint) in [
        ("macos", "Library/Application Support/Google/Chrome/NativeMessagingHosts"),
        ("windows", "HKCU\\Software\\Google\\Chrome\\NativeMessagingHosts"),
        ("linux", ".config/google-chrome/NativeMessagingHosts"),
    ] {
        let out = run_cli_with_args(&args(&["browser", "skill", "--platform", platform]))
            .await
            .expect("skill renders");
        let expected_header = format!(
            "[fabushi-browser:skill] Fabushi Browser usage guide v{FABUSHI_BROWSER_GUIDE_VERSION} ({platform})"
        );
        assert!(out.starts_with(&expected_header), "missing header for {platform}: {out}");
        assert!(out.contains(expected_path_hint), "missing OS path hint for {platform}");
        assert!(
            out.trim_end().ends_with(SKILL_GUIDE_END_MARKER),
            "missing end marker for {platform}"
        );
    }

    let json_out = run_cli_with_args(&args(&["browser", "skill", "--platform", "linux", "--json"]))
        .await
        .expect("skill json renders");
    let val: Value = serde_json::from_str(&json_out).expect("valid json");
    assert_eq!(val["success"], true);
    assert_eq!(val["data"]["version"], FABUSHI_BROWSER_GUIDE_VERSION);
    assert_eq!(val["data"]["platform"], "linux");
    assert!(
        val["data"]["guide"]
            .as_str()
            .unwrap_or("")
            .contains(SKILL_GUIDE_END_MARKER)
    );
}

#[tokio::test]
async fn browser_help_exposes_all_ten_schema_topics() {
    let required_topics = [
        "snapshot",
        "run",
        "spaces",
        "tabs",
        "dialog",
        "drag",
        "paste-rich",
        "takeover",
        "distill",
        "replay",
    ];
    assert_eq!(PUBLIC_BROWSER_API_SCHEMA.len(), required_topics.len());

    let index_json = run_cli_with_args(&args(&["browser", "help", "--json"]))
        .await
        .expect("help index json");
    let index_val: Value = serde_json::from_str(&index_json).expect("valid index json");
    assert_eq!(index_val["success"], true);
    assert_eq!(index_val["data"]["topics"].as_array().map(|a| a.len()), Some(10));

    for topic in required_topics {
        let text = run_cli_with_args(&args(&["browser", "help", topic]))
            .await
            .unwrap_or_else(|e| panic!("topic '{topic}' failed: {e}"));
        assert!(text.contains(topic), "topic text missing name '{topic}'");
        assert!(text.contains("SECURITY NOTES:"), "topic '{topic}' missing security notes");

        let raw_json = run_cli_with_args(&args(&["browser", "help", topic, "--json"]))
            .await
            .unwrap_or_else(|e| panic!("topic json '{topic}' failed: {e}"));
        let parsed: Value = serde_json::from_str(&raw_json).expect("valid topic json");
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["data"]["topic"]["topic"], topic);
    }

    let err = run_cli_with_args(&args(&["browser", "help", "nonexistent-topic"]))
        .await
        .expect_err("unknown topic errors");
    assert!(matches!(err, CliError::UnknownCommand(_)));
}

#[tokio::test]
async fn browser_install_skill_protects_customized_files_unless_forced() {
    let tmp = tempdir().expect("tempdir");
    let skill_dir = tmp.path().join("fabushi-browser");
    let dir_str = skill_dir.to_str().expect("utf8 dir");

    // 1. Fresh install succeeds
    let first = run_cli_with_args(&args(&["browser", "install-skill", "--dir", dir_str]))
        .await
        .expect("fresh install");
    let v1: Value = serde_json::from_str(&first).expect("json");
    assert_eq!(v1["success"], true);
    assert_eq!(v1["data"]["status"], "installed");
    assert!(skill_dir.join("SKILL.md").is_file());
    assert!(skill_dir.join("references/install.md").is_file());
    assert!(skill_dir.join("references/security.md").is_file());

    // 2. Idempotent repeat reports up_to_date
    let second = run_cli_with_args(&args(&["browser", "install-skill", "--dir", dir_str]))
        .await
        .expect("repeat install");
    let v2: Value = serde_json::from_str(&second).expect("json");
    assert_eq!(v2["data"]["status"], "up_to_date");

    // 3. User customizes SKILL.md -> install without --force MUST refuse and leave content intact
    let custom_content = "# My custom Fabushi skill rules\nDo not overwrite me.\n";
    fs::write(skill_dir.join("SKILL.md"), custom_content).expect("write custom skill");

    let refused = run_cli_with_args(&args(&["browser", "install-skill", "--dir", dir_str]))
        .await
        .expect_err("customized file must not be overwritten");
    assert!(matches!(refused, CliError::Validation(_)));
    assert_eq!(
        fs::read_to_string(skill_dir.join("SKILL.md")).expect("read custom"),
        custom_content
    );

    // 4. --force explicitly overwrites customized file
    let forced = run_cli_with_args(&args(&["browser", "install-skill", "--dir", dir_str, "--force"]))
        .await
        .expect("forced install");
    let v4: Value = serde_json::from_str(&forced).expect("json");
    assert_eq!(v4["success"], true);
    assert_eq!(v4["data"]["status"], "overwritten");
    assert_eq!(v4["data"]["forced"], true);
    let restored = fs::read_to_string(skill_dir.join("SKILL.md")).expect("read restored");
    assert!(restored.contains("fabushi browser skill"));
}

#[tokio::test]
async fn browser_status_and_emergency_stop_hit_live_fabushi_server_routes() {
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let (_user, _sess, token) = state
        .session_manager
        .register("cli_browser_user", "StrongPass#2026", "BrowserCliUser", None, "fabushi-cli")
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
        "browser",
        "status",
        "--json",
    ]))
    .await
    .expect("browser status live roundtrip");
    let status_val: Value = serde_json::from_str(&status_out).expect("status json");
    assert_eq!(status_val["success"], true);
    assert_eq!(status_val["data"]["source"], "http_server");
    assert_eq!(status_val["data"]["bridge"]["connected"], false);
    assert!(status_val["data"]["bridge"]["shared_tabs"].is_array());

    let stop_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "emergency-stop",
        "--reason",
        "cli integration test",
    ]))
    .await
    .expect("browser emergency-stop live roundtrip");
    let stop_val: Value = serde_json::from_str(&stop_out).expect("stop json");
    assert_eq!(stop_val["success"], true);
    assert_eq!(stop_val["data"]["result"]["ok"], true);
    assert_eq!(stop_val["data"]["result"]["reason"], "cli integration test");

    srv.abort();
}

#[tokio::test]
async fn browser_spaces_snapshot_and_run_dispatch_canonical_fabushi_endpoints() {
    async fn mock_rpc(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
        let auth_ok = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "Bearer test-cli-token");
        Json(json!({
            "ok": auth_ok,
            "method": body["method"],
            "params": body["params"],
            "caller_scope": body["caller_scope"],
        }))
    }

    async fn mock_ext_exec(Json(body): Json<Value>) -> Json<Value> {
        Json(json!({
            "ok": true,
            "command": body["command"],
            "namespaced_tab_id": body["namespaced_tab_id"],
        }))
    }

    let app = Router::new()
        .route("/api/v1/fabushi/rpc", post(mock_rpc))
        .route("/api/v1/fabushi/browser/extension/exec", post(mock_ext_exec));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let server_url = format!("http://{addr}");

    // 1. spaces -> /api/v1/fabushi/rpc (method=browser.spaces)
    let spaces_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        "test-cli-token",
        "--remote",
        "browser",
        "spaces",
        "create",
        "--name",
        "Docs Audit",
    ]))
    .await
    .expect("browser spaces");
    let spaces_val: Value = serde_json::from_str(&spaces_out).expect("spaces json");
    assert_eq!(spaces_val["success"], true);
    assert_eq!(spaces_val["data"]["result"]["ok"], true);
    assert_eq!(spaces_val["data"]["result"]["method"], "browser.spaces");
    assert_eq!(spaces_val["data"]["result"]["params"]["action"], "create");
    assert_eq!(spaces_val["data"]["result"]["params"]["name"], "Docs Audit");

    // 2. snapshot on namespaced Chrome tab -> /api/v1/fabushi/browser/extension/exec
    let snap_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        "test-cli-token",
        "--remote",
        "browser",
        "snapshot",
        "--tab",
        "chrome:01234567:abcdef:42",
    ]))
    .await
    .expect("browser snapshot chrome tab");
    let snap_val: Value = serde_json::from_str(&snap_out).expect("snap json");
    assert_eq!(snap_val["success"], true);
    assert_eq!(snap_val["data"]["result"]["command"]["op"], "snapshot");
    assert_eq!(snap_val["data"]["result"]["command"]["tab_id"], 42);
    assert_eq!(
        snap_val["data"]["result"]["namespaced_tab_id"],
        "chrome:01234567:abcdef:42"
    );

    // 3. run -> /api/v1/fabushi/rpc (method=browser.run)
    let run_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        "test-cli-token",
        "--remote",
        "browser",
        "run",
        "--steps",
        r#"[{"action":"navigate","url":"https://example.com"},{"action":"snapshot"}]"#,
        "--space-id",
        "sp_1",
        "--distill",
    ]))
    .await
    .expect("browser run");
    let run_val: Value = serde_json::from_str(&run_out).expect("run json");
    assert_eq!(run_val["success"], true);
    assert_eq!(run_val["data"]["distill"], true);
    assert_eq!(run_val["data"]["result"]["method"], "browser.run");
    assert_eq!(run_val["data"]["result"]["params"]["space_id"], "sp_1");
    assert_eq!(
        run_val["data"]["result"]["params"]["request"]["steps"]
            .as_array()
            .map(|a| a.len()),
        Some(2)
    );

    srv.abort();
}
