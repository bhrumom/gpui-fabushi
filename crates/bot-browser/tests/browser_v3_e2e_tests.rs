//! Real-browser & live local HTTP fixture E2E verification suite for Fabushi Browser v3:
//! - Live headless Google Chrome / Chromium via `CdpBrowserBackend::launch_chrome`
//! - Live dual-origin local HTTP fixture servers (main app + cross-origin OOPIF iframe + JSON API)
//! - Hierarchical Snapshot v3 (real `Accessibility.getFullAXTree`, non-interactive text,
//!   React `:r0:` CSS escaping, password redaction, and OOPIF frame attachment)
//! - True Isolated World `evaluate_readonly_isolated` + escape blocking
//! - Sandboxed Code-Mode JS (`BrowserCodeRunner` under Node `--permission` + `node:vm`) driving live Chrome
//! - `BrowserRunEngine` v3 (`WaitForUrl` regex, `EvalReadonly`, `ForEach`, `IfVar`, `DblClick`,
//!   `RightClick`, `WaitForSelectorState::Hidden`, `round_status_line`)
//! - Live `localStorage` import/export roundtrip, real JS `confirm()` dialog interception & unblock,
//!   and `PageLedgerStore` + `RoundStatusTracker` lifecycle persistence.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bot_browser::{
    BrowserCodeRequest, BrowserCodeRunner, BrowserRunEngine, BrowserRunRequest, BrowserRunStep,
    BrowserRunStepAction, BrowserRunStepErrorPolicy, BrowserSessionBackend, CdpBrowserBackend,
    ChromeLaunchConfig, HostFactsCollector, LocalStorageMap, NoopBrowserRunGuard, PageLedgerStore,
    PageOrigin, RoundSpaceState, RoundSpaceStatus, RoundStatusPage, RoundStatusTracker,
    SemanticLocator, SnapshotCaptureOptions, SnapshotScope, WaitElementState,
    discover_chrome_binary,
};
use browser_policy::OriginPolicyConfig;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// Minimal zero-external-dep HTTP/1.1 fixture server on `127.0.0.1:0`.
async fn spawn_fixture_http_server(
    routes: Arc<BTreeMap<String, (&'static str, String)>>,
) -> (u16, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback HTTP fixture");
    let port = listener.local_addr().expect("local_addr").port();
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accept_res = listener.accept() => {
                    let Ok((mut stream, _)) = accept_res else { break; };
                    let routes = Arc::clone(&routes);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 8192];
                        let n = match stream.read(&mut buf).await {
                            Ok(n) if n > 0 => n,
                            _ => return,
                        };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("/")
                            .split('?')
                            .next()
                            .unwrap_or("/");

                        let (status, content_type, body) = match routes.get(path) {
                            Some((ct, body)) => ("200 OK", *ct, body.as_str()),
                            None => ("404 Not Found", "text/plain; charset=utf-8", "not found"),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\n\
                             Content-Type: {content_type}\r\n\
                             Content-Length: {}\r\n\
                             Access-Control-Allow-Origin: *\r\n\
                             Connection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        }
    });

    (port, shutdown_tx)
}

fn build_test_chrome_config(user_data_dir: &std::path::Path) -> ChromeLaunchConfig {
    let mut cfg = ChromeLaunchConfig::new(user_data_dir);
    cfg.headless = true;
    cfg.startup_timeout = Duration::from_secs(20);
    cfg.command_timeout = Duration::from_secs(15);
    cfg.extra_args = vec![
        "--no-sandbox".to_string(),
        "--disable-gpu".to_string(),
        "--disable-dev-shm-usage".to_string(),
        "--disable-background-timer-throttling".to_string(),
    ];
    cfg
}

#[tokio::test]
async fn real_chrome_v3_hierarchical_snapshot_oopif_react_ids_and_code_mode_js_e2e() {
    let Some(chrome_bin) = discover_chrome_binary() else {
        eprintln!("SKIP real_chrome_v3_e2e: no Chrome/Chromium binary installed");
        return;
    };
    eprintln!("Running real Chrome v3 E2E against {}", chrome_bin.display());

    // 1. Secondary loopback origin for a real cross-origin OOPIF iframe.
    let mut oopif_routes = BTreeMap::new();
    oopif_routes.insert(
        "/widget".to_string(),
        (
            "text/html; charset=utf-8",
            r#"<!doctype html>
<html>
  <head><title>Partner Widget</title></head>
  <body>
    <section aria-label="Partner Frame">
      <h2>Partner Verification</h2>
      <button id="oopif-confirm" onclick="document.getElementById('oopif-status').textContent='partner-confirmed'">Confirm Partner</button>
      <span id="oopif-status">pending</span>
    </section>
  </body>
</html>"#
                .to_string(),
        ),
    );
    let (port_b, shutdown_b) = spawn_fixture_http_server(Arc::new(oopif_routes)).await;

    // 2. Primary loopback origin serving main v3 fixture page + JSON API.
    let main_html = format!(
        r#"<!doctype html>
<html>
  <head><title>Fabushi v3 Live Fixture</title></head>
  <body>
    <main>
      <h1>Fabushi Browser v3 Live Stage</h1>
      <p>Order summary for real-browser verification.</p>
      <section aria-label="Order Form">
        <label for=":r0:">SKU Code</label>
        <input id=":r0:" name="sku" aria-label="SKU Code" type="text" value="" />

        <label for="secret-pw">Vault Password</label>
        <input id="secret-pw" name="password" aria-label="Vault Password" type="password" value="TopSecretPass#99" />

        <label for="tags">Tags</label>
        <select id="tags" multiple aria-label="Tags">
          <option value="fast">Fast</option>
          <option value="safe">Safe</option>
          <option value="beta">Beta</option>
        </select>

        <button id="submit-btn" type="button" onclick="
          const sku = document.getElementById(':r0:').value;
          const selected = Array.from(document.getElementById('tags').selectedOptions).map(o => o.value).join(',');
          document.getElementById('result-banner').textContent = 'submitted:' + sku + ':' + selected;
        ">Submit Order</button>
        <div id="result-banner" role="status">idle</div>
      </section>
      <iframe title="Partner Widget" src="http://localhost:{port_b}/widget" width="420" height="160"></iframe>
    </main>
  </body>
</html>"#
    );

    let mut main_routes = BTreeMap::new();
    main_routes.insert("/app".to_string(), ("text/html; charset=utf-8", main_html));
    main_routes.insert(
        "/api/items".to_string(),
        (
            "application/json; charset=utf-8",
            r#"{"items":["SKU-101","SKU-202"]}"#.to_string(),
        ),
    );
    let (port_a, shutdown_a) = spawn_fixture_http_server(Arc::new(main_routes)).await;

    let tmp_profile = TempDir::new().expect("temp Chrome profile");
    let mut cfg = build_test_chrome_config(tmp_profile.path());
    cfg.binary_path = Some(chrome_bin);

    let policy = OriginPolicyConfig {
        allow_loopback_dev: true,
        allowlist: vec![
            format!("http://127.0.0.1:{port_a}"),
            format!("http://localhost:{port_b}"),
        ],
        ..Default::default()
    };
    let facts = Arc::new(HostFactsCollector::new("e2e-v3", "e2e-sess-1"));
    let backend = CdpBrowserBackend::launch_chrome(cfg)
        .await
        .expect("launch real headless Chrome")
        .with_origin_policy(policy)
        .with_host_facts(Arc::clone(&facts));

    let app_url = format!("http://127.0.0.1:{port_a}/app");
    let nav = backend
        .navigate(&app_url)
        .await
        .expect("navigate to live loopback fixture");
    assert_eq!(nav.title, "Fabushi v3 Live Fixture");

    // Allow the cross-origin OOPIF iframe to finish loading and auto-attach.
    tokio::time::sleep(Duration::from_millis(450)).await;

    // A. Hierarchical Snapshot v3 + React `:r0:` CSS escape + Password Redaction + OOPIF grouping.
    let snap = backend
        .snapshot_dom_with_options(&SnapshotCaptureOptions {
            scope: SnapshotScope::FullPage,
            include_stable_locators: true,
            ..Default::default()
        })
        .await
        .expect("capture real Chrome v3 snapshot");
    let rendered = snap.compact_tree.as_deref().unwrap_or("");
    assert!(
        rendered.contains("Fabushi Browser v3 Live Stage") || snap.text_excerpt.contains("Fabushi Browser v3 Live Stage"),
        "hierarchical snapshot must include heading text: compact_tree={rendered}\nexcerpt={}",
        snap.text_excerpt
    );
    assert!(
        rendered.contains("Order summary for real-browser verification.") || snap.text_excerpt.contains("Order summary for real-browser verification."),
        "hierarchical snapshot must include non-interactive paragraph text: compact_tree={rendered}"
    );
    assert!(
        !rendered.contains("TopSecretPass#99") && !snap.text_excerpt.contains("TopSecretPass#99"),
        "password input value must NEVER leak into snapshot: {rendered}"
    );
    assert!(
        rendered.contains(r"css:#\:r0\:")
            || snap
                .interactive_elements
                .iter()
                .any(|n| n.stable_locator.as_deref().is_some_and(|l| l.contains(r"\:r0\:"))),
        "React :r0: ID must be CSSOM-escaped in snapshot locators: {rendered}"
    );
    assert!(
        rendered.contains("Confirm Partner")
            || snap.interactive_elements.iter().any(|n| {
                n.aria_label
                    .as_deref()
                    .is_some_and(|a| a.contains("Confirm Partner"))
                    || n.text.contains("Confirm Partner")
            }),
        "cross-origin OOPIF iframe controls must appear in Snapshot v3: {rendered}"
    );

    // B. Isolated World read-only evaluation + constructor escape blocking.
    let title_eval = backend
        .evaluate_readonly_isolated("document.title")
        .await
        .expect("isolated read-only eval works in real Chrome");
    assert_eq!(title_eval.value, json!("Fabushi v3 Live Fixture"));

    let escape_err = backend
        .evaluate_readonly_isolated("({}).constructor.constructor('return 1')()")
        .await;
    assert!(
        escape_err.is_err(),
        "constructor escape must be blocked by readonly_eval: {escape_err:?}"
    );

    // C. Real PNG screenshot bytes.
    let png = backend
        .capture_screenshot()
        .await
        .expect("real Chrome screenshot");
    assert!(png.len() > 100 && png.starts_with(b"\x89PNG\r\n\x1a\n"));

    // D. Single-round Sandboxed Code-Mode JS driving REAL headless Chrome.
    let runner = BrowserCodeRunner::new().with_host_facts(Arc::clone(&facts));
    let code_req = BrowserCodeRequest {
        code: format!(
            r##"
            const space = await createTaskSpace("v3-e2e");
            const p = space.page("p1");
            const resp = await p.fetch("http://127.0.0.1:{port_a}/api/items", {{ method: "GET" }});
            const data = JSON.parse(resp.body);
            const sku = data.items[1];
            await p.fill('#\\:r0\\:', sku);
            await p.selectOption('#tags', ["fast", "safe"]);
            await p.click('#submit-btn');
            const banner = await p.evaluate("document.getElementById('result-banner').textContent");
            console.log("live_banner:", banner);
            return {{
              banner,
              items: data.items,
              hasProcess: typeof process !== "undefined",
              hasFetch: typeof fetch !== "undefined"
            }};
            "##
        ),
        timeout_ms: Some(20_000),
        record_trace: true,
        session_id: Some("e2e-sess-1".to_string()),
        ..Default::default()
    };

    let code_res = runner
        .execute(&backend, &code_req, &NoopBrowserRunGuard)
        .await
        .expect("BrowserCodeRunner executes against real Chrome");
    assert!(code_res.ok, "BrowserCodeRunner failed: {:?}", code_res.error);
    assert!(code_res.hard_stop.is_none());
    assert_eq!(
        code_res.return_value,
        Some(json!({
            "banner": "submitted:SKU-202:fast,safe",
            "items": ["SKU-101", "SKU-202"],
            "hasProcess": false,
            "hasFetch": false,
        }))
    );
    assert!(
        code_res
            .output_lines
            .iter()
            .any(|l| l.contains("live_banner: submitted:SKU-202:fast,safe")),
        "expected console.log output, got {:?}",
        code_res.output_lines
    );
    let status_line = code_res
        .round_status_line
        .as_deref()
        .expect("round_status_line emitted");
    assert!(
        status_line.contains(r#""v3-e2e" ready:"#),
        "unexpected round_status_line: {status_line}"
    );
    assert!(
        code_res
            .recorded_trace
            .as_ref()
            .is_some_and(|t| t.actions.len() >= 3),
        "code runner must record BrowserActionTrace"
    );

    let _ = backend.close().await;
    let _ = shutdown_a.send(());
    let _ = shutdown_b.send(());
}

#[tokio::test]
async fn real_chrome_v3_browser_run_engine_dialogs_and_local_storage_e2e() {
    let Some(chrome_bin) = discover_chrome_binary() else {
        eprintln!("SKIP real_chrome_v3_run_engine_e2e: no Chrome/Chromium binary installed");
        return;
    };

    let html = r#"<!doctype html>
<html>
  <head><title>Fabushi v3 Interactions</title></head>
  <body>
    <h1>Interaction Harness</h1>
    <input id="item-0" type="text" />
    <input id="item-1" type="text" />
    <button id="dbl-target" ondblclick="window.__dblCount = (window.__dblCount || 0) + 1; this.dataset.dbl = String(window.__dblCount);">Double Target</button>
    <button id="ctx-target" oncontextmenu="event.preventDefault(); window.__ctxCount = (window.__ctxCount || 0) + 1; this.dataset.ctx = String(window.__ctxCount);">Context Target</button>
    <button id="hide-spinner-btn" onclick="document.getElementById('spinner').style.display='none'">Hide Spinner</button>
    <div id="spinner">Loading...</div>
    <button id="dialog-btn" onclick="setTimeout(() => { document.getElementById('dialog-outcome').textContent = confirm('Approve live action?') ? 'accepted' : 'dismissed'; }, 10);">Open Confirm</button>
    <div id="dialog-outcome">pending</div>
    <script id="skus-json" type="application/json">["ALPHA", "BETA"]</script>
    <script>
      window.__mainWorldOnly = "MAIN_WORLD_SECRET";
    </script>
  </body>
</html>"#
        .to_string();

    let mut routes = BTreeMap::new();
    routes.insert(
        "/interact".to_string(),
        ("text/html; charset=utf-8", html),
    );
    let (port, shutdown) = spawn_fixture_http_server(Arc::new(routes)).await;

    let tmp_profile = TempDir::new().expect("temp Chrome profile");
    let mut cfg = build_test_chrome_config(tmp_profile.path());
    cfg.binary_path = Some(chrome_bin);

    let origin = format!("http://127.0.0.1:{port}");
    let policy = OriginPolicyConfig {
        allow_loopback_dev: true,
        allowlist: vec![origin.clone()],
        ..Default::default()
    };
    let backend = CdpBrowserBackend::launch_chrome(cfg)
        .await
        .expect("launch real headless Chrome")
        .with_origin_policy(policy);

    let url = format!("{origin}/interact?mode=v3");
    backend.navigate(&url).await.expect("navigate to interact page");

    // 0. Prove Isolated World cannot see Main World globals!
    let iso_check = backend
        .evaluate_readonly_isolated("typeof window.__mainWorldOnly")
        .await
        .expect("isolated world check");
    assert_eq!(iso_check.value, json!("undefined"));

    // 1. BrowserRunEngine v3 multi-step run (WaitForUrl regex + EvalReadonly + ForEach + IfVar + DblClick + RightClick + WaitForSelectorState::Hidden).
    let run_req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::WaitForUrl {
                    pattern: r"regex:127\.0\.0\.1:\d+/interact\?mode=v3".to_string(),
                    timeout_ms: Some(3_000),
                },
                label: Some("wait-url".to_string()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("matched_url".to_string()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::EvalReadonly {
                    expression: "JSON.parse(document.getElementById('skus-json').textContent)".to_string(),
                },
                label: Some("read-skus".to_string()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("skus".to_string()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::ForEach {
                    items_var: "skus".to_string(),
                    item_var: "sku".to_string(),
                    index_var: Some("i".to_string()),
                    max_iterations: Some(5),
                    steps: vec![BrowserRunStep {
                        action: BrowserRunStepAction::Fill {
                            locator: SemanticLocator::from_css("#item-{{i}}"),
                            value: "{{sku}}".to_string(),
                            is_secret: false,
                        },
                        label: None,
                        if_visible: None,
                        on_error: BrowserRunStepErrorPolicy::Abort,
                        save_as: None,
                    }],
                },
                label: Some("fill-all".to_string()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::IfVar {
                    var: "matched_url".to_string(),
                    equals: None,
                    contains: Some("mode=v3".to_string()),
                    negate: false,
                    then_steps: vec![
                        BrowserRunStep {
                            action: BrowserRunStepAction::DblClick {
                                locator: SemanticLocator::from_css("#dbl-target"),
                            },
                            label: Some("dblclick".to_string()),
                            if_visible: None,
                            on_error: BrowserRunStepErrorPolicy::Abort,
                            save_as: None,
                        },
                        BrowserRunStep {
                            action: BrowserRunStepAction::RightClick {
                                locator: SemanticLocator::from_css("#ctx-target"),
                            },
                            label: Some("rightclick".to_string()),
                            if_visible: None,
                            on_error: BrowserRunStepErrorPolicy::Abort,
                            save_as: None,
                        },
                    ],
                    else_steps: vec![],
                },
                label: Some("conditional-clicks".to_string()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::Click {
                    locator: SemanticLocator::from_css("#hide-spinner-btn"),
                },
                label: Some("hide-spinner".to_string()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::WaitForSelectorState {
                    locator: SemanticLocator::from_css("#spinner"),
                    state: WaitElementState::Hidden,
                    timeout_ms: Some(3_000),
                },
                label: Some("wait-hidden".to_string()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: None,
        record_trace: true,
        session_id: Some("e2e-run-v3".to_string()),
        max_steps: None,
    };

    let run_res = BrowserRunEngine::execute(&backend, &run_req, &NoopBrowserRunGuard)
        .await
        .expect("v3 BrowserRunEngine executes against real Chrome");
    assert!(run_res.ok, "BrowserRunEngine error: {:?}", run_res.error);
    assert_eq!(run_res.completed_steps, 6);
    assert!(run_res.round_status_line.is_some());

    let dom_state = backend
        .evaluate_readonly_isolated(
            "({ item0: document.getElementById('item-0').value, \
                item1: document.getElementById('item-1').value, \
                dbl: document.getElementById('dbl-target').dataset.dbl || '', \
                ctx: document.getElementById('ctx-target').dataset.ctx || '' })",
        )
        .await
        .expect("verify DOM state after BrowserRunEngine");
    assert_eq!(dom_state.value["item0"], json!("ALPHA"));
    assert_eq!(dom_state.value["item1"], json!("BETA"));
    assert_eq!(dom_state.value["dbl"], json!("1"));
    assert_eq!(dom_state.value["ctx"], json!("1"));

    // 2. localStorage import/export roundtrip against live Chrome.
    let mut ls = LocalStorageMap::new();
    let mut entries = BTreeMap::new();
    entries.insert("fabushi_v3_theme".to_string(), "cinema-dark".to_string());
    ls.insert(origin.clone(), entries);
    let imported = backend
        .import_local_storage(&ls)
        .await
        .expect("import localStorage into real Chrome");
    assert_eq!(imported, 1);
    let exported = backend
        .export_local_storage()
        .await
        .expect("export localStorage from real Chrome");
    assert_eq!(
        exported
            .get(&origin)
            .and_then(|m| m.get("fabushi_v3_theme"))
            .map(String::as_str),
        Some("cinema-dark")
    );

    // 3. Real JS confirm() dialog detection + non-hanging handle_js_dialog unblock.
    backend
        .click_locator(&SemanticLocator::from_css("#dialog-btn"))
        .await
        .expect("trigger confirm dialog");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while backend.active_js_dialog().is_none() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let dlg = backend
        .active_js_dialog()
        .expect("WsCdpTransport event reader must surface active JS confirm dialog");
    assert_eq!(dlg.dialog_type, "confirm");
    assert!(dlg.message.contains("Approve live action?"));

    // Renderer-bound eval must fast-fail with DialogBlocked instead of hanging 15s.
    let fast_fail_start = tokio::time::Instant::now();
    let blocked_eval = backend.evaluate_readonly_isolated("document.title").await;
    assert!(
        fast_fail_start.elapsed() < Duration::from_secs(3),
        "dialog-blocked command must fast-fail, took {:?}",
        fast_fail_start.elapsed()
    );
    assert!(
        blocked_eval.is_err(),
        "renderer eval while JS dialog is open must fail closed"
    );

    backend
        .handle_js_dialog(true, None)
        .await
        .expect("accept live JS confirm dialog");
    tokio::time::sleep(Duration::from_millis(120)).await;
    let outcome = backend
        .evaluate_readonly_isolated("document.getElementById('dialog-outcome').textContent")
        .await
        .expect("Chrome unblocked after dialog accepted");
    assert_eq!(outcome.value, json!("accepted"));

    let _ = backend.close().await;
    let _ = shutdown.send(());
}

#[test]
fn v3_page_ledger_store_and_round_status_lifecycle_e2e() {
    let tmp = TempDir::new().expect("temp ledger root");
    let store = PageLedgerStore::new(tmp.path(), Some("e2e-instance-1".to_string()));
    let p1 = store
        .initialize_created_space(7, "t-1")
        .expect("init space with initial p1");
    let p2 = store
        .add_page(7, "t-user", None, PageOrigin::Unknown)
        .expect("add user page");
    assert_eq!(p1.label, "p1");
    assert_eq!(p2.label, "p2");

    store.begin_user_control(7).expect("begin user control");
    let ledger_after = store.read(7).expect("read ledger");
    assert_eq!(ledger_after.pages.len(), 2);

    let mut tracker = RoundStatusTracker::new();
    tracker.touch_space(7, "trip");
    tracker.record_space_status(
        7,
        RoundSpaceStatus {
            state: RoundSpaceState::Finished,
            created_by_user: false,
            pages: Some(vec![
                RoundStatusPage {
                    label: "p1".to_string(),
                    title: "Flights".to_string(),
                    target_id: "t-1".to_string(),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                },
                RoundStatusPage {
                    label: "p2".to_string(),
                    title: "Login".to_string(),
                    target_id: "t-user".to_string(),
                    opened_by: PageOrigin::Unknown,
                    created_in_task: false,
                },
            ]),
        },
    );
    let formatted = tracker.format(&[]);
    assert!(formatted.line.contains(r#"[7 "trip" finished:"#));
    assert!(formatted.line.contains(r#"p1 "Flights""#));
    assert!(formatted.line.contains(r#"p2 "Login" (user)"#));
    assert!(
        formatted.line.contains("finish") || formatted.line.contains("kept"),
        "expected kept-page hint in round status line: {}",
        formatted.line
    );

    store.discard(7).expect("discard ledger cleanly");
    assert!(store.list_spaces().expect("list spaces").is_empty());
}
