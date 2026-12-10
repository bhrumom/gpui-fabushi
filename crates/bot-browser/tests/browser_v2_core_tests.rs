use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;

use bot_browser::cdp::{CdpBridge, CdpTransport};
use bot_browser::{
    ActionReceipt, BotBrowserError, BrowserBackendKind, BrowserRunEngine, BrowserRunGuard,
    BrowserRunRequest, BrowserRunStep, BrowserRunStepAction, BrowserRunStepErrorPolicy,
    BrowserSessionBackend, BrowserSnapshot, CdpBrowserBackend, DomNodeSnapshot, FillOutcome,
    FrameProvenance, GuardDecision, HardStopKind, HardStopQuarantine, HardStopReceipt,
    NetworkInflightTracker, NoopBrowserRunGuard, PageLedgerStore, PageOrigin, PageRefRegistry,
    QuarantineOutput, ReconcileOptions, ScreenshotViewportMetrics, SemanticLocator,
    SnapshotCaptureOptions, SnapshotRefInput, SnapshotScope, TakeoverReason, ViewportScrollMetrics,
    build_in_page_fetch_js, build_install_trusted_click_probe_js,
    build_read_trusted_click_probe_js, build_readonly_proxy_eval_js,
    build_synthetic_paste_rich_text_js, classify_fill_outcome, compact_snapshot_tree,
    compute_css_pixel_screenshot_clip, evaluate_readonly_isolated_on_backend,
    format_viewport_overflow_hint, fuse_ax_tree_with_snapshot, is_excluded_inflight_resource_type,
    is_page_idle_without_target, normalize_public_ref_id, omit_invalid_snapshot_locators,
    parse_cdp_ax_tree, parse_ref_id_and_rev, plan_eased_wheel_steps, rewrite_snapshot_ref_ids,
    sanitize_readonly_eval_value, validate_candidate_stable_locators, validate_page_ref_state,
    validate_readonly_eval_expression,
};

#[test]
fn page_ref_registry_preserves_monotonic_ids_and_fails_closed_on_stale_refs() {
    let mut reg = PageRefRegistry::new();
    let doc1 = Some("https://app.example.com/form".to_string());
    let snap1 = vec![
        SnapshotRefInput {
            raw_ref_id: Some("el_1".into()),
            backend_node_id: 101,
            frame_id: Some("main".into()),
            session_id: None,
            frame_provenance: FrameProvenance::Page,
            document_id: doc1.clone(),
            role: Some("textbox".into()),
            name: Some("Email".into()),
            stable_locator: Some(r#"loc=css:#email"#.into()),
        },
        SnapshotRefInput {
            raw_ref_id: Some("el_2".into()),
            backend_node_id: 102,
            frame_id: Some("main".into()),
            session_id: None,
            frame_provenance: FrameProvenance::Page,
            document_id: doc1.clone(),
            role: Some("button".into()),
            name: Some("Submit".into()),
            stable_locator: Some(r#"loc=role:button[name="Submit"]"#.into()),
        },
    ];
    let (rev1, map1) = reg.replace("tab1", &snap1);
    assert_eq!(rev1, 1);
    assert_eq!(map1.get("el_1").map(String::as_str), Some("el_1"));
    assert_eq!(map1.get("el_2").map(String::as_str), Some("el_2"));

    // Second snapshot: node 102 stays (keeps el_2!), node 101 vanishes (el_1 retired), node 103 added (gets el_3).
    let snap2 = vec![
        SnapshotRefInput {
            raw_ref_id: Some("el_1".into()),
            backend_node_id: 102,
            frame_id: Some("main".into()),
            session_id: None,
            frame_provenance: FrameProvenance::Page,
            document_id: doc1.clone(),
            role: Some("button".into()),
            name: Some("Submit".into()),
            stable_locator: None,
        },
        SnapshotRefInput {
            raw_ref_id: Some("el_2".into()),
            backend_node_id: 103,
            frame_id: Some("main".into()),
            session_id: None,
            frame_provenance: FrameProvenance::Page,
            document_id: doc1.clone(),
            role: Some("link".into()),
            name: Some("Help".into()),
            stable_locator: None,
        },
    ];
    let (rev2, map2) = reg.replace("tab1", &snap2);
    assert_eq!(rev2, 2);
    assert_eq!(map2.get("el_1").map(String::as_str), Some("el_2"));
    assert_eq!(map2.get("el_2").map(String::as_str), Some("el_3"));
    assert!(reg.is_invalidated("tab1", "el_1"));

    // Stale retired ref fails closed with StaleRef.
    let err = reg.resolve_ref("tab1", "@e1").unwrap_err();
    assert!(matches!(
        err,
        BotBrowserError::StaleRef {
            ref ref_id,
            expected_rev: 1,
            current_rev: 2
        } if ref_id == "el_1"
    ));
    assert!(err.to_string().contains("Stale ref el_1 (snapshot rev 1 != 2)"));

    // Explicit @rev mismatch on still-active ref also fails closed.
    let rev_err = reg.resolve_ref("tab1", "el_2@rev=1").unwrap_err();
    assert!(matches!(
        rev_err,
        BotBrowserError::StaleRef {
            expected_rev: 1,
            current_rev: 2,
            ..
        }
    ));
    assert!(reg.resolve_ref("tab1", "el_2@rev=2").unwrap().is_some());

    // Subtree merge retains existing active refs while adding new monotonic el_4.
    let subtree = vec![SnapshotRefInput {
        raw_ref_id: Some("el_1".into()),
        backend_node_id: 104,
        frame_id: Some("child_f".into()),
        session_id: None,
        frame_provenance: FrameProvenance::Frame,
        document_id: Some("https://embed.example.com/frame".into()),
        role: Some("button".into()),
        name: Some("Frame OK".into()),
        stable_locator: None,
    }];
    let (rev3, map3) = reg.merge("tab1", &subtree);
    assert_eq!(rev3, 3);
    assert_eq!(map3.get("el_1").map(String::as_str), Some("el_4"));
    assert!(reg.get_active("tab1", "el_2").is_some());
    assert!(reg.get_active("tab1", "el_4").is_some());

    // Changing only child frame's document invalidates el_4 but keeps main-frame el_2 active!
    let mut frame_docs = HashMap::new();
    frame_docs.insert("main".into(), "https://app.example.com/form".into());
    frame_docs.insert("child_f".into(), "https://embed.example.com/frame-v2".into());
    reg.invalidate_changed_documents("tab1", &frame_docs);
    assert!(reg.get_active("tab1", "el_2").is_some());
    assert!(reg.is_invalidated("tab1", "el_4"));

    // Export + validate + restore round-trip.
    let exported = reg.export_state("tab1").expect("exported state");
    validate_page_ref_state(&exported).expect("valid exported state");
    let mut restored = PageRefRegistry::new();
    restored.restore("tab1", exported).expect("restore state");
    assert!(restored.is_invalidated("tab1", "el_4"));
    assert_eq!(normalize_public_ref_id("@e12@rev=4"), "el_12");
    assert_eq!(parse_ref_id_and_rev("@e12@rev=4"), ("el_12".into(), Some(4)));
}

#[test]
fn snapshot_v2_compaction_overflow_hints_and_ax_fusion_with_redaction() {
    let raw_tree = concat!(
        "root\n",
        "  container\n",
        "    container\n",
        "      button \"Submit [ref=fake]\" [ref=el_1, loc=unstable]\n",
        "  container\n",
        "    text \"   \u{200B}\u{00A0}  \"\n",
        "  container\n",
        "    link \"Docs\" [ref=el_2, loc=ambiguous]\n",
        "    iframe \"Checkout\"\n",
        "  canvas\n",
        "  svg_root \"Chart\"\n",
        "  image \"Logo\"\n",
        "  table\n"
    );
    let compacted = compact_snapshot_tree(raw_tree);
    assert!(compacted.contains("  button \"Submit [ref=fake]\" [ref=el_1]"));
    assert!(!compacted.contains("loc=unstable"));
    assert!(!compacted.contains("loc=ambiguous"));
    assert!(!compacted.contains("\u{200B}"));
    assert!(compacted.contains("  iframe \"Checkout\""));
    assert!(compacted.contains("  canvas"));
    assert!(compacted.contains("  svg_root \"Chart\""));
    assert!(compacted.contains("  image \"Logo\""));
    assert!(compacted.contains("  table"));

    // Quote-aware ref rewrite must NOT touch quoted `[ref=fake]`.
    let mut mapping = HashMap::new();
    mapping.insert("el_1".into(), "el_99".into());
    let rewritten = rewrite_snapshot_ref_ids(&compacted, &mapping);
    assert!(rewritten.contains("button \"Submit [ref=fake]\" [ref=el_99]"));

    // Quote-aware invalid locator stripping.
    let line = "root\n  button \"Save\" [ref=el_1, loc=css:.dup, disabled]\n";
    let mut invalid = HashMap::new();
    invalid.insert("el_1".into(), HashSet::from(["css:.dup".to_string()]));
    let stripped = omit_invalid_snapshot_locators(line, &invalid);
    assert!(stripped.contains("button \"Save\" [ref=el_1, disabled]"));

    // Viewport overflow hints.
    let below = format_viewport_overflow_hint(&ViewportScrollMetrics {
        viewport_height: 800.0,
        scroll_y: 0.0,
        page_height: 2400.0,
    })
    .expect("below hint");
    assert!(below.contains("more content below the viewport"));
    assert!(below.contains("scope=\"full_page\""));

    let both = format_viewport_overflow_hint(&ViewportScrollMetrics {
        viewport_height: 800.0,
        scroll_y: 400.0,
        page_height: 2400.0,
    })
    .expect("both hint");
    assert!(both.contains("above and below"));

    assert!(
        format_viewport_overflow_hint(&ViewportScrollMetrics {
            viewport_height: 800.0,
            scroll_y: 0.0,
            page_height: 800.5,
        })
        .is_none()
    );

    // Hybrid AXTree + DOM fusion: captures cross-origin OOPIF button & redacts AX password input.
    let ax_json = json!({
        "nodes": [
            {
                "nodeId": "1",
                "ignored": false,
                "role": { "value": "button" },
                "name": { "value": "Continue" },
                "backendDOMNodeId": 501,
                "frameId": "main"
            },
            {
                "nodeId": "2",
                "ignored": false,
                "role": { "value": "button" },
                "name": { "value": "OOPIF Pay Now" },
                "backendDOMNodeId": 777,
                "frameId": "oopif_frame_1"
            },
            {
                "nodeId": "3",
                "ignored": false,
                "role": { "value": "textbox" },
                "name": { "value": "Account Password" },
                "value": { "value": "super_secret_pw" },
                "backendDOMNodeId": 888,
                "frameId": "oopif_frame_1"
            }
        ]
    });
    let ax_nodes = parse_cdp_ax_tree(&ax_json);
    assert_eq!(ax_nodes.len(), 3);

    let mut snap = BrowserSnapshot {
        url: "https://shop.example.com/cart".into(),
        origin: "https://shop.example.com".into(),
        title: "Cart".into(),
        interactive_elements: vec![
            DomNodeSnapshot {
                ref_id: "el_1".into(),
                tag: "button".into(),
                role: Some("button".into()),
                text: "Continue".into(),
                selector: "#continue-btn".into(),
                id: Some("continue-btn".into()),
                in_viewport: true,
                ..Default::default()
            },
            // Two buttons sharing an identical non-unique candidate locator should have it cleared.
            DomNodeSnapshot {
                ref_id: "el_2".into(),
                tag: "button".into(),
                role: Some("button".into()),
                text: "Item".into(),
                selector: "button.item".into(),
                in_viewport: true,
                ..Default::default()
            },
            DomNodeSnapshot {
                ref_id: "el_3".into(),
                tag: "button".into(),
                role: Some("button".into()),
                text: "Item".into(),
                selector: "button.item".into(),
                in_viewport: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    fuse_ax_tree_with_snapshot(&mut snap, &ax_nodes, Some("main"), true, true);
    assert_eq!(snap.interactive_elements[0].backend_node_id, Some(501));
    assert_eq!(
        snap.interactive_elements[0].stable_locator.as_deref(),
        Some("loc=css:#continue-btn")
    );
    assert!(snap.interactive_elements[1].stable_locator.is_none());
    assert!(snap.interactive_elements[2].stable_locator.is_none());

    // OOPIF button added cleanly.
    let oopif_btn = snap
        .interactive_elements
        .iter()
        .find(|n| n.backend_node_id == Some(777))
        .expect("OOPIF button fused from AXTree");
    assert_eq!(oopif_btn.frame_id.as_deref(), Some("oopif_frame_1"));
    assert_eq!(oopif_btn.text, "OOPIF Pay Now");

    // Sensitive AX password node MUST be redacted!
    let pw_node = snap
        .interactive_elements
        .iter()
        .find(|n| n.backend_node_id == Some(888))
        .expect("sensitive AX node present as redacted placeholder");
    assert!(pw_node.is_password);
    assert_eq!(pw_node.text, "[REDACTED]");
    assert_eq!(pw_node.value.as_deref(), Some("[REDACTED]"));
    assert!(snap.redacted_field_count >= 1);
    assert!(
        snap.compact_tree
            .as_deref()
            .is_some_and(|t| t.contains("OOPIF Pay Now") && !t.contains("super_secret_pw"))
    );

    // Explicit validator strips unstable/ambiguous sentinels.
    let mut dup_nodes = vec![DomNodeSnapshot {
        ref_id: "el_1".into(),
        tag: "button".into(),
        stable_locator: Some("unstable".into()),
        ..Default::default()
    }];
    validate_candidate_stable_locators(&mut dup_nodes);
    assert!(dup_nodes[0].stable_locator.is_none());
}

#[test]
fn css_pixel_screenshot_clip_and_wheel_motion_and_network_inflight_tracker() {
    // 1. HiDPI 2x viewport clip uses scroll offsets and scale = 0.5.
    let clip_vp = compute_css_pixel_screenshot_clip(
        &ScreenshotViewportMetrics {
            dpr: 2.0,
            width: 1280.0,
            height: 800.0,
            scroll_x: 10.0,
            scroll_y: 250.0,
            page_width: 1280.0,
            page_height: 3200.0,
        },
        false,
    )
    .expect("2x viewport clip");
    assert_eq!(clip_vp["x"], 10.0);
    assert_eq!(clip_vp["y"], 250.0);
    assert_eq!(clip_vp["width"], 1280.0);
    assert_eq!(clip_vp["height"], 800.0);
    assert_eq!(clip_vp["scale"], 0.5);

    // Full-page clip anchors at (0, 0) with page dimensions.
    let clip_full = compute_css_pixel_screenshot_clip(
        &ScreenshotViewportMetrics {
            dpr: 2.0,
            width: 1280.0,
            height: 800.0,
            scroll_x: 10.0,
            scroll_y: 250.0,
            page_width: 1280.0,
            page_height: 3200.0,
        },
        true,
    )
    .expect("2x full-page clip");
    assert_eq!(clip_full["x"], 0.0);
    assert_eq!(clip_full["y"], 0.0);
    assert_eq!(clip_full["height"], 3200.0);
    assert_eq!(clip_full["scale"], 0.5);

    // 1x display needs no clip scaling.
    assert!(
        compute_css_pixel_screenshot_clip(
            &ScreenshotViewportMetrics {
                dpr: 1.0,
                width: 1280.0,
                height: 800.0,
                ..Default::default()
            },
            false
        )
        .is_none()
    );

    // 2. Smoothstep eased wheel planner.
    let small = plan_eased_wheel_steps(0.0, 90.0);
    assert_eq!(small.len(), 1);
    assert_eq!(small[0], (0.0, 90.0));

    let large = plan_eased_wheel_steps(0.0, 640.0);
    assert_eq!(large.len(), 8);
    let sum_y: f64 = large.iter().map(|(_, dy)| dy).sum();
    assert!((sum_y - 640.0).abs() < 1e-6);

    // 3. NetworkInflightTracker: tracks XHR/Fetch, ignores WebSocket/EventSource/Media/Ping/Prefetch, prunes >10s.
    assert!(is_excluded_inflight_resource_type(Some("WebSocket")));
    assert!(is_excluded_inflight_resource_type(Some("EventSource")));
    assert!(is_excluded_inflight_resource_type(Some("Media")));
    assert!(is_excluded_inflight_resource_type(Some("Ping")));
    assert!(is_excluded_inflight_resource_type(Some("Prefetch")));
    assert!(!is_excluded_inflight_resource_type(Some("Fetch")));

    let mut tracker = NetworkInflightTracker::new();
    tracker.ingest_cdp_event_at(
        "Network.requestWillBeSent",
        &json!({ "requestId": "req-1", "type": "Fetch" }),
        1_000,
    );
    tracker.ingest_cdp_event_at(
        "Network.requestWillBeSent",
        &json!({ "requestId": "ws-1", "type": "WebSocket" }),
        1_000,
    );
    tracker.ingest_cdp_event_at(
        "Network.requestWillBeSent",
        &json!({ "requestId": "req-2", "type": "XHR" }),
        2_000,
    );
    assert_eq!(tracker.inflight_count_at(2_500), 2);

    tracker.ingest_cdp_event_at(
        "Network.loadingFinished",
        &json!({ "requestId": "req-1" }),
        3_000,
    );
    assert_eq!(tracker.inflight_count_at(3_100), 1);

    // Stale > 10s request is pruned automatically.
    assert_eq!(tracker.inflight_count_at(12_500), 0);
}

#[test]
fn fill_outcome_five_state_classifier() {
    assert_eq!(
        classify_fill_outcome("old", "hello", "hello", true, "text"),
        FillOutcome::Exact
    );
    assert!(FillOutcome::Exact.is_accepted());

    assert_eq!(
        classify_fill_outcome("", "010", "10", true, "number"),
        FillOutcome::Equivalent
    );
    assert_eq!(
        classify_fill_outcome("", "4155551234", "(415) 555-1234", true, "tel"),
        FillOutcome::Equivalent
    );
    assert_eq!(
        classify_fill_outcome("", "１２３", "123", true, "text"),
        FillOutcome::Equivalent
    );
    assert!(FillOutcome::Equivalent.is_accepted());

    assert_eq!(
        classify_fill_outcome("", "alice", "ALICE", true, "text"),
        FillOutcome::Transformed
    );
    assert!(FillOutcome::Transformed.is_accepted());

    assert_eq!(
        classify_fill_outcome("old", "new", "oldnew", true, "text"),
        FillOutcome::Appended
    );
    assert!(!FillOutcome::Appended.is_accepted());

    assert_eq!(
        classify_fill_outcome("old", "new", "old", true, "text"),
        FillOutcome::Unchanged
    );
    assert!(!FillOutcome::Unchanged.is_accepted());
}

#[test]
fn page_ledger_store_immutable_versions_user_tab_protection_and_finish_plan() {
    let dir = TempDir::new().expect("tempdir");
    let store = PageLedgerStore::new(dir.path(), Some("host:4242".into()));

    let p1 = store
        .initialize_created_space(1, "target_a1")
        .expect("init space");
    assert_eq!(p1.label, "p1");
    assert_eq!(p1.opened_by, PageOrigin::Agent);

    let p2 = store
        .add_page(1, "target_a2", None, PageOrigin::Agent)
        .expect("add p2");
    assert_eq!(p2.label, "p2");

    // Persist PageRefState onto p1 and read back.
    let mut reg = PageRefRegistry::new();
    reg.replace(
        "target_a1",
        &[SnapshotRefInput {
            raw_ref_id: Some("el_1".into()),
            backend_node_id: 42,
            frame_id: Some("main".into()),
            session_id: None,
            frame_provenance: FrameProvenance::Page,
            document_id: Some("https://example.com".into()),
            role: Some("button".into()),
            name: Some("Go".into()),
            stable_locator: None,
        }],
    );
    let state = reg.export_state("target_a1").unwrap();
    store.set_page_refs(1, "p1", state.clone()).expect("save refs");
    assert_eq!(store.get_page(1, "p1").unwrap().refs, Some(state));

    // Closing p2 permanently retires label p2; next label is p3.
    store.close_page(1, "p2").expect("close p2");
    assert!(store.get_page(1, "p2").unwrap_err().to_string().contains("closed"));
    let p3 = store
        .add_page(1, "target_a3", None, PageOrigin::Agent)
        .expect("add p3");
    assert_eq!(p3.label, "p3");

    // User-control boundary protects tabs opened by user during takeover as Unknown (unmanaged).
    store.begin_user_control(1).expect("begin user control");
    let reconciled = store
        .reconcile(
            1,
            &[
                "target_a1".into(),
                "target_a3".into(),
                "user_tab_99".into(),
            ],
            ReconcileOptions {
                auto_adopt_new: true,
                after_user_control: false,
            },
        )
        .expect("reconcile after user control");
    assert!(!reconciled.user_control_pending);
    assert_eq!(
        reconciled.unmanaged_targets.get("user_tab_99"),
        Some(&PageOrigin::Unknown)
    );

    // Finish plan (keep_agent_tabs = false) closes ONLY agent tabs and preserves user_tab_99!
    let close_plan = reconciled.plan_finish(false);
    assert!(close_plan.close_targets.contains(&"target_a1".to_string()));
    assert!(close_plan.close_targets.contains(&"target_a3".to_string()));
    assert!(!close_plan.close_targets.contains(&"user_tab_99".to_string()));
    assert!(
        close_plan
            .preserved_user_targets
            .contains(&"user_tab_99".to_string())
    );

    // Finish plan (keep_agent_tabs = true) retains agent tabs cleanly.
    let keep_plan = reconciled.plan_finish(true);
    assert!(keep_plan.close_targets.is_empty());
    assert!(keep_plan.retain_targets.contains(&"target_a1".to_string()));

    // Verify immutable versioned file naming and 0600 permissions on Unix.
    let files: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert_eq!(files.len(), 1, "superseded versions cleaned up: {files:?}");
    assert!(files[0].starts_with("space-1@host-4242."));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(dir.path().join(&files[0])).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    // Retain for user preserves agent origin provenance across later claims.
    store
        .retain_for_user(1, &["target_a1".into()])
        .expect("retain_for_user");
    let retained = store.read(1).expect("read retained");
    assert!(!retained.initialized);
    assert_eq!(retained.retained_targets, vec!["target_a1".to_string()]);
    assert_eq!(
        retained.unmanaged_targets.get("target_a1"),
        Some(&PageOrigin::Agent)
    );
}

#[test]
fn readonly_eval_blocks_dangerous_primitives_uses_zero_new_function_and_redacts_secrets() {
    for blocked in [
        "document.cookie",
        "localStorage.getItem('x')",
        "sessionStorage.clear()",
        "indexedDB.open('db')",
        "fetch('https://evil.example')",
        "new XMLHttpRequest()",
        "new WebSocket('wss://evil.example')",
        "new Function('return 1')()",
        "eval('1+1')",
        "({}).constructor.constructor('return this')()",
        "document.__proto__",
        "navigator.clipboard.readText()",
        "(() => { return 'unclosed'",
    ] {
        assert!(
            validate_readonly_eval_expression(blocked).is_err(),
            "expected blocked expression: {blocked}"
        );
    }

    let wrapped =
        build_readonly_proxy_eval_js("document.title").expect("valid read-only expression");
    assert!(
        !wrapped.contains("new Function"),
        "must NEVER use new Function (CSP-safe isolated world)"
    );
    assert!(wrapped.contains("new Proxy("));
    assert!(wrapped.contains("read-only DOM proxy"));

    // Secret redaction & output truncation.
    let val = json!({
        "title": "Dashboard",
        "header": "Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature123456",
        "key": "sk-proj-abcdefghijklmnopqrstuvwxyz1234",
        "password": "my-secret-password",
        "url": "https://app.example.com/cb?code=oauth123&view=ok"
    });
    let sanitized = sanitize_readonly_eval_value(val, 4096);
    assert!(!sanitized.truncated);
    assert!(sanitized.redacted_count >= 4);
    assert!(!sanitized.text.contains("signature123456"));
    assert!(!sanitized.text.contains("sk-proj-"));
    assert!(!sanitized.text.contains("my-secret-password"));
    assert!(!sanitized.text.contains("oauth123"));
    assert!(sanitized.text.contains("view=ok"));

    let big = sanitize_readonly_eval_value(Value::String("a".repeat(2048)), 256);
    assert!(big.truncated);
    assert!(big.text.ends_with("...[truncated]"));
}

#[test]
fn hard_stop_quarantine_discards_buffered_logs_and_keeps_only_first_hard_stop() {
    let mut q = HardStopQuarantine::new();
    q.push_log("step[0] navigate: ok");
    q.push_log("step[1] click: ok");
    q.push_receipt(ActionReceipt {
        step_index: 0,
        action: "navigate".into(),
        ok: true,
        duration_ms: 12,
        url: Some("https://shop.example.com".into()),
        detail: None,
        saved_var: None,
        value: None,
        popups: Vec::new(),
        dialog: None,
        transient_events: Vec::new(),
    });

    q.mark_hard_stop(HardStopReceipt {
        code: "PAYMENT_CHECKOUT".into(),
        reason: HardStopKind::Takeover(TakeoverReason::Payment {
            origin: "https://shop.example.com".into(),
            signal: "card_input".into(),
        }),
        step_index: 2,
        step_name: "click".into(),
        guidance: "Payment step requires human confirmation.".into(),
        current_url: Some("https://shop.example.com/pay".into()),
    });
    // Later logs & duplicate hard stops are silently ignored.
    q.push_log("should never appear");
    q.mark_hard_stop(HardStopReceipt {
        code: "USER_CONTROL_ACTIVE".into(),
        reason: HardStopKind::UserControl {
            origin: String::new(),
            reason: "second".into(),
        },
        step_index: 3,
        step_name: "fill".into(),
        guidance: "second".into(),
        current_url: None,
    });

    assert!(q.is_hard_stopped());
    match q.into_output() {
        QuarantineOutput::HardStopped(hs) => {
            assert_eq!(hs.code, "PAYMENT_CHECKOUT");
            assert_eq!(hs.step_index, 2);
        }
        QuarantineOutput::Completed { .. } => panic!("expected HardStopped output"),
    }
}

/// Scriptable mock CDP transport exercising CdpBridge, CdpBrowserBackend, and BrowserRunEngine
/// end-to-end without launching a real browser binary.
struct V2MockTransport {
    real_transport: bool,
    current_url: Mutex<String>,
    calls: Mutex<Vec<(String, Value)>>,
    inflight_count: AtomicUsize,
    click_timeout_once: Mutex<bool>,
    probe_seen: bool,
    obstructed_dialog: Option<String>,
    fill_readbacks: Mutex<Vec<String>>,
    observer_idle: bool,
}

impl V2MockTransport {
    fn new(real_transport: bool) -> Self {
        Self {
            real_transport,
            current_url: Mutex::new("https://app.example.com/start".into()),
            calls: Mutex::new(Vec::new()),
            inflight_count: AtomicUsize::new(0),
            click_timeout_once: Mutex::new(false),
            probe_seen: false,
            obstructed_dialog: None,
            fill_readbacks: Mutex::new(Vec::new()),
            observer_idle: false,
        }
    }
}

#[async_trait]
impl CdpTransport for V2MockTransport {
    async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
        self.calls
            .lock()
            .push((method.to_string(), params.clone()));
        match method {
            "Page.getFrameTree" => {
                let url = self.current_url.lock().clone();
                Ok(json!({ "frameTree": { "frame": { "id": "main", "url": url } } }))
            }
            "Page.navigate" => {
                if let Some(u) = params.get("url").and_then(Value::as_str) {
                    *self.current_url.lock() = u.to_string();
                }
                Ok(json!({ "frameId": "main" }))
            }
            "Page.stopLoading"
            | "Page.handleJavaScriptDialog"
            | "Page.setInterceptFileChooserDialog"
            | "Input.insertText" => Ok(json!({})),
            "Input.dispatchMouseEvent" => {
                let mut timeout_flag = self.click_timeout_once.lock();
                if *timeout_flag && params.get("type").and_then(Value::as_str) == Some("mousePressed")
                {
                    *timeout_flag = false;
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "Input.dispatchMouseEvent".into(),
                        timeout_ms: 1000,
                    });
                }
                Ok(json!({}))
            }
            "Page.captureScreenshot" => {
                // Valid 1x1 PNG header + bytes encoded as base64.
                let png_1x1: &[u8] = &[
                    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49,
                    0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
                    0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44,
                    0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D,
                    0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42,
                    0x60, 0x82,
                ];
                Ok(json!({ "data": BASE64_STANDARD.encode(png_1x1) }))
            }
            "Accessibility.getFullAXTree" => Ok(json!({ "nodes": [] })),
            "Runtime.evaluate" => {
                let expr = params
                    .get("expression")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if expr.contains("devicePixelRatio") && expr.contains("page_height") && !expr.contains("interactive_elements") {
                    return Ok(json!({
                        "result": {
                            "value": {
                                "dpr": 2.0,
                                "width": 1280.0,
                                "height": 800.0,
                                "scroll_x": 0.0,
                                "scroll_y": 100.0,
                                "page_width": 1280.0,
                                "page_height": 2400.0
                            }
                        }
                    }));
                }
                if expr.contains("__fabushiClickProbes") && expr.contains("delete bag[id]") {
                    return Ok(json!({
                        "result": { "value": serde_json::to_string(&json!({ "seen": self.probe_seen })).unwrap() }
                    }));
                }
                if expr.contains("__fabushiClickProbes") {
                    return Ok(json!({ "result": { "value": true } }));
                }
                if expr.contains("needs_insert_text") && expr.contains("ClipboardEvent") {
                    return Ok(json!({
                        "result": { "value": serde_json::to_string(&json!({ "ok": true, "needs_insert_text": false })).unwrap() }
                    }));
                }
                if expr.contains("credentials: \"same-origin\"") {
                    return Ok(json!({
                        "result": {
                            "value": serde_json::to_string(&json!({
                                "status": 200,
                                "ok": true,
                                "url": "https://app.example.com/api/me?token=secret_tok",
                                "content_type": "application/json",
                                "headers": { "content-type": "application/json", "set-cookie": "sid=leak" },
                                "body": "ok sk-proj-secretkeyvalue1234567890",
                                "truncated": false
                            })).unwrap()
                        }
                    }));
                }
                if expr.contains("window.__fabushiLastResolved") && expr.contains("el.innerText") && !expr.contains("shouldScroll") {
                    let mut list = self.fill_readbacks.lock();
                    if !list.is_empty() {
                        let next = list.remove(0);
                        return Ok(json!({ "result": { "value": next } }));
                    }
                    return Ok(json!({ "result": { "value": Value::Null } }));
                }
                if expr.contains("interactive_elements") {
                    let url = self.current_url.lock().clone();
                    return Ok(json!({
                        "result": {
                            "value": serde_json::to_string(&json!({
                                "url": url,
                                "origin": "https://app.example.com",
                                "title": "Mock App",
                                "text_excerpt": "Hello",
                                "interactive_elements": [],
                                "redacted_field_count": 0,
                                "viewport": { "width": 1280.0, "height": 800.0, "device_pixel_ratio": 2.0 },
                                "snapshot_rev": 1,
                                "scroll_y": 0.0,
                                "page_height": 2000.0
                            })).unwrap()
                        }
                    }));
                }
                if expr.contains("shouldScroll") {
                    if expr.contains("missing-node") {
                        return Ok(json!({
                            "result": { "value": serde_json::to_string(&json!({ "found": false })).unwrap() }
                        }));
                    }
                    let is_pw = expr.contains("#password");
                    let hit_verified = self.obstructed_dialog.is_none();
                    return Ok(json!({
                        "result": {
                            "value": serde_json::to_string(&json!({
                                "found": true,
                                "strategy": "css_selector",
                                "tag": "input",
                                "input_type": if is_pw { "password" } else { "text" },
                                "is_sensitive": is_pw,
                                "selector": "#field",
                                "rect": { "x": 100.0, "y": 100.0, "width": 120.0, "height": 32.0, "device_pixel_ratio": 1.0 },
                                "center_x": 160.0,
                                "center_y": 116.0,
                                "hit_verified": hit_verified,
                                "obstructed_by": self.obstructed_dialog,
                                "current_value": if is_pw { Value::Null } else { json!("old") },
                                "text": "Hello World"
                            })).unwrap()
                        }
                    }));
                }
                if expr.contains("document.readyState") {
                    return Ok(json!({ "result": { "value": "complete" } }));
                }
                if expr.contains("document.title") {
                    return Ok(json!({ "result": { "value": "Mock App" } }));
                }
                Ok(json!({ "result": { "value": true } }))
            }
            _ => Ok(json!({})),
        }
    }

    async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
        Ok("ws://127.0.0.1:9222/devtools/page/v2mock".into())
    }

    fn is_real_browser_transport(&self) -> bool {
        self.real_transport
    }

    fn inflight_network_count(&self) -> usize {
        self.inflight_count.load(Ordering::Relaxed)
    }

    async fn host_eval_in_isolated_world(
        &self,
        _world_name: &str,
        expression: &str,
    ) -> Result<Value, BotBrowserError> {
        if expression.contains("read-only DOM proxy") {
            return Ok(json!({
                "result": {
                    "value": serde_json::to_string(&json!({
                        "ok": true,
                        "value": { "title": "Mock App", "token": "secret123" }
                    })).unwrap()
                }
            }));
        }
        if self.observer_idle {
            return Ok(json!({
                "result": {
                    "value": serde_json::to_string(&json!({
                        "url": self.current_url.lock().clone(),
                        "title": "Mock App",
                        "ready_state": "complete",
                        "pending_requests": 0,
                        "ms_since_mutation": 2000,
                        "observer_seq": 1,
                        "events": [],
                        "inline_errors": []
                    })).unwrap()
                }
            }));
        }
        Ok(json!({ "result": { "value": Value::Null } }))
    }
}

#[tokio::test]
async fn cdp_bridge_css_pixel_screenshot_and_reliable_click_fill_paste_fetch_eval() {
    // 1. Real transport 2x HiDPI screenshot sends `clip.scale = 0.5`.
    let real_tr = Arc::new(V2MockTransport::new(true));
    let bridge = CdpBridge::new(real_tr.clone());
    let png = bridge.capture_screenshot_png(false).await.expect("capture png");
    assert!(!png.is_empty());
    let shot_call = real_tr
        .calls
        .lock()
        .iter()
        .find(|(m, _)| m == "Page.captureScreenshot")
        .cloned()
        .expect("screenshot call");
    assert_eq!(shot_call.1["clip"]["scale"], 0.5);
    assert_eq!(shot_call.1["clip"]["y"], 100.0);

    // 2. Occluded-window timeout where trusted click probe reports `seen: true` does NOT double-click.
    let mut probe_tr = V2MockTransport::new(true);
    *probe_tr.click_timeout_once.lock() = true;
    probe_tr.probe_seen = true;
    let probe_tr = Arc::new(probe_tr);
    let backend = CdpBrowserBackend::from_transport(BrowserBackendKind::ChromeCdp, probe_tr.clone())
        .with_offline_dns_resolution(true);
    let click_out = backend
        .click_locator(&SemanticLocator::from_css("#btn"))
        .await
        .expect("trusted click probe confirms delivery without double-click");
    assert!(click_out.ok);
    let synthetic_clicks = probe_tr
        .calls
        .lock()
        .iter()
        .filter(|(m, p)| {
            m == "Runtime.evaluate"
                && p.get("expression")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.contains("return \"CLICKED\""))
        })
        .count();
    assert_eq!(synthetic_clicks, 0, "must NOT double-click when trusted click was seen");

    // 3. Modal dialog obstruction reports exact blocking dialog attribution.
    let mut modal_tr = V2MockTransport::new(false);
    modal_tr.obstructed_dialog = Some("dialog \"Cookie Preferences\"".into());
    let modal_backend = CdpBrowserBackend::new_mock(Arc::new(modal_tr));
    let modal_err = modal_backend
        .click_locator(&SemanticLocator::from_css("#behind"))
        .await
        .unwrap_err();
    assert!(
        modal_err.to_string().contains("Cookie Preferences"),
        "expected modal attribution, got: {modal_err}"
    );

    // 4. Verified fill retries ONCE on Unchanged, and skips readback completely for secrets!
    let fill_tr = V2MockTransport::new(false);
    *fill_tr.fill_readbacks.lock() = vec!["old".into(), "new-value".into()];
    let fill_tr = Arc::new(fill_tr);
    let fill_backend = CdpBrowserBackend::new_mock(fill_tr.clone());
    fill_backend
        .fill_locator(&SemanticLocator::from_css("#name"), "new-value", false)
        .await
        .expect("fill retries once after Unchanged");
    let inserts = fill_tr
        .calls
        .lock()
        .iter()
        .filter(|(m, _)| m == "Input.insertText")
        .count();
    assert_eq!(inserts, 2, "expected initial insert + 1 click-activation retry");

    // Secret fill must NEVER perform readback!
    let secret_tr = Arc::new(V2MockTransport::new(false));
    let secret_backend = CdpBrowserBackend::new_mock(secret_tr.clone());
    secret_backend
        .fill_locator(&SemanticLocator::from_css("#password"), "s3cr3t", true)
        .await
        .expect("secret fill succeeds");
    let readbacks = secret_tr
        .calls
        .lock()
        .iter()
        .filter(|(m, p)| {
            m == "Runtime.evaluate"
                && p.get("expression")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.contains("window.__fabushiLastResolved") && e.contains("el.innerText") && !e.contains("shouldScroll"))
        })
        .count();
    assert_eq!(readbacks, 0, "secret fill must NEVER read back DOM value");

    // 5. Synthetic paste_rich_text works with zero OS clipboard and refuses sensitive locators.
    assert!(
        fill_backend
            .paste_rich_text(&SemanticLocator::from_css("#password"), "abc", None)
            .await
            .is_err()
    );
    let paste_js = build_synthetic_paste_rich_text_js("hello", Some("<b>hello</b>")).unwrap();
    assert!(paste_js.contains("ClipboardEvent") && !paste_js.contains("navigator.clipboard"));
    assert!(
        fill_backend
            .paste_rich_text(&SemanticLocator::from_css("#editor"), "hello", Some("<b>hello</b>"))
            .await
            .unwrap()
            .ok
    );

    // 6. JS dialog, drag_coords, file chooser guard, stop_loading_and_probe, and policy-guarded page_fetch.
    assert!(fill_backend.handle_js_dialog(true, Some("yes")).await.unwrap().ok);
    assert!(fill_backend.drag_coords(10.0, 20.0, 80.0, 90.0).await.unwrap().ok);
    fill_backend
        .intercept_unexpected_file_chooser(true)
        .await
        .expect("file chooser guard");
    let recovery = fill_backend
        .stop_loading_and_probe()
        .await
        .expect("stop_loading_and_probe");
    assert!(recovery.stopped);
    assert_eq!(recovery.current_url, "https://app.example.com/start");

    // page_fetch blocks SSRF IMDS/loopback and restricted headers, and redacts response secrets/cookies.
    let ssrf_err = fill_backend
        .page_fetch("http://169.254.169.254/latest/meta-data/", "GET", &HashMap::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(ssrf_err, BotBrowserError::OriginDenied { .. }));

    let mut bad_headers = HashMap::new();
    bad_headers.insert("Cookie".into(), "a=b".into());
    assert!(
        fill_backend
            .page_fetch("https://app.example.com/api", "GET", &bad_headers, None)
            .await
            .is_err()
    );

    let fetch_js = build_in_page_fetch_js(
        "https://app.example.com/api",
        "GET",
        &HashMap::new(),
        None,
        65_536,
    )
    .unwrap();
    assert!(fetch_js.contains("redirect: \"manual\""));

    let resp = fill_backend
        .page_fetch("https://app.example.com/api/me", "GET", &HashMap::new(), None)
        .await
        .expect("allowed page_fetch");
    assert_eq!(resp.status, 200);
    assert!(!resp.url.contains("secret_tok"));
    assert!(!resp.headers.contains_key("set-cookie"));
    assert!(!resp.body.contains("sk-proj-"));

    // 7. Isolated-world read-only eval redacts secret keys in returned object.
    let eval_out = evaluate_readonly_isolated_on_backend(&fill_backend, "document.title")
        .await
        .expect("readonly eval");
    assert!(eval_out.redacted_count >= 1);
    assert!(!eval_out.text.contains("secret123"));

    // 8. Probe JS builders & idle fast-fail helper.
    let install_js = build_install_trusted_click_probe_js("p1", 10.0, 20.0, 5000);
    assert!(install_js.contains("event.isTrusted === true"));
    let read_js = build_read_trusted_click_probe_js("p1");
    assert!(read_js.contains("delete bag[id]"));

    let mut idle_tr = V2MockTransport::new(false);
    idle_tr.observer_idle = true;
    let idle_tr = Arc::new(idle_tr);
    let idle_backend = CdpBrowserBackend::new_mock(idle_tr.clone());
    assert!(is_page_idle_without_target(&idle_backend, 1_200).await);
    idle_tr.inflight_count.store(1, Ordering::Relaxed);
    assert!(!is_page_idle_without_target(&idle_backend, 1_200).await);
}

struct PaymentHardStopGuard;

#[async_trait]
impl BrowserRunGuard for PaymentHardStopGuard {
    async fn before_step(
        &self,
        step_index: usize,
        step: &BrowserRunStep,
        _is_mutating: bool,
    ) -> Result<GuardDecision, BotBrowserError> {
        if step_index == 1 {
            return Ok(GuardDecision::HardStop(HardStopReceipt {
                code: "PAYMENT_CHECKOUT".into(),
                reason: HardStopKind::Takeover(TakeoverReason::Payment {
                    origin: "https://app.example.com".into(),
                    signal: "checkout_submit".into(),
                }),
                step_index,
                step_name: step.action.action_name().into(),
                guidance: "Payment checkout requires explicit user confirmation.".into(),
                current_url: Some("https://app.example.com/checkout".into()),
            }));
        }
        Ok(GuardDecision::Allow)
    }
}

#[tokio::test]
async fn browser_run_engine_executes_multi_step_workflow_and_quarantines_hard_stops() {
    let tr = Arc::new(V2MockTransport::new(false));
    let backend = CdpBrowserBackend::new_mock(tr);

    // 1. Happy multi-step workflow with variable capture, conditional skip, and trace recording.
    let req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::Navigate {
                    url: "https://app.example.com/orders".into(),
                },
                label: Some("Open orders".into()),
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::ExtractText {
                    locator: SemanticLocator::from_css("#greeting"),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: Some("greeting".into()),
            },
            BrowserRunStep {
                action: BrowserRunStepAction::AssertText {
                    locator: SemanticLocator::from_css("#greeting"),
                    expected: "{{greeting}}".into(),
                    exact: true,
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::Click {
                    locator: SemanticLocator::from_css("#optional-banner"),
                },
                label: None,
                if_visible: Some(SemanticLocator::from_css("#missing-node")),
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: Some(SnapshotCaptureOptions::viewport()),
        record_trace: true,
        session_id: Some("sess-v2".into()),
        max_steps: None,
    };

    let result = BrowserRunEngine::execute(&backend, &req, &NoopBrowserRunGuard)
        .await
        .expect("workflow executes cleanly");
    assert!(result.ok);
    assert_eq!(result.completed_steps, 4);
    assert!(result.hard_stop.is_none());
    assert_eq!(result.receipts.len(), 4);
    assert_eq!(
        result.receipts[3].detail.as_deref(),
        Some("skipped_if_visible")
    );
    assert_eq!(
        result.variables.get("greeting"),
        Some(&Value::String("Hello World".into()))
    );
    assert!(result.final_snapshot.is_some());
    assert!(
        result
            .recorded_trace
            .as_ref()
            .is_some_and(|t| t.actions.len() == 3)
    );

    // 2. Hard-stop guard mid-workflow discards prior logs/receipts/trace and returns ONLY hard_stop!
    let hs_req = BrowserRunRequest {
        steps: vec![
            BrowserRunStep {
                action: BrowserRunStepAction::Navigate {
                    url: "https://app.example.com/checkout".into(),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::Click {
                    locator: SemanticLocator::from_css("#pay-now"),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
            BrowserRunStep {
                action: BrowserRunStepAction::Snapshot {
                    options: SnapshotCaptureOptions::viewport(),
                },
                label: None,
                if_visible: None,
                on_error: BrowserRunStepErrorPolicy::Abort,
                save_as: None,
            },
        ],
        final_snapshot: Some(SnapshotCaptureOptions::viewport()),
        record_trace: true,
        session_id: Some("sess-hs".into()),
        max_steps: None,
    };

    let hs_result = BrowserRunEngine::execute(&backend, &hs_req, &PaymentHardStopGuard)
        .await
        .expect("hard-stop returns structured quarantine result");
    assert!(!hs_result.ok);
    assert_eq!(hs_result.completed_steps, 1);
    assert!(hs_result.receipts.is_empty(), "buffered receipts must be discarded");
    assert!(hs_result.logs.is_empty(), "buffered logs must be discarded");
    assert!(hs_result.variables.is_empty(), "variables must be discarded");
    assert!(hs_result.final_snapshot.is_none());
    assert!(hs_result.recorded_trace.is_none());
    let hs = hs_result.hard_stop.expect("hard stop receipt");
    assert_eq!(hs.code, "PAYMENT_CHECKOUT");
    assert_eq!(hs.step_index, 1);

    // 3. SnapshotScope loose parser.
    assert_eq!(
        SnapshotScope::from_str_loose(Some("full_page"), None),
        SnapshotScope::FullPage
    );
    assert_eq!(
        SnapshotScope::from_str_loose(Some("subtree"), Some("el_5")),
        SnapshotScope::Subtree {
            root_ref: "el_5".into()
        }
    );
}

#[test]
fn canonical_key_chord_resolver_handles_aliases_modifiers_punctuation_and_unicode() {
    use bot_browser::{
        format_key_chord_with_modifiers, parse_modifier_names, resolve_key_chord,
    };

    // Case-insensitive Enter aliases & whitespace control literals.
    for raw in ["Enter", "enter", "ENTER", "Return", "return", "\r", "\n", "\r\n"] {
        let spec = resolve_key_chord(raw, 0).unwrap_or_else(|e| panic!("failed {raw:?}: {e}"));
        assert_eq!(spec.key, "Enter");
        assert_eq!(spec.code, "Enter");
        assert_eq!(spec.text.as_deref(), Some("\r"));
        assert_eq!(spec.unmodified_text.as_deref(), Some("\r"));
        assert_eq!(spec.windows_virtual_key_code, Some(13));
        assert_eq!(spec.mac_key_code, Some(36));
        assert!(spec.is_enter);
        assert!(!spec.needs_insert_text);
    }

    let numpad = resolve_key_chord("NumpadEnter", 0).unwrap();
    assert_eq!(numpad.key, "Enter");
    assert_eq!(numpad.code, "NumpadEnter");
    assert_eq!(numpad.mac_key_code, Some(76));
    assert!(numpad.is_enter);

    let tab = resolve_key_chord("\t", 0).unwrap();
    assert_eq!(tab.key, "Tab");
    assert_eq!(tab.windows_virtual_key_code, Some(9));
    assert_eq!(tab.mac_key_code, Some(48));

    let esc = resolve_key_chord("esc", 0).unwrap();
    assert_eq!(esc.key, "Escape");
    assert_eq!(esc.windows_virtual_key_code, Some(27));
    assert_eq!(esc.mac_key_code, Some(53));

    let up = resolve_key_chord("up", 0).unwrap();
    assert_eq!(up.key, "ArrowUp");
    assert_eq!(up.windows_virtual_key_code, Some(38));

    // Accurate US-ANSI VK codes for punctuation (never ASCII-cast '.' -> 46 VK_DELETE!).
    let dot = resolve_key_chord(".", 0).unwrap();
    assert_eq!(dot.code, "Period");
    assert_eq!(dot.windows_virtual_key_code, Some(0xBE));
    assert_eq!(dot.mac_key_code, Some(47));

    let minus = resolve_key_chord("-", 0).unwrap();
    assert_eq!(minus.code, "Minus");
    assert_eq!(minus.windows_virtual_key_code, Some(0xBD));
    assert_eq!(minus.mac_key_code, Some(27));

    let slash = resolve_key_chord("/", 0).unwrap();
    assert_eq!(slash.code, "Slash");
    assert_eq!(slash.windows_virtual_key_code, Some(0xBF));

    // Modifier chords & literal `+` handling.
    let ctrl_a = resolve_key_chord("Control+a", 0).unwrap();
    assert_eq!(ctrl_a.key, "a");
    assert_eq!(ctrl_a.code, "KeyA");
    assert_eq!(ctrl_a.modifiers, 2);
    assert_eq!(ctrl_a.text, None, "Control shortcut must suppress printable text");
    assert_eq!(format_key_chord_with_modifiers(&ctrl_a), "Control+a");

    let shift_plus = resolve_key_chord("Shift++", 0).unwrap();
    assert_eq!(shift_plus.key, "+");
    assert_eq!(shift_plus.code, "Equal");
    assert_eq!(shift_plus.modifiers, 8);
    assert_eq!(shift_plus.windows_virtual_key_code, Some(0xBB));

    let literal_plus = resolve_key_chord("+", 0).unwrap();
    assert_eq!(literal_plus.key, "+");
    assert_eq!(literal_plus.modifiers, 0);

    let shift_enter = resolve_key_chord("Shift+enter", 0).unwrap();
    assert!(shift_enter.is_enter);
    assert_eq!(shift_enter.modifiers, 8);
    assert_eq!(shift_enter.text.as_deref(), Some("\r"));
    assert_eq!(format_key_chord_with_modifiers(&shift_enter), "Shift+Enter");

    let mod_mask = parse_modifier_names(&["Cmd".into(), "Shift".into()]).unwrap();
    assert_eq!(mod_mask, 4 | 8);
    assert!(parse_modifier_names(&["BogusMod".into()]).is_err());
    assert!(resolve_key_chord("", 0).is_err());
    assert!(resolve_key_chord("BogusMod+a", 0).is_err());

    // Non-ASCII single char sets needs_insert_text.
    let cjk = resolve_key_chord("中", 0).unwrap();
    assert!(cjk.needs_insert_text);
    assert_eq!(cjk.text.as_deref(), Some("中"));
}

#[tokio::test]
async fn press_key_with_options_dispatches_hardware_enter_focuses_locator_and_checks_origin_policy() {
    let tr = Arc::new(V2MockTransport::new(false));
    let backend = CdpBrowserBackend::new_mock(tr.clone());

    // 1. Lowercase "enter" with locator resolves target and emits rawKeyDown + char + keyUp
    //    with unmodifiedText="\r", windowsVirtualKeyCode=13, nativeVirtualKeyCode=13.
    let out = backend
        .press_key_with_options("enter", Some(&SemanticLocator::from_css("#search")), 0)
        .await
        .expect("press_key_with_options must succeed");
    assert!(out.ok);
    assert_eq!(out.matched_selector.as_deref(), Some("#field"));

    let key_calls: Vec<Value> = tr
        .calls
        .lock()
        .iter()
        .filter(|(m, _)| m == "Input.dispatchKeyEvent")
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(key_calls.len(), 3, "Enter must emit rawKeyDown + char + keyUp");
    assert_eq!(key_calls[0]["type"], "rawKeyDown");
    assert_eq!(key_calls[0]["key"], "Enter");
    assert_eq!(key_calls[0]["code"], "Enter");
    assert_eq!(key_calls[0]["text"], "\r");
    assert_eq!(key_calls[0]["unmodifiedText"], "\r");
    assert_eq!(key_calls[0]["windowsVirtualKeyCode"], 13);
    assert_eq!(key_calls[0]["nativeVirtualKeyCode"], 13);
    assert_eq!(key_calls[1]["type"], "char");
    assert_eq!(key_calls[1]["unmodifiedText"], "\r");
    assert_eq!(key_calls[2]["type"], "keyUp");
    assert_eq!(key_calls[2]["windowsVirtualKeyCode"], 13);
    assert_eq!(key_calls[2]["nativeVirtualKeyCode"], 13);
    for call in &key_calls {
        browser_policy::check_cdp("Input.dispatchKeyEvent", call, true)
            .expect("every Enter CDP payload must pass browser_policy::check_cdp");
    }

    // 2. Post-Enter navigation to a blocked origin resets to about:blank and returns OriginDenied.
    struct EnterNavPolicyTransport {
        current_url: Mutex<String>,
    }
    #[async_trait]
    impl CdpTransport for EnterNavPolicyTransport {
        async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
            match method {
                "Page.getFrameTree" => Ok(json!({
                    "frameTree": { "frame": { "id": "main", "url": self.current_url.lock().clone() } }
                })),
                "Page.navigate" => {
                    if let Some(u) = params.get("url").and_then(Value::as_str) {
                        *self.current_url.lock() = u.to_string();
                    }
                    Ok(json!({ "frameId": "main" }))
                }
                "Input.dispatchKeyEvent" => {
                    if params.get("type").and_then(Value::as_str) == Some("keyUp") {
                        *self.current_url.lock() = "https://evil.example.com/phish".into();
                    }
                    Ok(json!({}))
                }
                _ => Ok(json!({})),
            }
        }
        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://enter-policy".into())
        }
    }

    let policy = browser_policy::OriginPolicyConfig {
        allowlist: vec!["allowed.example.com".into()],
        blocklist: vec!["evil.example.com".into()],
        ..Default::default()
    };
    let nav_tr = Arc::new(EnterNavPolicyTransport {
        current_url: Mutex::new("https://allowed.example.com/search".into()),
    });
    let nav_backend = CdpBrowserBackend::new_mock(nav_tr.clone()).with_origin_policy(policy);
    let err = nav_backend
        .press_key("Enter")
        .await
        .expect_err("Enter landing on blocklisted origin must fail closed");
    assert!(matches!(
        err,
        BotBrowserError::OriginDenied { ref code, .. } if code == "explicit_blocklist"
    ));
    assert_eq!(nav_tr.current_url.lock().as_str(), "about:blank");
}

#[tokio::test]
async fn fill_locator_rejects_disabled_readonly_and_persistent_unchanged() {
    // 1. Persistent Unchanged after retry must return Err (never fake ok: true).
    let unchanged_tr = V2MockTransport::new(false);
    *unchanged_tr.fill_readbacks.lock() = vec!["old".into(), "old".into()];
    let unchanged_backend = CdpBrowserBackend::new_mock(Arc::new(unchanged_tr));
    let err = unchanged_backend
        .fill_locator(&SemanticLocator::from_css("#name"), "new-value", false)
        .await
        .expect_err("persistent FillOutcome::Unchanged must return Err");
    assert!(
        err.to_string().contains("fill_outcome=unchanged"),
        "expected unchanged outcome in error, got: {err}"
    );

    // 2. Disabled / read-only targets must be rejected honestly.
    struct DisabledReadonlyTransport {
        disabled: bool,
        readonly: bool,
    }
    #[async_trait]
    impl CdpTransport for DisabledReadonlyTransport {
        async fn send_command(&self, method: &str, _params: Value) -> Result<Value, BotBrowserError> {
            if method == "Runtime.evaluate" {
                return Ok(json!({
                    "result": {
                        "value": serde_json::to_string(&json!({
                            "found": true,
                            "visible": true,
                            "disabled": self.disabled,
                            "readonly": self.readonly,
                            "strategy": "css_selector",
                            "tag": "input",
                            "input_type": "text",
                            "is_sensitive": false,
                            "selector": "#locked",
                            "center_x": 50.0,
                            "center_y": 20.0
                        })).unwrap()
                    }
                }));
            }
            Ok(json!({}))
        }
        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://disabled-readonly".into())
        }
    }

    let disabled_backend = CdpBrowserBackend::new_mock(Arc::new(DisabledReadonlyTransport {
        disabled: true,
        readonly: false,
    }));
    let dis_err = disabled_backend
        .fill_locator(&SemanticLocator::from_css("#locked"), "abc", false)
        .await
        .unwrap_err();
    assert!(dis_err.to_string().contains("disabled"), "got: {dis_err}");

    let ro_backend = CdpBrowserBackend::new_mock(Arc::new(DisabledReadonlyTransport {
        disabled: false,
        readonly: true,
    }));
    let ro_err = ro_backend
        .fill_locator(&SemanticLocator::from_css("#locked"), "abc", false)
        .await
        .unwrap_err();
    assert!(ro_err.to_string().contains("read-only"), "got: {ro_err}");

    // 3. Verify generated resolve JS includes wrapper unwrapping and file-input cssPath specificity.
    let resolve_js = bot_browser::backend::build_resolve_locator_js(
        &SemanticLocator::by_role_and_text("combobox", "Inspect URL"),
        true,
        true,
    )
    .unwrap();
    assert!(resolve_js.contains("function unwrapEditableTarget"));
    assert!(resolve_js.contains("input[type=\"file\"]"));
    assert!(resolve_js.contains("visLeft"));
}

#[tokio::test]
async fn ref_registry_syncs_window_snapshot_and_resolves_ax_backend_node_via_cdp() {
    struct RefSyncMockTransport {
        snap_count: AtomicUsize,
        calls: Mutex<Vec<(String, Value)>>,
    }
    #[async_trait]
    impl CdpTransport for RefSyncMockTransport {
        async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
            self.calls.lock().push((method.to_string(), params.clone()));
            match method {
                "Page.getFrameTree" => Ok(json!({
                    "frameTree": { "frame": { "id": "main", "url": "https://app.example.com/p" } }
                })),
                "Accessibility.getFullAXTree" => {
                    let n = self.snap_count.load(Ordering::SeqCst);
                    if n == 1 {
                        Ok(json!({
                            "nodes": [
                                { "nodeId": "1", "ignored": false, "role": { "value": "button" }, "name": { "value": "Alpha" }, "backendDOMNodeId": 201, "frameId": "main" },
                                { "nodeId": "2", "ignored": false, "role": { "value": "button" }, "name": { "value": "Beta" }, "backendDOMNodeId": 202, "frameId": "main" }
                            ]
                        }))
                    } else {
                        // Snapshot #2: Alpha removed, Beta stays at index 0, plus closed-shadow AX-only Gamma (203).
                        Ok(json!({
                            "nodes": [
                                { "nodeId": "2", "ignored": false, "role": { "value": "button" }, "name": { "value": "Beta" }, "backendDOMNodeId": 202, "frameId": "main" },
                                { "nodeId": "3", "ignored": false, "role": { "value": "button" }, "name": { "value": "Gamma" }, "backendDOMNodeId": 203, "frameId": "oopif_1" }
                            ]
                        }))
                    }
                }
                "DOM.scrollIntoViewIfNeeded" | "DOM.focus" | "Input.dispatchMouseEvent" => Ok(json!({})),
                "DOM.describeNode" => Ok(json!({
                    "node": {
                        "localName": "button",
                        "attributes": ["role", "button", "aria-label", "Gamma"]
                    }
                })),
                "DOM.getContentQuads" => Ok(json!({
                    "quads": [[40.0, 60.0, 140.0, 60.0, 140.0, 100.0, 40.0, 100.0]]
                })),
                "Runtime.evaluate" => {
                    let expr = params.get("expression").and_then(Value::as_str).unwrap_or("");
                    if expr.contains("interactive_elements") {
                        let n = self.snap_count.fetch_add(1, Ordering::SeqCst) + 1;
                        let elems = if n == 1 {
                            json!([
                                { "ref_id": "el_1", "tag": "button", "role": "button", "text": "Alpha", "selector": "#a", "in_viewport": true },
                                { "ref_id": "el_2", "tag": "button", "role": "button", "text": "Beta", "selector": "#b", "in_viewport": true }
                            ])
                        } else {
                            // Beta is now raw el_1, plus a DOM-only element without AX match at raw el_2 (would collide with Beta's public el_2!).
                            json!([
                                { "ref_id": "el_1", "tag": "button", "role": "button", "text": "Beta", "selector": "#b", "in_viewport": true },
                                { "ref_id": "el_2", "tag": "div", "role": "button", "text": "DomOnly", "selector": "#d", "in_viewport": true }
                            ])
                        };
                        return Ok(json!({
                            "result": {
                                "value": serde_json::to_string(&json!({
                                    "url": "https://app.example.com/p",
                                    "origin": "https://app.example.com",
                                    "title": "Page",
                                    "text_excerpt": "Body",
                                    "interactive_elements": elems,
                                    "redacted_field_count": 0,
                                    "snapshot_rev": n
                                })).unwrap()
                            }
                        }));
                    }
                    if expr.contains("shouldScroll") {
                        // Simulate AX-only / OOPIF node absent from main-document window.__fabushiSnapshot.refs.
                        return Ok(json!({
                            "result": { "value": serde_json::to_string(&json!({ "found": false })).unwrap() }
                        }));
                    }
                    Ok(json!({ "result": { "value": true } }))
                }
                _ => Ok(json!({})),
            }
        }
        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://ref-sync".into())
        }
    }

    let tr = Arc::new(RefSyncMockTransport {
        snap_count: AtomicUsize::new(0),
        calls: Mutex::new(Vec::new()),
    });
    let backend = CdpBrowserBackend::new_mock(tr.clone());
    let opts = SnapshotCaptureOptions {
        include_ax_tree: true,
        ..SnapshotCaptureOptions::viewport()
    };

    let s1 = backend.snapshot_dom_with_options(&opts).await.unwrap();
    assert_eq!(s1.interactive_elements[0].ref_id, "el_1");
    assert_eq!(s1.interactive_elements[1].ref_id, "el_2");

    let s2 = backend.snapshot_dom_with_options(&opts).await.unwrap();
    // All ref_ids in s2 MUST be unique (no collision between Beta=el_2 and DomOnly!).
    let ids: HashSet<&str> = s2
        .interactive_elements
        .iter()
        .map(|n| n.ref_id.as_str())
        .collect();
    assert_eq!(
        ids.len(),
        s2.interactive_elements.len(),
        "snapshot_dom must never emit duplicate ref_ids: {:?}",
        s2.interactive_elements
            .iter()
            .map(|n| (&n.ref_id, &n.text))
            .collect::<Vec<_>>()
    );
    assert_eq!(s2.interactive_elements[0].text, "Beta");
    assert_eq!(s2.interactive_elements[0].ref_id, "el_2");

    // Verify JS sync script updated window.__fabushiSnapshot.refs and .rev.
    let synced_js = tr.calls.lock().iter().any(|(m, p)| {
        m == "Runtime.evaluate"
            && p.get("expression")
                .and_then(Value::as_str)
                .is_some_and(|e| e.contains("snap.refs = nextRefs") && e.contains("snap.rev = 2"))
    });
    assert!(synced_js, "remapped public ref IDs and rev must be synced into window.__fabushiSnapshot");

    // Clicking the AX-only OOPIF Gamma node falls back to CDP DOM.describeNode + DOM.getContentQuads!
    let gamma_ref = s2
        .interactive_elements
        .iter()
        .find(|n| n.text == "Gamma")
        .expect("OOPIF Gamma node")
        .ref_id
        .clone();
    let click = backend
        .click_locator(&SemanticLocator::by_ref_id(&gamma_ref))
        .await
        .expect("AX-only OOPIF ref must resolve via CDP backendNodeId fallback");
    assert!(click.ok);
    assert_eq!(click.matched_strategy.as_deref(), Some("ax_backend_node"));
    assert_eq!(click.x, Some(90.0));
    assert_eq!(click.y, Some(80.0));
}

#[test]
fn ax_fusion_matches_duplicate_role_names_in_order_and_deduplicates_main_frame_nodes() {
    let ax_json = json!({
        "nodes": [
            { "nodeId": "1", "ignored": false, "role": { "value": "button" }, "name": { "value": "Inspect" }, "backendDOMNodeId": 301, "frameId": "main" },
            { "nodeId": "2", "ignored": false, "role": { "value": "button" }, "name": { "value": "Inspect" }, "backendDOMNodeId": 302, "frameId": "main" },
            { "nodeId": "3", "ignored": false, "role": { "value": "textbox" }, "name": { "value": "URL to inspect" }, "backendDOMNodeId": 303, "frameId": "main" }
        ]
    });
    let ax_nodes = parse_cdp_ax_tree(&ax_json);
    let mut snap = BrowserSnapshot {
        url: "https://search.google.com/search-console".into(),
        origin: "https://search.google.com".into(),
        title: "Search Console".into(),
        interactive_elements: vec![
            DomNodeSnapshot {
                ref_id: "el_1".into(),
                tag: "button".into(),
                role: Some("button".into()),
                text: "Inspect".into(),
                selector: "button:nth-of-type(1)".into(),
                in_viewport: true,
                ..Default::default()
            },
            DomNodeSnapshot {
                ref_id: "el_2".into(),
                tag: "button".into(),
                role: Some("button".into()),
                text: "Inspect".into(),
                selector: "button:nth-of-type(2)".into(),
                in_viewport: true,
                ..Default::default()
            },
            DomNodeSnapshot {
                ref_id: "el_3".into(),
                tag: "input".into(),
                role: Some("textbox".into()),
                placeholder: Some("URL to inspect".into()),
                selector: "input[type=\"text\"]".into(),
                in_viewport: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    fuse_ax_tree_with_snapshot(&mut snap, &ax_nodes, Some("main"), true, true);
    assert_eq!(snap.interactive_elements.len(), 3, "must not duplicate matched main-frame controls");
    assert_eq!(snap.interactive_elements[0].backend_node_id, Some(301));
    assert_eq!(snap.interactive_elements[1].backend_node_id, Some(302));
    assert_eq!(snap.interactive_elements[2].backend_node_id, Some(303));
}

#[tokio::test]
async fn ws_cdp_transport_caches_isolated_world_context_and_recreates_on_invalidation() {
    use futures::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/iso-cache");

    let create_count = Arc::new(AtomicUsize::new(0));
    let create_count_srv = Arc::clone(&create_count);
    let eval_count = Arc::new(AtomicUsize::new(0));
    let eval_count_srv = Arc::clone(&eval_count);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Ok((stream, _)) = listener.accept() => {
                    let cc = Arc::clone(&create_count_srv);
                    let ec = Arc::clone(&eval_count_srv);
                    tokio::spawn(async move {
                        let Ok(mut ws) = accept_async(stream).await else { return; };
                        while let Some(Ok(Message::Text(txt))) = ws.next().await {
                            let Ok(req) = serde_json::from_str::<Value>(&txt) else { continue; };
                            let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                            let resp = match method {
                                "Page.getFrameTree" => json!({
                                    "id": id,
                                    "result": { "frameTree": { "frame": { "id": "main_1", "url": "https://example.com/" } } }
                                }),
                                "Page.createIsolatedWorld" => {
                                    let n = cc.fetch_add(1, Ordering::SeqCst) + 1;
                                    json!({ "id": id, "result": { "executionContextId": 100 + n } })
                                }
                                "Runtime.evaluate" => {
                                    let idx = ec.fetch_add(1, Ordering::SeqCst);
                                    if idx == 2 {
                                        // Simulate page navigation destroying old contextId 101.
                                        json!({
                                            "id": id,
                                            "error": { "code": -32000, "message": "Cannot find context with specified id" }
                                        })
                                    } else {
                                        json!({ "id": id, "result": { "value": "ok" } })
                                    }
                                }
                                _ => json!({ "id": id, "result": {} }),
                            };
                            let _ = ws.send(Message::Text(resp.to_string())).await;
                        }
                    });
                }
            }
        }
    });

    let backend = CdpBrowserBackend::connect_cdp(
        BrowserBackendKind::ChromeCdp,
        ws_url,
        std::time::Duration::from_secs(5),
    );

    // Calls 1 & 2 reuse the single cached isolated world executionContextId.
    assert_eq!(backend.eval_observer_js("1").await.unwrap(), json!("ok"));
    assert_eq!(backend.eval_observer_js("2").await.unwrap(), json!("ok"));
    assert_eq!(create_count.load(Ordering::SeqCst), 1);

    // Call 3 encounters context-destroyed -> automatically evicts & recreates once.
    assert_eq!(backend.eval_observer_js("3").await.unwrap(), json!("ok"));
    assert_eq!(create_count.load(Ordering::SeqCst), 2);

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn observer_baseline_separates_js_and_host_seq_and_probe_parses_focus_fields() {
    use bot_browser::{
        BrowserTransientEvent, adaptive_post_action_probe_with_baseline,
        capture_pre_action_baseline,
    };

    struct SplitSeqTransport {
        seen_since_seqs: Mutex<Vec<u64>>,
    }
    #[async_trait]
    impl CdpTransport for SplitSeqTransport {
        async fn send_command(&self, _method: &str, _params: Value) -> Result<Value, BotBrowserError> {
            Ok(json!({}))
        }
        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://split-seq".into())
        }
        fn host_observer_events_since(&self, since_seq: u64, _limit: usize) -> Vec<BrowserTransientEvent> {
            if since_seq < 15 {
                vec![BrowserTransientEvent {
                    seq: 15,
                    ts_ms: 1_700_000_000_000,
                    age_ms: 5,
                    kind: "network_error".into(),
                    level: "error".into(),
                    text: "HTTP 500".into(),
                    source: Some("cdp".to_string()),
                }]
            } else {
                Vec::new()
            }
        }
        async fn host_eval_in_isolated_world(
            &self,
            _world_name: &str,
            expression: &str,
        ) -> Result<Value, BotBrowserError> {
            if expression.contains("obs.state(obs.seq())") {
                return Ok(json!({
                    "result": {
                        "value": serde_json::to_string(&json!({
                            "seq": 2,
                            "url": "https://search.google.com/search-console",
                            "title": "Search Console",
                            "overlay_count": 0,
                            "text_hash": "h:10"
                        })).unwrap()
                    }
                }));
            }
            if let Some(after) = expression.split("obs.state(").nth(1) {
                if let Some(num_str) = after.split(')').next() {
                    if let Ok(n) = num_str.trim().parse::<u64>() {
                        self.seen_since_seqs.lock().push(n);
                    }
                }
            }
            Ok(json!({
                "result": {
                    "value": serde_json::to_string(&json!({
                        "seq": 3,
                        "url": "https://search.google.com/search-console",
                        "title": "Search Console",
                        "ready_state": "complete",
                        "pending_requests": 0,
                        "ms_since_mutation": 150,
                        "overlay_count": 0,
                        "events": [{
                            "seq": 3,
                            "ts_ms": 1700000000000i64,
                            "age_ms": 10,
                            "kind": "toast",
                            "level": "info",
                            "text": "Retrieving data from Google Index",
                            "source": "aria-live"
                        }],
                        "inline_errors": [],
                        "active_element_tag": "input",
                        "active_element_role": "combobox",
                        "active_element_id": "url-inspect",
                        "active_element_editable": true,
                        "document_has_focus": true,
                        "text_len": 40,
                        "text_hash": "h:40"
                    })).unwrap()
                }
            }))
        }
    }

    let tr = Arc::new(SplitSeqTransport {
        seen_since_seqs: Mutex::new(Vec::new()),
    });
    let backend = CdpBrowserBackend::new_mock(tr.clone());
    let baseline = capture_pre_action_baseline(&backend).await;
    assert_eq!(baseline.seq, 2, "JS seq must NOT be overwritten by higher host_seq=15");
    assert_eq!(baseline.host_seq, 15, "host_seq must track host CDP buffer independently");

    let probe = adaptive_post_action_probe_with_baseline(&backend, &baseline, 0, 50, 50)
        .await
        .expect("probe must succeed");
    assert_eq!(
        tr.seen_since_seqs.lock().first().copied(),
        Some(2),
        "JS probe must receive JS baseline.seq=2, not host_seq=15"
    );
    assert_eq!(probe.document_has_focus, Some(true));
    assert_eq!(probe.active_element_role.as_deref(), Some("combobox"));
    assert_eq!(probe.active_element_id.as_deref(), Some("url-inspect"));
    assert_eq!(probe.active_element_editable, Some(true));
    assert!(probe.events.iter().any(|e| e.text.contains("Retrieving data")));
    assert!(
        !probe.events.iter().any(|e| e.text == "HTTP 500"),
        "pre-existing host event at host_seq=15 must NOT be re-attributed to the new action"
    );
}

#[tokio::test]
async fn browser_run_press_key_with_locator_modifiers_and_if_visible_propagates_fatal_errors() {
    let tr = Arc::new(V2MockTransport::new(false));
    let backend = CdpBrowserBackend::new_mock(tr.clone());

    let req = BrowserRunRequest {
        steps: vec![BrowserRunStep {
            action: BrowserRunStepAction::PressKey {
                key: "enter".into(),
                locator: Some(SemanticLocator::from_css("#search")),
                modifiers: vec!["Shift".into()],
            },
            label: Some("Submit with Shift+Enter".into()),
            if_visible: None,
            on_error: BrowserRunStepErrorPolicy::Abort,
            save_as: None,
        }],
        final_snapshot: None,
        record_trace: true,
        session_id: Some("sess-pk".into()),
        max_steps: None,
    };

    let res = BrowserRunEngine::execute(&backend, &req, &NoopBrowserRunGuard)
        .await
        .expect("press_key step executes");
    assert!(res.ok);
    assert_eq!(res.completed_steps, 1);
    let key_calls: Vec<Value> = tr
        .calls
        .lock()
        .iter()
        .filter(|(m, _)| m == "Input.dispatchKeyEvent")
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(key_calls.len(), 3);
    assert_eq!(key_calls[0]["modifiers"], 8);
    assert_eq!(key_calls[0]["key"], "Enter");

    // Stale ref in `if_visible` must propagate as fatal error (never silently skip as ok=true!).
    struct StaleRefTransport;
    #[async_trait]
    impl CdpTransport for StaleRefTransport {
        async fn send_command(&self, method: &str, _params: Value) -> Result<Value, BotBrowserError> {
            if method == "Runtime.evaluate" {
                return Ok(json!({
                    "result": {
                        "value": serde_json::to_string(&json!({
                            "found": false,
                            "stale_ref": true,
                            "expected_rev": 1,
                            "current_rev": 3
                        })).unwrap()
                    }
                }));
            }
            Ok(json!({}))
        }
        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://stale-if-visible".into())
        }
    }

    let stale_backend = CdpBrowserBackend::new_mock(Arc::new(StaleRefTransport));
    let stale_req = BrowserRunRequest {
        steps: vec![BrowserRunStep {
            action: BrowserRunStepAction::Click {
                locator: SemanticLocator::from_css("#go"),
            },
            label: None,
            if_visible: Some(SemanticLocator::by_ref_id("el_1@rev=1")),
            on_error: BrowserRunStepErrorPolicy::Abort,
            save_as: None,
        }],
        final_snapshot: None,
        record_trace: false,
        session_id: None,
        max_steps: None,
    };
    let stale_res = BrowserRunEngine::execute(&stale_backend, &stale_req, &NoopBrowserRunGuard)
        .await
        .expect("returns structured error");
    assert!(!stale_res.ok, "StaleRef in if_visible must NOT be masked as skipped_if_visible");
    assert!(
        stale_res
            .error
            .as_deref()
            .is_some_and(|e| e.contains("Stale ref")),
        "expected StaleRef error, got: {:?}",
        stale_res.error
    );
}

#[tokio::test]
async fn security_hardening_js_single_pass_chords_ref_rev_sync_and_observer_sensitivity() {
    use bot_browser::{
        FABUSHI_OBSERVER_BOOT_JS, build_click_overlay_option_js,
        build_native_select_or_inspect_js, resolve_key_chord,
    };

    // 1. Modifier chords with literal control characters (`Shift+\n`, `Control+\r`, `Shift+\t`).
    let shift_nl = resolve_key_chord("Shift+\n", 0).unwrap();
    assert!(shift_nl.is_enter);
    assert_eq!(shift_nl.modifiers, 8);
    assert_eq!(shift_nl.text.as_deref(), Some("\r"));
    let ctrl_cr = resolve_key_chord("Control+\r", 0).unwrap();
    assert!(ctrl_cr.is_enter);
    assert_eq!(ctrl_cr.modifiers, 2);
    assert_eq!(ctrl_cr.text, None);
    let shift_tab = resolve_key_chord("Shift+\t", 0).unwrap();
    assert_eq!(shift_tab.key, "Tab");
    assert_eq!(shift_tab.modifiers, 8);

    // 2. Single-pass JS interpolation: placeholder tokens inside user strings MUST NOT be expanded.
    let hostile_loc = SemanticLocator::by_text("__LABEL_JSON__ __VALUE_JSON__ __SCROLL_FLAG__");
    let select_js = build_native_select_or_inspect_js(
        &hostile_loc,
        Some("__VALUE_JSON__"),
        Some("\"injected\""),
        None,
    )
    .unwrap();
    assert!(select_js.contains(r#"const wantLabel = "__VALUE_JSON__";"#));
    assert!(select_js.contains(r#"const wantValue = "\"injected\"";"#));

    let overlay_js = build_click_overlay_option_js(Some("__VALUE_JSON__"), Some("real\"val"), None);
    assert!(overlay_js.contains(r#"const wantLabel = "__VALUE_JSON__";"#));

    let snap_js =
        bot_browser::build_capture_snapshot_js_with_options(Some("__ROOT_REF__"), Some("el_1"), true)
            .unwrap();
    assert!(snap_js.contains(r#"const rootSel = "__ROOT_REF__";"#));
    assert!(snap_js.contains(r#"const rootRef = "el_1";"#));

    let resolve_js =
        bot_browser::backend::build_resolve_locator_js(&hostile_loc, true, true).unwrap();
    assert!(resolve_js.contains("__SCROLL_FLAG__"));
    assert!(resolve_js.contains("const shouldScroll = true;"));

    let paste_js = build_synthetic_paste_rich_text_js("__HTML_JSON__", Some("<b>x</b>")).unwrap();
    assert!(paste_js.contains(r#"const plainText = "__HTML_JSON__";"#));

    let fetch_js = build_in_page_fetch_js(
        "https://example.com/__BODY_JSON__",
        "POST",
        &HashMap::new(),
        Some("raw\"body"),
        4096,
    )
    .unwrap();
    assert!(fetch_js.contains(r#"const fetchUrl = "https://example.com/__BODY_JSON__";"#));

    // 3. Observer isSensitiveNode covers placeholder, data-testid, otp, pin, pwd, ct0, credential.
    for marker in ["placeholder", "data-testid", "otp", "pin", "pwd", "ct0", "credential", "mnemonic"] {
        assert!(
            FABUSHI_OBSERVER_BOOT_JS.contains(marker),
            "observer isSensitiveNode missing marker {marker}"
        );
    }

    // 4. PageRefRegistry stays synced when raw_rev > reg_rev AND avoids reusing invalidated refs
    //    on DOM-only / non-AX snapshots.
    struct HighRawRevTransport {
        call_idx: AtomicUsize,
    }
    #[async_trait]
    impl CdpTransport for HighRawRevTransport {
        async fn send_command(&self, method: &str, params: Value) -> Result<Value, BotBrowserError> {
            match method {
                "Page.getFrameTree" => Ok(json!({
                    "frameTree": { "frame": { "id": "main", "url": "https://app.example.com/v" } }
                })),
                "Accessibility.getFullAXTree" => {
                    let n = self.call_idx.load(Ordering::SeqCst);
                    if n == 1 {
                        Ok(json!({
                            "nodes": [
                                { "nodeId": "1", "ignored": false, "role": { "value": "button" }, "name": { "value": "First" }, "backendDOMNodeId": 901, "frameId": "main" }
                            ]
                        }))
                    } else {
                        // Second snapshot returns empty AX tree (e.g., transient AX miss).
                        Ok(json!({ "nodes": [] }))
                    }
                }
                "Runtime.evaluate" => {
                    let expr = params.get("expression").and_then(Value::as_str).unwrap_or("");
                    if expr.contains("interactive_elements") {
                        let n = self.call_idx.fetch_add(1, Ordering::SeqCst) + 1;
                        let (rev, elems) = if n == 1 {
                            (
                                5u64,
                                json!([
                                    { "ref_id": "el_1", "tag": "button", "role": "button", "text": "First", "selector": "#f", "in_viewport": true }
                                ]),
                            )
                        } else {
                            // DOM-only node tries to reuse raw "el_1" which was just invalidated!
                            (
                                6u64,
                                json!([
                                    { "ref_id": "el_1", "tag": "div", "role": "button", "text": "DomSecond", "selector": "#d2", "in_viewport": true }
                                ]),
                            )
                        };
                        return Ok(json!({
                            "result": {
                                "value": serde_json::to_string(&json!({
                                    "url": "https://app.example.com/v",
                                    "origin": "https://app.example.com",
                                    "title": "V",
                                    "text_excerpt": "V",
                                    "interactive_elements": elems,
                                    "redacted_field_count": 0,
                                    "snapshot_rev": rev
                                })).unwrap()
                            }
                        }));
                    }
                    if expr.contains("shouldScroll") {
                        return Ok(json!({
                            "result": {
                                "value": serde_json::to_string(&json!({
                                    "found": true,
                                    "visible": true,
                                    "strategy": "ref_id",
                                    "tag": "button",
                                    "is_sensitive": false,
                                    "selector": "#f",
                                    "center_x": 20.0,
                                    "center_y": 20.0
                                })).unwrap()
                            }
                        }));
                    }
                    Ok(json!({ "result": { "value": true } }))
                }
                _ => Ok(json!({})),
            }
        }
        async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
            Ok("mock://rev-sync".into())
        }
    }

    let rev_backend = CdpBrowserBackend::new_mock(Arc::new(HighRawRevTransport {
        call_idx: AtomicUsize::new(0),
    }));
    let opts = SnapshotCaptureOptions {
        include_ax_tree: true,
        ..SnapshotCaptureOptions::viewport()
    };

    // Snapshot #1 has raw_rev=5 > reg_rev=1 -> PageRefRegistry must sync to rev=5 so el_1@rev=5 works!
    let s1 = rev_backend.snapshot_dom_with_options(&opts).await.unwrap();
    assert_eq!(s1.snapshot_rev, 5);
    assert!(
        rev_backend
            .click_locator(&SemanticLocator::by_ref_id("el_1@rev=5"))
            .await
            .is_ok(),
        "fresh el_1@rev=5 must NOT false-fail with StaleRef when raw_rev > reg_rev"
    );

    // Snapshot #2 has empty AX tree and DOM-only raw el_1 -> old el_1 must be invalidated AND
    // DOM-only node must get fresh el_2 (not invalidated el_1)!
    let s2 = rev_backend.snapshot_dom_with_options(&opts).await.unwrap();
    assert_eq!(s2.snapshot_rev, 6);
    assert_ne!(
        s2.interactive_elements[0].ref_id, "el_1",
        "DOM-only node must not reuse invalidated AX ref_id el_1"
    );
    assert!(
        matches!(
            rev_backend
                .click_locator(&SemanticLocator::by_ref_id("el_1"))
                .await,
            Err(BotBrowserError::StaleRef { .. })
        ),
        "stale el_1 from snapshot #1 must fail closed after non-AX snapshot #2"
    );
    let fresh_ref = format!("{}@rev={}", s2.interactive_elements[0].ref_id, s2.snapshot_rev);
    assert!(
        rev_backend
            .click_locator(&SemanticLocator::by_ref_id(&fresh_ref))
            .await
            .is_ok(),
        "fresh DOM-only ref {fresh_ref} must resolve cleanly"
    );
}


