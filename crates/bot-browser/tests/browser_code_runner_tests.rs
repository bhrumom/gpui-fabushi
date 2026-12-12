use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;

use bot_browser::backend::{ActionOutcome, BrowserSessionBackend, KeyInputEvent, NavigationResult, PointerInputEvent};
use bot_browser::browser_run::{
    BrowserRunEngine, BrowserRunGuard, BrowserRunRequest, BrowserRunStep, BrowserRunStepAction,
    BrowserRunStepErrorPolicy, GuardDecision, HardStopKind, HardStopReceipt,
    MAX_FOR_EACH_ITERATIONS, NoopBrowserRunGuard,
};
use bot_browser::code_runner::{
    BrowserCodeRequest, BrowserCodeRunner, CodeRunnerProcessTracker, SingleBackendCodeHost,
};
use bot_browser::host_facts::HostFactsCollector;
use bot_browser::readonly_eval::ReadOnlyEvalResult;
use bot_browser::sandbox::SessionSandbox;
use bot_browser::types::{
    BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserSnapshot, ClickOptions,
    FillOptions, JsDialogState, PageFetchResponse, PopupEvent, SelectChoice, SemanticLocator,
    TakeoverReason, WaitElementState,
};

struct CodeRunnerMockBackend {
    url: Mutex<String>,
    title: Mutex<String>,
    ops: Mutex<Vec<String>>,
    texts: Mutex<BTreeMap<String, String>>,
    popups: Mutex<Vec<PopupEvent>>,
    active_dialog: Mutex<Option<JsDialogState>>,
    uploaded_paths: Mutex<Vec<PathBuf>>,
    concurrent_inflight: AtomicUsize,
    max_concurrent_inflight: AtomicUsize,
    slow_goto_ms: u64,
}

impl CodeRunnerMockBackend {
    fn new(url: &str, title: &str) -> Self {
        Self {
            url: Mutex::new(url.to_string()),
            title: Mutex::new(title.to_string()),
            ops: Mutex::new(Vec::new()),
            texts: Mutex::new(BTreeMap::new()),
            popups: Mutex::new(Vec::new()),
            active_dialog: Mutex::new(None),
            uploaded_paths: Mutex::new(Vec::new()),
            concurrent_inflight: AtomicUsize::new(0),
            max_concurrent_inflight: AtomicUsize::new(0),
            slow_goto_ms: 0,
        }
    }

    fn with_slow_goto_ms(mut self, ms: u64) -> Self {
        self.slow_goto_ms = ms;
        self
    }

    fn set_text(&self, key: &str, val: &str) {
        self.texts.lock().insert(key.to_string(), val.to_string());
    }

    fn queue_popup(&self, pop: PopupEvent) {
        self.popups.lock().push(pop);
    }

    fn set_dialog(&self, dlg: Option<JsDialogState>) {
        *self.active_dialog.lock() = dlg;
    }

    fn ops(&self) -> Vec<String> {
        self.ops.lock().clone()
    }
}

#[async_trait]
impl BrowserSessionBackend for CodeRunnerMockBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        let cur = self.concurrent_inflight.fetch_add(1, Ordering::AcqRel) + 1;
        self.max_concurrent_inflight
            .fetch_max(cur, Ordering::AcqRel);
        if self.slow_goto_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.slow_goto_ms)).await;
        }
        self.concurrent_inflight.fetch_sub(1, Ordering::AcqRel);

        self.ops.lock().push(format!("navigate:{url}"));
        *self.url.lock() = url.to_string();
        let title = if url.contains("checkout") {
            "Checkout".to_string()
        } else if url.contains("items") {
            "Items".to_string()
        } else {
            self.title.lock().clone()
        };
        *self.title.lock() = title.clone();
        Ok(NavigationResult {
            url: url.to_string(),
            origin: url.to_string(),
            title,
            duration_ms: 2,
            backend: BrowserBackendKind::MockCdp,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        self.ops.lock().push("go_back".to_string());
        Ok(())
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        self.ops.lock().push("go_forward".to_string());
        Ok(())
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        self.ops.lock().push("reload".to_string());
        Ok(())
    }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        Ok(self.url.lock().clone())
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok(self.title.lock().clone())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        Ok(BrowserSnapshot {
            url: self.url.lock().clone(),
            origin: "https://shop.example.com".to_string(),
            title: self.title.lock().clone(),
            text_excerpt: "Order portal".to_string(),
            snapshot_rev: 2,
            ..Default::default()
        })
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(json!(true))
    }

    async fn evaluate_readonly_isolated(
        &self,
        expression: &str,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        self.ops.lock().push(format!("eval_readonly:{expression}"));
        let value = if expression.contains("items") {
            json!(["sku-1", "sku-2", "sku-3"])
        } else if expression.contains("count") {
            json!(3)
        } else {
            json!({ "expr": expression, "url": self.url.lock().clone() })
        };
        let text = value.to_string();
        Ok(ReadOnlyEvalResult {
            value,
            text,
            redacted_count: 0,
            truncated: false,
        })
    }

    async fn page_fetch(
        &self,
        url: &str,
        method: &str,
        _headers: &HashMap<String, String>,
        _body: Option<&str>,
    ) -> Result<PageFetchResponse, BotBrowserError> {
        self.ops.lock().push(format!("page_fetch:{method}:{url}"));
        Ok(PageFetchResponse {
            url: url.to_string(),
            status: 200,
            ok: true,
            content_type: Some("application/json".to_string()),
            headers: HashMap::new(),
            body: r#"{"ok":true,"total":99}"#.to_string(),
            truncated: false,
        })
    }

    async fn click_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops
            .lock()
            .push(format!("click:{}", locator.display_label()));
        Ok(ActionOutcome {
            ok: true,
            operation: "click".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: Some(42.0),
            y: Some(84.0),
            extracted_text: None,
        })
    }

    async fn click_locator_with_options(
        &self,
        locator: &SemanticLocator,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops.lock().push(format!(
            "click_opts:{}:btn={:?}:count={}:force={}",
            locator.display_label(),
            options.button,
            options.click_count,
            options.force
        ));
        Ok(ActionOutcome {
            ok: true,
            operation: "click_locator_with_options".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: Some(50.0),
            y: Some(60.0),
            extracted_text: None,
        })
    }

    async fn click_coords_with_options(
        &self,
        x: f64,
        y: f64,
        options: &ClickOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops.lock().push(format!(
            "click_coords:{x},{y}:{:?}:{}",
            options.button, options.click_count
        ));
        Ok(ActionOutcome {
            ok: true,
            operation: "click_coords".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: Some(x),
            y: Some(y),
            extracted_text: None,
        })
    }

    async fn fill_locator(
        &self,
        locator: &SemanticLocator,
        value: &str,
        _is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops
            .lock()
            .push(format!("fill:{}:{value}", locator.display_label()));
        Ok(ActionOutcome {
            ok: true,
            operation: "fill".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: Some(15.0),
            y: Some(25.0),
            extracted_text: None,
        })
    }

    async fn fill_locator_with_options(
        &self,
        locator: &SemanticLocator,
        value: &str,
        options: &FillOptions,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops.lock().push(format!(
            "fill_opts:{}:{value}:clear={}",
            locator.display_label(),
            options.clear_first
        ));
        Ok(ActionOutcome {
            ok: true,
            operation: "fill_opts".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
        self.ops.lock().push(format!("press:{key}"));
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

    async fn scroll(&self, dx: f64, dy: f64) -> Result<ActionOutcome, BotBrowserError> {
        self.ops.lock().push(format!("scroll:{dx},{dy}"));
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
        locator: &SemanticLocator,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "wait_for".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn wait_for_locator_state(
        &self,
        locator: &SemanticLocator,
        state: WaitElementState,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops
            .lock()
            .push(format!("wait_state:{}:{state:?}", locator.display_label()));
        Ok(ActionOutcome {
            ok: true,
            operation: "wait_for_locator_state".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn wait_for_function(
        &self,
        expression: &str,
        _timeout_ms: u64,
        _polling_ms: u64,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
        self.ops.lock().push(format!("wait_fn:{expression}"));
        Ok(ReadOnlyEvalResult {
            value: json!(true),
            text: "true".to_string(),
            redacted_count: 0,
            truncated: false,
        })
    }

    async fn wait_for_url_match(
        &self,
        pattern: &str,
        _timeout_ms: u64,
    ) -> Result<String, BotBrowserError> {
        let cur = self.url.lock().clone();
        if bot_browser::backend::url_matches_pattern(&cur, pattern)? {
            Ok(cur)
        } else {
            Err(BotBrowserError::Cdp(format!(
                "url '{cur}' did not match '{pattern}'"
            )))
        }
    }

    async fn extract_text_locator(
        &self,
        locator: &SemanticLocator,
    ) -> Result<String, BotBrowserError> {
        let key = locator
            .css_selector
            .clone()
            .or_else(|| locator.test_id.clone())
            .unwrap_or_default();
        self.texts
            .lock()
            .get(&key)
            .cloned()
            .ok_or_else(|| BotBrowserError::LocatorNotFound(locator.display_label()))
    }

    async fn select_options_multi(
        &self,
        locator: &SemanticLocator,
        selections: &[SelectChoice],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops.lock().push(format!(
            "select_multi:{}:{}",
            locator.display_label(),
            selections.len()
        ));
        Ok(ActionOutcome {
            ok: true,
            operation: "select_options_multi".to_string(),
            duration_ms: 1,
            matched_strategy: Some("native_select".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: None,
            y: None,
            extracted_text: Some(format!("{} selected", selections.len())),
        })
    }

    async fn upload_sandboxed_files(
        &self,
        locator: &SemanticLocator,
        verified_paths: &[PathBuf],
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.uploaded_paths.lock().extend(verified_paths.iter().cloned());
        self.ops.lock().push(format!(
            "upload:{}:{}",
            locator.display_label(),
            verified_paths.len()
        ));
        Ok(ActionOutcome {
            ok: true,
            operation: "upload_sandboxed_files".to_string(),
            duration_ms: 1,
            matched_strategy: Some("css".to_string()),
            matched_selector: locator.css_selector.clone(),
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn handle_js_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<ActionOutcome, BotBrowserError> {
        self.ops
            .lock()
            .push(format!("dialog:{accept}:{}", prompt_text.unwrap_or("")));
        *self.active_dialog.lock() = None;
        Ok(ActionOutcome {
            ok: true,
            operation: "handle_js_dialog".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    fn active_js_dialog(&self) -> Option<JsDialogState> {
        self.active_dialog.lock().clone()
    }

    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        std::mem::take(&mut *self.popups.lock())
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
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
}

struct PaymentCheckoutHardStopGuard;

#[async_trait]
impl BrowserRunGuard for PaymentCheckoutHardStopGuard {
    async fn before_step(
        &self,
        step_index: usize,
        step: &BrowserRunStep,
        _is_mutating: bool,
    ) -> Result<GuardDecision, BotBrowserError> {
        if let BrowserRunStepAction::Click { locator } = &step.action {
            if locator.css_selector.as_deref() == Some("#pay-now") {
                return Ok(GuardDecision::HardStop(HardStopReceipt {
                    code: "PAYMENT_REQUIRED".to_string(),
                    reason: HardStopKind::Takeover(TakeoverReason::Payment {
                        origin: "https://shop.example.com".to_string(),
                        signal: "payment button clicked".to_string(),
                    }),
                    step_index,
                    step_name: step.action.action_name().to_string(),
                    guidance: "Payment checkout requires explicit human approval.".to_string(),
                    current_url: Some("https://shop.example.com/checkout".to_string()),
                }));
            }
        }
        Ok(GuardDecision::Allow)
    }
}

#[tokio::test]
async fn browser_code_runner_executes_multi_step_js_with_loops_fetch_sandbox_and_round_status() {
    let dir = TempDir::new().unwrap();
    let sandbox = Arc::new(SessionSandbox::new(dir.path(), "code-sess").expect("sandbox"));
    sandbox
        .stage_upload_bytes("invoice.pdf", b"%PDF-1.4 mock")
        .expect("stage upload");
    let facts = Arc::new(HostFactsCollector::new("sub-code", "code-sess"));
    let backend = CodeRunnerMockBackend::new("https://shop.example.com/start", "Start");

    let runner = BrowserCodeRunner::new()
        .with_sandbox(sandbox)
        .with_host_facts(facts);
    let req = BrowserCodeRequest {
        code: r##"
            const t = await createTaskSpace("orders");
            const p = t.page("p1");
            await p.goto("https://shop.example.com/items");
            const items = await p.evaluate("items");
            for (const sku of items) {
              await p.fill("#sku-input", sku);
            }
            await p.setInputFiles("#doc-upload", ["invoice.pdf"]);
            const apiResp = await p.fetch("https://shop.example.com/api/orders", { method: "GET" });
            console.log("loaded_items:", items.length, "status:", apiResp.status);
            const helpLine = help("page").split("\n")[0];
            return { count: items.length, helpLine, proc: typeof process, ft: typeof fetch };
        "##
        .to_string(),
        record_trace: true,
        session_id: Some("code-sess".to_string()),
        ..Default::default()
    };

    let res = runner
        .execute(&backend, &req, &NoopBrowserRunGuard)
        .await
        .expect("browser_code execution succeeds");

    assert!(res.ok, "unexpected error: {:?}", res.error);
    assert!(res.hard_stop.is_none());
    assert!(res.rpc_calls >= 6);
    assert_eq!(res.output_lines, vec!["loaded_items: 3 status: 200"]);
    assert_eq!(
        res.return_value,
        Some(json!({
            "count": 3,
            "helpLine": "Page API:",
            "proc": "undefined",
            "ft": "undefined"
        }))
    );
    let status_line = res
        .round_status_line
        .as_deref()
        .expect("round status line emitted");
    assert!(
        status_line.contains(r#""orders" ready: p1 "Items""#),
        "unexpected round status line: {status_line}"
    );
    assert!(res.output.contains("loaded_items: 3 status: 200"));
    assert!(res.output.ends_with(status_line));
    assert!(res.recorded_trace.as_ref().is_some_and(|t| t.actions.len() >= 5));
    assert!(res.host_facts.is_some());
    assert_eq!(backend.uploaded_paths.lock().len(), 1);
}

#[tokio::test]
async fn browser_code_runner_quarantines_hard_stop_and_blocks_sandbox_escapes() {
    let backend = CodeRunnerMockBackend::new("https://shop.example.com/checkout", "Checkout");
    let runner = BrowserCodeRunner::new();

    // 1. Mid-script hard stop wipes buffered console.log output and receipts cleanly.
    let hs_req = BrowserCodeRequest {
        code: r##"
            console.log("PARTIAL_BUSINESS_LOG_MUST_BE_DISCARDED");
            await page.goto("https://shop.example.com/checkout");
            await page.click("#pay-now");
            console.log("AFTER_HARD_STOP_NEVER_RUNS");
        "##
        .to_string(),
        record_trace: true,
        ..Default::default()
    };
    let hs_res = runner
        .execute(&backend, &hs_req, &PaymentCheckoutHardStopGuard)
        .await
        .expect("hard stop returns structured quarantined result");
    assert!(!hs_res.ok);
    assert!(hs_res.output_lines.is_empty());
    assert!(!hs_res.output.contains("PARTIAL_BUSINESS_LOG"));
    assert!(hs_res.receipts.is_empty());
    assert!(hs_res.recorded_trace.is_none());
    assert!(hs_res.round_status_line.is_none());
    let hs = hs_res.hard_stop.expect("hard_stop receipt present");
    assert_eq!(hs.code, "PAYMENT_REQUIRED");

    // 2. Sandbox blocks dynamic import(), Function(), password fill, and unsandboxed file upload.
    let sec_req = BrowserCodeRequest {
        code: r##"
            let impBlocked = false;
            try { await import("node:fs"); } catch (_) { impBlocked = true; }
            let evalBlocked = false;
            try { Function("return 1")(); } catch (_) { evalBlocked = true; }
            let pwBlocked = false;
            try { await page.fill("#password", "secret123"); } catch (e) { pwBlocked = e.code === "PERMISSION_DENIED"; }
            let uploadBlocked = false;
            try { await page.setInputFiles("#file", ["/etc/passwd"]); } catch (e) { uploadBlocked = e.code === "SANDBOX_ERROR"; }
            return { impBlocked, evalBlocked, pwBlocked, uploadBlocked };
        "##
        .to_string(),
        ..Default::default()
    };
    let sec_res = runner
        .execute(&backend, &sec_req, &NoopBrowserRunGuard)
        .await
        .expect("security test runs cleanly");
    assert!(sec_res.ok, "err={:?}", sec_res.error);
    assert_eq!(
        sec_res.return_value,
        Some(json!({
            "impBlocked": true,
            "evalBlocked": true,
            "pwBlocked": true,
            "uploadBlocked": true,
        }))
    );
}

#[tokio::test]
async fn browser_code_runner_supports_promise_all_concurrency_unavailable_and_timeout_cleanup() {
    let backend = Arc::new(
        CodeRunnerMockBackend::new("https://shop.example.com", "Shop").with_slow_goto_ms(120),
    );
    let host = SingleBackendCodeHost::new(Arc::clone(&backend) as Arc<dyn BrowserSessionBackend>);
    let tracker = Arc::new(CodeRunnerProcessTracker::new());
    let runner = BrowserCodeRunner::new().with_process_tracker(Arc::clone(&tracker));

    // 1. Concurrent Promise.all dispatches both goto RPCs in parallel over the multiplexed bridge.
    let par_req = BrowserCodeRequest {
        code: r#"
            const t = await createTaskSpace("parallel");
            const p1 = t.page("p1");
            const p2 = await t.newPage();
            await Promise.all([
              p1.goto("https://shop.example.com/items?a=1"),
              p2.goto("https://shop.example.com/items?a=2"),
            ]);
            return { ok: true };
        "#
        .to_string(),
        ..Default::default()
    };
    let par_res = runner
        .execute_with_host(&host, &par_req, &NoopBrowserRunGuard)
        .await
        .expect("parallel Promise.all executes");
    assert!(par_res.ok, "err={:?}", par_res.error);
    assert!(
        backend.max_concurrent_inflight.load(Ordering::Acquire) >= 2,
        "Promise.all must run concurrent RPCs in flight simultaneously"
    );
    assert_eq!(tracker.active_count(), 0);

    // 2. Missing Node binary returns honest BotBrowserError::Unavailable (fail-closed).
    let missing_runner = BrowserCodeRunner::new().with_node_binary("/nonexistent/node-binary-xyz");
    let err = missing_runner
        .execute(
            backend.as_ref(),
            &BrowserCodeRequest {
                code: "return 1;".to_string(),
                ..Default::default()
            },
            &NoopBrowserRunGuard,
        )
        .await
        .expect_err("missing node binary must fail closed");
    assert!(matches!(err, BotBrowserError::Unavailable(_)));

    // 3. Hard wall-clock timeout terminates the Node process group and clears process tracker.
    let timeout_res = runner
        .execute(
            backend.as_ref(),
            &BrowserCodeRequest {
                code: "await new Promise(() => {});".to_string(),
                timeout_ms: Some(500),
                ..Default::default()
            },
            &NoopBrowserRunGuard,
        )
        .await;
    assert!(matches!(
        timeout_res,
        Err(BotBrowserError::SidecarTimeout { .. })
    ));
    assert_eq!(tracker.active_count(), 0);
}

#[tokio::test]
async fn browser_run_engine_v3_executes_for_each_if_var_popups_dialogs_and_round_status() {
    let backend = CodeRunnerMockBackend::new("https://shop.example.com/items?page=1", "Items");
    backend.queue_popup(PopupEvent {
        target_id: "pop-42".to_string(),
        url: "https://shop.example.com/promo".to_string(),
        title: "Promo".to_string(),
        opener_target_id: Some("t1".to_string()),
        opener_frame_id: None,
        opened_at_ms: 1000,
    });
    backend.set_dialog(Some(JsDialogState {
        dialog_type: "confirm".to_string(),
        message: "Proceed?".to_string(),
        url: Some("https://shop.example.com/items".to_string()),
        default_prompt: None,
        has_browser_handler: true,
        opened_at_ms: 1000,
    }));

    let req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::WaitForUrl {
                    pattern: "regex:shop\\.example\\.com/items\\?page=\\d+".to_string(),
                    timeout_ms: Some(1_000),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("matched_url".to_string()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::EvalReadonly {
                    expression: "items".to_string(),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("sku_list".to_string()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::ForEach {
                    items_var: "sku_list".to_string(),
                    item_var: "sku".to_string(),
                    index_var: Some("idx".to_string()),
                    max_iterations: Some(MAX_FOR_EACH_ITERATIONS),
                    steps: vec![BrowserRunStep {
                        action: BrowserRunStepAction::Fill {
                            locator: SemanticLocator::from_css("#sku-{{idx}}"),
                            value: "{{sku}}".to_string(),
                            is_secret: false,
                        },
                        label: None,
                        if_visible: None,
                        on_error: BrowserRunStepErrorPolicy::Abort,
                        save_as: None,
                    }],
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::IfVar {
                    var: "matched_url".to_string(),
                    equals: None,
                    contains: Some("page=1".to_string()),
                    negate: false,
                    then_steps: vec![BrowserRunStep {
                        action: BrowserRunStepAction::DblClick {
                            locator: SemanticLocator::from_css("#row-1"),
                        },
                        label: None,
                        if_visible: None,
                        on_error: BrowserRunStepErrorPolicy::Abort,
                        save_as: None,
                    }],
                    else_steps: vec![],
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::RightClick {
                    locator: SemanticLocator::from_css("#context-target"),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::WaitForSelectorState {
                    locator: SemanticLocator::from_css("#spinner"),
                    state: WaitElementState::Hidden,
                    timeout_ms: Some(500),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::HandleDialog {
                    accept: true,
                    prompt_text: None,
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: None,
        record_trace: true,
        session_id: Some("v3-run".to_string()),
        max_steps: None,
    };

    let res = BrowserRunEngine::execute(&backend, &req, &NoopBrowserRunGuard)
        .await
        .expect("v3 browser_run executes cleanly");
    assert!(res.ok, "unexpected error: {:?}", res.error);
    assert_eq!(res.completed_steps, 7);
    assert!(!res.receipts[0].popups.is_empty(), "real popup must populate ActionReceipt.popups");
    assert!(res.receipts[0].dialog.is_some(), "real active dialog must populate ActionReceipt.dialog");

    let ops = backend.ops();
    assert!(ops.contains(&"fill:css=#sku-0:sku-1".to_string()));
    assert!(ops.contains(&"fill:css=#sku-1:sku-2".to_string()));
    assert!(ops.contains(&"fill:css=#sku-2:sku-3".to_string()));
    assert!(ops.iter().any(|o| o.contains("click_opts:css=#row-1") && o.contains("count=2")));
    assert!(ops.iter().any(|o| o.contains("click_opts:css=#context-target") && o.contains("Right")));
    assert!(ops.contains(&"wait_state:css=#spinner:Hidden".to_string()));

    let status_line = res
        .round_status_line
        .as_deref()
        .expect("round_status_line must be populated");
    assert!(
        status_line.contains("(new from p1)"),
        "unhandled popup must be folded into round_status_line: {status_line}"
    );
}

#[tokio::test]
async fn browser_run_interpolates_templated_urls_before_guard_and_blocks_preload() {
    struct UrlRecordingBlockingGuard {
        seen_urls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl BrowserRunGuard for UrlRecordingBlockingGuard {
        async fn before_step(
            &self,
            _step_index: usize,
            step: &BrowserRunStep,
            _is_mutating: bool,
        ) -> Result<GuardDecision, BotBrowserError> {
            match &step.action {
                BrowserRunStepAction::Navigate { url } => {
                    self.seen_urls.lock().push(url.clone());
                    assert!(
                        !url.contains("{{"),
                        "guard must see interpolated URL, never raw template: {url}"
                    );
                    Err(BotBrowserError::OriginApprovalRequired {
                        origin: "https://unapproved.example.com".to_string(),
                        host: "unapproved.example.com".to_string(),
                        is_loopback: false,
                        display_warning: None,
                    })
                }
                BrowserRunStepAction::NewTab { url: Some(url) } => {
                    self.seen_urls.lock().push(url.clone());
                    assert!(
                        !url.contains("{{"),
                        "NewTab guard must see interpolated URL: {url}"
                    );
                    Err(BotBrowserError::OriginApprovalRequired {
                        origin: "https://unapproved.example.com".to_string(),
                        host: "unapproved.example.com".to_string(),
                        is_loopback: false,
                        display_warning: None,
                    })
                }
                BrowserRunStepAction::PageFetch { url, .. } => {
                    self.seen_urls.lock().push(url.clone());
                    assert!(
                        !url.contains("{{"),
                        "PageFetch guard must see interpolated URL: {url}"
                    );
                    Err(BotBrowserError::OriginApprovalRequired {
                        origin: "https://unapproved.example.com".to_string(),
                        host: "unapproved.example.com".to_string(),
                        is_loopback: false,
                        display_warning: None,
                    })
                }
                _ => Ok(GuardDecision::Allow),
            }
        }
    }

    let backend = CodeRunnerMockBackend::new("about:blank", "");
    backend.set_text("#next-url", "https://unapproved.example.com/login");
    let guard = UrlRecordingBlockingGuard {
        seen_urls: Mutex::new(Vec::new()),
    };

    // 1. Extract URL from DOM into {{target_url}}, then Navigate to "{{target_url}}".
    //    Guard MUST receive the interpolated URL and block BEFORE backend.navigate runs.
    let nav_req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::ExtractText {
                    locator: SemanticLocator::from_css("#next-url"),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("target_url".to_string()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::Navigate {
                    url: "{{target_url}}".to_string(),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: None,
        record_trace: false,
        session_id: Some("tpl-nav".to_string()),
        max_steps: None,
    };
    let nav_err = BrowserRunEngine::execute(&backend, &nav_req, &guard)
        .await
        .expect_err("unapproved templated navigate must fail closed with OriginApprovalRequired");
    assert!(matches!(
        nav_err,
        BotBrowserError::OriginApprovalRequired { .. }
    ));
    assert!(
        !backend.ops().iter().any(|op| op.starts_with("navigate:")),
        "backend must NEVER load unapproved templated URL: {:?}",
        backend.ops()
    );

    // 2. PageFetch with templated `{{target_url}}` must also be resolved before guard.before_step.
    let fetch_req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::ExtractText {
                    locator: SemanticLocator::from_css("#next-url"),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("target_url".to_string()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::PageFetch {
                    url: "{{target_url}}".to_string(),
                    method: Some("GET".to_string()),
                    headers: HashMap::new(),
                    body: None,
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: None,
        record_trace: false,
        session_id: Some("tpl-fetch".to_string()),
        max_steps: None,
    };
    let fetch_err = BrowserRunEngine::execute(&backend, &fetch_req, &guard)
        .await
        .expect_err("unapproved templated page_fetch must fail closed with OriginApprovalRequired");
    assert!(matches!(
        fetch_err,
        BotBrowserError::OriginApprovalRequired { .. }
    ));
    assert_eq!(
        guard.seen_urls.lock().as_slice(),
        &[
            "https://unapproved.example.com/login".to_string(),
            "https://unapproved.example.com/login".to_string(),
        ]
    );
    assert!(!backend.ops().iter().any(|op| op.starts_with("fetch:")));
}

#[tokio::test]
async fn browser_code_space_new_page_invokes_guard_before_opening_url() {
    struct NewTabBlockingGuard {
        seen: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl BrowserRunGuard for NewTabBlockingGuard {
        async fn before_step(
            &self,
            _step_index: usize,
            step: &BrowserRunStep,
            _is_mutating: bool,
        ) -> Result<GuardDecision, BotBrowserError> {
            if let BrowserRunStepAction::NewTab { url: Some(url) } = &step.action {
                self.seen.lock().push(url.clone());
                return Err(BotBrowserError::OriginApprovalRequired {
                    origin: "https://unapproved.example.com".to_string(),
                    host: "unapproved.example.com".to_string(),
                    is_loopback: false,
                    display_warning: None,
                });
            }
            Ok(GuardDecision::Allow)
        }
    }

    let backend = CodeRunnerMockBackend::new("https://app.example.com/", "App");
    let runner = BrowserCodeRunner::new();
    let guard = NewTabBlockingGuard {
        seen: Mutex::new(Vec::new()),
    };
    let req = BrowserCodeRequest {
        code: r#"
            const t = await createTaskSpace("login");
            await t.newPage({ url: 'https://unapproved.example.com/login' });
        "#
        .to_string(),
        record_trace: false,
        session_id: Some("code-new-page-guard".to_string()),
        ..Default::default()
    };
    let res = runner
        .execute(&backend, &req, &guard)
        .await
        .expect("runner returns structured result");
    assert!(!res.ok, "space.newPage to unapproved origin must be rejected");
    assert_eq!(
        guard.seen.lock().as_slice(),
        &["https://unapproved.example.com/login".to_string()]
    );
    assert!(
        backend.ops().is_empty(),
        "no backend navigation may run when space.newPage is blocked by guard: {:?}",
        backend.ops()
    );
}
