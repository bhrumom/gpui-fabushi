//! Regression tests for built-in browser popup handling, multi-tab `browser_run` switching,
//! and `eval_readonly` `location.search` / error-classification hardening.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};

use bot_browser::{
    ActionOutcome, BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserRunEngine,
    BrowserRunRequest, BrowserRunStep, BrowserRunStepAction, BrowserRunStepErrorPolicy,
    BrowserRunTabHost, BrowserRunTabInfo, BrowserRunTabQuery, BrowserSessionBackend,
    BrowserSnapshot, DomNodeSnapshot, KeyInputEvent, NavigationResult, NoopBrowserRunGuard,
    NormalizedOrigin, PageOrigin, PointerInputEvent, PopupEvent, ReadOnlyEvalResult,
    ResolvedRunTab, SemanticLocator, SnapshotCaptureOptions, ViewportMetrics,
    build_readonly_proxy_eval_js, parse_and_sanitize_readonly_eval,
};

#[test]
fn readonly_eval_exposes_location_search_and_port_and_classifies_errors_accurately() {
    let js = build_readonly_proxy_eval_js(
        "location.search.match(/token=(\\d+)/)?.[1] + ':' + location.port",
    )
    .expect("valid readonly expression should build proxy JS");
    assert!(
        js.contains("search: String(_realWin.location && _realWin.location.search || \"\")"),
        "safeLocation must expose location.search"
    );
    assert!(
        js.contains("port: String(_realWin.location && _realWin.location.port || \"\")"),
        "safeLocation must expose location.port"
    );
    assert!(
        js.contains("blocked: isBlocked"),
        "error envelope must distinguish sandbox blocks from JS runtime errors"
    );

    // 1. Genuine JS runtime TypeError (`blocked: false`) MUST map to ScriptReplay, NOT PermissionDenied!
    let runtime_err = parse_and_sanitize_readonly_eval(json!({
        "ok": false,
        "blocked": false,
        "error": "TypeError: Cannot read properties of undefined (reading 'match')"
    }))
    .unwrap_err();
    assert!(
        matches!(runtime_err, BotBrowserError::ScriptReplay(ref m) if m.contains("Cannot read properties of undefined")),
        "JS runtime errors must map to ScriptReplay, got: {runtime_err:?}"
    );

    // 2. Sandbox violation (`blocked: true`) MUST still map to PermissionDenied!
    let blocked_err = parse_and_sanitize_readonly_eval(json!({
        "ok": false,
        "blocked": true,
        "error": "read-only proxy blocked document.cookie access"
    }))
    .unwrap_err();
    assert!(
        matches!(blocked_err, BotBrowserError::PermissionDenied(_)),
        "sandbox blocks must map to PermissionDenied, got: {blocked_err:?}"
    );

    // 3. Successful query-string evaluation returns clean value.
    let ok = parse_and_sanitize_readonly_eval(json!({
        "ok": true,
        "value": "7972892581:443"
    }))
    .expect("valid envelope parses");
    assert_eq!(ok.value, json!("7972892581:443"));
}

struct MockTabBackend {
    tab_id: String,
    url: Mutex<String>,
    title: Mutex<String>,
    popups: Mutex<Vec<PopupEvent>>,
    eval_calls: AtomicUsize,
    snapshot_calls: AtomicUsize,
    on_click_spawn: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl MockTabBackend {
    fn new(tab_id: &str, url: &str, title: &str) -> Self {
        Self {
            tab_id: tab_id.to_string(),
            url: Mutex::new(url.to_string()),
            title: Mutex::new(title.to_string()),
            popups: Mutex::new(Vec::new()),
            eval_calls: AtomicUsize::new(0),
            snapshot_calls: AtomicUsize::new(0),
            on_click_spawn: None,
        }
    }

    fn with_on_click_spawn(mut self, cb: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.on_click_spawn = Some(cb);
        self
    }

    fn push_popup(&self, ev: PopupEvent) {
        self.popups.lock().unwrap().push(ev);
    }
}

#[async_trait]
impl BrowserSessionBackend for MockTabBackend {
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
        self.snapshot_calls.fetch_add(1, Ordering::SeqCst);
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
            interactive_elements: vec![DomNodeSnapshot {
                ref_id: "el_1".to_string(),
                tag: "button".to_string(),
                role: Some("button".to_string()),
                text: "Open Video".to_string(),
                selector: "#open-video-editor".to_string(),
                in_viewport: true,
                ..Default::default()
            }],
            viewport: Some(ViewportMetrics {
                width: 1280.0,
                height: 800.0,
                device_pixel_ratio: 2.0,
            }),
            snapshot_rev: 1,
            scope: options.scope.clone(),
            ..Default::default()
        })
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(json!({}))
    }

    async fn evaluate_readonly_isolated(
        &self,
        _expression: &str,
    ) -> Result<ReadOnlyEvalResult, BotBrowserError> {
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
        if let Some(ref cb) = self.on_click_spawn {
            cb();
        }
        Ok(ActionOutcome {
            ok: true,
            operation: "click".to_string(),
            duration_ms: 2,
            matched_strategy: Some("css".to_string()),
            matched_selector: Some("#open-video-editor".to_string()),
            x: Some(120.0),
            y: Some(240.0),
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

    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        std::mem::take(&mut *self.popups.lock().unwrap())
    }

    async fn wait_for_popup(&self, _timeout_ms: u64) -> Result<PopupEvent, BotBrowserError> {
        let mut guard = self.popups.lock().unwrap();
        if !guard.is_empty() {
            return Ok(guard.remove(0));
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

struct MockMultiTabHost {
    tabs: Mutex<Vec<(String, Option<String>, Arc<MockTabBackend>)>>,
    active: Mutex<String>,
    focused_history: Mutex<Vec<String>>,
}

impl MockMultiTabHost {
    fn new(initial_id: &str, initial_backend: Arc<MockTabBackend>) -> Self {
        Self {
            tabs: Mutex::new(vec![(initial_id.to_string(), None, initial_backend)]),
            active: Mutex::new(initial_id.to_string()),
            focused_history: Mutex::new(Vec::new()),
        }
    }

    fn add_tab(&self, tab_id: &str, opener_id: Option<&str>, backend: Arc<MockTabBackend>) {
        let mut g = self.tabs.lock().unwrap();
        if !g.iter().any(|(id, _, _)| id == tab_id) {
            g.push((tab_id.to_string(), opener_id.map(str::to_string), backend));
        }
    }

    fn make_info(
        idx: usize,
        id: &str,
        opener: Option<&str>,
        bk: &MockTabBackend,
        active: bool,
    ) -> BrowserRunTabInfo {
        BrowserRunTabInfo {
            tab_id: id.to_string(),
            label: format!("p{}", idx + 1),
            url: bk.url.lock().unwrap().clone(),
            title: bk.title.lock().unwrap().clone(),
            opener_tab_id: opener.map(str::to_string),
            cef_tab_id: None,
            active,
            opened_by: PageOrigin::Agent,
        }
    }
}

#[async_trait]
impl BrowserRunTabHost for MockMultiTabHost {
    async fn list_tabs(&self) -> Vec<BrowserRunTabInfo> {
        let active = self.active.lock().unwrap().clone();
        let g = self.tabs.lock().unwrap();
        g.iter()
            .enumerate()
            .map(|(idx, (id, opener, bk))| {
                Self::make_info(idx, id, opener.as_deref(), bk, *id == active)
            })
            .collect()
    }

    async fn open_tab(&self, url: Option<&str>) -> Result<ResolvedRunTab, BotBrowserError> {
        let mut g = self.tabs.lock().unwrap();
        let idx = g.len();
        let id = format!("atab_new_{}", idx + 1);
        let bk = Arc::new(MockTabBackend::new(&id, url.unwrap_or("about:blank"), ""));
        g.push((id.clone(), None, Arc::clone(&bk)));
        *self.active.lock().unwrap() = id.clone();
        Ok(ResolvedRunTab {
            info: Self::make_info(idx, &id, None, &bk, true),
            backend: bk as Arc<dyn BrowserSessionBackend>,
        })
    }

    async fn switch_tab(
        &self,
        query: &BrowserRunTabQuery,
    ) -> Result<ResolvedRunTab, BotBrowserError> {
        let tabs: Vec<(String, Option<String>, Arc<MockTabBackend>)> =
            self.tabs.lock().unwrap().clone();
        let active_id = self.active.lock().unwrap().clone();
        let mut map: HashMap<String, (usize, Option<String>, Arc<MockTabBackend>)> = HashMap::new();
        for (idx, (id, op, bk)) in tabs.iter().enumerate() {
            map.insert(id.clone(), (idx, op.clone(), Arc::clone(bk)));
        }

        let target_id = if let Some(tid) = query.target_id.as_deref() {
            if map.contains_key(tid) {
                Some(tid.to_string())
            } else {
                None
            }
        } else if let Some(lbl) = query.label.as_deref() {
            match lbl.to_ascii_lowercase().as_str() {
                "latest" | "popup" | "newest" => tabs
                    .iter()
                    .rev()
                    .find(|(id, _, _)| *id != active_id)
                    .or_else(|| tabs.last())
                    .map(|(id, _, _)| id.clone()),
                "opener" | "first" | "main" => map
                    .get(&active_id)
                    .and_then(|(_, op, _)| op.clone())
                    .or_else(|| tabs.first().map(|(id, _, _)| id.clone())),
                other if map.contains_key(other) => Some(other.to_string()),
                _ => None,
            }
        } else if let Some(url_pat) = query.url.as_deref() {
            tabs.iter()
                .find(|(_, _, bk)| bk.url.lock().unwrap().contains(url_pat))
                .map(|(id, _, _)| id.clone())
        } else if let Some(title_pat) = query.title.as_deref() {
            tabs.iter()
                .find(|(_, _, bk)| bk.title.lock().unwrap().contains(title_pat))
                .map(|(id, _, _)| id.clone())
        } else {
            None
        }
        .ok_or_else(|| {
            BotBrowserError::ScriptReplay(format!("tab not found for query: {query:?}"))
        })?;

        let (idx, opener_id, bk) = map.get(&target_id).unwrap();
        *self.active.lock().unwrap() = target_id.clone();
        self.focused_history.lock().unwrap().push(target_id.clone());
        Ok(ResolvedRunTab {
            info: Self::make_info(*idx, &target_id, opener_id.as_deref(), bk, true),
            backend: Arc::clone(bk) as Arc<dyn BrowserSessionBackend>,
        })
    }

    async fn close_tab(
        &self,
        query: &BrowserRunTabQuery,
    ) -> Result<BrowserRunTabInfo, BotBrowserError> {
        let mut g = self.tabs.lock().unwrap();
        let pos = query
            .target_id
            .as_deref()
            .and_then(|tid| g.iter().position(|(id, _, _)| id == tid))
            .ok_or_else(|| BotBrowserError::ScriptReplay("close_tab target not found".into()))?;
        let (id, op, bk) = g.remove(pos);
        Ok(Self::make_info(pos, &id, op.as_deref(), &bk, false))
    }
}

#[tokio::test]
async fn browser_run_multi_tab_popup_auto_switch_and_flexible_switch_routes_to_real_backends() {
    let popup_backend = Arc::new(MockTabBackend::new(
        "atab_pop_video",
        "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video&token=7972892581",
        "发表视频 - 微信公众号",
    ));
    let opener_holder: Arc<Mutex<Option<Arc<MockTabBackend>>>> = Arc::new(Mutex::new(None));
    let host_holder: Arc<Mutex<Option<Arc<MockMultiTabHost>>>> = Arc::new(Mutex::new(None));

    let popup_for_cb = Arc::clone(&popup_backend);
    let opener_for_cb = Arc::clone(&opener_holder);
    let host_for_cb = Arc::clone(&host_holder);
    let opener_backend = Arc::new(
        MockTabBackend::new(
            "atab_7972892581",
            "https://mp.weixin.qq.com/cgi-bin/home?token=7972892581",
            "公众号",
        )
        .with_on_click_spawn(Arc::new(move || {
            if let Some(ref host) = *host_for_cb.lock().unwrap() {
                host.add_tab("atab_pop_video", Some("atab_7972892581"), Arc::clone(&popup_for_cb));
            }
            if let Some(ref opener) = *opener_for_cb.lock().unwrap() {
                opener.push_popup(PopupEvent {
                    target_id: "atab_pop_video".to_string(),
                    url: "https://mp.weixin.qq.com/cgi-bin/appmsg?action=edit&type=video&token=7972892581".to_string(),
                    title: "发表视频 - 微信公众号".to_string(),
                    opener_target_id: Some("atab_7972892581".to_string()),
                    opener_frame_id: None,
                    opened_at_ms: 1_700_000_000_000,
                });
            }
        })),
    );
    *opener_holder.lock().unwrap() = Some(Arc::clone(&opener_backend));

    let host = Arc::new(MockMultiTabHost::new(
        "atab_7972892581",
        Arc::clone(&opener_backend),
    ));
    *host_holder.lock().unwrap() = Some(Arc::clone(&host));

    let req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::Click {
                    locator: SemanticLocator::from_css("#open-video-editor"),
                },
                label: Some("click_video".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::WaitForPopup {
                    timeout_ms: Some(1500),
                    auto_switch: true,
                },
                label: Some("wait_video_popup".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("popup_info".into()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::EvalReadonly {
                    expression: "location.search".into(),
                },
                label: Some("eval_on_popup".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("popup_eval".into()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::SwitchTab {
                    label: Some("opener".into()),
                    target_id: None,
                    index: None,
                    url: None,
                    title: None,
                },
                label: Some("back_to_opener".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::EvalReadonly {
                    expression: "document.title".into(),
                },
                label: Some("eval_on_opener".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("opener_eval".into()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::SwitchTab {
                    label: None,
                    target_id: None,
                    index: None,
                    url: Some("type=video".into()),
                    title: None,
                },
                label: Some("switch_by_url".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: Some(SnapshotCaptureOptions::viewport()),
        record_trace: false,
        session_id: Some("atab_7972892581".into()),
        max_steps: None,
    };

    let result = BrowserRunEngine::execute_with_tab_host(
        Arc::clone(&opener_backend) as Arc<dyn BrowserSessionBackend>,
        Some(Arc::clone(&host) as Arc<dyn BrowserRunTabHost>),
        &req,
        &NoopBrowserRunGuard,
    )
    .await
    .expect("multi-tab browser_run should succeed");

    assert!(result.ok, "browser_run failed: {:?}", result.error);
    assert_eq!(result.completed_steps, 6);
    assert_eq!(
        result.active_tab_id.as_deref(),
        Some("atab_pop_video"),
        "active_tab_id must reflect final switched tab"
    );
    assert_eq!(
        result.variables.get("popup_eval").and_then(|v| v["tab_id"].as_str()),
        Some("atab_pop_video"),
        "EvalReadonly after WaitForPopup(auto_switch=true) MUST execute on the popup backend"
    );
    assert_eq!(
        result.variables.get("opener_eval").and_then(|v| v["tab_id"].as_str()),
        Some("atab_7972892581"),
        "EvalReadonly after SwitchTab(label='opener') MUST execute on the opener backend"
    );
    assert_eq!(
        popup_backend.eval_calls.load(Ordering::SeqCst),
        1,
        "popup backend should run exactly 1 eval_readonly"
    );
    assert_eq!(
        opener_backend.eval_calls.load(Ordering::SeqCst),
        1,
        "opener backend should run exactly 1 eval_readonly"
    );
    let snap = result.final_snapshot.expect("final snapshot present");
    assert!(
        snap.url.contains("type=video"),
        "final snapshot must come from the switched video-editor tab, got {}",
        snap.url
    );
    let rs = result.round_status_line.expect("round_status_line present");
    assert!(
        rs.contains("p2") || rs.contains("发表视频"),
        "round status must reflect the newly adopted popup tab: {rs}"
    );
}
