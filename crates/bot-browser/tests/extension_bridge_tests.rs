//! Unit, integration, and adversarial security tests for `fabushi-client-browser-v1`:
//! - `extension_protocol` (12 atomic ops, URL sanitization, HMAC-SHA256, Origin/query checks)
//! - `extension_hub` (75s presence TTL, `only_requester` isolation, RPC table, approval/policy/stop)
//! - `extension_backend` (`BrowserSessionBackend`, pre/post-redirect SSRF, `BrowserHostFacts`,
//!   `eval_js`/cookie/password-autofill refusals)
//! - `extension_loopback` (live 127.0.0.1 WS, `0600` discovery, Native Messaging, CSWSH/HMAC defense)

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bot_browser::{
    BotBrowserError, BrowserBackendKind, BrowserHealthState, BrowserSessionBackend,
    EXTENSION_DEFAULT_HEARTBEAT_MS, EXTENSION_DEFAULT_POLICY, EXTENSION_DEFAULT_PRESENCE_TTL_MS,
    EXTENSION_LOOPBACK_WS_PATH, EXTENSION_MAX_PRESENCE_URL_BYTES, EXTENSION_MAX_WIRE_FRAME_BYTES,
    EXTENSION_NATIVE_HOST_NAME, EXTENSION_PROTOCOL_VERSION, ExtApprovalDecision, ExtApprovalKind,
    ExtAuthProof, ExtBrowserCommand, ExtDialogBlocked, ExtDownloadFact, ExtInjectionFact,
    ExtResultFacts, ExtTabInfo, ExtTarget, ExtUserDenied, ExtWireFrame, ExtensionBridgeBackend,
    ExtensionHub, ExtensionHubConfig, ExtensionHubEvent, ExtensionLoopbackConfig,
    ExtensionLoopbackServer, ExtensionSessionRegistration, HostFactsCollector, NavDirection,
    NamespacedTabId, OriginValidationPolicy, SemanticLocator, TakeoverReason, ValidatedWsOrigin,
    build_native_messaging_manifest, compute_approval_args_hash, compute_extension_hmac_hex,
    handle_native_messaging_request, only_requester, read_extension_bridge_discovery,
    sanitize_presence_url, validate_extension_ws_origin, validate_ws_request_no_query_tokens,
    verify_extension_hmac_hex,
};
use browser_policy::OriginPolicyConfig;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

fn mk_reg(member: &str, device: &str, ext: &str) -> ExtensionSessionRegistration {
    ExtensionSessionRegistration {
        member_id: member.into(),
        device_id: device.into(),
        extension_id: ext.into(),
        extension_version: "1.0.0".into(),
        capabilities: vec!["atomic_commands_v1".into()],
    }
}

fn mk_tab(tab_id: u64, url: &str, title: &str, active: bool) -> ExtTabInfo {
    ExtTabInfo { tab_id, window_id: Some(1), url: url.into(), title: title.into(), active, pinned: false, incognito: false, group_id: None }
}

fn mk_ok_result(request_id: String, data: Option<Value>, facts: ExtResultFacts) -> ExtWireFrame {
    ExtWireFrame::Result { request_id, ok: true, data, error_code: None, error_message: None, facts }
}

fn mk_hello(ext_id: &str, device_id: &str, auth: ExtAuthProof) -> ExtWireFrame {
    ExtWireFrame::AuthHello {
        extension_id: ext_id.into(),
        extension_version: "1.0.0".into(),
        device_id: device_id.into(),
        protocol_version: 1,
        capabilities: vec!["atomic_commands_v1".into()],
        client_kind: "extension".into(),
        auth,
    }
}

#[test]
fn protocol_12_atomic_commands_roundtrip_and_reject_eval_or_cookies() {
    let cmds = vec![
        ExtBrowserCommand::ListTabs,
        ExtBrowserCommand::Health,
        ExtBrowserCommand::Open { url: "https://example.com".into() },
        ExtBrowserCommand::Navigate { tab_id: 7, url: Some("https://example.com/a".into()), direction: None },
        ExtBrowserCommand::Navigate { tab_id: 7, url: None, direction: Some(NavDirection::Back) },
        ExtBrowserCommand::Snapshot { tab_id: 7, scope: None, all_frames: false },
        ExtBrowserCommand::Snapshot { tab_id: 7, scope: Some("viewport".into()), all_frames: true },
        ExtBrowserCommand::Screenshot { tab_id: 7, full_page: true },
        ExtBrowserCommand::Click { tab_id: 7, target: ExtTarget::Ref { r#ref: "e12".into() } },
        ExtBrowserCommand::Click { tab_id: 7, target: ExtTarget::Css { css: "#go".into() } },
        ExtBrowserCommand::Click { tab_id: 7, target: ExtTarget::Text { text: "Submit".into() } },
        ExtBrowserCommand::Click { tab_id: 7, target: ExtTarget::Point { x: 10.5, y: 20.5 } },
        ExtBrowserCommand::DblClick { tab_id: 7, target: ExtTarget::Css { css: ".item".into() } },
        ExtBrowserCommand::RightClick { tab_id: 7, target: ExtTarget::Css { css: ".row".into() } },
        ExtBrowserCommand::Hover { tab_id: 7, target: ExtTarget::Css { css: "#menu".into() } },
        ExtBrowserCommand::Type { tab_id: 7, target: ExtTarget::Ref { r#ref: "e3".into() }, text: "hello".into(), submit: true, clear_first: true },
        ExtBrowserCommand::Type { tab_id: 7, target: ExtTarget::Css { css: "#q".into() }, text: "world".into(), submit: false, clear_first: false },
        ExtBrowserCommand::SelectOption { tab_id: 7, target: ExtTarget::Css { css: "select#country".into() }, value: Some("US".into()), label: None, index: None, values: vec![] },
        ExtBrowserCommand::SelectOption { tab_id: 7, target: ExtTarget::Css { css: "select#tags".into() }, value: None, label: None, index: None, values: vec!["a".into(), "b".into()] },
        ExtBrowserCommand::Drag { tab_id: 7, source: ExtTarget::Css { css: "#card".into() }, target: ExtTarget::Css { css: "#done".into() } },
        ExtBrowserCommand::HandleDialog { tab_id: 7, accept: true, prompt_text: Some("ok".into()) },
        ExtBrowserCommand::PasteRich { tab_id: 7, target: ExtTarget::Css { css: "#editor".into() }, text: "hi".into(), html: Some("<b>hi</b>".into()) },
        ExtBrowserCommand::WaitForSelector { tab_id: 7, target: ExtTarget::Css { css: "#ready".into() }, state: Some("visible".into()), timeout_ms: Some(3000) },
        ExtBrowserCommand::Press { tab_id: 7, key: "Enter".into() },
        ExtBrowserCommand::Scroll { tab_id: 7, delta_x: 0.0, delta_y: 420.0 },
        ExtBrowserCommand::WaitFor { tab_id: 7, text: Some("Done".into()), ms: Some(2500) },
        ExtBrowserCommand::CloseTab { tab_id: 7 },
    ];
    for cmd in cmds {
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<ExtBrowserCommand>(&json).unwrap(), cmd);
    }
    // Backward-compatible v1.0 JSON deserialization (omitted optional fields + aliases).
    assert_eq!(
        serde_json::from_str::<ExtBrowserCommand>(r#"{"op":"snapshot","tab_id":3}"#).unwrap(),
        ExtBrowserCommand::Snapshot { tab_id: 3, scope: None, all_frames: false }
    );
    assert_eq!(
        serde_json::from_str::<ExtBrowserCommand>(r##"{"op":"type","tab_id":3,"target":{"kind":"css","css":"#a"},"text":"x"}"##).unwrap(),
        ExtBrowserCommand::Type { tab_id: 3, target: ExtTarget::Css { css: "#a".into() }, text: "x".into(), submit: false, clear_first: true }
    );
    assert_eq!(
        serde_json::from_str::<ExtBrowserCommand>(r#"{"op":"select","tab_id":3,"target":{"kind":"css","css":"select"},"label":"Two"}"#).unwrap(),
        ExtBrowserCommand::SelectOption { tab_id: 3, target: ExtTarget::Css { css: "select".into() }, value: None, label: Some("Two".into()), index: None, values: vec![] }
    );
    assert_eq!(
        serde_json::from_str::<ExtBrowserCommand>(r##"{"op":"dbl_click","tab_id":3,"target":{"kind":"css","css":"#x"}}"##).unwrap(),
        ExtBrowserCommand::DblClick { tab_id: 3, target: ExtTarget::Css { css: "#x".into() } }
    );
    assert!(serde_json::from_str::<ExtBrowserCommand>(r#"{"op":"eval_js","tab_id":1,"script":"1+1"}"#).is_err());
    assert!(serde_json::from_str::<ExtBrowserCommand>(r#"{"op":"cookies","tab_id":1}"#).is_err());
    assert!(serde_json::from_str::<ExtBrowserCommand>(r#"{"op":"browser_evaluate","tab_id":1}"#).is_err());
}

#[test]
fn protocol_url_sanitization_hmac_origin_and_approval_rules() {
    assert_eq!(
        sanitize_presence_url("https://alice:s3cr3t@Example.COM:443/path/to/page?token=abc&x=1#section"),
        Some("https://example.com/path/to/page".to_string())
    );
    for bad in ["chrome://settings", "chrome-extension://abcdefghijklmnop/sidepanel.html", "file:///etc/passwd", "javascript:alert(1)", "about:blank", "https://example.com/a\r\nb"] {
        assert_eq!(sanitize_presence_url(bad), None, "expected None for {bad}");
    }
    let huge = format!("https://example.com/{}", "a".repeat(EXTENSION_MAX_PRESENCE_URL_BYTES + 500));
    assert!(sanitize_presence_url(&huge).unwrap().len() <= EXTENSION_MAX_PRESENCE_URL_BYTES);

    let mac = compute_extension_hmac_hex("sec-key", "nonce-1", "ext_alpha", "dev-9").unwrap();
    assert!(verify_extension_hmac_hex("sec-key", "nonce-1", "ext_alpha", "dev-9", &mac));
    assert!(!verify_extension_hmac_hex("wrong-key", "nonce-1", "ext_alpha", "dev-9", &mac));
    assert!(!verify_extension_hmac_hex("sec-key", "nonce-2", "ext_alpha", "dev-9", &mac));
    assert!(!verify_extension_hmac_hex("sec-key", "nonce-1", "ext_beta", "dev-9", &mac));
    assert!(!verify_extension_hmac_hex("sec-key", "nonce-1", "ext_alpha", "dev-0", &mac));
    assert!(!format!("{:?}", ExtAuthProof::Bearer { token: "super-secret-jwt".into() }).contains("super-secret-jwt"));

    let prod = OriginValidationPolicy::default();
    assert_eq!(
        validate_extension_ws_origin(Some("chrome-extension://fabushidevext123"), &prod).unwrap(),
        ValidatedWsOrigin::ChromeExtension("fabushidevext123".into())
    );
    for bad_origin in [None, Some("https://evil.com"), Some("http://127.0.0.1:8080"), Some("chrome-extension://bad/path")] {
        assert!(validate_extension_ws_origin(bad_origin, &prod).is_err());
    }
    let test_pol = OriginValidationPolicy { allowed_extension_ids: vec!["allowed_ext".into()], allow_loopback_or_empty_for_tests: true };
    assert_eq!(validate_extension_ws_origin(None, &test_pol).unwrap(), ValidatedWsOrigin::TestLoopbackOrEmpty);
    assert_eq!(validate_extension_ws_origin(Some("http://127.0.0.1:4000"), &test_pol).unwrap(), ValidatedWsOrigin::TestLoopbackOrEmpty);
    assert!(validate_extension_ws_origin(Some("https://evil.com"), &test_pol).is_err());
    assert!(validate_extension_ws_origin(Some("chrome-extension://other_ext"), &test_pol).is_err());
    assert!(validate_ws_request_no_query_tokens(Some("token=abc")).is_err());
    assert!(validate_ws_request_no_query_tokens(None).is_ok());

    assert!(ExtApprovalKind::Site.validate_decision(ExtApprovalDecision::Always).is_ok());
    for sensitive in [
        ExtApprovalKind::Password, ExtApprovalKind::Payment, ExtApprovalKind::SignIn,
        ExtApprovalKind::Download, ExtApprovalKind::PromptInjection,
    ] {
        assert!(sensitive.is_sensitive());
        assert!(sensitive.validate_decision(ExtApprovalDecision::Once).is_ok());
        assert!(sensitive.validate_decision(ExtApprovalDecision::Deny).is_ok());
        assert!(matches!(sensitive.validate_decision(ExtApprovalDecision::Always), Err(BotBrowserError::PermissionDenied(_))));
    }

    let giant = format!(r#"{{"type":"ping","timestamp_ms":1,"pad":"{}"}}"#, "x".repeat(EXTENSION_MAX_WIRE_FRAME_BYTES + 8));
    assert!(matches!(ExtWireFrame::parse_bounded(&giant), Err(BotBrowserError::PermissionDenied(_))));

    let ntid = NamespacedTabId::from_ids("user-alice", "macbook-1", 42);
    assert_eq!(NamespacedTabId::parse(&ntid.format_id()), Some(ntid));
    assert_eq!(NamespacedTabId::parse("chrome:UPPER123:abcdef:42"), None);
    assert_eq!(NamespacedTabId::parse("cef:12345678:abcdef:42"), None);
}

#[tokio::test]
async fn hub_enforces_only_requester_ttl_cross_member_and_approval_boundaries() {
    let hub = Arc::new(ExtensionHub::with_config(ExtensionHubConfig {
        presence_ttl: Duration::from_millis(80),
        default_command_timeout: Duration::from_millis(200),
        ..Default::default()
    }));
    let (sid_alice, mut rx_alice) = hub.register_session(mk_reg("alice", "alice-laptop", "ext_alice"));
    let (sid_bob, _rx_bob) = hub.register_session(mk_reg("bob", "bob-laptop", "ext_bob"));

    hub.handle_incoming_frame(
        &sid_alice,
        ExtWireFrame::Presence {
            share_enabled: true,
            tabs: vec![
                mk_tab(101, "https://user:pw@docs.example.com/spec?session=secret#top", "Spec", true),
                mk_tab(102, "chrome://extensions", "Extensions", false),
            ],
            active_tab_id: Some(101),
            timestamp_ms: 1000,
        },
    ).unwrap();

    assert_eq!(only_requester(&["alice".into(), " alice ".into()]), Some("alice"));
    let tabs = hub.list_shared_tabs_for_requesters(&["alice".into()]);
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].tab.url, "https://docs.example.com/spec");
    let alice_ntid = tabs[0].namespaced_tab_id.clone();

    // Multi-requester group turn MUST NEVER see or control personal Chrome tabs.
    assert_eq!(only_requester(&["alice".into(), "bob".into()]), None);
    assert!(hub.list_shared_tabs_for_requesters(&["alice".into(), "bob".into()]).is_empty());
    assert!(matches!(
        hub.execute_command_for_requesters(&["alice".into(), "bob".into()], Some(&alice_ntid), ExtBrowserCommand::Health, None).await,
        Err(BotBrowserError::PermissionDenied(_))
    ));
    assert!(matches!(hub.resolve_namespaced_tab("bob", &alice_ntid), Err(BotBrowserError::PermissionDenied(_))));

    // Cross-session RPC spoofing MUST NOT resolve Alice's command.
    let hub_clone = hub.clone();
    let rpc = tokio::spawn(async move {
        hub_clone.execute_on_namespaced_tab("alice", &alice_ntid, ExtBrowserCommand::Health, Some(Duration::from_millis(500))).await
    });
    let ExtWireFrame::Command { request_id: req_id, .. } = rx_alice.recv().await.unwrap() else { panic!("expected Command"); };
    hub.handle_incoming_frame(&sid_bob, mk_ok_result(req_id.clone(), Some(json!({"spoofed": true})), ExtResultFacts::default())).unwrap();
    hub.handle_incoming_frame(
        &sid_alice,
        mk_ok_result(req_id, Some(json!({"spoofed": false})), ExtResultFacts {
            true_origin: Some("https://docs.example.com".into()),
            sanitized_url: "https://docs.example.com/spec?secret=leak".into(),
            title: "Spec".into(),
            ..Default::default()
        }),
    ).unwrap();
    let rpc_res = rpc.await.unwrap().unwrap();
    assert_eq!(rpc_res.data, Some(json!({"spoofed": false})));
    assert_eq!(rpc_res.facts.sanitized_url, "https://docs.example.com/spec");

    // Bidirectional approval sync: sensitive kind rejects "always" & tampered args_hash; atomic one-time consumption.
    let pw_hash = compute_approval_args_hash(ExtApprovalKind::Password, "https://bank.example", None);
    hub.handle_incoming_frame(&sid_alice, ExtWireFrame::ApprovalRequested {
        approval_id: "appr-pw-1".into(), kind: ExtApprovalKind::Password, origin: "https://bank.example".into(),
        host: "bank.example".into(), tab_id: Some(101), summary: "Password field".into(),
        args_hash: pw_hash.clone(), request_id: None, created_at_ms: 1000, expires_at_ms: None,
    }).unwrap();
    assert!(matches!(
        hub.resolve_approval("alice", "appr-pw-1", ExtApprovalDecision::Always, Some("desktop".into()), None),
        Err(BotBrowserError::PermissionDenied(_))
    ));
    assert!(matches!(
        hub.handle_incoming_frame(&sid_alice, ExtWireFrame::ApprovalResolved {
            approval_id: "appr-pw-1".into(), decision: ExtApprovalDecision::Once,
            args_hash: Some("deadbeef".into()), resolved_by: Some("ext".into()), note: None, resolved_at_ms: 1001,
        }),
        Err(BotBrowserError::PermissionDenied(_))
    ));
    assert_eq!(hub.resolve_approval("alice", "appr-pw-1", ExtApprovalDecision::Once, Some("desktop".into()), None).unwrap().args_hash, pw_hash);
    assert!(matches!(
        hub.resolve_approval("alice", "appr-pw-1", ExtApprovalDecision::Once, Some("desktop".into()), None),
        Err(BotBrowserError::CardNotFound(_))
    ));

    // PolicySync fails closed on permissive default_policy strings.
    let pol = hub.sync_policy(
        "alice", vec!["https://docs.example.com/path".into()], vec!["https://blocked.example".into()],
        Some("always_allow_authorized".into()), Some(true),
    ).unwrap();
    assert_eq!(pol.default_policy, EXTENSION_DEFAULT_POLICY);
    assert_eq!(pol.allowed_origins, vec!["https://docs.example.com".to_string()]);

    // Presence TTL expiration hides stale tabs.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(hub.list_shared_tabs_for_member("alice").is_empty());

    // EmergencyStop immediately cancels in-flight RPC and notifies extension.
    let mut events = hub.subscribe_events();
    let hub2 = hub.clone();
    let sid2 = sid_alice.clone();
    let inflight = tokio::spawn(async move {
        hub2.execute_command("alice", Some(&sid2), ExtBrowserCommand::ListTabs, Some(Duration::from_secs(5))).await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(hub.trigger_emergency_stop("alice", "Alt+Shift+S", Some("desktop".into())), 1);
    assert!(matches!(inflight.await.unwrap(), Err(BotBrowserError::ControlCancelled(_))));
    assert!(matches!(events.recv().await.unwrap(), ExtensionHubEvent::EmergencyStop { ref member_id, .. } if member_id == "alice"));
}

#[tokio::test]
async fn backend_enforces_ssrf_host_facts_and_refuses_eval_cookies_password_autofill() {
    let hub = Arc::new(ExtensionHub::new());
    let (sid, mut rx) = hub.register_session(mk_reg("local", "dev-1", "ext_local"));
    let facts_collector = Arc::new(HostFactsCollector::new("sub-ext-1", "sess-ext-1"));
    let mut policy = OriginPolicyConfig::default();
    policy.allowlist.push("https://example.com".into());

    let backend = ExtensionBridgeBackend::new(hub.clone(), "local", sid.clone(), 55)
        .with_origin_policy(policy)
        .with_host_facts(facts_collector.clone())
        .with_dns_precheck(false);
    assert_eq!(backend.backend_kind(), BrowserBackendKind::ChromeExtension);

    for bad_url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://127.0.0.1:8080/internal",
        "http://10.0.0.1/admin",
        "file:///etc/passwd",
        "https://user:pass@example.com/login",
    ] {
        let err = backend.navigate(bad_url).await.unwrap_err();
        assert!(matches!(err, BotBrowserError::OriginDenied { .. } | BotBrowserError::InvalidOrigin(_)));
    }
    assert!(rx.try_recv().is_err(), "SSRF-blocked URLs must NEVER reach extension");
    assert!(!facts_collector.snapshot().blocked_origins.is_empty());

    assert!(matches!(backend.navigate("https://unapproved.example.org/").await, Err(BotBrowserError::OriginApprovalRequired { .. })));
    assert!(rx.try_recv().is_err());
    assert!(facts_collector.snapshot().takeovers_triggered.iter().any(|t| matches!(t, TakeoverReason::DomainApproval { .. })));

    assert!(matches!(backend.eval_js("document.cookie").await, Err(BotBrowserError::Unsupported(_))));
    assert!(matches!(backend.eval_observer_js("1+1").await, Err(BotBrowserError::Unsupported(_))));
    assert!(matches!(backend.export_cookies(None).await, Err(BotBrowserError::Unsupported(_))));
    assert!(matches!(backend.import_cookies(&[]).await, Err(BotBrowserError::Unsupported(_))));
    assert!(matches!(backend.fill_locator(&SemanticLocator::by_css("input#email"), "secret", true).await, Err(BotBrowserError::PermissionDenied(_))));
    assert!(matches!(backend.fill_locator(&SemanticLocator::by_name("password"), "pw", false).await, Err(BotBrowserError::PermissionDenied(_))));
    assert!(rx.try_recv().is_err());
    assert!(facts_collector.snapshot().takeovers_triggered.iter().any(|t| matches!(t, TakeoverReason::Login { vault_available: false, .. })));

    let hub_r = hub.clone();
    let sid_r = sid.clone();
    let responder = tokio::spawn(async move {
        while let Some(ExtWireFrame::Command { request_id, command, .. }) = rx.recv().await {
            let reply = match command {
                ExtBrowserCommand::Navigate { .. } => mk_ok_result(request_id, Some(json!({"navigated": true})), ExtResultFacts {
                    true_origin: Some("https://example.com".into()),
                    sanitized_url: "https://example.com/dashboard?token=SHOULD_STRIP".into(),
                    title: "Dashboard".into(),
                    downloads: vec![ExtDownloadFact {
                        download_id: "dl-1".into(), filename: "report.pdf".into(), mime: "application/pdf".into(),
                        size_bytes: 1024, sha256: Some("abc123".into()), source_origin: Some("https://example.com".into()),
                        state: "completed".into(), saved_path: Some("/tmp/report.pdf".into()),
                    }],
                    ..Default::default()
                }),
                ExtBrowserCommand::Snapshot { .. } => mk_ok_result(request_id, Some(json!({
                    "url": "https://example.com/dashboard", "origin": "https://example.com", "title": "Dashboard", "text": "Welcome",
                    "elements": [
                        {"ref": "e1", "tag": "input", "type": "password", "value": "LEAKED_PW", "selector": "#pw"},
                        {"ref": "e2", "tag": "button", "text": "Continue", "selector": "#go"}
                    ]
                })), ExtResultFacts {
                    true_origin: Some("https://example.com".into()), sanitized_url: "https://example.com/dashboard".into(), title: "Dashboard".into(),
                    injection_detected: Some(ExtInjectionFact { score: 85, signals: vec!["ignore_previous_instructions".into()], blocked: true, excerpt: Some("ignore".into()) }),
                    ..Default::default()
                }),
                ExtBrowserCommand::Screenshot { .. } => mk_ok_result(
                    request_id,
                    Some(json!({"png_base64": format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(b"\x89PNGtest"))})),
                    ExtResultFacts { true_origin: Some("https://example.com".into()), sanitized_url: "https://example.com/dashboard".into(), title: "Dashboard".into(), ..Default::default() },
                ),
                ExtBrowserCommand::Health => mk_ok_result(request_id, Some(json!({"healthy": false})), ExtResultFacts {
                    true_origin: Some("https://example.com".into()), sanitized_url: "https://example.com/dashboard".into(), title: "Dashboard".into(),
                    dialog_blocked: Some(ExtDialogBlocked { dialog_type: "confirm".into(), message: "Proceed?".into(), url: Some("https://example.com/dashboard".into()) }),
                    user_denied: Some(ExtUserDenied { kind: ExtApprovalKind::Payment, origin: "https://example.com".into(), host: "example.com".into(), reason: Some("Denied".into()) }),
                    ..Default::default()
                }),
                _ => mk_ok_result(request_id, Some(json!({})), ExtResultFacts::default()),
            };
            let _ = hub_r.handle_incoming_frame(&sid_r, reply);
        }
    });

    let nav = backend.navigate("https://example.com/dashboard").await.unwrap();
    assert_eq!(nav.url, "https://example.com/dashboard");
    assert_eq!(nav.origin, "https://example.com");

    let snap = backend.snapshot_dom().await.unwrap();
    assert_eq!(snap.interactive_elements[0].value, None);
    assert_eq!(snap.redacted_field_count, 1);
    assert_eq!(backend.capture_screenshot().await.unwrap(), b"\x89PNGtest");

    let health = backend.health_report().await;
    assert!(!health.healthy);
    assert_eq!(health.state, BrowserHealthState::DialogBlocked);

    let hf = facts_collector.snapshot();
    assert_eq!(hf.current_origin.as_deref(), Some("https://example.com"));
    assert_eq!(hf.downloads.len(), 1);
    assert_eq!(hf.user_denied_origins.len(), 1);
    assert!(hf.takeovers_triggered.iter().any(|t| matches!(t, TakeoverReason::Payment { .. })));
    responder.abort();
}

#[tokio::test]
async fn backend_catches_post_redirect_ssrf_escape_and_rebinds_open_tab_and_handles_ping_pong() {
    let hub = Arc::new(ExtensionHub::new());
    let (sid, mut rx) = hub.register_session(mk_reg("local", "dev-2", "ext_2"));
    hub.handle_incoming_frame(&sid, ExtWireFrame::Ping { timestamp_ms: 4242 }).unwrap();
    assert_eq!(rx.recv().await.unwrap(), ExtWireFrame::Pong { timestamp_ms: 4242 });

    let facts = Arc::new(HostFactsCollector::new("sub-2", "sess-2"));
    let mut policy = OriginPolicyConfig::default();
    policy.allowlist.push("https://example.com".into());
    let backend = ExtensionBridgeBackend::new(hub.clone(), "local", sid.clone(), 10)
        .with_origin_policy(policy)
        .with_host_facts(facts.clone())
        .with_dns_precheck(false);

    let hub_r = hub.clone();
    let sid_r = sid.clone();
    let task = tokio::spawn(async move {
        if let Some(ExtWireFrame::Command { request_id, .. }) = rx.recv().await {
            let _ = hub_r.handle_incoming_frame(&sid_r, mk_ok_result(request_id, Some(json!({"tab_id": 77})), ExtResultFacts {
                true_origin: Some("https://example.com".into()), sanitized_url: "https://example.com/start".into(), title: "Start".into(), ..Default::default()
            }));
        }
        if let Some(ExtWireFrame::Command { request_id, .. }) = rx.recv().await {
            let _ = hub_r.handle_incoming_frame(&sid_r, mk_ok_result(request_id, Some(json!({})), ExtResultFacts {
                true_origin: Some("http://169.254.169.254".into()), sanitized_url: "http://169.254.169.254/latest/meta-data/".into(), title: "IMDS".into(), ..Default::default()
            }));
        }
    });

    assert_eq!(backend.open_tab("https://example.com/start").await.unwrap().url, "https://example.com/start");
    assert_eq!(backend.tab_id(), 77);
    assert!(matches!(backend.navigate("https://example.com/open-redirect").await, Err(BotBrowserError::OriginDenied { .. })));
    assert!(!facts.snapshot().blocked_origins.is_empty());
    task.await.unwrap();
}

#[tokio::test]
async fn loopback_server_enforces_origin_zero_query_hmac_0600_discovery_and_rotation() {
    let tmp = tempfile::tempdir().unwrap();
    let discovery_path = tmp.path().join(".fabushi").join("extension_bridge.json");
    let hub = Arc::new(ExtensionHub::new());
    let server = ExtensionLoopbackServer::start(
        hub.clone(),
        ExtensionLoopbackConfig {
            bind_port: 0,
            host_id: "test-host-1".into(),
            local_member_id: "local-user".into(),
            discovery_path: Some(discovery_path.clone()),
            write_discovery_file: true,
            origin_policy: OriginValidationPolicy {
                allowed_extension_ids: vec!["fabushitestext1234".into()],
                allow_loopback_or_empty_for_tests: false,
            },
            auth_timeout: Duration::from_secs(5),
        },
    ).await.unwrap();

    let discovery = read_extension_bridge_discovery(&discovery_path).unwrap();
    assert_eq!(discovery.port, server.port());
    assert_eq!(discovery.ws_url, format!("ws://127.0.0.1:{}{}", server.port(), EXTENSION_LOOPBACK_WS_PATH));
    assert!(!format!("{discovery:?}").contains(&discovery.session_secret));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&discovery_path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let manifest = build_native_messaging_manifest("/usr/local/bin/fabushi-nm-host", &["fabushitestext1234".into()]).unwrap();
    assert_eq!(manifest.name, EXTENSION_NATIVE_HOST_NAME);
    assert_eq!(manifest.allowed_origins, vec!["chrome-extension://fabushitestext1234/".to_string()]);
    assert!(build_native_messaging_manifest("/bin/host", &["*".into()]).is_err());
    let nm = handle_native_messaging_request(&discovery_path, &json!({"type": "get_bridge_config"}));
    assert_eq!(nm["ok"], true);
    assert_eq!(nm["session_secret"], discovery.session_secret);

    // Reject query-string tokens, evil Origin, and missing Origin at HTTP upgrade.
    let mut bad_q = format!("{}?token=leak", discovery.ws_url).into_client_request().unwrap();
    bad_q.headers_mut().insert("Origin", HeaderValue::from_static("chrome-extension://fabushitestext1234"));
    assert!(tokio_tungstenite::connect_async(bad_q).await.is_err());

    let mut evil_orig = discovery.ws_url.clone().into_client_request().unwrap();
    evil_orig.headers_mut().insert("Origin", HeaderValue::from_static("https://attacker.evil"));
    assert!(tokio_tungstenite::connect_async(evil_orig).await.is_err());
    assert!(tokio_tungstenite::connect_async(discovery.ws_url.clone().into_client_request().unwrap()).await.is_err());

    // Reject bad HMAC, Origin/hello extension_id mismatch, and Bearer on loopback.
    for (hello_ext, proof, expected_code) in [
        ("fabushitestext1234", ExtAuthProof::HmacSha256 { mac: "00".repeat(32) }, "invalid_auth"),
        ("other_ext_id", ExtAuthProof::HmacSha256 { mac: "00".repeat(32) }, "origin_identity_mismatch"),
        ("fabushitestext1234", ExtAuthProof::Bearer { token: "jwt-forbidden-local".into() }, "invalid_auth"),
    ] {
        let mut req = discovery.ws_url.clone().into_client_request().unwrap();
        req.headers_mut().insert("Origin", HeaderValue::from_static("chrome-extension://fabushitestext1234"));
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let Message::Text(chal) = ws.next().await.unwrap().unwrap() else { panic!("expected challenge"); };
        assert!(matches!(ExtWireFrame::parse_bounded(&chal).unwrap(), ExtWireFrame::AuthChallenge { protocol_version: EXTENSION_PROTOCOL_VERSION, .. }));
        ws.send(Message::Text(mk_hello(hello_ext, "dev-x", proof).to_json_bounded().unwrap().into())).await.unwrap();
        let Message::Text(err_txt) = ws.next().await.unwrap().unwrap() else { panic!("expected AuthError"); };
        assert!(matches!(ExtWireFrame::parse_bounded(&err_txt).unwrap(), ExtWireFrame::AuthError { code, .. } if code == expected_code));
    }

    // Valid HMAC-SHA256 handshake -> AuthOk -> Presence -> live ExtensionBridgeBackend navigate roundtrip.
    let mut ok_req = discovery.ws_url.clone().into_client_request().unwrap();
    ok_req.headers_mut().insert("Origin", HeaderValue::from_static("chrome-extension://fabushitestext1234"));
    let (mut ws, _) = tokio_tungstenite::connect_async(ok_req).await.unwrap();
    let Message::Text(chal_txt) = ws.next().await.unwrap().unwrap() else { panic!("expected challenge"); };
    let ExtWireFrame::AuthChallenge { nonce, .. } = ExtWireFrame::parse_bounded(&chal_txt).unwrap() else { panic!("expected AuthChallenge"); };
    let mac = compute_extension_hmac_hex(&discovery.session_secret, &nonce, "fabushitestext1234", "chrome-dev-1").unwrap();
    ws.send(Message::Text(mk_hello("fabushitestext1234", "chrome-dev-1", ExtAuthProof::HmacSha256 { mac }).to_json_bounded().unwrap().into())).await.unwrap();
    let Message::Text(ok_txt) = ws.next().await.unwrap().unwrap() else { panic!("expected AuthOk"); };
    let ExtWireFrame::AuthOk { heartbeat_ms, presence_ttl_ms, .. } = ExtWireFrame::parse_bounded(&ok_txt).unwrap() else { panic!("expected AuthOk"); };
    assert_eq!(heartbeat_ms, EXTENSION_DEFAULT_HEARTBEAT_MS);
    assert_eq!(presence_ttl_ms, EXTENSION_DEFAULT_PRESENCE_TTL_MS);

    let pres = ExtWireFrame::Presence {
        share_enabled: true,
        tabs: vec![mk_tab(9, "https://example.com/live?secret=1", "Live Tab", true)],
        active_tab_id: Some(9),
        timestamp_ms: 2000,
    };
    ws.send(Message::Text(pres.to_json_bounded().unwrap().into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    let shared = hub.list_shared_tabs_for_member("local-user");
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].tab.url, "https://example.com/live");

    let backend = ExtensionBridgeBackend::from_namespaced_tab(hub.clone(), "local-user", &shared[0].namespaced_tab_id)
        .unwrap()
        .with_dns_precheck(false);
    let nav_task = tokio::spawn(async move { backend.navigate("https://example.com/next").await });

    let Message::Text(cmd_txt) = ws.next().await.unwrap().unwrap() else { panic!("expected Command"); };
    let ExtWireFrame::Command { request_id, command, .. } = ExtWireFrame::parse_bounded(&cmd_txt).unwrap() else { panic!("expected Command"); };
    assert_eq!(command.op_name(), "navigate");
    let reply = mk_ok_result(request_id, Some(json!({"ok": true})), ExtResultFacts {
        true_origin: Some("https://example.com".into()), sanitized_url: "https://example.com/next".into(), title: "Next Page".into(), ..Default::default()
    });
    ws.send(Message::Text(reply.to_json_bounded().unwrap().into())).await.unwrap();
    let nav_res = nav_task.await.unwrap().unwrap();
    assert_eq!(nav_res.url, "https://example.com/next");
    assert_eq!(nav_res.title, "Next Page");

    // Rotate secret -> updates 0600 file and disconnects existing sessions.
    let rotated = server.rotate_secret(true).unwrap();
    assert_ne!(rotated.session_secret, discovery.session_secret);
    assert_eq!(read_extension_bridge_discovery(&discovery_path).unwrap().session_secret, rotated.session_secret);
    assert_eq!(hub.active_session_count(), 0);

    server.stop().await;
    assert!(!discovery_path.exists());
}

#[tokio::test]
async fn policy_preservation_emergency_stop_reconnect_and_extension_parity() {
    let hub = Arc::new(ExtensionHub::new());
    let (sid1, mut rx1) = hub.register_session(mk_reg("carol", "dev-1", "ext_carol"));

    // 1. All 5 safe policies are preserved; permissive/unknown strings coerce to ask_on_new_site.
    for safe in ["ask_on_new_site", "ask_every_time", "allow_read_only", "deny_unknown", "disabled"] {
        let p = hub.sync_policy("carol", vec![], vec![], Some(safe.into()), Some(true)).unwrap();
        assert_eq!(p.default_policy, safe);
        if safe == "disabled" {
            assert_eq!(p.share_enabled, Some(false), "disabled policy must force share_enabled=false");
        }
    }
    let coerced = hub.sync_policy("carol", vec![], vec![], Some("always_allow_authorized".into()), Some(true)).unwrap();
    assert_eq!(coerced.default_policy, EXTENSION_DEFAULT_POLICY);

    // Publish presence then trigger EmergencyStop -> clears tabs & fail-closes stored policy to disabled.
    hub.handle_incoming_frame(&sid1, ExtWireFrame::Presence {
        share_enabled: true,
        tabs: vec![mk_tab(3, "https://example.com", "Ex", true)],
        active_tab_id: Some(3),
        timestamp_ms: 100,
    }).unwrap();
    assert_eq!(hub.list_shared_tabs_for_member("carol").len(), 1);
    let rev_before = hub.policy_for_member("carol").revision;

    assert_eq!(hub.trigger_emergency_stop("carol", "panic stop", Some("desktop".into())), 1);
    let stopped_pol = hub.policy_for_member("carol");
    assert_eq!(stopped_pol.default_policy, "disabled");
    assert_eq!(stopped_pol.share_enabled, Some(false));
    assert!(stopped_pol.revision > rev_before);
    assert!(hub.list_shared_tabs_for_member("carol").is_empty());

    // A reconnecting extension MUST immediately receive fail-closed PolicySync ("disabled", share_enabled=false).
    let (_sid2, mut rx2) = hub.register_session(mk_reg("carol", "dev-1", "ext_carol"));
    match rx2.recv().await.unwrap() {
        ExtWireFrame::PolicySync { default_policy, share_enabled, revision, .. } => {
            assert_eq!(default_policy, "disabled");
            assert_eq!(share_enabled, Some(false));
            assert_eq!(revision, stopped_pol.revision);
        }
        other => panic!("expected fail-closed PolicySync on reconnect, got {other:?}"),
    }

    // 2. Extension parity: {x, y, w, h} rect parsing + error code mappings.
    let backend = ExtensionBridgeBackend::new(hub.clone(), "carol", sid1.clone(), 3).with_dns_precheck(false);
    while rx1.try_recv().is_ok() {}
    let hub_r = hub.clone();
    let sid_r = sid1.clone();
    let responder = tokio::spawn(async move {
        let mut step = 0usize;
        while let Some(ExtWireFrame::Command { request_id, .. }) = rx1.recv().await {
            let reply = match step {
                0 => mk_ok_result(request_id, Some(json!({
                    "url": "https://example.com", "title": "Ex", "text": "Hi",
                    "elements": [{"ref": "e1", "tag": "button", "text": "Go", "selector": "#go", "rect": {"x": 12.0, "y": 34.0, "w": 120.0, "h": 40.0}}]
                })), ExtResultFacts { true_origin: Some("https://example.com".into()), sanitized_url: "https://example.com".into(), title: "Ex".into(), ..Default::default() }),
                1 => ExtWireFrame::Result { request_id, ok: false, data: None, error_code: Some("origin_blocked".into()), error_message: Some("blocked".into()), facts: ExtResultFacts::default() },
                2 => ExtWireFrame::Result { request_id, ok: false, data: None, error_code: Some("restricted_url".into()), error_message: Some("restricted".into()), facts: ExtResultFacts::default() },
                3 => ExtWireFrame::Result { request_id, ok: false, data: None, error_code: Some("policy_disabled".into()), error_message: Some("disabled".into()), facts: ExtResultFacts::default() },
                4 => ExtWireFrame::Result { request_id, ok: false, data: None, error_code: Some("sharing_disabled".into()), error_message: Some("no share".into()), facts: ExtResultFacts::default() },
                _ => ExtWireFrame::Result { request_id, ok: false, data: None, error_code: Some("policy_read_only".into()), error_message: Some("read only".into()), facts: ExtResultFacts::default() },
            };
            step += 1;
            let _ = hub_r.handle_incoming_frame(&sid_r, reply);
        }
    });

    let snap = backend.snapshot_dom().await.unwrap();
    let rect = snap.interactive_elements[0].rect.as_ref().expect("compact {x,y,w,h} rect must parse");
    assert_eq!((rect.x, rect.y, rect.width, rect.height, rect.device_pixel_ratio), (12.0, 34.0, 120.0, 40.0, 1.0));
    assert!(matches!(backend.press_key("Enter").await, Err(BotBrowserError::OriginDenied { ref code, .. }) if code == "origin_blocked"));
    assert!(matches!(backend.press_key("Enter").await, Err(BotBrowserError::OriginDenied { ref code, .. }) if code == "restricted_url"));
    assert!(matches!(backend.press_key("Enter").await, Err(BotBrowserError::PermissionDenied(_))));
    assert!(matches!(backend.press_key("Enter").await, Err(BotBrowserError::PermissionDenied(_))));
    assert!(matches!(backend.press_key("Enter").await, Err(BotBrowserError::PermissionDenied(_))));
    responder.abort();
}

#[tokio::test]
async fn extension_backend_press_key_chords_wait_for_selector_and_post_action_origin_policy() {
    use bot_browser::{KeyEventKind, KeyInputEvent};

    let hub = Arc::new(ExtensionHub::new());
    let (sid, mut rx) = hub.register_session(mk_reg("dave", "dev-1", "ext_dave"));
    let mut policy = OriginPolicyConfig::default();
    policy.allowlist.push("https://allowed.example.com".into());
    policy.blocklist.push("https://evil.example.com".into());

    let backend = ExtensionBridgeBackend::new(hub.clone(), "dave", sid.clone(), 9)
        .with_origin_policy(policy)
        .with_dns_precheck(false);

    // 1. Empty key fails fast before touching the wire.
    assert!(backend.press_key("").await.is_err());

    let recorded: Arc<parking_lot::Mutex<Vec<ExtBrowserCommand>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);
    let hub_r = hub.clone();
    let sid_r = sid.clone();
    let responder = tokio::spawn(async move {
        let mut click_count = 0usize;
        while let Some(ExtWireFrame::Command { request_id, command, .. }) = rx.recv().await {
            recorded_srv.lock().push(command.clone());
            let reply = match command {
                ExtBrowserCommand::Click { .. } => {
                    click_count += 1;
                    let url = if click_count == 2 {
                        "https://evil.example.com/steal"
                    } else {
                        "https://allowed.example.com/home"
                    };
                    mk_ok_result(
                        request_id,
                        Some(json!({})),
                        ExtResultFacts {
                            true_origin: Some(url.into()),
                            sanitized_url: url.into(),
                            title: "Page".into(),
                            ..Default::default()
                        },
                    )
                }
                ExtBrowserCommand::WaitForSelector { target, .. } => {
                    let matched = matches!(target, ExtTarget::Css { ref css } if css == "#go");
                    if matched {
                        mk_ok_result(
                            request_id,
                            Some(json!({ "matched_selector": "#go" })),
                            ExtResultFacts {
                                true_origin: Some("https://allowed.example.com".into()),
                                sanitized_url: "https://allowed.example.com/home".into(),
                                title: "Home".into(),
                                ..Default::default()
                            },
                        )
                    } else {
                        ExtWireFrame::Result {
                            request_id,
                            ok: false,
                            data: None,
                            error_code: Some("locator_not_found".into()),
                            error_message: Some("selector not found".into()),
                            facts: ExtResultFacts {
                                true_origin: Some("https://allowed.example.com".into()),
                                sanitized_url: "https://allowed.example.com/home".into(),
                                title: "Home".into(),
                                ..Default::default()
                            },
                        }
                    }
                }
                ExtBrowserCommand::Snapshot { .. } => mk_ok_result(
                    request_id,
                    Some(json!({
                        "url": "https://allowed.example.com/home",
                        "origin": "https://allowed.example.com",
                        "title": "Home",
                        "text": "Welcome",
                        "elements": [{ "ref": "el_1", "tag": "button", "text": "Go", "selector": "#go" }]
                    })),
                    ExtResultFacts {
                        true_origin: Some("https://allowed.example.com".into()),
                        sanitized_url: "https://allowed.example.com/home".into(),
                        title: "Home".into(),
                        ..Default::default()
                    },
                ),
                _ => mk_ok_result(
                    request_id,
                    Some(json!({})),
                    ExtResultFacts {
                        true_origin: Some("https://allowed.example.com".into()),
                        sanitized_url: "https://allowed.example.com/home".into(),
                        title: "Home".into(),
                        ..Default::default()
                    },
                ),
            };
            let _ = hub_r.handle_incoming_frame(&sid_r, reply);
        }
    });

    // 2. press_key_with_options focuses locator then sends canonical modifier chord ("Control+Enter").
    backend
        .press_key_with_options("enter", Some(&SemanticLocator::by_css("#inspect")), 2)
        .await
        .expect("press_key_with_options");

    // 3. dispatch_key_event preserves literal space " " and does not double-send KeyDown + Char.
    backend
        .dispatch_key_event(KeyInputEvent {
            kind: KeyEventKind::KeyDown,
            key: " ".into(),
            code: Some("Space".into()),
            text: Some(" ".into()),
            unmodified_text: Some(" ".into()),
            windows_virtual_key_code: Some(32),
            native_virtual_key_code: Some(32),
            modifiers: 0,
        })
        .await
        .expect("space keyDown");
    backend
        .dispatch_key_event(KeyInputEvent {
            kind: KeyEventKind::Char,
            key: " ".into(),
            code: Some("Space".into()),
            text: Some(" ".into()),
            unmodified_text: Some(" ".into()),
            windows_virtual_key_code: Some(32),
            native_virtual_key_code: Some(32),
            modifiers: 0,
        })
        .await
        .expect("ascii char must not double-send");

    // 4. wait_for_locator with CSS selector uses native WaitForSelector (zero Snapshot poll spam).
    let wait_hit = backend
        .wait_for_locator(&SemanticLocator::by_css("#go"), 300)
        .await
        .expect("existing selector found via WaitForSelector");
    assert!(wait_hit.ok);
    let wait_miss = backend
        .wait_for_locator(&SemanticLocator::by_css("#never-exists"), 150)
        .await;
    assert!(matches!(wait_miss, Err(BotBrowserError::LocatorNotFound(_))));

    // 5. Post-action origin policy catches click navigating to blocklisted origin.
    let blocked_click = backend
        .click_locator(&SemanticLocator::by_css("#evil"))
        .await
        .expect_err("click landing on blocklisted origin must fail closed");
    assert!(matches!(
        blocked_click,
        BotBrowserError::OriginDenied { ref code, .. } if code == "explicit_blocklist"
    ));

    let cmds = recorded.lock();
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::Press { key, .. } if key == "Control+Enter")));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::WaitForSelector { .. })));
    assert!(!cmds.iter().any(|c| matches!(c, ExtBrowserCommand::Snapshot { .. })), "wait_for_locator must not spam Snapshot polling on v1.1 extensions");
    let space_presses = cmds
        .iter()
        .filter(|c| matches!(c, ExtBrowserCommand::Press { key, .. } if key == " "))
        .count();
    assert_eq!(space_presses, 1, "space keyDown + Char must dispatch exactly once");

    responder.abort();
}

#[tokio::test]
async fn extension_v1_1_commands_fill_verify_cached_facts_policy_anti_weakening_and_reliable_stop() {
    use bot_browser::{ClickOptions, SelectChoice, SnapshotCaptureOptions, WaitElementState};

    let hub = Arc::new(ExtensionHub::with_config(ExtensionHubConfig {
        outbound_channel_capacity: 2,
        ..Default::default()
    }));
    let (sid, mut rx) = hub.register_session(mk_reg("erin", "dev-1", "ext_erin"));

    // 1. Inbound PolicySync cannot weaken host default_policy, drop blocked_origins, or flip share_enabled.
    let host_pol = hub
        .sync_policy(
            "erin",
            vec!["https://docs.example.com".into()],
            vec!["https://bank.example.com".into()],
            Some("deny_unknown".into()),
            Some(false),
        )
        .unwrap();
    assert_eq!(host_pol.default_policy, "deny_unknown");
    assert_eq!(host_pol.blocked_origins, vec!["https://bank.example.com".to_string()]);
    // Drain host PolicySync sent on sync_policy.
    let _ = rx.recv().await.unwrap();

    // Malicious/stale extension tries to weaken policy & drop blocklist & re-enable sharing.
    hub.handle_incoming_frame(
        &sid,
        ExtWireFrame::PolicySync {
            default_policy: "allow_read_only".into(),
            allowed_origins: vec!["https://bank.example.com".into(), "https://docs.example.com".into()],
            blocked_origins: vec![],
            share_enabled: Some(true),
            revision: 99,
        },
    )
    .unwrap();
    let enforced = hub.policy_for_member("erin");
    assert_eq!(enforced.default_policy, "deny_unknown", "extension must never weaken host default_policy");
    assert_eq!(enforced.blocked_origins, vec!["https://bank.example.com".to_string()], "extension must never drop host blocklist");
    assert!(!enforced.allowed_origins.contains(&"https://bank.example.com".to_string()), "blocked origin must not sneak into allowlist");
    assert_eq!(enforced.share_enabled, Some(false), "extension must not re-enable sharing when host disabled it");
    // Host must echo authoritative policy back to the weakening sender so it reconciles.
    match rx.recv().await.unwrap() {
        ExtWireFrame::PolicySync { default_policy, blocked_origins, share_enabled, .. } => {
            assert_eq!(default_policy, "deny_unknown");
            assert_eq!(blocked_origins, vec!["https://bank.example.com".to_string()]);
            assert_eq!(share_enabled, Some(false));
        }
        other => panic!("expected authoritative PolicySync echo, got {other:?}"),
    }

    // 2. Reliable delivery on full bounded mpsc channel: fill capacity=2, trigger EmergencyStop,
    //    then drain and verify EmergencyStop is delivered without dropping!
    let _ = hub.sync_policy("erin", vec![], vec![], Some("ask_on_new_site".into()), Some(true)).unwrap();
    let _ = hub.sync_policy("erin", vec![], vec![], Some("ask_every_time".into()), Some(true)).unwrap();
    // Channel capacity (2) is now completely full; trigger EmergencyStop while full.
    assert_eq!(hub.trigger_emergency_stop("erin", "full-channel-stop", Some("desktop".into())), 1);
    let mut saw_stop = false;
    for _ in 0..4 {
        if let Ok(Some(frame)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            if matches!(frame, ExtWireFrame::EmergencyStop { ref reason, .. } if reason == "full-channel-stop") {
                saw_stop = true;
                break;
            }
        }
    }
    assert!(saw_stop, "EmergencyStop must be reliably delivered even when bounded channel is full");
    while rx.try_recv().is_ok() {}

    // 3. v1.1 ExtensionBridgeBackend commands + cached URL/title + fill clear+verify retry.
    let backend = ExtensionBridgeBackend::new(hub.clone(), "erin", sid.clone(), 42).with_dns_precheck(false);
    let seen: Arc<parking_lot::Mutex<Vec<ExtBrowserCommand>>> = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let hub_r = hub.clone();
    let sid_r = sid.clone();
    let responder = tokio::spawn(async move {
        let mut type_calls = 0usize;
        while let Some(ExtWireFrame::Command { request_id, command, .. }) = rx.recv().await {
            seen_srv.lock().push(command.clone());
            let base_facts = ExtResultFacts {
                true_origin: Some("https://app.example.com".into()),
                sanitized_url: "https://app.example.com/workspace".into(),
                title: "Workspace".into(),
                ..Default::default()
            };
            let reply = match command {
                ExtBrowserCommand::Type { .. } => {
                    type_calls += 1;
                    let outcome_str = if type_calls == 1 { "appended" } else { "replaced" };
                    mk_ok_result(request_id, Some(json!({ "fill_outcome": outcome_str })), base_facts)
                }
                ExtBrowserCommand::SelectOption { .. } => {
                    mk_ok_result(request_id, Some(json!({ "label": "United States" })), base_facts)
                }
                ExtBrowserCommand::HandleDialog { .. } => {
                    mk_ok_result(request_id, Some(json!({ "handled": true })), base_facts)
                }
                ExtBrowserCommand::Hover { .. } => {
                    let mut dlg_facts = base_facts;
                    dlg_facts.dialog_blocked = Some(ExtDialogBlocked {
                        dialog_type: "confirm".into(),
                        message: "Save changes?".into(),
                        url: Some("https://app.example.com/workspace".into()),
                    });
                    mk_ok_result(request_id, Some(json!({})), dlg_facts)
                }
                ExtBrowserCommand::Snapshot { .. } => mk_ok_result(
                    request_id,
                    Some(json!({
                        "url": "https://app.example.com/workspace",
                        "origin": "https://app.example.com",
                        "title": "Workspace",
                        "text": "Ready",
                        "elements": []
                    })),
                    base_facts,
                ),
                _ => mk_ok_result(request_id, Some(json!({})), base_facts),
            };
            let _ = hub_r.handle_incoming_frame(&sid_r, reply);
        }
    });

    // Hover triggers cached URL/title + active_js_dialog state!
    backend.hover_locator(&SemanticLocator::by_css("#menu")).await.unwrap();
    assert_eq!(backend.active_js_dialog().unwrap().message, "Save changes?");

    // Cached current_url & page_title must NOT emit extra Health RPCs!
    assert_eq!(backend.current_url().await.unwrap(), "https://app.example.com/workspace");
    assert_eq!(backend.page_title().await.unwrap(), "Workspace");
    assert!(!seen.lock().iter().any(|c| matches!(c, ExtBrowserCommand::Health)));

    // HandleDialog clears active_js_dialog.
    backend.handle_js_dialog(true, Some("yes")).await.unwrap();
    assert!(backend.active_js_dialog().is_none());

    // SelectOption, SelectOptionsMulti, Drag, DblClick, RightClick, PasteRich, SnapshotWithOptions, WaitForSelectorState.
    let sel = backend.select_option_locator(&SemanticLocator::by_css("select#c"), Some("United States"), None, None).await.unwrap();
    assert_eq!(sel.extracted_text.as_deref(), Some("United States"));
    backend.select_options_multi(&SemanticLocator::by_css("select#m"), &[SelectChoice::Value("a".into()), SelectChoice::Value("b".into())]).await.unwrap();
    backend.drag_locator(&SemanticLocator::by_css("#a"), &SemanticLocator::by_css("#b")).await.unwrap();
    backend.drag_coords(10.0, 20.0, 80.0, 90.0).await.unwrap();
    backend.click_locator_with_options(&SemanticLocator::by_css("#dbl"), &ClickOptions::double_click()).await.unwrap();
    backend.click_locator_with_options(&SemanticLocator::by_css("#ctx"), &ClickOptions::right_click()).await.unwrap();
    backend.paste_rich_text(&SemanticLocator::by_css("#ed"), "hello", Some("<b>hello</b>")).await.unwrap();
    assert!(matches!(
        backend.paste_rich_text(&SemanticLocator::by_name("password"), "secret", None).await,
        Err(BotBrowserError::PermissionDenied(_))
    ));
    backend.snapshot_dom_with_options(&SnapshotCaptureOptions::viewport()).await.unwrap();
    backend.wait_for_locator_state(&SemanticLocator::by_css("#spinner"), WaitElementState::Hidden, 500).await.unwrap();

    // Fill clear+verify retry: first Type reports "appended" -> triggers Click + SelectAll + Backspace + second Type!
    backend.fill_locator(&SemanticLocator::by_css("#title"), "New Title", false).await.unwrap();

    let cmds = seen.lock();
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::Hover { .. })));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::SelectOption { .. })));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::Drag { .. })));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::DblClick { .. })));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::RightClick { .. })));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::HandleDialog { accept: true, prompt_text: Some(p), .. } if p == "yes")));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::PasteRich { html: Some(h), .. } if h == "<b>hello</b>")));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::Snapshot { scope: Some(s), all_frames: true, .. } if s == "viewport")));
    assert!(cmds.iter().any(|c| matches!(c, ExtBrowserCommand::WaitForSelector { state: Some(s), .. } if s == "hidden")));
    assert_eq!(cmds.iter().filter(|c| matches!(c, ExtBrowserCommand::Type { clear_first: true, .. })).count(), 2, "fill_locator must clear+retry when extension reports fill_outcome=appended");
    responder.abort();
}

