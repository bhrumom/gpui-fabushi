use std::collections::BTreeMap;

use fabushi_app_sdk::prelude::*;
use serde_json::{Value, json};

#[derive(Default)]
struct EchoMiniApp {
    count: u64,
}

impl FabushiWasmApp for EchoMiniApp {
    fn app_id(&self) -> &'static str {
        "com.example.echo"
    }

    fn list_tools(&self) -> Vec<WasmToolDescriptor> {
        vec![WasmToolDescriptor {
            name: "ping".to_string(),
            description: "Ping tool".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }]
    }

    fn handle_tool(&mut self, call: WasmToolCall) -> Result<Value, String> {
        if call.tool == "ping" {
            self.count += 1;
            Ok(json!({ "pong": self.count }))
        } else {
            Err("unknown tool".to_string())
        }
    }

    fn handle_slash(&mut self, call: WasmSlashCall) -> Result<Value, String> {
        if call.command == "/ping" {
            self.count += 1;
            Ok(json!({ "echo": call.args, "count": self.count }))
        } else {
            Err("unknown slash".to_string())
        }
    }

    fn render_ui(&self, surface: &str) -> UiSchema {
        UiSchemaBuilder::new("Echo App")
            .subtitle(surface)
            .counter("pings", "Pings", self.count as i64, Some(0), Some(100))
            .build()
    }
}

#[test]
fn manifest_builder_validates_and_computes_permission_diff() {
    let v1 = ManifestBuilder::new("com.example.zen", "zen", "Zen", "1.0.0")
        .description("Zen v1")
        .trust_tier(TrustTier::Verified)
        .require_capability("storage.local")
        .allow_host("api.example.com")
        .build_validated()
        .expect("v1 valid");

    let v2_same = ManifestBuilder::new("com.example.zen", "zen", "Zen", "1.0.1")
        .description("Zen patch")
        .trust_tier(TrustTier::Verified)
        .require_capability("storage.local")
        .allow_host("api.example.com")
        .build_validated()
        .expect("v2 valid");

    let diff_safe = compute_permission_diff(&v1, &v2_same);
    assert!(!diff_safe.requires_user_approval);

    let v2_escalated = ManifestBuilder::new("com.example.zen", "zen", "Zen", "1.1.0")
        .description("Zen with extra host & capability")
        .trust_tier(TrustTier::Community)
        .require_capability("storage.local")
        .require_capability("vault.secrets")
        .allow_host("api.example.com")
        .allow_host("extra.example.com")
        .build_validated()
        .expect("v2 escalated valid");

    let diff_escalated = compute_permission_diff(&v1, &v2_escalated);
    assert!(diff_escalated.requires_user_approval);
    assert_eq!(diff_escalated.added_required, vec!["vault.secrets"]);
    assert_eq!(diff_escalated.added_hosts, vec!["extra.example.com"]);
    assert_eq!(
        diff_escalated.trust_tier_changed,
        Some(TrustTierChange {
            from: TrustTier::Verified,
            to: TrustTier::Community,
            downgraded: true,
        })
    );
    let diff_wire = serde_json::to_value(&diff_escalated).unwrap();
    assert_eq!(diff_wire["trustTierChanged"]["from"], "verified");
    assert_eq!(diff_wire["trustTierChanged"]["to"], "community");
    assert_eq!(diff_wire["trustTierChanged"]["downgraded"], true);

    let mut v2_subdomains = v2_same.clone();
    v2_subdomains.network.allow_subdomains = true;
    let diff_sub = compute_permission_diff(&v1, &v2_subdomains);
    assert!(diff_sub.requires_user_approval);
    assert_eq!(diff_sub.added_hosts, vec!["*.api.example.com"]);
}

#[test]
fn manifest_validator_rejects_invalid_ids_and_unknown_capabilities() {
    let bad = ManifestBuilder::new("NotReverseDNS", "bad-slug-", "", "1.0")
        .require_capability("root.exec")
        .allow_host("https://evil.com/path")
        .allow_host("0177.0.0.1")
        .allow_host("2130706433")
        .allow_host("0x7f000001")
        .allow_host("127.1")
        .allow_host("example.com.")
        .allow_host("foo.123")
        .build();
    let errs = validate_manifest(&bad).expect_err("must reject invalid manifest");
    assert!(errs.len() >= 11, "expected all obfuscated hosts & fields rejected: {errs:?}");

    // Optional leading '/' in slashCommands matches Contract #6 ("dharma" and "/dharma").
    let ok = ManifestBuilder::new("com.example.dharma", "dharma", "Dharma", "1.0.0")
        .slash_command(SlashCommandItem {
            command: "dharma".to_string(),
            description: "Bare slash command without leading slash".to_string(),
            args_hint: None,
            handler: "slash:dharma".to_string(),
        })
        .slash_command(SlashCommandItem {
            command: "/zen".to_string(),
            description: "Slash command with leading slash".to_string(),
            args_hint: None,
            handler: "slash:zen".to_string(),
        })
        .allow_host("api.fabushi.app")
        .build_validated();
    assert!(ok.is_ok(), "both bare and '/'-prefixed slash commands must validate: {ok:?}");
}

#[test]
fn host_bridge_v1_codecs_and_error_codes_roundtrip() {
    let mut rpc = HostRpcBuilder::new("com.fabushi.global-dharma");
    let mut items = BTreeMap::new();
    items.insert("sutra".to_string(), "心经".to_string());
    let req = rpc.storage_sync_set(items);
    assert_eq!(req.protocol, HOST_PROTOCOL_V1);
    assert_eq!(req.method, "storage.sync.set");

    let wire = serde_json::to_string(&req).unwrap();
    let decoded: HostBridgeRequest = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded, req);

    let ok_resp = HostBridgeResponse::ok(&req.id, json!({ "saved": 1 }));
    assert_eq!(ok_resp.into_result().unwrap()["saved"], 1);

    let err_resp = HostBridgeResponse::err(
        &req.id,
        HostBridgeError::new(HostErrorCode::PermissionDenied, "storage.sync not granted"),
    );
    let err = err_resp.into_result().unwrap_err();
    assert_eq!(err.code, -32001);
    assert_eq!(err.kind, "PERMISSION_DENIED");
    assert_eq!(
        HostErrorCode::from_code(err.code),
        Some(HostErrorCode::PermissionDenied)
    );

    let caps = HostCapabilitiesSnapshot {
        protocol: HOST_PROTOCOL_V1.to_string(),
        platform: "desktop".to_string(),
        host_api_version: HOST_API_V1.to_string(),
        offline_mode: true,
        granted_capabilities: vec!["storage.local".to_string(), "ai.tools".to_string()],
        unsupported_capabilities: vec!["ui.haptics".to_string()],
        allowed_hosts: vec!["dharma.fabushi.app".to_string()],
        ai_tools_enabled: true,
        takeover_active: false,
    };
    assert!(caps.supports("storage.local"));
    assert!(!caps.supports("ui.haptics"));
    assert!(caps.prefers_offline_storage());
}

#[test]
fn declarative_ui_builder_and_wasm_router_work_end_to_end() {
    let ui = UiSchemaBuilder::new("全球法布施")
        .subtitle("Offline card")
        .header("h1", "Merit Card", Some("Live"))
        .badge("b1", "Mode", "Offline", Some("gold"))
        .select("sutra", "Sutra", "心经", &["心经", "金刚经"])
        .toggle("loop", "Loop", true)
        .text_input("country", "Country", "ALL", Some("CN/US/ALL"))
        .button("btn", "Rejoice", "rejoice")
        .main_button("Dedicate", "dedicate_merit")
        .secondary_button("Share", "share_card", true)
        .copilot_suggestion("/dharma 心经 ALL")
        .build();
    let ui_json = serde_json::to_value(&ui).unwrap();
    assert_eq!(ui_json["widgets"].as_array().unwrap().len(), 6);
    assert_eq!(ui_json["main_button"]["action_id"], "dedicate_merit");
    assert_eq!(ui_json["secondary_button"]["sends_data"], true);

    let mut router = WasmAppRouter::new(EchoMiniApp::default());
    let tools: Value = serde_json::from_str(&router.list_tools_json()).unwrap();
    assert_eq!(tools["tools"][0]["name"], "ping");

    let res: Value =
        serde_json::from_str(&router.dispatch_tool_json(r#"{"tool":"ping","args":{}}"#)).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["result"]["pong"], 1);

    let slash: Value = serde_json::from_str(
        &router.dispatch_slash_json(r#"{"command":"/ping","args":"hello"}"#),
    )
    .unwrap();
    assert_eq!(slash["result"]["count"], 2);
    assert_eq!(slash["result"]["echo"], "hello");

    let exported_ui: UiSchema =
        serde_json::from_str(&router.export_ui_json("context_inspector")).unwrap();
    assert_eq!(exported_ui.subtitle, "context_inspector");
    assert_eq!(exported_ui.widgets[0].count, 2);

    // Contract #6 unified `fabushi_app_invoke` routing (`ai_tool`, `slash_command`, `render_ui`, `event`).
    let inv_tool: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"ai_tool","tool":"ping","args":{}}"#),
    )
    .unwrap();
    assert_eq!(inv_tool["ok"], true);
    assert_eq!(inv_tool["result"]["pong"], 3);

    let inv_slash: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"slash_command","command":"/ping","args":"v1"}"#),
    )
    .unwrap();
    assert_eq!(inv_slash["ok"], true);
    assert_eq!(inv_slash["result"]["count"], 4);

    let inv_ui: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"render_ui","surface":"message_card"}"#),
    )
    .unwrap();
    assert_eq!(inv_ui["ok"], true);
    assert_eq!(inv_ui["result"]["subtitle"], "message_card");

    let inv_ev: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"event","event":"host.themeChanged","payload":{}}"#),
    )
    .unwrap();
    assert_eq!(inv_ev["ok"], true);
    assert_eq!(inv_ev["result"]["acknowledged"], true);
}

#[test]
fn identity_and_payment_capabilities_validate_and_trigger_permission_diff() {
    assert_eq!(CANONICAL_APP_CAPABILITIES.len(), 26);
    for cap in [
        "identity.read",
        "identity.profile",
        "identity.email",
        "identity.phone",
        "payments",
    ] {
        assert!(
            is_canonical_capability(cap),
            "expected canonical capability {cap}"
        );
    }
    assert!(is_high_risk_capability("payments"));
    assert!(is_high_risk_capability("identity.email"));
    assert!(is_high_risk_capability("identity.phone"));
    assert!(!is_high_risk_capability("identity.profile"));

    let v1 = ManifestBuilder::new("com.example.shop", "shop", "Shop", "1.0.0")
        .description("Shop v1")
        .require_capability("identity.read")
        .build_validated()
        .expect("v1 valid");

    let v2 = ManifestBuilder::new("com.example.shop", "shop", "Shop", "1.1.0")
        .description("Shop with identity scopes and payments")
        .require_capability("identity.read")
        .require_capability("identity.profile")
        .require_capability("payments")
        .optional_capability("identity.email")
        .optional_capability("identity.phone")
        .build_validated()
        .expect("v2 valid");

    let diff = compute_permission_diff(&v1, &v2);
    assert!(diff.requires_user_approval);
    assert_eq!(diff.added_required, vec!["identity.profile", "payments"]);
    assert_eq!(diff.added_optional, vec!["identity.email", "identity.phone"]);
}

#[test]
fn auth_and_payments_bridge_rpc_builders_error_codes_and_codecs_roundtrip() {
    let error_cases = [
        (HostErrorCode::AuthCancelled, -32010, "AUTH_CANCELLED"),
        (HostErrorCode::ScopeDenied, -32011, "SCOPE_DENIED"),
        (HostErrorCode::PaymentCancelled, -32012, "PAYMENT_CANCELLED"),
        (HostErrorCode::PaymentFailed, -32013, "PAYMENT_FAILED"),
        (HostErrorCode::ComplianceBlocked, -32014, "COMPLIANCE_BLOCKED"),
    ];
    for (variant, expected_code, expected_kind) in error_cases {
        assert_eq!(variant.code(), expected_code);
        assert_eq!(variant.kind(), expected_kind);
        assert_eq!(HostErrorCode::from_code(expected_code), Some(variant));
    }

    assert_eq!(EVENT_HOST_INVOICE_CLOSED, "host.invoiceClosed");
    assert_eq!(EVENT_HOST_AUTH_SCOPE_CHANGED, "host.authScopeChanged");
    assert_eq!(MiniAppAuthScope::WriteToPm.as_str(), "write_to_pm");
    assert_eq!(MiniAppPaymentRail::Alipay.as_str(), "alipay");
    assert_eq!(MiniAppGoodsType::Digital.as_str(), "digital");
    assert_eq!(MiniAppOrderStatus::PartiallyRefunded.as_str(), "partially_refunded");

    let mut rpc = HostRpcBuilder::new("com.cloudbrew.coffee");

    let req_init = rpc.auth_get_init_data();
    assert_eq!(req_init.method, "auth.getInitData");
    assert_eq!(req_init.params, json!({}));

    let req_login = rpc.auth_login(&AuthLoginParams {
        code_challenge: Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_string()),
        code_challenge_method: None,
        state: Some("csrf_42".to_string()),
    });
    assert_eq!(req_login.method, "auth.login");
    assert_eq!(
        req_login.params,
        json!({
            "codeChallenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            "codeChallengeMethod": "S256",
            "state": "csrf_42"
        })
    );

    let req_scope = rpc.auth_request_scope(&["profile", "email"], Some("Receipt delivery"));
    assert_eq!(req_scope.method, "auth.requestScope");
    assert_eq!(
        req_scope.params,
        json!({ "scopes": ["profile", "email"], "reason": "Receipt delivery" })
    );

    let req_get_scopes = rpc.auth_get_scopes();
    assert_eq!(req_get_scopes.method, "auth.getScopes");

    let req_pay = rpc.payments_request_payment("eyJ_pay_tok", Some(MiniAppPaymentRail::Stars));
    assert_eq!(req_pay.method, "payments.requestPayment");
    assert_eq!(
        req_pay.params,
        json!({ "payToken": "eyJ_pay_tok", "preferredRail": "stars" })
    );

    let req_status = rpc.payments_get_order_status("ord_mapp_01");
    assert_eq!(req_status.method, "payments.getOrderStatus");
    assert_eq!(req_status.params, json!({ "orderId": "ord_mapp_01" }));

    let req_sub = rpc.payments_request_subscription("eyJ_sub_tok", None);
    assert_eq!(req_sub.method, "payments.requestSubscription");
    assert_eq!(req_sub.params, json!({ "payToken": "eyJ_sub_tok" }));

    // Verify camelCase and snake_case response deserialization parity.
    let init_res: AuthInitDataResult = serde_json::from_value(json!({
        "init_data": "auth_date=1796600000&hash=deadbeef",
        "id_token": "eyJ.id.sig",
        "open_id": "fb_oid_123",
        "union_id": "fb_uid_org",
        "app_id": "com.cloudbrew.coffee",
        "auth_date": 1796600000,
        "expires_at": 1796600300,
        "scopes": ["openid", "profile"]
    }))
    .unwrap();
    assert_eq!(init_res.open_id, "fb_oid_123");
    assert_eq!(init_res.union_id.as_deref(), Some("fb_uid_org"));

    let login_res: AuthLoginResult = serde_json::from_value(json!({
        "code": "fb_code_once",
        "expiresIn": 120,
        "state": "csrf_42",
        "appId": "com.cloudbrew.coffee"
    }))
    .unwrap();
    assert_eq!(login_res.code, "fb_code_once");
    assert_eq!(login_res.expires_in, 120);

    let scopes_res: AuthScopesResult = serde_json::from_value(json!({
        "appId": "com.cloudbrew.coffee",
        "grantedScopes": ["openid", "profile"],
        "deniedScopes": ["phone"]
    }))
    .unwrap();
    assert_eq!(scopes_res.granted_scopes, vec!["openid", "profile"]);
    assert_eq!(scopes_res.denied_scopes, vec!["phone"]);

    let pay_res: PaymentOrderResult = serde_json::from_value(json!({
        "orderId": "ord_mapp_01",
        "status": "paid",
        "rail": "stars",
        "currency": "XTR",
        "amountMinor": 500,
        "paidAtMs": 1796600123000_i64,
        "receiptId": "rcpt_01"
    }))
    .unwrap();
    assert_eq!(pay_res.order_id, "ord_mapp_01");
    assert_eq!(pay_res.amount_minor, 500);

    let status_res: PaymentOrderStatusResult = serde_json::from_value(json!({
        "order_id": "ord_mapp_01",
        "merchant_name": "CloudBrew",
        "status": "paid",
        "goods_type": "digital",
        "currency": "XTR",
        "amount_minor": 500,
        "allowed_rails": ["stars"],
        "buyer_stars_balance": 1500
    }))
    .unwrap();
    assert_eq!(status_res.merchant_name.as_deref(), Some("CloudBrew"));
    assert_eq!(status_res.allowed_rails, vec!["stars"]);

    let inv_evt: InvoiceClosedEventPayload = serde_json::from_value(json!({
        "orderId": "ord_mapp_01",
        "status": "paid",
        "rail": "stars"
    }))
    .unwrap();
    assert_eq!(inv_evt.status, "paid");

    let scope_evt: AuthScopeChangedEventPayload = serde_json::from_value(json!({
        "appId": "com.cloudbrew.coffee",
        "grantedScopes": ["openid", "profile"],
        "revokedScopes": ["email"]
    }))
    .unwrap();
    assert_eq!(scope_evt.revoked_scopes, vec!["email"]);
}

#[derive(Default)]
struct HeadlessDemoApp;

impl FabushiWasmApp for HeadlessDemoApp {
    fn app_id(&self) -> &'static str {
        "com.example.headless-demo"
    }

    fn list_tools(&self) -> Vec<WasmToolDescriptor> {
        vec![WasmToolDescriptor {
            name: "open_canvas".to_string(),
            description: "Opens interactive canvas UI".to_string(),
            input_schema: json!({ "type": "object" }),
        }]
    }

    fn handle_tool(&mut self, call: WasmToolCall) -> Result<Value, String> {
        match call.tool.as_str() {
            "open_canvas" => Err(requires_ui_error("canvas requires interactive WebView")),
            "save_and_stream" => {
                host_storage_set(HostStorageNamespace::Local, "k1", "v1")
                    .map_err(|e| e.to_string())?;
                host_storage_set(HostStorageNamespace::Sync, "k1", "v1")
                    .map_err(|e| e.to_string())?;
                let meta = host_file_meta(7).map_err(|e| e.to_string())?;
                let mut buf = vec![0u8; 64];
                let n = host_file_read(7, 0, &mut buf).map_err(|e| e.to_string())?;
                buf.truncate(n);
                host_emit_event(
                    "state_invalidated",
                    &json!({ "appId": self.app_id(), "mutatedKeys": ["k1"] }),
                )
                .map_err(|e| e.to_string())?;
                Ok(json!({
                    "file": meta.file_name,
                    "readBytes": n,
                    "snippet": String::from_utf8_lossy(&buf),
                }))
            }
            other => Err(format!("unknown tool '{other}'")),
        }
    }

    fn handle_slash(&mut self, _call: WasmSlashCall) -> Result<Value, String> {
        Ok(json!({ "ok": true }))
    }

    fn render_ui(&self, _surface: &str) -> UiSchema {
        UiSchemaBuilder::new("Headless Demo").build()
    }

    fn read_resource(&self, uri: &str) -> Result<Value, String> {
        if uri == "miniapp://demo/status" {
            Ok(json!({ "uri": uri, "ready": true }))
        } else {
            Err(format!("unknown resource '{uri}'"))
        }
    }
}

#[test]
fn sdk_supports_execution_mode_state_invalidated_requires_ui_and_host_imports() {
    let manifest = ManifestBuilder::new("com.example.headless-demo", "headless-demo", "Demo", "1.0.0")
        .description("Dual-channel Mini-App")
        .ai_tool(AiToolSpec {
            name: "save_and_stream".to_string(),
            description: "Headless streaming tool".to_string(),
            input_schema: json!({ "type": "object" }),
            output_schema: json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
            requires_ui: Some(false),
            execution_mode: Some(AiToolExecutionMode::Auto),
        })
        .ai_tool(AiToolSpec {
            name: "open_canvas".to_string(),
            description: "UI-only canvas".to_string(),
            input_schema: json!({ "type": "object" }),
            output_schema: json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
            requires_ui: Some(true),
            execution_mode: Some(AiToolExecutionMode::WebMcpOnly),
        })
        .build_validated()
        .expect("valid manifest");
    let wire = serde_json::to_value(&manifest).unwrap();
    assert_eq!(wire["contributions"]["aiTools"][0]["requiresUi"], false);
    assert_eq!(wire["contributions"]["aiTools"][0]["executionMode"], "auto");
    assert_eq!(wire["contributions"]["aiTools"][1]["requiresUi"], true);
    assert_eq!(wire["contributions"]["aiTools"][1]["executionMode"], "web_mcp_only");

    let ev = HostEvent::state_invalidated(StateInvalidatedPayload {
        app_id: "com.example.headless-demo".to_string(),
        mutated_keys: vec!["k1".to_string()],
        tool: Some("save_and_stream".to_string()),
        updated_at_ms: Some(1_796_601_600_000),
    });
    assert_eq!(ev.event, HOST_EVENT_STATE_INVALIDATED);
    assert_eq!(ev.payload["mutatedKeys"][0], "k1");

    let mock = MockHostContext::new();
    mock.register_file(
        7,
        MockHostFile {
            file_name: "sutra.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size_bytes: 12,
            sha256: "abc".to_string(),
            text_preview: Some("hello dharma".to_string()),
            bytes: b"hello dharma".to_vec(),
        },
    );

    let mut router = WasmAppRouter::new(HeadlessDemoApp);
    let ui_req: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"ai_tool","tool":"open_canvas","args":{}}"#),
    )
    .unwrap();
    assert_eq!(ui_req["ok"], false);
    assert_eq!(ui_req["requiresUi"], true);
    assert_eq!(ui_req["code"], REQUIRES_UI_CODE);

    let streamed: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"ai_tool","tool":"save_and_stream","args":{}}"#),
    )
    .unwrap();
    assert_eq!(streamed["ok"], true);
    assert_eq!(streamed["result"]["file"], "sutra.txt");
    assert_eq!(streamed["result"]["readBytes"], 12);
    assert_eq!(streamed["result"]["snippet"], "hello dharma");
    assert_eq!(
        host_storage_get(HostStorageNamespace::Local, "k1").unwrap().as_deref(),
        Some("v1")
    );
    host_storage_delete(HostStorageNamespace::Sync, "k1").unwrap();
    assert_eq!(host_storage_get(HostStorageNamespace::Sync, "k1").unwrap(), None);
    assert_eq!(mock.events().len(), 1);
    assert_eq!(mock.events()[0].0, "state_invalidated");

    let res: Value = serde_json::from_str(
        &router.dispatch_invoke_json(r#"{"op":"read_resource","uri":"miniapp://demo/status"}"#),
    )
    .unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["result"]["ready"], true);
}
