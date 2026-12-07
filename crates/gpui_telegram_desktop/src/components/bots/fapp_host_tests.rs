#![forbid(unsafe_code)]

//! Comprehensive unit & security tests for the Desktop `.fapp` Host subsystem.

use std::fs;
use std::sync::Arc;

use fabushi_harness::apps::{
    AppCapabilitiesSpec, AppContributions, AppEntrypointsSpec, AppNetworkPolicy, AppPlatform,
    AppSyncDeltaBatch, AppSyncEntry, AppTrustTier, FappPackageBuilder, InstalledAppDesiredState,
    InstalledAppStatus, InstallerError, NavRailContribution, RPC_ERR_APP_QUARANTINED,
    RPC_ERR_INVALID_REQUEST, SlashCommandContribution, generate_ed25519_keypair, sha256_hex,
};
use gpui_telegram_proto::miniapp_contracts::MiniAppUiSchema;
use serde_json::json;
use tempfile::TempDir;

use super::{
    DesktopFappHost, DesktopFappInstallResult, build_fabushi_host_event_js,
    build_fabushi_host_receive_js, encode_js_string_literal, fapp_catalog_item_matches_miniapp,
    fapp_catalog_item_online_target, is_fabushi_app_uri, merge_available_fapp_catalog,
};
use crate::components::bots::bot_attach_web_view::{BotAttachWebView, BotWebViewPendingAction};
use crate::components::bots::fapp_host_sync::{DesktopFappSyncCoordinator, FappServerEndpoints};
use crate::views::canonical_composer::CanonicalComposer;
use crate::views::context_inspector::ContextInspector;
use crate::views::nav_rail::NavRail;

fn make_demo_manifest(
    version: &str,
    required_caps: Vec<&str>,
    optional_caps: Vec<&str>,
    allow_hosts: Vec<&str>,
    trust_tier: AppTrustTier,
) -> fabushi_harness::apps::FabushiAppManifestV1 {
    fabushi_harness::apps::FabushiAppManifestV1 {
        schema: fabushi_harness::apps::FABUSHI_APP_SCHEMA_V1.to_string(),
        id: "com.example.desktop-demo".to_string(),
        slug: "desktop-demo".to_string(),
        name: "Desktop Demo App".to_string(),
        version: version.to_string(),
        description: "Test installable desktop .fapp".to_string(),
        author: fabushi_harness::apps::AppAuthorSpec {
            name: "Fabushi Test".to_string(),
            url: Some("https://example.com".to_string()),
            public_key_id: Some("test-key-1".to_string()),
        },
        license: Some("Apache-2.0".to_string()),
        icon: None,
        icon_emoji: Some("⚡".to_string()),
        category: "tools".to_string(),
        trust_tier,
        min_host_api: "1.0.0".to_string(),
        target_host_api: "1.0.0".to_string(),
        platforms: vec![AppPlatform::Desktop],
        i18n: Default::default(),
        entry: AppEntrypointsSpec {
            logic_wasm: None,
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir: Some("ui/web".to_string()),
            web_index: Some("ui/web/index.html".to_string()),
            fallback_web_url: None,
        },
        capabilities: AppCapabilitiesSpec {
            required: required_caps.into_iter().map(String::from).collect(),
            optional: optional_caps.into_iter().map(String::from).collect(),
        },
        network: AppNetworkPolicy {
            allow_hosts: allow_hosts.into_iter().map(String::from).collect(),
            allow_subdomains: false,
            allow_localhost: false,
        },
        contributions: AppContributions {
            nav_rail: vec![NavRailContribution {
                id: "demo-nav".to_string(),
                title: "Demo".to_string(),
                icon: "⚡".to_string(),
                order: Some(10),
            }],
            slash_commands: vec![SlashCommandContribution {
                command: "/demo".to_string(),
                description: "Run desktop demo".to_string(),
                args_hint: Some("[arg]".to_string()),
                handler: "slash:demo".to_string(),
            }],
            ..AppContributions::default()
        },
        compat: None,
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn build_signed_demo_fapp(
    sk_hex: &str,
    manifest: fabushi_harness::apps::FabushiAppManifestV1,
) -> Vec<u8> {
    let sk = fabushi_harness::apps::signing_key_from_hex(sk_hex).expect("parse sk");
    let html = format!(
        "<!doctype html><html><head><title>{}</title></head><body><h1>v{}</h1></body></html>",
        manifest.name, manifest.version
    );
    let schema = serde_json::to_vec(&MiniAppUiSchema {
        title: format!("{} v{}", manifest.name, manifest.version),
        subtitle: "Offline L1 UI".to_string(),
        ..MiniAppUiSchema::default()
    })
    .expect("serialize schema");
    FappPackageBuilder::new(manifest)
        .expect("new builder")
        .add_file("ui/web/index.html", html.into_bytes())
        .expect("add index")
        .add_file("ui/schema.json", schema)
        .expect("add schema")
        .build_signed(&sk, "test-key-1")
        .expect("build signed demo .fapp")
}

#[test]
fn flagship_install_offline_asset_resolution_and_tamper_rejection() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    let rec = host
        .ensure_flagship_installed()
        .expect("install flagship .fapp");
    assert_eq!(rec.app_id, "com.fabushi.global-dharma");
    assert_eq!(rec.version, "1.4.0");
    assert_eq!(rec.trust_tier, AppTrustTier::Official);
    assert_eq!(rec.status, InstalledAppStatus::Active);

    let index_uri = "fabushi-app://com.fabushi.global-dharma/ui/web/index.html";
    assert!(is_fabushi_app_uri(index_uri));
    let asset = host
        .resolve_fabushi_app_uri(index_uri)
        .expect("resolve verified flagship index.html");
    assert!(asset.mime_type.starts_with("text/html"));
    assert!(asset.csp_header.contains("default-src"));
    assert!(!asset.bytes.is_empty());

    let svg = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/assets/icon.svg")
        .expect("resolve verified icon.svg");
    assert_eq!(svg.mime_type, "image/svg+xml");

    let spec = host
        .prepare_offline_launch("com.fabushi.global-dharma")
        .expect("prepare offline launch");
    assert_eq!(spec.entry_uri, index_uri);
    assert!(spec.verified_index.is_some());
    assert!(!spec.ui_schema.widgets.is_empty());
    assert_eq!(spec.ai_tools.len(), 5);

    // Tamper with extracted index.html on disk -> must FAIL CLOSED!
    let slot_dir = host
        .installer()
        .active_slot_dir("com.fabushi.global-dharma")
        .expect("slot dir");
    fs::write(slot_dir.join("ui/web/index.html"), b"<html>TAMPERED</html>")
        .expect("tamper file");

    let err = host
        .resolve_fabushi_app_uri(index_uri)
        .expect_err("tampered asset must be rejected");
    assert!(matches!(err, InstallerError::AssetIntegrityFailed { .. }));

    let launch_err = host
        .prepare_offline_launch("com.fabushi.global-dharma")
        .expect_err("launch with tampered entrypoint must fail closed");
    assert!(matches!(
        launch_err,
        InstallerError::AssetIntegrityFailed { .. }
    ));
}

#[test]
fn permission_diff_gate_ab_rollback_and_uninstall_purge_flow() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");
    let (sk, vk) = generate_ed25519_keypair().expect("generate ed25519 keypair");
    let sk_hex = bytes_to_hex(&sk.to_bytes());
    let pub_hex = bytes_to_hex(&vk.to_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    // 1. Install v1.0.0 cleanly (no prior install -> no permission diff gate).
    let m1 = make_demo_manifest(
        "1.0.0",
        vec!["storage.local", "ui.toast"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    let pkg1 = build_signed_demo_fapp(&sk_hex, m1);
    match host
        .install_package_with_gate(&pkg1, true)
        .expect("install v1.0.0")
    {
        DesktopFappInstallResult::Installed(out) => {
            assert_eq!(out.record.version, "1.0.0");
            assert!(out.record.previous_slot.is_none());
        }
        DesktopFappInstallResult::PendingPermissionDiff(_) => {
            panic!("initial install must not trigger upgrade permission diff gate")
        }
    }

    // 2. Upgrade to v1.1.0 with new capability (`net.fetch`, `storage.sync`) and allowHost -> must trigger gate!
    let m2 = make_demo_manifest(
        "1.1.0",
        vec!["storage.local", "ui.toast", "net.fetch"],
        vec!["storage.sync"],
        vec!["api.example.com"],
        AppTrustTier::Verified,
    );
    let pkg2 = build_signed_demo_fapp(&sk_hex, m2);
    let gate = match host
        .install_package_with_gate(&pkg2, true)
        .expect("upgrade should trigger gate")
    {
        DesktopFappInstallResult::PendingPermissionDiff(g) => g,
        DesktopFappInstallResult::Installed(_) => {
            panic!("escalating upgrade MUST be blocked by Permission Diff Gate")
        }
    };
    assert!(gate.diff.requires_user_approval);
    assert!(gate.diff.added_required.contains(&"net.fetch".to_string()));
    assert!(gate.diff.added_optional.contains(&"storage.sync".to_string()));
    assert!(gate.diff.added_hosts.contains(&"api.example.com".to_string()));
    assert!(!gate.summary_lines().is_empty());
    // Active version is still 1.0.0 while awaiting confirmation.
    assert_eq!(
        host.get_installed("com.example.desktop-demo")
            .expect("installed")
            .version,
        "1.0.0"
    );

    // Rejecting discards pending gate and keeps v1.0.0.
    assert!(host.reject_pending_permission_diff().is_some());
    assert!(host.pending_permission_diff().is_none());
    assert_eq!(
        host.get_installed("com.example.desktop-demo")
            .expect("installed")
            .version,
        "1.0.0"
    );

    // Re-stage and explicitly approve -> upgrades atomically to v1.1.0 in SlotB.
    assert!(matches!(
        host.install_package_with_gate(&pkg2, true).expect("restage"),
        DesktopFappInstallResult::PendingPermissionDiff(_)
    ));
    let upgraded = host
        .approve_pending_permission_diff()
        .expect("approve upgrade");
    assert_eq!(upgraded.record.version, "1.1.0");
    assert_eq!(upgraded.record.previous_version.as_deref(), Some("1.0.0"));
    assert!(upgraded.record.previous_slot.is_some());

    // 3. A/B Rollback back to v1.0.0 narrows permissions and restores SlotA.
    let rolled = host
        .rollback_app("com.example.desktop-demo")
        .expect("rollback to v1.0.0");
    assert_eq!(rolled.version, "1.0.0");
    assert!(!rolled.granted_capabilities.iter().any(|c| c == "net.fetch"));

    // 4. Write local storage, uninstall without purge vs with purge.
    let set_resp = host.dispatch_bridge_rpc_bound(
        "com.example.desktop-demo",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "s1",
            "appId": "com.example.desktop-demo",
            "method": "storage.local.set",
            "params": { "items": { "note": "keep-me" } }
        })
        .to_string(),
    );
    assert!(set_resp.ok);

    assert!(host.uninstall_app("com.example.desktop-demo", false).expect("uninstall keep data"));
    let desired = host.export_desired_states().expect("desired states");
    assert!(desired.iter().any(|d| d.app_id == "com.example.desktop-demo" && d.deleted));

    // Reinstall & verify data survived non-purge uninstall, then purge cleanly.
    let _ = host.install_package_with_gate(&pkg1, false).expect("reinstall");
    let get_resp = host.dispatch_bridge_rpc_bound(
        "com.example.desktop-demo",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "s2",
            "appId": "com.example.desktop-demo",
            "method": "storage.local.get",
            "params": { "keys": ["note"] }
        })
        .to_string(),
    );
    assert!(get_resp.ok);
    assert_eq!(
        get_resp.result.as_ref().and_then(|v| v["items"]["note"].as_str()),
        Some("keep-me")
    );

    assert!(host.uninstall_app("com.example.desktop-demo", true).expect("uninstall purge"));
    let _ = host.install_package_with_gate(&pkg1, false).expect("reinstall after purge");
    let after_purge = host.dispatch_bridge_rpc_bound(
        "com.example.desktop-demo",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "s3",
            "appId": "com.example.desktop-demo",
            "method": "storage.local.get",
            "params": { "keys": ["note"] }
        })
        .to_string(),
    );
    assert!(after_purge.ok);
    assert!(
        after_purge
            .result
            .as_ref()
            .and_then(|v| v["items"].get("note"))
            .is_none()
    );
}

#[test]
fn circuit_breaker_quarantine_blocks_launch_and_reenable_restores() {
    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");
    host.ensure_flagship_installed().expect("install flagship");

    let app_id = "com.fabushi.global-dharma";
    let base_ms = 1_765_000_000_000i64;
    assert!(!host.record_app_crash_at(app_id, "oom-1", base_ms).expect("c1").quarantined);
    assert!(!host.record_app_crash_at(app_id, "oom-2", base_ms + 1_000).expect("c2").quarantined);
    let d3 = host.record_app_crash_at(app_id, "oom-3", base_ms + 2_000).expect("c3");
    assert!(d3.quarantined);
    assert_eq!(d3.status, InstalledAppStatus::Quarantined);

    // Offline launch & RPC must fail closed while quarantined.
    assert!(matches!(
        host.prepare_offline_launch(app_id),
        Err(InstallerError::AppQuarantined { .. })
    ));
    let rpc_resp = host.dispatch_bridge_rpc_bound(
        app_id,
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "q1",
            "appId": app_id,
            "method": "host.getCapabilities",
            "params": {}
        })
        .to_string(),
    );
    assert!(!rpc_resp.ok);
    assert_eq!(
        rpc_resp.error.as_ref().map(|e| e.code),
        Some(RPC_ERR_APP_QUARANTINED)
    );
    // Quarantined app slash commands & inspector sections are suspended.
    let contrib = host.project_contributions();
    assert!(contrib.slash_commands.is_empty());
    assert!(contrib.context_inspector.is_empty());

    // Re-enable restores Active status, launch, and contributions.
    let restored = host.reenable_app(app_id).expect("reenable");
    assert_eq!(restored.status, InstalledAppStatus::Active);
    assert!(host.prepare_offline_launch(app_id).is_ok());
    assert!(!host.project_contributions().slash_commands.is_empty());
}

#[test]
fn bot_attach_webview_offline_rpc_dispatch_and_xss_safe_js_encoding() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    host.ensure_flagship_installed().expect("install flagship");

    let mut wv = BotAttachWebView::new();
    wv.set_server_base_url("https://server.fabushi.app");
    let spec = wv
        .load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
        .expect("offline launch in BotAttachWebView");
    assert!(wv.is_open);
    assert!(wv.fapp_offline_mode);
    assert!(wv.is_fapp_offline_uri());
    assert_eq!(wv.resolved_webview_url(), spec.entry_uri);
    assert_eq!(wv.webmcp_discovered_tools.len(), 5);

    // 1. Dispatch `host.getCapabilities` via `__fabushi_host_rpc` bridge path.
    wv.handle_bridge_event(
        "__fabushi_host_rpc",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-caps",
            "appId": "com.fabushi.global-dharma",
            "method": "host.getCapabilities",
            "params": {}
        })
        .to_string(),
    );
    let caps_resp = wv.last_fapp_rpc_response.clone().expect("caps response");
    assert!(caps_resp.ok);
    assert_eq!(
        caps_resp.result.as_ref().and_then(|v| v["protocol"].as_str()),
        Some("fabushi.host.v1")
    );

    // 2. Dispatch `ui.toast` & `ui.setChrome` -> updates WebView UI state!
    let toast_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-toast",
            "appId": "com.fabushi.global-dharma",
            "method": "ui.toast",
            "params": { "message": "功德无量", "level": "success" }
        })
        .to_string(),
    );
    assert!(toast_resp.ok);
    assert_eq!(wv.status_toast.as_deref(), Some("功德无量"));

    let chrome_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-chrome",
            "appId": "com.fabushi.global-dharma",
            "method": "ui.setChrome",
            "params": { "headerColor": "#0B0E14", "backButtonVisible": true }
        })
        .to_string(),
    );
    assert!(chrome_resp.ok);
    assert_eq!(wv.header_color_override.as_deref(), Some("#0B0E14"));
    assert!(wv.ui_schema.back_button_visible);

    // 3. Dispatch `chat.sendCard` -> emits `BotWebViewPendingAction::FappShellAction`!
    let card_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-card",
            "appId": "com.fabushi.global-dharma",
            "method": "chat.sendCard",
            "params": { "uiSchema": { "title": "Merit Card" } }
        })
        .to_string(),
    );
    assert!(card_resp.ok);
    let pending = wv.take_pending_actions();
    assert!(pending.iter().any(|a| matches!(
        a,
        BotWebViewPendingAction::FappShellAction(act) if act.method == "chat.sendCard"
    )));

    // 4. Cross-app spoofing attempt (`appId` mismatch) MUST fail closed!
    let spoof_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "rpc-spoof",
            "appId": "com.evil.other",
            "method": "storage.local.keys",
            "params": {}
        })
        .to_string(),
    );
    assert!(!spoof_resp.ok);
    assert_eq!(
        spoof_resp.error.as_ref().map(|e| e.code),
        Some(RPC_ERR_INVALID_REQUEST)
    );

    // 5. XSS-proof JS bridge encoding test (zero raw `<`, `>`, `&`, U+2028, U+2029 breakout).
    let hostile = r#"{"msg":"</script><img src=x onerror=alert(1)> & \u2028\u2029 ' \" ` $"}"#;
    let hostile_with_seps = format!("{hostile}\u{2028}\u{2029}");
    let lit = encode_js_string_literal(&hostile_with_seps);
    assert!(!lit.contains("</script>"));
    assert!(!lit.contains('<'));
    assert!(!lit.contains('>'));
    assert!(!lit.contains('&'));
    assert!(!lit.contains('\u{2028}'));
    assert!(!lit.contains('\u{2029}'));

    let recv_js = build_fabushi_host_receive_js(&hostile_with_seps);
    assert!(recv_js.contains("__fabushiHostReceive"));
    assert!(recv_js.contains("__FABUSHI_HOST_ON_MESSAGE__"));
    assert!(recv_js.contains("fabushi:hostMessage"));
    assert!(!recv_js.contains("</script>"));

    let ev_js = build_fabushi_host_event_js("host.themeChanged", &json!({"danger": "</script>"}));
    assert!(!ev_js.contains("</script>"));
}

#[test]
fn contribution_projection_navrail_composer_inspector_aitools_and_sync() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    host.ensure_flagship_installed().expect("install flagship");

    let snap = host.project_contributions();

    // 1. NavRail projection
    assert_eq!(snap.nav_rail.len(), 1);
    assert_eq!(snap.nav_rail[0].app_id, "com.fabushi.global-dharma");
    assert!(snap.nav_rail[0].offline_ready);
    let mut nav = NavRail::new();
    nav.set_fapp_nav_items(snap.nav_rail.clone());
    assert_eq!(nav.fapp_nav_items.len(), 1);
    nav.request_launch_fapp("com.fabushi.global-dharma");
    assert_eq!(
        nav.take_pending_fapp_launch_id().as_deref(),
        Some("com.fabushi.global-dharma")
    );

    // 2. Composer `/slash` projection + autocomplete matching (`/dharma` & `/zen`) + dispatch
    assert_eq!(snap.slash_commands.len(), 2);
    assert!(snap.slash_commands.iter().any(|c| c.command == "/dharma"));
    assert!(snap.slash_commands.iter().any(|c| c.command == "/zen"));

    let mut composer = CanonicalComposer::new();
    composer.set_fapp_slash_commands(
        snap.slash_commands
            .iter()
            .map(|c| c.to_composer_item())
            .collect(),
    );
    composer.set_text("/dh");
    composer.sync_autocomplete();
    assert!(composer.bot_ac_visible);
    assert!(composer.bot_ac_matches.iter().any(|m| m.command == "dharma"));

    composer.set_text("/ze");
    composer.sync_autocomplete();
    assert!(composer.bot_ac_visible);
    assert!(composer.bot_ac_matches.iter().any(|m| m.command == "zen"));

    let dharma_dispatch = host
        .dispatch_slash_command("/dharma 心经 ALL")
        .expect("dispatch /dharma");
    assert!(dharma_dispatch.handled);
    assert!(dharma_dispatch.launch_app);
    assert_eq!(dharma_dispatch.args, "心经 ALL");
    assert_eq!(dharma_dispatch.handler, "slash:dharma");

    // 3. Context Inspector `Apps` L1 `MiniAppUiSchema` section projection
    assert_eq!(snap.context_inspector.len(), 1);
    assert_eq!(snap.context_inspector[0].section_id, "daily_dedication_stats");
    assert!(!snap.context_inspector[0].ui_schema.widgets.is_empty());
    let mut inspector = ContextInspector::new();
    inspector.set_fapp_inspector_sections(snap.context_inspector.clone());
    assert_eq!(inspector.fapp_inspector_sections.len(), 1);

    // 4. WebMCP / AI Tool contributions registered into Desktop `FabushiToolCatalog`
    assert_eq!(snap.ai_tools.len(), 5);
    let catalog = host.tool_catalog().lock();
    assert!(catalog.resolve_call_target("app.global-dharma.dedicate_merit").is_some());
    assert!(catalog.resolve_call_target("app.global-dharma.stop_dharma").is_some());
    assert!(catalog.resolve_call_target("app.global-dharma.select_country").is_some());
    assert!(catalog.resolve_call_target("app.global-dharma.open_zen_room").is_some());
    assert!(catalog.resolve_call_target("app.global-dharma.get_offering_summary").is_some());
    drop(catalog);

    // 5. Sync coordinator: endpoints, SHA-256 verification, desired-state plan & LWW delta merge
    let endpoints = FappServerEndpoints::new("https://api.fabushi.app/");
    assert_eq!(
        endpoints
            .package_download_url("com.fabushi.global-dharma", "1.4.0")
            .expect("valid package download url"),
        "https://api.fabushi.app/api/v1/fabushi/apps/packages/com.fabushi.global-dharma/1.4.0.fapp"
    );
    let coordinator = DesktopFappSyncCoordinator::new(Arc::clone(&host));
    let flagship_bytes = fabushi_miniapp::build_flagship_fapp_bytes().expect("flagship bytes");
    let bad_sha = "0".repeat(64);
    assert!(matches!(
        coordinator.install_downloaded_package_verified(
            "com.fabushi.global-dharma",
            &flagship_bytes,
            Some(&bad_sha),
            true
        ),
        Err(InstallerError::AssetIntegrityFailed { .. })
    ));
    let good_sha = sha256_hex(&flagship_bytes);
    assert!(coordinator
        .install_downloaded_package_verified(
            "com.fabushi.global-dharma",
            &flagship_bytes,
            Some(&good_sha),
            true
        )
        .is_ok());

    let plan = coordinator.plan_desired_state_reconcile(&[
        InstalledAppDesiredState {
            app_id: "com.fabushi.global-dharma".to_string(),
            version: "1.4.0".to_string(),
            enabled: true,
            pinned_nav_rail: true,
            granted_capabilities: vec![],
            trust_tier: AppTrustTier::Official,
            updated_at_ms: 100,
            deleted: false,
        },
        InstalledAppDesiredState {
            app_id: "com.example.new-app".to_string(),
            version: "2.0.0".to_string(),
            enabled: true,
            pinned_nav_rail: false,
            granted_capabilities: vec![],
            trust_tier: AppTrustTier::Verified,
            updated_at_ms: 200,
            deleted: false,
        },
    ]);
    assert_eq!(plan.already_in_sync, vec!["com.fabushi.global-dharma"]);
    assert_eq!(
        plan.to_install_or_upgrade,
        vec![("com.example.new-app".to_string(), "2.0.0".to_string())]
    );

    let incoming = AppSyncDeltaBatch {
        app_id: "com.fabushi.global-dharma".to_string(),
        base_revision: 0,
        head_revision: 1,
        entries: vec![AppSyncEntry {
            key: "today_chants".to_string(),
            value: Some("108".to_string()),
            deleted: false,
            revision: 1,
            updated_at_ms: 1_765_000_000_000,
            device_id: "ios-phone-1".to_string(),
        }],
    };
    let (merge_report, outbound) = coordinator
        .apply_remote_sync_deltas("com.fabushi.global-dharma", &incoming, 0)
        .expect("merge sync deltas");
    assert_eq!(merge_report.applied_entries, 1);
    assert_eq!(outbound.entries.len(), 1);
    assert_eq!(outbound.entries[0].value.as_deref(), Some("108"));
}

#[test]
fn regression_42_1_and_42_2_wkwebview_frame_origin_and_scheme_pinning() {
    use super::{validate_fapp_bridge_frame_origin, validate_fapp_scheme_pinning};

    let pinned = Some("com.fabushi.global-dharma");

    // Valid main-frame + pinned app matches both bridge origin & scheme pinning.
    assert_eq!(
        validate_fapp_bridge_frame_origin(
            true,
            "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
            pinned
        )
        .as_deref(),
        Ok("com.fabushi.global-dharma")
    );
    assert_eq!(
        validate_fapp_scheme_pinning(
            "fabushi-app://com.fabushi.global-dharma/assets/icon.svg",
            pinned
        ),
        Ok((
            "com.fabushi.global-dharma".to_string(),
            "assets/icon.svg".to_string()
        ))
    );

    // #42.1: Non-main frame (iframe) MUST be rejected even with matching URI.
    assert!(
        validate_fapp_bridge_frame_origin(
            false,
            "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
            pinned
        )
        .is_err()
    );
    // #42.1: Remote https:// page MUST be rejected even in main frame.
    assert!(validate_fapp_bridge_frame_origin(true, "https://evil.example.com/", pinned).is_err());
    // #42.1: Cross-app URI MUST be rejected.
    assert!(
        validate_fapp_bridge_frame_origin(
            true,
            "fabushi-app://com.other.app/ui/web/index.html",
            pinned
        )
        .is_err()
    );
    // #42.1/#42.2: Unpinned WebView (None / empty) MUST be rejected for both bridge & scheme.
    assert!(
        validate_fapp_bridge_frame_origin(
            true,
            "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
            None
        )
        .is_err()
    );
    assert!(
        validate_fapp_scheme_pinning(
            "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
            None
        )
        .is_err()
    );
    assert!(
        validate_fapp_scheme_pinning(
            "fabushi-app://com.fabushi.global-dharma/ui/web/index.html",
            Some("   ")
        )
        .is_err()
    );
    // #42.2: Cross-app scheme access & traversal MUST be rejected.
    assert!(
        validate_fapp_scheme_pinning("fabushi-app://com.other.app/ui/web/index.html", pinned)
            .is_err()
    );
    assert!(
        validate_fapp_scheme_pinning(
            "fabushi-app://com.fabushi.global-dharma/../secret.txt",
            pinned
        )
        .is_err()
    );
}

#[test]
fn regression_42_3_webview_side_effect_gating_and_open_external_ssrf() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    let (sk, vk) = generate_ed25519_keypair().expect("generate ed25519 keypair");
    let sk_hex = bytes_to_hex(&sk.to_bytes());
    let pub_hex = bytes_to_hex(&vk.to_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    // Install two apps: app A has `ui.toast` + `ui.openExternal`, app B has `ui.toast` only.
    let mut m_a = make_demo_manifest(
        "1.0.0",
        vec!["ui.toast", "ui.openExternal"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    m_a.id = "com.example.alpha-app".to_string();
    m_a.slug = "alpha-app".to_string();
    let pkg_a = build_signed_demo_fapp(&sk_hex, m_a);
    host.install_package_with_gate(&pkg_a, false)
        .expect("install alpha");

    let mut m_b = make_demo_manifest(
        "1.0.0",
        vec!["ui.toast"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    m_b.id = "com.example.beta-app".to_string();
    m_b.slug = "beta-app".to_string();
    let pkg_b = build_signed_demo_fapp(&sk_hex, m_b);
    host.install_package_with_gate(&pkg_b, false)
        .expect("install beta");

    let mut wv = BotAttachWebView::new();
    wv.load_fapp_offline(Arc::clone(&host), "com.example.alpha-app")
        .expect("load alpha");

    // 1. Pre-queue a shell action from beta-app (different app_id), then invoke a FAILING RPC on alpha-app.
    let beta_resp = host.dispatch_bridge_rpc_bound(
        "com.example.beta-app",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "beta-1",
            "appId": "com.example.beta-app",
            "method": "ui.toast",
            "params": { "message": "LEAKED_FROM_BETA" }
        })
        .to_string(),
    );
    assert!(beta_resp.ok);

    // Trigger a failing RPC on alpha-app (missing capability `chat.sendCard`):
    // stale action MUST be drained AND NOT applied!
    let fail_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "alpha-fail",
            "appId": "com.example.alpha-app",
            "method": "chat.sendCard",
            "params": { "uiSchema": { "title": "Denied" } }
        })
        .to_string(),
    );
    assert!(!fail_resp.ok);
    assert!(wv.status_toast.is_none());
    assert!(
        host.drain_shell_actions().is_empty(),
        "failed RPC must still drain queued shell actions so nothing leaks"
    );

    // 2. Pre-queue a shell action from beta-app, then invoke a SUCCEEDING RPC on alpha-app:
    // action from beta-app MUST be ignored (`action.app_id != app_id`), while alpha's own action applies.
    let beta_resp2 = host.dispatch_bridge_rpc_bound(
        "com.example.beta-app",
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "beta-2",
            "appId": "com.example.beta-app",
            "method": "ui.toast",
            "params": { "message": "CROSS_APP_SHOULD_NOT_APPLY" }
        })
        .to_string(),
    );
    assert!(beta_resp2.ok);
    let alpha_ok = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "alpha-ok",
            "appId": "com.example.alpha-app",
            "method": "host.getCapabilities",
            "params": {}
        })
        .to_string(),
    );
    assert!(alpha_ok.ok);
    assert!(
        wv.status_toast.is_none(),
        "shell action belonging to another app_id must never be applied"
    );

    // 3. `ui.openExternal`: requires ApproveOnce for public HTTPS; private/loopback/IMDS/javascript/file blocked.
    let pub_params = json!({ "url": "https://example.com/dharma" });
    let unapproved_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "open-pub-unapproved",
            "appId": "com.example.alpha-app",
            "method": "ui.openExternal",
            "params": pub_params
        })
        .to_string(),
    );
    assert!(
        !unapproved_resp.ok,
        "ui.openExternal without ApproveOnce must fail closed"
    );
    assert!(wv.take_pending_actions().is_empty());

    let _ = host.dispatcher().approve_once_rpc(
        "com.example.alpha-app",
        "ui.openExternal",
        &pub_params,
    );
    let pub_resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "open-pub",
            "appId": "com.example.alpha-app",
            "method": "ui.openExternal",
            "params": pub_params
        })
        .to_string(),
    );
    assert!(pub_resp.ok);
    let actions = wv.take_pending_actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        BotWebViewPendingAction::OpenInBrowser { path } if path == "https://example.com/dharma"
    )));

    for blocked in [
        "http://127.0.0.1:8080/admin",
        "http://localhost:3000/",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/internal",
        "javascript:alert(1)",
        "file:///etc/passwd",
    ] {
        let resp = wv.handle_fabushi_host_rpc_json(
            &json!({
                "protocol": "fabushi.host.v1",
                "id": "open-blocked",
                "appId": "com.example.alpha-app",
                "method": "ui.openExternal",
                "params": { "url": blocked }
            })
            .to_string(),
        );
        assert!(!resp.ok, "blocked URL `{blocked}` must fail RPC");
        assert!(
            wv.take_pending_actions().is_empty(),
            "blocked URL `{blocked}` must never queue OpenInBrowser"
        );
        // Defense-in-depth: even directly feeding `apply_fapp_shell_action` must reject non-public URLs.
        wv.apply_fapp_shell_action_for_test(fabushi_harness::apps::HostShellAction {
            app_id: "com.example.alpha-app".to_string(),
            method: "ui.openExternal".to_string(),
            payload: json!({ "url": blocked }),
        });
        assert!(
            wv.take_pending_actions().is_empty(),
            "BotAttachWebView defense-in-depth must block `{blocked}`"
        );
    }
}

#[test]
fn regression_42_4_sync_anti_substitution_bad_sha_header_and_endpoint_validation() {
    use crate::components::bots::fapp_host_sync::extract_package_sha256_header;
    use reqwest::header::{HeaderMap, HeaderValue};

    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    let coordinator = DesktopFappSyncCoordinator::new(Arc::clone(&host));
    let flagship_bytes = fabushi_miniapp::build_flagship_fapp_bytes().expect("flagship bytes");
    let good_sha = sha256_hex(&flagship_bytes);

    // 1. Anti-substitution: server returns valid signed flagship (`com.fabushi.global-dharma`)
    //    when caller requested `com.example.other-app` -> MUST fail closed!
    let subst_err = coordinator
        .install_downloaded_package_verified(
            "com.example.other-app",
            &flagship_bytes,
            Some(&good_sha),
            false,
        )
        .expect_err("package substitution must be rejected");
    assert!(matches!(
        subst_err,
        InstallerError::AssetIntegrityFailed { .. }
    ));
    assert!(host.get_installed("com.fabushi.global-dharma").is_none());

    // 2. Version substitution: requested v2.0.0 but archive contains v1.4.0 -> MUST fail closed!
    let ver_err = coordinator
        .install_downloaded_package_verified_with_version(
            "com.fabushi.global-dharma",
            Some("2.0.0"),
            &flagship_bytes,
            Some(&good_sha),
            false,
        )
        .expect_err("version mismatch must be rejected");
    assert!(matches!(
        ver_err,
        InstallerError::AssetIntegrityFailed { .. }
    ));

    // 3. Empty/invalid app_id_hint -> MUST fail closed (cannot bypass manifest.id check)!
    assert!(
        coordinator
            .install_downloaded_package_verified("", &flagship_bytes, Some(&good_sha), false)
            .is_err()
    );
    assert!(
        coordinator
            .install_downloaded_package_verified(
                "../escape",
                &flagship_bytes,
                Some(&good_sha),
                false
            )
            .is_err()
    );

    // 4. Malformed / non-UTF8 / duplicate `X-Fabushi-Package-Sha256` headers -> MUST fail closed!
    let mut non_utf8_hdrs = HeaderMap::new();
    non_utf8_hdrs.insert(
        "x-fabushi-package-sha256",
        HeaderValue::from_bytes(&[0xff, 0xfe, b'a', b'b']).expect("raw obs-text header bytes"),
    );
    assert!(
        extract_package_sha256_header(&non_utf8_hdrs).is_err(),
        "non-UTF8 SHA-256 header must fail closed"
    );

    let mut short_hdrs = HeaderMap::new();
    short_hdrs.insert(
        "x-fabushi-package-sha256",
        HeaderValue::from_static("deadbeef"),
    );
    assert!(
        extract_package_sha256_header(&short_hdrs).is_err(),
        "short/malformed SHA-256 header must fail closed"
    );

    let mut dup_hdrs = HeaderMap::new();
    dup_hdrs.append(
        "x-fabushi-package-sha256",
        HeaderValue::from_str(&good_sha).expect("hv1"),
    );
    dup_hdrs.append(
        "x-fabushi-package-sha256",
        HeaderValue::from_str(&good_sha).expect("hv2"),
    );
    assert!(
        extract_package_sha256_header(&dup_hdrs).is_err(),
        "duplicate SHA-256 headers must fail closed"
    );

    let mut valid_hdrs = HeaderMap::new();
    valid_hdrs.insert(
        "x-fabushi-package-sha256",
        HeaderValue::from_str(&good_sha).expect("hv"),
    );
    assert_eq!(
        extract_package_sha256_header(&valid_hdrs).expect("valid header"),
        Some(good_sha.clone())
    );
    assert_eq!(
        extract_package_sha256_header(&HeaderMap::new()).expect("absent header"),
        None
    );

    // 5. Endpoint validation rejects invalid app_id and invalid SemVer.
    let endpoints = FappServerEndpoints::new("https://api.fabushi.app/");
    assert!(endpoints.catalog_item_url("../etc/passwd").is_err());
    assert!(endpoints.package_download_url("bad_id", "1.0.0").is_err());
    assert!(
        endpoints
            .package_download_url("com.fabushi.global-dharma", "not-a-semver")
            .is_err()
    );
    assert!(endpoints.sync_storage_url("com.fabushi/evil", Some(0)).is_err());
}

#[test]
fn regression_42_5_tokio_runtime_bridge_dispatch_zero_panic() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    let (sk, vk) = generate_ed25519_keypair().expect("generate ed25519 keypair");
    let sk_hex = bytes_to_hex(&sk.to_bytes());
    let pub_hex = bytes_to_hex(&vk.to_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    let m = make_demo_manifest(
        "1.0.0",
        vec!["net.fetch", "ai.tools", "storage.local"],
        vec![],
        vec!["nonexistent.invalid"],
        AppTrustTier::Verified,
    );
    let pkg = build_signed_demo_fapp(&sk_hex, m);
    host.install_package_with_gate(&pkg, false)
        .expect("install net.fetch demo app");

    let net_fetch_req = json!({
        "protocol": "fabushi.host.v1",
        "id": "tokio-net-1",
        "appId": "com.example.desktop-demo",
        "method": "net.fetch",
        "params": { "url": "https://nonexistent.invalid/ping", "method": "GET" }
    })
    .to_string();

    // 1. Raw non-Tokio thread (simulates GPUI UI thread): must NOT panic on Tokio timer / net.fetch!
    let host_raw = Arc::clone(&host);
    let req_raw = net_fetch_req.clone();
    std::thread::spawn(move || {
        let val = super::run_fapp_async(async {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            7usize
        });
        assert_eq!(val, 7);
        let resp = host_raw.dispatch_bridge_rpc_bound("com.example.desktop-demo", &req_raw);
        // DNS/connect fails gracefully as NETWORK_BLOCKED rather than panicking for missing reactor.
        assert!(!resp.ok);
        assert!(host_raw.dispatch_slash_command("/demo test").is_some());
    })
    .join()
    .expect("non-Tokio thread dispatch must not panic");

    // 2. Inside Tokio `current_thread` runtime: must NOT panic!
    let cur_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread rt");
    cur_rt.block_on(async {
        let val = super::run_fapp_async(async {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            11usize
        });
        assert_eq!(val, 11);
        let resp = host.dispatch_bridge_rpc_bound("com.example.desktop-demo", &net_fetch_req);
        assert!(!resp.ok);
    });

    // 3. Inside Tokio `multi_thread` runtime: must NOT panic!
    let mt_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("multi_thread rt");
    mt_rt.block_on(async {
        let val = super::run_fapp_async(async {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            13usize
        });
        assert_eq!(val, 13);
        let resp = host.dispatch_bridge_rpc_bound("com.example.desktop-demo", &net_fetch_req);
        assert!(!resp.ok);
    });
}

#[test]
fn regression_42_6_navrail_inspector_and_catalog_surface_wiring() {
    use crate::views::content_hub::ContentHubWorkspace;
    use crate::views::nav_rail::NAV_RAIL_WIDTH;

    // Preserve R5 layout constant contract!
    assert!((NAV_RAIL_WIDTH - 52.0).abs() < f32::EPSILON);

    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    let rec = host.ensure_flagship_installed().expect("install flagship");
    let snap = host.project_contributions();

    // 1. NavRail wiring: fapp_nav_items populated + take_pending_fapp_launch_id drains once.
    let mut nav = NavRail::new();
    nav.set_fapp_nav_items(snap.nav_rail.clone());
    assert_eq!(nav.fapp_nav_items.len(), 1);
    assert_eq!(nav.fapp_nav_items[0].app_id, rec.app_id);
    nav.request_launch_fapp(&rec.app_id);
    assert_eq!(
        nav.take_pending_fapp_launch_id().as_deref(),
        Some(rec.app_id.as_str())
    );
    assert!(nav.take_pending_fapp_launch_id().is_none());

    // 2. ContextInspector wiring: sections populated + pending open/widget-action drain once.
    let mut inspector = ContextInspector::new();
    inspector.set_fapp_inspector_sections(snap.context_inspector.clone());
    assert_eq!(inspector.fapp_inspector_sections.len(), 1);
    inspector.pending_fapp_open_app_id = Some(rec.app_id.clone());
    inspector.pending_fapp_widget_action = Some((rec.app_id.clone(), "dedicate_merit".to_string()));
    assert_eq!(
        inspector.take_pending_fapp_open_app_id().as_deref(),
        Some(rec.app_id.as_str())
    );
    assert!(inspector.take_pending_fapp_open_app_id().is_none());
    assert_eq!(
        inspector.take_pending_fapp_widget_action(),
        Some((rec.app_id.clone(), "dedicate_merit".to_string()))
    );
    assert!(inspector.take_pending_fapp_widget_action().is_none());

    // 3. ContentHubWorkspace MiniApp catalog / management surface receives installed `.fapp` records
    //    and remote `.fapp` catalog items (carrying `.id` and `.version`).
    let mut hub = ContentHubWorkspace::new(crate::theme::TdesktopThemePalette::default(), "en");
    hub.installed_fapp_records = host.list_installed();
    assert_eq!(hub.installed_fapp_records.len(), 1);
    assert_eq!(hub.installed_fapp_records[0].app_id, "com.fabushi.global-dharma");
    assert_eq!(hub.installed_fapp_records[0].version, "1.4.0");
    assert!(hub.remote_fapp_catalog.is_empty());

    // Installed entries projection for MiniApp catalog preserves `fabushi-app://` URI & installed flag.
    let catalog_entries = host.installed_as_miniapp_entries();
    assert_eq!(catalog_entries.len(), 1);
    assert!(catalog_entries[0].is_installed);
    assert!(is_fabushi_app_uri(&catalog_entries[0].web_url));
}

#[test]
fn regression_51_utf8_safety_and_load_context_binding_reset() {
    use gpui_telegram_proto::miniapp_contracts::{
        BotRegistryEntry, MiniAppEntry, MiniAppInitDataDto, MiniAppLaunchContext,
        MiniAppLaunchMode,
    };

    // 1. Multi-byte UTF-8 inputs where byte offsets 7, 8, 10, 11 fall mid-codepoint MUST NOT panic!
    for sample in [
        "中文测试网址",
        "你好世界",
        "你好世界啊",
        "法布施应用协议://test",
        "🦀🦀🦀🦀🦀🦀",
    ] {
        assert!(!is_fabushi_app_uri(sample));
        assert!(super::parse_desktop_fapp_uri(sample).is_err());
        assert!(super::validate_fapp_scheme_pinning(sample, Some("com.fabushi.global-dharma")).is_err());
        assert!(
            super::validate_fapp_bridge_frame_origin(
                true,
                sample,
                Some("com.fabushi.global-dharma")
            )
            .is_err()
        );
    }
    assert!(is_fabushi_app_uri("FABUSHI-APP://com.fabushi.global-dharma/ui/web/index.html"));

    // 2. Multi-byte UTF-8 URL passed to `ui.openExternal` MUST NOT panic and MUST NOT queue OpenInBrowser.
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );
    host.ensure_flagship_installed().expect("install flagship");

    let mut wv = BotAttachWebView::new();
    wv.load_fapp_offline(Arc::clone(&host), "com.fabushi.global-dharma")
        .expect("load flagship offline");
    assert_eq!(
        wv.active_fapp_id.as_deref(),
        Some("com.fabushi.global-dharma")
    );
    assert!(wv.fapp_offline_mode);

    for utf8_url in ["你好世界", "中文测试网址", "http://127.0.0.1/你好世界"] {
        wv.apply_fapp_shell_action_for_test(fabushi_harness::apps::HostShellAction {
            app_id: "com.fabushi.global-dharma".to_string(),
            method: "ui.openExternal".to_string(),
            payload: json!({ "url": utf8_url }),
        });
    }
    assert!(wv.take_pending_actions().is_empty());

    // 3. `load_context` for a remote `https://` MiniApp MUST clear stale `active_fapp_id` and
    //    `fapp_offline_mode` so remote pages can never inherit prior `.fapp` container privileges!
    let mut remote_entry = MiniAppEntry::default();
    remote_entry.app_id = "remote-demo".to_string();
    remote_entry.title = "Remote Demo".to_string();
    remote_entry.web_url = "https://remote.example.com/app".to_string();
    let ctx = MiniAppLaunchContext {
        app: remote_entry,
        companion_bot: BotRegistryEntry::default(),
        companion_chat_id: 1,
        source_chat_id: None,
        launch_mode: MiniAppLaunchMode::DirectLink,
        start_param: None,
        init_data: MiniAppInitDataDto::default(),
        cloud_storage: Vec::new(),
        state_json: json!({}),
    };
    wv.load_context(ctx);
    assert!(wv.active_fapp_id.is_none());
    assert!(!wv.fapp_offline_mode);
    assert!(wv.last_fapp_rpc_response.is_none());
    let resp = wv.handle_fabushi_host_rpc_json(
        &json!({
            "protocol": "fabushi.host.v1",
            "id": "stale-check",
            "appId": "com.fabushi.global-dharma",
            "method": "host.getCapabilities",
            "params": {}
        })
        .to_string(),
    );
    assert!(
        !resp.ok,
        "remote MiniApp loaded via load_context must not inherit prior .fapp container binding"
    );
}

#[test]
fn flagship_fapp_serves_external_script_under_strict_csp_and_supports_uninstall_reinstall_lifecycle() {
    let tmp = TempDir::new().expect("tempdir");
    let host = Arc::new(
        DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open"),
    );

    // 1. Fresh install serves strict-CSP compliant index.html + external ui/web/app.js + wasm.
    let rec = host.ensure_flagship_installed().expect("install flagship");
    assert_eq!(rec.app_id, "com.fabushi.global-dharma");
    assert!(!host.was_explicitly_uninstalled(&rec.app_id));

    let index_asset = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/index.html")
        .expect("resolve index.html");
    let index_html = String::from_utf8(index_asset.bytes).expect("utf8 index");
    assert!(
        index_html.contains("<script src=\"/ui/web/app.js\"></script>"),
        "flagship index.html must load external /ui/web/app.js"
    );
    assert!(
        !index_html.contains("<script>"),
        "flagship index.html must not contain inline <script> blocked by strict CSP"
    );
    assert!(
        index_asset.csp_header.contains("fabushi-app:"),
        "CSP header must permit fabushi-app: scheme assets"
    );
    assert!(
        !index_asset
            .csp_header
            .split(';')
            .find(|d| d.trim().starts_with("script-src"))
            .unwrap_or("")
            .contains("'unsafe-inline'"),
        "script-src must never relax to 'unsafe-inline'"
    );

    let js_asset = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/ui/web/app.js")
        .expect("resolve app.js");
    assert!(!js_asset.bytes.is_empty());
    assert!(js_asset.mime_type.contains("javascript"));

    let wasm_asset = host
        .resolve_fabushi_app_uri("fabushi-app://com.fabushi.global-dharma/logic/plugin.wasm")
        .expect("resolve plugin.wasm");
    assert_eq!(&wasm_asset.bytes[..4], b"\0asm");

    // 2. Uninstall (both soft and purge) records explicit uninstall tombstone.
    assert!(host.uninstall_app(&rec.app_id, false).expect("soft uninstall"));
    assert!(host.get_installed(&rec.app_id).is_none());
    assert!(host.was_explicitly_uninstalled(&rec.app_id));

    // 3. Reinstall clears tombstone and restores active installed record.
    let DesktopFappInstallResult::Installed(reinstalled) =
        host.install_flagship_package().expect("reinstall flagship")
    else {
        panic!("expected Installed outcome for flagship reinstall");
    };
    assert_eq!(reinstalled.record.app_id, "com.fabushi.global-dharma");
    assert!(host.get_installed(&rec.app_id).is_some());
    assert!(!host.was_explicitly_uninstalled(&rec.app_id));

    // Purge uninstall also preserves tombstone so startup never silently resurrects it.
    assert!(host.uninstall_app(&rec.app_id, true).expect("purge uninstall"));
    assert!(host.get_installed(&rec.app_id).is_none());
    assert!(host.was_explicitly_uninstalled(&rec.app_id));
}

#[test]
fn dual_mode_catalog_merge_and_matcher_pair_flagship_online_and_offline() {
    let merged = merge_available_fapp_catalog(&[]);
    assert!(
        merged.iter().any(|i| i.id == "com.fabushi.global-dharma"),
        "built-in flagship must remain installable even when remote catalog is empty"
    );
    let flagship_item = merged
        .iter()
        .find(|i| i.id == "com.fabushi.global-dharma")
        .unwrap();
    assert!(fapp_catalog_item_matches_miniapp(
        flagship_item,
        "fabushi_bot",
        "fabushi"
    ));
    assert!(fapp_catalog_item_matches_miniapp(
        flagship_item,
        "@fabushi_bot",
        "global-dharma"
    ));
    assert!(!fapp_catalog_item_matches_miniapp(
        flagship_item,
        "other_bot",
        "other_app"
    ));
    let (bot_un, short_nm, fallback_url) =
        fapp_catalog_item_online_target(flagship_item).expect("flagship online target");
    assert_eq!(bot_un, "fabushi_bot");
    assert_eq!(short_nm, "fabushi");
    assert_eq!(
        fallback_url.as_deref(),
        Some("https://dharma.fabushi.app")
    );
}

#[test]
fn installed_fapp_entries_hydrate_flagship_and_generic_famap_manifests() {
    use std::collections::HashMap;

    use fabushi_harness::apps::{AiToolContribution, AppCompatSpec};
    use fabushi_harness::miniapp::{match_bound_miniapps_for_turn, project_bound_miniapp_tools};
    use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
    use gpui_telegram_proto::miniapp_contracts::{MiniAppApprovalPolicy, MiniAppRoutingPolicy};

    use crate::views::app_shell::local_miniapp_bridge::build_bound_miniapp_contexts_for_bot;

    let tmp = TempDir::new().expect("tempdir");
    let host = DesktopFappHost::open_at(tmp.path().join("apps"), "test-desktop").expect("open");

    // 1. Flagship offline `.fapp` hydrates canonical FAMAP manifest BEFORE WebView ever opens.
    host.ensure_flagship_installed().expect("install flagship");
    let flagship_entries = host.installed_as_miniapp_entries();
    let flagship_entry = flagship_entries
        .iter()
        .find(|e| e.app_id == "com.fabushi.global-dharma")
        .expect("flagship entry present");
    assert_eq!(flagship_entry.bot_username, "fabushi_bot");
    assert_eq!(flagship_entry.short_name, "fabushi");
    assert!(flagship_entry.capabilities_updated_at > 0);
    assert_eq!(
        flagship_entry.capabilities_updated_at,
        flagship_entry.updated_at.max(1)
    );
    assert!(
        flagship_entry.capabilities_updated_at < 10_000_000_000,
        "capabilities_updated_at must be Unix seconds (not ms) to preserve live WebView discovered_tools"
    );
    let flagship_manifest = flagship_entry
        .capability_manifest
        .as_ref()
        .expect("flagship offline .fapp must populate capability_manifest");
    assert_eq!(
        flagship_manifest.routing_policy,
        MiniAppRoutingPolicy::PrimaryDomainSurface
    );
    assert_eq!(
        flagship_manifest.server_action_url.as_deref(),
        Some("https://dharma.fabushi.app/api/v1/fabushi-miniapp/agent-action")
    );
    assert!(
        flagship_manifest
            .tools
            .iter()
            .any(|t| t.name == "fabushi_send_dharma")
    );
    assert!(
        flagship_manifest
            .tools
            .iter()
            .any(|t| t.name == "fabushi_stop_dharma")
    );
    assert!(
        flagship_manifest
            .resources
            .iter()
            .any(|r| r.uri == "miniapp://fabushi/sutras")
    );

    // End-to-end offline Desktop local bridge context + intent matching + tool projection.
    let bound_flagship = build_bound_miniapp_contexts_for_bot(
        OFFICIAL_DEFAULT_BOT_USER_ID,
        Some("fabushi_bot"),
        &[],
        &flagship_entries,
        &[],
        &HashMap::new(),
        None,
    );
    assert_eq!(bound_flagship.len(), 1);
    assert!(bound_flagship[0].manifest.is_some());
    let intent =
        match_bound_miniapps_for_turn("你网络上下载僧伽吒经，然后循环发送", &bound_flagship);
    assert!(intent.should_activate_miniapp_scene);
    assert!(intent.requires_tool_grounded_response);
    assert_eq!(intent.matched_apps[0].short_name, "fabushi");
    assert_eq!(intent.matched_tools[0].tool_name, "fabushi_send_dharma");
    let projected_flagship = project_bound_miniapp_tools(&bound_flagship);
    assert!(
        projected_flagship
            .iter()
            .any(|p| p.projected_name == "miniapp__fabushi__fabushi_send_dharma")
    );

    // 2. Generic third-party offline `.fapp` with `contributions.ai_tools` synthesizes a FAMAP
    //    manifest & projects first-class `miniapp__*` tools even before WebView opens.
    let (sk, vk) = generate_ed25519_keypair().expect("generate ed25519 keypair");
    let sk_hex = bytes_to_hex(&sk.to_bytes());
    let pub_hex = bytes_to_hex(&vk.to_bytes());
    host.add_trusted_public_key("test-key-1", &pub_hex)
        .expect("register key");

    let mut generic_with_tools = make_demo_manifest(
        "1.0.0",
        vec!["ai.tools", "storage.local"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    generic_with_tools.id = "com.example.bean-roaster".to_string();
    generic_with_tools.slug = "bean-roaster".to_string();
    generic_with_tools.name = "Bean Roaster".to_string();
    generic_with_tools.compat = Some(AppCompatSpec {
        bot_username: Some("bean_bot".to_string()),
        short_name: Some("bean".to_string()),
        peer_types: vec!["users".to_string()],
    });
    generic_with_tools.contributions.ai_tools = vec![
        AiToolContribution {
            name: "get_menu".to_string(),
            description: "List current roasted bean menu".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "roast": { "type": "string", "enum": ["light", "dark"] } }
            }),
            output_schema: json!({ "type": "object" }),
            risk_level: "low".to_string(),
            requires_approval: false,
        },
        AiToolContribution {
            name: "charge_wallet".to_string(),
            description: "Charge customer wallet for coffee beans".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "amount_cents": { "type": "integer" } },
                "required": ["amount_cents"]
            }),
            output_schema: json!({ "type": "object" }),
            risk_level: "high".to_string(),
            requires_approval: true,
        },
    ];
    let pkg_tools = build_signed_demo_fapp(&sk_hex, generic_with_tools);
    host.install_package_with_gate(&pkg_tools, false)
        .expect("install generic .fapp with ai_tools");

    // 3. Generic offline `.fapp` without `contributions.ai_tools` keeps `capability_manifest: None`.
    let generic_no_tools = make_demo_manifest(
        "1.0.0",
        vec!["storage.local"],
        vec![],
        vec![],
        AppTrustTier::Verified,
    );
    let pkg_plain = build_signed_demo_fapp(&sk_hex, generic_no_tools);
    host.install_package_with_gate(&pkg_plain, false)
        .expect("install generic .fapp without ai_tools");

    let all_entries = host.installed_as_miniapp_entries();
    let bean_entry = all_entries
        .iter()
        .find(|e| e.app_id == "com.example.bean-roaster")
        .expect("bean-roaster entry");
    let bean_manifest = bean_entry
        .capability_manifest
        .as_ref()
        .expect("generic .fapp with ai_tools must synthesize capability_manifest");
    assert_eq!(bean_manifest.routing_policy, MiniAppRoutingPolicy::DomainAssist);
    assert_eq!(bean_manifest.tools.len(), 2);
    let menu_tool = bean_manifest
        .tools
        .iter()
        .find(|t| t.name == "get_menu")
        .expect("get_menu tool");
    assert!(menu_tool.annotations.read_only);
    assert_eq!(
        menu_tool.annotations.requires_approval,
        MiniAppApprovalPolicy::Never
    );
    let charge_tool = bean_manifest
        .tools
        .iter()
        .find(|t| t.name == "charge_wallet")
        .expect("charge_wallet tool");
    assert!(charge_tool.annotations.destructive);
    assert_eq!(
        charge_tool.annotations.requires_approval,
        MiniAppApprovalPolicy::Always
    );

    let bound_bean = build_bound_miniapp_contexts_for_bot(
        0,
        Some("bean_bot"),
        &[],
        &all_entries,
        &[],
        &HashMap::new(),
        None,
    );
    let projected_bean = project_bound_miniapp_tools(&bound_bean);
    assert!(
        projected_bean
            .iter()
            .any(|p| p.projected_name == "miniapp__bean__get_menu")
    );
    assert!(
        projected_bean
            .iter()
            .any(|p| p.projected_name == "miniapp__bean__charge_wallet")
    );

    let plain_entry = all_entries
        .iter()
        .find(|e| e.app_id == "com.example.desktop-demo")
        .expect("plain demo entry");
    assert!(plain_entry.capability_manifest.is_none());
}



