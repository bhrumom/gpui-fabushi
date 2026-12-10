use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message};

use bot_browser::cdp::CdpTransport;
use bot_browser::{
    BotBrowserError, BrowserBackendKind, BrowserSessionBackend, BrowserSnapshot,
    CdpBrowserBackend, ClickOptions, DomNodeSnapshot, FABUSHI_OBSERVER_BOOT_JS, FillOptions,
    LocalStorageMap, PointerButton, SelectChoice, SemanticLocator, SessionSandbox,
    SnapshotCaptureOptions, WaitElementState, build_readonly_proxy_eval_js,
    css_escape_identifier, fuse_ax_tree_with_snapshot, parse_cdp_ax_tree_for_session,
    parse_modifier_names, resolve_key_chord, url_matches_pattern, validate_navigation_dns_ips,
    validate_navigation_dns_ips_with_offline_opt_in, validate_readonly_eval_expression,
};

#[tokio::test]
async fn ws_cdp_event_driven_reader_tracks_dialogs_oopifs_popups_file_choosers_and_fast_fails() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/v3-events");

    let calls: Arc<Mutex<Vec<(String, Option<String>, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_srv = Arc::clone(&calls);
    let pong_seen = Arc::new(AtomicUsize::new(0));
    let pong_seen_srv = Arc::clone(&pong_seen);
    let (push_tx, mut push_rx) = tokio::sync::mpsc::channel::<Message>(32);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Some(push_msg) = push_rx.recv() => {
                    let _ = ws.send(push_msg).await;
                }
                next = ws.next() => {
                    match next {
                        Some(Ok(Message::Text(txt))) => {
                            let Ok(req) = serde_json::from_str::<Value>(&txt) else { continue; };
                            let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                            let sid = req.get("sessionId").and_then(Value::as_str).map(ToString::to_string);
                            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                            calls_srv.lock().push((method.to_string(), sid.clone(), params.clone()));
                            let result = match method {
                                "Page.getFrameTree" => json!({
                                    "frameTree": {
                                        "frame": {
                                            "id": "main_f",
                                            "loaderId": "loader_1",
                                            "url": "https://app.example.com/home"
                                        }
                                    }
                                }),
                                "Accessibility.getFullAXTree" => {
                                    if sid.as_deref() == Some("oopif_sess_1") {
                                        json!({
                                            "nodes": [
                                                { "nodeId": "1", "ignored": false, "role": { "value": "RootWebArea" }, "childIds": ["2"] },
                                                { "nodeId": "2", "ignored": false, "role": { "value": "button" }, "name": { "value": "Pay In Frame" }, "backendDOMNodeId": 55, "frameId": "oopif_frame_1" }
                                            ]
                                        })
                                    } else {
                                        json!({
                                            "nodes": [
                                                { "nodeId": "1", "ignored": false, "role": { "value": "RootWebArea" }, "childIds": ["2"] },
                                                { "nodeId": "2", "ignored": false, "role": { "value": "heading" }, "name": { "value": "Checkout" } }
                                            ]
                                        })
                                    }
                                }
                                "DOM.getFrameOwner" => json!({ "backendNodeId": 900 }),
                                "DOM.getContentQuads" => {
                                    if sid.as_deref() == Some("oopif_sess_1") {
                                        // Local coordinates inside OOPIF: (10..50, 20..40)
                                        json!({ "quads": [[10.0, 20.0, 50.0, 20.0, 50.0, 40.0, 10.0, 40.0]] })
                                    } else {
                                        // Main-frame iframe owner offset: (100, 200)
                                        json!({ "quads": [[100.0, 200.0, 500.0, 200.0, 500.0, 500.0, 100.0, 500.0]] })
                                    }
                                }
                                "DOM.describeNode" => {
                                    if params.get("backendNodeId").and_then(Value::as_i64) == Some(77) {
                                        json!({ "node": { "nodeName": "INPUT", "localName": "input", "attributes": ["type", "file"] } })
                                    } else {
                                        json!({ "node": { "nodeName": "BUTTON", "localName": "button", "attributes": ["role", "button"] } })
                                    }
                                }
                                "Runtime.evaluate" => {
                                    let expr = params.get("expression").and_then(Value::as_str).unwrap_or("");
                                    if expr.contains("interactive_elements") {
                                        json!({
                                            "result": {
                                                "value": serde_json::to_string(&json!({
                                                    "url": "https://app.example.com/home",
                                                    "origin": "https://app.example.com",
                                                    "title": "Checkout",
                                                    "text_excerpt": "Checkout",
                                                    "interactive_elements": [],
                                                    "redacted_field_count": 0,
                                                    "snapshot_rev": 1
                                                })).unwrap()
                                            }
                                        })
                                    } else if expr.contains("shouldScroll") {
                                        json!({ "result": { "value": serde_json::to_string(&json!({ "found": false })).unwrap() } })
                                    } else {
                                        json!({ "result": { "value": "alive" } })
                                    }
                                }
                                _ => json!({}),
                            };
                            let _ = ws.send(Message::Text(json!({ "id": id, "result": result }).to_string())).await;
                        }
                        Some(Ok(Message::Pong(_))) => {
                            pong_seen_srv.fetch_add(1, Ordering::SeqCst);
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        _ => {}
                    }
                }
            }
        }
    });

    let tmp = TempDir::new().unwrap();
    let sandbox = Arc::new(SessionSandbox::new(tmp.path(), "sess-ws-v3").unwrap());
    let staged = sandbox
        .stage_upload_bytes("invoice.pdf", b"%PDF-1.4 sample")
        .unwrap();

    let backend = CdpBrowserBackend::connect_cdp(
        BrowserBackendKind::ChromeCdp,
        ws_url,
        Duration::from_secs(5),
    )
    .with_offline_dns_resolution(true)
    .with_sandbox(Arc::clone(&sandbox));

    // 1. Initial command connects & sends Target.setAutoAttach + Page/Network/Log.enable.
    assert_eq!(backend.eval_js("1").await.unwrap(), json!("alive"));
    assert!(calls.lock().iter().any(|(m, _, _)| m == "Target.setAutoAttach"));
    assert!(calls.lock().iter().any(|(m, _, _)| m == "Page.enable"));
    assert!(calls.lock().iter().any(|(m, _, _)| m == "Network.enable"));
    assert!(calls.lock().iter().any(|(m, _, _)| m == "Log.enable"));

    // 2. Ping frame while idle is answered with Pong by the background reader!
    push_tx.send(Message::Ping(vec![1, 2, 3])).await.unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(pong_seen.load(Ordering::SeqCst), 1);

    // 3. Unsolicited OOPIF Target.attachedToTarget (web iframe admitted, chrome-extension:// excluded!).
    push_tx
        .send(Message::Text(
            json!({
                "method": "Target.attachedToTarget",
                "params": {
                    "sessionId": "oopif_sess_1",
                    "targetInfo": {
                        "targetId": "oopif_frame_1",
                        "type": "iframe",
                        "url": "https://pay.vendor.example/widget"
                    }
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    push_tx
        .send(Message::Text(
            json!({
                "method": "Target.attachedToTarget",
                "params": {
                    "sessionId": "ext_sess_blocked",
                    "targetInfo": {
                        "targetId": "ext_frame_1",
                        "type": "iframe",
                        "url": "chrome-extension://abcdefghijklmnop/injected.html"
                    }
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let oopifs = backend.bridge().list_oopif_sessions();
    assert_eq!(oopifs, vec![("oopif_frame_1".to_string(), "oopif_sess_1".to_string())]);

    // 4. Cross-OOPIF snapshot fetches AXTree for BOTH main & oopif_sess_1 and translates click coords!
    let snap = backend
        .snapshot_dom_with_options(&SnapshotCaptureOptions {
            include_ax_tree: true,
            ..SnapshotCaptureOptions::viewport()
        })
        .await
        .unwrap();
    let oopif_btn = snap
        .interactive_elements
        .iter()
        .find(|n| n.text == "Pay In Frame")
        .expect("OOPIF button surfaced from cross-session AXTree");
    assert_eq!(oopif_btn.session_id.as_deref(), Some("oopif_sess_1"));
    let click = backend
        .click_locator(&SemanticLocator::by_ref_id(&oopif_btn.ref_id))
        .await
        .expect("click OOPIF ref via session_id");
    // Main-frame owner offset (100, 200) + OOPIF local center (30, 30) = (130, 230)!
    assert_eq!(click.x, Some(130.0));
    assert_eq!(click.y, Some(230.0));

    // 5. Unsolicited Page.javascriptDialogOpening -> immediate DialogBlocked fast-fail (<1s)!
    push_tx
        .send(Message::Text(
            json!({
                "method": "Page.javascriptDialogOpening",
                "params": {
                    "type": "confirm",
                    "message": "Delete order?",
                    "url": "https://app.example.com/home"
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let dlg = backend.active_js_dialog().expect("active dialog tracked while idle");
    assert_eq!(dlg.dialog_type, "confirm");
    assert_eq!(dlg.summary(), "confirm: Delete order?");

    let t0 = Instant::now();
    let err = backend.eval_js("document.title").await.unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "dialog fast-fail must not wait for 5s timeout"
    );
    assert!(matches!(
        err,
        BotBrowserError::DialogBlocked { ref dialog_type, ref message }
            if dialog_type == "confirm" && message == "Delete order?"
    ));
    backend.handle_js_dialog(true, None).await.unwrap();
    assert!(backend.active_js_dialog().is_none());
    assert_eq!(backend.eval_js("document.title").await.unwrap(), json!("alive"));

    // 6. Unsolicited popup target -> wait_for_popup returns PopupEvent immediately.
    push_tx
        .send(Message::Text(
            json!({
                "method": "Target.targetCreated",
                "params": {
                    "targetInfo": {
                        "targetId": "popup_target_42",
                        "type": "page",
                        "url": "https://oauth.example.com/auth?token=secret_tok",
                        "title": "OAuth Login",
                        "openerId": "main_target"
                    }
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let popup = backend.wait_for_popup(1_000).await.unwrap();
    assert_eq!(popup.target_id, "popup_target_42");
    assert!(!popup.url.contains("secret_tok"));

    // 7. Unsolicited Page.fileChooserOpened from OOPIF -> set_file_chooser_files routes to oopif_sess_1!
    push_tx
        .send(Message::Text(
            json!({
                "method": "Page.fileChooserOpened",
                "sessionId": "oopif_sess_1",
                "params": {
                    "frameId": "oopif_frame_1",
                    "mode": "selectSingle",
                    "backendNodeId": 77
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let fc = backend.wait_for_file_chooser(1_000).await.unwrap();
    assert_eq!(fc.backend_node_id, Some(77));
    assert_eq!(fc.session_id.as_deref(), Some("oopif_sess_1"));
    backend
        .set_file_chooser_files(77, &[staged])
        .await
        .expect("set_file_chooser_files routed to OOPIF");
    assert!(calls.lock().iter().any(|(m, sid, p)| {
        m == "DOM.setFileInputFiles"
            && sid.as_deref() == Some("oopif_sess_1")
            && p.get("backendNodeId").and_then(Value::as_i64) == Some(77)
    }));

    let _ = shutdown_tx.send(());
}

#[test]
fn snapshot_v3_hierarchical_tree_css_escape_and_full_ax_uniqueness() {
    // 1. CSSOM identifier escaping for React 18 `:r0:` and digit-prefixed IDs.
    assert_eq!(css_escape_identifier(":r0:"), r"\:r0\:");
    assert_eq!(css_escape_identifier("123-item"), r"\31 23-item");
    assert_eq!(css_escape_identifier("continue-btn"), "continue-btn");

    // 2. Hierarchical AX tree with parent-child `childIds`, non-interactive text,
    //    single-grouped OOPIF iframe, and full-AX duplicate locator suppression.
    let main_ax = parse_cdp_ax_tree_for_session(
        &json!({
            "nodes": [
                { "nodeId": "1", "ignored": false, "role": { "value": "RootWebArea" }, "childIds": ["2"] },
                { "nodeId": "2", "ignored": false, "role": { "value": "main" }, "childIds": ["3", "4", "5", "6", "7"] },
                { "nodeId": "3", "ignored": false, "role": { "value": "heading" }, "name": { "value": "Billing" } },
                { "nodeId": "4", "ignored": false, "role": { "value": "StaticText" }, "name": { "value": "Total due: $49" } },
                { "nodeId": "5", "ignored": false, "role": { "value": "button" }, "name": { "value": "Save" }, "backendDOMNodeId": 10 },
                // Duplicate "Save" button off-screen (only in full AX tree, not viewport DOM slice!):
                { "nodeId": "6", "ignored": false, "role": { "value": "button" }, "name": { "value": "Save" }, "backendDOMNodeId": 11 },
                { "nodeId": "7", "ignored": false, "role": { "value": "textbox" }, "name": { "value": "Email" }, "backendDOMNodeId": 12 }
            ]
        }),
        Some("main"),
        None,
    );
    let oopif_ax = parse_cdp_ax_tree_for_session(
        &json!({
            "nodes": [
                { "nodeId": "1", "ignored": false, "role": { "value": "RootWebArea" }, "childIds": ["2", "3"] },
                { "nodeId": "2", "ignored": false, "role": { "value": "button" }, "name": { "value": "Apple Pay" }, "backendDOMNodeId": 21 },
                { "nodeId": "3", "ignored": false, "role": { "value": "button" }, "name": { "value": "Card Pay" }, "backendDOMNodeId": 22 }
            ]
        }),
        Some("pay_frame"),
        Some("oopif_sess_2"),
    );
    let mut all_ax = main_ax;
    all_ax.extend(oopif_ax);

    let mut snap = BrowserSnapshot {
        url: "https://shop.example.com/billing".into(),
        origin: "https://shop.example.com".into(),
        title: "Billing".into(),
        interactive_elements: vec![
            DomNodeSnapshot {
                ref_id: "el_1".into(),
                tag: "button".into(),
                role: Some("button".into()),
                text: "Save".into(),
                selector: "button:nth-of-type(1)".into(),
                backend_node_id: Some(10),
                in_viewport: true,
                ..Default::default()
            },
            DomNodeSnapshot {
                ref_id: "el_2".into(),
                tag: "input".into(),
                id: Some(":r0:".into()),
                role: Some("textbox".into()),
                aria_label: Some("Email".into()),
                selector: "input".into(),
                backend_node_id: Some(12),
                in_viewport: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    fuse_ax_tree_with_snapshot(&mut snap, &all_ax, Some("main"), true, true);

    // Off-screen duplicate "Save" in full AX tree must suppress non-unique `loc=role:button[name="Save"]`!
    assert_eq!(snap.interactive_elements[0].stable_locator, None);
    // React 18 ID `:r0:` must be CSS-escaped!
    assert_eq!(
        snap.interactive_elements[1].stable_locator.as_deref(),
        Some(r"loc=css:#\:r0\:")
    );

    let tree = snap.compact_tree.as_deref().expect("hierarchical compact tree");
    assert!(tree.contains("main\n"), "expected landmark hierarchy:\n{tree}");
    assert!(tree.contains("heading \"Billing\""), "expected heading:\n{tree}");
    assert!(tree.contains("text \"Total due: $49\""), "expected non-interactive text:\n{tree}");
    // Multiple OOPIF buttons must be grouped under ONE `iframe "pay_frame"` block!
    assert_eq!(
        tree.matches("iframe \"pay_frame\"").count(),
        1,
        "OOPIF controls must be grouped once under a single iframe node:\n{tree}"
    );
    assert!(tree.contains("Apple Pay") && tree.contains("Card Pay"));
}

#[test]
fn readonly_eval_v3_hardening_multiline_return_regex_templates_escapes_and_webidl_unwrap() {
    // 1. Multiline `\nreturn` works as statement block (not wrapped in `return ( ... );`).
    let multi = build_readonly_proxy_eval_js("const n = 2;\nreturn n * 3;").unwrap();
    assert!(multi.contains("const n = 2;\nreturn n * 3;"));
    assert!(!multi.contains("return (\nconst n = 2;"));

    // 2. IIFE remains an expression wrapped in `return (...)`.
    let iife = build_readonly_proxy_eval_js("(() => { return document.title; })()").unwrap();
    assert!(iife.contains("return (\n(() => { return document.title; })()\n);"));

    // 3. Regex literals with parens/quotes & nested template expressions pass balance check!
    validate_readonly_eval_expression(r#"/[)]/.test(")") && /foo'bar/.test("x")"#)
        .expect("regex with parens/quotes must pass delimiter check");
    validate_readonly_eval_expression(r#"`title=${document.title.replace(/['"`]/g, "")}`"#)
        .expect("nested template literal + regex must pass delimiter check");

    // 4. Constructor / prototype escapes (direct & obfuscated) are blocked statically AND at runtime!
    for escape in [
        r#"(() => {})["const"+"ructor"]("return this")()"#,
        r#"({})['\u0063onstructor']"#,
        "Object.getPrototypeOf(document)",
        "Reflect.construct(Function, ['return 1'])",
        "document.body.constructor",
    ] {
        assert!(
            validate_readonly_eval_expression(escape).is_err(),
            "expected escape to be blocked: {escape}"
        );
    }

    // 5. Generated proxy unwraps native WebIDL args (`proxyToRaw`, `safeGetComputedStyle`).
    assert!(multi.contains("proxyToRaw"));
    assert!(multi.contains("safeGetComputedStyle"));
    assert!(multi.contains("args.map(unwrapRaw)"));

    // 6. Observer no longer defines vestigial `state.pendingRequests`.
    assert!(!FABUSHI_OBSERVER_BOOT_JS.contains("state.pendingRequests"));
}

#[test]
fn extended_locators_url_patterns_and_control_or_meta_resolution() {
    // 1. Extended SemanticLocator parsing & helpers.
    let xp = SemanticLocator::from_stable_locator("xpath=//button[@data-ok='1'] >> nth=-1");
    assert_eq!(xp.xpath(), Some("//button[@data-ok='1']"));
    assert!(xp.to_css_candidates().is_empty());

    let role_sub =
        SemanticLocator::from_stable_locator(r#"loc=role:button[name*="Delete"] >> nth=1"#);
    assert_eq!(
        role_sub.css_selector.as_deref(),
        Some(r#"role:button[name*="Delete"] >> nth=1"#)
    );

    let has_txt = SemanticLocator::by_has_text(Some("div.card"), "Pro Plan").with_nth(0);
    assert!(
        has_txt
            .css_selector
            .as_deref()
            .unwrap()
            .contains(":has-text(\"Pro Plan\") >> nth=0")
    );

    let txt_is = SemanticLocator::from_stable_locator(r#"text="Save""#);
    assert_eq!(
        txt_is.css_selector.as_deref(),
        Some(r#":text-is("Save")"#)
    );

    // 2. URL pattern matching: exact, substring, glob `*`/`**`, and `regex:`.
    assert!(url_matches_pattern("https://app.example.com/orders/42", "https://app.example.com/orders/42").unwrap());
    assert!(!url_matches_pattern("https://app.example.com/orders/43", "https://app.example.com/orders/42").unwrap());
    assert!(url_matches_pattern("https://app.example.com/a/b/orders/42", "**/orders/*").unwrap());
    assert!(!url_matches_pattern("https://app.example.com/a/b/orders/42/edit", "**/orders/*").unwrap());
    assert!(url_matches_pattern("https://app.example.com/orders/42", "regex:/orders/\\d+$").unwrap());
    assert!(url_matches_pattern("https://app.example.com/orders/42", "/orders/42").unwrap());
    assert!(url_matches_pattern("https://app.example.com/orders/42", "regex:[unclosed").is_err());

    // 3. ControlOrMeta maps to Meta (4) on macOS, Control (2) on Linux/Windows.
    let expected_mod = if cfg!(target_os = "macos") { 4 } else { 2 };
    let expected_key = if cfg!(target_os = "macos") { "Meta" } else { "Control" };
    assert_eq!(
        parse_modifier_names(&["ControlOrMeta".into()]).unwrap(),
        expected_mod
    );
    let chord = resolve_key_chord("ControlOrMeta+a", 0).unwrap();
    assert_eq!(chord.modifiers, expected_mod);
    assert_eq!(chord.key, "a");
    let standalone = resolve_key_chord("ControlOrMeta", 0).unwrap();
    assert_eq!(standalone.key, expected_key);
}

#[tokio::test]
async fn v3_backend_controls_ambiguity_loader_invalidation_uploads_downloads_and_dns_fail_closed() {
    // 1. DNS validation is strictly fail-closed by default, opt-in per-call for offline tests
    //    (zero global state mutation so parallel tests never race).
    let dns_err = validate_navigation_dns_ips("https://nxdomain-test-fabushi.invalid/x", None)
        .await
        .expect_err("DNS failure must fail closed in production");
    assert!(matches!(
        dns_err,
        BotBrowserError::OriginDenied { ref code, .. } if code == "dns_resolution_failed"
    ));
    validate_navigation_dns_ips_with_offline_opt_in(
        "https://nxdomain-test-fabushi.invalid/x",
        None,
        true,
    )
    .await
    .expect("explicit offline DNS opt-in allows NXDOMAIN");

    // 2. Mock transport exercising AmbiguousLocator, loaderId invalidation, Shadow DOM objectId
    //    upload, drag-drop upload, ClickOptions, wait_for_function, localStorage, and wait_for_download.
    struct V3ControlMockTransport {
        loader_id: Mutex<String>,
        calls: Mutex<Vec<(String, Value)>>,
        fn_eval_count: AtomicUsize,
        ambiguous_next: Mutex<bool>,
    }

    #[async_trait]
    impl CdpTransport for V3ControlMockTransport {
        async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
            self.calls.lock().push((method.to_string(), params.clone()));
            match method {
                "Page.getFrameTree" => Ok(json!({
                    "frameTree": {
                        "frame": {
                            "id": "main",
                            "loaderId": self.loader_id.lock().clone(),
                            "url": "https://app.example.com/form"
                        }
                    }
                })),
                "Accessibility.getFullAXTree" => Ok(json!({
                    "nodes": [
                        { "nodeId": "1", "ignored": false, "role": { "value": "button" }, "name": { "value": "Go" }, "backendDOMNodeId": 501, "frameId": "main" }
                    ]
                })),
                "DOM.describeNode" => Ok(json!({
                    "node": {
                        "nodeName": "INPUT",
                        "localName": "input",
                        "backendNodeId": 606,
                        "attributes": ["type", "file"]
                    }
                })),
                "Runtime.evaluate" => {
                    if params.get("returnByValue").and_then(Value::as_bool) == Some(false) {
                        return Ok(json!({ "result": { "objectId": "obj-shadow-file-1" } }));
                    }
                    let expr = params.get("expression").and_then(Value::as_str).unwrap_or("");
                    if expr.contains("interactive_elements") {
                        return Ok(json!({
                            "result": {
                                "value": serde_json::to_string(&json!({
                                    "url": "https://app.example.com/form",
                                    "origin": "https://app.example.com",
                                    "title": "Form",
                                    "text_excerpt": "Form",
                                    "interactive_elements": [
                                        { "ref_id": "el_1", "tag": "button", "role": "button", "text": "Go", "selector": "#go", "in_viewport": true }
                                    ],
                                    "redacted_field_count": 0,
                                    "snapshot_rev": 1
                                })).unwrap()
                            }
                        }));
                    }
                    if expr.contains("shouldScroll") {
                        if *self.ambiguous_next.lock() {
                            return Ok(json!({
                                "result": {
                                    "value": serde_json::to_string(&json!({
                                        "found": false,
                                        "ambiguous": true,
                                        "match_count": 3,
                                        "samples": ["<button>Del 1</button>", "<button>Del 2</button>"]
                                    })).unwrap()
                                }
                            }));
                        }
                        return Ok(json!({
                            "result": {
                                "value": serde_json::to_string(&json!({
                                    "found": true,
                                    "visible": true,
                                    "strategy": "css_selector",
                                    "tag": "input",
                                    "input_type": "file",
                                    "is_sensitive": false,
                                    "selector": "input[type=\"file\"]",
                                    "rect": { "x": 100.0, "y": 50.0, "width": 80.0, "height": 30.0, "device_pixel_ratio": 1.0 },
                                    "center_x": 140.0,
                                    "center_y": 65.0,
                                    "hit_verified": true
                                })).unwrap()
                            }
                        }));
                    }
                    if expr.contains("selected_multi") {
                        return Ok(json!({
                            "result": {
                                "value": serde_json::to_string(&json!({
                                    "status": "selected_multi",
                                    "selected_labels": ["Red", "Blue"]
                                })).unwrap()
                            }
                        }));
                    }
                    if expr.contains("window.localStorage.setItem") {
                        return Ok(json!({ "result": { "value": 1 } }));
                    }
                    if expr.contains("window.localStorage.key") {
                        return Ok(json!({ "result": { "value": { "theme": "dark" } } }));
                    }
                    Ok(json!({ "result": { "value": true } }))
                }
                _ => Ok(json!({})),
            }
        }

        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://v3-controls".into())
        }

        async fn set_file_input_files_sandboxed(
            &self,
            backend_node_id: i64,
            verified_paths: &[PathBuf],
        ) -> Result<Value, BotBrowserError> {
            self.calls.lock().push((
                "set_file_input_files_sandboxed".to_string(),
                json!({ "backendNodeId": backend_node_id, "count": verified_paths.len() }),
            ));
            Ok(json!({}))
        }

        async fn host_drop_files_sandboxed(
            &self,
            x: f64,
            y: f64,
            verified_paths: &[PathBuf],
        ) -> Result<(), BotBrowserError> {
            self.calls.lock().push((
                "host_drop_files_sandboxed".to_string(),
                json!({ "x": x, "y": y, "count": verified_paths.len() }),
            ));
            Ok(())
        }

        async fn host_eval_in_isolated_world(
            &self,
            _world_name: &str,
            _expression: &str,
        ) -> Result<Value, BotBrowserError> {
            let n = self.fn_eval_count.fetch_add(1, Ordering::SeqCst);
            let val = if n == 0 { Value::Bool(false) } else { json!("ready") };
            Ok(json!({
                "result": { "value": serde_json::to_string(&json!({ "ok": true, "value": val })).unwrap() }
            }))
        }
    }

    let tmp = TempDir::new().unwrap();
    let sandbox = Arc::new(SessionSandbox::new(tmp.path(), "sess-v3-controls").unwrap());
    let staged = sandbox.stage_upload_bytes("doc.txt", b"hello").unwrap();

    let tr = Arc::new(V3ControlMockTransport {
        loader_id: Mutex::new("loader_A".into()),
        calls: Mutex::new(Vec::new()),
        fn_eval_count: AtomicUsize::new(0),
        ambiguous_next: Mutex::new(false),
    });
    let backend = CdpBrowserBackend::new_mock(tr.clone()).with_sandbox(Arc::clone(&sandbox));

    // A. Ambiguous locator fails closed with BotBrowserError::AmbiguousLocator!
    *tr.ambiguous_next.lock() = true;
    let amb_err = backend
        .click_locator(&SemanticLocator::from_css("button.del"))
        .await
        .unwrap_err();
    assert!(matches!(
        amb_err,
        BotBrowserError::AmbiguousLocator { match_count: 3, .. }
    ));
    *tr.ambiguous_next.lock() = false;

    // B. ClickOptions with button=Right, click_count=2, position offset.
    let right_click = backend
        .click_locator_with_options(
            &SemanticLocator::from_css("#box"),
            &ClickOptions::right_click().with_position(5.0, 7.0),
        )
        .await
        .unwrap();
    assert_eq!(right_click.x, Some(105.0));
    assert_eq!(right_click.y, Some(57.0));
    assert!(tr.calls.lock().iter().any(|(m, p)| {
        m == "Input.dispatchMouseEvent"
            && p.get("button").and_then(Value::as_str) == Some("right")
    }));
    // Middle click strictly rejected!
    assert!(matches!(
        backend
            .click_coords_with_options(
                10.0,
                10.0,
                &ClickOptions {
                    button: PointerButton::Middle,
                    ..Default::default()
                }
            )
            .await,
        Err(BotBrowserError::PermissionDenied(_))
    ));

    // C. Shadow DOM file upload resolves via objectId -> DOM.describeNode -> backendNodeId=606 (zero pierce: true!).
    let up = backend
        .upload_sandboxed_files(&SemanticLocator::from_css("input[type='file']"), &[staged.clone()])
        .await
        .unwrap();
    assert!(up.ok);
    assert!(tr.calls.lock().iter().any(|(m, p)| {
        m == "set_file_input_files_sandboxed"
            && p.get("backendNodeId").and_then(Value::as_i64) == Some(606)
    }));
    assert!(!tr.calls.lock().iter().any(|(_, p)| p.get("pierce").is_some()));

    // D. Drag-drop file upload uses host_drop_files_sandboxed at resolved center.
    let drop_res = backend
        .drop_sandboxed_files(&SemanticLocator::from_css("#dropzone"), &[staged])
        .await
        .unwrap();
    assert!(drop_res.ok);
    assert!(tr.calls.lock().iter().any(|(m, _)| m == "host_drop_files_sandboxed"));

    // E. select_options_multi & wait_for_function & wait_for_url_match & localStorage & fill_locator_with_options.
    let sel_res = backend
        .select_options_multi(
            &SemanticLocator::from_css("#colors"),
            &[SelectChoice::Value("r".into()), SelectChoice::Label("Blue".into())],
        )
        .await
        .unwrap();
    assert_eq!(sel_res.extracted_text.as_deref(), Some("Red, Blue"));

    let fn_res = backend
        .wait_for_function("document.title", 2_000, 25)
        .await
        .unwrap();
    assert_eq!(fn_res.value, json!("ready"));

    let matched_url = backend
        .wait_for_url_match("**/form", 1_000)
        .await
        .unwrap();
    assert_eq!(matched_url, "https://app.example.com/form");

    let mut storage = LocalStorageMap::new();
    let mut app_map = BTreeMap::new();
    app_map.insert("theme".into(), "dark".into());
    storage.insert("https://app.example.com".into(), app_map);
    let mut foreign_map = BTreeMap::new();
    foreign_map.insert("leak".into(), "no".into());
    storage.insert("https://evil.example.net".into(), foreign_map);
    assert_eq!(backend.import_local_storage(&storage).await.unwrap(), 1);
    let exported = backend.export_local_storage().await.unwrap();
    assert_eq!(
        exported
            .get("https://app.example.com")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("dark")
    );

    let state_attached = backend
        .wait_for_locator_state(
            &SemanticLocator::from_css("#box"),
            WaitElementState::Attached,
            500,
        )
        .await
        .unwrap();
    assert!(state_attached.ok);

    let fill_append = backend
        .fill_locator_with_options(
            &SemanticLocator::from_css("#box"),
            "more",
            &FillOptions {
                is_secret: false,
                clear_first: false,
            },
        )
        .await
        .unwrap();
    assert!(fill_append.ok);

    // F. wait_for_download returns verified SandboxDownloadRecord once file lands in downloads/.
    std::fs::write(sandbox.downloads_dir().join("report.csv"), b"a,b\n1,2\n").unwrap();
    let dl = backend.wait_for_download(1_000).await.unwrap();
    assert_eq!(dl.file_name, "report.csv");
    assert!(!dl.sha256.is_empty());

    // G. Same-URL reload changing CDP `loaderId` invalidates old refs in PageRefRegistry!
    let opts = SnapshotCaptureOptions {
        include_ax_tree: true,
        ..SnapshotCaptureOptions::viewport()
    };
    let s1 = backend.snapshot_dom_with_options(&opts).await.unwrap();
    assert_eq!(s1.interactive_elements[0].ref_id, "el_1");
    *tr.loader_id.lock() = "loader_B".into();
    let s2 = backend.snapshot_dom_with_options(&opts).await.unwrap();
    assert_ne!(
        s2.interactive_elements[0].ref_id, "el_1",
        "changed loaderId on same URL must invalidate old ref el_1 and mint fresh monotonic ref"
    );
    assert!(matches!(
        backend.click_locator(&SemanticLocator::by_ref_id("el_1")).await,
        Err(BotBrowserError::StaleRef { .. })
    ));
}
