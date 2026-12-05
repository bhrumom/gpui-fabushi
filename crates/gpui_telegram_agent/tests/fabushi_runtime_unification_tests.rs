//! Integration tests for Slice W2.5-E unified Fabushi agent runtime:
//! - `pub mod fabushi` re-exports `opencode::*` alongside `pub mod opencode`
//! - `ToolInputRepair` & `ToolOutputSpiller` wired live into `HermesToolExecutor::execute`
//! - `BrowserPolicy` (`BrowserSafetyPolicy`) enforced live in `BrowserAutomationSession::prepare_step`
//! - `AgentMode` (`Plan` / `Explore`) & `LayeredConfigLoader` wired into `HermesEngine` & `HermesToolExecutor`
//! - `ReverseMcpBridge` (`McpRuntimeBridge`) wired into `HermesToolExecutor` & `McpRegistry`

use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use bot_browser::backend::{
    ActionOutcome, BrowserSessionBackend, KeyInputEvent, NavigationResult, PointerInputEvent,
};
use bot_browser::types::{
    BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserSnapshot, NormalizedOrigin,
    SemanticLocator,
};
use gpui_telegram_agent::fabushi::{
    self, AgentMode, BrowserAutomationSession, BrowserGrant, BrowserSafetyPolicy,
    BrowserSessionConfig, Delivery, FabushiAgentEngine, FabushiEngineConfig, FabushiToolContext,
    FabushiToolExecutor, McpRuntimeBridge, Refusal, ToolOutputSpooler,
    register_reverse_mcp_bridge_tools,
};
use gpui_telegram_agent::hermes::browser_session::SessionBackendSource;
use gpui_telegram_agent::mcp::McpRegistry;
use serde_json::{json, Value};
use tempfile::TempDir;

struct MockBrowserBackend;

#[async_trait]
impl BrowserSessionBackend for MockBrowserBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let origin = NormalizedOrigin::parse(url)?.as_str().to_string();
        Ok(NavigationResult {
            url: url.to_string(),
            origin,
            title: "Example".into(),
            duration_ms: 1,
            backend: BrowserBackendKind::MockCdp,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        Ok("https://example.com".into())
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok("Example".into())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        Ok(BrowserSnapshot {
            url: "https://example.com".into(),
            origin: "https://example.com".into(),
            title: "Example".into(),
            text_excerpt: String::new(),
            interactive_elements: Vec::new(),
            redacted_field_count: 0,
            ..Default::default()
        })
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(Value::Null)
    }

    async fn click_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "click".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn fill_locator(
        &self,
        _locator: &SemanticLocator,
        _value: &str,
        _is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "fill".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn press_key(&self, _key: &str) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "press_key".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn scroll(&self, _delta_x: f64, _delta_y: f64) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn wait_for_locator(
        &self,
        _locator: &SemanticLocator,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "wait_for".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn extract_text_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<String, BotBrowserError> {
        Ok(String::new())
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(vec![0x89, b'P', b'N', b'G'])
    }

    async fn export_cookies(
        &self,
        _domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        Ok(Vec::new())
    }

    async fn import_cookies(&self, _cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        Ok(0)
    }

    async fn dispatch_pointer_event(
        &self,
        _event: PointerInputEvent,
    ) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

#[tokio::test]
async fn fabushi_tool_executor_wires_tool_input_repair_and_output_spiller() {
    let tmp = TempDir::new().expect("tempdir");
    let sample_path = tmp.path().join("notes.txt");
    let big_body: String = (1..=80)
        .map(|i| format!("line-{i:03}: fabushi unified agent runtime test payload"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&sample_path, &big_body).expect("write notes.txt");

    let spill_root = tmp.path().join("spill_data");
    let spiller = Arc::new(ToolOutputSpooler::new(&spill_root).with_limits(5, 256));
    let ctx = FabushiToolContext::new(tmp.path()).with_tool_output_spiller(spiller);

    // 1. Stringified integer arguments ("offset": "1", "limit": "50") are repaired via ToolInputRepair
    //    AND oversized output spills losslessly to disk via ToolOutputSpiller.
    let res = FabushiToolExecutor::execute(
        "read_file",
        json!({
            "path": "notes.txt",
            "offset": "1",
            "limit": "50"
        }),
        &ctx,
    )
    .await;
    assert!(
        res.success,
        "read_file with stringified ints should succeed: {}",
        res.output
    );
    assert!(
        res.output.contains("[Tool output truncated"),
        "oversized output must be truncated and spilled: {}",
        res.output
    );
    let spill_dir = spill_root.join("tool-output");
    let spilled_files: Vec<_> = fs::read_dir(&spill_dir)
        .expect("spill_dir exists")
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(spilled_files.len(), 1, "expected 1 lossless spill file");
    let spilled_content = fs::read_to_string(spilled_files[0].path()).expect("read spilled file");
    assert!(
        spilled_content.contains("line-040:") && spilled_content.contains("<tool-repair"),
        "spilled file must preserve full output and <tool-repair> feedback"
    );

    // 2. Small repaired call emits <tool-repair> feedback inline without spilling.
    let small_res = FabushiToolExecutor::execute(
        "read_file",
        json!({
            "path": "notes.txt",
            "offset": "1",
            "limit": "1"
        }),
        &ctx,
    )
    .await;
    assert!(
        small_res.success,
        "small read_file should succeed: {}",
        small_res.output
    );
    assert!(
        small_res.output.contains("<tool-repair"),
        "repaired input must include <tool-repair> note: {}",
        small_res.output
    );
}

#[tokio::test]
async fn browser_session_enforces_opencode_browser_policy_in_prepare_step() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("fake_home");
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&ws).expect("mkdir ws");

    let backend: Arc<dyn BrowserSessionBackend> = Arc::new(MockBrowserBackend);
    let sess = BrowserAutomationSession::new(
        "sess_policy",
        SessionBackendSource::Registered(backend),
        BrowserSessionConfig::default(),
    );
    sess.set_safety_policy(BrowserSafetyPolicy::new(&ws, Some(home)));

    for bad_url in [
        "file:///etc/passwd",
        "https://user:pass@evil.example.com/secret",
        "oc-preview://ws/a/../../etc/passwd",
        "oc-preview://ws/NUL.log",
        "http://insecure.example.com/login",
    ] {
        let err = sess
            .prepare_step("browser_navigate", None, Some(bad_url.to_string()))
            .await
            .expect_err(&format!("BrowserPolicy must reject {bad_url}"));
        assert!(
            err.to_string().contains("Refusal::"),
            "expected structured Refusal error for {bad_url}, got: {err}"
        );
    }

    // Valid HTTPS and loopback HTTP pass BrowserPolicy cleanly.
    let ok_https = sess
        .prepare_step("browser_navigate", None, Some("https://example.com/ok".into()))
        .await;
    assert!(ok_https.is_ok(), "https URL must pass: {ok_https:?}");
    let ok_loopback = sess
        .prepare_step(
            "browser_navigate",
            None,
            Some("http://127.0.0.1:4173/preview".into()),
        )
        .await;
    assert!(ok_loopback.is_ok(), "loopback http must pass: {ok_loopback:?}");

    assert!(sess.check_cdp_method("Page.captureScreenshot").is_ok());
    assert!(matches!(
        sess.check_cdp_method("Browser.setDownloadBehavior"),
        Err(Refusal::CdpDisallowed(_))
    ));
    assert_eq!(
        sess.sanitize_download_name("../../CON.txt"),
        "_CON.txt"
    );
}

#[tokio::test]
async fn hermes_engine_enforces_plan_and_explore_modes_and_loads_layered_config() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join("src")).expect("mkdir src");
    fs::write(ws.join("README.md"), "# Fabushi Repo\n").expect("write README");
    fs::write(ws.join(".env"), "SECRET_TOKEN=topsecret\n").expect("write .env");
    fs::write(
        ws.join("opencode.jsonc"),
        r#"{
            // Layered project config loaded automatically by HermesEngine
            "model": "fabushi/go-coder",
            "instructions": ["AGENTS.md"]
        }"#,
    )
    .expect("write opencode.jsonc");

    let cfg = FabushiEngineConfig {
        workspace_root: ws.clone(),
        data_dir: Some(tmp.path().join("data")),
        ..Default::default()
    };
    let engine = FabushiAgentEngine::new(cfg).expect("boot engine");
    assert_eq!(
        engine.layered_opencode_config().model.as_deref(),
        Some("fabushi/go-coder")
    );
    assert_eq!(
        engine.layered_opencode_config().instructions,
        vec!["AGENTS.md".to_string()]
    );

    let sid = "sess_mode_guard";
    // Switch to Plan mode -> repo writes blocked, `.opencode/plan/*` allowed, read allowed.
    let switch = engine.set_session_agent_mode(sid, AgentMode::Plan, Delivery::Steer);
    assert_eq!(switch.active_mode, "plan");

    let plan_ctx = engine.build_tool_context(
        sid,
        None,
        None,
        1,
        None,
        0,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    assert_eq!(plan_ctx.agent_mode, AgentMode::Plan);

    let blocked_write = FabushiToolExecutor::execute(
        "write_file",
        json!({ "path": "src/app.rs", "content": "fn main() {}" }),
        &plan_ctx,
    )
    .await;
    assert!(
        !blocked_write.success,
        "Plan mode must block writes outside .opencode/plan/*"
    );
    assert!(
        blocked_write.output.contains("Plan mode"),
        "BlockedError message expected: {}",
        blocked_write.output
    );

    let allowed_plan_write = FabushiToolExecutor::execute(
        "write_file",
        json!({ "path": ".opencode/plan/design.md", "content": "# Plan\n" }),
        &plan_ctx,
    )
    .await;
    assert!(
        allowed_plan_write.success,
        "Plan mode must permit writing inside .opencode/plan/*: {}",
        allowed_plan_write.output
    );

    // Switch to Explore mode -> strictly read-only, .env requires approval, README.md allowed.
    let exp_switch = engine.set_session_agent_mode(sid, AgentMode::Explore, Delivery::Steer);
    assert_eq!(exp_switch.active_mode, "explore");
    let explore_ctx = engine.build_tool_context(
        sid,
        None,
        None,
        2,
        None,
        0,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );

    let blocked_plan_in_explore = FabushiToolExecutor::execute(
        "write_file",
        json!({ "path": ".opencode/plan/design2.md", "content": "# Nope\n" }),
        &explore_ctx,
    )
    .await;
    assert!(
        !blocked_plan_in_explore.success,
        "Explore mode must block all writes"
    );

    let blocked_env = FabushiToolExecutor::execute(
        "read_file",
        json!({ "path": ".env" }),
        &explore_ctx,
    )
    .await;
    assert!(
        !blocked_env.success && blocked_env.output.contains("Explore mode"),
        "Explore mode must guard .env reads: {}",
        blocked_env.output
    );

    let ok_readme = FabushiToolExecutor::execute(
        "read_file",
        json!({ "path": "README.md" }),
        &explore_ctx,
    )
    .await;
    assert!(ok_readme.success && ok_readme.output.contains("Fabushi Repo"));

    // Switch back to Build -> src/app.rs write succeeds.
    engine.set_session_agent_mode(sid, AgentMode::Build, Delivery::Steer);
    let build_ctx = engine.build_tool_context(
        sid,
        None,
        None,
        3,
        None,
        0,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    let ok_build_write = FabushiToolExecutor::execute(
        "write_file",
        json!({ "path": "src/app.rs", "content": "fn main() {}\n" }),
        &build_ctx,
    )
    .await;
    assert!(
        ok_build_write.success,
        "Build mode must allow repo writes: {}",
        ok_build_write.output
    );
}

#[tokio::test]
async fn reverse_mcp_bridge_wires_into_hermes_tool_executor_and_mcp_registry() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::write(ws.join("lib.rs"), "pub fn hello() {}\n").expect("write lib.rs");

    let bridge = Arc::new(McpRuntimeBridge::new(&ws, None));
    let ctx = FabushiToolContext::new(&ws).with_reverse_mcp_bridge(Arc::clone(&bridge));

    // Exposed in list_specs when MCP toolset is enabled.
    let specs = FabushiToolExecutor::list_specs(&ctx);
    assert!(specs.iter().any(|s| s.name == "open_file"));
    assert!(specs.iter().any(|s| s.name == "browser_open"));

    // open_file executes through ReverseMcpBridge with schema-repaired integer line number.
    let open_res = FabushiToolExecutor::execute(
        "open_file",
        json!({ "path": "lib.rs", "line": "1" }),
        &ctx,
    )
    .await;
    assert!(open_res.success, "open_file should succeed: {}", open_res.output);

    // browser_open is refused without BrowserGrant::Held.
    let denied_browser = FabushiToolExecutor::execute(
        "browser_open",
        json!({ "url": "https://example.com" }),
        &ctx,
    )
    .await;
    assert!(
        !denied_browser.success && denied_browser.output.contains("GrantRequired"),
        "browser_open must require BrowserGrant::Held: {}",
        denied_browser.output
    );

    // Grant access -> valid https succeeds, hostile file:// still blocked.
    let grant = bridge.grant_browser_access("sess_bridge");
    assert!(matches!(grant, BrowserGrant::Held { .. }));
    let ok_browser = FabushiToolExecutor::execute(
        "browser_open",
        json!({ "url": "https://example.com" }),
        &ctx,
    )
    .await;
    assert!(
        ok_browser.success,
        "browser_open with grant should succeed: {}",
        ok_browser.output
    );

    let hostile_browser = FabushiToolExecutor::execute(
        "browser_open",
        json!({ "url": "file:///etc/passwd" }),
        &ctx,
    )
    .await;
    assert!(!hostile_browser.success && hostile_browser.output.contains("Refusal::Blocked"));

    // Also verify McpRegistry bridge registration helper.
    let mut reg = McpRegistry::new();
    let count = register_reverse_mcp_bridge_tools(&mut reg, Arc::clone(&bridge));
    assert!(count >= 6, "expected reverse MCP tools registered in McpRegistry");
    assert!(reg.get("open_file").is_some());
    let via_reg = reg
        .execute_tool("open_file", json!({ "path": "lib.rs" }))
        .expect("open_file via McpRegistry handler");
    assert_eq!(via_reg["ok"], json!(true));
    let _ = fabushi::AgentMode::Build;
}
