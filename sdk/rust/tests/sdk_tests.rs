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
