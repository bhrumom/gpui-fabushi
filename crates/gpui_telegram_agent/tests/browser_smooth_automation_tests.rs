use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bot_browser::backend::{
    ActionOutcome, BrowserBackendKind, BrowserCookie, BrowserSessionBackend, CdpBrowserBackend,
    ChromeLaunchConfig, KeyInputEvent, NavigationResult, PointerInputEvent, discover_chrome_binary,
};
use bot_browser::types::{
    BotBrowserError, BrowserSnapshot, BrowserTransientEvent, NormalizedOrigin, SemanticLocator,
};
use gpui_telegram_agent::hermes::browser_session::BrowserSessionRegistry;
use gpui_telegram_agent::hermes::tools_terminal::ProcessRegistry;
use gpui_telegram_agent::hermes::toolsets::{
    HermesToolContext, HermesToolExecutor, ToolsetId, ToolsetPreset, ToolsetRegistry,
};
use gpui_telegram_agent::hermes::watch_runtime::{
    RegisterWatchRequest, WakeupReason, WatchRuntime, WatchRuntimeEvent, WatchTarget,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct TransientMockBackend {
    url: Mutex<String>,
    title: Mutex<String>,
    text: Mutex<String>,
    events: Mutex<Vec<BrowserTransientEvent>>,
    observe_ticks: AtomicUsize,
    inject_toast_on_tick: Option<(usize, BrowserTransientEvent)>,
}

impl TransientMockBackend {
    fn new(url: &str, initial_events: Vec<BrowserTransientEvent>) -> Self {
        Self {
            url: Mutex::new(url.to_string()),
            title: Mutex::new("税务申报表单".to_string()),
            text: Mutex::new("正常工资薪金所得 人员选择 陈春江 保存".to_string()),
            events: Mutex::new(initial_events),
            observe_ticks: AtomicUsize::new(0),
            inject_toast_on_tick: None,
        }
    }

    fn with_delayed_toast(mut self, tick: usize, event: BrowserTransientEvent) -> Self {
        self.inject_toast_on_tick = Some((tick, event));
        self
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
impl BrowserSessionBackend for TransientMockBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        *self.url.lock().unwrap() = url.to_string();
        let origin = NormalizedOrigin::parse(url)?.as_str().to_string();
        Ok(NavigationResult {
            url: url.to_string(),
            origin,
            title: self.title.lock().unwrap().clone(),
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
        Ok(self.url.lock().unwrap().clone())
    }
    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok(self.title.lock().unwrap().clone())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let tick = self.observe_ticks.fetch_add(1, Ordering::SeqCst);
        if let Some((target_tick, ref ev)) = self.inject_toast_on_tick {
            if tick == target_tick {
                self.events.lock().unwrap().push(ev.clone());
            }
        }
        let u = self.url.lock().unwrap().clone();
        let events = self.events.lock().unwrap().clone();
        let seq = events.iter().map(|e| e.seq).max().unwrap_or(0);
        Ok(BrowserSnapshot {
            url: u.clone(),
            origin: NormalizedOrigin::parse(&u)
                .map(|o| o.as_str().to_string())
                .unwrap_or(u),
            title: self.title.lock().unwrap().clone(),
            text_excerpt: self.text.lock().unwrap().clone(),
            transient_events: events,
            observer_seq: seq,
            ..Default::default()
        })
    }

    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(Value::Null)
    }

    async fn click_locator(&self, _locator: &SemanticLocator) -> Result<ActionOutcome, BotBrowserError> {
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
        Ok(Self::ok_outcome("wait_for"))
    }
    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(vec![137, 80, 78, 71])
    }
    async fn export_cookies(&self, _domain_filter: Option<&str>) -> Result<Vec<BrowserCookie>, BotBrowserError> {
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

#[test]
fn test_browser_toolset_registers_select_batch_eval_and_never_mentions_chrome() {
    let reg = ToolsetRegistry::from_preset(ToolsetPreset::Full);
    let specs = reg.active_specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    for expected in [
        "browser_select_option",
        "browser_batch",
        "browser_evaluate",
        "browser_navigate",
        "browser_click",
        "browser_type",
        "browser_wait_for",
    ] {
        assert!(
            names.contains(&expected),
            "expected '{expected}' to be registered in default active specs"
        );
    }
    for spec in specs.iter().filter(|s| s.toolset == ToolsetId::Browser) {
        assert!(
            !spec.description.to_ascii_lowercase().contains("chrome"),
            "Browser tool '{}' description must not mention 'chrome': {}",
            spec.name,
            spec.description
        );
    }
}

#[tokio::test]
async fn test_browser_evaluate_security_blocklist() {
    let dir = TempDir::new().unwrap();
    let reg = Arc::new(BrowserSessionRegistry::new());
    let backend = Arc::new(TransientMockBackend::new("https://example.com/form", vec![]));
    reg.register_active_backend("eval_tab", backend);
    let ctx = HermesToolContext::new(dir.path())
        .with_session("eval_tab", 1)
        .with_browser_sessions(reg);

    for blocked in [
        "document.cookie",
        "localStorage.getItem('token')",
        "sessionStorage.clear()",
        "window.indexedDB.databases()",
        "fetch('http://169.254.169.254/latest/meta-data/')",
        "document.querySelector('input[type=\"password\"]').value",
        "document.getElementById('password_field').value",
    ] {
        let res = HermesToolExecutor::execute(
            "browser_evaluate",
            json!({ "expression": blocked }),
            &ctx,
        )
        .await;
        assert!(
            !res.success,
            "expression '{blocked}' must be blocked, got success: {}",
            res.output
        );
    }
}

#[tokio::test]
async fn test_short_browser_sleep_and_watch_executes_inline_and_surfaces_recent_toast() {
    let dir = TempDir::new().unwrap();
    let reg = Arc::new(BrowserSessionRegistry::new());
    let watch_rt = WatchRuntime::new();

    // Case 1: Recent (<8s) transient error toast already present -> returns immediately without sleeping or suspending!
    let toast_backend = Arc::new(TransientMockBackend::new(
        "https://etax.example.com/salary",
        vec![BrowserTransientEvent {
            seq: 1,
            ts_ms: 1_700_000_000_000,
            age_ms: 1200,
            kind: "toast".to_string(),
            level: "error".to_string(),
            text: "该纳税人已填写正常工资薪金".to_string(),
            source: Some(".el-message.el-message--error".to_string()),
        }],
    ));
    reg.register_active_backend("etax_tab", toast_backend);

    let ctx = HermesToolContext::new(dir.path())
        .with_session("etax_tab", 1)
        .with_browser_sessions(Arc::clone(&reg))
        .with_watch_runtime(Arc::clone(&watch_rt));

    let res = HermesToolExecutor::execute(
        "sleep_and_watch",
        json!({
            "browser_session_id": "etax_tab",
            "timeout_secs": 10,
            "text_stable_secs": 7,
            "resume_goal": "Check whether save succeeded"
        }),
        &ctx,
    )
    .await;
    assert!(res.success, "expected ok inline response: {}", res.output);
    assert!(
        res.suspend_turn.is_none(),
        "must NOT suspend turn when recent error toast is already present"
    );
    assert!(
        res.output.contains("该纳税人已填写正常工资薪金"),
        "must immediately surface the transient error toast: {}",
        res.output
    );
    assert_eq!(
        watch_rt.list_tasks(None, Some("etax_tab"), true).len(),
        0,
        "must NOT spawn background watch card"
    );

    // Case 2: Clean tab with short timeout_secs=6 (<20s) and immediate text match -> runs inline without suspension
    let clean_backend = Arc::new(TransientMockBackend::new("https://etax.example.com/list", vec![]));
    reg.register_backend("short_tab", clean_backend);
    let res_short = HermesToolExecutor::execute(
        "sleep_and_watch",
        json!({
            "browser_session_id": "short_tab",
            "text_contains": "正常工资薪金所得",
            "timeout_secs": 6,
            "resume_goal": "Check form loaded"
        }),
        &ctx,
    )
    .await;
    assert!(res_short.success);
    assert!(
        res_short.suspend_turn.is_none(),
        "short (<20s) browser sleep_and_watch must complete inline without turn suspension"
    );
    assert!(res_short.output.contains("inline"));

    // Case 3: Genuine long watch (timeout_secs=60 >= 20) still suspends into zero-token Active Sleep
    let res_long = HermesToolExecutor::execute(
        "sleep_and_watch",
        json!({
            "browser_session_id": "short_tab",
            "text_contains": "视频生成完成",
            "timeout_secs": 60,
            "resume_goal": "Download generated video"
        }),
        &ctx,
    )
    .await;
    assert!(res_long.success);
    assert!(
        res_long.suspend_turn.is_some(),
        "long (>=20s) browser watch must still enter zero-token Active Sleep"
    );
    // Clean up watch task
    if let Some(wid) = res_long
        .structured
        .as_ref()
        .and_then(|v| v.get("watch_id"))
        .and_then(Value::as_str)
    {
        let _ = watch_rt.cancel_watch(wid, false).await;
    }
}

#[tokio::test]
async fn test_watch_runtime_wakes_immediately_on_transient_error_toast() {
    let reg = Arc::new(BrowserSessionRegistry::new());
    let delayed_toast = BrowserTransientEvent {
        seq: 7,
        ts_ms: 1_700_000_001_000,
        age_ms: 200,
        kind: "toast".to_string(),
        level: "error".to_string(),
        text: "该纳税人已填写正常工资薪金".to_string(),
        source: Some(".el-message.el-message--error".to_string()),
    };
    let backend = Arc::new(
        TransientMockBackend::new("https://etax.example.com/salary", vec![])
            .with_delayed_toast(1, delayed_toast),
    );
    reg.register_active_backend("watch_toast_tab", backend);

    let rt = WatchRuntime::new();
    let mut ev_rx = rt.subscribe();
    let processes = Arc::new(ProcessRegistry::new());

    let (_task, _suspend) = rt
        .register_watch(
            RegisterWatchRequest {
                chat_id: Some(100),
                bot_id: Some(1),
                bound_agent_id: None,
                session_id: "watch_toast_tab".to_string(),
                title: "等待保存结果".to_string(),
                resume_goal: "Inspect save result".to_string(),
                targets: vec![WatchTarget::BrowserTab {
                    session_id: "watch_toast_tab".to_string(),
                    url_hint: Some("https://etax.example.com/salary".to_string()),
                    selector_present: None,
                    selector_gone: None,
                    text_contains: Some("保存成功".to_string()),
                    text_absent: None,
                    text_stable_secs: Some(7),
                    url_contains: None,
                    url_changed_from: None,
                    js_condition: None,
                    wake_on_anomaly: true,
                    stall_timeout_secs: Some(30),
                    poll_interval_ms: 400,
                }],
                timeout_secs: 30,
            },
            processes,
            Some(reg),
            None,
        )
        .expect("register watch");

    let wakeup = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(WatchRuntimeEvent::TaskWoken(w)) = ev_rx.recv().await {
                return w;
            }
        }
    })
    .await
    .expect("watch must wake up quickly on transient error toast instead of hanging 30s");
    assert_eq!(wakeup.reason, WakeupReason::BrowserConditionMet);
    assert!(
        wakeup.summary.contains("该纳税人已填写正常工资薪金"),
        "wakeup summary must contain transient toast text, got: {}",
        wakeup.summary
    );
    let payload_str = wakeup.payload.to_string();
    assert!(payload_str.contains("该纳税人已填写正常工资薪金"));
}

async fn spawn_etax_simulation_server() -> (String, Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_bg = Arc::clone(&shutdown);

    let html = r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>正常工资薪金所得 - 电子税务局模拟</title>
<style>
  body { font-family: sans-serif; padding: 20px; }
  .el-select { position: relative; display: inline-block; width: 240px; }
  .el-input__inner { width: 220px; height: 32px; padding: 4px 8px; border: 1px solid #ccc; }
  .el-select-dropdown {
    display: none;
    position: fixed;
    left: 20px;
    top: 110px;
    width: 240px;
    background: #fff;
    border: 1px solid #ddd;
    z-index: 2000;
    list-style: none;
    padding: 4px 0;
    margin: 0;
  }
  .el-select-dropdown.open { display: block; }
  .el-select-dropdown__item { padding: 8px 12px; cursor: pointer; }
  .el-select-dropdown__item:hover { background: #f5f7fa; }
  .el-message {
    position: fixed;
    top: 20px;
    left: 50%;
    transform: translateX(-50%);
    padding: 10px 20px;
    border-radius: 4px;
    z-index: 9999;
    background: #fef0f0;
    color: #f56c6c;
    border: 1px solid #fde2e2;
  }
  .el-form-item__error { color: #f56c6c; font-size: 12px; }
</style>
</head>
<body>
  <h2>正常工资薪金所得 - 添加</h2>
  <div class="form-row">
    <label>*姓名</label>
    <div class="el-select" id="person-select-wrap">
      <input id="person_input" class="el-input__inner" type="text" readonly placeholder="请选择人员" value="" />
    </div>
  </div>
  <div class="form-row" style="margin-top:12px;">
    <label>本期收入</label>
    <input id="income_input" class="el-input__inner" type="text" value="0.00" />
  </div>
  <div class="form-row" style="margin-top:12px;">
    <label>减除费用</label>
    <input id="deduction_input" class="el-input__inner" type="text" value="0.00" />
  </div>
  <div class="form-row" style="margin-top:12px;">
    <label>所得项目</label>
    <select id="tax_type">
      <option value="salary">正常工资薪金</option>
      <option value="bonus">全年一次性奖金</option>
      <option value="labor">劳务报酬</option>
    </select>
  </div>
  <div class="form-row" style="margin-top:12px;">
    <input id="secret_pwd" type="password" value="TopSecretPwd999" />
  </div>
  <div id="inline-err" class="el-form-item__error" style="display:none;"></div>
  <div style="margin-top:16px;">
    <button id="save_btn" type="button">保存</button>
    <button id="delayed_err_btn" type="button">异步提交</button>
    <button id="extra_btn" type="button">下一步</button>
  </div>
  <div id="extra_clicked_flag" data-clicked="no"></div>

  <!-- Element UI 2.x body-portaled dropdown (NO role="option", NO tabindex) -->
  <div class="el-select-dropdown el-popper" id="person_dropdown">
    <ul class="el-scrollbar__view el-select-dropdown__list">
      <li class="el-select-dropdown__item"><span>陈春江</span></li>
      <li class="el-select-dropdown__item"><span>李明</span></li>
      <li class="el-select-dropdown__item"><span>王芳</span></li>
    </ul>
  </div>

  <script>
    const personInput = document.getElementById('person_input');
    const dropdown = document.getElementById('person_dropdown');
    personInput.addEventListener('click', () => {
      dropdown.classList.toggle('open');
    });
    document.querySelectorAll('#person_dropdown .el-select-dropdown__item').forEach((li) => {
      li.addEventListener('click', () => {
        personInput.value = li.textContent.trim();
        document.querySelectorAll('#person_dropdown .el-select-dropdown__item').forEach((x) => x.classList.remove('selected'));
        li.classList.add('selected');
        dropdown.classList.remove('open');
      });
    });

    function showToast(msg, durationMs) {
      const box = document.createElement('div');
      box.className = 'el-message el-message--error';
      box.innerHTML = '<p class="el-message__content"></p>';
      box.querySelector('p').textContent = msg;
      document.body.appendChild(box);
      setTimeout(() => { if (box.parentNode) box.parentNode.removeChild(box); }, durationMs || 1500);
    }

    document.getElementById('save_btn').addEventListener('click', () => {
      fetch('/api/save', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          person: personInput.value,
          income: document.getElementById('income_input').value
        })
      })
      .then((r) => r.json())
      .then((data) => {
        if (data.code !== 0) {
          showToast(data.msg, 1500);
        }
      });
    });

    document.getElementById('delayed_err_btn').addEventListener('click', () => {
      setTimeout(() => {
        showToast('申报校验失败：本期收入不能重复提交', 1200);
      }, 300);
    });

    document.getElementById('extra_btn').addEventListener('click', () => {
      document.getElementById('extra_clicked_flag').setAttribute('data-clicked', 'yes');
    });
  </script>
</body>
</html>"#;

    let handle = tokio::spawn(async move {
        while !shutdown_bg.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let html_resp = html.to_string();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.contains("/api/save") {
                    // Simulate realistic 150ms tax portal backend validation latency
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let body = r#"{"code":50001,"success":false,"msg":"该纳税人已填写正常工资薪金"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        html_resp.len(),
                        html_resp
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });

    (base_url, shutdown, handle)
}

#[tokio::test]
async fn test_real_headless_browser_etax_toast_dropdown_batch_wait_eval_e2e() {
    let Some(chrome_bin) = discover_chrome_binary() else {
        eprintln!("Skipping real headless browser E2E test: no Chromium/Chrome binary found");
        return;
    };

    let dir = TempDir::new().unwrap();
    let (base_url, shutdown, server_handle) = spawn_etax_simulation_server().await;

    let mut launch_cfg = ChromeLaunchConfig::new(dir.path().join("chrome_profile"));
    launch_cfg.binary_path = Some(chrome_bin);
    launch_cfg.headless = true;
    launch_cfg.extra_args.push("--no-sandbox".to_string());
    launch_cfg.extra_args.push("--disable-dev-shm-usage".to_string());

    let backend = match CdpBrowserBackend::launch_chrome(launch_cfg).await {
        Ok(b) => Arc::new(b),
        Err(e) => {
            shutdown.store(true, Ordering::Release);
            server_handle.abort();
            panic!("Failed launching real headless Chrome for E2E verification: {e}");
        }
    };

    let reg = Arc::new(BrowserSessionRegistry::new());
    let watch_rt = WatchRuntime::new();
    reg.register_active_backend("etax_live", Arc::clone(&backend) as Arc<dyn BrowserSessionBackend>);

    let ctx = HermesToolContext::new(dir.path())
        .with_session("etax_live", 1)
        .with_browser_sessions(Arc::clone(&reg))
        .with_watch_runtime(Arc::clone(&watch_rt));

    // 1. browser_navigate opens the page and returns inline compact snapshot with [readonly] + <select> options
    let nav = HermesToolExecutor::execute(
        "browser_navigate",
        json!({ "url": format!("{base_url}/") }),
        &ctx,
    )
    .await;
    assert!(nav.success, "navigate failed: {}", nav.output);
    assert!(
        nav.output.contains("[readonly]"),
        "inline snapshot after navigate must mark Element UI readonly input: {}",
        nav.output
    );
    assert!(
        nav.output.contains("全年一次性奖金"),
        "inline snapshot must list native <select> options: {}",
        nav.output
    );
    assert!(
        !nav.output.contains("TopSecretPwd999"),
        "password value must NEVER leak into snapshot: {}",
        nav.output
    );

    // 2. Typing into readonly Element UI input immediately produces a clear READONLY warning
    let bad_type = HermesToolExecutor::execute(
        "browser_type",
        json!({ "selector": "#person_input", "text": "陈春江" }),
        &ctx,
    )
    .await;
    assert!(bad_type.success, "type failed: {}", bad_type.output);
    assert!(
        bad_type.output.contains("READONLY") || bad_type.output.contains("browser_select_option"),
        "browser_type on readonly Element UI select must warn immediately: {}",
        bad_type.output
    );

    // 3. browser_select_option selects "陈春江" from Element UI .el-select-dropdown in ONE call!
    let sel_el = HermesToolExecutor::execute(
        "browser_select_option",
        json!({ "selector": "#person_input", "option": "陈春江" }),
        &ctx,
    )
    .await;
    assert!(sel_el.success, "select_option on Element UI failed: {}", sel_el.output);
    assert!(
        sel_el.output.contains("陈春江"),
        "select_option output must confirm selected option: {}",
        sel_el.output
    );

    // Verify native <select> also works in one call
    let sel_native = HermesToolExecutor::execute(
        "browser_select_option",
        json!({ "selector": "#tax_type", "option": "全年一次性奖金" }),
        &ctx,
    )
    .await;
    assert!(sel_native.success, "native select_option failed: {}", sel_native.output);

    // 4. browser_type into prefilled "0.00" input replaces it cleanly (NOT "0.0015000")
    let type_income = HermesToolExecutor::execute(
        "browser_type",
        json!({ "selector": "#income_input", "text": "15000" }),
        &ctx,
    )
    .await;
    assert!(type_income.success, "type income failed: {}", type_income.output);
    let eval_vals = HermesToolExecutor::execute(
        "browser_evaluate",
        json!({
            "expression": "({ person: document.getElementById('person_input').value, income: document.getElementById('income_input').value, taxType: document.getElementById('tax_type').value })"
        }),
        &ctx,
    )
    .await;
    assert!(eval_vals.success, "evaluate failed: {}", eval_vals.output);
    assert!(
        eval_vals.output.contains("陈春江")
            && eval_vals.output.contains("\"15000\"")
            && eval_vals.output.contains("bonus"),
        "verified form values mismatch: {}",
        eval_vals.output
    );
    assert!(
        !eval_vals.output.contains("0.0015000"),
        "existing 0.00 must be cleared cleanly before typing: {}",
        eval_vals.output
    );

    // 5. Clicking 保存 triggers 150ms AJAX + 1.5s auto-dismissing Element UI toast:
    //    browser_click MUST immediately capture & surface "该纳税人已填写正常工资薪金" in ONE call!
    let save_click = HermesToolExecutor::execute(
        "browser_click",
        json!({ "text_anchor": "保存" }),
        &ctx,
    )
    .await;
    assert!(save_click.success, "click save failed: {}", save_click.output);
    assert!(
        save_click.output.contains("该纳税人已填写正常工资薪金"),
        "browser_click MUST capture transient Element UI toast inline! Got:\n{}",
        save_click.output
    );

    // 6. Calling short sleep_and_watch immediately after that error toast MUST return the toast
    //    immediately WITHOUT sleeping or suspending the turn!
    let short_watch = HermesToolExecutor::execute(
        "sleep_and_watch",
        json!({
            "browser_session_id": "etax_live",
            "timeout_secs": 10,
            "text_stable_secs": 7,
            "resume_goal": "Check save result"
        }),
        &ctx,
    )
    .await;
    assert!(short_watch.success);
    assert!(short_watch.suspend_turn.is_none());
    assert!(
        short_watch.output.contains("该纳税人已填写正常工资薪金"),
        "sleep_and_watch must surface recent transient error toast immediately: {}",
        short_watch.output
    );

    // Wait 1.8s so the first toast completely disappears from the DOM, proving later tests capture FRESH toasts
    tokio::time::sleep(Duration::from_millis(1800)).await;

    // 7. browser_batch fills deduction, clicks 保存, and tries to click 下一步 ->
    //    MUST abort immediately on error toast BEFORE clicking 下一步!
    let batch = HermesToolExecutor::execute(
        "browser_batch",
        json!({
            "actions": [
                { "action": "type", "selector": "#deduction_input", "text": "5000" },
                { "action": "click", "selector": "#save_btn" },
                { "action": "click", "selector": "#extra_btn" }
            ],
            "stop_on_toast_error": true
        }),
        &ctx,
    )
    .await;
    assert!(batch.success, "batch failed: {}", batch.output);
    assert!(
        batch.output.contains("该纳税人已填写正常工资薪金"),
        "batch must capture transient error toast: {}",
        batch.output
    );
    let extra_clicked = HermesToolExecutor::execute(
        "browser_evaluate",
        json!({ "expression": "document.getElementById('extra_clicked_flag').getAttribute('data-clicked')" }),
        &ctx,
    )
    .await;
    assert!(
        extra_clicked.output.contains("no"),
        "batch with stop_on_toast_error=true must abort BEFORE clicking #extra_btn, got: {} | batch output: {}",
        extra_clicked.output,
        batch.output
    );

    // 8. browser_wait_for aborts early (< 2s instead of 8s timeout) when delayed error toast arrives!
    tokio::time::sleep(Duration::from_millis(1700)).await;
    let trigger = HermesToolExecutor::execute(
        "browser_click",
        json!({ "selector": "#delayed_err_btn", "include_snapshot": false }),
        &ctx,
    )
    .await;
    assert!(trigger.success);
    let wait_started = std::time::Instant::now();
    let wait_res = HermesToolExecutor::execute(
        "browser_wait_for",
        json!({
            "text_contains": "保存成功",
            "timeout_ms": 8000,
            "abort_on_toast_error": true
        }),
        &ctx,
    )
    .await;
    let wait_elapsed = wait_started.elapsed();
    assert!(
        wait_elapsed < Duration::from_secs(4),
        "browser_wait_for must abort early on toast error instead of waiting 8s (took {:?}): {}",
        wait_elapsed,
        wait_res.output
    );
    assert!(
        wait_res.output.contains("申报校验失败") || trigger.output.contains("申报校验失败"),
        "delayed toast error must be surfaced either on click settle or wait early abort: click={} | wait={}",
        trigger.output,
        wait_res.output
    );

    let _ = backend.close().await;
    shutdown.store(true, Ordering::Release);
    server_handle.abort();
}
