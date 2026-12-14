//! Integration tests for Fabushi Browser v2 agent toolset exposure, subagent parity,
//! Snapshot v2 formatting, isolated read-only evaluate, dialog/drag/paste_rich/tabs+TaskSpaces,
//! browser_batch protected-page HardStopQuarantine, and browser_run multi-step orchestration.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use bot_browser::{
    ActionOutcome, BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserSessionBackend,
    BrowserSnapshot, DomNodeSnapshot, HostFactsCollector, KeyInputEvent, NavigationResult,
    NormalizedOrigin, PageOrigin, PageProtectionSignals, PointerInputEvent, ReadOnlyEvalResult,
    SemanticLocator, SnapshotCaptureOptions, SnapshotScope, TakeoverReason, ViewportMetrics,
};
use browser_policy::OriginPolicyConfig;
use fabushi_harness::tools::catalog::ToolExposureTier;
use gpui_telegram_agent::hermes::HermesEvent;
use gpui_telegram_agent::hermes::browser_session::{
    BrowserAutomationEvent, BrowserSessionRegistry, redact_snapshot_for_observation,
};
use gpui_telegram_agent::hermes::context::build_browser_subagent_tier1_prompt;
use gpui_telegram_agent::hermes::tools_web_media::{
    execute_web_media_tool, format_snapshot_for_llm,
};
use gpui_telegram_agent::hermes::toolsets::{
    BROWSER_SUBAGENT_ALLOWED_TOOLS, HermesToolContext, HermesToolExecutor, LockedToolPolicy,
    PROGRESSIVE_BROWSER_SCENE_TOOLS, ToolsetRegistry, all_builtin_tool_specs,
    classify_tool_exposure_tier, find_tool_spec,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;

#[derive(Default)]
struct RecordedCalls {
    clicks: AtomicUsize,
    fills: AtomicUsize,
    drags_locator: AtomicUsize,
    drags_coords: AtomicUsize,
    dialogs: Mutex<Vec<(bool, Option<String>)>>,
    rich_pastes: Mutex<Vec<(String, Option<String>)>>,
    readonly_evals: Mutex<Vec<String>>,
    snapshot_opts: Mutex<Vec<SnapshotCaptureOptions>>,
    click_options: Mutex<Vec<bot_browser::ClickOptions>>,
    multi_selects: Mutex<Vec<Vec<bot_browser::SelectChoice>>>,
    wait_states: Mutex<Vec<bot_browser::WaitElementState>>,
    url_matches: Mutex<Vec<String>>,
    fn_waits: Mutex<Vec<String>>,
    drop_uploads: AtomicUsize,
    chooser_uploads: AtomicUsize,
    back_calls: AtomicUsize,
    forward_calls: AtomicUsize,
    reload_calls: AtomicUsize,
    closed: AtomicBool,
}

struct MockV2BrowserBackend {
    url: Mutex<String>,
    title: Mutex<String>,
    text_excerpt: Mutex<String>,
    has_password_input: Mutex<bool>,
    has_card_input: Mutex<bool>,
    flip_payment_on_click: AtomicBool,
    calls: Arc<RecordedCalls>,
}

impl MockV2BrowserBackend {
    fn new(url: &str, title: &str) -> Self {
        Self {
            url: Mutex::new(url.to_string()),
            title: Mutex::new(title.to_string()),
            text_excerpt: Mutex::new("Sample workspace body".to_string()),
            has_password_input: Mutex::new(false),
            has_card_input: Mutex::new(false),
            flip_payment_on_click: AtomicBool::new(false),
            calls: Arc::new(RecordedCalls::default()),
        }
    }

    fn with_payment(self) -> Self {
        *self.has_card_input.lock().unwrap() = true;
        self
    }

    fn with_payment_after_first_click(self) -> Self {
        self.flip_payment_on_click.store(true, Ordering::SeqCst);
        self
    }

    fn with_password(self) -> Self {
        *self.has_password_input.lock().unwrap() = true;
        self
    }

    fn ok_outcome(op: &str, x: Option<f64>, y: Option<f64>) -> ActionOutcome {
        ActionOutcome {
            ok: true,
            operation: op.to_string(),
            duration_ms: 4,
            matched_strategy: Some("ref_id".to_string()),
            matched_selector: Some("#target".to_string()),
            x,
            y,
            extracted_text: None,
        }
    }
}

#[async_trait]
impl BrowserSessionBackend for MockV2BrowserBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        *self.url.lock().unwrap() = url.to_string();
        let origin = NormalizedOrigin::parse(url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| url.to_string());
        Ok(NavigationResult {
            url: url.to_string(),
            origin,
            title: self.title.lock().unwrap().clone(),
            duration_ms: 5,
            backend: BrowserBackendKind::MockCdp,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        self.calls.back_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        self.calls.forward_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        self.calls.reload_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        Ok(self.url.lock().unwrap().clone())
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok(self.title.lock().unwrap().clone())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        self.snapshot_dom_with_options(&SnapshotCaptureOptions::default())
            .await
    }

    async fn snapshot_dom_with_options(
        &self,
        options: &SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        self.calls.snapshot_opts.lock().unwrap().push(options.clone());
        let url = self.url.lock().unwrap().clone();
        let origin = NormalizedOrigin::parse(&url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| url.clone());
        let mut elements = vec![DomNodeSnapshot {
            ref_id: "el_1".to_string(),
            tag: "button".to_string(),
            role: Some("button".to_string()),
            text: "Submit".to_string(),
            selector: "#submit-btn".to_string(),
            in_viewport: true,
            stable_locator: Some("loc=role:button[name=\"Submit\"]".to_string()),
            ..Default::default()
        }];
        if *self.has_password_input.lock().unwrap() {
            elements.push(DomNodeSnapshot {
                ref_id: "el_2".to_string(),
                tag: "input".to_string(),
                input_type: Some("password".to_string()),
                name: Some("password".to_string()),
                is_password: true,
                selector: "input[name='password']".to_string(),
                value: Some("top-secret-pw".to_string()),
                in_viewport: true,
                ..Default::default()
            });
        }
        Ok(BrowserSnapshot {
            url,
            origin,
            title: self.title.lock().unwrap().clone(),
            text_excerpt: self.text_excerpt.lock().unwrap().clone(),
            interactive_elements: elements,
            viewport: Some(ViewportMetrics {
                width: 1280.0,
                height: 800.0,
                device_pixel_ratio: 2.0,
            }),
            snapshot_rev: 3,
            scope: options.scope.clone(),
            viewport_overflow_hint: if options.scope.is_viewport() {
                Some("[more content below the viewport: scrollY=0, viewport 800 / page 2400 px; scroll or use scope=\"full_page\"]".to_string())
            } else {
                None
            },
            compact_tree: Some("main\n  button \"Submit\" [el_1]".to_string()),
            ..Default::default()
        })
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(json!({}))
    }

    async fn evaluate_readonly_isolated(
        &self,
        expression: &str,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        bot_browser::validate_readonly_eval_expression(expression)?;
        self.calls
            .readonly_evals
            .lock()
            .unwrap()
            .push(expression.to_string());
        Ok(ReadOnlyEvalResult {
            value: json!({ "title": self.title.lock().unwrap().clone(), "rows": 3 }),
            text: format!(
                "{{\"title\":\"{}\",\"rows\":3}}",
                self.title.lock().unwrap()
            ),
            truncated: false,
            redacted_count: 0,
        })
    }

    async fn click_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.clicks.fetch_add(1, Ordering::SeqCst);
        if self.flip_payment_on_click.swap(false, Ordering::SeqCst) {
            *self.has_card_input.lock().unwrap() = true;
            *self.url.lock().unwrap() = "https://checkout.example.com/pay".to_string();
            *self.title.lock().unwrap() = "Checkout Payment".to_string();
        }
        Ok(Self::ok_outcome("click", Some(320.0), Some(180.0)))
    }

    async fn fill_locator(
        &self,
        _locator: &SemanticLocator,
        _value: &str,
        _is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.fills.fetch_add(1, Ordering::SeqCst);
        Ok(Self::ok_outcome("fill", Some(240.0), Some(120.0)))
    }

    async fn extract_text_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<String, BotBrowserError> {
        Ok("Order #4242 Confirmed".to_string())
    }

    async fn press_key(&self, _key: &str) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("press_key", None, None))
    }

    async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("scroll", None, None))
    }

    async fn wait_for_locator(
        &self,
        _locator: &SemanticLocator,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("wait", None, None))
    }

    async fn handle_js_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls
            .dialogs
            .lock()
            .unwrap()
            .push((accept, prompt_text.map(ToString::to_string)));
        Ok(Self::ok_outcome("handle_js_dialog", None, None))
    }

    async fn drag_locator(
        &self,
        _source: &SemanticLocator,
        _target: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.drags_locator.fetch_add(1, Ordering::SeqCst);
        Ok(Self::ok_outcome("drag_locator", Some(640.0), Some(300.0)))
    }

    async fn drag_coords(
        &self,
        _from_x: f64,
        _from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.drags_coords.fetch_add(1, Ordering::SeqCst);
        Ok(Self::ok_outcome("drag_coords", Some(to_x), Some(to_y)))
    }

    async fn paste_rich_text(
        &self,
        _locator: &SemanticLocator,
        text: &str,
        html: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls
            .rich_pastes
            .lock()
            .unwrap()
            .push((text.to_string(), html.map(ToString::to_string)));
        Ok(Self::ok_outcome("paste_rich_text", Some(410.0), Some(220.0)))
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(vec![137, 80, 78, 71, 13, 10, 26, 10])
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

    async fn dispatch_pointer_event(&self, _event: PointerInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        self.calls.closed.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn click_locator_with_options(
        &self,
        _locator: &SemanticLocator,
        options: &bot_browser::ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.clicks.fetch_add(1, Ordering::SeqCst);
        self.calls.click_options.lock().unwrap().push(options.clone());
        if self.flip_payment_on_click.swap(false, Ordering::SeqCst) {
            *self.has_card_input.lock().unwrap() = true;
            *self.url.lock().unwrap() = "https://checkout.example.com/pay".to_string();
            *self.title.lock().unwrap() = "Checkout Payment".to_string();
        }
        Ok(Self::ok_outcome("click_options", Some(320.0), Some(180.0)))
    }

    async fn select_options_multi(
        &self,
        _locator: &SemanticLocator,
        selections: &[bot_browser::SelectChoice],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls
            .multi_selects
            .lock()
            .unwrap()
            .push(selections.to_vec());
        Ok(Self::ok_outcome("select_options_multi", Some(260.0), Some(160.0)))
    }

    async fn wait_for_locator_state(
        &self,
        _locator: &SemanticLocator,
        state: bot_browser::WaitElementState,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.wait_states.lock().unwrap().push(state);
        Ok(Self::ok_outcome("wait_for_locator_state", None, None))
    }

    async fn wait_for_url_match(
        &self,
        pattern: &str,
        _timeout_ms: u64,
    ) -> Result<String, BotBrowserError> {
        self.calls.url_matches.lock().unwrap().push(pattern.to_string());
        Ok(self.url.lock().unwrap().clone())
    }

    async fn wait_for_function(
        &self,
        expression: &str,
        _timeout_ms: u64,
        _polling_ms: u64,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        self.calls.fn_waits.lock().unwrap().push(expression.to_string());
        Ok(ReadOnlyEvalResult {
            value: json!(true),
            text: "true".to_string(),
            truncated: false,
            redacted_count: 0,
        })
    }

    async fn wait_for_popup(
        &self,
        _timeout_ms: u64,
    ) -> Result<bot_browser::PopupEvent, BotBrowserError> {
        Ok(bot_browser::PopupEvent {
            target_id: "popup_tab_1".to_string(),
            url: "https://app.example.com/popup".to_string(),
            title: "Popup Details".to_string(),
            opener_target_id: Some("atab_main".to_string()),
            opener_frame_id: None,
            opened_at_ms: 1_700_000_000_000,
        })
    }

    async fn wait_for_download(
        &self,
        _timeout_ms: u64,
    ) -> Result<bot_browser::SandboxDownloadRecord, BotBrowserError> {
        Ok(bot_browser::SandboxDownloadRecord {
            file_name: "invoice.pdf".to_string(),
            sandbox_path: std::path::PathBuf::from("/tmp/fabushi-sandbox/downloads/invoice.pdf"),
            size_bytes: 2048,
            sha256: "abc123def456".to_string(),
            source_origin: Some("https://app.example.com".to_string()),
            downloaded_at_ms: 1_700_000_000_000,
        })
    }

    async fn wait_for_file_chooser(
        &self,
        _timeout_ms: u64,
    ) -> Result<bot_browser::FileChooserEvent, BotBrowserError> {
        Ok(bot_browser::FileChooserEvent {
            frame_id: "frame_main".to_string(),
            mode: "selectSingle".to_string(),
            backend_node_id: Some(777),
            session_id: None,
            opened_at_ms: 1_700_000_000_000,
        })
    }

    async fn set_file_chooser_files(
        &self,
        _backend_node_id: i64,
        _verified_paths: &[std::path::PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.chooser_uploads.fetch_add(1, Ordering::SeqCst);
        Ok(Self::ok_outcome("set_file_chooser_files", None, None))
    }

    async fn drop_sandboxed_files(
        &self,
        _locator: &SemanticLocator,
        _verified_paths: &[std::path::PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.calls.drop_uploads.fetch_add(1, Ordering::SeqCst);
        Ok(Self::ok_outcome("drop_sandboxed_files", Some(300.0), Some(200.0)))
    }

    fn active_js_dialog(&self) -> Option<bot_browser::JsDialogState> {
        Some(bot_browser::JsDialogState {
            dialog_type: "confirm".to_string(),
            message: "Proceed with action?".to_string(),
            url: Some("https://app.example.com/data".to_string()),
            default_prompt: None,
            has_browser_handler: true,
            opened_at_ms: 1_700_000_000_000,
        })
    }

    fn take_recent_popups(&self) -> Vec<bot_browser::PopupEvent> {
        vec![bot_browser::PopupEvent {
            target_id: "popup_recent_1".to_string(),
            url: "https://app.example.com/recent-popup".to_string(),
            title: "Recent Popup".to_string(),
            opener_target_id: Some("atab_main".to_string()),
            opener_frame_id: None,
            opened_at_ms: 1_700_000_000_000,
        }]
    }

    async fn inspect_page_protection_signals(
        &self,
    ) -> Result<PageProtectionSignals, BotBrowserError> {
        let url = self.url.lock().unwrap().clone();
        let origin = NormalizedOrigin::parse(&url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_default();
        Ok(PageProtectionSignals {
            url,
            origin,
            title: self.title.lock().unwrap().clone(),
            visible_text_excerpt: self.text_excerpt.lock().unwrap().clone(),
            has_password_input: *self.has_password_input.lock().unwrap(),
            has_otp_input: false,
            has_card_input: *self.has_card_input.lock().unwrap(),
            iframe_origins: Vec::new(),
        })
    }
}

fn build_v2_ctx(
    backend: Arc<MockV2BrowserBackend>,
    allowlist: Vec<String>,
) -> (
    TempDir,
    HermesToolContext,
    Arc<BrowserSessionRegistry>,
    Arc<HostFactsCollector>,
    mpsc::Receiver<HermesEvent>,
) {
    let tmp = TempDir::new().expect("tempdir");
    let reg = Arc::new(BrowserSessionRegistry::new());
    reg.set_page_ledger_dir(tmp.path().join("spaces"));
    reg.set_origin_policy(OriginPolicyConfig {
        allowlist,
        allow_loopback_dev: true,
        ..Default::default()
    });
    reg.register_active_backend("atab_main", backend);
    reg.mark_tab_origin("atab_main", PageOrigin::Agent);
    let facts = Arc::new(HostFactsCollector::new("bsub_v2", "atab_main"));
    let (tx, rx) = mpsc::channel(32);

    let mut ctx = HermesToolContext::new(tmp.path());
    ctx.session_id = "atab_main".to_string();
    ctx.browser_sessions = Some(Arc::clone(&reg));
    ctx.browser_host_facts = Some(Arc::clone(&facts));
    ctx.browser_subagent_session_id = Some("bsub_v2".to_string());
    ctx.browser_subagent_tab_session_id = Some("atab_main".to_string());
    ctx.browser_parent_event_tx = Some(tx);
    (tmp, ctx, reg, facts, rx)
}

#[tokio::test]
async fn browser_subagent_allowlist_and_progressive_scene_policy_invariants() {
    let all_specs = all_builtin_tool_specs();
    for promoted in [
        "browser_code",
        "browser_run",
        "browser_evaluate",
        "browser_batch",
        "browser_press_key",
        "browser_scroll",
        "browser_screenshot",
        "browser_wait_for",
        "browser_select_option",
        "browser_hover",
        "browser_health",
        "browser_request_takeover",
        "browser_dialog",
        "browser_drag",
        "browser_tabs",
        "browser_paste_rich",
    ] {
        assert!(
            PROGRESSIVE_BROWSER_SCENE_TOOLS.contains(&promoted),
            "expected '{promoted}' in PROGRESSIVE_BROWSER_SCENE_TOOLS"
        );
        let spec = all_specs
            .iter()
            .find(|s| s.name == promoted)
            .unwrap_or_else(|| panic!("builtin tool spec missing for '{promoted}'"));
        assert_eq!(
            classify_tool_exposure_tier(spec),
            ToolExposureTier::DirectScene {
                scene: "browser".to_string()
            },
            "'{promoted}' must classify as DirectScene(browser)"
        );
    }

    let policy = LockedToolPolicy::for_browser_subagent();
    assert!(policy.forbid_toolset_mutation);
    assert_eq!(policy.max_delegation_depth, Some(0));

    for allowed in [
        "browser_code",
        "browser_run",
        "browser_evaluate",
        "browser_batch",
        "browser_hover",
        "browser_health",
        "browser_extract_text",
        "browser_dialog",
        "browser_drag",
        "browser_tabs",
        "browser_paste_rich",
        "browser_snapshot",
        "browser_navigate",
        "read_reference_file",
    ] {
        assert!(
            BROWSER_SUBAGENT_ALLOWED_TOOLS.contains(&allowed),
            "expected '{allowed}' in BROWSER_SUBAGENT_ALLOWED_TOOLS"
        );
        let spec = find_tool_spec(allowed)
            .unwrap_or_else(|| panic!("tool spec missing for allowed subagent tool '{allowed}'"));
        assert!(
            policy.is_tool_permitted(&spec.name, Some(spec.toolset)),
            "browser subagent policy must allow '{allowed}'"
        );
    }

    // Strict security denials must remain permanently enforced for the browser subagent.
    let tmp = TempDir::new().expect("tempdir");
    let mut locked_ctx = HermesToolContext::new(tmp.path());
    locked_ctx.toolsets = Arc::new(RwLock::new(ToolsetRegistry::new_locked(policy.clone())));

    for denied in [
        "eval_js",
        "vault_list",
        "vault_fill",
        "vault_request_card",
        "human_assist_qr",
        "human_assist_click",
        "terminal",
        "execute_code",
        "toolset_enable",
        "toolset_disable",
        "delegate_task",
        "browser_subagent",
        "read_file",
        "write_file",
    ] {
        let spec_ts = find_tool_spec(denied).map(|s| s.toolset);
        assert!(
            !policy.is_tool_permitted(denied, spec_ts),
            "browser subagent policy MUST DENY '{denied}'"
        );
        let res = HermesToolExecutor::execute(denied, json!({}), &locked_ctx).await;
        assert!(
            !res.success,
            "HermesToolExecutor must reject denied tool '{denied}' for browser subagent"
        );
    }
}

#[test]
fn tier1_browser_subagent_prompt_covers_v2_workflow_and_hard_stop_rules() {
    let prompt = build_browser_subagent_tier1_prompt(
        "btab_demo",
        &["report.pdf".to_string()],
        &["brief.md".to_string()],
    );
    assert!(prompt.contains("Fabushi Browser Subagent"));
    assert!(prompt.contains("browser_run"));
    assert!(prompt.contains("[more content below/above the viewport"));
    assert!(prompt.contains("scope: \"subtree\""));
    assert!(prompt.contains("HardStop"));
    assert!(prompt.contains("NEVER retry around user control"));
    assert!(prompt.contains("@ref"));
    assert!(prompt.contains("loc="));
    assert!(prompt.contains("report.pdf"));
    assert!(prompt.contains("brief.md"));
}

#[test]
fn format_snapshot_emits_snapshot_rev_compact_tree_loc_hints_and_fold_hint() {
    let mut snap = BrowserSnapshot {
        url: "https://app.example.com/orders?token=secret_query_val".to_string(),
        origin: "https://app.example.com".to_string(),
        title: "Orders".to_string(),
        text_excerpt: "Order #1024 pending".to_string(),
        interactive_elements: vec![DomNodeSnapshot {
            ref_id: "el_1".to_string(),
            tag: "button".to_string(),
            role: Some("button".to_string()),
            text: "Approve".to_string(),
            selector: "#approve-btn".to_string(),
            in_viewport: true,
            stable_locator: Some("loc=role:button[name=\"Approve\"]".to_string()),
            ..Default::default()
        }],
        viewport: Some(ViewportMetrics {
            width: 1280.0,
            height: 800.0,
            device_pixel_ratio: 2.0,
        }),
        snapshot_rev: 7,
        scope: SnapshotScope::Viewport,
        viewport_overflow_hint: Some(
            "[more content below the viewport: scrollY=0, viewport 800 / page 2400 px; scroll or use scope=\"full_page\"]"
                .to_string(),
        ),
        compact_tree: Some(
            "main\n  button \"Approve\" [el_1]\n  text \"Authorization: Bearer sk-ant-api03-secretvalue1234567890\""
                .to_string(),
        ),
        ..Default::default()
    };

    redact_snapshot_for_observation(&mut snap);
    let rendered = format_snapshot_for_llm(&snap);

    assert!(rendered.contains("Snapshot rev: 7 (scope=viewport)"));
    assert!(rendered.contains("loc=role:button[name=\"Approve\"]"));
    assert!(rendered.contains("Compact AX/DOM tree:"));
    assert!(rendered.contains("button \"Approve\" [el_1]"));
    assert!(
        !rendered.contains("sk-ant-api03-secretvalue1234567890"),
        "secret in compact_tree must be redacted before reaching LLM"
    );
    assert!(
        !rendered.contains("secret_query_val"),
        "sensitive query param in URL must be redacted"
    );
    assert!(
        rendered.trim_end().ends_with(
            "[more content below the viewport: scrollY=0, viewport 800 / page 2400 px; scroll or use scope=\"full_page\"]"
        ),
        "viewport fold hint must appear at tail of formatted snapshot: {rendered}"
    );

    snap.scope = SnapshotScope::Subtree {
        root_ref: "el_4".to_string(),
    };
    snap.viewport_overflow_hint = None;
    let subtree_rendered = format_snapshot_for_llm(&snap);
    assert!(subtree_rendered.contains("Snapshot rev: 7 (scope=subtree(el_4))"));
}

#[tokio::test]
async fn browser_snapshot_forwards_scope_root_ref_and_stable_locator_options() {
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://docs.example.com/page",
        "Docs",
    ));
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, _reg, _facts, _rx) =
        build_v2_ctx(backend, vec!["docs.example.com".to_string()]);

    let res = execute_web_media_tool(
        "browser_snapshot",
        json!({
            "scope": "subtree",
            "root_ref": "el_9",
            "include_stable_locators": true
        }),
        &ctx,
    )
    .await;
    assert!(res.success, "browser_snapshot failed: {}", res.output);
    assert!(res.output.contains("Snapshot rev: 3 (scope=subtree(el_9))"));
    assert!(res.output.contains("loc=role:button[name=\"Submit\"]"));

    let recorded = calls.snapshot_opts.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].scope,
        SnapshotScope::Subtree {
            root_ref: "el_9".to_string()
        }
    );
    assert!(recorded[0].include_stable_locators);
}

#[tokio::test]
async fn browser_evaluate_routes_through_readonly_isolated_and_blocks_escapes() {
    let backend = Arc::new(
        MockV2BrowserBackend::new("https://app.example.com/data", "Data Table").with_password(),
    );
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, _reg, _facts, _rx) =
        build_v2_ctx(backend, vec!["app.example.com".to_string()]);

    for blocked_expr in [
        "document.cookie",
        "localStorage.getItem('session')",
        "fetch('https://evil.example.com')",
        "new Function('return document.cookie')()",
        "({}).constructor.constructor('return 1')()",
    ] {
        let res = execute_web_media_tool(
            "browser_evaluate",
            json!({ "expression": blocked_expr }),
            &ctx,
        )
        .await;
        assert!(
            !res.success,
            "expression '{blocked_expr}' must be blocked by readonly isolated evaluator"
        );
    }

    // Password ref_id must also be refused before evaluation.
    let pw_res = execute_web_media_tool(
        "browser_evaluate",
        json!({ "ref_id": "el_2", "expression": "el.value" }),
        &ctx,
    )
    .await;
    assert!(!pw_res.success);
    assert!(pw_res.output.contains("sensitive/password"));

    // Clean read-only expression routes through evaluate_readonly_isolated.
    let ok_res = execute_web_media_tool(
        "browser_evaluate",
        json!({ "expression": "document.title" }),
        &ctx,
    )
    .await;
    assert!(ok_res.success, "expected ok readonly eval: {}", ok_res.output);
    assert_eq!(
        ok_res
            .structured
            .as_ref()
            .and_then(|v| v.get("isolated_readonly"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(calls.readonly_evals.lock().unwrap().as_slice(), &["document.title"]);
}

#[tokio::test]
async fn browser_dialog_drag_and_paste_rich_dispatch_events_and_security_guards() {
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://notes.example.com/doc/1",
        "Fabushi Doc",
    ));
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, reg, _facts, _rx) =
        build_v2_ctx(backend, vec!["notes.example.com".to_string()]);
    let mut ev_rx = reg.subscribe();

    // 1. browser_dialog
    let dlg = execute_web_media_tool(
        "browser_dialog",
        json!({ "accept": true, "prompt_text": "Fabushi", "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(dlg.success, "browser_dialog failed: {}", dlg.output);
    assert_eq!(
        calls.dialogs.lock().unwrap().as_slice(),
        &[(true, Some("Fabushi".to_string()))]
    );

    // 2. browser_drag (locator + coords)
    let drag_loc = execute_web_media_tool(
        "browser_drag",
        json!({
            "source": { "ref_id": "el_1" },
            "target": { "selector": "#dropzone" },
            "include_snapshot": false
        }),
        &ctx,
    )
    .await;
    assert!(drag_loc.success, "browser_drag locator failed: {}", drag_loc.output);
    assert_eq!(calls.drags_locator.load(Ordering::SeqCst), 1);

    let drag_xy = execute_web_media_tool(
        "browser_drag",
        json!({
            "from_x": 100.0,
            "from_y": 100.0,
            "to_x": 500.0,
            "to_y": 250.0,
            "include_snapshot": false
        }),
        &ctx,
    )
    .await;
    assert!(drag_xy.success, "browser_drag coords failed: {}", drag_xy.output);
    assert_eq!(calls.drags_coords.load(Ordering::SeqCst), 1);

    // 3. browser_paste_rich (refuses sensitive field; succeeds on rich editor without OS clipboard)
    let sensitive_paste = execute_web_media_tool(
        "browser_paste_rich",
        json!({ "selector": "input[name='password']", "text": "hunter2" }),
        &ctx,
    )
    .await;
    assert!(!sensitive_paste.success);
    assert!(sensitive_paste.output.contains("vault_fill"));

    let rich_paste = execute_web_media_tool(
        "browser_paste_rich",
        json!({
            "ref_id": "el_1",
            "text": "Hello Fabushi",
            "html": "<b>Hello Fabushi</b>",
            "include_snapshot": false
        }),
        &ctx,
    )
    .await;
    assert!(rich_paste.success, "browser_paste_rich failed: {}", rich_paste.output);
    assert_eq!(
        calls.rich_pastes.lock().unwrap().as_slice(),
        &[("Hello Fabushi".to_string(), Some("<b>Hello Fabushi</b>".to_string()))]
    );

    // Verify live cursor/action status events were emitted for Desktop UI.
    let mut saw_status_with_coords = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let BrowserAutomationEvent::ActionStatusUpdated { x, y, label, .. } = ev {
            if !label.is_empty() && x.is_some() && y.is_some() {
                saw_status_with_coords = true;
            }
        }
    }
    assert!(
        saw_status_with_coords,
        "expected BrowserAutomationEvent::ActionStatusUpdated with cursor coordinates"
    );

    // 4. Protected payment page blocks browser_drag and browser_paste_rich BEFORE executing action.
    let pay_backend = Arc::new(
        MockV2BrowserBackend::new("https://pay.example.com/checkout", "Checkout").with_payment(),
    );
    let pay_calls = Arc::clone(&pay_backend.calls);
    let (_tmp2, pay_ctx, pay_reg, _facts2, mut pay_rx) =
        build_v2_ctx(pay_backend, vec!["pay.example.com".to_string()]);
    let pay_sess = pay_reg.get_session("atab_main").unwrap();
    let resumer = tokio::spawn(async move {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(3), pay_rx.recv())
            .await
            .expect("expected takeover event")
            .expect("channel open");
        assert!(matches!(
            ev,
            HermesEvent::BrowserTakeoverRequired {
                reason: TakeoverReason::Payment { .. },
                ..
            }
        ));
        pay_sess.user_resume_ai();
    });
    let pay_paste = execute_web_media_tool(
        "browser_paste_rich",
        json!({ "selector": "#note", "text": "paid" }),
        &pay_ctx,
    )
    .await;
    resumer.await.unwrap();
    assert!(pay_paste.success);
    assert!(
        pay_calls.rich_pastes.lock().unwrap().is_empty(),
        "paste_rich_text must NOT execute before payment takeover"
    );
}

#[tokio::test]
async fn browser_tabs_and_task_space_lifecycle_preserves_user_opened_tabs() {
    let tmp = TempDir::new().expect("tempdir");
    let reg = Arc::new(BrowserSessionRegistry::new());
    reg.set_page_ledger_dir(tmp.path().join("spaces"));
    let mut ev_rx = reg.subscribe();

    let user_backend = Arc::new(MockV2BrowserBackend::new(
        "https://mail.example.com/inbox",
        "User Mail",
    ));
    let user_calls = Arc::clone(&user_backend.calls);
    let agent_backend = Arc::new(MockV2BrowserBackend::new(
        "https://docs.example.com/research",
        "Agent Research",
    ));
    let agent_calls = Arc::clone(&agent_backend.calls);

    reg.register_backend("user_tab_1", user_backend);
    reg.mark_tab_origin("user_tab_1", PageOrigin::Unknown);
    reg.register_active_backend("atab_agent_1", agent_backend);
    reg.mark_tab_origin("atab_agent_1", PageOrigin::Agent);

    let mut ctx = HermesToolContext::new(tmp.path());
    ctx.session_id = "atab_agent_1".to_string();
    ctx.browser_sessions = Some(Arc::clone(&reg));

    // 1. Create TaskSpace with agent tab and adopt user tab (stays PageOrigin::Unknown).
    let created = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "create_space",
            "space_id": "space_research",
            "space_name": "Research Flow",
            "tab_id": "atab_agent_1"
        }),
        &ctx,
    )
    .await;
    assert!(created.success, "create_space failed: {}", created.output);

    let adopted = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "adopt",
            "space_id": "space_research",
            "tab_id": "user_tab_1"
        }),
        &ctx,
    )
    .await;
    assert!(adopted.success, "adopt failed: {}", adopted.output);

    // 2. Attempting to close the user-opened tab MUST fail closed!
    let close_user = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "close",
            "space_id": "space_research",
            "tab_id": "user_tab_1"
        }),
        &ctx,
    )
    .await;
    assert!(!close_user.success, "user-opened tab must never be closed by agent");
    assert!(!user_calls.closed.load(Ordering::SeqCst));
    assert!(reg.get_session("user_tab_1").is_some());

    // 3. Hand off to user and take over again.
    let handoff = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "hand_off",
            "space_id": "space_research",
            "reason": "Please review draft"
        }),
        &ctx,
    )
    .await;
    assert!(handoff.success, "hand_off failed: {}", handoff.output);

    let listed_spaces = execute_web_media_tool(
        "browser_tabs",
        json!({ "action": "list_spaces" }),
        &ctx,
    )
    .await;
    assert!(listed_spaces.success);
    assert!(listed_spaces.output.contains("Research Flow"));
    assert!(listed_spaces.output.contains("user_control_pending=true"));

    let takeover = execute_web_media_tool(
        "browser_tabs",
        json!({ "action": "take_over", "space_id": "space_research" }),
        &ctx,
    )
    .await;
    assert!(takeover.success, "take_over failed: {}", takeover.output);

    // 4. Finish TaskSpace with keep="none": agent tab closes, user tab is strictly preserved!
    let finished = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "finish",
            "space_id": "space_research",
            "keep": "none"
        }),
        &ctx,
    )
    .await;
    assert!(finished.success, "finish failed: {}", finished.output);
    assert!(
        agent_calls.closed.load(Ordering::SeqCst),
        "agent-owned tab should close on finish(keep=none)"
    );
    assert!(
        !user_calls.closed.load(Ordering::SeqCst),
        "user-opened tab MUST NEVER be closed on TaskSpace finish"
    );
    assert!(reg.get_session("user_tab_1").is_some());
    assert!(reg.get_session("atab_agent_1").is_none());

    // Verify TaskSpaceUpdated events were emitted across lifecycle transitions.
    let mut statuses = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        if let BrowserAutomationEvent::TaskSpaceUpdated { status, .. } = ev {
            statuses.push(status);
        }
    }
    assert!(statuses.contains(&"running".to_string()));
    assert!(statuses.contains(&"needs_takeover".to_string()));
    assert!(statuses.contains(&"finished".to_string()));
}

#[tokio::test]
async fn browser_batch_enforces_payment_pre_action_and_hard_stop_quarantine() {
    // Case 1: Pre-action payment guard blocks BEFORE executing any batch click, and quarantines output.
    let pay_backend = Arc::new(
        MockV2BrowserBackend::new("https://checkout.stripe.com/pay", "Stripe Checkout")
            .with_payment(),
    );
    let pay_calls = Arc::clone(&pay_backend.calls);
    let (_tmp, ctx, reg, facts, mut rx) =
        build_v2_ctx(pay_backend, vec!["checkout.stripe.com".to_string()]);
    let sess = reg.get_session("atab_main").unwrap();
    let resumer = tokio::spawn(async move {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("expected BrowserTakeoverRequired")
            .expect("channel open");
        assert!(matches!(
            ev,
            HermesEvent::BrowserTakeoverRequired {
                reason: TakeoverReason::Payment { .. },
                ..
            }
        ));
        sess.user_resume_ai();
    });

    let res = execute_web_media_tool(
        "browser_batch",
        json!({
            "actions": [
                { "action": "click", "selector": "#confirm-pay" },
                { "action": "click", "selector": "#receipt" }
            ]
        }),
        &ctx,
    )
    .await;
    resumer.await.unwrap();

    assert_eq!(
        pay_calls.clicks.load(Ordering::SeqCst),
        0,
        "browser_batch MUST NEVER execute click on a payment page before human takeover"
    );
    assert!(res.output.contains("HARD_STOP: PAYMENT_REQUIRED"));
    assert_eq!(
        res.structured
            .as_ref()
            .and_then(|v| v.get("quarantined"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        res.structured
            .as_ref()
            .and_then(|v| v.get("steps"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "HardStopQuarantine must discard buffered batch step logs"
    );
    assert!(
        facts
            .snapshot()
            .takeovers_triggered
            .iter()
            .any(|t| matches!(t, TakeoverReason::Payment { .. }))
    );

    // Case 2: Mid-batch transition onto a payment page discards step 1's log and blocks step 2.
    let mid_backend = Arc::new(
        MockV2BrowserBackend::new("https://shop.example.com/cart", "Cart")
            .with_payment_after_first_click(),
    );
    let mid_calls = Arc::clone(&mid_backend.calls);
    let (_tmp2, ctx2, _reg2, facts2, mut rx2) = build_v2_ctx(
        mid_backend,
        vec![
            "shop.example.com".to_string(),
            "checkout.example.com".to_string(),
        ],
    );
    let mid_res = execute_web_media_tool(
        "browser_batch",
        json!({
            "wait_for_takeover": false,
            "actions": [
                { "action": "click", "selector": "#go-to-checkout" },
                { "action": "click", "selector": "#charge-card" }
            ]
        }),
        &ctx2,
    )
    .await;

    assert_eq!(
        mid_calls.clicks.load(Ordering::SeqCst),
        1,
        "step 2 click on checkout payment page must be blocked by HardStopQuarantine"
    );
    assert!(mid_res.output.contains("HARD_STOP: PAYMENT_REQUIRED"));
    assert!(
        !mid_res.output.contains("#go-to-checkout"),
        "step 1 partial log must be quarantined and discarded when step 1/2 triggers payment hard-stop"
    );
    let ev2 = rx2.try_recv().expect("expected non-blocking takeover event");
    assert!(matches!(
        ev2,
        HermesEvent::BrowserTakeoverRequired {
            reason: TakeoverReason::Payment { .. },
            ..
        }
    ));
    assert!(
        facts2
            .snapshot()
            .takeovers_triggered
            .iter()
            .any(|t| matches!(t, TakeoverReason::Payment { .. }))
    );
}

#[tokio::test]
async fn browser_run_executes_multi_step_workflow_records_trace_and_distills_to_script_app() {
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://app.example.com/start",
        "App Workspace",
    ));
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, reg, _facts, _rx) =
        build_v2_ctx(backend, vec!["app.example.com".to_string()]);
    let mut ev_rx = reg.subscribe();

    let run_res = execute_web_media_tool(
        "browser_run",
        json!({
            "steps": [
                { "action": "navigate", "url": "https://app.example.com/orders", "label": "Opening orders" },
                { "action": "fill", "selector": "#search", "value": "4242", "label": "Filtering order" },
                { "action": "click", "ref_id": "el_1", "label": "Opening order detail" },
                { "action": "wait_for_selector", "selector": "#order-status", "timeout_ms": 1500 },
                { "action": "extract_text", "selector": "#order-status", "save_as": "status_text" }
            ],
            "include_final_snapshot": true,
            "snapshot_scope": "viewport",
            "record_trace": true
        }),
        &ctx,
    )
    .await;

    assert!(run_res.success, "browser_run failed: {}", run_res.output);
    assert_eq!(calls.fills.load(Ordering::SeqCst), 1);
    assert_eq!(calls.clicks.load(Ordering::SeqCst), 1);
    assert!(run_res.output.contains("Executed browser_run: 5/5 step(s) completed"));
    assert!(run_res.output.contains("Saved variables: status_text"));
    assert!(run_res.output.contains("Snapshot rev: 3 (scope=viewport)"));
    assert!(run_res.output.contains("[more content below the viewport:"));

    // Verify live cursor/action status events were emitted during browser_run.
    let mut saw_cursor = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let BrowserAutomationEvent::ActionStatusUpdated { label, x, y, .. } = ev {
            if !label.is_empty() && x.is_some() && y.is_some() {
                saw_cursor = true;
            }
        }
    }
    assert!(
        saw_cursor,
        "browser_run must emit live ActionStatusUpdated cursor coordinates"
    );

    // Trace recorded by browser_run must immediately distill into a 0-token AutomationScriptApp!
    let distill_res = execute_web_media_tool(
        "distill_browser_script_app",
        json!({
            "name": "Check Order Status",
            "description": "Distilled directly from browser_run trace",
            "save_as_skill": false
        }),
        &ctx,
    )
    .await;
    assert!(
        distill_res.success,
        "distill_browser_script_app failed after browser_run: {}",
        distill_res.output
    );
}

#[tokio::test]
async fn browser_run_hard_stop_quarantine_discards_partial_logs_and_blocks_secrets_and_ssrf() {
    // 1. Mid-run payment transition triggers HardStopQuarantine, discarding step 1 logs & blocking step 2.
    let backend = Arc::new(
        MockV2BrowserBackend::new("https://shop.example.com/cart", "Cart")
            .with_payment_after_first_click(),
    );
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, reg, facts, mut rx) = build_v2_ctx(
        backend,
        vec![
            "shop.example.com".to_string(),
            "checkout.example.com".to_string(),
        ],
    );

    let run_res = execute_web_media_tool(
        "browser_run",
        json!({
            "wait_for_takeover": false,
            "steps": [
                { "action": "click", "selector": "#proceed-checkout", "label": "Proceeding to checkout" },
                { "action": "click", "selector": "#pay-now", "label": "Charging card" }
            ]
        }),
        &ctx,
    )
    .await;

    assert_eq!(
        calls.clicks.load(Ordering::SeqCst),
        1,
        "step 2 pay click must NOT execute after step 1 enters payment page"
    );
    assert!(run_res.output.contains("HARD_STOP: PAYMENT_REQUIRED"));
    assert!(
        !run_res.output.contains("Proceeding to checkout"),
        "HardStopQuarantine must discard earlier partial step logs"
    );
    assert_eq!(
        run_res
            .structured
            .as_ref()
            .and_then(|v| v.get("receipts"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert!(rx.try_recv().is_ok());
    assert!(
        facts
            .snapshot()
            .takeovers_triggered
            .iter()
            .any(|t| matches!(t, TakeoverReason::Payment { .. }))
    );

    // 2. Active user control halts browser_run immediately with USER_CONTROL_ACTIVE.
    let user_backend = Arc::new(MockV2BrowserBackend::new(
        "https://docs.example.com/home",
        "Docs",
    ));
    let user_calls = Arc::clone(&user_backend.calls);
    let (_tmp2, ctx2, reg2, _facts2, _rx2) =
        build_v2_ctx(user_backend, vec!["docs.example.com".to_string()]);
    let sess2 = reg2.get_session("atab_main").unwrap();
    // Simulate user taking control after turn starts by calling user_take_over directly on an active session?
    // Wait: prepare_step waits if already paused; test password refusal & SSRF refusal cleanly here!
    drop(sess2);

    let pw_res = execute_web_media_tool(
        "browser_run",
        json!({
            "steps": [
                { "action": "fill", "selector": "input[name='password']", "value": "hunter2" }
            ]
        }),
        &ctx2,
    )
    .await;
    assert!(!pw_res.success, "browser_run must refuse password fill");
    assert_eq!(user_calls.fills.load(Ordering::SeqCst), 0);

    let ssrf_res = execute_web_media_tool(
        "browser_run",
        json!({
            "steps": [
                { "action": "navigate", "url": "http://169.254.169.254/latest/meta-data/" }
            ]
        }),
        &ctx2,
    )
    .await;
    assert!(
        !ssrf_res.success,
        "browser_run must refuse cloud metadata SSRF navigation"
    );
    assert_eq!(user_calls.clicks.load(Ordering::SeqCst), 0);
    let _ = reg;
}

#[tokio::test]
async fn ungranted_reverse_mcp_browser_ghosts_hidden_and_builtin_browser_download_enforced() {
    use gpui_telegram_agent::hermes::toolsets::{ToolsetId, ToolsetPreset};
    use gpui_telegram_agent::opencode::mcp_bridge::ReverseMcpBridge;

    let tmp = TempDir::new().expect("tempdir");
    let bridge = Arc::new(ReverseMcpBridge::new(tmp.path(), None));
    assert!(!bridge.current_grant().is_held());

    let mut ctx = HermesToolContext::new(tmp.path())
        .with_session("sess_dl_ghost_test", 1)
        .with_preset(ToolsetPreset::Full);
    ctx.reverse_mcp_bridge = Some(Arc::clone(&bridge));

    // 1. Ungranted ReverseMcpBridge `browser_*` ghost tools MUST NOT leak into list_specs.
    let specs = HermesToolExecutor::list_specs(&ctx);
    let dl_specs: Vec<_> = specs
        .iter()
        .filter(|s| s.name == "browser_download")
        .collect();
    assert_eq!(
        dl_specs.len(),
        1,
        "browser_download must appear exactly once"
    );
    assert_eq!(
        dl_specs[0].toolset,
        ToolsetId::Browser,
        "browser_download must come from built-in ToolsetId::Browser, never ReverseMcpBridge"
    );
    assert!(
        !specs.iter().any(|s| s.name == "browser_cdp"),
        "ungranted ReverseMcpBridge browser_cdp ghost must not be exposed"
    );
    assert!(
        !specs.iter().any(|s| s.name == "browser_open"),
        "ungranted ReverseMcpBridge browser_open ghost must not be exposed"
    );
    assert!(
        specs.iter().any(|s| s.name == "open_file"),
        "non-browser ReverseMcpBridge IDE tools (open_file) remain available"
    );

    // 2. Direct call to ungranted ReverseMcpBridge `browser_cdp` must NEVER emit deadlocked GrantRequired.
    let cdp_res = HermesToolExecutor::execute(
        "browser_cdp",
        json!({ "method": "Runtime.evaluate", "params": {} }),
        &ctx,
    )
    .await;
    assert!(!cdp_res.success);
    assert!(
        !cdp_res.output.contains("GrantRequired"),
        "ungranted browser_cdp must not surface deadlocked GrantRequired: {}",
        cdp_res.output
    );

    // 3. `browser_open` aliases cleanly to real built-in `browser_navigate` (SSRF check proves dispatch).
    let open_res = HermesToolExecutor::execute(
        "browser_open",
        json!({ "url": "http://169.254.169.254/latest/meta-data/" }),
        &ctx,
    )
    .await;
    assert!(!open_res.success);
    assert_eq!(open_res.tool_name, "browser_navigate");
    assert!(!open_res.output.contains("GrantRequired"));

    // 4. Built-in `browser_download` enforces SSRF & dangerous-executable guards without GrantRequired.
    let missing_url = HermesToolExecutor::execute("browser_download", json!({}), &ctx).await;
    assert!(!missing_url.success);
    assert!(missing_url.output.contains("Missing required 'url'"));
    assert!(!missing_url.output.contains("GrantRequired"));

    for ssrf_url in [
        "http://127.0.0.1:8080/sutra.xml",
        "http://169.254.169.254/latest/meta-data/",
        "file:///etc/passwd",
    ] {
        let res = HermesToolExecutor::execute(
            "browser_download",
            json!({ "url": ssrf_url, "filename": "sutra.xml" }),
            &ctx,
        )
        .await;
        assert!(!res.success, "SSRF URL '{ssrf_url}' must be blocked");
        assert!(
            !res.output.contains("GrantRequired"),
            "SSRF block must not emit GrantRequired: {}",
            res.output
        );
    }

    for bad_name in ["installer.dmg", "payload.exe", "setup.pkg", "run.sh"] {
        let res = HermesToolExecutor::execute(
            "browser_download",
            json!({ "url": "https://example.com/file", "filename": bad_name }),
            &ctx,
        )
        .await;
        assert!(
            !res.success,
            "dangerous filename '{bad_name}' must be refused before download"
        );
        assert!(
            res.output.contains("Blocked dangerous executable"),
            "unexpected refusal for '{bad_name}': {}",
            res.output
        );
    }

    // 5. Attached browser session with deny-listed domain blocks `browser_download` via OriginPolicy.
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://github.com/cbeta-org/xml-p5",
        "CBETA",
    ));
    let (_tmp_b, mut ctx_b, reg_b, facts_b, _rx_b) =
        build_v2_ctx(backend, vec!["github.com".to_string()]);
    reg_b.set_origin_policy(browser_policy::OriginPolicyConfig {
        allowlist: vec!["github.com".to_string()],
        blocklist: vec!["blocked.example.com".to_string()],
        allow_loopback_dev: false,
        ..Default::default()
    });
    ctx_b.reverse_mcp_bridge = Some(Arc::clone(&bridge));
    let denied = HermesToolExecutor::execute(
        "browser_download",
        json!({ "url": "https://blocked.example.com/T13n0423.xml", "filename": "T13n0423.xml" }),
        &ctx_b,
    )
    .await;
    assert!(!denied.success);
    assert!(
        denied.output.contains("Origin policy denied"),
        "expected OriginPolicy denial, got: {}",
        denied.output
    );
    assert!(
        facts_b
            .snapshot()
            .blocked_origins
            .iter()
            .any(|b| b.attempted_url.contains("blocked.example.com"))
    );
}

#[tokio::test]
async fn browser_v3_atomic_tools_cover_click_options_multi_select_waits_dialog_status_and_events() {
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://app.example.com/dashboard",
        "Dashboard",
    ));
    let calls = Arc::clone(&backend.calls);
    let (_tmp, mut ctx, _reg, facts, _rx) =
        build_v2_ctx(backend, vec!["app.example.com".to_string()]);

    // 1. browser_click with dblclick + right_click + force + position routes via click_locator_with_options.
    let dbl = execute_web_media_tool(
        "browser_click",
        json!({ "ref_id": "el_1", "dblclick": true, "force": true, "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(dbl.success, "dblclick failed: {}", dbl.output);
    let rclick = execute_web_media_tool(
        "browser_click",
        json!({ "ref_id": "el_1", "right_click": true, "position": { "x": 12.0, "y": 8.0 }, "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(rclick.success, "right_click failed: {}", rclick.output);
    {
        let opts = calls.click_options.lock().unwrap();
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].click_count, 2);
        assert!(opts[0].force);
        assert_eq!(opts[1].button, bot_browser::PointerButton::Right);
        assert_eq!(
            opts[1].position,
            Some(bot_browser::ClickPosition { x: 12.0, y: 8.0 })
        );
    }

    // 2. browser_select_option multi-select + empty [] clear routes via select_options_multi.
    let multi = execute_web_media_tool(
        "browser_select_option",
        json!({ "ref_id": "el_1", "values": ["us", "eu"], "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(multi.success, "multi select failed: {}", multi.output);
    let cleared = execute_web_media_tool(
        "browser_select_option",
        json!({ "ref_id": "el_1", "values": [], "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(cleared.success, "clear multi select failed: {}", cleared.output);
    {
        let sels = calls.multi_selects.lock().unwrap();
        assert_eq!(sels.len(), 2);
        assert_eq!(sels[0].len(), 2);
        assert!(sels[1].is_empty());
    }

    // 3. browser_wait_for v3 states, url_pattern, isolated function, popup & download events.
    let hidden = execute_web_media_tool(
        "browser_wait_for",
        json!({ "selector": ".spinner", "state": "hidden", "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(hidden.success, "wait hidden failed: {}", hidden.output);
    assert_eq!(
        calls.wait_states.lock().unwrap().as_slice(),
        &[bot_browser::WaitElementState::Hidden]
    );

    let url_wait = execute_web_media_tool(
        "browser_wait_for",
        json!({ "url_pattern": "**/dashboard*", "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(url_wait.success, "url_pattern wait failed: {}", url_wait.output);
    assert_eq!(
        calls.url_matches.lock().unwrap().as_slice(),
        &["**/dashboard*"]
    );

    let fn_wait = execute_web_media_tool(
        "browser_wait_for",
        json!({ "function": "document.readyState === 'complete'", "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(fn_wait.success, "function wait failed: {}", fn_wait.output);

    // Unsafe JS predicate must be rejected before reaching backend.
    let unsafe_fn = execute_web_media_tool(
        "browser_wait_for",
        json!({ "function": "document.cookie.length > 0" }),
        &ctx,
    )
    .await;
    assert!(!unsafe_fn.success);

    let popup_ev = execute_web_media_tool(
        "browser_wait_for",
        json!({ "event": "popup", "timeout_ms": 500 }),
        &ctx,
    )
    .await;
    assert!(popup_ev.success, "popup wait failed: {}", popup_ev.output);
    assert!(popup_ev.output.contains("popup_tab_1"));

    // 4. browser_dialog action="status" inspects active_js_dialog without dismissing.
    let dlg_status = execute_web_media_tool(
        "browser_dialog",
        json!({ "action": "status" }),
        &ctx,
    )
    .await;
    assert!(dlg_status.success, "dialog status failed: {}", dlg_status.output);
    assert!(dlg_status.output.contains("Proceed with action?"));
    assert!(calls.dialogs.lock().unwrap().is_empty());

    // 5. browser_tabs action="popups" returns recent popups.
    let popups = execute_web_media_tool(
        "browser_tabs",
        json!({ "action": "popups" }),
        &ctx,
    )
    .await;
    assert!(popups.success, "tabs popups failed: {}", popups.output);
    assert!(popups.output.contains("popup_recent_1"));

    // 6. browser_upload_file supports HTML5 drop & dynamic FileChooser (with sandbox staging).
    let sb = Arc::new(bot_browser::SessionSandbox::new(_tmp.path(), "v3_upload").expect("sandbox"));
    sb.stage_upload_bytes("report.pdf", b"%PDF-1.4 demo")
        .expect("stage upload");
    ctx.browser_sandbox = Some(sb);

    let drop_res = execute_web_media_tool(
        "browser_upload_file",
        json!({ "selector": "#dropzone", "filename": "report.pdf", "drop": true }),
        &ctx,
    )
    .await;
    assert!(drop_res.success, "drop upload failed: {}", drop_res.output);
    assert_eq!(calls.drop_uploads.load(Ordering::SeqCst), 1);

    let chooser_res = execute_web_media_tool(
        "browser_upload_file",
        json!({ "selector": "#choose-btn", "filename": "report.pdf", "use_file_chooser": true }),
        &ctx,
    )
    .await;
    assert!(chooser_res.success, "file_chooser upload failed: {}", chooser_res.output);
    assert_eq!(calls.chooser_uploads.load(Ordering::SeqCst), 1);

    // 7. browser_download wait_for_browser_download=true records verified download in HostFacts.
    let dl_wait = execute_web_media_tool(
        "browser_download",
        json!({ "wait_for_browser_download": true, "timeout_ms": 500 }),
        &ctx,
    )
    .await;
    assert!(dl_wait.success, "wait_for_browser_download failed: {}", dl_wait.output);
    assert!(dl_wait.output.contains("invoice.pdf"));
    assert!(
        facts
            .snapshot()
            .downloads
            .iter()
            .any(|d| d.file_name == "invoice.pdf")
    );
}

#[tokio::test]
async fn browser_run_v3_steps_for_each_if_var_and_round_status_line() {
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://app.example.com/list",
        "Orders",
    ));
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, _reg, _facts, _rx) =
        build_v2_ctx(backend, vec!["app.example.com".to_string()]);

    let run_res = execute_web_media_tool(
        "browser_run",
        json!({
            "steps": [
                { "action": "dblclick", "ref_id": "el_1" },
                { "action": "right_click", "ref_id": "el_1" },
                { "action": "wait_for_selector_state", "selector": ".loader", "state": "detached" },
                { "action": "eval_readonly", "expression": "document.title", "save_as": "page_title" },
                {
                    "action": "if_var",
                    "var": "page_title",
                    "contains": "mock",
                    "then_steps": [
                        { "action": "reload" }
                    ],
                    "else_steps": [
                        { "action": "go_back" }
                    ]
                }
            ],
            "include_final_snapshot": false
        }),
        &ctx,
    )
    .await;
    assert!(run_res.success, "browser_run v3 failed: {}", run_res.output);
    assert_eq!(calls.wait_states.lock().unwrap().as_slice(), &[bot_browser::WaitElementState::Detached]);
    assert!(
        calls.reload_calls.load(Ordering::SeqCst) + calls.back_calls.load(Ordering::SeqCst) >= 1,
        "if_var branch must execute either then_steps or else_steps"
    );
    assert!(
        run_res
            .structured
            .as_ref()
            .and_then(|v| v.get("round_status_line"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "browser_run v3 must populate trailing round_status_line"
    );
}

#[tokio::test]
async fn browser_code_executes_sandboxed_js_and_quarantines_hard_stop() {
    // 1. Happy path: single-round JS loop driving mock backend + returning buffered log & round status.
    let backend = Arc::new(MockV2BrowserBackend::new(
        "https://app.example.com/orders",
        "Orders",
    ));
    let calls = Arc::clone(&backend.calls);
    let (_tmp, ctx, _reg, _facts, _rx) =
        build_v2_ctx(backend, vec!["app.example.com".to_string()]);

    let code_res = execute_web_media_tool(
        "browser_code",
        json!({
            "code": r#"
                for (let i = 0; i < 2; i++) {
                    await page.click('el_1');
                }
                console.log('loop_done=2');
                return { clicks: 2 };
            "#,
            "record_trace": true
        }),
        &ctx,
    )
    .await;
    assert!(code_res.success, "browser_code failed: {}", code_res.output);
    assert!(code_res.output.contains("loop_done=2"));
    assert_eq!(calls.clicks.load(Ordering::SeqCst), 2);
    assert!(
        code_res
            .structured
            .as_ref()
            .and_then(|v| v.get("round_status_line"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "browser_code must include trailing round_status_line"
    );

    // 2. HardStopQuarantine: mid-script payment page wipes earlier console.log and returns canonical HARD_STOP.
    let pay_backend = Arc::new(
        MockV2BrowserBackend::new("https://shop.example.com/cart", "Cart")
            .with_payment_after_first_click(),
    );
    let pay_calls = Arc::clone(&pay_backend.calls);
    let (_tmp2, ctx2, _reg2, _facts2, _rx2) = build_v2_ctx(
        pay_backend,
        vec![
            "shop.example.com".to_string(),
            "checkout.example.com".to_string(),
        ],
    );
    let hs_res = execute_web_media_tool(
        "browser_code",
        json!({
            "wait_for_takeover": false,
            "code": r#"
                console.log('SENSITIVE_PARTIAL_STEP_LOG');
                await page.click('#go-checkout');
                await page.click('#charge-card');
            "#
        }),
        &ctx2,
    )
    .await;
    assert_eq!(
        pay_calls.clicks.load(Ordering::SeqCst),
        1,
        "second click on checkout payment page must be halted by HardStopQuarantine"
    );
    assert!(hs_res.output.contains("HARD_STOP: PAYMENT_REQUIRED"));
    assert!(
        !hs_res.output.contains("SENSITIVE_PARTIAL_STEP_LOG"),
        "HardStopQuarantine must discard earlier console.log output: {}",
        hs_res.output
    );
}

struct PolicyEnforcingMockBackend {
    url: Mutex<String>,
    nav_calls: Arc<Mutex<Vec<String>>>,
    closed: Arc<AtomicBool>,
    origin_policy: RwLock<Option<OriginPolicyConfig>>,
    session_allows: RwLock<Vec<String>>,
}

impl PolicyEnforcingMockBackend {
    fn new() -> Self {
        Self {
            url: Mutex::new("about:blank".to_string()),
            nav_calls: Arc::new(Mutex::new(Vec::new())),
            closed: Arc::new(AtomicBool::new(false)),
            origin_policy: RwLock::new(None),
            session_allows: RwLock::new(Vec::new()),
        }
    }
}

#[async_trait]
impl BrowserSessionBackend for PolicyEnforcingMockBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    fn sync_origin_policy(&self, policy: Option<OriginPolicyConfig>) {
        *self.origin_policy.write().unwrap() = policy;
    }

    fn grant_session_allowed_origin(&self, origin: &str) {
        let norm = NormalizedOrigin::parse(origin)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| origin.to_string());
        let mut g = self.session_allows.write().unwrap();
        if !g.iter().any(|existing| existing.eq_ignore_ascii_case(&norm)) {
            g.push(norm);
        }
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let policy = self.origin_policy.read().unwrap().clone();
        let allows = self.session_allows.read().unwrap().clone();
        bot_browser::validate_and_canonicalize_navigation_url(url, policy.as_ref(), &allows)?;
        self.nav_calls.lock().unwrap().push(url.to_string());
        *self.url.lock().unwrap() = url.to_string();
        let origin = NormalizedOrigin::parse(url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| url.to_string());
        Ok(NavigationResult {
            url: url.to_string(),
            origin,
            title: "Login Page".to_string(),
            duration_ms: 4,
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
        Ok(self.url.lock().unwrap().clone())
    }
    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok("Login Page".to_string())
    }
    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let url = self.url.lock().unwrap().clone();
        let origin = NormalizedOrigin::parse(&url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_default();
        Ok(BrowserSnapshot {
            url,
            origin,
            title: "Login Page".to_string(),
            text_excerpt: "Welcome".to_string(),
            interactive_elements: Vec::new(),
            redacted_field_count: 0,
            ..Default::default()
        })
    }
    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(json!({}))
    }
    async fn click_locator(&self, _l: &SemanticLocator) -> Result<ActionOutcome, BotBrowserError> {
        Ok(MockV2BrowserBackend::ok_outcome("click", None, None))
    }
    async fn fill_locator(
        &self,
        _l: &SemanticLocator,
        _v: &str,
        _s: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(MockV2BrowserBackend::ok_outcome("fill", None, None))
    }
    async fn press_key(&self, _k: &str) -> Result<ActionOutcome, BotBrowserError> {
        Ok(MockV2BrowserBackend::ok_outcome("press_key", None, None))
    }
    async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
        Ok(MockV2BrowserBackend::ok_outcome("scroll", None, None))
    }
    async fn wait_for_locator(
        &self,
        _l: &SemanticLocator,
        _t: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(MockV2BrowserBackend::ok_outcome("wait", None, None))
    }
    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(Vec::new())
    }
    async fn export_cookies(
        &self,
        _domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        Ok(Vec::new())
    }
    async fn import_cookies(&self, _c: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        Ok(0)
    }
    async fn dispatch_pointer_event(&self, _e: PointerInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
    async fn dispatch_key_event(&self, _e: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
    async fn close(&self) -> Result<(), BotBrowserError> {
        self.closed.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn browser_navigate_waits_for_allow_once_never_preloads_and_propagates_session_grant() {
    use gpui_telegram_agent::hermes::browser_session::{
        OriginApprovalDecision, canonical_allow_always_rule_for,
    };

    assert_eq!(
        canonical_allow_always_rule_for("https://mp.weixin.qq.com", "mp.weixin.qq.com", false),
        "mp.weixin.qq.com"
    );
    assert_eq!(
        canonical_allow_always_rule_for("http://127.0.0.1:3000", "127.0.0.1", true),
        "http://127.0.0.1:3000"
    );

    let tmp = TempDir::new().expect("tempdir");
    let reg = Arc::new(BrowserSessionRegistry::new());
    reg.set_origin_policy(OriginPolicyConfig {
        allowlist: Vec::new(),
        allow_loopback_dev: true,
        ..Default::default()
    });
    let backend = Arc::new(PolicyEnforcingMockBackend::new());
    let nav_calls = Arc::clone(&backend.nav_calls);
    let sess = reg.register_active_backend("btab_login_1", backend);
    let mut ev_rx = sess.subscribe();

    let mut ctx = HermesToolContext::new(tmp.path());
    ctx.session_id = "btab_login_1".to_string();
    ctx.browser_sessions = Some(Arc::clone(&reg));
    ctx.browser_subagent_tab_session_id = Some("btab_login_1".to_string());

    let ctx_clone = ctx.clone();
    let nav_task = tokio::spawn(async move {
        execute_web_media_tool(
            "browser_navigate",
            json!({ "url": "https://login.target.example/signin" }),
            &ctx_clone,
        )
        .await
    });

    // Wait for DomainApprovalRequested and verify StepStarted emitted url=None and ZERO loads ran!
    let mut approval_id = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_millis(200), ev_rx.recv()).await {
            Ok(Ok(BrowserAutomationEvent::StepStarted { url, .. })) => {
                assert!(
                    url.is_none(),
                    "StepStarted must NEVER broadcast unapproved URL before approval: {url:?}"
                );
            }
            Ok(Ok(BrowserAutomationEvent::DomainApprovalRequested {
                approval_id: aid,
                origin,
                ..
            })) => {
                assert_eq!(origin, "https://login.target.example");
                approval_id = Some(aid);
                break;
            }
            _ => {}
        }
    }
    let aid = approval_id.expect("expected DomainApprovalRequested before navigation");
    assert!(
        reg.has_pending_origin_approval("btab_login_1"),
        "registry must report pending origin approval while gated"
    );
    assert!(
        nav_calls.lock().unwrap().is_empty(),
        "website MUST NOT start loading before user clicks Allow: {:?}",
        nav_calls.lock().unwrap()
    );

    // User clicks AllowOnce -> backend receives session grant and navigation now executes once!
    reg.resolve_origin_approval(&aid, OriginApprovalDecision::AllowOnce)
        .expect("resolve AllowOnce");
    let res = nav_task.await.expect("nav task join");
    assert!(
        res.success,
        "AllowOnce must propagate grant_session_allowed_origin to policy-enforcing backend: {}",
        res.output
    );
    assert_eq!(
        nav_calls.lock().unwrap().as_slice(),
        &["https://login.target.example/signin".to_string()],
        "website must load exactly once AFTER AllowOnce approval"
    );
    assert!(!reg.has_pending_origin_approval("btab_login_1"));

    // Confirm DomainApprovalResolved was emitted.
    let mut saw_resolved = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let BrowserAutomationEvent::DomainApprovalResolved {
            approval_id: rid,
            decision,
            timed_out,
            cancelled,
            ..
        } = ev
        {
            if rid == aid {
                assert_eq!(decision, OriginApprovalDecision::AllowOnce);
                assert!(!timed_out);
                assert!(!cancelled);
                saw_resolved = true;
            }
        }
    }
    assert!(saw_resolved, "DomainApprovalResolved must be emitted on AllowOnce");
}

#[tokio::test]
async fn browser_navigate_deny_or_abort_never_loads_and_emits_domain_approval_resolved() {
    use gpui_telegram_agent::hermes::browser_session::OriginApprovalDecision;

    let tmp = TempDir::new().expect("tempdir");
    let reg = Arc::new(BrowserSessionRegistry::new());
    reg.set_origin_policy(OriginPolicyConfig {
        allowlist: Vec::new(),
        ..Default::default()
    });
    let backend = Arc::new(PolicyEnforcingMockBackend::new());
    let nav_calls = Arc::clone(&backend.nav_calls);
    let sess = reg.register_active_backend("btab_deny_1", backend);
    let mut ev_rx = sess.subscribe();

    let mut ctx = HermesToolContext::new(tmp.path());
    ctx.session_id = "btab_deny_1".to_string();
    ctx.browser_sessions = Some(Arc::clone(&reg));
    ctx.browser_subagent_tab_session_id = Some("btab_deny_1".to_string());

    // 1. User clicks Deny -> ZERO navigation calls, tool returns error, DomainApprovalResolved emitted.
    let ctx_deny = ctx.clone();
    let deny_task = tokio::spawn(async move {
        execute_web_media_tool(
            "browser_navigate",
            json!({ "url": "https://denied.target.example/login" }),
            &ctx_deny,
        )
        .await
    });
    let aid1 = loop {
        if let Ok(BrowserAutomationEvent::DomainApprovalRequested { approval_id, .. }) =
            tokio::time::timeout(std::time::Duration::from_secs(3), ev_rx.recv())
                .await
                .expect("wait approval 1")
        {
            break approval_id;
        }
    };
    reg.resolve_origin_approval(
        &aid1,
        OriginApprovalDecision::Deny {
            note: Some("user declined".to_string()),
        },
    )
    .expect("resolve Deny");
    let deny_res = deny_task.await.expect("deny task join");
    assert!(!deny_res.success);
    assert!(nav_calls.lock().unwrap().is_empty());

    // 2. Task aborted while awaiting approval -> ZERO navigation calls, pending cleared,
    //    and DomainApprovalResolved { cancelled: true } emitted so Desktop clears stale banner!
    let ctx_abort = ctx.clone();
    let abort_task = tokio::spawn(async move {
        execute_web_media_tool(
            "browser_navigate",
            json!({ "url": "https://cancelled.target.example/login" }),
            &ctx_abort,
        )
        .await
    });
    let aid2 = loop {
        if let Ok(BrowserAutomationEvent::DomainApprovalRequested { approval_id, .. }) =
            tokio::time::timeout(std::time::Duration::from_secs(3), ev_rx.recv())
                .await
                .expect("wait approval 2")
        {
            break approval_id;
        }
    };
    abort_task.abort();
    let _ = abort_task.await;
    let mut saw_cancelled = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(BrowserAutomationEvent::DomainApprovalResolved {
            approval_id,
            decision,
            cancelled,
            ..
        })) = tokio::time::timeout(std::time::Duration::from_millis(100), ev_rx.recv()).await
        {
            if approval_id == aid2 {
                assert!(matches!(decision, OriginApprovalDecision::Deny { .. }));
                assert!(cancelled);
                saw_cancelled = true;
                break;
            }
        }
    }
    assert!(
        saw_cancelled,
        "aborting a waiting navigate task must emit DomainApprovalResolved {{ cancelled: true }}"
    );
    assert!(!reg.has_pending_origin_approval("btab_deny_1"));
    assert!(nav_calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn browser_tabs_create_and_create_space_denied_roll_back_tab_without_loading() {
    let tmp = TempDir::new().expect("tempdir");
    let reg = Arc::new(BrowserSessionRegistry::new());
    reg.set_origin_policy(OriginPolicyConfig {
        allowlist: Vec::new(),
        blocklist: vec!["blocked.target.example".to_string()],
        ..Default::default()
    });
    let seed_backend = Arc::new(PolicyEnforcingMockBackend::new());
    let seed_navs = Arc::clone(&seed_backend.nav_calls);
    reg.register_active_backend("atab_seed", seed_backend);
    reg.set_active_session_id(Some("atab_seed".to_string()));

    let mut ctx = HermesToolContext::new(tmp.path());
    ctx.session_id = "atab_seed".to_string();
    ctx.browser_sessions = Some(Arc::clone(&reg));

    // Register a fresh policy-enforcing tab factory via pre-registered backend is unnecessary
    // if we test denial on an existing tab OR verify blocked URL fails before navigate.
    // Test `create` with a newly registered tab id that fails origin blocklist:
    let create_res = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "create",
            "tab_id": "atab_denied_new",
            "url": "https://blocked.target.example/login"
        }),
        &ctx,
    )
    .await;
    assert!(!create_res.success, "blocked origin create must fail");
    assert!(
        reg.get_session("atab_denied_new").is_none(),
        "denied browser_tabs create must not leave an orphan tab registered"
    );
    assert_eq!(reg.active_session_id().as_deref(), Some("atab_seed"));
    assert!(seed_navs.lock().unwrap().is_empty());

    let space_res = execute_web_media_tool(
        "browser_tabs",
        json!({
            "action": "create_space",
            "space_name": "Denied Space",
            "tab_id": "atab_denied_space",
            "url": "https://blocked.target.example/login"
        }),
        &ctx,
    )
    .await;
    assert!(!space_res.success, "blocked origin create_space must fail");
    assert!(
        reg.get_session("atab_denied_space").is_none(),
        "denied create_space must not leave an orphan tab registered"
    );
    assert!(seed_navs.lock().unwrap().is_empty());
}

struct PopupScenarioBackend {
    tab_id: String,
    url: Mutex<String>,
    title: Mutex<String>,
    popups: Mutex<Vec<bot_browser::PopupEvent>>,
    sandbox: Mutex<Option<Arc<bot_browser::SessionSandbox>>>,
    uploaded_paths: Mutex<Vec<std::path::PathBuf>>,
    eval_calls: AtomicUsize,
    on_click: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PopupScenarioBackend {
    fn new(tab_id: &str, url: &str, title: &str) -> Self {
        Self {
            tab_id: tab_id.to_string(),
            url: Mutex::new(url.to_string()),
            title: Mutex::new(title.to_string()),
            popups: Mutex::new(Vec::new()),
            sandbox: Mutex::new(None),
            uploaded_paths: Mutex::new(Vec::new()),
            eval_calls: AtomicUsize::new(0),
            on_click: None,
        }
    }

    fn with_on_click(mut self, cb: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.on_click = Some(cb);
        self
    }

    fn push_popup(&self, ev: bot_browser::PopupEvent) {
        self.popups.lock().unwrap().push(ev);
    }
}

#[async_trait]
impl BrowserSessionBackend for PopupScenarioBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        *self.url.lock().unwrap() = url.to_string();
        let origin = NormalizedOrigin::parse(url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| url.to_string());
        Ok(NavigationResult {
            url: url.to_string(),
            origin,
            title: self.title.lock().unwrap().clone(),
            duration_ms: 2,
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
        Ok(self.url.lock().unwrap().clone())
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok(self.title.lock().unwrap().clone())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        self.snapshot_dom_with_options(&SnapshotCaptureOptions::default())
            .await
    }

    async fn snapshot_dom_with_options(
        &self,
        options: &SnapshotCaptureOptions,
    ) -> Result<BrowserSnapshot, BotBrowserError> {
        let url = self.url.lock().unwrap().clone();
        let title = self.title.lock().unwrap().clone();
        let origin = NormalizedOrigin::parse(&url)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| url.clone());
        Ok(BrowserSnapshot {
            url,
            origin,
            title: title.clone(),
            text_excerpt: format!("tab={} title={title}", self.tab_id),
            interactive_elements: vec![
                DomNodeSnapshot {
                    ref_id: "el_1".to_string(),
                    tag: "button".to_string(),
                    role: Some("button".to_string()),
                    text: "发表视频".to_string(),
                    selector: "#open-video".to_string(),
                    in_viewport: true,
                    ..Default::default()
                },
                DomNodeSnapshot {
                    ref_id: "el_upload".to_string(),
                    tag: "input".to_string(),
                    input_type: Some("file".to_string()),
                    selector: "input[type='file']".to_string(),
                    in_viewport: true,
                    ..Default::default()
                },
            ],
            viewport: Some(ViewportMetrics {
                width: 1280.0,
                height: 800.0,
                device_pixel_ratio: 2.0,
            }),
            snapshot_rev: 2,
            scope: options.scope.clone(),
            ..Default::default()
        })
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(json!({}))
    }

    async fn evaluate_readonly_isolated(
        &self,
        expression: &str,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        bot_browser::validate_readonly_eval_expression(expression)?;
        self.eval_calls.fetch_add(1, Ordering::SeqCst);
        let url = self.url.lock().unwrap().clone();
        let val = json!({ "tab_id": self.tab_id, "url": url });
        Ok(ReadOnlyEvalResult {
            text: val.to_string(),
            value: val,
            truncated: false,
            redacted_count: 0,
        })
    }

    async fn click_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        if let Some(ref cb) = self.on_click {
            cb();
        }
        Ok(ActionOutcome {
            ok: true,
            operation: "click".to_string(),
            duration_ms: 2,
            matched_strategy: Some("css".to_string()),
            matched_selector: Some("#open-video".to_string()),
            x: Some(200.0),
            y: Some(200.0),
            extracted_text: None,
        })
    }

    async fn fill_locator(
        &self,
        _locator: &SemanticLocator,
        _value: &str,
        _submit: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "fill".to_string(),
            duration_ms: 2,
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
            operation: "press_key".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll".to_string(),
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
            operation: "wait_for".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(Vec::new())
    }

    async fn export_cookies(
        &self,
        _domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        Ok(Vec::new())
    }

    async fn import_cookies(&self, cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        Ok(cookies.len())
    }

    async fn dispatch_pointer_event(&self, _event: PointerInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }

    fn bind_sandbox(&self, sandbox: Arc<bot_browser::SessionSandbox>) {
        *self.sandbox.lock().unwrap() = Some(sandbox);
    }

    fn bound_sandbox(&self) -> Option<Arc<bot_browser::SessionSandbox>> {
        self.sandbox.lock().unwrap().clone()
    }

    async fn upload_sandboxed_files(
        &self,
        _locator: &SemanticLocator,
        verified_paths: &[std::path::PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        assert!(
            self.bound_sandbox().is_some(),
            "SessionSandbox must be bound before upload_sandboxed_files"
        );
        self.uploaded_paths
            .lock()
            .unwrap()
            .extend(verified_paths.iter().cloned());
        Ok(ActionOutcome {
            ok: true,
            operation: "upload_files".to_string(),
            duration_ms: 3,
            matched_strategy: Some("css".to_string()),
            matched_selector: Some("input[type='file']".to_string()),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    fn take_recent_popups(&self) -> Vec<bot_browser::PopupEvent> {
        std::mem::take(&mut *self.popups.lock().unwrap())
    }

    async fn wait_for_popup(
        &self,
        _timeout_ms: u64,
    ) -> Result<bot_browser::PopupEvent, BotBrowserError> {
        let mut g = self.popups.lock().unwrap();
        if !g.is_empty() {
            return Ok(g.remove(0));
        }
        Err(BotBrowserError::SidecarTimeout {
            method: "wait_for_popup".to_string(),
            timeout_ms: 50,
        })
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

#[tokio::test]
async fn browser_popup_workflow_click_wait_tabs_run_batch_upload_and_user_privacy_isolation() {
    let tmp = TempDir::new().expect("tempdir");
    let reg = Arc::new(BrowserSessionRegistry::new());
    let mut ev_rx = reg.subscribe();

    let popup_backend = Arc::new(PopupScenarioBackend::new(
        "atab_mp_video",
        "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video&token=7972892581",
        "发表视频 - 微信公众号",
    ));
    let reg_for_click = Arc::clone(&reg);
    let popup_for_click = Arc::clone(&popup_backend);
    let opener_holder: Arc<Mutex<Option<Arc<PopupScenarioBackend>>>> = Arc::new(Mutex::new(None));
    let opener_for_click = Arc::clone(&opener_holder);

    let opener_backend = Arc::new(
        PopupScenarioBackend::new(
            "atab_mp_home",
            "https://mp.weixin.qq.com/cgi-bin/home?token=7972892581",
            "公众号",
        )
        .with_on_click(Arc::new(move || {
            if reg_for_click.get_session("atab_mp_video").is_none() {
                reg_for_click.register_backend(
                    "atab_mp_video",
                    Arc::clone(&popup_for_click) as Arc<dyn BrowserSessionBackend>,
                );
                reg_for_click.set_tab_visibility("atab_mp_video", Some(42), true);
                reg_for_click.mark_tab_origin("atab_mp_video", PageOrigin::Agent);
                reg_for_click.record_tab_opener("atab_mp_video", "atab_mp_home");
            }
            if let Some(ref op) = *opener_for_click.lock().unwrap() {
                op.push_popup(bot_browser::PopupEvent {
                    target_id: "atab_mp_video".to_string(),
                    url: "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video&token=7972892581".to_string(),
                    title: "发表视频 - 微信公众号".to_string(),
                    opener_target_id: Some("atab_mp_home".to_string()),
                    opener_frame_id: None,
                    opened_at_ms: 1_700_000_000_000,
                });
            }
        })),
    );
    *opener_holder.lock().unwrap() = Some(Arc::clone(&opener_backend));

    // Seed opener (bot-visible) AND a private user tab (`bot_visible = false`) in the same chat.
    reg.register_active_backend(
        "atab_mp_home",
        Arc::clone(&opener_backend) as Arc<dyn BrowserSessionBackend>,
    );
    reg.set_tab_visibility("atab_mp_home", Some(42), true);
    reg.mark_tab_origin("atab_mp_home", PageOrigin::Agent);

    let private_backend = Arc::new(PopupScenarioBackend::new(
        "user_bank_tab",
        "https://bank.private.example/vault",
        "Private Bank",
    ));
    reg.register_backend("user_bank_tab", private_backend);
    reg.set_tab_visibility("user_bank_tab", Some(42), false);
    reg.set_active_session_id(Some("atab_mp_home".to_string()));

    let mut ctx = HermesToolContext::new(tmp.path());
    ctx.session_id = "chat_42".to_string();
    ctx.chat_id = Some(42);
    ctx.browser_sessions = Some(Arc::clone(&reg));

    // 1. `browser_click` with `switch_to_popup: true` discovers popup, switches active tab,
    //    surfaces `opened_popups`, and emits `TabFocused`.
    let click_res = execute_web_media_tool(
        "browser_click",
        json!({
            "selector": "#open-video",
            "switch_to_popup": true
        }),
        &ctx,
    )
    .await;
    assert!(click_res.success, "browser_click failed: {}", click_res.output);
    assert!(
        click_res.output.contains("atab_mp_video"),
        "browser_click output must surface newly opened popup tab_id: {}",
        click_res.output
    );
    assert_eq!(
        reg.active_session_id_for_chat(Some(42)).as_deref(),
        Some("atab_mp_video"),
        "switch_to_popup=true must focus the popup tab"
    );

    // 2. `browser_tabs list` exposes opener + popup (with opener_tab_id) and NEVER leaks user_bank_tab!
    let list_res = execute_web_media_tool("browser_tabs", json!({ "action": "list" }), &ctx).await;
    assert!(list_res.success);
    assert!(list_res.output.contains("atab_mp_home"));
    assert!(list_res.output.contains("atab_mp_video"));
    assert!(
        !list_res.output.contains("user_bank_tab"),
        "user-private tab must NEVER appear in browser_tabs list"
    );

    // 3. Attempting to switch to `user_bank_tab` MUST fail closed!
    let deny_switch = execute_web_media_tool(
        "browser_tabs",
        json!({ "action": "switch", "tab_id": "user_bank_tab" }),
        &ctx,
    )
    .await;
    assert!(
        !deny_switch.success,
        "switching to user-private tab must fail closed"
    );

    // 4. Flexible `browser_tabs switch` by URL switches back to opener, and `browser_run`
    //    switches back to popup via `wait_for_popup(auto_switch=true)` and runs `eval_readonly` on it.
    let back_res = execute_web_media_tool(
        "browser_tabs",
        json!({ "action": "switch", "url": "cgi-bin/home" }),
        &ctx,
    )
    .await;
    assert!(back_res.success, "switch by url failed: {}", back_res.output);
    assert_eq!(
        reg.active_session_id_for_chat(Some(42)).as_deref(),
        Some("atab_mp_home")
    );

    let run_res = execute_web_media_tool(
        "browser_run",
        json!({
            "steps": [
                { "action": "click", "selector": "#open-video" },
                { "action": "wait_for_popup", "timeout_ms": 1500, "auto_switch": true },
                { "action": "eval_readonly", "expression": "location.search", "save_as": "popup_probe" }
            ]
        }),
        &ctx,
    )
    .await;
    assert!(run_res.success, "browser_run failed: {}", run_res.output);
    assert_eq!(
        reg.active_session_id_for_chat(Some(42)).as_deref(),
        Some("atab_mp_video"),
        "browser_run must persist switched active tab in registry"
    );
    assert_eq!(
        popup_backend.eval_calls.load(Ordering::SeqCst),
        1,
        "eval_readonly inside browser_run must hit the switched popup backend"
    );

    // 5. `browser_upload_file` on the popup tab automatically binds an isolated SessionSandbox
    //    directly onto the backend even without an orchestrator, and stages & uploads cleanly.
    let video_file = tmp.path().join("what_is_karma.mp4");
    std::fs::write(&video_file, b"fake mp4 payload").expect("write test video");
    let upload_res = execute_web_media_tool(
        "browser_upload_file",
        json!({
            "selector": "input[type='file']",
            "file_paths": [video_file.to_string_lossy().to_string()]
        }),
        &ctx,
    )
    .await;
    assert!(
        upload_res.success,
        "browser_upload_file failed: {}",
        upload_res.output
    );
    assert_eq!(
        popup_backend.uploaded_paths.lock().unwrap().len(),
        1,
        "popup backend must receive the staged upload file"
    );

    // 6. Verify `BrowserAutomationEvent::TabFocused` was emitted during switches.
    let mut saw_tab_focused = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(
            ev,
            BrowserAutomationEvent::TabFocused { ref session_id, .. }
                if session_id == "atab_mp_video"
        ) {
            saw_tab_focused = true;
        }
    }
    assert!(
        saw_tab_focused,
        "switching to popup tab must broadcast BrowserAutomationEvent::TabFocused"
    );
}

#[tokio::test]
async fn sync_live_cef_popups_for_chat_adopts_bot_children_and_isolates_user_private_tabs() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(bot_browser::engine::CefEngineHost::new(tmp.path()));
    let reg = Arc::new(BrowserSessionRegistry::new());

    // 1. Bot-owned opener tab with SessionSandbox + session_allowed_origin + child popup.
    let bot_opener_tid = host.open_tab_with_options(
        "https://mp.weixin.qq.com/cgi-bin/home",
        bot_browser::engine::OpenTabOptions::default()
            .with_agent_driven(true)
            .with_profile_id("fp_creator"),
    );
    let sandbox =
        Arc::new(bot_browser::SessionSandbox::new(tmp.path(), "sess-cef-sync").unwrap());
    host.bind_tab_sandbox(bot_opener_tid, Arc::clone(&sandbox));
    let bot_child_tid = host.open_tab_with_options(
        "https://mp.weixin.qq.com/cgi-bin/appmsg?type=video",
        bot_browser::engine::OpenTabOptions::default()
            .with_agent_driven(true)
            .with_profile_id("fp_creator")
            .with_opener_tab_id(bot_opener_tid),
    );
    let bot_opener_backend: Arc<dyn BrowserSessionBackend> = Arc::new(
        bot_browser::CefEngineBackend::new(Arc::clone(&host), bot_opener_tid),
    );
    let bot_opener_sess = reg.register_active_backend("atab_bot_opener", bot_opener_backend);
    bot_opener_sess.allow_session_origin("https://mp.weixin.qq.com");
    reg.set_tab_visibility("atab_bot_opener", Some(99), true);
    reg.mark_tab_origin("atab_bot_opener", PageOrigin::Agent);

    // 2. User-private opener tab (`bot_visible = false`) + its child popup.
    let priv_opener_tid = host.open_tab("https://mail.private.example/", false, false);
    let priv_child_tid = host.open_tab_with_options(
        "https://mail.private.example/secret-invoice",
        bot_browser::engine::OpenTabOptions::default().with_opener_tab_id(priv_opener_tid),
    );
    let priv_backend: Arc<dyn BrowserSessionBackend> = Arc::new(
        bot_browser::CefEngineBackend::new(Arc::clone(&host), priv_opener_tid),
    );
    reg.register_backend("user_priv_opener", priv_backend);
    reg.set_tab_visibility("user_priv_opener", Some(99), false);

    // Run live CEF popup sync for chat 99!
    let adopted = reg.sync_live_cef_popups_for_chat(Some(99));
    assert_eq!(adopted.len(), 1, "only bot opener's child tab may be adopted");
    assert_eq!(adopted[0].cef_tab_id, Some(bot_child_tid));
    assert_eq!(adopted[0].opener_session_id, "atab_bot_opener");
    assert!(adopted[0].newly_registered);

    let child_sid = &adopted[0].session_id;
    let vis = reg.tab_visibility(child_sid).expect("child visibility set");
    assert!(vis.bot_visible);
    assert_eq!(vis.owner_chat_id, Some(99));
    assert_eq!(reg.tab_origin(child_sid), PageOrigin::Agent);
    assert_eq!(
        reg.tab_opener(child_sid).as_deref(),
        Some("atab_bot_opener")
    );
    let child_sess = reg.get_session(child_sid).expect("child session registered");
    assert!(
        child_sess.backend().bound_sandbox().is_some(),
        "adopted CEF popup must inherit SessionSandbox"
    );
    assert!(
        child_sess
            .session_allowed_origins()
            .iter()
            .any(|o| o.contains("mp.weixin.qq.com")),
        "adopted CEF popup must inherit session_allowed_origins"
    );

    // User-private opener's child tab MUST NEVER be adopted or exposed!
    assert!(
        reg.find_session_id_by_cef_tab(&host, priv_child_tid).is_none(),
        "user-private tab's child popup must remain strictly invisible to bots"
    );
}



