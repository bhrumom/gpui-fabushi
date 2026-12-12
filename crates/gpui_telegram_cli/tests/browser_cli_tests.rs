//! Comprehensive unit & integration tests for the canonical `fabushi browser` CLI surface:
//! parser validation (`js`/`exec`, `run`, `spaces`, `tabs`, `snapshot`, `status`, `emergency-stop`),
//! OS-tailored version-locked `skill` with real IPC paths, single-source `help`, safe
//! non-destructive `install-skill`, and live `/api/v1/fabushi/rpc` roundtrips through the REAL
//! `gpui_telegram_server` router and `FabushiServerOps::dispatch_rpc`.

use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use fabushi_harness::browser_service::{
    BrowserRpcContext, BrowserRpcError, FabushiBrowserRpcHandler,
};
use gpui_telegram_cli::browser_cmd::{
    BrowserCliOp, BrowserJsInput, BrowserRunInput, FABUSHI_BROWSER_GUIDE_VERSION,
    PUBLIC_BROWSER_API_SCHEMA, SKILL_GUIDE_END_MARKER, SkillPlatform, format_browser_js_output,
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

    // 4. spaces normalization (including claim & hand-off)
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
                profile_id: None,
            }
    ));

    let p_claim = parse_args(
        &args(&["browser", "spaces", "claim", "sp_42"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse spaces claim");
    assert!(matches!(
        p_claim.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if b.op == BrowserCliOp::Spaces {
                action: "claim".to_string(),
                space_id: Some("sp_42".to_string()),
                name: None,
                keep: false,
                profile_id: None,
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

    // 8. js / exec code-mode parsing (-e, --file, default stdin, conflicts, empty rejection)
    let p_js_inline = parse_args(
        &args(&[
            "browser",
            "js",
            "-e",
            "console.log(1)",
            "--space-id",
            "sp_7",
            "--tab",
            "p1",
            "--timeout-ms",
            "15000",
            "--distill",
        ]),
        &registry,
        &schema,
        None,
    )
    .expect("parse browser js -e");
    assert!(matches!(
        p_js_inline.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(
                b.op,
                BrowserCliOp::Js {
                    input: BrowserJsInput::Inline(ref src),
                    ref space_id,
                    ref tab_id,
                    timeout_ms: Some(15000),
                    distill: true,
                } if src == "console.log(1)"
                    && space_id.as_deref() == Some("sp_7")
                    && tab_id.as_deref() == Some("p1")
            )
    ));

    let p_exec_file = parse_args(
        &args(&["browser", "exec", "--file", "script.mjs"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse browser exec --file");
    assert!(matches!(
        p_exec_file.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::Js { input: BrowserJsInput::File(ref p), .. } if p.to_str() == Some("script.mjs"))
    ));

    let p_js_stdin = parse_args(&args(&["browser", "js"]), &registry, &schema, None)
        .expect("parse browser js stdin default");
    assert!(matches!(
        p_js_stdin.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::Js { input: BrowserJsInput::Stdin, .. })
    ));

    let bad_js_conflict = parse_args(
        &args(&["browser", "js", "-e", "1+1", "--file", "a.mjs"]),
        &registry,
        &schema,
        None,
    )
    .expect_err("js -e + --file conflict rejected");
    assert_eq!(bad_js_conflict.exit_code(), 2);

    let bad_js_empty = parse_args(&args(&["browser", "js", "-e", "   "]), &registry, &schema, None)
        .expect_err("empty js code rejected");
    assert_eq!(bad_js_empty.exit_code(), 2);

    // 9. Top-level & two-word help topics
    let top_help = format_topic_help(&schema, None).expect("top help");
    assert!(top_help.contains("browser skill|help|install-skill|status|spaces|tabs|snapshot|run"));
    let browser_help = format_topic_help(&schema, Some("browser")).expect("browser help");
    assert!(browser_help.contains("Fabushi Browser"));
    assert!(browser_help.contains("js (alias: exec)"));
    let snap_help = format_topic_help(&schema, Some("browser snapshot")).expect("browser snapshot help");
    assert!(snap_help.contains("browser_snapshot"));
    let js_help = format_topic_help(&schema, Some("browser js")).expect("browser js help");
    assert!(js_help.contains("browser_code"));
}

#[tokio::test]
async fn browser_skill_renders_version_locked_platform_guides_with_real_ipc_paths() {
    assert_eq!(FABUSHI_BROWSER_GUIDE_VERSION, "2.60.0");
    for (platform, expected_nm_hint, expected_ipc_hint) in [
        (
            "macos",
            "Library/Application Support/Google/Chrome/NativeMessagingHosts",
            "~/Library/Application Support/Fabushi/run/ipc.sock",
        ),
        (
            "windows",
            "HKCU\\Software\\Google\\Chrome\\NativeMessagingHosts",
            "\\\\.\\pipe\\fabushi-ipc",
        ),
        (
            "linux",
            ".config/google-chrome/NativeMessagingHosts",
            "${XDG_RUNTIME_DIR:-/tmp}/fabushi/ipc.sock",
        ),
    ] {
        let out = run_cli_with_args(&args(&["browser", "skill", "--platform", platform]))
            .await
            .expect("skill renders");
        let expected_header = format!(
            "[fabushi-browser:skill] Fabushi Browser usage guide v{FABUSHI_BROWSER_GUIDE_VERSION} ({platform})"
        );
        assert!(out.starts_with(&expected_header), "missing header for {platform}: {out}");
        assert!(out.contains(expected_nm_hint), "missing OS NM path hint for {platform}");
        assert!(out.contains(expected_ipc_hint), "missing real IPC path hint for {platform}");
        assert!(
            !out.contains("fabushi.sock"),
            "legacy broken fabushi.sock path must not appear for {platform}"
        );
        assert!(
            out.contains("fabushi browser js <<'EOF'"),
            "skill guide must teach 1-round Code-Mode JS workflow first"
        );
        assert!(
            out.contains("fabushi browser profiles"),
            "skill guide must include Fingerprint Profiles usage"
        );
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
async fn browser_help_exposes_all_sixteen_schema_topics() {
    let required_topics = [
        "js",
        "code",
        "snapshot",
        "run",
        "spaces",
        "tabs",
        "profiles",
        "upload",
        "download",
        "round-status",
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
    assert_eq!(index_val["data"]["topics"].as_array().map(|a| a.len()), Some(16));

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

    // Alias `exec` resolves to `js`
    let exec_json = run_cli_with_args(&args(&["browser", "help", "exec", "--json"]))
        .await
        .expect("exec alias help");
    let exec_val: Value = serde_json::from_str(&exec_json).expect("exec json");
    assert_eq!(exec_val["data"]["topic"]["topic"], "js");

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

    let first = run_cli_with_args(&args(&["browser", "install-skill", "--dir", dir_str]))
        .await
        .expect("fresh install");
    let v1: Value = serde_json::from_str(&first).expect("json");
    assert_eq!(v1["success"], true);
    assert_eq!(v1["data"]["status"], "installed");
    assert_eq!(v1["data"]["version"], "2.60.0");
    assert!(skill_dir.join("SKILL.md").is_file());
    assert!(skill_dir.join("references/install.md").is_file());
    assert!(skill_dir.join("references/security.md").is_file());
    let install_doc = fs::read_to_string(skill_dir.join("references/install.md")).expect("install.md");
    assert!(install_doc.contains("Library/Application Support/Fabushi/run/ipc.sock"));

    let second = run_cli_with_args(&args(&["browser", "install-skill", "--dir", dir_str]))
        .await
        .expect("repeat install");
    let v2: Value = serde_json::from_str(&second).expect("json");
    assert_eq!(v2["data"]["status"], "up_to_date");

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
async fn browser_status_spaces_tabs_and_emergency_stop_hit_real_fabushi_server_rpc() {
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

    // 1. status hits real /api/v1/fabushi/rpc (browser.status)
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
    assert_eq!(status_val["data"]["bridge"]["cef_available"], false);
    assert!(status_val["data"]["bridge"]["shared_tabs"].is_array());

    // 2. spaces create -> hand-off -> claim -> finish hits real FabushiServerOps::dispatch_rpc + PageLedgerStore
    let create_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "spaces",
        "create",
        "--name",
        "Docs Audit",
    ]))
    .await
    .expect("browser spaces create");
    let create_val: Value = serde_json::from_str(&create_out).expect("create json");
    assert_eq!(create_val["success"], true);
    assert_eq!(create_val["data"]["result"]["ok"], true);
    assert_eq!(create_val["data"]["result"]["result"]["space"]["space_id"], "sp_1");
    assert_eq!(create_val["data"]["result"]["result"]["space"]["name"], "Docs Audit");
    assert!(
        create_val["data"]["result"]["result"]["round_status_line"]
            .as_str()
            .is_some()
    );

    let handoff_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "spaces",
        "hand-off",
        "sp_1",
    ]))
    .await
    .expect("browser spaces hand-off");
    let handoff_val: Value = serde_json::from_str(&handoff_out).expect("handoff json");
    assert_eq!(handoff_val["data"]["result"]["result"]["space"]["status"], "user_control");

    let claim_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "spaces",
        "claim",
        "sp_1",
    ]))
    .await
    .expect("browser spaces claim");
    let claim_val: Value = serde_json::from_str(&claim_out).expect("claim json");
    assert_eq!(claim_val["data"]["result"]["result"]["space"]["status"], "ready");

    // 3. tabs list hits real browser.tabs
    let tabs_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "tabs",
        "--space-id",
        "sp_1",
    ]))
    .await
    .expect("browser tabs list");
    let tabs_val: Value = serde_json::from_str(&tabs_out).expect("tabs json");
    assert_eq!(tabs_val["success"], true);
    assert_eq!(tabs_val["data"]["result"]["ok"], true);
    assert!(tabs_val["data"]["result"]["result"]["tabs"].is_array());

    // 4. snapshot / run / js without CEF or connected extension fail honestly with 503 (NEVER 404!)
    for cmd_args in [
        vec!["browser", "snapshot", "--scope", "viewport"],
        vec!["browser", "run", "--steps", r#"[{"action":"snapshot"}]"#],
        vec!["browser", "js", "-e", "console.log('hi')"],
    ] {
        let mut full = vec!["--server", &server_url, "--token", &token, "--remote"];
        full.extend(cmd_args.iter().copied());
        let err = run_cli_with_args(&args(&full))
            .await
            .expect_err("must fail closed with 503 unavailable");
        let msg = err.to_string();
        assert!(
            !msg.contains("404") && !msg.contains("unknown RPC method"),
            "must never return 404 unknown method; got: {msg}"
        );
        assert!(
            msg.contains("503") || msg.to_ascii_lowercase().contains("unavailable"),
            "expected honest 503 unavailable error; got: {msg}"
        );
    }

    // 5. emergency-stop hits real browser.emergency_stop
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

struct StubLiveBrowserHandler;

#[async_trait]
impl FabushiBrowserRpcHandler for StubLiveBrowserHandler {
    async fn handle_browser_rpc(
        &self,
        ctx: &BrowserRpcContext,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserRpcError> {
        match method {
            "browser.snapshot" => Ok(json!({
                "ok": true,
                "source": "cef",
                "member_id": ctx.member_id,
                "scope": params["scope"],
                "title": "Live Example",
                "url": "https://example.com",
                "round_status_line": "[1 \"Audit\" ready: p1 \"Live Example\"]",
            })),
            "browser.run" => Ok(json!({
                "ok": true,
                "completed_steps": params["request"]["steps"].as_array().map(|a| a.len()).unwrap_or(0),
                "total_steps": params["request"]["steps"].as_array().map(|a| a.len()).unwrap_or(0),
                "duration_ms": 12,
                "round_status_line": "[1 \"Audit\" ready: p1 \"Live Example\"]",
            })),
            "browser.js" | "browser.code" => Ok(json!({
                "ok": true,
                "output": format!("ran:{}", params["code"].as_str().unwrap_or("")),
                "output_lines": [format!("ran:{}", params["code"].as_str().unwrap_or(""))],
                "round_status_line": "[1 \"Audit\" ready: p1 \"Live Example\"]",
            })),
            other => Err(BrowserRpcError::NotFound(format!("unexpected method {other}"))),
        }
    }
}

#[tokio::test]
async fn browser_snapshot_run_and_js_dispatch_through_real_server_ops_handler_hook() {
    let state = Arc::new(AppState::new(ServerConfig::default()));
    let (user, _sess, token) = state
        .session_manager
        .register("cli_browser_rpc2", "StrongPass#2026", "BrowserRpcUser2", None, "fabushi-cli")
        .expect("register test user");
    let ws = state
        .try_harness_workspace_for_user(user.user_id)
        .expect("harness workspace");
    ws.ops.set_browser_rpc(Arc::new(StubLiveBrowserHandler));

    let app = build_router_with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let server_url = format!("http://{addr}");

    // 1. browser snapshot -> real /api/v1/fabushi/rpc -> FabushiServerOps
    let snap_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "snapshot",
        "--space-id",
        "sp_1",
        "--scope",
        "full_page",
    ]))
    .await
    .expect("browser snapshot");
    let snap_val: Value = serde_json::from_str(&snap_out).expect("snap json");
    assert_eq!(snap_val["success"], true);
    assert_eq!(snap_val["data"]["result"]["result"]["title"], "Live Example");
    assert_eq!(snap_val["data"]["result"]["result"]["scope"], "full_page");

    // 2. browser run -> real /api/v1/fabushi/rpc -> FabushiServerOps
    let run_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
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
    assert_eq!(run_val["data"]["result"]["result"]["completed_steps"], 2);

    // 3. browser js default output prints buffered output + round_status_line
    let js_text = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "js",
        "-e",
        "console.log(42)",
    ]))
    .await
    .expect("browser js text");
    assert!(js_text.contains("ran:console.log(42)"));
    assert!(js_text.contains("[1 \"Audit\" ready: p1 \"Live Example\"]"));

    // 4. browser js --json returns standard envelope
    let tmp = tempdir().expect("tempdir");
    let script_path = tmp.path().join("flow.mjs");
    fs::write(&script_path, "console.log('from-file')").expect("write script");
    let js_json_out = run_cli_with_args(&args(&[
        "--server",
        &server_url,
        "--token",
        &token,
        "--remote",
        "browser",
        "exec",
        "--file",
        script_path.to_str().unwrap(),
        "--json",
    ]))
    .await
    .expect("browser exec --file --json");
    let js_val: Value = serde_json::from_str(&js_json_out).expect("js json");
    assert_eq!(js_val["success"], true);
    assert_eq!(
        js_val["data"]["result"]["result"]["output"],
        "ran:console.log('from-file')"
    );

    // 5. Hard-stop quarantine formatting suppresses partial logs
    let hs_formatted = format_browser_js_output(&json!({
        "output": "should not be printed",
        "hard_stop": {
            "code": "CAPTCHA_REQUIRED",
            "guidance": "Solve CAPTCHA in Fabushi Browser."
        },
        "round_status_line": "[1 \"Audit\" user_control: p1 \"Verify\" (user)]"
    }));
    assert!(!hs_formatted.contains("should not be printed"));
    assert!(hs_formatted.contains("[HARD STOP: CAPTCHA_REQUIRED]"));
    assert!(hs_formatted.contains("[1 \"Audit\" user_control: p1 \"Verify\" (user)]"));

    srv.abort();
}

#[test]
fn browser_profiles_cli_parsing_and_profile_id_forwarding() {
    let registry = build_default_registry();
    let schema = default_cli_schema(&registry);

    // 1. profiles create with proxy & geo flags
    let p_create = parse_args(
        &args(&[
            "browser",
            "profiles",
            "create",
            "--name",
            "US Store A",
            "--template",
            "macos_15_m3_pro",
            "--proxy-protocol",
            "socks5",
            "--proxy-host",
            "proxy.example.com",
            "--proxy-port",
            "1080",
            "--proxy-user",
            "alice",
            "--proxy-pass",
            "secret123",
            "--timezone",
            "America/New_York",
            "--locale",
            "en-US",
            "--auto-align-geo",
            "--tags",
            "us,store",
        ]),
        &registry,
        &schema,
        None,
    )
    .expect("parse profiles create");
    match p_create.command {
        CliCommand::Unified(UnifiedCommand::Browser(b)) => match b.op {
            BrowserCliOp::Profiles { action, params } => {
                assert_eq!(action, "create");
                assert_eq!(params["name"], "US Store A");
                assert_eq!(params["template_id"], "macos_15_m3_pro");
                assert_eq!(params["proxy"]["protocol"], "socks5");
                assert_eq!(params["proxy"]["host"], "proxy.example.com");
                assert_eq!(params["proxy"]["port"], 1080);
                assert_eq!(params["auto_align_geo"], true);
                assert_eq!(params["tags"], json!(["us", "store"]));
            }
            other => panic!("unexpected op: {other:?}"),
        },
        other => panic!("unexpected cmd: {other:?}"),
    }

    // 2. profiles templates, list, get, update, delete, clone, regenerate-seed, set-proxy, test-proxy, audit, bind-space, unbind-space, bind-bot
    for (argv, expected_action) in [
        (vec!["browser", "profiles", "list", "--os", "macos", "--include-templates", "--bot-only"], "list"),
        (vec!["browser", "profiles", "templates", "--os", "windows"], "templates"),
        (vec!["browser", "profiles", "get", "fp_1"], "get"),
        (vec!["browser", "profiles", "update", "fp_1", "--notes", "ok", "--webrtc", "disabled"], "update"),
        (vec!["browser", "profiles", "delete", "fp_1", "--remove-storage"], "delete"),
        (vec!["browser", "profiles", "clone", "fp_1", "--name", "Copy 1"], "clone"),
        (vec!["browser", "profiles", "regenerate-seed", "fp_1"], "regenerate_seed"),
        (vec!["browser", "profiles", "set-proxy", "fp_1", "--protocol", "direct"], "set_proxy"),
        (vec!["browser", "profiles", "test-proxy", "fp_1", "--auto-align-geo"], "test_proxy"),
        (vec!["browser", "profiles", "audit", "fp_1", "--probe-exit-ip"], "audit"),
        (vec!["browser", "profiles", "bind-space", "fp_1", "sp_7"], "bind_space"),
        (vec!["browser", "profiles", "unbind-space", "fp_1", "--space-id", "sp_7"], "unbind_space"),
        (vec!["browser", "profiles", "bind-bot", "fp_1", "bot_42"], "bind_bot"),
    ] {
        let parsed = parse_args(&args(&argv), &registry, &schema, None)
            .unwrap_or_else(|e| panic!("failed parsing {argv:?}: {e}"));
        assert!(matches!(
            parsed.command,
            CliCommand::Unified(UnifiedCommand::Browser(ref b))
                if matches!(b.op, BrowserCliOp::Profiles { ref action, .. } if action == expected_action)
        ));
    }

    // 3. spaces create --profile-id and tabs --open --profile-id
    let sp = parse_args(
        &args(&["browser", "spaces", "create", "--name", "Ops", "--profile-id", "fp_99"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse spaces create --profile-id");
    assert!(matches!(
        sp.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::Spaces { ref action, ref profile_id, .. }
                if action == "create" && profile_id.as_deref() == Some("fp_99"))
    ));

    let tb = parse_args(
        &args(&["browser", "tabs", "--open", "https://example.com", "--profile-id", "fp_99"]),
        &registry,
        &schema,
        None,
    )
    .expect("parse tabs --open --profile-id");
    assert!(matches!(
        tb.command,
        CliCommand::Unified(UnifiedCommand::Browser(ref b))
            if matches!(b.op, BrowserCliOp::Tabs { ref open_url, ref profile_id, .. }
                if open_url.as_deref() == Some("https://example.com") && profile_id.as_deref() == Some("fp_99"))
    ));

    // 4. Missing required profile_id fails validation cleanly
    let bad = parse_args(&args(&["browser", "profiles", "audit"]), &registry, &schema, None)
        .expect_err("audit without profile_id must fail");
    assert_eq!(bad.exit_code(), 2);
}

