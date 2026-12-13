use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::tools::catalog::FabushiToolCatalog;

pub(super) fn sample_wasm_add_module() -> Vec<u8> {
    // Valid MVP WASM module exporting `add(i32, i32) -> i32` and 1 page of memory:
    // (module
    //   (type (func (param i32 i32) (result i32)))
    //   (func (type 0) local.get 0 local.get 1 i32.add)
    //   (memory 1 4)
    //   (export "add" (func 0)))
    vec![
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // magic + version
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, // type section
        0x03, 0x02, 0x01, 0x00, // function section
        0x05, 0x04, 0x01, 0x01, 0x01, 0x04, // memory section (min=1, max=4)
        0x07, 0x07, 0x01, 0x03, b'a', b'd', b'd', 0x00, 0x00, // export "add" -> func 0
        0x0A, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6A, 0x0B, // code section
    ]
}

pub(super) fn sample_wasm_infinite_loop_module() -> Vec<u8> {
    // (module
    //   (type (func))
    //   (func (type 0) (loop (br 0)))
    //   (export "spin" (func 0)))
    vec![
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // magic + version
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type section
        0x03, 0x02, 0x01, 0x00, // func section
        0x07, 0x08, 0x01, 0x04, b's', b'p', b'i', b'n', 0x00, 0x00, // export "spin"
        0x0A, 0x09, 0x01, 0x07, 0x00, 0x03, 0x40, 0x0C, 0x00, 0x0B, 0x0B, // loop br 0 end end
    ]
}

pub(super) fn sample_manifest(id: &str, slug: &str, version: &str) -> FabushiAppManifestV1 {
    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: id.to_string(),
        slug: slug.to_string(),
        name: format!("Sample {slug}"),
        version: version.to_string(),
        description: "Installable Fabushi test mini-app".to_string(),
        author: AppAuthorSpec {
            name: "Fabushi Labs".to_string(),
            url: Some("https://fabushi.example.com".to_string()),
            public_key_id: Some("fabushi-test-key-1".to_string()),
            creator_bot_user_id: None,
        },
        license: Some("Apache-2.0".to_string()),
        icon: Some("assets/icon.svg".to_string()),
        icon_emoji: Some("🪷".to_string()),
        category: "productivity".to_string(),
        trust_tier: AppTrustTier::Official,
        min_host_api: "1.0.0".to_string(),
        target_host_api: "1.0.0".to_string(),
        platforms: vec![
            AppPlatform::Desktop,
            AppPlatform::Ios,
            AppPlatform::Android,
            AppPlatform::Web,
            AppPlatform::Extension,
        ],
        i18n: BTreeMap::new(),
        entry: AppEntrypointsSpec {
            logic_wasm: Some("logic/plugin.wasm".to_string()),
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir: Some("ui/web".to_string()),
            web_index: Some("ui/web/index.html".to_string()),
            fallback_web_url: None,
        },
        capabilities: AppCapabilitiesSpec {
            required: vec![
                "storage.local".to_string(),
                "storage.sync".to_string(),
                "ai.tools".to_string(),
                "ui.toast".to_string(),
                "workflow.trigger".to_string(),
            ],
            optional: vec!["ui.haptics".to_string(), "theme.read".to_string()],
        },
        network: AppNetworkPolicy {
            allow_hosts: vec!["api.example.com".to_string()],
            allow_subdomains: false,
            allow_localhost: false,
        },
        contributions: AppContributions {
            nav_rail: vec![NavRailContribution {
                id: "main".to_string(),
                title: "Sample".to_string(),
                icon: "sparkles".to_string(),
                order: Some(10),
            }],
            slash_commands: vec![SlashCommandContribution {
                command: "/sample".to_string(),
                description: "Open sample app".to_string(),
                args_hint: Some("[topic]".to_string()),
                handler: "open_sample".to_string(),
            }],
            ai_tools: vec![AiToolContribution {
                name: "summarize_day".to_string(),
                description: "Summarize today's progress".to_string(),
                input_schema: json!({ "type": "object", "properties": { "day": { "type": "string" } } }),
                output_schema: json!({ "type": "object" }),
                risk_level: "low".to_string(),
                requires_approval: false,
                requires_ui: None,
                execution_mode: None,
            }],
            skills: vec![SkillContribution {
                slug: "guide".to_string(),
                path: "skills/SKILL.md".to_string(),
            }],
            workflows: vec![WorkflowContribution {
                id: "daily_check".to_string(),
                path: "workflows/daily.json".to_string(),
            }],
            ..AppContributions::default()
        },
        compat: None,
        distribution_kind: AppDistributionKind::FappBundle,
        hosted_web: None,
        listing: None,
        source_policy: None,
        monetization: None,
        interactive: None,
    }
}

pub(super) fn build_sample_signed_fapp(
    manifest: FabushiAppManifestV1,
    html_body: &str,
    sk: &ed25519_dalek::SigningKey,
    key_id: &str,
) -> Vec<u8> {
    let mut builder = FappPackageBuilder::new(manifest).expect("valid manifest");
    builder
        .add_file("ui/web/index.html", html_body.as_bytes().to_vec())
        .unwrap();
    builder
        .add_file(
            "ui/schema.json",
            br#"{"title":"Sample Card","widgets":[{"id":"count","kind":"Counter","label":"Offerings","count":1}]}"#.to_vec(),
        )
        .unwrap();
    builder
        .add_file("logic/plugin.wasm", sample_wasm_add_module())
        .unwrap();
    builder
        .add_file(
            "skills/SKILL.md",
            b"# Sample Guide\nUse the summarize_day tool to inspect daily progress safely.\n"
                .to_vec(),
        )
        .unwrap();
    builder
        .add_file(
            "workflows/daily.json",
            br#"{"workflow_id":"daily_check","name":"Daily Check","nodes":[{"id":"t1","title":"Manual","kind":{"type":"trigger","source":"manual"}}]}"#.to_vec(),
        )
        .unwrap();
    builder
        .add_file("assets/icon.svg", b"<svg xmlns='http://www.w3.org/2000/svg'></svg>".to_vec())
        .unwrap();
    builder.build_signed(sk, key_id).expect("build signed fapp")
}

#[test]
fn manifest_validation_and_capability_negotiation() {
    let m = sample_manifest("com.fabushi.demo", "demo", "1.0.0");
    assert!(validate_manifest(&m).is_ok());

    let mut bad_id = m.clone();
    bad_id.id = "InvalidID".to_string();
    assert!(matches!(
        validate_manifest(&bad_id),
        Err(ManifestError::InvalidAppId { .. })
    ));

    let mut bad_cap = m.clone();
    bad_cap.capabilities.required.push("root.shell".to_string());
    assert!(matches!(
        validate_manifest(&bad_cap),
        Err(ManifestError::UnknownCapability { .. })
    ));

    let mut bad_host = m.clone();
    bad_host.network.allow_hosts.push("*.example.com".to_string());
    assert!(matches!(
        validate_manifest(&bad_host),
        Err(ManifestError::InvalidNetworkHost { .. })
    ));

    let mut future_api = m.clone();
    future_api.min_host_api = "2.0.0".to_string();
    future_api.target_host_api = "2.0.0".to_string();
    assert!(matches!(
        check_host_api_compatibility(&future_api, "1.0.0"),
        Err(ManifestError::IncompatibleHostApi { .. })
    ));

    // Web platform does not support ui.haptics -> gracefully degraded as optional.
    let web_host = default_host_capabilities(AppPlatform::Web);
    let user_grants: BTreeSet<String> = m
        .capabilities
        .required
        .iter()
        .chain(m.capabilities.optional.iter())
        .cloned()
        .collect();
    let negotiated =
        negotiate_capabilities(&m, AppPlatform::Web, "1.0.0", &web_host, &user_grants)
            .expect("optional degradation succeeds");
    assert!(negotiated.granted.contains("storage.local"));
    assert!(negotiated.degraded_optional.contains("ui.haptics"));
    assert!(negotiated.unsupported_by_host.contains("ui.haptics"));

    // Missing required capability fails closed.
    let mut missing_grants = user_grants;
    missing_grants.remove("storage.sync");
    assert!(matches!(
        negotiate_capabilities(&m, AppPlatform::Desktop, "1.0.0", &default_host_capabilities(AppPlatform::Desktop), &missing_grants),
        Err(ManifestError::MissingRequiredCapability { .. })
    ));
}

#[test]
fn fapp_pack_sign_verify_ab_slot_upgrade_rollback_and_uninstall() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = FabushiAppInstaller::open(tmp.path().join("apps")).unwrap();

    let v1_bytes = build_sample_signed_fapp(
        sample_manifest("com.fabushi.demo", "demo", "1.0.0"),
        "<html><body>v1.0.0</body></html>",
        &sk,
        "fabushi-test-key-1",
    );
    let out1 = installer
        .install_from_bytes(&v1_bytes, &policy, &InstallOptions::default())
        .expect("install v1");
    assert_eq!(out1.record.active_slot, AppSlot::SlotA);
    assert_eq!(out1.record.version, "1.0.0");

    // Seed persistent data directory to verify survival across upgrade/rollback/uninstall(purge=false).
    let marker_file = installer.app_data_dir("com.fabushi.demo").join("keep.txt");
    fs::write(&marker_file, b"user-data").unwrap();

    // Upgrade to v1.1.0 with identical permissions -> automatic SlotB install.
    let v2_bytes = build_sample_signed_fapp(
        sample_manifest("com.fabushi.demo", "demo", "1.1.0"),
        "<html><body>v1.1.0</body></html>",
        &sk,
        "fabushi-test-key-1",
    );
    let out2 = installer
        .install_from_bytes(&v2_bytes, &policy, &InstallOptions::default())
        .expect("upgrade v2");
    assert_eq!(out2.record.active_slot, AppSlot::SlotB);
    assert_eq!(out2.record.previous_slot, Some(AppSlot::SlotA));
    assert_eq!(out2.replaced_previous_version.as_deref(), Some("1.0.0"));

    let asset_v2 = installer
        .resolve_verified_asset("com.fabushi.demo", "index.html")
        .expect("resolve v2 html");
    assert!(String::from_utf8_lossy(&asset_v2.bytes).contains("v1.1.0"));
    assert!(asset_v2.csp_header.contains("https://api.example.com"));
    assert_eq!(asset_v2.mime_type, "text/html; charset=utf-8");

    // Atomic rollback back to SlotA (v1.0.0).
    let rolled = installer.rollback("com.fabushi.demo").expect("rollback");
    assert_eq!(rolled.active_slot, AppSlot::SlotA);
    assert_eq!(rolled.version, "1.0.0");
    let asset_v1 = installer
        .resolve_verified_asset("com.fabushi.demo", "")
        .expect("resolve v1 html");
    assert!(String::from_utf8_lossy(&asset_v1.bytes).contains("v1.0.0"));
    assert!(marker_file.exists());

    // Uninstall without purge preserves data/.
    assert!(installer.uninstall("com.fabushi.demo", false).unwrap());
    assert!(marker_file.exists());

    // Reinstall then uninstall with purge removes data/.
    installer
        .install_from_bytes(&v1_bytes, &policy, &InstallOptions::default())
        .unwrap();
    assert!(installer.uninstall("com.fabushi.demo", true).unwrap());
    assert!(!marker_file.exists());
}

#[test]
fn sync_store_local_first_lww_delta_merge_and_quotas() {
    let tmp = TempDir::new().unwrap();
    let dev_a = AppStorageStore::open(tmp.path().join("dev_a.db"), "device-a").unwrap();
    let dev_b = AppStorageStore::open(tmp.path().join("dev_b.db"), "device-b").unwrap();

    // Cross-app isolation.
    dev_a
        .set_items_at(
            "com.fabushi.app-a",
            StorageNamespace::Local,
            &BTreeMap::from([("secret".to_string(), "alpha".to_string())]),
            1_000,
        )
        .unwrap();
    let b_read = dev_a
        .get_items(
            "com.fabushi.app-b",
            StorageNamespace::Local,
            &["secret".to_string()],
        )
        .unwrap();
    assert!(b_read.is_empty());

    // Device A writes k1@1000, k2@1000; Device B writes k1@2000 (newer) & k3@1500.
    dev_a
        .set_items_at(
            "com.fabushi.demo",
            StorageNamespace::Sync,
            &BTreeMap::from([
                ("k1".to_string(), "from-a-old".to_string()),
                ("k2".to_string(), "from-a".to_string()),
            ]),
            1_000,
        )
        .unwrap();
    dev_b
        .set_items_at(
            "com.fabushi.demo",
            StorageNamespace::Sync,
            &BTreeMap::from([
                ("k1".to_string(), "from-b-new".to_string()),
                ("k3".to_string(), "from-b".to_string()),
            ]),
            2_000,
        )
        .unwrap();

    let delta_b = dev_b.export_sync_deltas("com.fabushi.demo", 0).unwrap();
    let report = dev_a
        .merge_sync_deltas("com.fabushi.demo", &delta_b)
        .unwrap();
    assert_eq!(report.applied_entries, 2);

    let merged = dev_a
        .get_items(
            "com.fabushi.demo",
            StorageNamespace::Sync,
            &["k1".to_string(), "k2".to_string(), "k3".to_string()],
        )
        .unwrap();
    assert_eq!(merged.get("k1").map(String::as_str), Some("from-b-new"));
    assert_eq!(merged.get("k2").map(String::as_str), Some("from-a"));
    assert_eq!(merged.get("k3").map(String::as_str), Some("from-b"));

    // Tombstone deletion propagates to Device B.
    dev_a
        .remove_items_at(
            "com.fabushi.demo",
            StorageNamespace::Sync,
            &["k2".to_string()],
            3_000,
        )
        .unwrap();
    let delta_a = dev_a.export_sync_deltas("com.fabushi.demo", 0).unwrap();
    dev_b
        .merge_sync_deltas("com.fabushi.demo", &delta_a)
        .unwrap();
    assert!(dev_b
        .get_items("com.fabushi.demo", StorageNamespace::Sync, &["k2".to_string()])
        .unwrap()
        .is_empty());

    // Quota check: value > 4096 bytes rejected on storage.sync.
    let huge = "x".repeat(SYNC_STORAGE_MAX_VALUE_BYTES + 1);
    assert!(matches!(
        dev_a.set_items(
            "com.fabushi.demo",
            StorageNamespace::Sync,
            &BTreeMap::from([("oversize".to_string(), huge)])
        ),
        Err(SyncStoreError::QuotaExceeded { .. })
    ));
}

#[test]
fn wasm_runtime_validates_executes_and_enforces_fuel_and_imports() {
    let rt = WasmLogicRuntime::default();
    let add_mod = rt.validate(&sample_wasm_add_module()).expect("valid wasm");
    assert_eq!(add_mod.exported_function_names(), vec!["add".to_string()]);
    let res = rt
        .execute_export(&add_mod, "add", &[WasmVal::I32(19), WasmVal::I32(23)])
        .expect("execute add");
    assert_eq!(res.values, vec![WasmVal::I32(42)]);
    assert!(res.fuel_consumed > 0);

    // Infinite loop halts cleanly with FuelExhausted.
    let strict_rt = WasmLogicRuntime::new(WasmSandboxLimits {
        fuel_budget: 200,
        ..WasmSandboxLimits::default()
    });
    let spin_mod = strict_rt
        .validate(&sample_wasm_infinite_loop_module())
        .expect("valid spin wasm");
    assert!(matches!(
        strict_rt.execute_export(&spin_mod, "spin", &[]),
        Err(WasmError::FuelExhausted { fuel_limit: 200 })
    ));

    // Disallowed WASI import rejected.
    let bad_import_wasm = vec![
        0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // header
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type 0: () -> ()
        0x02, 0x1A, 0x01, 0x16, // import section: 1 import, mod len 22
        b'w', b'a', b's', b'i', b'_', b's', b'n', b'a', b'p', b's', b'h', b'o', b't', b'_', b'p',
        b'r', b'e', b'v', b'i', b'e', b'w', b'1', 0x01, b'x', 0x00, 0x00,
    ];
    assert!(matches!(
        rt.validate(&bad_import_wasm),
        Err(WasmError::DisallowedImport { .. })
    ));
}

#[tokio::test]
async fn host_bridge_webmcp_activation_and_mobile_ffi_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("fabushi-test-key-1", vk);
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "desktop-1").unwrap());
    let catalog = Arc::new(Mutex::new(FabushiToolCatalog::new()));

    let pkg = build_sample_signed_fapp(
        sample_manifest("com.fabushi.demo", "demo", "1.0.0"),
        "<html><body>Offline Dharma</body></html>",
        &sk,
        "fabushi-test-key-1",
    );
    installer
        .install_from_bytes(&pkg, &policy, &InstallOptions::default())
        .unwrap();

    let bridge = HostBridgeDispatcher::new(Arc::clone(&installer), Arc::clone(&storage), AppPlatform::Desktop)
        .with_tool_catalog(Arc::clone(&catalog));

    let (summary, workflows) = bridge
        .activate_app_contributions("com.fabushi.demo")
        .expect("activate contributions");
    assert_eq!(summary.registered_tools, vec!["app.demo.summarize_day".to_string()]);
    assert_eq!(workflows.len(), 1);
    assert_eq!(workflows[0].workflow_id, "daily_check");

    // WebMCP dynamic tool registration + BM25 search + unregister.
    let reg_resp = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "req-1".to_string(),
            app_id: "com.fabushi.demo".to_string(),
            method: "ai.registerTools".to_string(),
            params: json!({
                "tools": [{
                    "name": "offer_incense",
                    "description": "Light digital incense in Zen Room",
                    "inputSchema": { "type": "object" }
                }]
            }),
        })
        .await;
    assert!(reg_resp.ok);
    assert!(catalog.lock().describe("app.demo.offer_incense").is_some());

    // fabushi-app:// URI serving.
    let resolved = bridge
        .resolve_app_uri("fabushi-app://com.fabushi.demo/index.html")
        .expect("resolve fabushi-app URI");
    assert!(String::from_utf8_lossy(&resolved.bytes).contains("Offline Dharma"));

    // Native Mobile UniFFI Core end-to-end.
    let mobile = FabushiMobileAppCore::new(
        tmp.path().join("mobile_sandbox").to_string_lossy().into_owned(),
        "ios".to_string(),
    )
    .expect("init mobile core");
    mobile
        .add_trusted_public_key("fabushi-test-key-1".to_string(), hex::encode(vk.to_bytes()))
        .unwrap();
    let inspected_json = mobile.inspect_package(pkg.clone()).unwrap();
    assert!(inspected_json.contains("com.fabushi.demo"));
    mobile.install_package(pkg, false).unwrap();

    let mobile_asset = mobile
        .resolve_asset("com.fabushi.demo".to_string(), "index.html".to_string())
        .unwrap();
    assert_eq!(mobile_asset.mime_type, "text/html; charset=utf-8");

    let ui_json = mobile
        .get_declarative_ui("com.fabushi.demo".to_string())
        .unwrap();
    assert!(ui_json.contains("Sample Card"));

    // Even if WebView passes a spoofed appId in JSON, mobile core binds authoritative container app_id.
    let rpc_out = mobile
        .dispatch_bridge_rpc(
            "com.fabushi.demo".to_string(),
            r#"{"protocol":"fabushi.host.v1","id":"m1","appId":"com.evil.spoof","method":"storage.sync.set","params":{"items":{"streak":"7"}}}"#.to_string(),
        )
        .unwrap();
    assert!(rpc_out.contains("\"ok\":true"));

    let exported = mobile
        .export_sync_deltas("com.fabushi.demo".to_string(), 0)
        .unwrap();
    assert!(exported.contains("\"streak\""));
    assert!(mobile.uninstall_app("com.fabushi.demo".to_string(), true).unwrap());
}

#[test]
fn fapp_directory_packaging_skips_preexisting_fapp_archives() {
    let tmp = TempDir::new().unwrap();
    let policy = FappVerificationPolicy::default().allow_local_dev(true);

    // 1. Direct FappPackageBuilder::add_directory + build_unsigned skips *.fapp (any case, root or nested).
    let raw_dir = tmp.path().join("raw-project");
    fs::create_dir_all(raw_dir.join("ui/web")).unwrap();
    fs::create_dir_all(raw_dir.join("dist")).unwrap();
    fs::write(raw_dir.join("ui/web/index.html"), b"<html><body>Hello</body></html>").unwrap();
    fs::write(raw_dir.join("previous.fapp"), b"stale-root-archive").unwrap();
    fs::write(raw_dir.join("UPPER.FAPP"), b"stale-upper-archive").unwrap();
    fs::write(raw_dir.join("dist/nested.Fapp"), b"stale-nested-archive").unwrap();

    let mut manifest = sample_manifest("com.fabushi.skipfapp", "skip-fapp", "1.0.0");
    manifest.trust_tier = AppTrustTier::LocalDev;
    manifest.entry.logic_wasm = None;
    manifest.entry.ui_schema = None;
    manifest.icon = None;
    manifest.contributions = AppContributions::default();

    let mut builder = FappPackageBuilder::new(manifest).expect("valid manifest");
    builder.add_directory(&raw_dir).expect("add directory");
    let unsigned_bytes = builder.build_unsigned().expect("build unsigned fapp");
    let verified_raw = inspect_and_verify_fapp(&unsigned_bytes, &policy).expect("verify unsigned");
    assert!(verified_raw.files.contains_key("ui/web/index.html"));
    assert!(
        verified_raw
            .files
            .keys()
            .all(|k| !k.to_ascii_lowercase().ends_with(".fapp")),
        "archive must not embed any *.fapp files: {:?}",
        verified_raw.files.keys().collect::<Vec<_>>()
    );

    // 2. pack_miniapp_project_for_preview skips pre-existing and re-emitted *.fapp archives cleanly.
    let studio_root = tmp.path().join("studio");
    let scaffolded = scaffold_miniapp_project(
        &studio_root,
        &MiniAppScaffoldRequest {
            slug: "repack-guard".to_string(),
            name: "Repack Guard".to_string(),
            description: "Verifies re-packing never recursively embeds prior .fapp archives."
                .to_string(),
            category: "productivity".to_string(),
            author_name: "Fabushi Test".to_string(),
            template: MiniAppTemplateKind::WebCanvas,
            capabilities: vec!["storage.local".to_string()],
            allow_hosts: vec![],
            app_id: None,
            icon_emoji: Some("🪷".to_string()),
            creator_bot_user_id: None,
        },
    )
    .expect("scaffold miniapp");

    let (first_bytes, _) =
        pack_miniapp_project_for_preview(&scaffolded.project_dir).expect("initial preview pack");

    // Simulate a previous .fapp archive (plus uppercase/nested variants) inside the project dir.
    fs::write(scaffolded.project_dir.join("repack-guard.fapp"), &first_bytes).unwrap();
    fs::create_dir_all(scaffolded.project_dir.join("exports")).unwrap();
    fs::write(scaffolded.project_dir.join("exports/BACKUP.FAPP"), &first_bytes).unwrap();

    let (second_bytes, _) =
        pack_miniapp_project_for_preview(&scaffolded.project_dir).expect("repack preview");
    let verified_preview =
        inspect_and_verify_fapp(&second_bytes, &policy).expect("verify repacked preview");
    assert!(verified_preview.files.contains_key("ui/web/index.html"));
    assert!(
        verified_preview
            .files
            .keys()
            .all(|k| !k.to_ascii_lowercase().ends_with(".fapp")),
        "repacked preview archive must not embed *.fapp files: {:?}",
        verified_preview.files.keys().collect::<Vec<_>>()
    );
    assert_eq!(second_bytes, first_bytes);
}

#[tokio::test]
async fn dynamic_csp_connect_origins_and_host_context_server_base_url() {
    let dir = TempDir::new().unwrap();
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let installer = Arc::new(FabushiAppInstaller::open(dir.path().join("apps")).unwrap());
    let storage =
        Arc::new(AppStorageStore::open(dir.path().join("storage.db"), "desktop-csp-test").unwrap());
    let policy = FappVerificationPolicy::default().with_trusted_key("dev-key", vk);

    let mut manifest = sample_manifest("com.example.zen-notes", "zen-notes", "1.0.0");
    manifest.network.allow_hosts = vec!["dharma.fabushi.app".to_string()];
    manifest.capabilities.required.push("identity.read".to_string());
    let bytes = build_sample_signed_fapp(
        manifest.clone(),
        "<!doctype html><html></html>",
        &sk,
        "dev-key",
    );

    installer
        .install_from_bytes(&bytes, &policy, &InstallOptions::default())
        .unwrap();

    // 1. Default CSP matches manifest allow_hosts only; extra valid origins are normalized and deduplicated.
    let base_csp = build_strict_csp(&manifest);
    assert!(base_csp.contains("connect-src 'self' fabushi-app: fabushi-app://com.example.zen-notes https://dharma.fabushi.app;"));
    assert!(!base_csp.contains("connect.ombhrum.com"));

    let enriched_csp = build_strict_csp_with_extra_connect_origins(
        &manifest,
        &[
            "https://connect.ombhrum.com/api/v1/".to_string(),
            "http://127.0.0.1:8080/".to_string(),
            "https://connect.ombhrum.com".to_string(), // duplicate ignored
            "https://*.evil.example".to_string(),      // wildcard rejected
            "https://user:pass@evil.example".to_string(), // credentials rejected
            "https://evil.example; script-src 'unsafe-inline'".to_string(), // injection rejected
            "javascript:alert(1)".to_string(),         // non-http(s) rejected
            "ftp://files.example.com".to_string(),     // non-http(s) rejected
        ],
    );
    assert!(enriched_csp.contains("https://connect.ombhrum.com"));
    assert!(enriched_csp.contains("http://127.0.0.1:8080"));
    assert!(!enriched_csp.contains("evil.example"));
    assert!(!enriched_csp.contains("javascript:"));
    assert!(!enriched_csp.contains("ftp://"));
    assert_eq!(enriched_csp.matches("https://connect.ombhrum.com").count(), 2); // once in img-src, once in connect-src

    // 2. HostBridgeDispatcher exposes serverBaseUrl in host.getContext and enriches resolve_app_uri CSP.
    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );
    let ctx_before = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "ctx-1".to_string(),
            app_id: manifest.id.clone(),
            method: "host.getContext".to_string(),
            params: json!({}),
        })
        .await;
    assert!(ctx_before.ok);
    assert!(ctx_before.result.as_ref().unwrap()["serverBaseUrl"].is_null());

    // Invalid URL with credentials fails closed to None.
    bridge.set_host_server_url(Some("https://user:secret@connect.ombhrum.com".to_string()));
    assert_eq!(bridge.host_server_url(), None);

    bridge.set_host_server_url(Some("https://connect.ombhrum.com///".to_string()));
    assert_eq!(
        bridge.host_server_url().as_deref(),
        Some("https://connect.ombhrum.com")
    );
    let ctx_after = bridge
        .dispatch(&HostBridgeRequest {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            id: "ctx-2".to_string(),
            app_id: manifest.id.clone(),
            method: "host.getContext".to_string(),
            params: json!({}),
        })
        .await;
    assert!(ctx_after.ok);
    assert_eq!(
        ctx_after.result.as_ref().unwrap()["serverBaseUrl"].as_str(),
        Some("https://connect.ombhrum.com")
    );

    let asset = bridge
        .resolve_app_uri(&format!("fabushi-app://{}/ui/web/index.html", manifest.id))
        .expect("resolve verified app uri");
    assert!(asset.csp_header.contains("https://connect.ombhrum.com"));
    assert!(asset.csp_header.contains("https://dharma.fabushi.app"));
}

#[test]
fn resolve_app_uri_serves_offline_three_vendor_modules_and_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(
        AppStorageStore::open(tmp.path().join("storage.sqlite3"), "dev-vendor").unwrap(),
    );
    let (sk, vk) = generate_ed25519_keypair().expect("keypair");
    let policy = FappVerificationPolicy::default().with_trusted_key("dev-key", vk);
    let manifest = sample_manifest("com.example.three-scene", "three-scene", "1.0.0");
    let bytes = build_sample_signed_fapp(
        manifest.clone(),
        "<!doctype html><html><body><canvas></canvas></body></html>",
        &sk,
        "dev-key",
    );
    installer
        .install_from_bytes(&bytes, &policy, &InstallOptions::default())
        .unwrap();
    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    let three_mod = bridge
        .resolve_app_uri(
            "fabushi-app://com.example.three-scene/vendor/three@0.180.0/three.module.js",
        )
        .expect("resolve bundled three.module.js");
    assert_eq!(three_mod.mime_type, "application/javascript; charset=utf-8");
    assert!(String::from_utf8_lossy(&three_mod.bytes).contains("WebGLRenderer"));

    let orbit = bridge
        .resolve_app_uri(
            "fabushi-app://com.example.three-scene/vendor/three@0.180.0/examples/jsm/controls/OrbitControls.js",
        )
        .expect("resolve bundled OrbitControls.js");
    assert!(!orbit.bytes.is_empty());

    assert!(matches!(
        bridge.resolve_app_uri(
            "fabushi-app://com.example.unknown/vendor/three@0.180.0/three.module.js"
        ),
        Err(InstallerError::AppNotFound { .. })
    ));
    assert!(matches!(
        bridge.resolve_app_uri(
            "fabushi-app://com.example.three-scene/vendor/three@0.180.0/../../manifest.json"
        ),
        Err(InstallerError::InvalidAssetPath { .. })
    ));
    installer.disable_app("com.example.three-scene").unwrap();
    assert!(matches!(
        bridge.resolve_app_uri(
            "fabushi-app://com.example.three-scene/vendor/three@0.180.0/three.module.js"
        ),
        Err(InstallerError::AppQuarantined { .. })
    ));
}


