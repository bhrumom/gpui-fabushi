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
    let backend = CdpBrowserBackend::from_transport(BrowserBackendKind::ChromeCdp, probe_tr.clone());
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
