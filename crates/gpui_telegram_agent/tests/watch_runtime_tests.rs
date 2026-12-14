use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bot_browser::backend::{
    ActionOutcome, BrowserBackendKind, BrowserCookie, BrowserHealthReport, BrowserHealthState,
    BrowserSessionBackend, KeyInputEvent, NavigationResult, PointerInputEvent, SemanticLocator,
};
use bot_browser::types::{BotBrowserError, NormalizedOrigin};
use bot_browser::BrowserSnapshot;
use gpui_telegram_agent::hermes::browser_session::BrowserSessionRegistry;
use gpui_telegram_agent::hermes::providers::ProviderConfig;
use gpui_telegram_agent::hermes::tools_terminal::{ProcessRegistry, TerminalBackendConfig};
use gpui_telegram_agent::hermes::tools_web_media::execute_web_media_tool;
use gpui_telegram_agent::hermes::toolsets::{
    HermesToolContext, HermesToolExecutor, ToolsetPreset,
};
use gpui_telegram_agent::hermes::watch_runtime::{
    FileWatchCondition, RegisterWatchRequest, WakeupReason, WatchRuntime, WatchRuntimeEvent,
    WatchTarget, WatchTaskStatus,
};
use gpui_telegram_agent::hermes::{HermesEngine, HermesEvent, HermesTurnRequest};
use serde_json::{Value, json};
use tempfile::TempDir;

struct MockWatchBrowserBackend {
    url: Mutex<String>,
    title: Mutex<String>,
    crashed: AtomicBool,
    eval_calls: AtomicUsize,
    streaming_chunks: Vec<String>,
}

impl MockWatchBrowserBackend {
    fn new(url: &str, crashed: bool, streaming_chunks: Vec<String>) -> Self {
        Self {
            url: Mutex::new(url.to_string()),
            title: Mutex::new("Mock AI Page".to_string()),
            crashed: AtomicBool::new(crashed),
            eval_calls: AtomicUsize::new(0),
            streaming_chunks,
        }
    }

    fn ok_outcome(op: &str) -> ActionOutcome {
        ActionOutcome {
            ok: true,
            operation: op.to_string(),
            duration_ms: 1,
            matched_strategy: Some("mock".to_string()),
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        }
    }
}

#[async_trait]
impl BrowserSessionBackend for MockWatchBrowserBackend {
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
        Ok(())
    }
    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }
    async fn reload(&self) -> Result<(), BotBrowserError> {
        self.crashed.store(false, Ordering::SeqCst);
        Ok(())
    }
    async fn current_url(&self) -> Result<String, BotBrowserError> {
        Ok(self.url.lock().unwrap().clone())
    }
    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok(self.title.lock().unwrap().clone())
    }
    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let u = self.url.lock().unwrap().clone();
        let origin = NormalizedOrigin::parse(&u)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| u.clone());
        Ok(BrowserSnapshot {
            url: u,
            origin,
            title: self.title.lock().unwrap().clone(),
            text_excerpt: "Mock page text".to_string(),
            interactive_elements: Vec::new(),
            redacted_field_count: 0,
            ..Default::default()
        })
    }
    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        let idx = self.eval_calls.fetch_add(1, Ordering::SeqCst);
        let text = if self.streaming_chunks.is_empty() {
            "Static output".to_string()
        } else {
            let clamped = idx.min(self.streaming_chunks.len() - 1);
            self.streaming_chunks[clamped].clone()
        };
        let hash = format!("{:x}:{}", idx.min(self.streaming_chunks.len().saturating_sub(1)), text.len());
        Ok(json!({
            "url": self.url.lock().unwrap().clone(),
            "title": self.title.lock().unwrap().clone(),
            "ready_state": "complete",
            "text_len": text.len(),
            "text_hash": hash,
            "text_tail": text,
            "selector_present": null,
            "selector_gone": null,
            "text_contains": null,
            "text_absent": null,
            "js_matched": null,
        }))
    }
    async fn click_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("click"))
    }
    async fn fill_locator(
        &self,
        _locator: &SemanticLocator,
        _value: &str,
        _is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("fill"))
    }
    async fn press_key(&self, _key: &str) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("press_key"))
    }
    async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("scroll"))
    }
    async fn wait_for_locator(
        &self,
        _locator: &SemanticLocator,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(Self::ok_outcome("wait"))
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
    async fn import_cookies(&self, _cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        Ok(0)
    }
    async fn dispatch_pointer_event(&self, _event: PointerInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
    async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
    async fn health_report(&self) -> BrowserHealthReport {
        let url = self.url.lock().unwrap().clone();
        let title = self.title.lock().unwrap().clone();
        if self.crashed.load(Ordering::SeqCst) {
            BrowserHealthReport {
                healthy: false,
                state: BrowserHealthState::RendererCrashed,
                backend: BrowserBackendKind::MockCdp,
                url,
                title,
                loading: false,
                loading_ms: None,
                frame_age_ms: Some(18_000),
                frame_count: 1,
                load_error: Some("Renderer process crashed (SIGSEGV)".to_string()),
                blocking_dialog: None,
                consecutive_cdp_timeouts: 0,
                recent_diagnostics: vec!["renderer_terminated: crashed".to_string()],
                suggested_recovery: Some("reload".to_string()),
                profile_id: None,
                isolated: None,
                summary: "Renderer crashed on target page.".to_string(),
            }
        } else {
            BrowserHealthReport::healthy_minimal(BrowserBackendKind::MockCdp, url, title)
        }
    }
    async fn recover(&self, action: &str) -> Result<String, BotBrowserError> {
        match action {
            "reload" | "hard_reload" | "restart_tab" => {
                self.crashed.store(false, Ordering::SeqCst);
                Ok(format!("Recovered tab via {action}."))
            }
            other => Err(BotBrowserError::Cdp(format!("unsupported action {other}"))),
        }
    }
    async fn close(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

#[tokio::test]
async fn test_terminal_background_process_push_wakeup_and_live_output() {
    let dir = TempDir::new().expect("temp dir");
    let processes = Arc::new(ProcessRegistry::new());
    let browsers = Arc::new(BrowserSessionRegistry::new());
    let watch_rt = WatchRuntime::new();
    let mut events = watch_rt.subscribe();
    let cfg = TerminalBackendConfig::default();

    let summary = processes
        .spawn_background(
            &cfg,
            "echo build_step_1 && sleep 0.15 && echo build_complete_ok",
            dir.path(),
            true,
        )
        .await
        .expect("spawn bg process");

    let (task, spec) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(1001),
                bot_id: Some(777),
                bound_agent_id: None,
                session_id: "sess_term_1".to_string(),
                title: "Run quick build".to_string(),
                resume_goal: "Verify build output and report result".to_string(),
                targets: vec![WatchTarget::TerminalProcess {
                    process_id: summary.process_id.clone(),
                    command: "echo build_step_1 && echo build_complete_ok".to_string(),
                    wake_on_exit: true,
                    stdout_pattern: None,
                    stderr_pattern: None,
                    stall_timeout_secs: None,
                }],
                timeout_secs: 15,
            },
            Arc::clone(&processes),
            Some(browsers),
            None,
        )
        .expect("register watch");
    assert_eq!(task.watch_id, spec.watch_id);

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), events.recv()).await {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == task.watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected ProcessExited reactive wakeup");
    assert_eq!(wakeup.reason, WakeupReason::ProcessExited);
    assert_eq!(wakeup.chat_id, Some(1001));
    let prompt = wakeup.build_wakeup_prompt();
    assert!(prompt.contains("[REACTIVE_WAKEUP]"));
    assert!(prompt.contains("build_complete_ok"));

    let stored = watch_rt.get_task(&task.watch_id).expect("stored task");
    assert_eq!(stored.status, WatchTaskStatus::Completed);
    assert_eq!(stored.exit_code, Some(0));
    assert!(
        stored
            .output_lines
            .iter()
            .any(|l| l.contains("build_complete_ok")),
        "live output lines should be persisted on BackgroundWatchTask"
    );
}

#[tokio::test]
async fn test_terminal_stdout_pattern_early_wakeup_and_cancel_cleanup() {
    let dir = TempDir::new().expect("temp dir");
    let processes = Arc::new(ProcessRegistry::new());
    let browsers = Arc::new(BrowserSessionRegistry::new());
    let watch_rt = WatchRuntime::new();
    let mut events = watch_rt.subscribe();
    let cfg = TerminalBackendConfig::default();

    let summary = processes
        .spawn_background(
            &cfg,
            "echo 'booting dev server...' && sleep 0.1 && echo 'READY: listening on :4173' && sleep 30",
            dir.path(),
            true,
        )
        .await
        .expect("spawn dev server");

    let (task, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(2002),
                bot_id: None,
                bound_agent_id: None,
                session_id: "sess_pattern".to_string(),
                title: "Start dev server".to_string(),
                resume_goal: "Open localhost:4173 and test".to_string(),
                targets: vec![WatchTarget::TerminalProcess {
                    process_id: summary.process_id.clone(),
                    command: "dev server".to_string(),
                    wake_on_exit: true,
                    stdout_pattern: Some("listening on :4173".to_string()),
                    stderr_pattern: None,
                    stall_timeout_secs: None,
                }],
                timeout_secs: 20,
            },
            Arc::clone(&processes),
            Some(browsers),
            None,
        )
        .expect("register pattern watch");

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(400), events.recv()).await {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == task.watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected OutputMatched early wakeup before 30s sleep");
    assert_eq!(wakeup.reason, WakeupReason::OutputMatched);
    assert!(wakeup.summary.contains("listening on :4173"));

    // Clean up background sleep process
    let _ = processes.kill(&summary.process_id).await;
}

#[tokio::test]
async fn test_terminal_stall_timeout_wakeup() {
    let dir = TempDir::new().expect("temp dir");
    let processes = Arc::new(ProcessRegistry::new());
    let browsers = Arc::new(BrowserSessionRegistry::new());
    let watch_rt = WatchRuntime::new();
    let mut events = watch_rt.subscribe();
    let cfg = TerminalBackendConfig::default();

    let summary = processes
        .spawn_background(&cfg, "echo silent_hang && sleep 20", dir.path(), true)
        .await
        .expect("spawn silent process");

    let (task, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(3003),
                bot_id: None,
                bound_agent_id: None,
                session_id: "sess_stall".to_string(),
                title: "Watch potentially stalled command".to_string(),
                resume_goal: "Diagnose stall".to_string(),
                targets: vec![WatchTarget::TerminalProcess {
                    process_id: summary.process_id.clone(),
                    command: "echo silent_hang && sleep 20".to_string(),
                    wake_on_exit: true,
                    stdout_pattern: None,
                    stderr_pattern: None,
                    stall_timeout_secs: Some(1),
                }],
                timeout_secs: 15,
            },
            Arc::clone(&processes),
            Some(browsers),
            None,
        )
        .expect("register stall watch");

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(400), events.recv()).await {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == task.watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected Stalled wakeup");
    assert_eq!(wakeup.reason, WakeupReason::Stalled);
    let stored = watch_rt.get_task(&task.watch_id).expect("stored task");
    assert_eq!(stored.status, WatchTaskStatus::AnomalyDetected);

    let _ = processes.kill(&summary.process_id).await;
}

#[tokio::test]
async fn test_browser_anomaly_wakeup_and_browser_health_self_healing_tool() {
    let dir = TempDir::new().expect("temp dir");
    let processes = Arc::new(ProcessRegistry::new());
    let browsers = Arc::new(BrowserSessionRegistry::new());
    let backend = Arc::new(MockWatchBrowserBackend::new(
        "https://gemini.google.com/app",
        true,
        vec![],
    ));
    browsers.register_active_backend("browser_anomaly_1", backend);

    let watch_rt = WatchRuntime::new();
    let mut events = watch_rt.subscribe();

    let (task, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(4004),
                bot_id: None,
                bound_agent_id: None,
                session_id: "sess_browser_anomaly".to_string(),
                title: "Watch Gemini generation".to_string(),
                resume_goal: "Wait for response or recover if frozen".to_string(),
                targets: vec![WatchTarget::BrowserTab {
                    session_id: "browser_anomaly_1".to_string(),
                    url_hint: Some("https://gemini.google.com/app".to_string()),
                    selector_present: None,
                    selector_gone: None,
                    text_contains: Some("FINAL_ANSWER".to_string()),
                    text_absent: None,
                    text_stable_secs: None,
                    url_contains: None,
                    url_changed_from: None,
                    js_condition: None,
                    wake_on_anomaly: true,
                    stall_timeout_secs: None,
                    poll_interval_ms: 250,
                }],
                timeout_secs: 15,
            },
            Arc::clone(&processes),
            Some(Arc::clone(&browsers)),
            None,
        )
        .expect("register browser anomaly watch");

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == task.watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected immediate BrowserAnomaly wakeup");
    assert_eq!(wakeup.reason, WakeupReason::BrowserAnomaly);
    assert!(
        wakeup
            .suggested_next_action
            .as_deref()
            .is_some_and(|s| s.contains("reload")),
        "expected reload recovery suggestion, got {:?}",
        wakeup.suggested_next_action
    );
    assert!(wakeup.build_wakeup_prompt().contains("browser_health"));

    // Now test the `browser_health` tool inspect -> self-healing reload recovery flow!
    let ctx = HermesToolContext::new(dir.path())
        .with_session("sess_browser_anomaly", 1)
        .with_browser_sessions(Arc::clone(&browsers))
        .with_watch_runtime(Arc::clone(&watch_rt));

    let inspect_res = execute_web_media_tool(
        "browser_health",
        json!({ "session_id": "browser_anomaly_1", "action": "inspect" }),
        &ctx,
    )
    .await;
    assert!(inspect_res.output.contains("renderer_crashed"));

    let recover_res = execute_web_media_tool(
        "browser_health",
        json!({ "session_id": "browser_anomaly_1", "action": "reload" }),
        &ctx,
    )
    .await;
    assert!(recover_res.success);
    assert!(
        recover_res.output.contains("healthy=true"),
        "expected healthy=true in output: {}",
        recover_res.output
    );
    assert_eq!(
        recover_res
            .structured
            .as_ref()
            .and_then(|v| v["health"]["healthy"].as_bool()),
        Some(true)
    );
}

#[tokio::test]
async fn test_browser_passive_text_stabilization_wakeup() {
    let processes = Arc::new(ProcessRegistry::new());
    let browsers = Arc::new(BrowserSessionRegistry::new());
    let backend = Arc::new(MockWatchBrowserBackend::new(
        "https://gemini.google.com/app",
        false,
        vec![
            "Thinking...".to_string(),
            "Here is the complete final answer.".to_string(),
            "Here is the complete final answer.".to_string(),
        ],
    ));
    browsers.register_active_backend("browser_stream_1", backend);

    let watch_rt = WatchRuntime::new();
    let mut events = watch_rt.subscribe();

    let (task, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(5005),
                bot_id: None,
                bound_agent_id: None,
                session_id: "sess_browser_stable".to_string(),
                title: "Wait for Gemini answer to finish streaming".to_string(),
                resume_goal: "Read stabilized reply and summarize".to_string(),
                targets: vec![WatchTarget::BrowserTab {
                    session_id: "browser_stream_1".to_string(),
                    url_hint: Some("https://gemini.google.com/app".to_string()),
                    selector_present: None,
                    selector_gone: None,
                    text_contains: None,
                    text_absent: None,
                    text_stable_secs: Some(1),
                    url_contains: None,
                    url_changed_from: None,
                    js_condition: None,
                    wake_on_anomaly: true,
                    stall_timeout_secs: None,
                    poll_interval_ms: 250,
                }],
                timeout_secs: 15,
            },
            processes,
            Some(browsers),
            None,
        )
        .expect("register browser stable watch");

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == task.watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected BrowserTextStabilized wakeup");
    assert_eq!(wakeup.reason, WakeupReason::BrowserTextStabilized);
    assert!(
        wakeup
            .build_wakeup_prompt()
            .contains("Here is the complete final answer.")
    );
}

#[tokio::test]
async fn test_sleep_and_watch_tool_suspends_hermes_turn_with_single_llm_call() {
    let dir = TempDir::new().expect("temp dir");
    let watch_file = dir.path().join("artifact_ready.txt");

    // Local mock OpenAI-compatible server that responds once with a `sleep_and_watch` tool call.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock llm");
    let addr = listener.local_addr().unwrap();
    let llm_hits = Arc::new(AtomicUsize::new(0));
    let llm_hits_bg = Arc::clone(&llm_hits);
    let watch_file_str = watch_file.to_string_lossy().to_string();

    std::thread::spawn(move || {
        for stream in listener.incoming().take(3) {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 16384];
            let _ = stream.read(&mut buf);
            llm_hits_bg.fetch_add(1, Ordering::SeqCst);

            let tool_args = json!({
                "label": "Wait for artifact_ready.txt",
                "resume_goal": "Inspect artifact_ready.txt and report contents",
                "targets": [{
                    "type": "file_path",
                    "path": watch_file_str,
                    "condition": { "mode": "exists" }
                }],
                "timeout_secs": 30
            })
            .to_string();

            let body = json!({
                "id": "chatcmpl-sleep-1",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_sleep_1",
                            "type": "function",
                            "function": {
                                "name": "sleep_and_watch",
                                "arguments": tool_args
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": { "prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70 }
            })
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let engine =
        HermesEngine::open(dir.path().join("hermes_data"), dir.path()).expect("open HermesEngine");
    let mut watch_rx = engine.subscribe_watch_events();

    let provider = ProviderConfig::openai_compatible(
        "mock_sleep",
        "Mock Sleep Provider",
        format!("http://{addr}/v1"),
        "mock-sleep-model",
        "sk-mock-sleep",
    );
    engine.providers().register_provider(provider);
    engine
        .providers()
        .set_active("mock_sleep", Some("mock-sleep-model"))
        .expect("set active mock provider");

    let mut req = HermesTurnRequest::new("Wait for artifact_ready.txt to be created.")
        .with_chat_bot(6006, "bot_sleep_1")
        .with_session("sess_sleep_turn");
    req.preset = Some(ToolsetPreset::Full);

    let (mut ev_rx, _handle) = engine
        .start_turn_stream_with_handle(req)
        .expect("start turn");

    let mut saw_sleeping = false;
    let mut saw_done = false;
    let mut watch_id = String::new();
    while let Some(ev) = ev_rx.recv().await {
        match ev {
            HermesEvent::TurnSleeping {
                watch_id: wid,
                label,
                ..
            } => {
                saw_sleeping = true;
                watch_id = wid;
                assert!(label.contains("artifact_ready.txt"));
            }
            HermesEvent::Done { .. } => {
                saw_done = true;
                break;
            }
            HermesEvent::Error { message, .. } => {
                panic!("unexpected Hermes turn error: {message}");
            }
            _ => {}
        }
    }

    assert!(saw_sleeping, "expected HermesEvent::TurnSleeping");
    assert!(saw_done, "expected HermesEvent::Done right after sleep");
    assert_eq!(
        llm_hits.load(Ordering::SeqCst),
        1,
        "Active Sleep must suspend immediately without burning a second LLM call"
    );

    // Trigger the watched file creation and verify reactive wakeup fires!
    std::fs::write(&watch_file, "artifact_payload_42").expect("write watched file");

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), watch_rx.recv()).await
        {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected FileChanged wakeup after creating watched file");
    assert_eq!(wakeup.reason, WakeupReason::FileChanged);
    assert_eq!(wakeup.chat_id, Some(6006));

    // Also verify `watch_list` core tool executes cleanly via HermesToolExecutor
    let ctx = HermesToolContext::new(dir.path())
        .with_session("sess_sleep_turn", 1)
        .with_watch_runtime(engine.watch_runtime());
    let list_res =
        HermesToolExecutor::execute("watch_list", json!({ "active_only": false }), &ctx).await;
    assert!(list_res.success);
    assert!(list_res.output.contains(&watch_id));
}

#[tokio::test]
async fn test_file_watch_condition_contains_and_manual_wake() {
    let dir = TempDir::new().expect("temp dir");
    let target_file = dir.path().join("job.log");
    std::fs::write(&target_file, "starting...\n").expect("init file");

    let processes = Arc::new(ProcessRegistry::new());
    let watch_rt = WatchRuntime::new();
    let mut events = watch_rt.subscribe();

    let (task, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(7007),
                bot_id: None,
                bound_agent_id: None,
                session_id: "sess_manual_wake".to_string(),
                title: "Watch job.log".to_string(),
                resume_goal: "Check job result".to_string(),
                targets: vec![WatchTarget::FilePath {
                    path: target_file.to_string_lossy().to_string(),
                    condition: FileWatchCondition::Contains {
                        needle: "NEVER_WRITTEN".to_string(),
                    },
                }],
                timeout_secs: 60,
            },
            processes,
            None,
            None,
        )
        .expect("register file watch");

    // User clicks "Wake Now"
    assert!(watch_rt.wake_now(&task.watch_id).expect("wake_now"));

    let mut woken = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
            if let WatchRuntimeEvent::TaskWoken(w) = ev {
                if w.watch_id == task.watch_id {
                    woken = Some(w);
                    break;
                }
            }
        }
    }
    let wakeup = woken.expect("expected ManualWake event");
    assert_eq!(wakeup.reason, WakeupReason::ManualWake);
}

#[tokio::test]
async fn cancel_watches_for_chat_and_cancel_all_sync_stop_background_watchers() {
    let processes = Arc::new(ProcessRegistry::new());
    let watch_rt = WatchRuntime::new();

    let (t_chat_a, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(8101),
                bot_id: Some(777001),
                bound_agent_id: None,
                session_id: "sess_a".to_string(),
                title: "Chat A timer".to_string(),
                resume_goal: "Resume A".to_string(),
                targets: vec![WatchTarget::Timer { delay_secs: 120 }],
                timeout_secs: 180,
            },
            Arc::clone(&processes),
            None,
            None,
        )
        .expect("register chat A watch");

    let (t_chat_b, _) = watch_rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(8102),
                bot_id: Some(777001),
                bound_agent_id: None,
                session_id: "sess_b".to_string(),
                title: "Chat B timer".to_string(),
                resume_goal: "Resume B".to_string(),
                targets: vec![WatchTarget::Timer { delay_secs: 120 }],
                timeout_secs: 180,
            },
            Arc::clone(&processes),
            None,
            None,
        )
        .expect("register chat B watch");

    let cancelled_a = watch_rt.cancel_watches_for_chat(8101, false).await;
    assert_eq!(cancelled_a, vec![t_chat_a.watch_id.clone()]);
    assert_eq!(
        watch_rt.get_task(&t_chat_a.watch_id).unwrap().status,
        WatchTaskStatus::Cancelled
    );
    assert!(watch_rt.get_task(&t_chat_b.watch_id).unwrap().is_active());

    let cancelled_all = watch_rt.cancel_all_watches_sync();
    assert_eq!(cancelled_all, vec![t_chat_b.watch_id.clone()]);
    assert_eq!(
        watch_rt.get_task(&t_chat_b.watch_id).unwrap().status,
        WatchTaskStatus::Cancelled
    );
    assert!(watch_rt.list_tasks(None, None, true).is_empty());
}

